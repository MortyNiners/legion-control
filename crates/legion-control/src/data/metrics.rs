//! Read-only system metrics, sampled on worker threads so the GTK main loop never waits on a
//! firmware-backed attribute (`platform_profile` and our hwmon device go through WMI and can
//! block for over a second while the EC switches modes) or on a slow filesystem.
//!
//! * `legion-metrics` (every second, or as chosen in Settings › Sensor refresh): CPU load
//!   (/proc/stat), clock (cpufreq) and temperature (k10temp/coretemp hwmon), memory
//!   (/proc/meminfo), battery, power source, the dGPU's PCI runtime-PM state (never NVML: it would
//!   wake the GPU) and, when our kernel module is loaded, fan RPM and the EC GPU temperature.
//!   On a machine type whose owner tested the fan speeds of `lenovo-wmi-other`
//!   (`Support::firmware_fans`, decided once) it reads those instead, only while the Dashboard or
//!   the Performance page can be seen, and each file at most every 5 seconds
//!   ([`super::firmware_fans`]).
//!   While the daemon is not running it also reads the current settings and capabilities,
//!   read-only, through [`legion_control_core::read::Sysfs`], the same code the daemon uses. The
//!   thermal mode is a firmware call: without our kernel module it is read every
//!   [`MODE_INTERVAL`] only (docs/ARCHITECTURE.md, safety rule 12).
//! * `legion-disks` (every ten seconds): `statfs` of the local filesystems, so a hung mount only
//!   stalls the Storage card.
//!
//! Results reach the main loop as [`MetricsEvent`]s through an unbounded channel. The threads end
//! by themselves once the receiver is gone.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

use futures_channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use gtk::{gio, prelude::*};
use legion_control_core::{
    BatteryInfo, Capabilities, DgpuPower, GpuBootMode, GpuMode, PowerSource, State, ids, paths,
    profiles::{self, MODE_INTERVAL, ModeReading},
    read::{self, Sysfs},
    support,
};

use super::{
    CpuMetrics, DeviceInfo, DiskInfo, MemoryInfo,
    details::read_modules,
    due,
    firmware_fans::{self, FanViews, FirmwareFan},
};
use crate::pages::settings;

pub const DEFAULT_REFRESH: Duration = Duration::from_secs(1);
/// CPU load needs two /proc/stat readings; the second one comes this early.
pub(super) const FIRST_TICK: Duration = Duration::from_millis(250);
const DISK_INTERVAL: Duration = Duration::from_secs(10);
/// Local capabilities are re-read this often while the daemon is not running, to notice a kernel
/// module being loaded.
const CAPS_EVERY: Duration = Duration::from_secs(10);
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

pub(super) fn read(path: impl AsRef<Path>) -> Option<String> {
    read::read_trimmed(path.as_ref())
}

pub(super) fn read_num<T: std::str::FromStr>(path: impl AsRef<Path>) -> Option<T> {
    read(path)?.parse().ok()
}

pub enum MetricsEvent {
    /// The saved interval. Sent once, first.
    Refresh(Duration),
    /// Sent once, before the first sample.
    Device(DeviceInfo),
    Sample(Box<Sample>),
    Disks(Vec<DiskInfo>),
}

/// One sample of everything the dashboard shows that does not come from the daemon.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub cpu: CpuMetrics,
    pub memory: Option<MemoryInfo>,
    pub battery: BatteryInfo,
    /// On a charger, any kind.
    pub ac_online: Option<bool>,
    /// Minutes to full (charging) or to empty (discharging).
    pub minutes: Option<u32>,
    pub dgpu: DgpuPower,
    /// `None` when the `legion_control` hwmon device is absent (driver not loaded).
    pub fans: Option<[u32; 2]>,
    /// The fans of `lenovo-wmi-other` where its owner tested them, while a page that shows them
    /// can be seen; empty without the kernel's device.
    pub firmware_fans: Option<Vec<FirmwareFan>>,
    pub ec_gpu_temp: Option<f64>,
    /// Settings read from sysfs; only while the daemon is not running.
    pub local_state: Option<State>,
    /// Capabilities judged from sysfs; only while the daemon is not running, and not every tick.
    pub local_caps: Option<Capabilities>,
}

/// Takes a new interval between two samples.
pub type Handle = Sender<Duration>;

/// Starts the sampling threads. `daemon_running` tells them whether the daemon currently
/// provides settings and capabilities (then sysfs settings are not read at all); `fan_views`
/// whether a page that shows the fans of the firmware can be seen.
pub fn spawn(
    daemon_running: Arc<AtomicBool>,
    fan_views: FanViews,
) -> (Handle, UnboundedReceiver<MetricsEvent>) {
    let (tx, rx) = mpsc::unbounded();
    let (handle, changes) = channel();
    let disks_tx = tx.clone();
    thread::Builder::new()
        .name("legion-metrics".into())
        .spawn(move || sample_loop(&tx, &changes, &daemon_running, fan_views))
        .expect("spawning the metrics thread");
    thread::Builder::new()
        .name("legion-disks".into())
        .spawn(move || {
            while disks_tx
                .unbounded_send(MetricsEvent::Disks(read_disks()))
                .is_ok()
            {
                thread::sleep(DISK_INTERVAL);
            }
        })
        .expect("spawning the disk thread");
    (handle, rx)
}

