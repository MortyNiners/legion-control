//! The fan speeds of `lenovo-wmi-other` (Linux 7.0 and later, where the firmware describes its
//! fans), for the Dashboard and the Performance page of a machine type whose owner tested them,
//! or whose readings another project or person confirmed (`Support::firmware_fans`).
//!
//! Every reading of `fanN_input` is a firmware call. So the whole app reads each file of the chip
//! at most every [`EVERY`], through one cache ([`read_shared`]) that the System page's sensors and
//! the metrics thread share. Only `fanN_input` and `fanN_max` are read for the two pages, never
//! `fanN_target`, `fanN_div` or `fanN_min`, and the metrics thread reads them only while one of the
//! two pages can be seen ([`FanViews`]). Every fan the chip has is read, not only the first two:
//! some models have more (the 83RU has a `fan4`). The Dashboard's tile and the Performance page's
//! cards keep room for the first [`SHOWN`]; the Dashboard's fan panel lists them all, as the
//! System page's sensors do. The same cache serves the sensors of the
//! LenovoLegionLinux module ([`super::lll_sensors`]), each file at most as often as that module
//! reads it without a firmware call or with one ([`read_shared_every`]).
//!
//! Elsewhere the same fans may be shown as experimental, where the user turned them on for this
//! machine type after the firmware test recognised the code of each fan call
//! (`UiModel::experimental_fans`): then only the fans of [`recognised`] are read, by the same
//! rules, and the metrics thread is told which ones ([`FanViews::allow_experimental`]). A fan whose
//! call the test did not check (a `fan3`) is never read, and the second one not where the test
//! found that it reads the first one's speed.
//!
//! Where that driver shows no fan, the read-only sensors module may ([`super::sensors_module`]):
//! its files go through the same cache, and [`FanViews`] tells the metrics thread which load of it
//! may be read.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use legion_control_core::{
    FirmwareFunction, FirmwareTest, Generation, Verdict,
    fwtest::{catalogue, known::Key},
    read::read_trimmed,
};

/// The hwmon `name` of the chip.
pub const CHIP: &str = "lenovo_wmi_other";
/// How often each file of the chip is read at most.
pub const EVERY: Duration = Duration::from_secs(5);
/// How many fans the Dashboard's tile and the Performance page's cards show: the first ones by
/// number. [`read_fans`] gives every one.
pub const SHOWN: usize = 2;

/// A fan as the kernel numbers it. The kernel does not say which part it cools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FirmwareFan {
    /// From 1.
    pub number: u32,
    /// Revolutions per minute; `None` when the reading failed.
    pub rpm: Option<u32>,
    /// Its top speed from the driver's table; `None` when unknown.
    pub max: Option<u32>,
}

impl FirmwareFan {
    /// How much of its top speed it runs at, 100 at most.
    pub fn percent(&self) -> Option<f64> {
        let (rpm, max) = (self.rpm?, self.max?);
        Some((f64::from(rpm) / f64::from(max) * 100.0).min(100.0))
    }
}

/// The last reading of each file, by its path, failures too.
#[derive(Debug, Default)]
pub struct Throttle(HashMap<PathBuf, (Instant, Option<String>)>);

impl Throttle {
    /// The value of `path`: the last reading while it is younger than [`EVERY`], else a new one
    /// through `read`.
    #[cfg(test)]
    pub fn read(
        &mut self,
        path: &Path,
        now: Instant,
        read: impl FnOnce(&Path) -> Option<String>,
    ) -> Option<String> {
        self.read_every(path, now, EVERY, read)
    }

    /// The value of `path`: the last reading while it is younger than `every` (at most
    /// [`EVERY`]), else a new one through `read`. Who asks more often gets newer readings; nobody
    /// gets one older than what they asked for.
    pub fn read_every(
        &mut self,
        path: &Path,
        now: Instant,
        every: Duration,
        read: impl FnOnce(&Path) -> Option<String>,
    ) -> Option<String> {
        // Old readings go, so the cache stays as small as the files read in the last seconds.
        self.0
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < EVERY);
        let every = every.min(EVERY);
        if let Some((at, value)) = self.0.get(path)
            && now.saturating_duration_since(*at) < every
        {
            return value.clone();
        }
        let value = read(path);
        self.0.insert(path.to_owned(), (now, value.clone()));
        value
    }
}

/// The app's one cache of the chip's files.
static THROTTLE: LazyLock<Mutex<Throttle>> = LazyLock::new(Mutex::default);

/// Reads a file of the chip through the app's one cache. The lock is held during the read, so two
/// threads never read the same file at once. Blocks on sysfs; call from a worker thread.
pub fn read_shared(path: &Path) -> Option<String> {
    read_shared_every(path, EVERY)
}

/// [`read_shared`], with a reading no older than `every` (at most [`EVERY`]).
pub fn read_shared_every(path: &Path, every: Duration) -> Option<String> {
    let mut throttle = THROTTLE.lock().unwrap_or_else(PoisonError::into_inner);
    throttle.read_every(path, Instant::now(), every, read_trimmed)
}

