//! When to notify about Hybrid-Auto: programs that keep the NVIDIA GPU awake on battery, or a lock
//! that does not work. The lock itself needs neither the app nor the tray; these messages do.
//!
//! Each is sent at most once until the cable is back (a failure still follows the other one), and
//! taken back as soon as it no longer holds.

use std::time::{Duration, Instant};

use legion_control_core::GpuAutoHolder;

use crate::pages::graphics::{AutoLine, AutoNow};

/// On battery without the lock service for this long: it is not just being started (again).
pub const MISSING_GRACE: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// These programs keep the GPU awake.
    StillInUse(Vec<GpuAutoHolder>),
    /// Nothing is locked.
    NotWorking,
    /// What was sent last no longer holds.
    Withdraw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    StillInUse,
    NotWorking,
}

#[derive(Debug, Default)]
pub struct AutoWatch {
    /// The gravest one sent since the cable was pulled.
    sent: Option<Kind>,
    shown: Option<Kind>,
    missing_since: Option<Instant>,
}

impl AutoWatch {
    /// Feeds one model update; `auto` as the pages see it (`None`: another mode runs).
    pub fn observe(
        &mut self,
        auto: Option<&AutoNow>,
        ac_online: Option<bool>,
        now: Instant,
    ) -> Option<Notice> {
        let line = auto.map(|auto| auto.line);
        let on_battery = match line {
            None | Some(AutoLine::PluggedIn) => false,
            // Without its report, only the app's own reading tells.
            Some(AutoLine::NotRunning) => ac_online == Some(false),
            Some(_) => true,
        };
        if !on_battery {
            self.sent = None;
        }
        let missing = on_battery && line == Some(AutoLine::NotRunning);
        if !missing {
            self.missing_since = None;
        }
        let kind = match line {
            Some(AutoLine::Programs) => Some(Kind::StillInUse),
            Some(AutoLine::Failed(_)) => Some(Kind::NotWorking),
            _ if missing => {
                let since = *self.missing_since.get_or_insert(now);
                (now.saturating_duration_since(since) >= MISSING_GRACE).then_some(Kind::NotWorking)
            }
            _ => None,
        };
        if kind.is_some() && kind > self.sent {
            self.sent = kind;
            self.shown = kind;
            return Some(match kind {
                Some(Kind::StillInUse) => {
                    Notice::StillInUse(auto.map(|a| a.programs.clone()).unwrap_or_default())
                }
                _ => Notice::NotWorking,
            });
        }
        if self.shown.is_some() && self.shown != kind {
            self.shown = None;
            return Some(Notice::Withdraw);
        }
        None
    }