fn sample_loop(
    tx: &UnboundedSender<MetricsEvent>,
    changes: &Receiver<Duration>,
    daemon_running: &AtomicBool,
    fan_views: FanViews,
) {
    let mut every = settings::sensor_refresh();
    let sysfs = Sysfs::from_env();
    let start = [
        MetricsEvent::Refresh(every),
        MetricsEvent::Device(device_info(&sysfs)),
    ];
    for event in start {
        if tx.unbounded_send(event).is_err() {
            return;
        }
    }
    let mut sampler = Sampler::new(sysfs, fan_views);
    let mut due_at = Instant::now();
    for tick in 0u64.. {
        let sample = sampler.sample(daemon_running.load(Ordering::Relaxed));
        if tx
            .unbounded_send(MetricsEvent::Sample(Box::new(sample)))
            .is_err()
        {
            return;
        }
        let first = (tick == 0).then_some(FIRST_TICK);
        let Some(next) = wait(changes, due_at, first, &mut every) else {
            return;
        };
        due_at = next;
    }
}

/// Waits until the sample after the one of `last` is due: `first` later, else `every` later, also
/// when `every` changes meanwhile. Returns when it was due, `None` once the app is gone.
fn wait(
    changes: &Receiver<Duration>,
    last: Instant,
    first: Option<Duration>,
    every: &mut Duration,
) -> Option<Instant> {
    loop {
        let next = last + first.unwrap_or(*every);
        let now = Instant::now();
        match changes.recv_timeout(next.saturating_duration_since(now)) {
            Ok(new) => *every = new,
            // A read that blocked for longer than a tick just delays the next one.
            Err(RecvTimeoutError::Timeout) => return Some(next.max(now)),
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// A hwmon directory found by its `name`, re-validated on every use: hwmon indices change when
/// a driver is reloaded and can be reused by another device.
struct Hwmon {
    /// `/sys/class/hwmon`, or its copy in a fake tree.
    root: PathBuf,
    names: &'static [&'static str],
    dir: Option<PathBuf>,
}

impl Hwmon {
    fn new(root: PathBuf, names: &'static [&'static str]) -> Self {
        Self {
            root,
            names,
            dir: None,
        }
    }

    fn dir(&mut self) -> Option<&Path> {
        let valid =
            |dir: &Path| read(dir.join("name")).is_some_and(|n| self.names.contains(&n.as_str()));
        if !self.dir.as_deref().is_some_and(valid) {
            self.dir = self.names.iter().find_map(|n| find_hwmon(&self.root, n));
        }
        self.dir.as_deref()
    }
}

struct Sampler {
    sysfs: Sysfs,
    prev_cpu: Option<(u64, u64)>,
    cpu_temp: Hwmon,
    legion: Hwmon,
    /// Our kernel module may be used on this machine type: only then is its hwmon device read,
    /// also when it was bound elsewhere with `force=1` (decided once, from DMI).
    module: bool,
    /// The hwmon device of `lenovo-wmi-other`, only where the owner of this machine type tested
    /// its fan speeds (decided once, from the support list).
    firmware: Option<Hwmon>,
    /// Whether a page that shows those can be seen.
    fan_views: FanViews,
    cpufreq: Vec<PathBuf>,
    installed_memory: Option<u64>,
    /// Last reading of the local capabilities; `None` while the daemon runs.
    caps_read: Option<Instant>,
    /// The thermal mode read last while the daemon does not run, and when; `None` while it runs.
    mode_read: Option<(Instant, ModeReading)>,
}

impl Sampler {
    fn new(sysfs: Sysfs, fan_views: FanViews) -> Self {
        let cpufreq = fs::read_dir("/sys/devices/system/cpu")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join("cpufreq/scaling_cur_freq"))
            .filter(|p| p.exists())
            .collect();
        // Our module's device belongs with the interfaces a fake tree replaces.
        let legion = Hwmon::new(sysfs.path(paths::HWMON_ROOT), &[ids::HWMON_NAME]);
        let module = sysfs.module_in_use();
        let firmware = sysfs
            .support()
            .firmware_fans()
            .then(|| Hwmon::new(sysfs.path(paths::HWMON_ROOT), &[firmware_fans::CHIP]));
        Self {
            sysfs,
            prev_cpu: None,
            // k10temp temp1 is Tctl on AMD; coretemp temp1 is the package sensor on Intel.
            cpu_temp: Hwmon::new(
                paths::HWMON_ROOT.into(),
                &["k10temp", "zenpower", "coretemp"],
            ),
            legion,
            module,
            firmware,
            fan_views,
            cpufreq,
            installed_memory: installed_memory(),
            caps_read: None,
            mode_read: None,
        }
    }

    fn sample(&mut self, daemon_running: bool) -> Sample {
        // Settings are firmware-backed reads; with the daemon running they come from it instead.
        let local_state = if daemon_running {
            self.mode_read = None;
            None
        } else {
            let mode = self.local_mode(Instant::now());
            Some(self.sysfs.state_with(mode))
        };
        let local_caps = if daemon_running {
            self.caps_read = None;
            None
        } else {
            due(self.caps_read, CAPS_EVERY).then(|| {
                self.caps_read = Some(Instant::now());
                self.sysfs.capabilities()
            })
        };

        // Not `ac_online`, which is the adapter's own input: a USB-C charger may have another.
        let (battery, source, dgpu) = match &local_state {
            Some(state) => (state.battery.clone(), state.power_source, state.dgpu),
            None => (
                self.sysfs.battery(),
                self.sysfs.power_source(),
                self.sysfs.dgpu_power(),
            ),
        };
        let charging = battery.status.as_deref() == Some("Charging");
        let discharging = battery.status.as_deref() == Some("Discharging");
        let minutes = (charging || discharging)
            .then(|| self.battery_minutes(charging))
            .flatten();

        let (fans, ec_gpu_temp) = self.legion_sensors();
        let firmware_fans = self.firmware_fans();
        Sample {
            cpu: CpuMetrics {
                temp_c: self
                    .cpu_temp
                    .dir()
                    .and_then(|d| read_num::<f64>(d.join("temp1_input")))
                    .map(|m| m / 1000.0),
                freq_ghz: self.cpu_freq(),
                load_pct: self.cpu_load(),
            },
            memory: read_memory(self.installed_memory),
            battery,
            ac_online: source.map(|s| s == PowerSource::PluggedIn),
            minutes,
            dgpu,
            fans,
            firmware_fans,
            ec_gpu_temp,
            local_state,
            local_caps,
        }
    }

    /// The thermal mode while the daemon does not run: with our kernel module (the 82RG) at
    /// every sample; elsewhere every [`MODE_INTERVAL`], since each read is a firmware
    /// call. The first sample after the daemon stopped reads it.
    fn local_mode(&mut self, now: Instant) -> ModeReading {
        let module = self.module && self.legion.dir().is_some();
        match self.mode_read {
            Some((at, mode)) if !module && now.saturating_duration_since(at) < MODE_INTERVAL => {
                mode
            }
            _ => {
                let mode = self.sysfs.mode_reading();
                self.mode_read = Some((now, mode));
                mode
            }
        }
    }

    /// Fan RPM (channels 1, 2) and the EC GPU temperature (channel 2) of our hwmon device.
    fn legion_sensors(&mut self) -> (Option<[u32; 2]>, Option<f64>) {
        if !self.module {
            return (None, None);
        }
        let Some(dir) = self.legion.dir() else {
            return (None, None);
        };
        let fans = read_num(dir.join("fan1_input")).zip(read_num(dir.join("fan2_input")));
        let gpu_temp = read_num::<f64>(dir.join("temp2_input"))
            .map(|m| m / 1000.0)
            .filter(|t| *t > 0.0);
        if fans.is_none() {
            // Validate the directory again next time instead of trusting a stale path.
            self.legion.dir = None;
        }
        (fans.map(|(a, b)| [a, b]), gpu_temp)
    }

    /// The fans of `lenovo-wmi-other`: only where they were tested and only while a page that shows
    /// them can be seen. Empty without the device; without a value while it sleeps, which the
    /// Dashboard and the Performance page show as "can't be read" and the System page as
    /// "sleeping" (a WMI device's parents are not runtime-suspended in practice).
    fn firmware_fans(&mut self) -> Option<Vec<FirmwareFan>> {
        let hwmon = self.firmware.as_mut()?;
        if !self.fan_views.any() {
            return None;
        }
        let Some(dir) = hwmon.dir() else {
            return Some(Vec::new());
        };
        // Some drivers wake the hardware to answer.
        if fs::canonicalize(dir).is_ok_and(|device| firmware_fans::parent_suspended(&device)) {
            return Some(firmware_fans::read_fans(dir, |_| None));
        }
        Some(firmware_fans::read_fans(dir, firmware_fans::read_shared))
    }

    /// Minutes until full (charging) or empty (discharging), from energy and power draw.
    fn battery_minutes(&self, charging: bool) -> Option<u32> {
        let dir = self.sysfs.battery_dir()?;
        let now = read_num::<f64>(dir.join("energy_now"))?;
        let full = read_num::<f64>(dir.join("energy_full"))?;
        let power = read_num::<f64>(dir.join("power_now")).filter(|p| *p > 0.0)?;
        let hours = if charging {
            (full - now).max(0.0) / power
        } else {
            now / power
        };
        Some((hours * 60.0).round() as u32)
    }

    fn cpu_load(&mut self) -> Option<f64> {
        let stat = read("/proc/stat")?;
        let line = stat.lines().next()?;
        let v: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .take(8)
            .filter_map(|x| x.parse().ok())
            .collect();
        if v.len() < 5 {
            return None;
        }
        let idle = v[3] + v[4];
        let total: u64 = v.iter().sum();
        let (pi, pt) = self.prev_cpu.replace((idle, total))?;
        let dt = total.saturating_sub(pt);
        (dt > 0).then(|| 100.0 * (1.0 - idle.saturating_sub(pi) as f64 / dt as f64))
    }

    fn cpu_freq(&self) -> Option<f64> {
        let khz: Vec<f64> = self.cpufreq.iter().filter_map(read_num::<f64>).collect();
        (!khz.is_empty()).then(|| khz.iter().sum::<f64>() / khz.len() as f64 / 1e6)
    }
}

