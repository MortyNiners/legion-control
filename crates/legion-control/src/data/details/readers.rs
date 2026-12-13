//! Reading the tiles' details from procfs, sysfs, the udev database and UDisks2. Only files that
//! every user can read and those of the user's own processes, only on the details thread, and nothing
//! that wakes a sleeping device.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use legion_control_core::{
    paths,
    read::{self as core_read, Sysfs},
};
use zbus::{OwnedObjectPath, proxy::CacheProperties};

use super::{
    super::metrics::{self, meminfo, read, read_num},
    AppCpu, AppMemory, Core, CpuDetail, Detail, Drive, DriveWarning, FansDetail, GpuDetail, Igpu,
    MemoryDetail, MemoryModule, PowerDetail, StorageDetail, TOP_APPS, Thread, Tile, Usage,
    dgpu::DgpuReader,
};
use crate::{
    games::procs::{self, Entry},
    refresh::display,
};

const CPUS: &str = "/sys/devices/system/cpu";
const BLOCK: &str = "/sys/block";
/// The udev database's entry for `/sys/class/dmi/id`: the memory modules as the firmware lists
/// them. It has their serial numbers too, which [`parse_modules`] leaves alone.
const DMI_PROPERTIES: &str = "/run/udev/data/+dmi:id";
/// `/proc/diskstats` and `/sys/block/*/stat` count in these, whatever the drive has.
const SECTOR: f64 = 512.0;
/// UDisks2 itself looks at a drive's health every ten minutes.
const HEALTH_EVERY: Duration = Duration::from_secs(60);

/// What one open tile needs between its readings.
pub enum Reader {
    Cpu(CpuReader),
    Gpu {
        integrated: Option<PathBuf>,
        name: Option<String>,
    },
    Memory {
        modules: Vec<MemoryModule>,
        apps: Option<Apps>,
    },
    Storage(StorageReader),
    Fans {
        sysfs: Sysfs,
        top_rpm: Option<[u32; 2]>,
    },
    Power(Sysfs),
}

impl Reader {
    /// Reads what does not change while the tile is open.
    pub fn new(tile: Tile, sysfs: &Sysfs) -> Self {
        match tile {
            Tile::Cpu => Self::Cpu(CpuReader::new()),
            Tile::Gpu => {
                let integrated = apu_hwmon();
                let name = integrated
                    .as_ref()
                    .and_then(|dir| metrics::gpu_name(&dir.join("device")));
                Self::Gpu { integrated, name }
            }
            Tile::Memory => Self::Memory {
                modules: read_modules(),
                apps: Apps::new(),
            },
            Tile::Storage => Self::Storage(StorageReader::default()),
            Tile::Fans => Self::Fans {
                sysfs: sysfs.clone(),
                top_rpm: sysfs.support().profile.map(|p| p.fan_full_speed_rpm),
            },
            Tile::Power => Self::Power(sysfs.clone()),
        }
    }

    /// `None` after the first reading of what needs two.
    pub fn read(&mut self, dgpu: &mut DgpuReader) -> Option<Detail> {
        Some(match self {
            Self::Cpu(cpu) => Detail::Cpu(cpu.read()?),
            Self::Gpu { integrated, name } => Detail::Gpu(GpuDetail {
                dedicated: dgpu.read(),
                driver_version: read("/sys/module/nvidia/version"),
                integrated: integrated.as_ref().map(|dir| read_igpu(dir, name.clone())),
            }),
            Self::Memory { modules, apps } => Detail::Memory(MemoryDetail {
                modules: modules.clone(),
                module_temps_c: module_temps(Path::new(paths::HWMON_ROOT)),
                apps: apps.as_ref().map_or_else(Vec::new, Apps::memory),
                ..parse_memory(&read("/proc/meminfo")?)?
            }),
            Self::Storage(storage) => Detail::Storage(storage.read()?),
            Self::Fans { sysfs, top_rpm } => Detail::Fans(FansDetail {
                top_rpm: *top_rpm,
                ..read_fans(sysfs)
            }),
            Self::Power(sysfs) => Detail::Power(read_power(sysfs)),
        })
    }
}

