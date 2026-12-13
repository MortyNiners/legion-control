//! When something that follows the charger acts: the thermal mode per power source (the service)
//! and the adaptive refresh rate (the app's background service) share this rule.
//!
//! Only on a *change* of power source, once, after it has lasted [`DEBOUNCE`]. What the user picks
//! in between stays until the next change, and an unknown power source is no change.

use std::time::{Duration, Instant};

use crate::PowerSource;

/// How long a new power source must last: a loose plug is no change.
pub const DEBOUNCE: Duration = Duration::from_secs(3);

/// What to do after a look at the power source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// A change that has not lasted long enough yet: look again after this long.
    Wait(Duration),
    Act(PowerSource),
}

/// Decides when to act, from nothing but the time and the power source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Follower {
    /// Acted on last, or settled by the user's own pick. `None` before the first known source.
    pub acted_on: Option<PowerSource>,
    /// Another source, and since when it has been there at every look.
    pub changed: Option<(PowerSource, Instant)>,
}

impl Follower {
    /// [`Step::Act`] is returned until [`Follower::settle`].
    pub fn look(&mut self, now: Instant, source: Option<PowerSource>) -> Step {
        let Some(source) = source.filter(|&source| self.acted_on != Some(source)) else {
            self.changed = None;
            return Step::Nothing;
        };
        let since = match self.changed {
            Some((seen, since)) if seen == source => since,
            _ => now,
        };
        self.changed = Some((source, since));
        match DEBOUNCE.saturating_sub(now.saturating_duration_since(since)) {
            Duration::ZERO => Step::Act(source),
            left => Step::Wait(left),
        }
    }

    /// `source` needs no (more) action. True if that is news.
    pub fn settle(&mut self, source: PowerSource) -> bool {
        self.changed = None;
        self.acted_on.replace(source) != Some(source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PowerSource::{Battery, PluggedIn};

    const AC: Option<PowerSource> = Some(PluggedIn);
    const BAT: Option<PowerSource> = Some(Battery);

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// Looks at the given times (ms) and settles whatever it acts on; returns when it acted on what.
    fn acts(
        acted_on: Option<PowerSource>,
        looks: &[(u64, Option<PowerSource>)],
    ) -> Vec<(u64, PowerSource)> {
        let start = Instant::now();
        let mut follower = Follower {
            acted_on,
            changed: None,
        };
        let mut acts = Vec::new();
        for &(at, source) in looks {
            if let Step::Act(source) = follower.look(start + ms(at), source) {
                follower.settle(source);
                acts.push((at, source));
            }
        }
        acts
    }

    #[test]
    fn acts_once_on_every_change_that_lasts() {
        type Case = (
            &'static str,
            Option<PowerSource>,
            &'static [(u64, Option<PowerSource>)],
            &'static [(u64, PowerSource)],
        );
        #[rustfmt::skip]
        let table: &[Case] = &[
            // Edges.
            ("unplugged", AC, &[(0, AC), (100, BAT), (3099, BAT), (3100, BAT), (9000, BAT)], &[(3100, Battery)]),
            ("plugged in", BAT, &[(0, BAT), (100, AC), (3100, AC), (9000, AC)], &[(3100, PluggedIn)]),
            ("out and back in", AC, &[(0, BAT), (3000, BAT), (60_000, AC), (63_000, AC)],
                &[(3000, Battery), (63_000, PluggedIn)]),
            ("a late look", AC, &[(0, BAT), (20_000, BAT)], &[(20_000, Battery)]),
            // No change, however often it is looked at.
            ("same source", AC, &[(0, AC), (5000, AC), (500_000, AC)], &[]),
            ("same source on battery", BAT, &[(0, BAT), (5000, BAT), (500_000, BAT)], &[]),
            // Debounce and flapping.
            ("a short interruption", AC, &[(0, BAT), (2900, AC), (3000, AC), (9000, AC)], &[]),
            ("a loose plug", AC, &[(0, BAT), (2000, AC), (2500, BAT), (3000, BAT), (5400, BAT), (5500, BAT)],
                &[(5500, Battery)]),
            ("a loose plug that ends where it began", AC,
                &[(0, BAT), (1000, AC), (2000, BAT), (3000, AC), (4000, BAT), (5000, AC), (60_000, AC)], &[]),
            // Service start: the source last acted on comes from disk.
            ("started on the other source", AC, &[(0, BAT), (3000, BAT)], &[(3000, Battery)]),
            ("started on the same source", BAT, &[(0, BAT), (3000, BAT)], &[]),
            ("unplugged while starting", AC, &[(0, AC), (500, BAT), (3500, BAT)], &[(3500, Battery)]),
            // Never acted yet (turned on while the source was unknown).
            ("first known source", None, &[(0, None), (9000, AC), (12_000, AC), (99_000, AC)],
                &[(12_000, PluggedIn)]),
            // Unknown: nothing, and no change when the old source comes back.
            ("unknown", AC, &[(0, None), (5000, None), (500_000, None)], &[]),
            ("unknown in between", AC, &[(0, None), (5000, AC), (9000, AC)], &[]),
            ("unknown before the change", AC, &[(0, None), (5000, BAT), (8000, BAT)], &[(8000, Battery)]),
            ("unknown while waiting starts over", AC,
                &[(0, BAT), (2000, None), (2500, BAT), (3000, BAT), (5500, BAT)], &[(5500, Battery)]),
        ];
        for (name, acted_on, looks, expected) in table {
            assert_eq!(acts(*acted_on, looks), *expected, "{name}");
        }
    }

    #[test]
    fn the_wait_ends_when_the_change_is_old_enough() {
        let start = Instant::now();
        let mut follower = Follower {
            acted_on: AC,
            changed: None,
        };
        assert_eq!(follower.look(start, AC), Step::Nothing);
        assert_eq!(follower.look(start + ms(10), BAT), Step::Wait(DEBOUNCE));
        assert_eq!(follower.look(start + ms(1010), BAT), Step::Wait(ms(2000)));
        let due = start + ms(10) + DEBOUNCE;
        assert_eq!(follower.look(due, BAT), Step::Act(Battery));
        // Asked again before it was done: still due.
        assert_eq!(follower.look(due, BAT), Step::Act(Battery));
        assert!(follower.settle(Battery));
        assert!(!follower.settle(Battery), "no news, nothing to store");
        assert_eq!(follower.look(due, BAT), Step::Nothing);
    }
}