/// Forgets what the app's one cache holds of the files in `dir`: they are of another device now.
pub fn forget(dir: &Path) {
    let mut throttle = THROTTLE.lock().unwrap_or_else(PoisonError::into_inner);
    throttle.0.retain(|path, _| !path.starts_with(dir));
}

/// The numbers of the chip's fans in `dir`: each one that has `fanN_input`, in order. Lists the
/// folder and reads no file.
fn numbers(dir: &Path) -> Vec<u32> {
    let mut numbers: Vec<u32> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.strip_prefix("fan")?
                .strip_suffix("_input")?
                .parse()
                .ok()
        })
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers
}

/// The chip in `dir` has at least one fan (`fanN_input`). Lists the folder and reads no file, so
/// asks the firmware nothing.
pub fn has_fans(dir: &Path) -> bool {
    !numbers(dir).is_empty()
}

/// Every fan of the chip in `dir`, by number: each one that has `fanN_input`, however many there
/// are. Reads `fanN_input` and `fanN_max` through `read` and no other file.
pub fn read_fans(dir: &Path, read: impl FnMut(&Path) -> Option<String>) -> Vec<FirmwareFan> {
    read_fans_of(dir, |_| true, read)
}

/// [`read_fans`], of the fans whose number is `wanted` only: no file of another fan is read.
pub fn read_fans_of(
    dir: &Path,
    wanted: impl Fn(u32) -> bool,
    mut read: impl FnMut(&Path) -> Option<String>,
) -> Vec<FirmwareFan> {
    let numbers: Vec<u32> = numbers(dir).into_iter().filter(|&n| wanted(n)).collect();
    let mut value = |number: u32, file: &str| {
        let path = dir.join(format!("fan{number}_{file}"));
        read(&path)?.parse::<u32>().ok()
    };
    numbers
        .into_iter()
        .map(|number| FirmwareFan {
            number,
            rpm: value(number, "input"),
            // 0 says that the driver's table has no top speed for it.
            max: value(number, "max").filter(|&max| max > 0),
        })
        .collect()
}

/// Fans by their number from 1 to 8: those that may be read as experimental.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FanSet(u8);

impl FanSet {
    /// No fan.
    pub const NONE: Self = Self(0);

    /// The set and fan `number`; a number outside 1 to 8 is left out.
    #[must_use]
    pub fn with(self, number: u32) -> Self {
        match number {
            1..=8 => Self(self.0 | 1 << (number - 1)),
            _ => self,
        }
    }

    /// The set without fan `number`.
    #[must_use]
    pub fn without(self, number: u32) -> Self {
        match number {
            1..=8 => Self(self.0 & !(1 << (number - 1))),
            _ => self,
        }
    }

    pub fn contains(self, number: u32) -> bool {
        (1..=8).contains(&number) && self.0 & 1 << (number - 1) != 0
    }

    pub fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The numbers of the fans in the set, from the lowest.
    pub fn numbers(self) -> impl Iterator<Item = u32> {
        (1..=8).filter(move |&number| self.contains(number))
    }
}

/// The number of the fan that a key of the firmware test reads, where it reads one through
/// "Other" (`OTHER.17.0403000N` is fan N).
fn fan_of(key: &Key) -> Option<u32> {
    match *key {
        Key::Other(catalogue::OTHER_GET, id) if id >> 16 == 0x0403 => {
            Some(id & 0xFFFF).filter(|n| (1..=8).contains(n))
        }
        _ => None,
    }
}

/// The fans of `lenovo-wmi-other` whose calls the firmware test recognised: the fan-rpm function
/// is Recognised on the G2 path (the one that driver calls), and so is every key of that path,
/// each with the hash of its code. Gives those keys with their hashes, what the user's choice is
/// stored with, and the fans that may be read: those of the path, and an optional one (a fourth
/// fan) only where its own key is recognised too, with code of its own (code the same as another
/// fan's reads that fan's speed). The second fan is left out where the test found
/// that its code reads the first one's speed (`FirmwareTest::mirrored_fans`). `None` when the test
/// did not recognise them.
pub fn recognised(test: &FirmwareTest) -> Option<(BTreeMap<String, String>, FanSet)> {
    let function = test.function(FirmwareFunction::FanRpm)?;
    if function.verdict != Verdict::Recognised || function.generation != Some(Generation::G2) {
        return None;
    }
    let path = catalogue::CATALOGUE
        .iter()
        .find(|f| f.function == FirmwareFunction::FanRpm)?
        .paths
        .iter()
        .find(|p| p.generation == Generation::G2)?;
    // The key's code hash, where the test recognised it.
    let hash = |key: &Key| {
        let result = test.key(&key.to_string())?;
        (result.verdict == Verdict::Recognised)
            .then(|| result.path.clone())
            .flatten()
            .filter(|p| !p.is_empty())
    };
    let mut keys = BTreeMap::new();
    let mut fans = FanSet::NONE;
    for key in path.keys {
        keys.insert(key.to_string(), hash(key)?);
        fans = fans.with(fan_of(key)?);
    }
    for key in path.optional {
        let Some((number, path)) = fan_of(key).zip(hash(key)) else {
            continue;
        };
        // Code the same as another fan's reads that fan's speed again: left out.
        if !keys.values().any(|other| *other == path) {
            keys.insert(key.to_string(), path);
            fans = fans.with(number);
        }
    }
    if test.mirrored_fans {
        fans = fans.without(2);
    }
    Some((keys, fans))
}