/// The subdirectories (and links to directories) of `dir`, sorted.
pub fn dirs(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut dirs: Vec<PathBuf> = entries.map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A hwmon temperature in °C. The EC reports 0 for "no data".
fn celsius(path: PathBuf) -> Option<f64> {
    read_num::<f64>(path)
        .map(|milli| milli / 1000.0)
        .filter(|c| *c > 0.0)
}

/// The device behind a `device` link is powered, or has no runtime power management.
fn is_awake(device: &Path) -> bool {
    read(device.join("power/runtime_status")).as_deref() != Some("suspended")
}

// ---- apps ----

/// The user's apps as the desktop started them: in cgroups of their own, or by D-Bus, which has them
/// all in its own.
pub struct Apps {
    /// The cgroup of the user's service manager.
    manager: PathBuf,
    proc: PathBuf,
    known: Vec<Entry>,
}

impl Apps {
    /// `None` on a desktop that leaves its apps in the cgroup of the login session, where they cannot
    /// be told apart: this one is there too.
    fn new() -> Option<Self> {
        Some(Self {
            manager: manager_of(&read("/proc/self/cgroup")?, procs::uid())?,
            proc: "/proc".into(),
            known: procs::known_apps(),
        })
    }

    /// The directories in `/proc` of what D-Bus started, and what that started.
    fn processes(&self) -> Vec<PathBuf> {
        ["session.slice", "app.slice"]
            .iter()
            .filter_map(|slice| read(self.manager.join(slice).join("dbus.service/cgroup.procs")))
            .flat_map(|pids| {
                let pids = pids.lines().map(|pid| self.proc.join(pid));
                pids.collect::<Vec<_>>()
            })
            .collect()
    }

    /// One value per cgroup or process, by its directory.
    fn each(
        &self,
        of_cgroup: impl Fn(&Path) -> Option<u64>,
        of_process: impl Fn(&Path) -> Option<u64>,
    ) -> HashMap<PathBuf, u64> {
        let cgroups = dirs(&self.manager.join("app.slice"));
        let cgroups = cgroups.into_iter().map(|dir| (of_cgroup(&dir), dir));
        let processes = self.processes().into_iter();
        cgroups
            .chain(processes.map(|dir| (of_process(&dir), dir)))
            .filter_map(|(value, dir)| Some((dir, value?)))
            .collect()
    }

    /// Added up by app (one may have several cgroups), the largest first.
    fn top(&self, values: HashMap<PathBuf, u64>) -> Vec<(String, u64)> {
        let mut apps = BTreeMap::<String, u64>::new();
        for (dir, value) in values {
            let name = if dir.starts_with(&self.proc) {
                procs::app_name_of_process(&dir, &self.known)
            } else {
                procs::app_name(&name_of(&dir), &self.known)
            };
            if let Some(name) = name {
                *apps.entry(name).or_default() += value;
            }
        }
        let mut apps: Vec<_> = apps.into_iter().collect();
        apps.sort_by_key(|(_, value)| std::cmp::Reverse(*value));
        apps.truncate(TOP_APPS);
        apps
    }

    /// Microseconds of CPU time since the start.
    fn cpu_time(&self) -> HashMap<PathBuf, u64> {
        self.each(
            |dir| field(&read(dir.join("cpu.stat"))?, "usage_usec"),
            |dir| process_cpu_time(&read(dir.join("stat"))?),
        )
    }

    fn memory(&self) -> Vec<AppMemory> {
        let used = self.each(
            |dir| {
                let current = read_num(dir.join("memory.current"))?;
                Some(without_files(current, &read(dir.join("memory.stat"))?))
            },
            |dir| meminfo(&read(dir.join("status"))?, "RssAnon:"),
        );
        self.top(used)
            .into_iter()
            .map(|(name, bytes)| AppMemory { name, bytes })
            .collect()
    }
}

/// The cgroup of the service manager of user `uid`, if a process in `cgroup` (`/proc/<pid>/cgroup`)
/// was started by it.
fn manager_of(cgroup: &str, uid: u32) -> Option<PathBuf> {
    let path = cgroup.lines().find_map(|l| l.strip_prefix("0::/"))?;
    let manager = format!("user@{uid}.service");
    let (above, _) = path.split_once(&manager)?;
    Some(Path::new("/sys/fs/cgroup").join(above).join(manager))
}

/// User and system time in `/proc/<pid>/stat`, in microseconds. The kernel gives it in 1/100 s.
fn process_cpu_time(stat: &str) -> Option<u64> {
    // The name before it may have spaces and parentheses.
    let after = stat[stat.rfind(')')? + 1..].split_whitespace();
    let ticks: Vec<u64> = after.skip(11).take(2).flat_map(str::parse).collect();
    (ticks.len() == 2).then(|| ticks.iter().sum::<u64>() * 10_000)
}

/// `key value` lines of a cgroup file.
fn field(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))?
        .parse()
        .ok()
}

/// What a cgroup has in memory, less the files the kernel keeps cached for it.
fn without_files(current: u64, stat: &str) -> u64 {
    let file = |key| field(stat, key).unwrap_or(0);
    current.saturating_sub(file("active_file") + file("inactive_file"))
}

// ---- CPU ----

pub struct CpuReader {
    /// The CPU numbers of each core's threads.
    cores: Vec<Vec<usize>>,
    /// Where the package power is.
    apu: Option<PathBuf>,
    apps: Option<Apps>,
    before: Option<CpuTimes>,
}

struct CpuTimes {
    at: Instant,
    threads: HashMap<usize, Ticks>,
    apps: HashMap<PathBuf, u64>,
}

/// `/proc/stat` ticks since boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Ticks {
    idle: u64,
    total: u64,
}

impl CpuReader {
    fn new() -> Self {
        Self {
            cores: read_cores(Path::new(CPUS)),
            apu: apu_hwmon(),
            apps: Apps::new(),
            before: None,
        }
    }

    fn read(&mut self) -> Option<CpuDetail> {
        let now = CpuTimes {
            at: Instant::now(),
            threads: parse_stat(&read("/proc/stat")?),
            apps: self.apps.as_ref().map(Apps::cpu_time).unwrap_or_default(),
        };
        let thread = |before: &CpuTimes, cpu: usize| {
            let (a, b) = (before.threads.get(&cpu)?, now.threads.get(&cpu)?);
            Some(Thread {
                load_pct: load(*a, *b),
                ghz: read_num::<f64>(format!("{CPUS}/cpu{cpu}/cpufreq/scaling_cur_freq"))
                    .map(|khz| khz / 1e6),
            })
        };
        let detail = self.before.as_ref().map(|before| CpuDetail {
            cores: self
                .cores
                .iter()
                .map(|cpus| Core {
                    threads: cpus.iter().filter_map(|&c| thread(before, c)).collect(),
                })
                // Switched off since the tile was opened.
                .filter(|core| !core.threads.is_empty())
                .collect(),
            package_w: self.apu.as_deref().and_then(package_power),
            apps: self.apps.as_ref().map(|a| app_loads(a, before, &now)),
        });
        self.before = Some(now);
        detail
    }
}

