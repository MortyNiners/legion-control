//! Read-only system metrics, sampled on worker threads so the GTK main loop never waits on a
//! firmware-backed attribute (`platform_profile` and our hwmon device go through WMI and can
//! block for over a second while the EC switches modes) or on a slow filesystem.
//!
//! * `legion-metrics` (every second, or as chosen in Settings › Sensor refresh): CPU load
//!   (/proc/stat), clock (cpufreq) and temperature (k10temp/coretemp hwmon), memory
//!   (/proc/meminfo), battery, power source, the dGPU's PCI runtime-PM state (never NVML: it would
//!   wake the GPU), on battery while it is awake also how long it has been ([`super::gpu_awake`]),
//!   and, when our kernel module is loaded, fan RPM and the EC GPU temperature.
//!   On a machine type whose owner tested the fan speeds of `lenovo-wmi-other`, or whose fan
//!   readings another project or person confirmed (`Support::firmware_fans`, decided once), it
//!   reads those instead, only while the Dashboard or the Performance page can be seen, and each
//!   file at most every 5 seconds ([`super::firmware_fans`]). On one whose sensors through the
//!   LenovoLegionLinux module that project confirmed, it reads that module's fan speeds and GPU
//!   temperature the same way, while the capabilities allow it and everything is as the support
//!   list asks, checked again each time, and only while the module is still the load whose `force`
//!   the service read (`Capabilities::lll_instance`, [`super::lll_sensors`]).
//!   Elsewhere, on a machine type our kernel module does not know, it reads the fans of
//!   `lenovo-wmi-other` as experimental the same way, but only those the app allows
//!   (`FanViews::experimental`: the user turned them on and the firmware test of this boot
//!   recognised their code), and not while the LenovoLegionLinux module is bound (checked again
//!   each time).
//!   On the same machine types it watches the read-only sensors module, which the user may turn on
//!   ([`super::sensors_module`]): the fan speeds, where `lenovo-wmi-other` shows none, and the
//!   temperatures of the load the app allows are read the same way.
//!   While the daemon is not running it also reads the current settings and capabilities,
//!   read-only, through [`legion_control_core::read::Sysfs`], the same code the daemon uses. The
//!   thermal mode is a firmware call: without our kernel module it is read every
//!   [`MODE_INTERVAL`] only.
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
    BatteryInfo, Capabilities, DgpuPower, GpuBootMode, GpuMode, PowerSource, State, ids,
    lll::{self, Lll},
    paths,
    profiles::{self, MODE_INTERVAL, ModeReading},
    read::{self, BOTH_ON_EVERY, ChargeTypes, Sysfs},
    support,
};

use super::{
    CpuMetrics, DeviceInfo, DiskInfo, MemoryInfo,
    details::read_modules,
    due,
    firmware_fans::{self, FanViews, FirmwareFan},
    gpu_awake::{self, AwakeClock, DgpuAwake},
    lll_sensors,
    sensors_module::{self, SensorsState},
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
    /// What there is of the sensors module: before the first sample, and before the one that found
    /// it otherwise. Never on a laptop the module is not for.
    Sensors(SensorsState),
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
    /// How long the NVIDIA GPU has been awake on battery; `None` on a charger and while it is not
    /// awake.
    pub dgpu_awake: Option<DgpuAwake>,
    /// `None` when the `legion_control` hwmon device is absent (driver not loaded).
    pub fans: Option<[u32; 2]>,
    /// The fans of `lenovo-wmi-other` where its owner tested them, or the experimental ones the
    /// app allows, or those of the sensors module, while a page that shows them can be seen; empty
    /// without the kernel's device.
    pub firmware_fans: Option<Vec<FirmwareFan>>,
    /// The LenovoLegionLinux module is loaded, but not as the load whose sensors the capabilities
    /// allow: it was loaded again after the service read its `force`, so nothing of it is read
    /// until the service's next start ([`Sampler::lll_reloaded`]).
    pub lll_reloaded: bool,
    /// The processor's temperature from the EC, through the sensors module. The one of our full
    /// kernel module is read elsewhere (the Performance page, the Dashboard's Fans panel).
    pub ec_cpu_temp: Option<f64>,
    pub ec_gpu_temp: Option<f64>,
    /// Settings read from sysfs; only while the daemon is not running.
    pub local_state: Option<State>,
    /// Capabilities judged from sysfs; only while the daemon is not running, and not every tick.
    pub local_caps: Option<Capabilities>,
    /// When it was taken, by `CLOCK_BOOTTIME` ([`boottime`]).
    pub boottime: Option<Duration>,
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
        let running = daemon_running.load(Ordering::Relaxed);
        if !sampler.turn(Instant::now(), running, |event| {
            tx.unbounded_send(event).is_ok()
        }) {
            return;
        }
        let first = (tick == 0).then_some(FIRST_TICK);
        let Some(next) = wait(changes, due_at, first, &mut every) else {
            return;
        };
        due_at = next;
    }
}