fn find_hwmon(root: &Path, name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs.into_iter()
        .find(|p| read(p.join("name")).as_deref() == Some(name))
}

/// A line of `/proc/meminfo`, in bytes. `key` ends with the colon.
pub(super) fn meminfo(info: &str, key: &str) -> Option<u64> {
    info.lines()
        .find(|l| l.starts_with(key))?
        .split_whitespace()
        .nth(1)?
        .parse::<u64>()
        .ok()
        .map(|kb| kb * 1024)
}

fn read_memory(installed: Option<u64>) -> Option<MemoryInfo> {
    let info = read("/proc/meminfo")?;
    let total = meminfo(&info, "MemTotal:")?;
    let available = meminfo(&info, "MemAvailable:")?;
    Some(MemoryInfo {
        used_bytes: total.saturating_sub(available),
        total_bytes: total,
        installed_bytes: installed.filter(|i| *i >= total),
    })
}

/// Installed RAM, which the user knows from the spec sheet. `MemTotal` is smaller: the firmware's
/// part, the integrated GPU's carve-out and what the kernel sets aside at start-up are taken off.
pub fn installed_memory() -> Option<u64> {
    let usable = meminfo(&read("/proc/meminfo")?, "MemTotal:")?;
    let modules = read_modules().iter().map(|module| module.size).sum();
    known_modules(modules, usable).or_else(estimate_installed_memory)
}

