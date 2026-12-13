//! Tells thermal-mode changes made outside the app (Fn+Q, the firmware reacting to the charger,
//! other tools) from the ones the app asked for itself.
//!
//! The app's own requests show up as `SetThermalMode` in [`crate::data::UiModel::pending`] while
//! the daemon works on them. The daemon's answer and its `StateChanged` signal may reach the GUI
//! in either order, so a request is remembered for a short while after it left `pending`.

use std::time::{Duration, Instant};

use legion_control_core::ThermalMode;

/// How long a request is still recognised after it was last seen pending.
pub const OWN_REQUEST_GRACE: Duration = Duration::from_secs(10);

/// A settled thermal-mode change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Fn+Q, the firmware, another tool.
    Outside(ThermalMode),
    /// What the app (a page or the tray menu) asked for.
    Own(ThermalMode),
}

#[derive(Debug, Default)]
pub struct ModeWatch {
    /// Last settled mode seen (`Settings::thermal_mode`, not the optimistic value).
    last: Option<ThermalMode>,
    own: Vec<(ThermalMode, Instant)>,
}

impl ModeWatch {
    /// Records a request the app is about to send (the tray menu does this before `send`).
    pub fn note_request(&mut self, mode: ThermalMode, now: Instant) {
        match self.own.iter_mut().find(|(m, _)| *m == mode) {
            Some((_, seen)) => *seen = now,
            None => self.own.push((mode, now)),
        }
    }

    /// Feeds one model update. Returns the new mode when it changed, and whether the app asked
    /// for it. The first reading, and readings that come or go (sensor lost, service restarts),
    /// are not changes.
    pub fn observe(
        &mut self,
        settled: Option<ThermalMode>,
        pending: &[ThermalMode],
        now: Instant,
    ) -> Option<Change> {
        for &mode in pending {
            self.note_request(mode, now);
        }
        self.own
            .retain(|(_, seen)| now.saturating_duration_since(*seen) <= OWN_REQUEST_GRACE);
        if settled == self.last {
            return None;
        }
        let previous = std::mem::replace(&mut self.last, settled);
        let (Some(_), Some(mode)) = (previous, settled) else {
            return None;
        };
        if let Some(i) = self.own.iter().position(|(m, _)| *m == mode) {
            self.own.remove(i);
            return Some(Change::Own(mode));
        }
        Some(Change::Outside(mode))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Change::{Outside, Own};
    use ThermalMode::*;

    #[test]
    fn announces_only_outside_changes() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut w = ModeWatch::default();

        assert_eq!(w.observe(Some(Balanced), &[], at(0)), None, "first reading");
        assert_eq!(w.observe(Some(Balanced), &[], at(1)), None);
        // Fn+Q.
        assert_eq!(
            w.observe(Some(Performance), &[], at(2)),
            Some(Outside(Performance))
        );

        // The app asks for Quiet; the daemon answers before its StateChanged arrives.
        assert_eq!(w.observe(Some(Performance), &[Quiet], at(3)), None);
        assert_eq!(w.observe(Some(Performance), &[], at(4)), None);
        assert_eq!(w.observe(Some(Quiet), &[], at(5)), Some(Own(Quiet)));

        // A request that was refused does not hide a later Fn+Q into the same mode for long.
        w.note_request(Balanced, at(6));
        assert_eq!(w.observe(Some(Quiet), &[], at(30)), None);
        assert_eq!(
            w.observe(Some(Balanced), &[], at(31)),
            Some(Outside(Balanced))
        );

        // Losing and regaining the reading is not a change.
        assert_eq!(w.observe(None, &[], at(32)), None);
        assert_eq!(w.observe(Some(Performance), &[], at(33)), None);
    }
}
