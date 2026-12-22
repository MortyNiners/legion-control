//! The read-only sensors module (`legion_control_sensors`, `kernel/sensors`): fan speeds and, on
//! some models, temperatures of the embedded controller on laptops our full kernel module is not
//! for. The user turns it on with `sudo legion-control-sensors enable`; the module itself compares
//! the firmware with those it knows and has a reading only where all of it is the same.
//!
//! The metrics thread watches it ([`Watch`]), so the app notices without a restart when it is
//! loaded, loaded again, unloaded, or stops asking a firmware that answers too slowly. Only on a
//! Lenovo laptop whose machine type the project did not test: elsewhere there is no [`Watch`], and
//! no path of the module is looked at.
//! * At each sample: whether its folder below `/sys/module` is there and which one (its inode, as
//!   [`legion_control_core::lll::instance`]), and whether the file is there that has it loaded at
//!   each start. Two `stat`s.
//! * When that folder changed, and every [`LOOK_EVERY`]: its `status`, and which readings its hwmon
//!   device has, from the names in its folder. No reading is read for it, so the firmware is asked
//!   nothing.
//!
//! A reading (`fanN_input`, `tempN_input`) is a firmware call. It is read only while all of these
//! hold, looked at again right before: the module is the load the app's model shows
//! ([`FanViews::sensors_load`]), knows this firmware and did not stop; the LenovoLegionLinux
//! module is not bound; a page that shows the reading can be seen. A fan also needs that
//! `lenovo-wmi-other` shows none, so that no speed is asked for or shown twice; the GPU's temperature
//! also that the GPU is awake. Every file goes through the app's one cache
//! ([`firmware_fans::read_shared`], five seconds), which System › Sensors shares.
//!
//! [`FanViews::sensors_load`]: super::firmware_fans::FanViews::sensors_load

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use legion_control_core::{
    KernelCode,
    ids::SENSORS_MODULE,
    lll::Lll,
    paths,
    read::{Sysfs, read_trimmed},
};

use super::firmware_fans::{self, FanSet, FirmwareFan};

/// How often its `status` is read again, and whether `lenovo-wmi-other` shows a fan or the
/// LenovoLegionLinux module is loaded or bound.
const LOOK_EVERY: Duration = Duration::from_secs(30);
/// The channel of the GPU's temperature; `temp1` is the processor's.
pub const GPU_TEMP_CHANNEL: u32 = 2;
/// More lines than its `status` can have.
const MAX_LINES: usize = 64;

/// What the app knows of the sensors module.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SensorsState {
    /// The module, while it is loaded and its `status` can be read.
    pub module: Option<SensorsModule>,
    /// Its folder below `/sys/module` is there. Without [`Self::module`] it is still loading, or
    /// it crashed while it did.
    pub present: bool,
    /// The user turned it on: it is loaded at each start.
    pub opted_in: bool,
    /// `lenovo-wmi-other` shows at least one fan.
    pub mainline_fans: bool,
    /// The LenovoLegionLinux module is bound to the laptop: nothing of this one is read.
    pub lll_bound: bool,
    /// The LenovoLegionLinux module is loaded, bound or not: `legion-control-sensors` neither
    /// turns this one on nor loads it then.
    pub lll_loaded: bool,
}

impl SensorsState {
    /// The user turned it on, and it is not there.
    pub fn missing(&self) -> bool {
        self.opted_in && !self.present
    }
}

/// One load of the module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SensorsModule {
    /// Which load: the inode of its folder below `/sys/module`.
    pub instance: u64,
    pub version: Option<String>,
    /// It asks the firmware nothing more until the next start: the answers took too long.
    pub stopped: bool,
    /// Each firmware it knows, and the code for this laptop.
    pub codes: Vec<(String, String)>,
    pub fans: FanSet,
    pub cpu_temp: bool,
    pub gpu_temp: bool,
}

impl SensorsModule {
    /// One of the firmwares it knows is this laptop's.
    fn knows_the_firmware(&self) -> bool {
        self.codes
            .iter()
            .any(|(_, code)| code == KernelCode::Ok.as_str())
    }

    /// Its readings may be asked for: it knows the firmware, and did not stop.
    pub fn readable(&self) -> bool {
        !self.stopped && self.knows_the_firmware()
    }