/// The firmware test found the fan-rpm function on the G2 path, the one `lenovo-wmi-other` calls,
/// whatever its verdict.
pub fn on_g2_path(test: &FirmwareTest) -> bool {
    test.function(FirmwareFunction::FanRpm)
        .is_some_and(|f| f.generation == Some(Generation::G2))
}

/// The firmware declares the data block that `lenovo-wmi-other` takes its list of fans from (Fan
/// Test Data). Without it that driver shows no fans, on any version of Linux.
pub fn driver_could_show(test: &FirmwareTest) -> bool {
    test.interfaces.iter().any(|i| {
        i.guid
            .eq_ignore_ascii_case(legion_control_core::ids::WMI_FAN_TEST_DATA)
    })
}

/// True when the hwmon device or one of its parents (up to the PCI device) is runtime-suspended.
pub fn parent_suspended(device: &Path) -> bool {
    parent_suspended_below(Path::new("/sys/devices"), device)
}

/// [`parent_suspended`], with the devices' folder `devices` (that of a fake tree, in tests).
fn parent_suspended_below(devices: &Path, device: &Path) -> bool {
    device
        .ancestors()
        .take_while(|p| p.starts_with(devices) && *p != devices)
        .any(|p| read_trimmed(&p.join("power/runtime_status")).as_deref() == Some("suspended"))
}

/// A page that shows these fans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FanView {
    Dashboard = 1,
    Performance = 2,
}

/// Which of the pages that show these fans can be seen right now, which load of the
/// LenovoLegionLinux module the capabilities allow its sensors to be read of
/// (`UiModel::lll_load`), which fans may be read as experimental
/// (`UiModel::experimental_fans`), and which load of the sensors module may be read
/// (`UiModel::sensors_load`). Shared with the metrics thread, which reads the fans only while
/// one of the pages can be seen.
#[derive(Clone, Debug, Default)]
pub struct FanViews(Arc<AtomicU8>, Arc<AtomicU64>, Arc<AtomicU8>, Arc<AtomicU64>);

impl FanViews {
    /// The load of the sensors module whose readings may be read
    /// ([`super::sensors_module::SensorsModule::instance`]), or none.
    pub fn allow_sensors(&self, load: Option<u64>) {
        // As in `allow_lll`: 0 stands for none.
        self.3.store(load.unwrap_or(0), Ordering::Relaxed);
    }

    /// The load of the sensors module whose readings may be read, if any.
    pub fn sensors_load(&self) -> Option<u64> {
        Some(self.3.load(Ordering::Relaxed)).filter(|&load| load != 0)
    }

    /// The fans of `lenovo-wmi-other` that may be read as experimental: none unless every gate
    /// holds.
    pub fn allow_experimental(&self, fans: FanSet) {
        self.2.store(fans.0, Ordering::Relaxed);
    }

    /// The fans that may be read as experimental.
    pub fn experimental(&self) -> FanSet {
        FanSet(self.2.load(Ordering::Relaxed))
    }

    /// The load of the LenovoLegionLinux module whose sensors may be read
    /// (`Capabilities::lll_instance`), or none.
    pub fn allow_lll(&self, load: Option<u64>) {
        // sysfs gives no folder the inode 0: it stands for none.
        self.1.store(load.unwrap_or(0), Ordering::Relaxed);
    }

    /// The load whose sensors may be read, if any.
    pub fn lll_load(&self) -> Option<u64> {
        Some(self.1.load(Ordering::Relaxed)).filter(|&load| load != 0)
    }

    /// Whether `view` can be seen.
    pub fn set(&self, view: FanView, shown: bool) {
        let bit = view as u8;
        if shown {
            self.0.fetch_or(bit, Ordering::Relaxed);
        } else {
            self.0.fetch_and(!bit, Ordering::Relaxed);
        }
    }

    /// One of the pages can be seen.
    pub fn any(&self) -> bool {
        self.0.load(Ordering::Relaxed) != 0
    }
}

