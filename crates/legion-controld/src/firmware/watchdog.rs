//! The temperature watchdog (docs/DESIGN.md §4.1). The user's fan curve and the Custom
//! limits can raise the heat, so while Custom is selected or active the daemon watches the EC
//! temperatures (a curve does not outlive Custom: the EC returns to its own within ~20 s of a
//! stock mode, measured on the 82RG): one at or above [`TRIP_C`] for
//! [`TRIP_AFTER`] (or no CPU reading for as long) forces the fans to full speed until both
//! are below [`RELEASE_C`].
//!
//! Custom mode through lenovo-wmi-other has no full speed and no EC sensors: there the caller
//! feeds the CPU's package temperature alone, trips at the CPU temperature limit in use plus
//! [`MAINLINE_MARGIN_C`] ([`Points::mainline`]) and leaves Custom for Balanced instead
//! ([`WatchdogAction::LeftCustom`]).
//!
//! This file is only the state machine, fed with one sample per state read; the caller writes
//! the fans or the mode. Time is passed in, so tests can step it.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use legion_control_core::{ThermalWarning, WatchdogAction};

/// Trip point, °C (EC CPU or EC GPU sensor).
pub const TRIP_C: f64 = 95.0;
/// Both sensors must be below this to release, °C.
pub const RELEASE_C: f64 = 85.0;
/// How long a reading must stay at or above [`TRIP_C`] (or the CPU reading stay missing).
pub const TRIP_AFTER: Duration = Duration::from_secs(5);
/// Sensor name of a trip caused by a missing CPU reading.
pub const SENSOR_UNKNOWN: &str = "unknown";
/// Custom through lenovo-wmi-other: how far above the CPU temperature limit in use it trips, °C.
pub const MAINLINE_MARGIN_C: f64 = 5.0;
/// The CPU temperature limit counted when none was written, °C (the usual Tj max).
pub const MAINLINE_CPU_LIMIT_C: u32 = 100;

/// Where the watchdog trips and releases, °C.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Points {
    pub trip_c: f64,
    pub release_c: f64,
}

impl Default for Points {
    /// Our kernel module's EC temperatures.
    fn default() -> Self {
        Self {
            trip_c: TRIP_C,
            release_c: RELEASE_C,
        }
    }
}