    /// The names of its readings (`fan1`, `temp1`).
    pub fn channels(&self) -> Vec<String> {
        let fans = self.fans.numbers().map(|n| format!("fan{n}"));
        let temps = [(self.cpu_temp, 1), (self.gpu_temp, GPU_TEMP_CHANNEL)];
        let temps = temps.into_iter().filter(|(there, _)| *there);
        fans.chain(temps.map(|(_, n)| format!("temp{n}"))).collect()
    }
}

/// The laptop is one the module is for: a Lenovo whose machine type is not one of our full kernel
/// module's. Elsewhere none of its files is looked at.
pub fn may_be_here(sysfs: &Sysfs) -> bool {
    !sysfs.module_in_use()
        && read_trimmed(&sysfs.path(paths::DMI_SYS_VENDOR)).as_deref() == Some("LENOVO")
}

/// Which load of the module is there: the inode of its folder. One `stat`.
pub fn instance(sysfs: &Sysfs) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(module_dir(sysfs))
        .ok()
        .map(|meta| meta.ino())
}

fn module_dir(sysfs: &Sysfs) -> PathBuf {
    sysfs.path(paths::SYS_MODULE).join(SENSORS_MODULE)
}

/// The module as it is now, with the folder of its hwmon device where it has a reading, or `None`
/// while it is not loaded or its `status` is not there yet. The load is looked at before and
/// after, so that one that came in between is not taken for the one read. No firmware call.
pub fn look(sysfs: &Sysfs) -> Option<(SensorsModule, Option<PathBuf>)> {
    let before = instance(sysfs)?;
    let status = fs::read_to_string(sysfs.path(paths::SENSORS_DEVICE).join("status")).ok()?;
    let mut stopped = false;
    let mut codes = Vec::new();
    for line in status.lines().take(MAX_LINES) {
        match line.trim().split_once(' ') {
            Some((id, code)) => codes.push((id.to_owned(), code.trim().to_owned())),
            None => stopped |= line.trim() == "stopped",
        }
    }
    let dir = hwmon(sysfs);
    let names = dir.as_deref().map(file_names).unwrap_or_default();
    let has = |file: &str| names.iter().any(|name| name == file);
    let module = SensorsModule {
        instance: before,
        version: read_trimmed(&module_dir(sysfs).join("version")).filter(|v| !v.is_empty()),
        stopped,
        codes,
        fans: (1..=8)
            .filter(|n| has(&format!("fan{n}_input")))
            .fold(FanSet::NONE, FanSet::with),
        cpu_temp: has("temp1_input"),
        gpu_temp: has(&format!("temp{GPU_TEMP_CHANNEL}_input")),
    };
    (instance(sysfs) == Some(before)).then_some((module, dir))
}

/// The module's own hwmon device, by its place below the module's platform device; named by its
/// link in `/sys/class/hwmon`, the path the cache knows its files by.
fn hwmon(sysfs: &Sysfs) -> Option<PathBuf> {
    let names = file_names(&sysfs.path(paths::SENSORS_DEVICE).join("hwmon"));
    let mut found = names.iter().filter(|name| name.starts_with("hwmon"));
    let one = found.next()?;
    let dir = sysfs.path(paths::HWMON_ROOT).join(one);
    let ours = found.next().is_none()
        && read_trimmed(&dir.join("name")).as_deref() == Some(SENSORS_MODULE);
    ours.then_some(dir)
}

fn file_names(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// `lenovo-wmi-other` shows at least one fan. Reads the `name` of the hwmon devices and lists that
/// one's folder: no firmware call.
pub fn mainline_fans(sysfs: &Sysfs) -> bool {
    fs::read_dir(sysfs.path(paths::HWMON_ROOT))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .any(|dir| {
            read_trimmed(&dir.join("name")).as_deref() == Some(firmware_fans::CHIP)
                && firmware_fans::has_fans(&dir)
        })
}

/// Before a reading of the load `instance`, whose hwmon device is `dir`: what the cache holds of an
/// earlier load goes, which may have had a device of the same number.
pub fn begin_reading(instance: u64, dir: &Path) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    if LAST.swap(instance, Ordering::Relaxed) != instance {
        firmware_fans::forget(dir);
    }
}