/// A laptop for the tests of the experimental fan speeds: 83f5-linux-7.2 (two fans of
/// `lenovo-wmi-other`, a machine type nothing in the support list names for them) with a synthetic
/// firmware of the G2 family written over it, and its firmware test.
#[cfg(test)]
pub(crate) mod testing {
    use legion_control_core::{
        FirmwareTest,
        fake::{FakeLaptop, Shape, SyntheticFirmware},
        fwtest::{
            self,
            known::{Class, Evidence, Key, Known, Unit},
            sources,
            wmi_map::LiveMap,
        },
    };

    /// The fixture under the synthetic firmware.
    pub const MODEL: &str = "83f5-linux-7.2";
    /// The keys of the two fans' calls.
    pub const FAN_KEYS: [&str; 2] = ["OTHER.17.04030001", "OTHER.17.04030002"];

    /// [`MODEL`] with the plain synthetic G2 firmware.
    pub fn laptop() -> FakeLaptop {
        laptop_with(&SyntheticFirmware::new(Shape::G2))
    }

    /// [`MODEL`] with `firmware`.
    pub fn laptop_with(firmware: &SyntheticFirmware) -> FakeLaptop {
        let laptop = FakeLaptop::new(MODEL);
        firmware.install(&laptop);
        laptop
    }

    /// The firmware test of `laptop` as the service gives it: the real known table has no
    /// synthetic code, so nothing is recognised.
    pub fn as_is(laptop: &FakeLaptop) -> FirmwareTest {
        fwtest::run(laptop.sysfs())
    }

    /// The firmware test of `laptop` with a known table that lists the code of both fans' calls
    /// as it is there, as getters of revolutions per minute: the fan speeds are recognised.
    pub fn recognised(laptop: &FakeLaptop) -> FirmwareTest {
        let sources = sources::read(laptop.sysfs());
        let live = LiveMap::read(laptop.sysfs());
        let plain = fwtest::analyse(&sources, &live, &[]).result;
        let known: Vec<Known> = [0x0403_0001, 0x0403_0002]
            .into_iter()
            .map(|id| {
                let key = Key::Other(17, id);
                let path = plain.key(&key.to_string()).and_then(|k| k.path.clone());
                Known {
                    key,
                    path: String::leak(path.expect("the fan's code")),
                    implementation: "test-g2-fan",
                    class: Class::Getter {
                        unit: Unit::Rpm,
                        mul: 1,
                        div: 1,
                        evidence: Evidence::Static,
                    },
                }
            })
            .collect();
        fwtest::analyse(&sources, &live, &known).result
    }

    /// A firmware test, made by hand, that recognises fans 1, 2 and 4 on the G2 path, each with
    /// code of its own, and finds that the second reads the first one's speed: fans 1 and 4.
    pub fn first_and_fourth() -> FirmwareTest {
        use legion_control_core::{
            FirmwareFunction, FunctionResult, Generation, KeyResult, Verdict,
        };
        let key = |id: u32, path: &str| KeyResult {
            key: format!("OTHER.17.0403000{id}"),
            verdict: Verdict::Recognised,
            path: Some(path.repeat(16)),
            ..KeyResult::default()
        };
        FirmwareTest {
            functions: vec![FunctionResult {
                function: FirmwareFunction::FanRpm,
                verdict: Verdict::Recognised,
                generation: Some(Generation::G2),
                implementation: None,
            }],
            keys: vec![key(1, "a1"), key(2, "b2"), key(4, "c4")],
            mirrored_fans: true,
            ..FirmwareTest::default()
        }
    }