fn app_loads(apps: &Apps, before: &CpuTimes, now: &CpuTimes) -> Vec<AppCpu> {
    let available = (now.at - before.at).as_secs_f64() * 1e6 * now.threads.len() as f64;
    apps.top(cpu_time_between(&before.apps, &now.apps))
        .into_iter()
        .map(|(name, usec)| AppCpu {
            name,
            load_pct: (usec as f64 / available.max(1.0) * 100.0).min(100.0),
        })
        .filter(|app| app.load_pct >= 0.1)
        .collect()
}

/// A cgroup or process that is new has used all its time since.
fn cpu_time_between(
    before: &HashMap<PathBuf, u64>,
    now: &HashMap<PathBuf, u64>,
) -> HashMap<PathBuf, u64> {
    now.iter()
        .map(|(dir, usec)| {
            let before = before.get(dir).copied().unwrap_or(0);
            (dir.clone(), usec.saturating_sub(before))
        })
        .collect()
}

/// The online CPUs by core, in the kernel's order. `root`: [`CPUS`].
fn read_cores(root: &Path) -> Vec<Vec<usize>> {
    let mut cores = BTreeMap::<usize, Vec<usize>>::new();
    for dir in dirs(root) {
        let Some(cpu) = name_of(&dir)
            .strip_prefix("cpu")
            .and_then(|n| n.parse::<usize>().ok())
        else {
            continue;
        };
        // "0-1" or "0,8": every thread of a core names the same first one.
        let first = read(dir.join("topology/thread_siblings_list")).and_then(|list| {
            let digits = list.split(['-', ',']).next()?;
            digits.parse::<usize>().ok()
        });
        if let Some(first) = first {
            cores.entry(first).or_default().push(cpu);
        }
    }
    let mut cores: Vec<_> = cores.into_values().collect();
    cores.iter_mut().for_each(|cpus| cpus.sort_unstable());
    cores
}

/// The `cpuN` lines of `/proc/stat`.
fn parse_stat(stat: &str) -> HashMap<usize, Ticks> {
    stat.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let cpu = words.next()?.strip_prefix("cpu")?.parse().ok()?;
            // Up to steal: guest time is part of user time.
            let v: Vec<u64> = words.take(8).filter_map(|w| w.parse().ok()).collect();
            (v.len() >= 5).then(|| {
                let ticks = Ticks {
                    idle: v[3] + v[4],
                    total: v.iter().sum(),
                };
                (cpu, ticks)
            })
        })
        .collect()
}

fn load(before: Ticks, now: Ticks) -> f64 {
    let total = now.total.saturating_sub(before.total);
    let idle = now.idle.saturating_sub(before.idle).min(total);
    100.0 * (total - idle) as f64 / total.max(1) as f64
}

/// The hwmon directory of a processor's integrated Radeon. Only there amdgpu reports the voltage of
/// the memory controller (`vddnb`), and only there its power is the processor's.
fn apu_hwmon() -> Option<PathBuf> {
    dirs(Path::new(paths::HWMON_ROOT)).into_iter().find(|dir| {
        let is = |attr: &str, value: &str| read(dir.join(attr)).as_deref() == Some(value);
        is("name", "amdgpu") && is("in1_label", "vddnb")
    })
}

fn package_power(apu: &Path) -> Option<f64> {
    if !is_awake(&apu.join("device")) {
        return None;
    }
    // The second one in older kernels.
    let microwatts: f64 = ["power1_input", "power1_average"]
        .iter()
        .find_map(|attr| read_num(apu.join(attr)))?;
    (microwatts > 0.0).then_some(microwatts / 1e6)
}

// ---- integrated GPU ----

fn read_igpu(hwmon: &Path, name: Option<String>) -> Igpu {
    let dev = hwmon.join("device");
    if !is_awake(&dev) {
        return Igpu {
            name,
            ..Igpu::default()
        };
    }
    let memory = |kind: &str| {
        Some(Usage {
            used: read_num(dev.join(format!("mem_info_{kind}_used")))?,
            total: read_num(dev.join(format!("mem_info_{kind}_total")))?,
        })
    };
    Igpu {
        name,
        load_pct: read_num(dev.join("gpu_busy_percent")),
        core_mhz: read_num::<u64>(hwmon.join("freq1_input")).map(|hz| (hz / 1_000_000) as u32),
        temp_c: celsius(hwmon.join("temp1_input")),
        reserved: memory("vram"),
        shared: memory("gtt"),
    }
}

// ---- memory ----

/// `/proc/meminfo`, with the same sums as `free`.
fn parse_memory(info: &str) -> Option<MemoryDetail> {
    let get = |key| meminfo(info, key);
    let (total, available) = (get("MemTotal:")?, get("MemAvailable:")?);
    let cache = ["Buffers:", "Cached:", "SReclaimable:"];
    let swap_total = get("SwapTotal:").filter(|total| *total > 0);
    Some(MemoryDetail {
        used: total.saturating_sub(available),
        cache: cache.into_iter().filter_map(get).sum(),
        available,
        swap: swap_total.map(|total| Usage {
            used: total.saturating_sub(get("SwapFree:").unwrap_or(total)),
            total,
        }),
        ..MemoryDetail::default()
    })
}

