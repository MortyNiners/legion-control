//! What the CPU package draws.
//!
//! powercap's RAPL zone of the first package (`intel_rapl_msr`, on Intel and on AMD Zen) counts the
//! energy the package used, in microjoules. Since CVE-2020-8694 (PLATYPUS) only root may read that
//! counter: read often enough, its fine steps tell something about what another program computes.
//! So the service hands out only a coarse mean ([`State::cpu_power_watts`]): the energy between two
//! of its own reads of the state at least [`MIN_WINDOW`] apart, divided by the time between them and
//! rounded to whole watts. The counter itself never leaves the service, and after one read at
//! start-up (can it be read?) no read is made for this alone: the reads are those of the state
//! (every 2 s while a client is connected, else on demand).
//!
//! Time is `CLOCK_BOOTTIME`, which goes on while the system sleeps, so a window across a sleep is
//! too long and starts again rather than giving the energy of the sleep to a few seconds.
//!
//! [`State::cpu_power_watts`]: legion_control_core::State::cpu_power_watts

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use legion_control_core::read::{Sysfs, read_trimmed};
use legion_control_core::{Capabilities, paths};
use rustix::time::{ClockId, clock_gettime};
use tracing::{debug, info};

/// The shortest stretch of time a mean covers: two reads closer together leave the last mean as it
/// is and the window open.
const MIN_WINDOW: Duration = Duration::from_secs(2);
/// The longest: a window that stayed open for longer (no client, a sleep) is not the power of now,
/// so it starts again and nothing is told until it is closed in time.
const MAX_WINDOW: Duration = Duration::from_secs(10);
/// More than any laptop's processor package draws: a counter that jumped (it started again, or
/// the zone was made anew) gives no value.
const MAX_WATTS: f64 = 500.0;

/// The package's counter, if the service can read it, and the window of the current mean.
pub struct CpuPower {
    zone: Option<Zone>,
    window: Mutex<Window>,
}

struct Zone {
    /// `energy_uj`.
    energy: PathBuf,
    /// `max_energy_range_uj`: the counter starts again from 0 after it. `None` when it cannot be
    /// read: a counter that went down then gives no value.
    range: Option<u64>,
}

#[derive(Default)]
struct Window {
    /// The counter and the time at the start of the window.
    start: Option<(u64, Duration)>,
    /// The last mean, in whole watts: of the window that ended at `start`.
    mean: Option<u32>,
}

impl CpuPower {
    /// Looks for the zone of the first package (`name` [`paths::RAPL_PACKAGE_NAME`] in a directory
    /// `intel-rapl:<N>`), once at start-up. It counts only if its counter can be read now (one
    /// read): as root on the live system, or in a fake tree.
    pub fn find(sysfs: &Sysfs) -> Self {
        let zone = package_zone(&sysfs.path(paths::POWERCAP_CLASS)).and_then(|dir| {
            let energy = dir.join(paths::RAPL_ENERGY);
            match read_counter(&energy) {
                Some(_) => Some(Zone {
                    range: read_counter(&dir.join(paths::RAPL_MAX_ENERGY)),
                    energy,
                }),
                None => {
                    info!(
                        zone = %dir.display(),
                        "the CPU package's energy counter cannot be read; no power reading"
                    );
                    None
                }
            }
        });
        Self {
            zone,
            window: Mutex::new(Window::default()),
        }
    }

    pub fn extend_capabilities(&self, caps: &mut Capabilities) {
        caps.cpu_power = self.zone.is_some();
    }

    /// One look at the counter, at the start of a read of the state. Returns the mean to report.
    pub fn look(&self) -> Option<u32> {
        let now = clock_gettime(ClockId::Boottime);
        let now = Duration::new(
            u64::try_from(now.tv_sec).unwrap_or(0),
            u32::try_from(now.tv_nsec).unwrap_or(0),
        );
        self.look_at(now)
    }