    /// [`laptop`] as the app sees it while the service runs, with the experimental fans turned on
    /// as `test` recognises them, before the first reading.
    pub fn turned_on(laptop: &FakeLaptop, test: FirmwareTest) -> crate::data::UiModel {
        use std::sync::Arc;

        use crate::{
            data::{FirmwareTestRun, ServiceStatus, UiModel},
            pages::settings::store::FansOptIn,
        };
        let mut m = UiModel::of_sysfs(laptop.sysfs());
        m.service = ServiceStatus::Running { version: None };
        let (keys, _) = super::recognised(&test).expect("recognised");
        m.firmware_test = FirmwareTestRun::Done(Arc::new(test));
        m.fans_opt_ins = Some(vec![FansOptIn {
            machine_type: m.device.machine_type.clone().unwrap(),
            bios: m.device.bios.clone().unwrap(),
            keys,
        }]);
        m
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use legion_control_core::{FunctionResult, KeyResult, fake::FakeLaptop};

    use super::*;

    /// A hwmon device of the chip in a fake tree, with these files.
    fn chip(files: &[(&str, &str)]) -> (FakeLaptop, PathBuf) {
        let laptop = FakeLaptop::new("82wm-linux-7.3");
        let dir = "/sys/class/hwmon/hwmon9";
        laptop.put(&format!("{dir}/name"), CHIP);
        for (file, value) in files {
            laptop.put(&format!("{dir}/{file}"), value);
        }
        let dir = laptop.sysfs().path(dir);
        (laptop, dir)
    }

    #[test]
    fn reads_each_file_at_most_every_five_seconds() {
        let (laptop, dir) = chip(&[("fan1_input", "2000")]);
        let file = dir.join("fan1_input");
        let mut throttle = Throttle::default();
        let reads = RefCell::new(0);
        let start = Instant::now();
        let mut read = |at: Duration| {
            throttle.read(&file, start + at, |path| {
                *reads.borrow_mut() += 1;
                read_trimmed(path)
            })
        };
        assert_eq!(read(Duration::ZERO).as_deref(), Some("2000"));
        laptop.put("/sys/class/hwmon/hwmon9/fan1_input", "3000");
        assert_eq!(read(Duration::from_secs(4)).as_deref(), Some("2000"));
        assert_eq!(*reads.borrow(), 1);
        assert_eq!(read(EVERY).as_deref(), Some("3000"));
        assert_eq!(*reads.borrow(), 2);
        // A failure is kept as long: the firmware is not asked again at once.
        laptop.remove("/sys/class/hwmon/hwmon9/fan1_input");
        let later = EVERY * 2;
        assert_eq!(read(later), None);
        laptop.put("/sys/class/hwmon/hwmon9/fan1_input", "4000");
        assert_eq!(read(later + Duration::from_secs(4)), None);
        assert_eq!(*reads.borrow(), 3);
        assert_eq!(read(later + EVERY).as_deref(), Some("4000"));
        // Old readings do not stay in the cache.
        assert_eq!(throttle.0.len(), 1);
    }

    /// Who asks for newer readings gets them (the sensors of the LenovoLegionLinux module where it
    /// reads in the EC, every second); who asks less often gets what is in the cache, and nothing
    /// older than [`EVERY`] is kept or given.
    #[test]
    fn a_reader_may_ask_for_newer_readings() {
        let (laptop, dir) = chip(&[("fan1_input", "2000")]);
        let file = dir.join("fan1_input");
        let mut throttle = Throttle::default();
        let reads = RefCell::new(0);
        let start = Instant::now();
        let ms = |ms| start + Duration::from_millis(ms);
        let mut read = |at, every| {
            throttle.read_every(&file, at, every, |path| {
                *reads.borrow_mut() += 1;
                read_trimmed(path)
            })
        };
        let second = Duration::from_secs(1);
        assert_eq!(read(ms(0), second).as_deref(), Some("2000"));
        laptop.put("/sys/class/hwmon/hwmon9/fan1_input", "2100");
        assert_eq!(read(ms(500), second).as_deref(), Some("2000"), "cached");
        assert_eq!(*reads.borrow(), 1);
        assert_eq!(
            read(ms(1000), second).as_deref(),
            Some("2100"),
            "read again"
        );
        assert_eq!(*reads.borrow(), 2);
        // A five-second reader right after: the value read at 1 s.
        laptop.put("/sys/class/hwmon/hwmon9/fan1_input", "2200");
        assert_eq!(read(ms(1200), EVERY).as_deref(), Some("2100"));
        assert_eq!(read(ms(5999), EVERY).as_deref(), Some("2100"));
        assert_eq!(*reads.borrow(), 2);
        // Older than EVERY: read again, whatever the reader asks for.
        assert_eq!(read(ms(6000), EVERY).as_deref(), Some("2200"));
        assert_eq!(*reads.borrow(), 3);
        laptop.put("/sys/class/hwmon/hwmon9/fan1_input", "2300");
        let long = Duration::from_secs(60);
        assert_eq!(read(ms(10_999), long).as_deref(), Some("2200"));
        assert_eq!(
            read(ms(11_000), long).as_deref(),
            Some("2300"),
            "never older"
        );
        assert_eq!(*reads.borrow(), 4);
        // What nobody read for EVERY is dropped.
        let other = dir.join("fan2_input");
        throttle.read_every(&other, ms(11_000), EVERY, |_| None);
        assert_eq!(throttle.0.len(), 2);
        throttle.read_every(&other, ms(16_000), EVERY, |_| None);
        assert_eq!(throttle.0.len(), 1);
    }

    #[test]
    fn reads_only_input_and_max() {
        let files = [
            ("fan1_input", "2400"),
            ("fan1_target", "0"),
            ("fan1_div", "100"),
            ("fan1_min", "0"),
            ("fan1_max", "5000"),
            ("fan2_input", "2600"),
            ("fan2_target", "0"),
            ("fan2_div", "100"),
            ("fan2_min", "0"),
            ("fan2_max", "5200"),
        ];
        let (_laptop, dir) = chip(&files);
        let mut read = Vec::new();
        let fans = read_fans(&dir, |path| {
            read.push(path.to_owned());
            read_trimmed(path)
        });
        assert_eq!(fans.len(), 2);
        let names: Vec<_> = read
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["fan1_input", "fan1_max", "fan2_input", "fan2_max"]);
        for name in &names {
            assert!(
                !["_target", "_div", "_min"]
                    .iter()
                    .any(|s| name.ends_with(s)),
                "{name}"
            );
        }
    }