/// The time since the system started, the time it slept included (`CLOCK_BOOTTIME`): how long the
/// laptop has been on battery counts a suspend too. `None` if the clock can't be read.
pub fn boottime() -> Option<Duration> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid `timespec` that lives across the call, which only writes it.
    let read = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } == 0;
    let secs = u64::try_from(now.tv_sec).ok()?;
    let nanos = u32::try_from(now.tv_nsec).ok()?;
    read.then(|| Duration::new(secs, nanos))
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
    /// The confirmation of the sensors through the LenovoLegionLinux module, where there is one
    /// and the fans of `lenovo-wmi-other` are not read instead (decided once, from the support
    /// list); whether they may be read now is asked at each sample.
    lll: Option<&'static support::LllSensors>,
    /// The hwmon device of `lenovo-wmi-other` for the experimental fans, only where neither our
    /// kernel module nor the support list's fan speeds are used (decided once); which fans may be
    /// read is asked at each sample ([`FanViews::experimental`]).
    experimental: Option<Hwmon>,
    /// The sensors module, only on a laptop it is for (decided once); which load of it may be read
    /// is asked at each sample ([`FanViews::sensors_load`]).
    sensors: Option<sensors_module::Watch>,
    /// Whether a page that shows those can be seen.
    fan_views: FanViews,
    cpufreq: Vec<PathBuf>,
    installed_memory: Option<u64>,
    /// Last reading of the local capabilities; `None` while the daemon runs.
    caps_read: Option<Instant>,
    /// When the charging mode was read last, if both modes were on.
    both_on_read: Option<Instant>,
    /// The thermal mode read last while the daemon does not run, and when; `None` while it runs.
    mode_read: Option<(Instant, ModeReading)>,
    /// How long the NVIDIA GPU has been awake on battery.
    awake: AwakeClock,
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
        let support = sysfs.support();
        let firmware = support
            .firmware_fans()
            .then(|| Hwmon::new(sysfs.path(paths::HWMON_ROOT), &[firmware_fans::CHIP]));
        let lll = support.lll_confirmed().filter(|_| firmware.is_none());
        let experimental = (!support.firmware_fans() && !support.module)
            .then(|| Hwmon::new(sysfs.path(paths::HWMON_ROOT), &[firmware_fans::CHIP]));
        let sensors = sensors_module::Watch::new(&sysfs);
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
            lll,
            experimental,
            sensors,
            fan_views,
            cpufreq,
            installed_memory: installed_memory(),
            caps_read: None,
            both_on_read: None,
            mode_read: None,
            awake: AwakeClock::default(),
        }
    }

    /// One turn of the metrics thread: gives `send` what there is of the sensors module, when that
    /// changed, then the sample. In this order: the pages know the module before they get a reading
    /// of it, and get none of a load they do not know. False once `send` says that the app is gone.
    fn turn(
        &mut self,
        now: Instant,
        daemon_running: bool,
        mut send: impl FnMut(MetricsEvent) -> bool,
    ) -> bool {
        let sensors = self.look_at_sensors_module(now);
        sensors.is_none_or(|state| send(MetricsEvent::Sensors(state)))
            && send(MetricsEvent::Sample(Box::new(self.sample(daemon_running))))
    }

    fn sample(&mut self, daemon_running: bool) -> Sample {
        // Settings are firmware-backed reads; with the daemon running they come from it instead.
        let local_state = if daemon_running {
            self.mode_read = None;
            self.both_on_read = None;
            None
        } else {
            let mode = self.local_mode(Instant::now());
            // The service ends this state. While it does not run, one look at it in a while is
            // enough, here and for the capabilities below.
            let kept = (self.both_on_read)
                .filter(|_| !due(self.both_on_read, BOTH_ON_EVERY))
                .map(|_| ChargeTypes::both_on());
            let looks = kept.is_none();
            let state = self.sysfs.state_with(mode, kept);
            if looks {
                // Not one that may be wrong: the next read tells.
                let both_on = state.battery_both_on && !state.battery_mode_late;
                self.both_on_read = both_on.then(Instant::now);
            }
            Some(state)
        };
        let local_caps = if daemon_running {
            self.caps_read = None;
            None
        } else {
            let every = self.both_on_read.map_or(CAPS_EVERY, |_| BOTH_ON_EVERY);
            due(self.caps_read, every).then(|| {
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
        // Only on battery while it is awake: nothing more is read on a charger.
        let awake = (source == Some(PowerSource::Battery) && dgpu == DgpuPower::Active)
            .then(|| gpu_awake::look(&self.sysfs))
            .flatten();
        self.awake.saw(dgpu);
        let dgpu_awake = self.awake.feed(awake);
        let charging = battery.status.as_deref() == Some("Charging");
        let discharging = battery.status.as_deref() == Some("Discharging");
        let minutes = (charging || discharging)
            .then(|| self.battery_minutes(charging))
            .flatten();

        let (fans, ec_gpu_temp) = self.legion_sensors();
        let (firmware_fans, lll_gpu_temp) = match self.firmware_fans() {
            Some(fans) => (Some(fans), None),
            None => match self.lll_sensors(dgpu == DgpuPower::Active) {
                Some(reading) => (Some(reading.fans), reading.gpu_c),
                None => (self.experimental_fans(), None),
            },
        };
        let module = self
            .sensors_module(firmware_fans.is_none(), dgpu == DgpuPower::Active)
            .unwrap_or_default();
        let firmware_fans = firmware_fans.or(module.fans);
        let ec_gpu_temp = ec_gpu_temp.or(lll_gpu_temp).or(module.gpu_c);
        let lll_reloaded = self.lll_reloaded();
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
            dgpu_awake,
            fans,
            firmware_fans,
            lll_reloaded,
            ec_cpu_temp: module.cpu_c,
            ec_gpu_temp,
            local_state,
            local_caps,
            boottime: boottime(),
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

    /// The fans of `lenovo-wmi-other`: only where they were tested or confirmed, and only while a
    /// page that shows them can be seen. Empty without the device; without a value while it sleeps, which the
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
        if device_suspended(dir) {
            return Some(firmware_fans::read_fans(dir, |_| None));
        }
        Some(firmware_fans::read_fans(dir, firmware_fans::read_shared))
    }

    /// The experimental fans of `lenovo-wmi-other`: only on a machine type our kernel module does
    /// not know and without the support list's fan speeds, only the fans the app allows
    /// ([`FanViews::experimental`], none unless the user turned them on and the firmware test of
    /// this boot recognised their code), only while a page that shows them can be seen, and not
    /// while the LenovoLegionLinux module is bound or its sensors are read (checked again now,
    /// links only). Through the app's one cache, never while the device sleeps.
    fn experimental_fans(&mut self) -> Option<Vec<FirmwareFan>> {
        self.experimental_fans_through(firmware_fans::read_shared, device_suspended)
    }

    /// [`Self::experimental_fans`], each file through `read`, and whether the hwmon device in a
    /// folder sleeps through `suspended`.
    fn experimental_fans_through(
        &mut self,
        read: impl FnMut(&Path) -> Option<String>,
        suspended: impl FnOnce(&Path) -> bool,
    ) -> Option<Vec<FirmwareFan>> {
        let hwmon = self.experimental.as_mut()?;
        let fans = self.fan_views.experimental();
        if fans.is_empty() || !self.fan_views.any() {
            return None;
        }
        if self.fan_views.lll_load().is_some() || Lll::detect(&self.sysfs).bound() {
            return None;
        }
        let Some(dir) = hwmon.dir() else {
            return Some(Vec::new());
        };
        let wanted = |number| fans.contains(number);
        // Some drivers wake the hardware to answer: no file of the fans while it sleeps.
        if suspended(dir) {
            return Some(firmware_fans::read_fans_of(dir, wanted, |_| None));
        }
        Some(firmware_fans::read_fans_of(dir, wanted, read))
    }

    /// The fan speeds and the GPU's temperature of the LenovoLegionLinux module: only where that
    /// project confirmed them, while the capabilities allow it and a page that shows them can be
    /// seen, only while everything the support list asks still holds (checked again now), and only
    /// from the load of the module whose `force` the service read (`Capabilities::lll_instance`,
    /// compared with [`lll::instance`], one `stat` and no firmware call, before each reading). A
    /// later load (unloaded, or loaded again, perhaps with `force=1`) is read only once the
    /// service's next start gave it. The GPU's temperature only while it is awake (`gpu_awake`,
    /// read right before). No fans while the module may not be read: the pages say that there are
    /// none.
    fn lll_sensors(&self, gpu_awake: bool) -> Option<lll_sensors::Reading> {
        self.lll_sensors_through(gpu_awake, firmware_fans::read_shared_every)
    }

    /// The LenovoLegionLinux module is loaded as another load than the one the capabilities allow
    /// (`Capabilities::lll_instance`): one `stat` of its folder, no firmware call, also while no
    /// page that shows its sensors can be seen, so the System page can say that they are not read.
    fn lll_reloaded(&self) -> bool {
        let Some(load) = self.lll.and(self.fan_views.lll_load()) else {
            return false;
        };
        lll::instance(&self.sysfs).is_some_and(|now| now != load)
    }

    /// [`Self::lll_sensors`], each file through `read`, with how old its value may be at most
    /// (`LllAccess::every`): the app's one cache.
    fn lll_sensors_through(
        &self,
        gpu_awake: bool,
        mut read: impl FnMut(&Path, Duration) -> Option<String>,
    ) -> Option<lll_sensors::Reading> {
        let entry = self.lll?;
        let load = self.fan_views.lll_load()?;
        if !self.fan_views.any() {
            return None;
        }
        let same_load = lll::instance(&self.sysfs) == Some(load);
        let dir = same_load.then(|| lll::sensors_dir(&self.sysfs)).flatten();
        let Some(dir) = dir else {
            return Some(lll_sensors::Reading::default());
        };
        let every = entry.access.every();
        Some(lll_sensors::read(&dir, entry.fans, gpu_awake, |path| {
            read(path, every)
        }))
    }

    /// What there is of the sensors module, when it changed ([`sensors_module::Watch::look`]).
    fn look_at_sensors_module(&mut self, now: Instant) -> Option<SensorsState> {
        self.sensors.as_mut()?.look(&self.sysfs, now)
    }

    /// The readings of the sensors module: only on a laptop it is for, only of the load the app
    /// allows ([`FanViews::sensors_load`]) while it is the one that is there, knows the firmware
    /// and did not stop, only while a page that shows them can be seen, and not while the
    /// LenovoLegionLinux module is bound or its sensors are read (checked again now, links only).
    /// Its fans only where they are `fans_wanted` (no other source of fan speeds) and
    /// `lenovo-wmi-other` shows none, looked at again now: that driver may have come since. The
    /// GPU's temperature only while it is awake (`gpu_awake`, read right before).
    fn sensors_module(
        &mut self,
        fans_wanted: bool,
        gpu_awake: bool,
    ) -> Option<sensors_module::Reading> {
        self.sensors_module_through(fans_wanted, gpu_awake, |instance, dir, path| {
            sensors_module::begin_reading(instance, dir);
            firmware_fans::read_shared(path)
        })
    }

    /// [`Self::sensors_module`], each file through `read`, which also gets the load and the folder
    /// it is of.
    fn sensors_module_through(
        &mut self,
        fans_wanted: bool,
        gpu_awake: bool,
        mut read: impl FnMut(u64, &Path, &Path) -> Option<String>,
    ) -> Option<sensors_module::Reading> {
        let watch = self.sensors.as_mut()?;
        let load = self.fan_views.sensors_load()?;
        if !self.fan_views.any() || self.fan_views.lll_load().is_some() {
            return None;
        }
        if Lll::detect(&self.sysfs).bound() {
            watch.others_changed();
            return None;
        }
        // Loaded again since: nothing until the app knows this load.
        if watch.load() != Some(load) {
            return None;
        }
        let mut fans_wanted = fans_wanted && self.firmware.is_none();
        if fans_wanted
            && self
                .experimental
                .as_mut()
                .and_then(Hwmon::dir)
                .is_some_and(firmware_fans::has_fans)
        {
            watch.others_changed();
            fans_wanted = false;
        }
        // Gone since the look right before: no fans now, which the pages say.
        let gone = || sensors_module::Reading {
            fans: fans_wanted.then(Vec::new),
            ..sensors_module::Reading::default()
        };
        let Some((module, dir)) = watch.readable(&self.sysfs, load) else {
            return Some(gone());
        };
        let reading = sensors_module::read(dir, module, fans_wanted, gpu_awake, |path| {
            read(load, dir, path)
        });
        if sensors_module::instance(&self.sysfs) != Some(load) {
            return Some(gone());
        }
        if reading.failed {
            watch.failed();
        }
        Some(reading)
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

/// The hwmon device in `dir`, or one of its parents, is runtime-suspended
/// ([`firmware_fans::parent_suspended`]).
fn device_suspended(dir: &Path) -> bool {
    fs::canonicalize(dir).is_ok_and(|device| firmware_fans::parent_suspended(&device))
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
        nvidia_dgpu: dgpu.as_deref().is_some_and(gpu_awake::is_nvidia),
        machine_type: sysfs.machine_type(),
        bios: read(sysfs.path(paths::DMI_BIOS_VERSION)).filter(|b| !b.is_empty()),
        lenovo: read(sysfs.path(paths::DMI_SYS_VENDOR)).as_deref() == Some("LENOVO"),
        // Lists the folder of lenovo-wmi-other's hwmon device only: no firmware call.
        wmi_other_fans: sensors_module::mainline_fans(sysfs),
        linux_before_7: sysfs
            .kernel_release()
            .and_then(|release| read::parse_kernel_version(&release))
            .is_some_and(|version| version < (7, 0)),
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
        let expected: [Row; 22] = [
            ("82rg", Some(Performance), &all, true, true),
            // Custom only on the tested configuration (core's support list).
            ("82rg-gpu-missing", Some(Performance), &mainline, true, true),
            ("82rg-other-bios", Some(Performance), &mainline, true, true),
            ("82rg-rtx3060", Some(Performance), &mainline, true, true),
            // Without our module and without the desktop's display files a tree shows no GPU
            // mode and offers none: no row.
            ("82wm-linux-7.3", Some(Performance), &mainline, true, false),
            ("82wq-linux-7.0", Some(Performance), &mainline, true, false),
            ("83f5", Some(Quiet), &mainline, true, false),
            ("83f5-linux-7.2", Some(Quiet), &mainline, true, false),
            // balanced-performance is Performance on Linux 6.17 and 6.18.
            ("83ky-linux-6.17", Some(Performance), &mainline, true, false),
            ("83lu-linux-7.3", Some(Balanced), &mainline, true, false),
            ("83nn-linux-7.2", Some(Quiet), &mainline, true, false),
            ("linux-6.12", None, &[], true, false),
            ("lll-0.0.20-6.18", Some(Balanced), &mainline, true, false),
            // The LenovoLegionLinux module loaded alone changes nothing; bound and holding
            // GameZone's WMI device it leaves no thermal mode, and none is read. The GPU mode is
            // still shown, as our module reads it.
            (
                "lll-0.0.20-7.0-unbound",
                Some(Performance),
                &all,
                true,
                true,
            ),
            ("lll-0.1.11-7.0", None, &[], true, true),
            (
                "lll-0.1.11-7.3-83n2",
                Some(Balanced),
                &mainline,
                true,
                false,
            ),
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
            ("wmi-other-battery-7.2", Some(Quiet), &mainline, true, false),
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
            let profile = matches!(
                model,
                "82rg" | "82rg-other-bios" | "lll-0.0.20-7.0-unbound" | "lll-0.1.11-7.0"
            );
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

    /// The fans of `lenovo-wmi-other` are read only on a machine type of the mainline list or one
    /// whose fan readings others confirmed, and only while a page that shows them can be seen;
    /// elsewhere nothing changes.
    #[test]
    fn firmware_fans_only_where_listed_and_only_on_screen() {
        use firmware_fans::FanView;
        use legion_control_core::fake::{FakeLaptop, Model};
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let views = FanViews::default();
            let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
            // The 83NN and the 83KY (also two-handlers-6.18): confirmed by others.
            let confirmed = matches!(
                model.as_str(),
                "83nn-linux-7.2" | "83ky-linux-6.17" | "two-handlers-6.18"
            );
            let listed = model.starts_with("mainline-tested") || confirmed;
            assert_eq!(sampler.firmware.is_some(), listed, "{model}");
            // Out of sight: not read.
            assert_eq!(sampler.sample(true).firmware_fans, None, "{model}");
            views.set(FanView::Dashboard, true);
            let sample = sampler.sample(true);
            let fans = sample.firmware_fans.as_deref().map(<[FirmwareFan]>::len);
            // A kernel before 7.0 has no fans of lenovo-wmi-other.
            let expected = match model.as_str() {
                "mainline-tested" | "83nn-linux-7.2" => Some(2),
                "mainline-tested-6.17" | "83ky-linux-6.17" | "two-handlers-6.18" => Some(0),
                _ => None,
            };
            assert_eq!(fans, expected, "{model}");
            // Our module's fans as before.
            let on_82rg = laptop.sysfs().machine_type().as_deref() == Some("82RG");
            assert_eq!(sample.fans.is_some(), on_82rg, "{model}");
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

    /// The experimental fans of `lenovo-wmi-other`, on the laptop with a synthetic G2 firmware:
    /// nothing is read while the app allows no fan (no choice of the user, a firmware test that
    /// did not recognise them, a BIOS or code that changed: see `UiModel::experimental_fans`),
    /// while no page that shows them can be seen, or while the LenovoLegionLinux module is bound;
    /// with every gate, only the fans allowed, only `fanN_input` and `fanN_max`, each at most every
    /// 5 seconds through the one cache.
    #[test]
    fn experimental_fans_only_as_allowed_and_on_screen() {
        use firmware_fans::{FanSet, FanView, Throttle, testing};
        let laptop = testing::laptop();
        // Fans whose calls the test did not check: never read here.
        let hwmon = "/sys/class/hwmon/hwmon7";
        laptop.put(&format!("{hwmon}/fan3_input"), "2800");
        laptop.put(&format!("{hwmon}/fan4_input"), "3000");
        laptop.put(&format!("{hwmon}/fan4_max"), "6000");
        let views = FanViews::default();
        let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
        assert!(sampler.experimental.is_some());
        assert!(sampler.firmware.is_none());
        let start = Instant::now();
        let ms = |ms| start + Duration::from_millis(ms);
        let mut throttle = Throttle::default();
        let mut read = |sampler: &mut Sampler, at| {
            let mut names = Vec::new();
            let fans = sampler.experimental_fans_through(
                |path| {
                    throttle.read(path, at, |path| {
                        names.push(path.file_name().unwrap().to_string_lossy().into_owned());
                        legion_control_core::read::read_trimmed(path)
                    })
                },
                |_| false,
            );
            let numbers = fans.map(|fans| fans.iter().map(|f| f.number).collect::<Vec<_>>());
            (numbers, names)
        };
        let nothing = (None, Vec::<String>::new());
        // No fan allowed: nothing, also on screen.
        views.set(FanView::Dashboard, true);
        views.set(FanView::Performance, true);
        assert_eq!(read(&mut sampler, ms(0)), nothing);
        assert_eq!(sampler.sample(true).firmware_fans, None);
        // Allowed, out of sight: nothing.
        let two = FanSet::NONE.with(1).with(2);
        views.allow_experimental(two);
        views.set(FanView::Dashboard, false);
        views.set(FanView::Performance, false);
        assert_eq!(read(&mut sampler, ms(0)), nothing);
        assert_eq!(sampler.sample(true).firmware_fans, None);
        // On screen: the two fans, their speed and top speed only.
        views.set(FanView::Performance, true);
        let both = ["fan1_input", "fan1_max", "fan2_input", "fan2_max"];
        assert_eq!(
            read(&mut sampler, ms(0)),
            (Some(vec![1, 2]), both.map(str::to_owned).to_vec())
        );
        // Within 5 seconds from the cache, then read again.
        assert_eq!(read(&mut sampler, ms(4999)), (Some(vec![1, 2]), Vec::new()));
        assert_eq!(read(&mut sampler, ms(5000)).1, both);
        let fan = |number, rpm, max| FirmwareFan {
            number,
            rpm: Some(rpm),
            max: Some(max),
        };
        assert_eq!(
            sampler.sample(true).firmware_fans,
            Some(vec![fan(1, 2400, 5000), fan(2, 2600, 5200)])
        );
        // One fan (the second reads the first one's speed), or a fourth one the test recognised.
        views.allow_experimental(FanSet::NONE.with(1));
        assert_eq!(read(&mut sampler, ms(10_000)).1, ["fan1_input", "fan1_max"]);
        views.allow_experimental(two.with(4));
        assert_eq!(
            read(&mut sampler, ms(15_000)),
            (
                Some(vec![1, 2, 4]),
                [
                    "fan1_input",
                    "fan1_max",
                    "fan2_input",
                    "fan2_max",
                    "fan4_input",
                    "fan4_max"
                ]
                .map(str::to_owned)
                .to_vec()
            )
        );
        views.allow_experimental(two);
        // While the sensors of the LenovoLegionLinux module may be read, those go first.
        views.allow_lll(Some(1));
        assert_eq!(read(&mut sampler, ms(20_000)), nothing);
        views.allow_lll(None);
        // The LenovoLegionLinux module bound after the start: nothing, at once.
        laptop.bind_lll();
        assert_eq!(read(&mut sampler, ms(20_000)), nothing);
        assert_eq!(sampler.sample(true).firmware_fans, None);
    }

    /// While the hwmon device of `lenovo-wmi-other` or one of its parents sleeps
    /// (runtime-suspended), the experimental fans are there without a value and none of their
    /// files is read: some drivers wake the hardware to answer. Awake again, they are read.
    #[test]
    fn experimental_fans_are_not_read_while_the_device_sleeps() {
        use firmware_fans::{FanSet, FanView, testing};
        let laptop = testing::laptop();
        let views = FanViews::default();
        let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
        views.set(FanView::Dashboard, true);
        views.allow_experimental(FanSet::NONE.with(1).with(2));
        let read = |sampler: &mut Sampler, sleeping: bool| {
            let mut names = Vec::new();
            let mut asked = None;
            let fans = sampler.experimental_fans_through(
                |path| {
                    names.push(path.file_name().unwrap().to_string_lossy().into_owned());
                    legion_control_core::read::read_trimmed(path)
                },
                |dir| {
                    asked = Some(dir.to_path_buf());
                    sleeping
                },
            );
            (fans, names, asked)
        };
        let unread = |number| FirmwareFan {
            number,
            rpm: None,
            max: None,
        };
        let (fans, names, asked) = read(&mut sampler, true);
        let hwmon = laptop.sysfs().path("/sys/class/hwmon/hwmon7");
        assert_eq!(asked.as_deref(), Some(hwmon.as_path()), "its own folder");
        assert_eq!(fans, Some(vec![unread(1), unread(2)]));
        assert!(names.is_empty(), "{names:?}");
        let (fans, names, _) = read(&mut sampler, false);
        assert_eq!(fans.map(|f| f.len()), Some(2));
        assert_eq!(names, ["fan1_input", "fan1_max", "fan2_input", "fan2_max"]);
    }

    /// From the app's gates to what the Dashboard and the Performance page read, on the laptop
    /// with a synthetic G2 firmware, both pages on screen: without the user's choice, with a
    /// firmware test that does not recognise the fans, with another BIOS or other code than when
    /// they were turned on, or with the LenovoLegionLinux module bound, no file of
    /// `lenovo-wmi-other` is read; with every gate, its fans are.
    #[test]
    fn experimental_fans_are_read_only_with_every_gate() {
        use std::sync::Arc;

        use firmware_fans::{FanView, testing};

        use super::super::{ExperimentalFans, FirmwareTestRun, UiModel};
        use crate::pages::settings::store::FansOptIn;
        let laptop = testing::laptop();
        let recognised = Arc::new(testing::recognised(&laptop));
        let model = |laptop: &legion_control_core::fake::FakeLaptop, test| {
            let mut m = UiModel::of_sysfs(laptop.sysfs());
            m.firmware_test = test;
            m.fans_opt_ins = Some(Vec::new());
            m
        };
        let mut on = model(&laptop, FirmwareTestRun::Done(recognised.clone()));
        let ExperimentalFans::Offered { keys, .. } = on.experimental_fans() else {
            panic!("{:?}", on.experimental_fans());
        };
        let choice = FansOptIn {
            machine_type: "83F5".into(),
            bios: on.device.bios.clone().unwrap(),
            keys,
        };
        on.fans_opt_ins = Some(vec![choice.clone()]);
        let with = |m: &UiModel, f: &dyn Fn(&mut UiModel)| {
            let mut m = m.clone();
            f(&mut m);
            m
        };
        let bound = testing::laptop();
        bound.bind_lll();
        let mut lll = model(&bound, FirmwareTestRun::Done(recognised.clone()));
        lll.fans_opt_ins = Some(vec![choice.clone()]);
        let mut other_code = choice.clone();
        other_code
            .keys
            .values_mut()
            .for_each(|p| *p = "00".repeat(16));
        let cases = [
            (
                "no choice",
                with(&on, &|m| m.fans_opt_ins = Some(Vec::new())),
            ),
            ("not read yet", with(&on, &|m| m.fans_opt_ins = None)),
            (
                "no test",
                with(&on, &|m| m.firmware_test = FirmwareTestRun::NotRun),
            ),
            (
                "not recognised",
                with(&on, &|m| {
                    m.firmware_test = FirmwareTestRun::Done(Arc::new(testing::as_is(&laptop)));
                }),
            ),
            (
                "another BIOS",
                with(&on, &|m| m.device.bios = Some("Q7CN99WW".into())),
            ),
            (
                "other code",
                with(&on, &|m| m.fans_opt_ins = Some(vec![other_code.clone()])),
            ),
            ("LenovoLegionLinux bound", lll),
        ];
        let reads = |laptop: &legion_control_core::fake::FakeLaptop, m: &UiModel| {
            let views = FanViews::default();
            views.set(FanView::Dashboard, true);
            views.set(FanView::Performance, true);
            views.allow_experimental(m.experimental_fans_read());
            let mut sampler = Sampler::new(laptop.sysfs().clone(), views);
            let mut names = Vec::new();
            let fans = sampler.experimental_fans_through(
                |path| {
                    names.push(path.file_name().unwrap().to_string_lossy().into_owned());
                    legion_control_core::read::read_trimmed(path)
                },
                |_| false,
            );
            (
                fans.map(|f| f.len()),
                names,
                sampler.sample(true).firmware_fans,
            )
        };
        for (case, m) in &cases {
            let laptop = if *case == "LenovoLegionLinux bound" {
                &bound
            } else {
                &laptop
            };
            assert_eq!(reads(laptop, m), (None, Vec::new(), None), "{case}");
        }
        let (fans, names, sample) = reads(&laptop, &on);
        assert_eq!(fans, Some(2));
        assert_eq!(names, ["fan1_input", "fan1_max", "fan2_input", "fan2_max"]);
        assert_eq!(sample.map(|f| f.len()), Some(2));
    }

    /// Where the experimental fans could be read at all: never on a machine type of our kernel
    /// module (the 82RG) or with the support list's own fan speeds, whatever the app allows; on
    /// every other fake laptop, what the Dashboard and the Performance page read is as before
    /// while the app allows none.
    #[test]
    fn experimental_fans_never_where_fans_come_another_way() {
        use firmware_fans::{FanSet, FanView};
        use legion_control_core::fake::{FakeLaptop, Model};
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let support = laptop.sysfs().support();
            let views = FanViews::default();
            views.set(FanView::Dashboard, true);
            let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
            let possible = !support.module && !support.firmware_fans();
            assert_eq!(sampler.experimental.is_some(), possible, "{model}");
            let before = sampler.sample(true).firmware_fans;
            views.allow_experimental(FanSet::NONE.with(1).with(2));
            let after = sampler.sample(true).firmware_fans;
            if !possible {
                assert_eq!(after, before, "{model}");
            }
            let on_82rg = laptop.sysfs().machine_type().as_deref() == Some("82RG");
            if on_82rg {
                assert_eq!(after, None, "{model}");
            }
        }
    }

    /// The sensors of the LenovoLegionLinux module: only on a machine type whose sensors that
    /// project confirmed, only while the capabilities allow them and a page that shows them can be
    /// seen, only while the support list's checks still hold, and the GPU's temperature only while
    /// it is awake; elsewhere nothing changes.
    #[test]
    fn lll_sensors_only_where_confirmed_allowed_and_on_screen() {
        use firmware_fans::FanView;
        use legion_control_core::fake::{FakeLaptop, Model};
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let views = FanViews::default();
            // A load the service allowed, also where the module is not there now.
            views.allow_lll(lll::instance(laptop.sysfs()).or(Some(1)));
            views.set(FanView::Dashboard, true);
            let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
            let listed = matches!(
                model.as_str(),
                "82wm-linux-7.3"
                    | "83f5"
                    | "83f5-linux-7.2"
                    | "wmi-other-battery-7.2"
                    | "lll-0.1.11-7.3-83n2"
            );
            assert_eq!(sampler.lll.is_some(), listed, "{model}");
            let fans = sampler.sample(true).firmware_fans;
            let fans = fans.as_deref().map(<[FirmwareFan]>::len);
            // Listed, but the module is not there: no fans to show.
            let expected = match model.as_str() {
                "lll-0.1.11-7.3-83n2" => Some(2),
                _ if listed => Some(0),
                _ if sampler.firmware.is_some() => fans,
                _ => None,
            };
            assert_eq!(fans, expected, "{model}");
        }
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let views = FanViews::default();
        let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
        // Out of sight, or not allowed: not read.
        assert_eq!(sampler.sample(true).firmware_fans, None);
        views.set(FanView::Performance, true);
        assert_eq!(sampler.sample(true).firmware_fans, None);
        views.allow_lll(lll::instance(laptop.sysfs()));
        let sample = sampler.sample(true);
        let fan = |number, rpm| FirmwareFan {
            number,
            rpm: Some(rpm),
            max: None,
        };
        assert_eq!(sample.firmware_fans, Some(vec![fan(1, 2210), fan(2, 2240)]));
        // The GPU sleeps: its temperature is not read; awake, it is (here it has no value).
        assert_eq!(sample.ec_gpu_temp, None);
        let hwmon = "/sys/devices/platform/legion/hwmon/hwmon7";
        laptop.remove(&format!("{hwmon}/temp2_input"));
        laptop.put(&format!("{hwmon}/temp2_input"), "41000\n");
        assert_eq!(sampler.sample(true).ec_gpu_temp, None, "asleep");
        laptop.put(
            "/sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
            "active\n",
        );
        assert_eq!(sampler.sample(true).ec_gpu_temp, Some(41.0));
        // The module no longer bound: no fans, read at the next sample.
        laptop.remove("/sys/bus/platform/drivers/legion/legion");
        let sample = sampler.sample(true);
        assert_eq!(sample.firmware_fans, Some(Vec::new()));
        assert_eq!(sample.ec_gpu_temp, None);
        views.allow_lll(None);
        assert_eq!(sampler.sample(true).firmware_fans, None);
    }

    /// The service read `force` of one load of the LenovoLegionLinux module and gave it with the
    /// capabilities: only that load is read. Once it is gone (unloaded, or loaded again, perhaps
    /// with `force=1`), nothing of the module is read, also by a sampler started later (the app
    /// opened again while the service runs on), until the service gives another load (its next
    /// start), whatever the app saw in between.
    #[test]
    fn lll_sensors_only_from_the_load_the_service_saw() {
        use firmware_fans::FanView;
        use legion_control_core::fake::FakeLaptop;
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let seen = lll::instance(laptop.sysfs());
        assert!(seen.is_some());
        let views = FanViews::default();
        views.allow_lll(seen);
        views.set(FanView::Dashboard, true);
        let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
        let fans = |sampler: &mut Sampler| {
            let mut asked = Vec::new();
            let reading = sampler.lll_sensors_through(false, |path, _| {
                asked.push(path.to_owned());
                legion_control_core::read::read_trimmed(path)
            });
            (reading.map(|r| r.fans.len()), asked.len())
        };
        assert_eq!(fans(&mut sampler), (Some(2), 2));
        assert!(!sampler.sample(true).lll_reloaded);
        // Loaded again: a new folder while the old one is still there, so its inode is another.
        let reload = || {
            let module = laptop.sysfs().path("/sys/module/legion_laptop");
            laptop.put("/sys/module/legion_laptop.new/parameters/force", "Y\n");
            let old = laptop.sysfs().path("/sys/module/legion_laptop.old");
            let _ = fs::remove_dir_all(&old);
            fs::rename(&module, &old).unwrap();
            fs::rename(
                laptop.sysfs().path("/sys/module/legion_laptop.new"),
                &module,
            )
            .unwrap();
        };
        reload();
        let reloaded = lll::instance(laptop.sysfs());
        assert!(reloaded.is_some() && reloaded != seen);
        assert!(
            lll::sensors_dir(laptop.sysfs()).is_some(),
            "all else as before"
        );
        assert_eq!(fans(&mut sampler), (Some(0), 0));
        let sample = sampler.sample(true);
        assert_eq!(sample.firmware_fans, Some(Vec::new()));
        // Which the pages say, also the System page while the others are out of sight.
        assert!(sample.lll_reloaded);
        views.set(FanView::Dashboard, false);
        assert!(sampler.sample(true).lll_reloaded);
        views.set(FanView::Dashboard, true);
        // The app started again while the service runs on, with the answer of its start: the new
        // load is not read either.
        let mut later = Sampler::new(laptop.sysfs().clone(), views.clone());
        assert_eq!(fans(&mut later), (Some(0), 0));
        // The capabilities gone for a while (the service stopped) and back with the same answer:
        // still nothing.
        views.allow_lll(None);
        assert_eq!(fans(&mut sampler), (None, 0));
        assert!(!sampler.sample(true).lll_reloaded, "nothing allowed");
        views.allow_lll(seen);
        assert_eq!(fans(&mut sampler), (Some(0), 0));
        // The service started again and gave the new load: read at once, with no sample between
        // the two answers.
        views.allow_lll(reloaded);
        assert_eq!(fans(&mut sampler), (Some(2), 2));
        assert_eq!(fans(&mut later), (Some(2), 2));
        assert!(!sampler.sample(true).lll_reloaded);
        // Unloaded, then loaded into a folder of the same name: another load, nothing. The old folder
        // is moved, not removed: a file system may give its inode again, which sysfs does not.
        fs::rename(
            laptop.sysfs().path("/sys/module/legion_laptop"),
            laptop.sysfs().path("/sys/module/legion_laptop.unloaded"),
        )
        .unwrap();
        assert_eq!(fans(&mut sampler), (Some(0), 0));
        assert!(!sampler.sample(true).lll_reloaded, "not loaded");
        laptop.put("/sys/module/legion_laptop/refcnt", "0\n");
        laptop.put("/sys/module/legion_laptop/parameters/force", "N\n");
        assert_ne!(lll::instance(laptop.sysfs()), reloaded);
        assert_eq!(fans(&mut sampler), (Some(0), 0));
        assert!(sampler.sample(true).lll_reloaded);
        // Out of sight: nothing is looked at.
        views.set(FanView::Dashboard, false);
        assert_eq!(fans(&mut sampler), (None, 0));
    }

    /// The 83S0's firmware gives fan 1's speed for fan 2 as well: only fan 1 is read and shown.
    #[test]
    fn lll_sensors_show_only_the_fans_of_the_entry() {
        use firmware_fans::FanView;
        use legion_control_core::{fake::FakeLaptop, paths};
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.put(paths::DMI_PRODUCT_NAME, "83S0\n");
        laptop.put(paths::DMI_BIOS_VERSION, "SUCN15WW\n");
        let views = FanViews::default();
        views.allow_lll(lll::instance(laptop.sysfs()));
        views.set(FanView::Dashboard, true);
        let mut sampler = Sampler::new(laptop.sysfs().clone(), views);
        assert_eq!(sampler.lll.map(|e| e.fans), Some(1));
        let fan = FirmwareFan {
            number: 1,
            rpm: Some(2210),
            max: None,
        };
        assert_eq!(sampler.sample(true).firmware_fans, Some(vec![fan]));
    }

    /// Each file of the LenovoLegionLinux module goes through the one cache with the age its entry
    /// allows: at most a second where that module reads in the EC, five seconds where each reading
    /// is a firmware call.
    #[test]
    fn lll_sensors_are_cached_as_their_entry_says() {
        use firmware_fans::{FanView, Throttle};
        use legion_control_core::{fake::FakeLaptop, paths};
        let wmi = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        // The same tree under a machine type whose module reads in the EC.
        let ec = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        ec.put(paths::DMI_PRODUCT_NAME, "82JU\n");
        ec.put(paths::DMI_BIOS_VERSION, "GKCN65WW\n");
        let views = FanViews::default();
        views.set(FanView::Performance, true);
        let start = Instant::now();
        let ms = |ms| start + Duration::from_millis(ms);
        for (laptop, every, cached, fresh) in [
            (&ec, Duration::from_secs(1), [0, 500, 999], 1000),
            (&wmi, Duration::from_secs(5), [0, 1000, 4999], 5000),
        ] {
            views.allow_lll(lll::instance(laptop.sysfs()));
            let mut sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
            assert_eq!(sampler.lll.map(|e| e.access.every()), Some(every));
            let mut throttle = Throttle::default();
            let reads = std::cell::Cell::new(0);
            let mut sample = |at, sampler: &mut Sampler| {
                let mut ages = Vec::new();
                let reading = sampler.lll_sensors_through(false, |path, age| {
                    ages.push(age);
                    throttle.read_every(path, at, age, |path| {
                        reads.set(reads.get() + 1);
                        legion_control_core::read::read_trimmed(path)
                    })
                });
                assert!(ages.iter().all(|age| *age == every), "{ages:?}");
                reading.unwrap().fans.len()
            };
            for at in cached {
                assert_eq!(sample(ms(at), &mut sampler), 2);
            }
            assert_eq!(reads.get(), 2, "{every:?}: two fans, read once");
            assert_eq!(sample(ms(fresh), &mut sampler), 2);
            assert_eq!(reads.get(), 4, "{every:?}: read again");
        }
    }

    /// A sampler of `laptop` with both pages on screen, which allows what the app's model would: the
    /// model takes each event as the controller does.
    fn follow_sensors(
        laptop: &legion_control_core::fake::FakeLaptop,
    ) -> (Sampler, FanViews, super::super::UiModel) {
        let views = FanViews::default();
        views.set(firmware_fans::FanView::Dashboard, true);
        views.set(firmware_fans::FanView::Performance, true);
        let sampler = Sampler::new(laptop.sysfs().clone(), views.clone());
        let mut m = super::super::UiModel::empty(false);
        m.apply_device(device_info(laptop.sysfs()));
        (sampler, views, m)
    }

    /// One turn of the metrics thread, and what the app makes of it. The files of the sensors
    /// module that were read, by name.
    fn turn(
        sampler: &mut Sampler,
        views: &FanViews,
        m: &mut super::super::UiModel,
        now: Instant,
    ) -> Vec<String> {
        if let Some(state) = sampler.look_at_sensors_module(now) {
            m.apply_sensors(state);
        }
        let mut names = Vec::new();
        let gpu_awake = sampler.sysfs.dgpu_power() == DgpuPower::Active;
        sampler.sensors_module_through(true, gpu_awake, |_, _, path| {
            names.push(path.file_name().unwrap().to_string_lossy().into_owned());
            legion_control_core::read::read_trimmed(path)
        });
        m.apply_sample(sampler.sample(true));
        views.allow_sensors(m.sensors_load());
        names
    }

    /// The readings of the sensors module, from the thread to the app's model: two fans and two
    /// temperatures, shown only once the app knows the load, and never one of another load; a
    /// module that is loaded, loaded again, stops or is unloaded while the app runs is followed
    /// without a restart.
    #[test]
    fn the_sensors_module_is_read_as_the_app_knows_it() {
        use super::super::OtherFans;
        use firmware_fans::FanSet;
        use sensors_module::testing::{G1, GPU, MODEL};
        let laptop = legion_control_core::fake::FakeLaptop::new(MODEL);
        let (mut sampler, views, mut m) = follow_sensors(&laptop);
        let start = Instant::now();
        let s = |seconds| start + Duration::from_secs(seconds);
        let none = Vec::<String>::new();
        assert_eq!(turn(&mut sampler, &views, &mut m, s(0)), none);
        assert_eq!((m.other_fans(), m.firmware_fans.clone()), (None, None));
        // Loaded: at the first sample the app learns of it, at the next it has the readings.
        laptop.bind_sensors_module(&G1);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(1)), none);
        let two = FanSet::NONE.with(1).with(2);
        assert_eq!(m.other_fans(), Some(OtherFans::Module(two)));
        assert_eq!(m.firmware_fans, None);
        let cold = ["fan1_input", "fan2_input", "temp1_input"];
        assert_eq!(turn(&mut sampler, &views, &mut m, s(2)), cold);
        let rpm = |m: &super::super::UiModel| -> Vec<Option<u32>> {
            m.firmware_fans.iter().flatten().map(|f| f.rpm).collect()
        };
        assert_eq!(rpm(&m), [Some(2200), Some(2400)]);
        assert_eq!((m.ec_cpu_temp, m.gpu.temp_c), (Some(52.0), None));
        // The GPU awake: its temperature too.
        laptop.put(GPU, "active\n");
        let all = ["fan1_input", "fan2_input", "temp1_input", "temp2_input"];
        assert_eq!(turn(&mut sampler, &views, &mut m, s(3)), all);
        assert_eq!(m.gpu.temp_c, Some(47.0));
        // Loaded again with other values: nothing of either load until the app knows the new one,
        // then only its values, not those the cache held of the old one.
        laptop.bind_sensors_module(&[("fan1", "4000"), ("temp1", "60000")]);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(4)), none);
        assert_eq!((m.firmware_fans.clone(), m.ec_cpu_temp), (None, None));
        assert_eq!(m.gpu.temp_c, None);
        let left = ["fan1_input", "temp1_input"];
        assert_eq!(turn(&mut sampler, &views, &mut m, s(5)), left);
        assert_eq!((rpm(&m), m.ec_cpu_temp), (vec![Some(4000)], Some(60.0)));
        // Every reading fails and the status says why: seen at the next sample.
        laptop.remove("/sys/devices/platform/legion_control_sensors/hwmon/hwmon91/fan1_input");
        laptop.put(
            "/sys/devices/platform/legion_control_sensors/hwmon/hwmon91/fan1_input",
            "",
        );
        laptop.put(
            "/sys/devices/platform/legion_control_sensors/hwmon/hwmon91/temp1_input",
            "",
        );
        laptop.sensors_status("g1-sensors-a OK\nstopped\n");
        assert_eq!(turn(&mut sampler, &views, &mut m, s(6)), left);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(7)), none);
        assert!(m.sensors.module.as_ref().unwrap().stopped);
        assert_eq!((m.other_fans(), m.sensors_load()), (None, None));
        assert_eq!(turn(&mut sampler, &views, &mut m, s(8)), none);
        // Unloaded.
        laptop.unload_sensors_module();
        assert_eq!(turn(&mut sampler, &views, &mut m, s(9)), none);
        assert_eq!(m.sensors, SensorsState::default());
    }

    /// What the metrics thread gives the app at each turn: the sensors module before the sample,
    /// and again only when something of it changed; on the 82RG the sample alone.
    #[test]
    fn a_turn_says_what_there_is_of_the_sensors_module_first() {
        use sensors_module::testing::{G1, MODEL};
        let laptop = legion_control_core::fake::FakeLaptop::new(MODEL);
        let (mut sampler, _, _) = follow_sensors(&laptop);
        let start = Instant::now();
        let turn = |sampler: &mut Sampler, seconds| {
            let mut given = Vec::new();
            let now = start + Duration::from_secs(seconds);
            assert!(sampler.turn(now, true, |event| {
                given.push(match event {
                    MetricsEvent::Sensors(state) if state.module.is_some() => "loaded",
                    MetricsEvent::Sensors(_) => "not loaded",
                    MetricsEvent::Sample(_) => "sample",
                    _ => "another",
                });
                true
            }));
            given
        };
        assert_eq!(turn(&mut sampler, 0), ["not loaded", "sample"]);
        assert_eq!(turn(&mut sampler, 1), ["sample"]);
        laptop.bind_sensors_module(&G1);
        assert_eq!(turn(&mut sampler, 2), ["loaded", "sample"]);
        assert_eq!(turn(&mut sampler, 3), ["sample"]);
        laptop.unload_sensors_module();
        // The app is gone: the thread ends, without another sample.
        let mut given = 0;
        assert!(!sampler.turn(start + Duration::from_secs(4), true, |_| {
            given += 1;
            false
        }));
        assert_eq!(given, 1);
        let tested = legion_control_core::fake::FakeLaptop::new("82rg");
        tested.bind_sensors_module(&G1);
        let (mut sampler, _, _) = follow_sensors(&tested);
        assert_eq!(turn(&mut sampler, 0), ["sample"]);
    }

    /// Nothing of the sensors module is read while no page that shows it can be seen, while the
    /// app allows no load of it, a load that is not there, or while the LenovoLegionLinux module is
    /// bound (looked at right before); its fans not while `lenovo-wmi-other` shows one, also one
    /// that came just now, while its temperatures still are.
    #[test]
    fn the_sensors_module_is_read_only_with_every_gate() {
        use firmware_fans::FanView;
        use sensors_module::testing::{G1, add_mainline_fans, laptop};
        let laptop = laptop(&G1);
        let (mut sampler, views, mut m) = follow_sensors(&laptop);
        let start = Instant::now();
        let s = |seconds| start + Duration::from_secs(seconds);
        turn(&mut sampler, &views, &mut m, s(0));
        let cold = ["fan1_input", "fan2_input", "temp1_input"];
        let none = Vec::<String>::new();
        assert_eq!(turn(&mut sampler, &views, &mut m, s(1)), cold);
        // Out of sight: nothing is read, and what was read goes.
        views.set(FanView::Dashboard, false);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(2)), cold);
        views.set(FanView::Performance, false);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(3)), none);
        assert_eq!((m.firmware_fans.clone(), m.ec_cpu_temp), (None, None));
        views.set(FanView::Performance, true);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(4)), cold);
        // No load allowed, or another one.
        let load = views.sensors_load();
        for other in [None, load.map(|load| load + 1)] {
            views.allow_sensors(other);
            assert_eq!(turn(&mut sampler, &views, &mut m, s(5)), none);
        }
        // A firmware it does not know, whatever files it has.
        laptop.sensors_status("g1-sensors-a DIGEST\n");
        turn(&mut sampler, &views, &mut m, s(40));
        views.allow_sensors(load);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(41)), none);
        laptop.sensors_status("g1-sensors-a OK\n");
        turn(&mut sampler, &views, &mut m, s(80));
        assert_eq!(turn(&mut sampler, &views, &mut m, s(81)), cold);
        // The kernel's own driver shows its fans from now on: ours are not asked for, at once,
        // and the app shows none of them; the temperatures stay.
        add_mainline_fans(&laptop);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(82)), ["temp1_input"]);
        assert_eq!(m.firmware_fans, None);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(83)), ["temp1_input"]);
        assert!(m.sensors.mainline_fans && m.device.wmi_other_fans);
        assert_eq!((m.other_fans(), m.ec_cpu_temp), (None, Some(52.0)));
        // LenovoLegionLinux comes into use: nothing, at once.
        laptop.bind_lll();
        assert_eq!(turn(&mut sampler, &views, &mut m, s(84)), none);
        assert_eq!(turn(&mut sampler, &views, &mut m, s(85)), none);
        assert!(m.sensors.lll_bound);
        assert_eq!((m.sensors_load(), m.ec_cpu_temp), (None, None));
        // And goes: the readings are back without a restart of the app, at the next look.
        laptop.unload_lll();
        assert_eq!(turn(&mut sampler, &views, &mut m, s(115)), none);
        assert!(m.sensors_load().is_some());
        assert_eq!(turn(&mut sampler, &views, &mut m, s(116)), ["temp1_input"]);
        assert_eq!(m.ec_cpu_temp, Some(52.0));
    }

    /// Loaded again after the look of the same sample: nothing of the new load is read, and what
    /// was read while it was loaded again counts for nothing. The pages say that there is none.
    #[test]
    fn a_reload_during_a_sample_gives_no_reading() {
        use sensors_module::testing::{G1, laptop};
        let laptop = laptop(&G1);
        let (mut sampler, views, mut m) = follow_sensors(&laptop);
        turn(&mut sampler, &views, &mut m, Instant::now());
        let read = legion_control_core::read::read_trimmed;
        let gone = Some(sensors_module::Reading {
            fans: Some(Vec::new()),
            ..sensors_module::Reading::default()
        });
        let mut asked = 0;
        let during = sampler.sensors_module_through(true, false, |_, _, path| {
            asked += 1;
            if asked == 2 {
                laptop.bind_sensors_module(&G1);
            }
            read(path)
        });
        assert_eq!((asked, &during), (3, &gone));
        let mut asked = 0;
        let after = sampler.sensors_module_through(true, false, |_, _, path| {
            asked += 1;
            read(path)
        });
        assert_eq!((asked, after), (0, gone));
    }

    /// Through the app's own cache: each file at most every five seconds, but nothing the cache
    /// holds of an earlier load is given for a later one, whose hwmon device has the same number.
    #[test]
    fn the_sensors_module_is_cached_for_one_load() {
        use sensors_module::testing::{G2, laptop};
        let laptop = laptop(&G2);
        let (mut sampler, views, mut m) = follow_sensors(&laptop);
        let start = Instant::now();
        let mut fans = |sampler: &mut Sampler| {
            if let Some(state) = sampler.look_at_sensors_module(start) {
                m.apply_sensors(state);
                views.allow_sensors(m.sensors_load());
            }
            let fans = sampler.sample(true).firmware_fans.unwrap_or_default();
            fans.iter().map(|f| f.rpm).collect::<Vec<_>>()
        };
        assert_eq!(fans(&mut sampler), [Some(1800), Some(1900)]);
        laptop.bind_sensors_module(&[("fan1", "3000"), ("fan2", "3200")]);
        assert_eq!(fans(&mut sampler), [Some(3000), Some(3200)]);
    }

    /// On the 82RG nothing of the sensors module is watched, said or read, whatever is there and
    /// whatever the app would allow: its samples are those without it. Nor where the support list
    /// takes the fan speeds from `lenovo-wmi-other` are the module's fans read.
    #[test]
    fn the_sensors_module_changes_nothing_on_the_82rg() {
        use firmware_fans::FanView;
        use legion_control_core::fake::{FakeLaptop, Model};
        use sensors_module::testing::G1;
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let without = FakeLaptop::new(&model);
            laptop.bind_sensors_module(&G1);
            laptop.put(paths::SENSORS_OPT_IN, "legion_control_sensors\n");
            let support = laptop.sysfs().support();
            let sample = |laptop: &FakeLaptop| {
                let views = FanViews::default();
                views.set(FanView::Dashboard, true);
                views.allow_sensors(sensors_module::instance(laptop.sysfs()));
                let mut sampler = Sampler::new(laptop.sysfs().clone(), views);
                let state = sampler.look_at_sensors_module(Instant::now());
                let sample = sampler.sample(true);
                let temps = (sample.ec_cpu_temp, sample.ec_gpu_temp);
                (state.is_some(), sample.fans, sample.firmware_fans, temps)
            };
            let (seen, fans, firmware_fans, temps) = sample(&laptop);
            let before = sample(&without);
            assert_eq!(seen, !support.module, "{model}");
            assert_eq!(fans, before.1, "{model}");
            if support.module {
                assert_eq!((firmware_fans, temps), (before.2, before.3), "{model}");
            } else if support.firmware_fans() {
                assert_eq!(firmware_fans, before.2, "{model}");
            }
        }
    }

    /// How long the NVIDIA GPU has been awake is read only on battery and while it is awake, from
    /// its runtime PM files.
    #[test]
    fn the_gpu_awake_time_only_on_battery_and_while_awake() {
        use legion_control_core::fake::FakeLaptop;
        const GPU: &str = "/sys/bus/pci/devices/0000:01:00.0/power";
        let laptop = FakeLaptop::new("82rg");
        let mut sampler = Sampler::new(laptop.sysfs().clone(), FanViews::default());
        let awake_ms = |sampler: &mut Sampler| sampler.sample(true).dgpu_awake.map(|a| a.ms);
        // Plugged in, asleep.
        assert_eq!(awake_ms(&mut sampler), None);
        // Plugged in, awake: nothing is read.
        laptop.put(&format!("{GPU}/runtime_status"), "active");
        laptop.unreadable(&format!("{GPU}/runtime_active_time"));
        assert_eq!(awake_ms(&mut sampler), None);
        laptop.remove(&format!("{GPU}/runtime_active_time"));
        laptop.put(&format!("{GPU}/runtime_active_time"), "100000");
        // On battery: from now on.
        laptop.put("/sys/class/power_supply/ADP0/online", "0");
        assert_eq!(awake_ms(&mut sampler), Some(0));
        laptop.put(&format!("{GPU}/runtime_active_time"), "160000");
        assert_eq!(awake_ms(&mut sampler), Some(60_000));
        // It slept in between.
        laptop.put(&format!("{GPU}/runtime_suspended_time"), "13480000");
        laptop.put(&format!("{GPU}/runtime_active_time"), "161000");
        assert_eq!(awake_ms(&mut sampler), Some(0));
        laptop.put(&format!("{GPU}/runtime_active_time"), "281000");
        let sample = sampler.sample(true);
        assert_eq!(
            sample.dgpu_awake,
            Some(DgpuAwake {
                ms: 120_000,
                sleep_off: false,
                screen: false,
                seen_asleep: true,
            })
        );
        assert!(sample.boottime.is_some());
        // Asleep again, then awake: starts over.
        laptop.put(&format!("{GPU}/runtime_status"), "suspended");
        assert_eq!(awake_ms(&mut sampler), None);
        laptop.put(&format!("{GPU}/runtime_status"), "active");
        assert_eq!(awake_ms(&mut sampler), Some(0));
    }

    /// The awake warning on a laptop of the mainline drivers alone (the 83F5): the service tells no
    /// GPU mode there, so plain Hybrid comes from the app's own reading of the GPU that drives the
    /// built-in screen. Where that can't be read, nothing is said; and nothing before the GPU was
    /// seen asleep once.
    #[test]
    fn the_gpu_awake_warning_on_a_laptop_of_the_mainline_drivers() {
        use legion_control_core::fake::FakeLaptop;

        use crate::pages::graphics::{AwakeNow, awake_now};
        const GPU: &str = "/sys/bus/pci/devices/0000:02:00.0";
        let laptop = FakeLaptop::new("83f5");
        laptop.put("/sys/class/power_supply/ADP0/online", "0");
        laptop.put("/sys/class/power_supply/BAT0/status", "Discharging");
        laptop.put(&format!("{GPU}/power/control"), "auto");
        laptop.put(&format!("{GPU}/power/runtime_suspended_time"), "500000");
        let state = laptop.sysfs().state();
        assert_eq!(state.gpu_mode, None, "the service tells no mode");
        let look = |sampler: &mut Sampler| {
            let mut m = super::super::UiModel::empty(false);
            m.apply_device(device_info(laptop.sysfs()));
            m.apply_state(&state);
            m.apply_sample(sampler.sample(true));
            m
        };
        let awake = |active_ms: &str| {
            laptop.put(&format!("{GPU}/power/runtime_status"), "active");
            laptop.put(&format!("{GPU}/power/runtime_active_time"), active_ms);
        };
        // Awake on battery for 2 minutes, never seen asleep: nothing.
        let mut sampler = Sampler::new(laptop.sysfs().clone(), FanViews::default());
        awake("1000");
        look(&mut sampler);
        awake("121000");
        let m = look(&mut sampler);
        assert!(m.device.nvidia_dgpu);
        assert_eq!(
            m.gpu.awake.map(|a| (a.ms, a.seen_asleep)),
            Some((120_000, false))
        );
        assert_eq!(awake_now(&m), None);
        // Seen asleep, awake again for 2 minutes; the tree has no built-in screen: the mode is not
        // known, nothing is said.
        laptop.put(&format!("{GPU}/power/runtime_status"), "suspended");
        look(&mut sampler);
        awake("122000");
        look(&mut sampler);
        awake("242000");
        let m = look(&mut sampler);
        assert_eq!(
            m.gpu.awake.map(|a| (a.ms, a.seen_asleep)),
            Some((120_000, true))
        );
        assert_eq!(crate::pages::graphics::running_mode(&m), None);
        assert_eq!(awake_now(&m), None);
        // The built-in screen on the Intel GPU's card: plain Hybrid, the warning.
        laptop.put("/sys/class/drm/card1-eDP-1/status", "connected");
        let card = laptop
            .root()
            .join("sys/bus/pci/devices/0000:00:02.0/drm/card1");
        fs::create_dir_all(&card).unwrap();
        std::os::unix::fs::symlink(
            &card,
            laptop.root().join("sys/class/drm/card1-eDP-1/device"),
        )
        .unwrap();
        let m = look(&mut sampler);
        assert_eq!(
            crate::pages::graphics::running_mode(&m),
            Some(GpuMode::Hybrid)
        );
        assert_eq!(awake_now(&m), Some(AwakeNow::Awake { minutes: 2 }));
        // Another maker's discrete GPU: no switch (nothing is read for it either).
        laptop.put(&format!("{GPU}/vendor"), "0x1002");
        let device = device_info(laptop.sysfs());
        assert!(device.has_dgpu && !device.nvidia_dgpu);
        assert!(!device_info(FakeLaptop::new("no-dgpu").sysfs()).nvidia_dgpu);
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
            // Where the LenovoLegionLinux module holds GameZone's WMI device, no mode is read.
            if lll::Lll::detect(laptop.sysfs()).holds_gamezone() {
                let mut sampler = Sampler::new(laptop.sysfs().clone(), FanViews::default());
                fs::write(&file, balanced).unwrap();
                assert_eq!(sampler.local_mode(Instant::now()), ModeReading::default());
                continue;
            }
            // Also where it was bound with force=1: used only on the machine types it was tested on.
            laptop.bind_our_module();
            let module = laptop.sysfs().find_hwmon().is_some();
            let on_82rg = laptop.sysfs().machine_type().as_deref() == Some("82RG");
            assert_eq!(module, on_82rg, "{model}");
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
                let state = sampler.sysfs.state_with(reading, None);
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

    /// While the service does not run, a read that finds both charging modes on is not repeated every
    /// second: the kernel logs each one as an error.
    #[test]
    fn both_charging_modes_on_is_read_once_in_a_while() {
        use legion_control_core::{BatteryMode, fake::FakeLaptop};
        let laptop = FakeLaptop::new("82rg");
        laptop.put(paths::BAT_CHARGE_TYPES, legion_control_core::fake::EINVAL);
        let mut sampler = Sampler::new(laptop.sysfs().clone(), FanViews::default());
        let mut both_on = || {
            let state = sampler.sample(false).local_state.unwrap();
            (state.battery_mode, state.battery_both_on)
        };
        let conservation = Some(BatteryMode::Conservation);
        assert_eq!(both_on(), (conservation, true));
        // Ended meanwhile: the answer is kept for a minute.
        laptop.put(paths::BAT_CHARGE_TYPES, "Fast [Standard] Long_Life\n");
        assert_eq!(both_on(), (conservation, true));
        // The capabilities, which read the same file, wait as long.
        sampler.caps_read = Instant::now().checked_sub(CAPS_EVERY);
        assert!(sampler.sample(false).local_caps.is_none());
        sampler.both_on_read = Instant::now().checked_sub(BOTH_ON_EVERY);
        let sample = sampler.sample(false);
        assert!(sample.local_caps.is_some());
        let mode = |sample: Sample| sample.local_state.unwrap().battery_mode;
        assert_eq!(mode(sample), Some(BatteryMode::Normal));
        // Any other answer is read every time.
        laptop.put(paths::BAT_CHARGE_TYPES, "[Fast] Standard Long_Life\n");
        assert_eq!(mode(sampler.sample(false)), Some(BatteryMode::Rapid));

        // An answer that may be wrong is not kept.
        laptop.put(paths::BAT_CHARGE_TYPES, legion_control_core::fake::EINVAL);
        let late = std::path::Path::new(paths::BAT_CHARGE_TYPES)
            .with_file_name(legion_control_core::fake::LATE);
        laptop.put(late.to_str().unwrap(), "");
        assert_eq!(mode(sampler.sample(false)), conservation);
        laptop.remove(late.to_str().unwrap());
        laptop.put(paths::BAT_CHARGE_TYPES, "[Fast] Standard Long_Life\n");
        assert_eq!(mode(sampler.sample(false)), Some(BatteryMode::Rapid));

        // The service ran in between: what was kept from before it is old.
        laptop.put(paths::BAT_CHARGE_TYPES, legion_control_core::fake::EINVAL);
        assert_eq!(mode(sampler.sample(false)), conservation);
        assert!(sampler.sample(true).local_state.is_none());
        laptop.put(paths::BAT_CHARGE_TYPES, "Fast [Standard] Long_Life\n");
        assert_eq!(mode(sampler.sample(false)), Some(BatteryMode::Normal));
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