    /// [`Self::look`] at `now`, a time of `CLOCK_BOOTTIME`.
    fn look_at(&self, now: Duration) -> Option<u32> {
        let zone = self.zone.as_ref()?;
        let counter = read_counter(&zone.energy);
        let mut window = self.window();
        let Some(counter) = counter else {
            // Gone (the driver unloaded) or unreadable: start again once it is back.
            *window = Window::default();
            return None;
        };
        match window.start {
            None => window.start = Some((counter, now)),
            Some((_, at)) if now.saturating_sub(at) < MIN_WINDOW => {}
            Some((_, at)) if now.saturating_sub(at) > MAX_WINDOW => {
                *window = Window {
                    start: Some((counter, now)),
                    mean: None,
                };
            }
            Some((before, at)) => {
                let seconds = now.saturating_sub(at).as_secs_f64();
                let watts = used(before, counter, zone.range)
                    .map(|microjoules| microjoules as f64 / 1e6 / seconds)
                    .filter(|watts| *watts <= MAX_WATTS);
                if watts.is_none() {
                    debug!("the CPU package's energy counter jumped; no power reading this time");
                }
                window.mean = watts.map(|watts| watts.round() as u32);
                window.start = Some((counter, now));
            }
        }
        window.mean
    }

    fn window(&self) -> MutexGuard<'_, Window> {
        self.window.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The zone directory of the first package: `intel-rapl:<N>` (no part of a package, which has a
/// second colon) whose `name` is `package-0`.
fn package_zone(class: &Path) -> Option<PathBuf> {
    let mut zones: Vec<PathBuf> = std::fs::read_dir(class)
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(paths::RAPL_ZONE_PREFIX))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|entry| entry.path())
        .collect();
    zones.sort();
    zones
        .into_iter()
        .find(|dir| read_trimmed(&dir.join("name")).as_deref() == Some(paths::RAPL_PACKAGE_NAME))
}