/// What the module reads of this laptop right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    /// `None` where its fans are not wanted.
    pub fans: Option<Vec<FirmwareFan>>,
    pub cpu_c: Option<f64>,
    pub gpu_c: Option<f64>,
    /// Something was read, and nothing of it had a value: the module may have stopped.
    pub failed: bool,
}

/// Reads `module`'s hwmon device in `dir`, each file through `read`: its fans where they are
/// `wanted`, its temperatures, the GPU's only while that is awake. Never another file.
pub fn read(
    dir: &Path,
    module: &SensorsModule,
    fans_wanted: bool,
    gpu_awake: bool,
    mut read: impl FnMut(&Path) -> Option<String>,
) -> Reading {
    let (mut asked, mut answered) = (false, false);
    let mut value = |channel: String| -> Option<f64> {
        let value = read(&dir.join(format!("{channel}_input"))).and_then(|v| v.parse().ok());
        asked = true;
        answered |= value.is_some();
        value
    };
    let fans = (fans_wanted && !module.fans.is_empty()).then(|| {
        let fans = module.fans.numbers().map(|number| FirmwareFan {
            number,
            rpm: value(format!("fan{number}")).map(|rpm| rpm as u32),
            max: None,
        });
        fans.collect()
    });
    let mut celsius = |there: bool, n: u32| {
        there
            .then(|| value(format!("temp{n}")))
            .flatten()
            .map(|m| m / 1000.0)
    };
    let cpu_c = celsius(module.cpu_temp, 1);
    let gpu_c = celsius(module.gpu_temp && gpu_awake, GPU_TEMP_CHANNEL);
    Reading {
        fans,
        cpu_c,
        gpu_c,
        failed: asked && !answered,
    }
}

/// Watches the module for the metrics thread.
pub struct Watch {
    state: SensorsState,
    /// The folder of its hwmon device.
    dir: Option<PathBuf>,
    /// The load seen last, also while its `status` was not there yet.
    instance: Option<u64>,
    /// When `status` was read last, and when what else there is was looked at; `None`: again now.
    status_read: Option<Instant>,
    others_seen: Option<Instant>,
    /// The state was given once.
    given: bool,
}

impl Watch {
    /// `None` on a laptop the module is not for: nothing of it is looked at there.
    pub fn new(sysfs: &Sysfs) -> Option<Self> {
        may_be_here(sysfs).then(|| Self {
            state: SensorsState::default(),
            dir: None,
            instance: None,
            status_read: None,
            others_seen: None,
            given: false,
        })
    }

    /// Looks again, as the module's doc says. The state when it changed, and the first time.
    pub fn look(&mut self, sysfs: &Sysfs, now: Instant) -> Option<SensorsState> {
        let due = |last: Option<Instant>| {
            last.is_none_or(|at| now.saturating_duration_since(at) >= LOOK_EVERY)
        };
        let before = self.state.clone();
        let instance = instance(sysfs);
        self.state.present = instance.is_some();
        // A file, or a link to one: systemd follows it.
        self.state.opted_in = fs::metadata(sysfs.path(paths::SENSORS_OPT_IN)).is_ok();
        let changed = self.instance != instance;
        self.instance = instance;
        if instance.is_none() {
            (self.state.module, self.dir) = (None, None);
        } else if changed || self.state.module.is_none() || due(self.status_read) {
            let found = look(sysfs);
            // `None` too when another load came in between: the next sample looks again.
            self.dir = found.as_ref().and_then(|(_, dir)| dir.clone());
            self.state.module = found.map(|(module, _)| module);
            self.status_read = Some(now);
        }
        if due(self.others_seen) {
            self.state.mainline_fans = mainline_fans(sysfs);
            let lll = Lll::detect(sysfs);
            (self.state.lll_bound, self.state.lll_loaded) = (lll.bound(), lll.loaded);
            self.others_seen = Some(now);
        }
        let first = !std::mem::replace(&mut self.given, true);
        (first || self.state != before).then(|| self.state.clone())
    }

    /// The module and the folder of its hwmon device, where its readings may be asked for: it is
    /// the load `load`, still the one that is there, knows this firmware and did not stop.
    pub fn readable(&self, sysfs: &Sysfs, load: u64) -> Option<(&SensorsModule, &Path)> {
        let module = self.state.module.as_ref()?;
        let same = module.instance == load && instance(sysfs) == Some(load);
        (same && module.readable()).then_some((module, self.dir.as_deref()?))
    }