/// The size of all modules together, unless one is missing in the list.
fn known_modules(size: u64, usable: u64) -> Option<u64> {
    (size >= usable).then_some(size)
}

/// Without a list of the modules. The online memory blocks are closer than `MemTotal`, and module
/// sizes are 2ⁿ or 3·2ⁿ GiB, so the block total is rounded up to the next such size (15.5 GiB of
/// blocks on a 16 GiB machine → 16).
fn estimate_installed_memory() -> Option<u64> {
    let root = Path::new("/sys/devices/system/memory");
    let block = u64::from_str_radix(&read(root.join("block_size_bytes"))?, 16).ok()?;
    let online = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("memory"))
        .filter(|e| read(e.path().join("online")).as_deref() != Some("0"))
        .count() as u64;
    let gib = (online * block) as f64 / GIB;
    (gib >= 1.0).then(|| (module_size_gib(gib) * GIB) as u64)
}

/// The smallest 2ⁿ or 3·2ⁿ GiB that holds `gib`.
fn module_size_gib(gib: f64) -> f64 {
    let mut size = 1.0f64;
    loop {
        for candidate in [size, size * 1.5] {
            if candidate + 0.01 >= gib {
                return candidate;
            }
        }
        size *= 2.0;
    }
}

/// Kernel name of a block device node and of the whole disk it belongs to
/// (`/dev/nvme0n1p2` → `nvme0n1p2`, `nvme0n1`; `/dev/mapper/x` → `x`, `x`).
fn block_names(device: &str) -> (String, String) {
    let canonical = fs::canonicalize(device).unwrap_or_else(|_| PathBuf::from(device));
    let node = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let sys = Path::new("/sys/class/block").join(&node);
    if let Some(name) = read(sys.join("dm/name")) {
        return (name.clone(), name);
    }
    let disk = sys
        .join("partition")
        .exists()
        .then(|| fs::canonicalize(&sys).ok())
        .flatten()
        .and_then(|p| {
            p.parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| node.clone());
    (node, disk)
}

/// The drive a partition (or a mapped device: LUKS, LVM, RAID) is on, by kernel name; the first
/// one if there are several. `root`: `/sys/class/block`.
fn drive_of(root: &Path, device: &str) -> String {
    let mut node = fs::canonicalize(device)
        .ok()
        .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| device.trim_start_matches("/dev/").to_owned());
    loop {
        let sys = root.join(&node);
        let mut below: Vec<_> = fs::read_dir(sys.join("slaves"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        below.sort();
        let next = match below.into_iter().next() {
            Some(slave) => Some(slave),
            None if sys.join("partition").exists() => fs::canonicalize(&sys)
                .ok()
                .and_then(|p| Some(p.parent()?.file_name()?.to_owned())),
            None => None,
        };
        match next {
            Some(next) => node = next.to_string_lossy().into_owned(),
            None => return node,
        }
    }
}

pub(super) fn read_disks() -> Vec<DiskInfo> {
    let Some(mounts) = read("/proc/self/mounts") else {
        return Vec::new();
    };
    let mut seen = Vec::<String>::new();
    let mut found = Vec::new();
    for line in mounts.lines() {
        let mut f = line.split_whitespace();
        let (Some(dev), Some(mnt), Some(fs_type)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        let mnt = mnt.replace("\\040", " ");
        if !dev.starts_with("/dev/")
            || dev.starts_with("/dev/loop")
            || ["/boot", "/snap", "/var/snap", "/efi"]
                .iter()
                .any(|p| mnt.starts_with(p))
            || seen.iter().any(|d| d == dev)
        {
            continue;
        }
        seen.push(dev.to_owned());
        let info = gio::File::for_path(&mnt)
            .query_filesystem_info("filesystem::size,filesystem::free", gio::Cancellable::NONE);
        let Ok(info) = info else { continue };
        let total = info.attribute_uint64("filesystem::size");
        let free = info.attribute_uint64("filesystem::free");
        if total == 0 {
            continue;
        }
        let (partition, disk) = block_names(dev);
        found.push((
            partition,
            disk,
            DiskInfo {
                device: String::new(),
                mount: mnt,
                used_bytes: total.saturating_sub(free),
                total_bytes: total,
                fs_type: fs_type.to_owned(),
                drive: drive_of(Path::new("/sys/class/block"), dev),
            },
        ));
    }
    // One drive with several mounted partitions: name the partitions so the rows differ.
    let shared = |disk: &str| found.iter().filter(|f| f.1 == disk).count() > 1;
    found
        .iter()
        .map(|(partition, disk, info)| DiskInfo {
            device: if shared(disk) { partition } else { disk }.clone(),
            ..info.clone()
        })
        .collect()
}

/// Model, CPU and GPU names and the GPU mode, for the sidebar and the status cards.
pub fn device_info(sysfs: &Sysfs) -> DeviceInfo {
    let model = read(sysfs.path(paths::DMI_PRODUCT_VERSION))
        .filter(|s| !s.is_empty() && s != "None")
        .or_else(|| sysfs.machine_type())
        .unwrap_or_default();
    let cpu_name = read("/proc/cpuinfo")
        .and_then(|info| {
            info.lines()
                .find(|l| l.starts_with("model name"))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| short_cpu_name(v))
        })
        .unwrap_or_default();
    // The same dGPU the daemon reports on (core decides which PCI device that is).
    let dgpu = sysfs.dgpu_device();
    let known = sysfs
        .machine_type()
        .is_some_and(|mt| support::dgpu_known(&mt));
    DeviceInfo {
        model,
        cpu_name,
        gpu_name: dgpu.as_deref().and_then(gpu_name),
        gpu_mode: gpu_mode(sysfs, dgpu.as_deref()),
        has_dgpu: dgpu.is_some() || known,
        machine_type: sysfs.machine_type(),
        lenovo: read(sysfs.path(paths::DMI_SYS_VENDOR)).as_deref() == Some("LENOVO"),
        support: Some(sysfs.support()),
        // Reads the handlers' names and lists only, no mode.
        desktop_performance_is_extreme: sysfs.profiles().is_extreme(profiles::PERFORMANCE),
    }
}

/// The GPU mode as far as it shows without the service and without touching either GPU: iGPU
/// only when the start-up helper applied it to this boot, or a dGPU gone from the PCI bus;
/// otherwise the GPU whose DRM card owns the connected internal panel (eDP/LVDS) drives the
/// display, which tells Hybrid from dGPU only (MUX).
fn gpu_mode(sysfs: &Sysfs, dgpu: Option<&Path>) -> Option<GpuMode> {
    let igpu_only = sysfs
        .gpu_boot_status()
        .is_some_and(|s| s.applied == GpuBootMode::IgpuOnly);
    if igpu_only {
        return Some(GpuMode::IgpuOnly);
    }
    let Some(dgpu) = dgpu else {
        return (sysfs.dgpu_power() == DgpuPower::Off).then_some(GpuMode::IgpuOnly);
    };
    let dgpu = fs::canonicalize(dgpu).ok()?;
    let drm = fs::read_dir(sysfs.path("/sys/class/drm")).ok()?;
    let panel_on_dgpu = drm.flatten().find_map(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        let internal = name.contains("-eDP-") || name.contains("-LVDS-");
        if !internal || read(e.path().join("status")).as_deref() != Some("connected") {
            return None;
        }
        // A connector's `device` is its card, which sits below the GPU's PCI device.
        let card = fs::canonicalize(e.path().join("device")).ok()?;
        Some(card.starts_with(&dgpu))
    })?;
    Some(if panel_on_dgpu {
        GpuMode::Dgpu
    } else {
        GpuMode::Hybrid
    })
}

pub fn short_cpu_name(raw: &str) -> String {
    let mut s = raw.trim().to_owned();
    for noise in [
        "(R)",
        "(TM)",
        "(tm)",
        "AMD ",
        "Intel ",
        " Processor",
        " CPU",
    ] {
        s = s.replace(noise, "");
    }
    if let Some(i) = s.find(" with ") {
        s.truncate(i);
    }
    if let Some(i) = s.find(" @") {
        s.truncate(i);
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Marketing name of the PCI device from the system pci.ids (no driver needed).
pub(super) fn gpu_name(dev: &Path) -> Option<String> {
    let vendor = read(dev.join("vendor"))?
        .trim_start_matches("0x")
        .to_lowercase();
    let device = read(dev.join("device"))?
        .trim_start_matches("0x")
        .to_lowercase();
    let db = [
        "/usr/share/misc/pci.ids",
        "/usr/share/hwdata/pci.ids",
        "/usr/share/pci.ids",
    ]
    .iter()
    .find_map(|p| fs::read_to_string(p).ok())?;
    let mut in_vendor = false;
    for line in db.lines() {
        if !line.starts_with('\t') && !line.starts_with('#') {
            in_vendor = line.starts_with(&vendor);
        } else if in_vendor && line.starts_with('\t') && !line.starts_with("\t\t") {
            let entry = line.trim_start();
            if let Some(name) = entry.strip_prefix(&device) {
                return Some(short_gpu_name(name.trim()));
            }
        }
    }
    None
}

pub fn short_gpu_name(entry: &str) -> String {
    // "GA104M [GeForce RTX 3070 Ti Laptop GPU]" → "RTX 3070 Ti Laptop"
    let inner = entry
        .split_once('[')
        .and_then(|(_, r)| r.split_once(']'))
        .map(|(n, _)| n)
        .unwrap_or(entry);
    let name = inner.trim().trim_end_matches(" GPU");
    // pci.ids spells it both "GeForce" and "Geforce".
    match name.get(..8) {
        Some(prefix) if prefix.eq_ignore_ascii_case("geforce ") => name[8..].to_owned(),
        _ => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_hardware_names() {
        assert_eq!(
            short_cpu_name(" AMD Ryzen 9 6900HX with Radeon Graphics"),
            "Ryzen 9 6900HX"
        );
        assert_eq!(
            short_gpu_name("GA104M [GeForce RTX 3070 Ti Laptop GPU]"),
            "RTX 3070 Ti Laptop"
        );
        assert_eq!(
            short_gpu_name("GA104M [Geforce RTX 3070 Ti Laptop GPU]"),
            "RTX 3070 Ti Laptop"
        );
        assert_eq!(
            short_gpu_name("Navi 23 [Radeon RX 6600M]"),
            "Radeon RX 6600M"
        );
    }

    #[test]
    fn a_new_interval_counts_from_the_last_sample() {
        let ms = Duration::from_millis;
        let (handle, changes) = channel();
        let last = Instant::now();
        let mut every = ms(60);
        assert_eq!(wait(&changes, last, None, &mut every), Some(last + ms(60)));
        assert_eq!(
            wait(&changes, last + ms(60), Some(ms(20)), &mut every),
            Some(last + ms(80))
        );

        // Shorter while a long wait runs: the next sample does not wait for the old one's time.
        every = Duration::from_secs(60);
        let last = Instant::now();
        let sender = thread::spawn(move || {
            thread::sleep(ms(30));
            handle.send(ms(50)).unwrap();
            handle
        });
        let next = wait(&changes, last, None, &mut every).unwrap();
        assert!(next >= last + ms(50) && next < last + Duration::from_secs(30));
        assert_eq!(every, ms(50));

        // A sample that took longer than the interval moves the schedule.
        let next = wait(&changes, last - Duration::from_secs(1), None, &mut every).unwrap();
        assert!(next >= last);

        // The app is gone: no wait for the rest of the interval.
        drop(sender.join().unwrap());
        every = Duration::from_secs(60);
        assert_eq!(wait(&changes, last, None, &mut every), None);
    }

    #[test]
    fn any_charger_counts_as_plugged_in() {
        let dir = std::env::temp_dir().join(format!("legion-control-ac-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sysfs = Sysfs::new(&dir);
        let put = |supply: &str, kind: &str, online: &str| {
            let supply = sysfs.path(paths::POWER_SUPPLIES).join(supply);
            fs::create_dir_all(&supply).unwrap();
            fs::write(supply.join("type"), kind).unwrap();
            fs::write(supply.join("online"), online).unwrap();
        };
        let mut sampler = Sampler::new(sysfs.clone(), FanViews::default());
        for daemon_running in [true, false] {
            fs::remove_dir_all(&dir).ok();
            assert_eq!(sampler.sample(daemon_running).ac_online, None);
            put("ADP0", "Mains", "0");
            put("ucsi-source-psy-1", "USB", "0");
            assert_eq!(sampler.sample(daemon_running).ac_online, Some(false));
            put("ucsi-source-psy-1", "USB", "1");
            assert_eq!(sampler.sample(daemon_running).ac_online, Some(true));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// What the app shows of every fake laptop while the service does not run.
    #[test]
    fn every_fake_laptop_without_the_service() {
        use legion_control_core::ThermalMode::{self, Balanced, Custom, Performance, Quiet};
        use legion_control_core::fake::{FakeLaptop, Model};
        let all = [Quiet, Balanced, Performance, Custom];
        let mainline = [Quiet, Balanced, Performance];
        // (model, mode, modes offered, a discrete GPU, the GPU mode row)
        type Row<'a> = (&'a str, Option<ThermalMode>, &'a [ThermalMode], bool, bool);
        let expected: [Row; 15] = [
            ("82rg", Some(Performance), &all, true, true),
            // Custom only on the tested configuration (core's support list).
            ("82rg-gpu-missing", Some(Performance), &mainline, true, true),
            ("82rg-other-bios", Some(Performance), &mainline, true, true),
            ("82rg-rtx3060", Some(Performance), &mainline, true, true),
            // Without our module and without the desktop's display files a tree shows no GPU
            // mode and offers none: no row.
            ("82wm-linux-7.3", Some(Performance), &mainline, true, false),
            ("83f5", Some(Quiet), &mainline, true, false),
            ("83f5-linux-7.2", Some(Quiet), &mainline, true, false),
            // balanced-performance is Performance on Linux 6.17 and 6.18.
            ("83ky-linux-6.17", Some(Performance), &mainline, true, false),
            ("linux-6.12", None, &[], true, false),
            ("lll-0.0.20-6.18", Some(Balanced), &mainline, true, false),
            ("loq-bat1", Some(Balanced), &mainline, true, false),
            // GPU modes without the MUX: Hybrid is offered, so a row, whose mode only the
            // service can tell. Custom through lenovo-wmi-other.
            ("mainline-tested", Some(Quiet), &all, true, true),
            ("mainline-tested-6.17", Some(Performance), &all, true, true),
            ("no-dgpu", Some(Balanced), &mainline, false, false),
            (
                "two-handlers-6.18",
                Some(Performance),
                &mainline,
                true,
                false,
            ),
        ];
        let names: Vec<&str> = expected.iter().map(|e| e.0).collect();
        assert_eq!(names, Model::names(), "a row for every model");
        for (model, mode, offered, dgpu, gpu_row) in expected {
            let laptop = FakeLaptop::new(model);
            let mut sampler = Sampler::new(laptop.sysfs().clone(), FanViews::default());
            let mut m = super::super::UiModel::empty(false);
            m.apply_device(device_info(laptop.sysfs()));
            m.apply_sample(sampler.sample(false));
            assert_eq!(m.thermal_mode(), mode, "{model}");
            for mode in all {
                assert_eq!(
                    m.thermal_mode_selectable(mode),
                    offered.contains(&mode),
                    "{model} {mode:?}"
                );
            }
            assert_eq!(m.device.has_dgpu, dgpu, "{model}");
            let row = m.quick_rows().contains(&super::super::QuickRow::GpuMode);
            assert_eq!(row, gpu_row, "{model}");
            // The battery, wherever it is, and its charger.
            assert!(m.power.battery.percent.is_some(), "{model}");
            assert!(m.power.ac_online.is_some(), "{model}");
            // Every fake laptop is a Lenovo with a machine type; the support list was read.
            assert!(m.device.lenovo, "{model}");
            assert!(m.device.machine_type.is_some(), "{model}");
            let support = m.device.support.as_ref().unwrap();
            assert_eq!(*support, laptop.sysfs().support(), "{model}");
            let profile = matches!(model, "82rg" | "82rg-other-bios");
            assert_eq!(m.profile().is_some(), profile, "{model}");
            // GNOME's Performance is Extreme where GameZone lists balanced-performance.
            let extreme = matches!(
                model,
                "83ky-linux-6.17"
                    | "lll-0.0.20-6.18"
                    | "two-handlers-6.18"
                    | "mainline-tested-6.17"
            );
            assert_eq!(m.device.desktop_performance_is_extreme, extreme, "{model}");
            assert_eq!(m.outside_mode(), None, "{model}");
        }
    }

    /// The fans of `lenovo-wmi-other` are read only on a machine type of the mainline list, and
    /// only while a page that shows them can be seen; elsewhere nothing changes.
    #[test]
    fn firmware_fans_only_where_listed_and_only_on_screen() {
        use firmware_fans::FanView;
        use legion_control_core::fake::{FakeLaptop, Model};
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let views = FanViews::default();
            let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
            let listed = model.starts_with("mainline-tested");
            assert_eq!(sampler.firmware.is_some(), listed, "{model}");
            // Out of sight: not read.
            assert_eq!(sampler.sample(true).firmware_fans, None, "{model}");
            views.set(FanView::Dashboard, true);
            let sample = sampler.sample(true);
            let fans = sample.firmware_fans.as_deref().map(<[FirmwareFan]>::len);
            // A kernel before 7.0 has no fans of lenovo-wmi-other.
            let expected = match model.as_str() {
                "mainline-tested" => Some(2),
                "mainline-tested-6.17" => Some(0),
                _ => None,
            };
            assert_eq!(fans, expected, "{model}");
            // Our module's fans as before.
            assert_eq!(sample.fans.is_some(), model.starts_with("82rg"), "{model}");
        }
        let laptop = FakeLaptop::new("mainline-tested");
        let views = FanViews::default();
        views.set(FanView::Performance, true);
        let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
        let fan = |number, rpm, max| FirmwareFan {
            number,
            rpm: Some(rpm),
            max: Some(max),
        };
        assert_eq!(
            sampler.sample(true).firmware_fans,
            Some(vec![fan(1, 2400, 5000), fan(2, 2600, 5200)])
        );
        // The kernel's device is gone.
        let dir = laptop.sysfs().path("/sys/class/hwmon/hwmon7");
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(sampler.sample(true).firmware_fans, Some(Vec::new()));
        views.set(FanView::Performance, false);
        assert_eq!(sampler.sample(true).firmware_fans, None);
    }

    #[test]
    fn without_our_module_the_mode_is_read_every_30_seconds() {
        use legion_control_core::{ThermalMode, fake::FakeLaptop};
        let mode = |mode| ModeReading {
            mode: Some(mode),
            extreme: false,
        };
        for model in legion_control_core::fake::Model::names() {
            let laptop = FakeLaptop::new(&model);
            let profiles = laptop.sysfs().profiles();
            let (Some(balanced), Some(quiet)) = (
                profiles.name(ThermalMode::Balanced),
                profiles.name(ThermalMode::Quiet),
            ) else {
                continue;
            };
            let file = profiles.read_path();
            // Also where it was bound with force=1: used only on the machine types it was tested on.
            laptop.bind_our_module();
            let module = laptop.sysfs().find_hwmon().is_some();
            assert_eq!(module, model.starts_with("82rg"), "{model}");
            let mut sampler = Sampler::new(laptop.sysfs().clone(), FanViews::default());
            let (fans, ec_gpu) = sampler.legion_sensors();
            assert_eq!(fans.is_some(), module, "{model}");
            if !module {
                assert_eq!(ec_gpu, None, "{model}");
            }
            let start = Instant::now();
            fs::write(&file, balanced).unwrap();
            assert_eq!(
                sampler.local_mode(start),
                mode(ThermalMode::Balanced),
                "{model}"
            );
            // Fn+Q: seen at once with our module, else within 30 s.
            fs::write(&file, quiet).unwrap();
            let soon = start + Duration::from_secs(29);
            let seen = if module {
                ThermalMode::Quiet
            } else {
                ThermalMode::Balanced
            };
            assert_eq!(sampler.local_mode(soon), mode(seen), "{model}");
            let later = start + MODE_INTERVAL;
            assert_eq!(
                sampler.local_mode(later),
                mode(ThermalMode::Quiet),
                "{model}"
            );
            // Extreme turned on elsewhere.
            if let Some(extreme) = ["performance", "max-power"]
                .into_iter()
                .find(|name| profiles.is_extreme(name))
            {
                fs::write(&file, extreme).unwrap();
                let reading = sampler.local_mode(later + MODE_INTERVAL);
                let state = sampler.sysfs.state_with(reading);
                assert_eq!(
                    (state.thermal_mode, state.extreme_active),
                    (None, true),
                    "{model}"
                );
            }
            // While the daemon runs nothing is kept, so its end brings a fresh read.
            assert!(sampler.sample(true).local_state.is_none());
            assert!(sampler.mode_read.is_none());
        }
    }

    #[test]
    fn igpu_only_from_the_start_up_helper() {
        let dir =
            std::env::temp_dir().join(format!("legion-control-metrics-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sysfs = Sysfs::new(&dir);
        let status = sysfs.path(paths::GPU_BOOT_STATUS);
        fs::create_dir_all(status.parent().unwrap()).unwrap();
        // The dGPU is on the bus, only without a driver: the status file tells.
        let dgpu = sysfs.path(paths::DGPU_PCI);
        fs::create_dir_all(&dgpu).unwrap();
        fs::write(
            &status,
            r#"{"version":1,"requested":"igpu-only","applied":"igpu-only","reason":null}"#,
        )
        .unwrap();
        assert_eq!(gpu_mode(&sysfs, Some(&dgpu)), Some(GpuMode::IgpuOnly));
        // Without the service the pages show the same mode, also with the kernel module loaded,
        // whose MUX reads Hybrid in this boot.
        let mux = sysfs.lcw_path(paths::GPU_MUX);
        fs::create_dir_all(mux.parent().unwrap()).unwrap();
        fs::write(&mux, "0\n").unwrap();
        let mut m = super::super::UiModel::empty(false);
        m.apply_device(device_info(&sysfs));
        m.apply_state(&sysfs.state());
        assert!(!m.can_change());
        assert_eq!(
            crate::pages::graphics::running_mode(&m),
            Some(GpuMode::IgpuOnly)
        );
        // Skipped by a guard: not iGPU only (no panel connector in this tree, so unknown).
        fs::write(
            &status,
            r#"{"version":1,"requested":"igpu-only","applied":"hybrid","reason":"display-on-dgpu"}"#,
        )
        .unwrap();
        assert_eq!(gpu_mode(&sysfs, Some(&dgpu)), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_the_drive_below_a_filesystem() {
        let dir = std::env::temp_dir().join(format!("legion-control-drive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (block, class) = (dir.join("nvme0n1"), dir.join("class"));
        fs::create_dir_all(block.join("nvme0n1p3")).unwrap();
        fs::write(block.join("nvme0n1p3/partition"), "3").unwrap();
        // LVM on LUKS on a partition.
        fs::create_dir_all(dir.join("dm-0/slaves/nvme0n1p3")).unwrap();
        fs::create_dir_all(dir.join("dm-1/slaves/dm-0")).unwrap();
        fs::create_dir_all(&class).unwrap();
        for (name, target) in [
            ("nvme0n1", block.clone()),
            ("nvme0n1p3", block.join("nvme0n1p3")),
            ("dm-0", dir.join("dm-0")),
            ("dm-1", dir.join("dm-1")),
        ] {
            std::os::unix::fs::symlink(target, class.join(name)).unwrap();
        }
        for device in ["/dev/nvme0n1", "/dev/nvme0n1p3", "/dev/dm-0", "/dev/dm-1"] {
            assert_eq!(drive_of(&class, device), "nvme0n1", "{device}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rounds_memory_to_module_sizes() {
        assert_eq!(module_size_gib(15.5), 16.0);
        assert_eq!(module_size_gib(14.0), 16.0);
        assert_eq!(module_size_gib(23.5), 24.0);
        assert_eq!(module_size_gib(31.5), 32.0);
        assert_eq!(module_size_gib(8.0), 8.0);
    }

    #[test]
    fn modules_of_different_sizes_are_not_rounded() {
        let gib = |v: u64| v << 30;
        let usable = (38.5 * GIB) as u64;
        assert_eq!(known_modules(gib(8 + 32), usable), Some(gib(40)), "not 48");
        // One of them is not in the list, or there is none.
        assert_eq!(known_modules(gib(32), usable), None);
        assert_eq!(known_modules(0, usable), None);
    }
}