    #[test]
    fn read_fans_parses_what_the_driver_shows() {
        let fans = |files: &[(&str, &str)]| {
            let (_laptop, dir) = chip(files);
            read_fans(&dir, read_trimmed)
        };
        let fan = |number, rpm, max| FirmwareFan { number, rpm, max };
        // Three fans: all three.
        let three = fans(&[
            ("fan1_input", "2200"),
            ("fan1_max", "5000"),
            ("fan2_input", "2400"),
            ("fan2_max", "5200"),
            ("fan3_input", "2600"),
        ]);
        assert_eq!(
            three,
            [
                fan(1, Some(2200), Some(5000)),
                fan(2, Some(2400), Some(5200)),
                fan(3, Some(2600), None),
            ]
        );
        // A value that is no number, a top speed of 0 or none.
        let odd = fans(&[
            ("fan1_input", "abc"),
            ("fan1_max", "0"),
            ("fan2_input", "1800"),
        ]);
        assert_eq!(odd, [fan(1, None, None), fan(2, Some(1800), None)]);
        // The kernel's numbers, also where one is left out.
        assert_eq!(fans(&[("fan4_input", "3000")]), [fan(4, Some(3000), None)]);
        assert_eq!(fans(&[]), []);

        assert_eq!(fan(1, Some(2500), Some(5000)).percent(), Some(50.0));
        assert_eq!(fan(1, Some(5600), Some(5000)).percent(), Some(100.0));
        assert_eq!(fan(1, None, Some(5000)).percent(), None);
        assert_eq!(fan(1, Some(2500), None).percent(), None);
    }