/// The installed memory modules, if udev knows them.
pub fn read_modules() -> Vec<MemoryModule> {
    read(DMI_PROPERTIES).map_or_else(Vec::new, |t| parse_modules(&t))
}

/// The modules in the udev database's `MEMORY_DEVICE_<n>_*` properties. Empty slots have no size.
fn parse_modules(properties: &str) -> Vec<MemoryModule> {
    let get = |n: u32, key: &str| {
        let key = format!("E:MEMORY_DEVICE_{n}_{key}=");
        let value = properties
            .lines()
            .find_map(|l| l.strip_prefix(&key))?
            .trim();
        (!value.is_empty() && !["Unknown", "Not Specified"].contains(&value))
            .then(|| value.to_owned())
    };
    let speed = |n, key| get(n, key)?.parse().ok();
    let slots = properties
        .lines()
        .filter_map(|l| l.strip_prefix("E:MEMORY_ARRAY_NUM_DEVICES="))
        .find_map(|n| n.trim().parse().ok())
        .unwrap_or(8u32);
    (0..slots.min(64))
        .filter_map(|n| {
            Some(MemoryModule {
                size: get(n, "SIZE")?.parse().ok().filter(|size| *size > 0)?,
                kind: get(n, "TYPE"),
                speed: speed(n, "CONFIGURED_SPEED_MTS").or_else(|| speed(n, "SPEED_MTS")),
                maker: get(n, "MANUFACTURER"),
            })
        })
        .collect()
}

/// DDR5 modules have a sensor of their own. Their bus addresses follow the slots.
fn module_temps(hwmon: &Path) -> Vec<f64> {
    let mut sensors: Vec<(String, f64)> = dirs(hwmon)
        .iter()
        .filter(|dir| read(dir.join("name")).as_deref() == Some("spd5118"))
        .filter_map(|dir| {
            let address = fs::canonicalize(dir.join("device")).ok()?;
            Some((name_of(&address), celsius(dir.join("temp1_input"))?))
        })
        .collect();
    sensors.sort_by(|a, b| a.0.cmp(&b.0));
    sensors.into_iter().map(|(_, celsius)| celsius).collect()
}

// ---- storage ----

#[derive(Default)]
pub struct StorageReader {
    before: Option<(Instant, HashMap<String, Transferred>)>,
    health: HashMap<String, Health>,
    health_read: Option<Instant>,
}

/// Sectors since boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Transferred {
    read: u64,
    written: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Health {
    power_on_hours: Option<u64>,
    warnings: Option<Vec<DriveWarning>>,
}

impl StorageReader {
    fn read(&mut self) -> Option<StorageDetail> {
        let drives = drives(Path::new(BLOCK));
        let now = Instant::now();
        let transferred: HashMap<String, Transferred> = drives
            .iter()
            .filter_map(|dir| Some((name_of(dir), parse_block_stat(&read(dir.join("stat"))?)?)))
            .collect();
        let (then, before) = self.before.replace((now, transferred.clone()))?;
        if self.health_read.is_none_or(|t| t.elapsed() >= HEALTH_EVERY) {
            self.health_read = Some(now);
            self.health = read_health(drives.iter().map(|dir| name_of(dir)).collect());
        }
        let seconds = (now - then).as_secs_f64().max(f64::EPSILON);
        let speed = |now: u64, before: u64| now.saturating_sub(before) as f64 * SECTOR / seconds;
        let drives = drives
            .iter()
            .map(|dir| {
                let name = name_of(dir);
                let now = transferred.get(&name).copied().unwrap_or_default();
                // Just plugged in: no speed yet.
                let before = before.get(&name).copied().unwrap_or(now);
                let health = self.health.get(&name).cloned().unwrap_or_default();
                Drive {
                    model: read(dir.join("device/model")).filter(|m| !m.is_empty()),
                    size: read_num::<u64>(dir.join("size")).unwrap_or(0) * SECTOR as u64,
                    temp_c: drive_temp(&dir.join("device")),
                    read: speed(now.read, before.read),
                    written: speed(now.written, before.written),
                    power_on_hours: health.power_on_hours,
                    warnings: health.warnings,
                    name,
                }
            })
            .collect();
        Some(StorageDetail { drives })
    }
}

/// The drives among the block devices of `root` ([`BLOCK`]), those with a device behind them: not
/// loop devices, zram or mapped ones. Hidden are the paths to an NVMe drive with several.
fn drives(root: &Path) -> Vec<PathBuf> {
    dirs(root)
        .into_iter()
        .filter(|dir| dir.join("device").exists())
        .filter(|dir| read(dir.join("hidden")).as_deref() != Some("1"))
        .filter(|dir| read_num::<u64>(dir.join("size")).is_some_and(|size| size > 0))
        .collect()
}

/// `/sys/block/<drive>/stat`: the third and the seventh number are sectors read and written.
fn parse_block_stat(stat: &str) -> Option<Transferred> {
    let v: Vec<u64> = stat
        .split_whitespace()
        .filter_map(|w| w.parse().ok())
        .collect();
    Some(Transferred {
        read: *v.get(2)?,
        written: *v.get(6)?,
    })
}