fn read_counter(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

/// The microjoules between two readings of the counter, across one start from 0 after `range`.
fn used(before: u64, now: u64, range: Option<u64>) -> Option<u64> {
    match now.checked_sub(before) {
        Some(used) => Some(used),
        None => range
            .filter(|&range| before <= range)
            .map(|range| range - before + now),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use legion_control_core::read::Sysfs;
    use tempfile::TempDir;

    use super::*;
    use crate::setter::testing::{fake_laptop, put};

    const ZONE: &str = "/sys/class/powercap/intel-rapl:0";

    fn energy() -> String {
        format!("{ZONE}/{}", paths::RAPL_ENERGY)
    }

    fn at(seconds: f64) -> Duration {
        Duration::from_secs_f64(seconds)
    }

    struct Rig {
        _dir: TempDir,
        sysfs: Sysfs,
    }

    impl Rig {
        fn new(model: &str) -> Self {
            let dir = TempDir::new().unwrap();
            let sysfs = fake_laptop(model, &dir.path().join("sys"));
            Self { _dir: dir, sysfs }
        }

        /// A new value of the counter (the file is root's in the tree too: written anew).
        fn counter(&self, microjoules: u64) {
            let _ = fs::remove_file(self.sysfs.path(&energy()));
            put(&self.sysfs, &energy(), &format!("{microjoules}\n"));
        }
    }

    /// The reference laptop has the zone (read on the 82RG with Linux 7.0); the counter is root's.
    #[test]
    fn the_82rg_has_the_package_zone() {
        let rig = Rig::new("82rg");
        let power = CpuPower::find(&rig.sysfs);
        let zone = power.zone.as_ref().unwrap();
        assert!(zone.energy.ends_with("intel-rapl:0/energy_uj"));
        assert_eq!(zone.range, Some(65_532_610_987));
        let mode = fs::metadata(rig.sysfs.path(&energy()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o400,
            "as the kernel has it since CVE-2020-8694"
        );
        let mut caps = Capabilities::default();
        power.extend_capabilities(&mut caps);
        assert!(caps.cpu_power);
    }

    #[test]
    fn a_mean_over_two_seconds_or_more_in_whole_watts() {
        let rig = Rig::new("82rg");
        let power = CpuPower::find(&rig.sysfs);
        rig.counter(1_000_000_000);
        assert_eq!(power.look_at(at(100.0)), None, "one reading is no mean");
        // 2.5 s later, 70.6 J: 28.24 W.
        rig.counter(1_070_600_000);
        assert_eq!(power.look_at(at(102.5)), Some(28));
        // A read sooner than 2 s after (a write, GetState): the last mean, the window stays open.
        rig.counter(1_071_000_000);
        assert_eq!(power.look_at(at(103.0)), Some(28));
        // 2 s after the window opened: 30 J.
        rig.counter(1_100_600_000);
        assert_eq!(power.look_at(at(104.5)), Some(15));
        // Rounded to the nearest watt.
        rig.counter(1_100_600_000 + 2 * 15_499_999);
        assert_eq!(power.look_at(at(106.5)), Some(15));
        rig.counter(1_100_600_000 + 2 * 15_499_999 + 2 * 15_500_001);
        assert_eq!(power.look_at(at(108.5)), Some(16));
    }

    #[test]
    fn a_window_too_long_or_a_counter_that_jumped_gives_nothing() {
        let rig = Rig::new("82rg");
        let power = CpuPower::find(&rig.sysfs);
        rig.counter(5_000_000);
        power.look_at(at(10.0));
        rig.counter(45_000_000);
        assert_eq!(power.look_at(at(12.0)), Some(20));
        // No client for a while, or a sleep (boot time goes on): the window starts again.
        rig.counter(900_000_000);
        assert_eq!(power.look_at(at(40.0)), None);
        rig.counter(920_000_000);
        assert_eq!(power.look_at(at(41.0)), None, "not 2 s yet");
        assert_eq!(power.look_at(at(42.0)), Some(10));
        rig.counter(921_000_000);
        assert_eq!(power.look_at(at(43.9)), Some(10));
        // Over the counter's range (65532.610987 J on the 82RG): it starts from 0 again.
        let range = 65_532_610_987;
        rig.counter(range - 10_000_000);
        power.look_at(at(60.0));
        rig.counter(30_000_000);
        assert_eq!(power.look_at(at(62.0)), Some(20));
        // Down without having gone round (made anew): far more than a laptop draws.
        rig.counter(1_000);
        assert_eq!(power.look_at(at(64.0)), None);
        rig.counter(41_000);
        assert_eq!(power.look_at(at(66.0)), Some(0));
        // Unreadable: nothing, and a new start once it is back.
        fs::remove_file(rig.sysfs.path(&energy())).unwrap();
        assert_eq!(power.look_at(at(68.0)), None);
        rig.counter(50_000_000);
        assert_eq!(power.look_at(at(70.0)), None);
        rig.counter(70_000_000);
        assert_eq!(power.look_at(at(72.0)), Some(10));
    }

    #[test]
    fn without_a_package_zone_or_its_counter_nothing_is_offered() {
        // Only a part of a package, the MMIO interface, or another name: no zone.
        for (dir, name) in [
            ("intel-rapl:0:0", "core"),
            ("intel-rapl-mmio:0", "package-0"),
            ("intel-rapl:1", "psys"),
        ] {
            let rig = Rig::new("83f5");
            put(
                &rig.sysfs,
                &format!("{}/{dir}/name", paths::POWERCAP_CLASS),
                name,
            );
            put(
                &rig.sysfs,
                &format!("{}/{dir}/energy_uj", paths::POWERCAP_CLASS),
                "1",
            );
            let power = CpuPower::find(&rig.sysfs);
            assert!(power.zone.is_none(), "{dir}");
            assert_eq!(power.look_at(at(1.0)), None);
            let mut caps = Capabilities::default();
            power.extend_capabilities(&mut caps);
            assert!(!caps.cpu_power, "{dir}");
        }
        // Every fake laptop: the zone where its tree has one (the 82RG's family).
        for model in legion_control_core::fake::Model::names() {
            let rig = Rig::new(&model);
            let has = rig.sysfs.path(ZONE).is_dir();
            assert_eq!(CpuPower::find(&rig.sysfs).zone.is_some(), has, "{model}");
        }
        // The counter cannot be read (the service as another user than root).
        let rig = Rig::new("82rg");
        fs::set_permissions(rig.sysfs.path(&energy()), fs::Permissions::from_mode(0o000)).unwrap();
        assert!(CpuPower::find(&rig.sysfs).zone.is_none());
    }

    #[test]
    fn the_state_has_the_mean_alone() {
        let mut state = legion_control_core::State {
            cpu_power_watts: Some(31),
            ..Default::default()
        };
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["cpu_power_watts"], 31);
        // Left out without one, as before.
        state.cpu_power_watts = None;
        let json = serde_json::to_value(&state).unwrap();
        assert!(json.get("cpu_power_watts").is_none());
        let caps = serde_json::to_value(Capabilities::default()).unwrap();
        assert!(caps.get("cpu_power").is_none());
    }
}