impl Points {
    /// Custom through lenovo-wmi-other: the CPU temperature limit written (else
    /// [`MAINLINE_CPU_LIMIT_C`]) plus [`MAINLINE_MARGIN_C`]; released below [`RELEASE_C`].
    pub fn mainline(cpu_limit: Option<u32>) -> Self {
        let limit = cpu_limit.unwrap_or(MAINLINE_CPU_LIMIT_C);
        Self {
            trip_c: f64::from(limit) + MAINLINE_MARGIN_C,
            release_c: RELEASE_C,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Force full speed and raise this warning.
    Trip(ThermalWarning),
    /// Both readings are below [`RELEASE_C`]: restore the user's full-speed choice.
    Release,
}

#[derive(Debug, Default)]
pub struct Watchdog {
    /// Since when a reading is continuously at or above the trip point.
    hot_since: Option<Instant>,
    /// Since when the CPU reading is continuously missing.
    cpu_missing_since: Option<Instant>,
    /// Set while tripped.
    warning: Option<ThermalWarning>,
    points: Points,
    /// What the caller does on a trip, told in the warning.
    action: WatchdogAction,
}

impl Watchdog {
    /// Where it trips and what the caller does then, from the next sample on. Kept by a release.
    pub fn configure(&mut self, points: Points, action: WatchdogAction) {
        self.points = points;
        self.action = action;
    }

    pub fn is_tripped(&self) -> bool {
        self.warning.is_some()
    }

    pub fn warning(&self) -> Option<&ThermalWarning> {
        self.warning.as_ref()
    }

    /// Feeds one sample. `armed`: Custom is selected or active. A tripped watchdog keeps
    /// watching until it releases, armed or not (leaving Custom does not cool the machine).
    pub fn sample(
        &mut self,
        now: Instant,
        armed: bool,
        cpu: Option<f64>,
        gpu: Option<f64>,
    ) -> Option<Event> {
        if let Some(warning) = &mut self.warning {
            let hottest = cpu.into_iter().chain(gpu).fold(warning.celsius, f64::max);
            warning.celsius = hottest;
            // No GPU reading means the dGPU sleeps; the CPU must be readable to release.
            let release = self.points.release_c;
            let cool = cpu.is_some_and(|c| c < release) && gpu.is_none_or(|g| g < release);
            if cool {
                self.reset();
                return Some(Event::Release);
            }
            return None;
        }
        if !armed {
            self.reset();
            return None;
        }

        let trip = self.points.trip_c;
        let hot = [("cpu", cpu), ("gpu", gpu)]
            .into_iter()
            .filter_map(|(sensor, reading)| Some((sensor, reading?)))
            .filter(|&(_, celsius)| celsius >= trip)
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if hot.is_some() {
            self.hot_since.get_or_insert(now);
        } else {
            self.hot_since = None;
        }
        if cpu.is_none() {
            self.cpu_missing_since.get_or_insert(now);
        } else {
            self.cpu_missing_since = None;
        }
        let lasted = |since: Option<Instant>| {
            since.is_some_and(|since| now.saturating_duration_since(since) >= TRIP_AFTER)
        };
        let (sensor, celsius) = match hot {
            Some(hot) if lasted(self.hot_since) => hot,
            _ if lasted(self.cpu_missing_since) => (SENSOR_UNKNOWN, 0.0),
            _ => return None,
        };
        let warning = ThermalWarning {
            sensor: sensor.to_owned(),
            celsius,
            since_unix_s: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            action: self.action,
        };
        self.warning = Some(warning.clone());
        Some(Event::Trip(warning))
    }

    /// Forgets the readings and the warning, not how it is configured.
    fn reset(&mut self) {
        self.hot_since = None;
        self.cpu_missing_since = None;
        self.warning = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn trips_after_five_hot_seconds_and_releases_below_85() {
        let t0 = Instant::now();
        let mut dog = Watchdog::default();
        for s in 0..5 {
            assert_eq!(dog.sample(at(t0, s), true, Some(96.0), Some(70.0)), None);
        }
        let Some(Event::Trip(warning)) = dog.sample(at(t0, 5), true, Some(97.0), Some(70.0)) else {
            panic!("must trip after 5 s")
        };
        assert_eq!((warning.sensor.as_str(), warning.celsius), ("cpu", 97.0));
        assert!(warning.since_unix_s > 0);
        assert!(dog.is_tripped());

        // Held while either sensor is at or above 85 °C; the warning keeps the peak.
        assert_eq!(dog.sample(at(t0, 6), true, Some(99.0), None), None);
        assert_eq!(dog.sample(at(t0, 7), true, Some(84.0), Some(85.0)), None);
        assert_eq!(dog.warning().unwrap().celsius, 99.0);
        // Leaving Custom does not release it.
        assert_eq!(dog.sample(at(t0, 8), false, Some(90.0), None), None);
        assert_eq!(
            dog.sample(at(t0, 9), false, Some(84.9), None),
            Some(Event::Release)
        );
        assert!(!dog.is_tripped() && dog.warning().is_none());
    }

    #[test]
    fn a_cool_sample_restarts_the_count() {
        let t0 = Instant::now();
        let mut dog = Watchdog::default();
        for s in 0..4 {
            assert_eq!(dog.sample(at(t0, s), true, Some(70.0), Some(95.0)), None);
        }
        assert_eq!(dog.sample(at(t0, 4), true, Some(70.0), Some(94.9)), None);
        for s in 5..10 {
            assert_eq!(dog.sample(at(t0, s), true, Some(70.0), Some(96.0)), None);
        }
        let Some(Event::Trip(warning)) = dog.sample(at(t0, 10), true, Some(70.0), Some(96.0))
        else {
            panic!("must trip 5 s after the last cool sample")
        };
        assert_eq!(warning.sensor, "gpu");
    }

    #[test]
    fn the_hottest_sensor_is_reported() {
        let t0 = Instant::now();
        let mut dog = Watchdog::default();
        dog.sample(at(t0, 0), true, Some(96.0), Some(95.0));
        let event = dog.sample(at(t0, 5), true, Some(96.0), Some(98.0));
        let Some(Event::Trip(warning)) = event else {
            panic!("{event:?}")
        };
        assert_eq!((warning.sensor.as_str(), warning.celsius), ("gpu", 98.0));
    }

    #[test]
    fn a_missing_cpu_reading_trips_and_blocks_the_release() {
        let t0 = Instant::now();
        let mut dog = Watchdog::default();
        for s in 0..5 {
            assert_eq!(dog.sample(at(t0, s), true, None, None), None);
        }
        let event = dog.sample(at(t0, 5), true, None, None);
        let Some(Event::Trip(warning)) = event else {
            panic!("{event:?}")
        };
        assert_eq!((warning.sensor.as_str(), warning.celsius), ("unknown", 0.0));
        assert_eq!(dog.sample(at(t0, 6), true, None, Some(40.0)), None);
        assert_eq!(
            dog.sample(at(t0, 7), true, Some(60.0), Some(40.0)),
            Some(Event::Release)
        );
        // A missing GPU reading alone is normal (the dGPU sleeps).
        for s in 8..20 {
            assert_eq!(dog.sample(at(t0, s), true, Some(60.0), None), None);
        }
    }

    #[test]
    fn mainline_points_follow_the_cpu_limit() {
        assert_eq!(
            Points::default(),
            Points {
                trip_c: 95.0,
                release_c: 85.0
            }
        );
        assert_eq!(Points::mainline(Some(90)).trip_c, 95.0);
        assert_eq!(Points::mainline(None).trip_c, 105.0);
        assert_eq!(Points::mainline(Some(100)).release_c, RELEASE_C);

        let t0 = Instant::now();
        let mut dog = Watchdog::default();
        dog.configure(Points::mainline(Some(90)), WatchdogAction::LeftCustom);
        // 94 °C is not 5 °C above a limit of 90.
        for s in 0..10 {
            assert_eq!(dog.sample(at(t0, s), true, Some(94.0), None), None);
        }
        for s in 10..15 {
            assert_eq!(dog.sample(at(t0, s), true, Some(95.0), None), None);
        }
        let Some(Event::Trip(warning)) = dog.sample(at(t0, 15), true, Some(96.0), None) else {
            panic!("must trip after 5 s at 95 °C")
        };
        assert_eq!(warning.action, WatchdogAction::LeftCustom);
        assert_eq!((warning.sensor.as_str(), warning.celsius), ("cpu", 96.0));
        // Released below 85 °C, and still configured afterwards.
        assert_eq!(dog.sample(at(t0, 16), false, Some(86.0), None), None);
        assert_eq!(
            dog.sample(at(t0, 17), false, Some(84.0), None),
            Some(Event::Release)
        );
        for s in 18..23 {
            assert_eq!(dog.sample(at(t0, s), true, Some(95.0), None), None);
        }
        let event = dog.sample(at(t0, 23), true, Some(95.0), None);
        assert!(
            matches!(event, Some(Event::Trip(ref w)) if w.action == WatchdogAction::LeftCustom)
        );
    }

    #[test]
    fn its_own_kind_says_full_speed() {
        let t0 = Instant::now();
        let mut dog = Watchdog::default();
        dog.sample(at(t0, 0), true, Some(96.0), None);
        let Some(Event::Trip(warning)) = dog.sample(at(t0, 5), true, Some(96.0), None) else {
            panic!("must trip")
        };
        assert_eq!(warning.action, WatchdogAction::FullSpeed);
    }

    #[test]
    fn disarmed_it_forgets_and_never_trips() {
        let t0 = Instant::now();
        let mut dog = Watchdog::default();
        for s in 0..4 {
            dog.sample(at(t0, s), true, Some(99.0), None);
        }
        // Custom left before the 5 s were up: the count starts again when armed again.
        assert_eq!(dog.sample(at(t0, 4), false, Some(99.0), None), None);
        for s in 5..20 {
            assert_eq!(dog.sample(at(t0, s), false, Some(99.0), None), None);
        }
        assert_eq!(dog.sample(at(t0, 20), true, Some(99.0), None), None);
        assert!(!dog.is_tripped());
    }
}