/// The temperature of the drive with this `device` link. That of an NVMe drive with several paths is
/// the subsystem, with the controllers below it.
fn drive_temp(device: &Path) -> Option<f64> {
    controller_temp(device).or_else(|| {
        dirs(device)
            .iter()
            .filter(|dir| name_of(dir).starts_with("nvme"))
            .find_map(|dir| controller_temp(dir))
    })
}

/// From the drive's hwmon device (nvme, drivetemp), which is the controller's child or one level
/// further down. Not while the controller sleeps.
fn controller_temp(device: &Path) -> Option<f64> {
    if !is_awake(device) || !is_awake(&device.join("device")) {
        return None;
    }
    let hwmon = [device.to_owned(), device.join("hwmon")]
        .iter()
        .flat_map(|dir| dirs(dir))
        .find(|dir| name_of(dir).starts_with("hwmon") && dir.join("temp1_input").exists())?;
    celsius(hwmon.join("temp1_input"))
}

/// What UDisks2 knows about the NVMe drives from its own regular looks. It is never asked to look
/// now, nor started for this. When it hangs, on a failing drive for example, this ends with the first
/// question it does not answer.
fn read_health(drives: Vec<String>) -> HashMap<String, Health> {
    let health = zbus::block_on(async {
        let bus = display::system_bus().await?;
        let owner = zbus::fdo::DBusProxy::new(&bus).await?;
        let mut health = HashMap::new();
        if !owner.name_has_owner(UDISKS.try_into()?).await? {
            return Ok(health);
        }
        let start = Instant::now();
        for drive in drives {
            // Not an NVMe drive, most likely.
            if let Ok(found) = drive_health(&bus, &drive).await {
                health.insert(drive, found);
            }
            if start.elapsed() >= display::CALL_LIMIT {
                tracing::debug!("UDisks2 does not answer");
                break;
            }
        }
        zbus::Result::Ok(health)
    });
    health.unwrap_or_else(|err| {
        tracing::debug!("UDisks2: {err}");
        HashMap::new()
    })
}

const UDISKS: &str = "org.freedesktop.UDisks2";

/// Without a cache every property is a Get of its own. GetAll would bring the serial number along.
async fn udisks(
    bus: &zbus::Connection,
    path: String,
    interface: &'static str,
) -> zbus::Result<zbus::Proxy<'static>> {
    zbus::proxy::Builder::new(bus)
        .destination(UDISKS)
        .path(path)
        .interface(interface)
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

async fn drive_health(bus: &zbus::Connection, drive: &str) -> zbus::Result<Health> {
    let block = format!("/org/freedesktop/UDisks2/block_devices/{drive}");
    let block = udisks(bus, block, "org.freedesktop.UDisks2.Block").await?;
    let drive: OwnedObjectPath = block.get_property("Drive").await?;
    let nvme = "org.freedesktop.UDisks2.NVMe.Controller";
    let nvme = udisks(bus, drive.to_string(), nvme).await?;
    if nvme.get_property::<u64>("SmartUpdated").await? == 0 {
        return Ok(Health::default());
    }
    let warnings: Vec<String> = nvme.get_property("SmartCriticalWarning").await?;
    Ok(Health {
        power_on_hours: nvme.get_property("SmartPowerOnHours").await.ok(),
        warnings: Some(warnings.iter().map(|w| parse_warning(w)).collect()),
    })
}

fn parse_warning(name: &str) -> DriveWarning {
    match name {
        "spare" => DriveWarning::Spare,
        "temperature" => DriveWarning::Temperature,
        "degraded" => DriveWarning::Degraded,
        "readonly" | "pmr_readonly" => DriveWarning::ReadOnly,
        "volatile_mem" => DriveWarning::MemoryBackup,
        _ => DriveWarning::Other,
    }
}

// ---- fans and power ----

/// From the hwmon device of our kernel module.
fn read_fans(sysfs: &Sysfs) -> FansDetail {
    let Some(dir) = sysfs.find_hwmon() else {
        return FansDetail::default();
    };
    FansDetail {
        cpu_c: celsius(dir.join("temp1_input")),
        gpu_c: celsius(dir.join("temp2_input")),
        full_speed: core_read::read_bool(&dir.join("fan_fullspeed")),
        top_rpm: None,
    }
}