    /// The load it saw last.
    pub fn load(&self) -> Option<u64> {
        self.instance
    }

    /// Every reading failed: `status` is read again at the next sample, which says whether the
    /// module stopped.
    pub fn failed(&mut self) {
        self.status_read = None;
    }

    /// Something else showed otherwise than at the last look (a fan of `lenovo-wmi-other`, the
    /// LenovoLegionLinux module): looked at again at the next sample.
    pub fn others_changed(&mut self) {
        self.others_seen = None;
    }
}

/// Laptops with the module for the tests: the 83LU's tree (Linux 7.3, no list of ours names it, no
/// fan of `lenovo-wmi-other`, its NVIDIA GPU asleep), with the readings each family has.
#[cfg(test)]
pub(crate) mod testing {
    use legion_control_core::fake::FakeLaptop;

    pub const MODEL: &str = "83lu-linux-7.3";
    pub const GPU: &str = "/sys/bus/pci/devices/0000:01:00.0/power/runtime_status";
    /// Two fans and two temperatures.
    pub const G1: [(&str, &str); 4] = [
        ("fan1", "2200"),
        ("fan2", "2400"),
        ("temp1", "52000"),
        ("temp2", "47000"),
    ];
    /// Two fans and the processor's temperature.
    pub const G0: [(&str, &str); 3] = [("fan1", "1600"), ("fan2", "1700"), ("temp1", "48000")];
    /// Two fans.
    pub const G2: [(&str, &str); 2] = [("fan1", "1800"), ("fan2", "1900")];

    pub fn laptop(channels: &[(&str, &str)]) -> FakeLaptop {
        let laptop = FakeLaptop::new(MODEL);
        laptop.bind_sensors_module(channels);
        laptop
    }

    /// `lenovo-wmi-other` shows two fans here too.
    pub fn add_mainline_fans(laptop: &FakeLaptop) {
        let dir = "/sys/class/hwmon/hwmon7";
        laptop.put(&format!("{dir}/name"), "lenovo_wmi_other\n");
        laptop.put(&format!("{dir}/fan1_input"), "3100\n");
        laptop.put(&format!("{dir}/fan2_input"), "3300\n");
    }
}

#[cfg(test)]
mod tests {
    use std::{ffi::CString, os::unix::ffi::OsStrExt as _, sync::mpsc, thread};

    use legion_control_core::fake::{FakeLaptop, Model};

    use super::{
        testing::{G0, G1, G2, add_mainline_fans, laptop},
        *,
    };

