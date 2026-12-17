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

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use legion_control_core::read::read_trimmed;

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

/// Every fan of the chip in `dir`, by number: each one that has `fanN_input`, however many there
/// are. Reads `fanN_input` and `fanN_max` through `read` and no other file.
pub fn read_fans(dir: &Path, mut read: impl FnMut(&Path) -> Option<String>) -> Vec<FirmwareFan> {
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

/// True when the hwmon device or one of its parents (up to the PCI device) is runtime-suspended.
pub fn parent_suspended(device: &Path) -> bool {
    device
        .ancestors()
        .take_while(|p| p.starts_with("/sys/devices") && *p != Path::new("/sys/devices"))
        .any(|p| read_trimmed(&p.join("power/runtime_status")).as_deref() == Some("suspended"))
}

/// A page that shows these fans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FanView {
    Dashboard = 1,
    Performance = 2,
}

/// Which of the pages that show these fans can be seen right now, and which load of the
/// LenovoLegionLinux module the capabilities allow its sensors to be read of
/// (`UiModel::lll_load`). Shared with the metrics thread, which reads the fans only while one of
/// the pages can be seen.
#[derive(Clone, Debug, Default)]
pub struct FanViews(Arc<AtomicU8>, Arc<AtomicU64>);

impl FanViews {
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use legion_control_core::fake::FakeLaptop;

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
}