/// The battery's energy and voltage. Blocking, like everything here.
pub fn read_power(sysfs: &Sysfs) -> PowerDetail {
    let Some(dir) = sysfs.battery_dir() else {
        return PowerDetail::default();
    };
    let num = |name: &str| read_num::<f64>(dir.join(name)).filter(|v| *v > 0.0);
    // energy_* is in µWh. Batteries that count charge (µAh) instead are converted with their
    // design voltage, as UPower does.
    let design_v = num("voltage_min_design").map(|uv| uv / 1e6);
    let wh = |energy: &str, charge: &str| {
        num(energy)
            .map(|uwh| uwh / 1e6)
            .or_else(|| Some(num(charge)? / 1e6 * design_v?))
    };
    PowerDetail {
        energy_wh: wh("energy_now", "charge_now"),
        full_wh: wh("energy_full", "charge_full"),
        design_wh: wh("energy_full_design", "charge_full_design"),
        voltage_v: num("voltage_now").map(|uv| uv / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory with `files`, removed when dropped.
    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let dir =
                std::env::temp_dir().join(format!("legion-control-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for (path, text) in files {
                let path = dir.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            Self(dir)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn loads_of_the_threads() {
        // 82RG, the first lines of two readings.
        let before = parse_stat(
            "cpu  3459831 62934 631098 81137429 38160 0 39913 0 0 0\n\
             cpu0 217345 3476 45003 5046500 3224 0 28285 0 0 0\n\
             cpu1 161396 810 18426 5161868 1265 0 877 0 0 0\n\
             intr 428394247 140 77 0 0\n\
             ctxt 617751829\n",
        );
        assert_eq!(before.len(), 2);
        assert_eq!(before[&1].idle, 5_163_133);
        let now = parse_stat(
            "cpu0 217375 3476 45013 5046560 3224 0 28285 0 0 0\n\
             cpu1 161396 810 18426 5161968 1265 0 877 0 0 0\n",
        );
        assert_eq!(load(before[&0], now[&0]), 40.0);
        assert_eq!(load(before[&1], now[&1]), 0.0);
        // No time has passed, or the counters went back (the CPU was off).
        assert_eq!(load(now[&0], now[&0]), 0.0);
        assert_eq!(load(now[&0], before[&0]), 0.0);
        assert!(parse_stat("cpu0 1 2\ncpufreq 1 2 3 4 5\n").is_empty());
    }

    #[test]
    fn threads_by_core() {
        let list = |cpu: &str| format!("cpu{cpu}/topology/thread_siblings_list");
        let tree = Tree::new(
            "cores",
            &[
                (&list("0"), "0,2\n"),
                (&list("1"), "1,3\n"),
                (&list("2"), "0,2\n"),
                (&list("3"), "1,3\n"),
                (&list("10"), "10-11\n"),
                (&list("11"), "10-11\n"),
                // Switched off: no topology.
                ("cpu4/online", "0\n"),
                ("cpufreq/boost", "1\n"),
            ],
        );
        assert_eq!(read_cores(&tree.0), [[0, 2], [1, 3], [10, 11]]);
    }

    #[test]
    fn cpu_time_of_apps() {
        let stat = "usage_usec 13764100815\nuser_usec 12000000000\nsystem_usec 1764100815\n";
        assert_eq!(field(stat, "usage_usec"), Some(13_764_100_815));
        assert_eq!(field(stat, "usage"), None);

        let times = |list: &[(&str, u64)]| -> HashMap<PathBuf, u64> {
            list.iter().map(|(c, t)| (c.into(), *t)).collect()
        };
        let before = times(&[
            ("app-a-1.scope", 5_000_000),
            ("app-closed-2.scope", 9_000_000),
        ]);
        let now = times(&[("app-a-1.scope", 5_400_000), ("app-new-3.scope", 100_000)]);
        assert_eq!(
            cpu_time_between(&before, &now),
            times(&[("app-a-1.scope", 400_000), ("app-new-3.scope", 100_000)])
        );

        // 12.34 s in user space and 0.66 s in the kernel.
        let stat = "4242 (Web (Content)) S 1 2 3 0 -1 4194560 5 6 7 8 1234 66 99 98 20 0 21 0 5";
        assert_eq!(process_cpu_time(stat), Some(13_000_000));
        assert_eq!(process_cpu_time("4242 (sh) S 1 2"), None);
        assert_eq!(process_cpu_time(""), None);
    }

    #[test]
    fn apps_are_told_apart_where_the_service_manager_has_them() {
        let manager = |cgroup: &str| manager_of(cgroup, 1000);
        let user = "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service";
        for unit in [
            "app.slice/app-gnome-io.github.legioncontrol.LegionControl-5.scope",
            "session.slice/dbus.service",
        ] {
            let cgroup = format!("0::/user.slice/user-1000.slice/user@1000.service/{unit}");
            assert_eq!(manager(&cgroup).as_deref(), Some(Path::new(user)));
        }
        // Started by a desktop that does not use it, or over SSH; another hierarchy; a container.
        assert_eq!(
            manager("0::/user.slice/user-1000.slice/session-2.scope"),
            None
        );
        assert_eq!(manager("1:name=systemd:/user@1000.service/x"), None);
        assert_eq!(manager("0::/"), None);
    }

    #[test]
    fn apps_by_use() {
        let mut files = vec![];
        for (cgroup, current) in [
            // One app in two cgroups.
            ("app-com.google.Chrome-5.scope", "700000000"),
            ("app-gnome-com.google.Chrome-5.scope", "100000000"),
            ("app-gnome-org.example.Big-6.scope", "790000000"),
            ("app-gnome-org.example.Cached-7.scope", "900000000"),
            ("evolution-calendar-factory.service", "990000000"),
        ] {
            let cached = if cgroup.contains("Cached") {
                "450000000"
            } else {
                "0"
            };
            let stat = format!(
                "anon 123\nfile 900000000\ninactive_file {cached}\nactive_file {cached}\nshmem 5\n"
            );
            let cgroup = format!("app.slice/{cgroup}");
            files.push((format!("{cgroup}/memory.current"), current.to_owned()));
            files.push((format!("{cgroup}/memory.stat"), stat));
        }
        // Gone between listing and reading.
        files.push((
            "app.slice/app-gnome-org.example.Gone-8.scope/x".into(),
            String::new(),
        ));
        // What D-Bus started: itself, Files, a video opened there, and one that has just ended.
        let procs = "session.slice/dbus.service/cgroup.procs";
        files.push((procs.into(), "1\n2\n3\n4\n".into()));
        for (pid, kb) in [(1, 2400), (2, 100_000), (3, 750_000)] {
            let status = format!("Name:\tx\nVmRSS:\t 999999 kB\nRssAnon:\t  {kb} kB\n");
            files.push((format!("proc/{pid}/status"), status));
        }
        let files: Vec<_> = files.iter().map(|(p, t)| (&**p, &**t)).collect();
        let tree = Tree::new("apps", &files);
        for (pid, program) in [(1, "dbus-daemon"), (2, "nautilus"), (3, "vlc")] {
            let exe = tree.0.join(format!("proc/{pid}/exe"));
            std::os::unix::fs::symlink(format!("/usr/bin/{program}"), exe).unwrap();
        }
        let entry = |name: &str, command: &str| Entry {
            id: command.into(),
            name: name.into(),
            command: command.into(),
            shown: true,
        };
        let apps = Apps {
            manager: tree.0.clone(),
            proc: tree.0.join("proc"),
            known: vec![entry("Files", "nautilus"), entry("VLC", "vlc")],
        };
        let used: Vec<_> = apps
            .memory()
            .into_iter()
            .map(|a| (a.name, a.bytes))
            .collect();
        let expected = [
            ("Chrome", 800_000_000),
            ("Big", 790_000_000),
            ("VLC", 768_000_000),
            ("Files", 102_400_000),
            ("Cached", 0),
        ];
        assert_eq!(used, expected.map(|(n, b)| (n.to_owned(), b)));
        assert_eq!(
            apps.top(
                (0..9)
                    .map(|i| (format!("app-x{i}-1.scope").into(), i))
                    .collect()
            )
            .len(),
            5
        );
    }

    #[test]
    fn memory_adds_up_like_free() {
        // 82RG with 16 GB and zram; the sums are those of `free -b` at that moment.
        let info = "MemTotal:       15004316 kB\nMemFree:         2088464 kB\n\
                    MemAvailable:    6203152 kB\nBuffers:           89536 kB\n\
                    Cached:          4847268 kB\nSwapCached:         5736 kB\n\
                    SwapTotal:      24279032 kB\nSwapFree:       21918216 kB\n\
                    Shmem:            222160 kB\nSReclaimable:     328536 kB\n";
        let m = parse_memory(info).unwrap();
        assert_eq!(m.used, 8_801_164 * 1024);
        assert_eq!(m.available, 6_203_152 * 1024);
        assert_eq!(m.cache, (89_536 + 4_847_268 + 328_536) * 1024);
        assert_eq!(
            m.swap,
            Some(Usage {
                used: 2_360_816 * 1024,
                total: 24_279_032 * 1024
            })
        );
        let no_swap = info.replace("24279032", "0").replace("21918216", "0");
        assert_eq!(parse_memory(&no_swap).unwrap().swap, None);
        assert_eq!(parse_memory("MemTotal: 5 kB\n"), None);
    }

    #[test]
    fn modules_from_the_udev_database() {
        let udev = "I:6550353\n\
             E:ID_MODEL=Legion 5 Pro 16ARH7H\n\
             E:MEMORY_ARRAY_MAX_CAPACITY=68719476736\n\
             E:MEMORY_DEVICE_0_TOTAL_WIDTH=64\n\
             E:MEMORY_DEVICE_0_SIZE=8589934592\n\
             E:MEMORY_DEVICE_0_FORM_FACTOR=SODIMM\n\
             E:MEMORY_DEVICE_0_TYPE=DDR5\n\
             E:MEMORY_DEVICE_0_TYPE_DETAIL=Synchronous Unbuffered (Unregistered)\n\
             E:MEMORY_DEVICE_0_SPEED_MTS=5600\n\
             E:MEMORY_DEVICE_0_MANUFACTURER=Samsung\n\
             E:MEMORY_DEVICE_0_SERIAL_NUMBER=SECRET\n\
             E:MEMORY_DEVICE_0_CONFIGURED_SPEED_MTS=4800\n\
             E:MEMORY_DEVICE_1_PRESENT=0\n\
             E:MEMORY_DEVICE_1_LOCATOR=P0 CHANNEL B DIMM 0\n\
             E:MEMORY_DEVICE_2_SIZE=17179869184\n\
             E:MEMORY_DEVICE_2_TYPE=Unknown\n\
             E:MEMORY_DEVICE_2_SPEED_MTS=3200\n\
             E:MEMORY_DEVICE_2_MANUFACTURER=Not Specified\n\
             E:MEMORY_ARRAY_NUM_DEVICES=3\n";
        let modules = parse_modules(udev);
        assert_eq!(
            modules,
            [
                MemoryModule {
                    size: 8 << 30,
                    kind: Some("DDR5".into()),
                    speed: Some(4800),
                    maker: Some("Samsung".into()),
                },
                MemoryModule {
                    size: 16 << 30,
                    kind: None,
                    speed: Some(3200),
                    maker: None,
                },
            ]
        );
        assert!(!format!("{modules:?}").contains("SECRET"));
        assert!(parse_modules("E:ID_MODEL=x\n").is_empty());
    }

    #[test]
    fn what_a_drive_moved() {
        // nvme0n1 of the 82RG.
        let stat = " 1354972   523243 83278996   225240   617813   418653 88727170   989903        \
                    0   420291  1271858        0        0        0        0    30734    56714\n";
        assert_eq!(
            parse_block_stat(stat),
            Some(Transferred {
                read: 83_278_996,
                written: 88_727_170
            })
        );
        assert_eq!(parse_block_stat("1 2 3"), None);
        assert_eq!(parse_warning("spare"), DriveWarning::Spare);
        assert_eq!(parse_warning("something_new"), DriveWarning::Other);
    }

    #[test]
    fn a_drive_with_several_paths_is_one_drive() {
        let tree = Tree::new(
            "multipath",
            &[
                // The drive, below its subsystem, and the hidden path through the controller.
                ("block/nvme0n1/size", "2000409264\n"),
                ("block/nvme0n1/hidden", "0\n"),
                ("block/nvme0n1/device/nvme0/hwmon3/temp1_input", "41850\n"),
                (
                    "block/nvme0n1/device/nvme0/device/power/runtime_status",
                    "active\n",
                ),
                ("block/nvme0c0n1/size", "2000409264\n"),
                ("block/nvme0c0n1/hidden", "1\n"),
                ("block/nvme0c0n1/device/model", "x\n"),
                // A kernel without the attribute, a card reader without a card, a loop device.
                ("block/sda/size", "1000\n"),
                ("block/sda/device/model", "x\n"),
                ("block/sdb/size", "0\n"),
                ("block/sdb/device/model", "x\n"),
                ("block/loop0/size", "1000\n"),
            ],
        );
        let found = drives(&tree.0.join("block"));
        let names: Vec<_> = found.iter().map(|dir| name_of(dir)).collect();
        assert_eq!(names, ["nvme0n1", "sda"]);
        let device = found[0].join("device");
        assert_eq!(drive_temp(&device), Some(41.85));
        let status = device.join("nvme0/device/power/runtime_status");
        fs::write(status, "suspended\n").unwrap();
        assert_eq!(drive_temp(&device), None);
    }

    #[test]
    fn a_sleeping_drive_is_not_asked_for_its_temperature() {
        for (name, hwmon) in [("nvme", "hwmon3"), ("sata", "hwmon/hwmon3")] {
            let tree = Tree::new(
                name,
                &[
                    (&format!("{hwmon}/temp1_input"), "41850\n"),
                    ("device/power/runtime_status", "active\n"),
                ],
            );
            assert_eq!(drive_temp(&tree.0), Some(41.85), "{name}");
            fs::write(tree.0.join("device/power/runtime_status"), "suspended\n").unwrap();
            assert_eq!(drive_temp(&tree.0), None, "{name}");
        }
    }

    #[test]
    fn the_fans_follow_the_ec() {
        let hwmon = format!("{}/hwmon5", paths::HWMON_ROOT.trim_start_matches('/'));
        let dmi = |path: &str| path.trim_start_matches('/').to_owned();
        let tree = Tree::new(
            "fans",
            &[
                (&format!("{hwmon}/name"), "legion_control\n"),
                (&format!("{hwmon}/temp1_input"), "57000\n"),
                (&format!("{hwmon}/temp2_input"), "0\n"),
                (&format!("{hwmon}/fan_fullspeed"), "1\n"),
                (&dmi(paths::DMI_SYS_VENDOR), "LENOVO\n"),
                (&dmi(paths::DMI_PRODUCT_NAME), "82RG\n"),
            ],
        );
        let fans = read_fans(&Sysfs::new(&tree.0));
        assert_eq!((fans.cpu_c, fans.gpu_c), (Some(57.0), None));
        assert_eq!(fans.full_speed, Some(true));
        assert_eq!(read_fans(&Sysfs::new("/nowhere")), FansDetail::default());
        // Our kernel module bound where it was not tested (force=1): not read.
        fs::write(tree.0.join(dmi(paths::DMI_PRODUCT_NAME)), "82WM\n").unwrap();
        assert_eq!(read_fans(&Sysfs::new(&tree.0)), FansDetail::default());
    }

    /// Read-only, on a real laptop: prints the six details as the app would show them, and checks
    /// that a sleeping dedicated GPU has slept on.
    #[test]
    #[ignore = "reads this laptop"]
    fn live_details() {
        let sysfs = Sysfs::from_env();
        let mut dgpu = DgpuReader::new(sysfs.clone());
        let awake_ms =
            || -> Option<u64> { read_num(sysfs.dgpu_device()?.join("power/runtime_active_time")) };
        let (before, awake_before) = (sysfs.dgpu_power(), awake_ms());
        for tile in Tile::ALL {
            let start = Instant::now();
            let mut reader = Reader::new(tile, &sysfs);
            let opened = start.elapsed();
            let detail = reader.read(&mut dgpu).or_else(|| {
                std::thread::sleep(metrics::FIRST_TICK);
                reader.read(&mut dgpu)
            });
            let start = Instant::now();
            reader.read(&mut dgpu);
            println!(
                "{detail:#?}\n{tile:?}: opened in {opened:?}, read in {:?}",
                start.elapsed()
            );
            assert_eq!(detail.map(|d| d.tile()), Some(tile));
        }
        println!("{:#?}", metrics::read_disks());
        println!(
            "dGPU {before:?}, awake for {awake_before:?} ms; after: {:?} ms",
            awake_ms()
        );
        if before == legion_control_core::DgpuPower::Suspended {
            assert_eq!(awake_ms(), awake_before, "something woke the dGPU");
        }
    }
}