    fn at(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    /// The states of one laptop over time: loading (a folder without a `status`), loaded, loaded
    /// again, stopped, unloaded, turned on and off; and nothing said while nothing changes.
    #[test]
    fn the_watch_follows_the_module() {
        let laptop = FakeLaptop::new(testing::MODEL);
        let sysfs = laptop.sysfs();
        let mut watch = Watch::new(sysfs).expect("a Lenovo the project did not test");
        let start = Instant::now();
        // The first look always says what there is.
        assert_eq!(watch.look(sysfs, start), Some(SensorsState::default()));
        assert_eq!(watch.look(sysfs, at(start, 1)), None);
        // Turned on, waiting for the next start.
        laptop.put(paths::SENSORS_OPT_IN, "legion_control_sensors\n");
        let state = watch.look(sysfs, at(start, 2)).unwrap();
        assert!(state.opted_in && state.missing() && state.module.is_none());
        // While it loads: there, and nothing to read yet.
        laptop.begin_sensors_module();
        let state = watch.look(sysfs, at(start, 3)).unwrap();
        assert!(state.present && !state.missing() && state.module.is_none());
        assert_eq!(watch.look(sysfs, at(start, 4)), None);
        // Its status appears in the folder seen already: read at the next sample.
        let folder = instance(sysfs);
        laptop.sensors_status("g1-sensors-a DIGEST\ng2-fan-g OK\n");
        let state = watch.look(sysfs, at(start, 5)).unwrap();
        let module = state.module.unwrap();
        assert_eq!(Some(module.instance), folder);
        assert_eq!(module.version.as_deref(), Some("0.1.0"));
        assert_eq!(
            module.codes,
            [
                ("g1-sensors-a".to_owned(), "DIGEST".to_owned()),
                ("g2-fan-g".to_owned(), "OK".to_owned())
            ]
        );
        assert!(module.channels().is_empty());
        // Loaded again, with readings: another load, at once.
        laptop.bind_sensors_module(&G1);
        let state = watch.look(sysfs, at(start, 6)).unwrap();
        let module = state.module.unwrap();
        assert_ne!(Some(module.instance), folder);
        assert_eq!(module.channels(), ["fan1", "fan2", "temp1", "temp2"]);
        assert!(module.readable());
        assert_eq!(watch.load(), Some(module.instance));
        // It stops: seen at the next look at its status, half a minute later at most.
        laptop.sensors_status("g1-sensors-a OK\nstopped\n");
        assert_eq!(watch.look(sysfs, at(start, 35)), None);
        let state = watch.look(sysfs, at(start, 36)).unwrap();
        let module = state.module.unwrap();
        assert!(module.stopped && !module.readable());
        // Or at the next sample, once every reading failed.
        laptop.sensors_status("g1-sensors-a OK\n");
        assert_eq!(watch.look(sysfs, at(start, 37)), None);
        watch.failed();
        assert!(
            !watch
                .look(sysfs, at(start, 38))
                .unwrap()
                .module
                .unwrap()
                .stopped
        );
        // Unloaded, and turned off.
        laptop.unload_sensors_module();
        assert!(watch.look(sysfs, at(start, 39)).unwrap().missing());
        assert_eq!(watch.load(), None);
        laptop.remove(paths::SENSORS_OPT_IN);
        assert_eq!(
            watch.look(sysfs, at(start, 40)),
            Some(SensorsState::default())
        );
    }

    /// A fan of `lenovo-wmi-other` and the LenovoLegionLinux module may come after the app started.
    #[test]
    fn the_watch_sees_other_drivers_that_come_later() {
        let laptop = laptop(&G2);
        let sysfs = laptop.sysfs();
        let mut watch = Watch::new(sysfs).unwrap();
        let start = Instant::now();
        let state = watch.look(sysfs, start).unwrap();
        assert!(!state.mainline_fans && !state.lll_bound && !state.lll_loaded);
        add_mainline_fans(&laptop);
        assert_eq!(watch.look(sysfs, at(start, 29)), None);
        assert!(watch.look(sysfs, at(start, 30)).unwrap().mainline_fans);
        laptop.bind_lll();
        assert_eq!(watch.look(sysfs, at(start, 31)), None);
        watch.others_changed();
        let state = watch.look(sysfs, at(start, 32)).unwrap();
        assert!(state.lll_bound && state.lll_loaded);
        // And go while it runs: first its driver lets go of the laptop, then it is unloaded.
        laptop.release_lll();
        let state = watch.look(sysfs, at(start, 62)).unwrap();
        assert!(!state.lll_bound && state.lll_loaded);
        laptop.unload_lll();
        let state = watch.look(sysfs, at(start, 92)).unwrap();
        assert!(!state.lll_bound && !state.lll_loaded);
    }

    /// Only on a Lenovo whose machine type is not one of our full kernel module's: elsewhere there
    /// is no watch, so nothing of the module is looked at, whatever is there.
    #[test]
    fn no_watch_where_the_module_is_not_for() {
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            laptop.bind_sensors_module(&G1);
            laptop.put(paths::SENSORS_OPT_IN, "legion_control_sensors\n");
            let tested = laptop.sysfs().support().module;
            assert_eq!(tested, is_82rg(&laptop), "{model}");
            assert_eq!(Watch::new(laptop.sysfs()).is_none(), tested, "{model}");
        }
        let laptop = laptop(&G1);
        laptop.put(paths::DMI_SYS_VENDOR, "Some Vendor\n");
        assert!(Watch::new(laptop.sysfs()).is_none());
    }

    fn is_82rg(laptop: &FakeLaptop) -> bool {
        laptop.sysfs().machine_type().as_deref() == Some("82RG")
    }