    /// The "still in use" message is still wanted (its names are looked up in between).
    pub fn still_in_use(&self) -> bool {
        self.shown == Some(Kind::StillInUse)
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::{GpuAutoReason, GpuAutoState, GpuMode};

    use super::*;
    use crate::{
        data::{Command, UiModel, demo},
        pages::graphics,
        tray::strings,
    };
    use demo::LockService::{self, NotRunning, Reports};

    const PLUGGED_IN: LockService = Reports(GpuAutoState::PluggedIn, None);
    const WAITING: LockService = Reports(GpuAutoState::Waiting, None);
    const SETTLING: LockService = Reports(GpuAutoState::Settling, None);
    const ASLEEP: LockService = Reports(GpuAutoState::Asleep, None);
    const IN_USE: LockService = Reports(GpuAutoState::InUse, None);
    const SCREEN: LockService = Reports(GpuAutoState::InUse, Some(GpuAutoReason::ExternalScreen));
    const FAILED: LockService = Reports(GpuAutoState::Failed, Some(GpuAutoReason::FilterRefused));

    /// Feeds the watch what the pages see of a model, one second apart.
    struct Script {
        watch: AutoWatch,
        model: UiModel,
        now: Instant,
    }

    impl Script {
        fn new() -> Self {
            let mut model = demo::model(false);
            demo::apply(&mut model, Command::SetGpuMode(GpuMode::Auto));
            Self {
                watch: AutoWatch::default(),
                model,
                now: Instant::now(),
            }
        }

        fn look(&mut self) -> Option<Notice> {
            self.now += Duration::from_secs(1);
            let auto = graphics::auto_now(&self.model);
            let ac = self.model.power.ac_online;
            self.watch.observe(auto.as_ref(), ac, self.now)
        }

        fn lock(&mut self, lock: LockService) -> Option<Notice> {
            self.model.power.ac_online = Some(true);
            demo::run_lock_service(&mut self.model, lock);
            self.look()
        }

        fn in_use(&mut self) -> Vec<u32> {
            match self.lock(IN_USE) {
                Some(Notice::StillInUse(programs)) => programs.iter().map(|p| p.pid).collect(),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn names_the_programs_once_per_unplugging() {
        let mut s = Script::new();
        for quiet in [PLUGGED_IN, WAITING, SETTLING, ASLEEP, SCREEN, SETTLING] {
            assert_eq!(s.lock(quiet), None, "{quiet:?}");
        }
        let programs = s.in_use();
        assert_eq!(programs, demo::PROGRAMS.map(|(pid, ..)| pid), "no desktop");
        assert!(s.watch.still_in_use());
        assert_eq!(s.look(), None, "said once");
        // Closed: it sleeps. In use again before the cable is back: not said again.
        assert_eq!(s.lock(ASLEEP), Some(Notice::Withdraw));
        assert!(!s.watch.still_in_use());
        assert_eq!(s.look(), None);
        assert_eq!(s.lock(IN_USE), None);
        assert_eq!(s.lock(PLUGGED_IN), None);
        // The next unplugging counts anew; plugging in takes the message back.
        s.in_use();
        assert_eq!(s.lock(PLUGGED_IN), Some(Notice::Withdraw));
    }

    #[test]
    fn a_failed_lock_is_reported_even_after_the_programs() {
        let mut s = Script::new();
        s.in_use();
        assert_eq!(s.lock(FAILED), Some(Notice::NotWorking), "replaces it");
        assert!(!s.watch.still_in_use());
        assert_eq!(s.look(), None);
        assert_eq!(s.lock(SETTLING), Some(Notice::Withdraw), "it works again");
        assert_eq!(s.lock(IN_USE), None);
        assert_eq!(s.lock(FAILED), None);
        // Another mode is chosen: nothing left to say.
        assert_eq!(s.lock(PLUGGED_IN), None);
        assert_eq!(s.lock(FAILED), Some(Notice::NotWorking));
        demo::apply(&mut s.model, Command::SetGpuMode(GpuMode::Hybrid));
        assert_eq!(s.look(), Some(Notice::Withdraw));
    }

    #[test]
    fn a_missing_lock_service_is_reported_on_battery_after_a_while() {
        let mut s = Script::new();
        let grace = MISSING_GRACE.as_secs();
        // Plugged in, nothing would be locked anyway.
        s.lock(NotRunning);
        s.model.power.ac_online = Some(true);
        assert!((0..2 * grace).all(|_| s.look().is_none()));
        // It is restarted in time.
        s.model.power.ac_online = Some(false);
        assert!((0..grace).all(|_| s.look().is_none()));
        assert_eq!(s.lock(SETTLING), None);
        // It is not.
        assert_eq!(s.lock(NotRunning), None);
        assert!((1..grace).all(|_| s.look().is_none()));
        assert_eq!(s.look(), Some(Notice::NotWorking));
        assert_eq!(s.look(), None);
        s.model.power.ac_online = Some(true);
        assert_eq!(s.look(), Some(Notice::Withdraw));
    }

    #[test]
    fn the_texts() {
        assert_eq!(strings::GPU_IN_USE_TITLE(), "NVIDIA GPU still in use");
        for (names, body) in [
            (
                &["Blender"][..],
                "Blender keeps it on. Close it to save battery.",
            ),
            (
                &["Blender", "Steam"],
                "Blender and Steam keep it on. Close them to save battery.",
            ),
            (
                &["A", "B", "C", "D", "E"],
                "A, B, C and 2 more keep it on. Close them to save battery.",
            ),
        ] {
            assert_eq!(strings::gpu_in_use_body(names), body);
        }
    }
}