    /// A chip with four fans (the 83RU has a `fan4`): every one is read, by number, also past a
    /// tenth one, and still only `fanN_input` and `fanN_max`, each once per [`EVERY`] through the
    /// one cache.
    #[test]
    fn reads_every_fan_the_chip_has() {
        let mut files = Vec::new();
        for (number, rpm, max) in [
            (1, 2400, 5000),
            (2, 2600, 5200),
            (3, 1900, 0),
            (4, 3100, 6000),
        ] {
            files.push((format!("fan{number}_input"), rpm.to_string()));
            files.push((format!("fan{number}_max"), max.to_string()));
            for setting in ["target", "div", "min"] {
                files.push((format!("fan{number}_{setting}"), "0".to_owned()));
            }
        }
        let files: Vec<(&str, &str)> = files.iter().map(|(f, v)| (&**f, &**v)).collect();
        let (laptop, dir) = chip(&files);
        let fan = |number, rpm, max| FirmwareFan {
            number,
            rpm: Some(rpm),
            max,
        };
        let four = [
            fan(1, 2400, Some(5000)),
            fan(2, 2600, Some(5200)),
            fan(3, 1900, None),
            fan(4, 3100, Some(6000)),
        ];
        let throttle = RefCell::new(Throttle::default());
        let read = RefCell::new(Vec::new());
        let start = Instant::now();
        let shared = |at: Duration| {
            let (throttle, read) = (&throttle, &read);
            move |path: &Path| {
                throttle.borrow_mut().read(path, start + at, |path| {
                    read.borrow_mut().push(path.to_owned());
                    read_trimmed(path)
                })
            }
        };
        assert_eq!(read_fans(&dir, shared(Duration::ZERO)), four);
        let names: Vec<_> = read
            .borrow()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "fan1_input",
                "fan1_max",
                "fan2_input",
                "fan2_max",
                "fan3_input",
                "fan3_max",
                "fan4_input",
                "fan4_max",
            ]
        );
        // Read again within EVERY: from the cache, the firmware is not asked.
        laptop.put("/sys/class/hwmon/hwmon9/fan4_input", "3300");
        let again = read_fans(&dir, shared(Duration::from_secs(4)));
        assert_eq!(again, four);
        assert_eq!(read.borrow().len(), 8);
        // After EVERY: read anew, the fourth fan too.
        let later = read_fans(&dir, shared(EVERY));
        assert_eq!(later[3], fan(4, 3300, Some(6000)));
        assert_eq!(read.borrow().len(), 16);

        // By number, not by name: fan10 after fan9, and a gap kept as the kernel numbers it.
        let (_laptop, dir) = chip(&[
            ("fan10_input", "1000"),
            ("fan2_input", "2000"),
            ("fan9_input", "9000"),
        ]);
        let numbers: Vec<u32> = read_fans(&dir, read_trimmed)
            .iter()
            .map(|fan| fan.number)
            .collect();
        assert_eq!(numbers, [2, 9, 10]);
    }

    #[test]
    fn fan_views() {
        let views = FanViews::default();
        let thread = views.clone();
        assert!(!thread.any());
        views.set(FanView::Dashboard, true);
        assert!(thread.any());
        views.set(FanView::Dashboard, true);
        views.set(FanView::Performance, true);
        views.set(FanView::Dashboard, false);
        assert!(thread.any(), "Performance can still be seen");
        views.set(FanView::Performance, false);
        assert!(!thread.any());
        views.set(FanView::Performance, true);
        assert!(thread.any());
    }

    #[test]
    fn fan_sets() {
        let set = FanSet::NONE.with(1).with(2).with(4).with(0).with(9);
        assert_eq!(set.len(), 3);
        assert!(set.contains(1) && set.contains(2) && set.contains(4));
        assert!(!set.contains(3) && !set.contains(0) && !set.contains(9));
        assert_eq!(set.without(2), FanSet::NONE.with(1).with(4));
        assert_eq!(set.without(9), set);
        assert!(FanSet::NONE.is_empty() && !set.is_empty());
        assert_eq!(set.numbers().collect::<Vec<_>>(), [1, 2, 4]);
        assert_eq!(FanSet::NONE.numbers().count(), 0);
        // The metrics thread gets them as they are.
        let views = FanViews::default();
        assert_eq!(views.experimental(), FanSet::NONE);
        views.clone().allow_experimental(set);
        assert_eq!(views.experimental(), set);
    }

    /// A device sleeps where it or a parent below the devices' folder is runtime-suspended; the
    /// devices' folder itself and anything outside it do not count.
    #[test]
    fn a_device_sleeps_with_a_suspended_parent() {
        let laptop = FakeLaptop::new("82wm-linux-7.3");
        let parent = "/sys/devices/platform/PNP0C14:00";
        let hwmon = format!("{parent}/wmi_bus/wmi_bus-PNP0C14:00/hwmon/hwmon3");
        laptop.put(&format!("{hwmon}/name"), CHIP);
        let devices = laptop.sysfs().path("/sys/devices");
        let device = laptop.sysfs().path(&hwmon);
        assert!(!parent_suspended_below(&devices, &device));
        laptop.put(&format!("{parent}/power/runtime_status"), "suspended");
        assert!(parent_suspended_below(&devices, &device));
        laptop.put(&format!("{hwmon}/power/runtime_status"), "active");
        assert!(
            parent_suspended_below(&devices, &device),
            "a parent is enough"
        );
        laptop.put(&format!("{parent}/power/runtime_status"), "active");
        assert!(!parent_suspended_below(&devices, &device));
        laptop.put(&format!("{hwmon}/power/runtime_status"), "suspended");
        assert!(
            parent_suspended_below(&devices, &device),
            "the device itself"
        );
        // Outside the devices' folder, or the folder itself: never asked.
        laptop.put(&format!("{hwmon}/power/runtime_status"), "active");
        laptop.put("/sys/devices/power/runtime_status", "suspended");
        assert!(!parent_suspended_below(&devices, &device));
        let elsewhere = laptop.sysfs().path("/sys/class/hwmon/hwmon3");
        laptop.put("/sys/class/hwmon/hwmon3/power/runtime_status", "suspended");
        assert!(!parent_suspended_below(&devices, &elsewhere));
    }

    /// Only the fans asked for are read: no file of another one.
    #[test]
    fn reads_only_the_fans_asked_for() {
        let (_laptop, dir) = chip(&[
            ("fan1_input", "2400"),
            ("fan1_max", "5000"),
            ("fan2_input", "2600"),
            ("fan3_input", "2800"),
            ("fan4_input", "3000"),
            ("fan4_target", "0"),
        ]);
        assert!(has_fans(&dir));
        let wanted = FanSet::NONE.with(1).with(4);
        let mut read = Vec::new();
        let fans = read_fans_of(
            &dir,
            |n| wanted.contains(n),
            |path| {
                read.push(path.file_name().unwrap().to_string_lossy().into_owned());
                read_trimmed(path)
            },
        );
        let numbers: Vec<u32> = fans.iter().map(|f| f.number).collect();
        assert_eq!(numbers, [1, 4]);
        assert_eq!(read, ["fan1_input", "fan1_max", "fan4_input", "fan4_max"]);
        let (_laptop, empty) = chip(&[("temp1_input", "40000")]);
        assert!(!has_fans(&empty));
    }

    /// The fans are recognised only where the fan-rpm function is recognised on the G2 path and
    /// every key of that path is, each with its code's hash; the optional fourth fan only with its
    /// own key; the second not where it reads the first one's speed.
    #[test]
    fn recognised_needs_every_key_of_the_g2_path() {
        let key = |key: &str, verdict, path: Option<&str>| KeyResult {
            key: key.into(),
            verdict,
            path: path.map(str::to_owned),
            ..KeyResult::default()
        };
        let test = |verdict, generation, keys: Vec<KeyResult>| FirmwareTest {
            functions: vec![FunctionResult {
                function: FirmwareFunction::FanRpm,
                verdict,
                generation,
                implementation: None,
            }],
            keys,
            ..FirmwareTest::default()
        };
        let a = "0123456789abcdef0123456789abcdef";
        let b = "fedcba9876543210fedcba9876543210";
        let two = || {
            vec![
                key("OTHER.17.04030001", Verdict::Recognised, Some(a)),
                key("OTHER.17.04030002", Verdict::Recognised, Some(b)),
            ]
        };
        let g2 = Some(Generation::G2);
        let (keys, fans) = recognised(&test(Verdict::Recognised, g2, two())).unwrap();
        assert_eq!(
            keys,
            BTreeMap::from([
                ("OTHER.17.04030001".to_owned(), a.to_owned()),
                ("OTHER.17.04030002".to_owned(), b.to_owned()),
            ])
        );
        assert_eq!(fans, FanSet::NONE.with(1).with(2));
        // A fourth fan: only with its own key recognised, and only with code of its own.
        let c = "00112233445566778899aabbccddeeff";
        let mut four = two();
        four.push(key("OTHER.17.04030004", Verdict::Recognised, Some(c)));
        let (keys, fans) = recognised(&test(Verdict::Recognised, g2, four)).unwrap();
        assert_eq!(keys.len(), 3);
        assert_eq!(fans, FanSet::NONE.with(1).with(2).with(4));
        for same in [a, b] {
            let mut again = two();
            again.push(key("OTHER.17.04030004", Verdict::Recognised, Some(same)));
            let (keys, fans) = recognised(&test(Verdict::Recognised, g2, again)).unwrap();
            assert_eq!((keys.len(), fans), (2, FanSet::NONE.with(1).with(2)));
        }
        let mut similar = two();
        similar.push(key("OTHER.17.04030004", Verdict::Similar, Some(c)));
        let (keys, fans) = recognised(&test(Verdict::Recognised, g2, similar)).unwrap();
        assert_eq!((keys.len(), fans.len()), (2, 2));
        // The second fan reads the first one's speed: one fan, the same keys.
        let mirrored = FirmwareTest {
            mirrored_fans: true,
            ..test(Verdict::Recognised, g2, two())
        };
        let (keys, fans) = recognised(&mirrored).unwrap();
        assert_eq!((keys.len(), fans), (2, FanSet::NONE.with(1)));
        // Not recognised: another verdict, another path, a key that is not, or has no hash.
        assert_eq!(recognised(&test(Verdict::Similar, g2, two())), None);
        // The G2 path, whatever its verdict; not another path, or none.
        assert!(on_g2_path(&test(Verdict::Similar, g2, two())));
        assert!(!on_g2_path(&test(
            Verdict::Recognised,
            Some(Generation::G1),
            two()
        )));
        assert!(!on_g2_path(&test(Verdict::Missing, None, Vec::new())));
        assert_eq!(
            recognised(&test(Verdict::Recognised, Some(Generation::G1), two())),
            None
        );
        assert_eq!(recognised(&test(Verdict::Recognised, None, two())), None);
        for broken in [
            key("OTHER.17.04030002", Verdict::Similar, Some(b)),
            key("OTHER.17.04030002", Verdict::KnownAvoid, Some(b)),
            key("OTHER.17.04030002", Verdict::Recognised, None),
            key("OTHER.17.04030002", Verdict::Recognised, Some("")),
        ] {
            let mut keys = two();
            keys[1] = broken.clone();
            assert_eq!(
                recognised(&test(Verdict::Recognised, g2, keys)),
                None,
                "{broken:?}"
            );
        }
        let mut one = two();
        one.pop();
        assert_eq!(recognised(&test(Verdict::Recognised, g2, one)), None);
        assert_eq!(recognised(&FirmwareTest::default()), None);
    }

    /// On the synthetic G2 firmware: what the service answers recognises nothing (the known table
    /// has no synthetic code); with a known table that lists it, both fans, with the hashes of the
    /// test.
    #[test]
    fn the_synthetic_g2_firmware_is_recognised_only_with_its_code_known() {
        use legion_control_core::fake::{Shape, SyntheticFirmware};
        let laptop = testing::laptop();
        assert_eq!(recognised(&testing::as_is(&laptop)), None);
        let test = testing::recognised(&laptop);
        let (keys, fans) = recognised(&test).unwrap();
        assert_eq!(fans, FanSet::NONE.with(1).with(2));
        let names: Vec<&str> = keys.keys().map(String::as_str).collect();
        assert_eq!(names, testing::FAN_KEYS);
        for (name, path) in &keys {
            assert_eq!(test.key(name).unwrap().path.as_ref(), Some(path));
            assert_eq!(path.len(), 32);
        }
        // A firmware whose second fan reads the first one's field: one fan.
        let mirrored = testing::laptop_with(&SyntheticFirmware {
            mirrored_fans: true,
            ..SyntheticFirmware::new(Shape::G2)
        });
        let test = testing::recognised(&mirrored);
        assert!(test.mirrored_fans);
        assert_eq!(recognised(&test).map(|r| r.1), Some(FanSet::NONE.with(1)));
    }
}