    /// Learning about the module asks the firmware nothing: with readings that never answer (pipes
    /// nobody writes to, so whoever opens one waits for ever) every look still ends, and says which
    /// readings there are.
    #[test]
    fn looking_at_the_module_reads_no_reading() {
        let laptop = laptop(&G1);
        for (channel, _) in G1 {
            let file = laptop.sysfs().path(&format!(
                "{}/hwmon/hwmon91/{channel}_input",
                paths::SENSORS_DEVICE
            ));
            fs::remove_file(&file).unwrap();
            let name = CString::new(file.as_os_str().as_bytes()).unwrap();
            // SAFETY: `name` is a valid C string that lives across the call.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        }
        let sysfs = laptop.sysfs().clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut watch = Watch::new(&sysfs).unwrap();
            let start = Instant::now();
            let state = watch.look(&sysfs, start).unwrap();
            for seconds in 1..100 {
                watch.look(&sysfs, at(start, seconds));
            }
            let _ = tx.send(state.module.map(|module| module.channels()));
        });
        let found = rx.recv_timeout(Duration::from_secs(20));
        assert_eq!(
            found.expect("a look waited for a reading").unwrap(),
            ["fan1", "fan2", "temp1", "temp2"]
        );
    }

    /// Only the module's own hwmon device counts: one of the same name elsewhere is not it.
    #[test]
    fn only_its_own_hwmon_device_counts() {
        let laptop = laptop(&[]);
        let other = "/sys/class/hwmon/hwmon40";
        laptop.put(&format!("{other}/name"), "legion_control_sensors\n");
        laptop.put(&format!("{other}/fan1_input"), "2000\n");
        let (module, dir) = look(laptop.sysfs()).unwrap();
        assert_eq!((module.channels().len(), dir), (0, None));
        laptop.bind_sensors_module(&G2);
        let (module, dir) = look(laptop.sysfs()).unwrap();
        assert_eq!(module.channels(), ["fan1", "fan2"]);
        assert!(dir.unwrap().ends_with("sys/class/hwmon/hwmon91"));
    }

    /// The readings of each family, and only the files of those that are wanted.
    #[test]
    fn reads_the_wanted_inputs_alone() {
        let reading = |channels: &[(&str, &str)], fans: bool, gpu_awake: bool| {
            let laptop = laptop(channels);
            let (module, dir) = look(laptop.sysfs()).unwrap();
            let mut names = Vec::new();
            let reading = read(&dir.unwrap(), &module, fans, gpu_awake, |path| {
                names.push(path.file_name().unwrap().to_string_lossy().into_owned());
                read_trimmed(path)
            });
            (reading, names)
        };
        let rpm = |reading: &Reading| -> Vec<(u32, Option<u32>)> {
            let fans = reading.fans.iter().flatten();
            fans.map(|fan| (fan.number, fan.rpm)).collect()
        };
        let (g1, names) = reading(&G1, true, true);
        assert_eq!(rpm(&g1), [(1, Some(2200)), (2, Some(2400))]);
        assert_eq!((g1.cpu_c, g1.gpu_c), (Some(52.0), Some(47.0)));
        assert_eq!(
            names,
            ["fan1_input", "fan2_input", "temp1_input", "temp2_input"]
        );
        // The GPU asleep; the fans from elsewhere.
        let (g1, names) = reading(&G1, false, false);
        assert_eq!((g1.fans, g1.cpu_c, g1.gpu_c), (None, Some(52.0), None));
        assert_eq!(names, ["temp1_input"]);
        let (g0, names) = reading(&G0, true, true);
        assert_eq!((g0.cpu_c, g0.gpu_c), (Some(48.0), None));
        assert_eq!(names, ["fan1_input", "fan2_input", "temp1_input"]);
        let (g2, _) = reading(&G2, true, true);
        assert_eq!(rpm(&g2), [(1, Some(1800)), (2, Some(1900))]);
        assert_eq!((g2.cpu_c, g2.gpu_c, g2.failed), (None, None, false));
        // Nothing asked is no failure; everything asked without an answer is one.
        assert!(!reading(&G2, false, true).0.failed);
        let (failed, _) = reading(&[("fan1", "no"), ("temp1", "")], true, true);
        assert!(failed.failed);
        assert_eq!(rpm(&failed), [(1, None)]);
    }
}
