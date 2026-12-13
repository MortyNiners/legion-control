//! When to lock, and what to report: a pure state machine. The loop ([`super`]) tells it what it
//! sees ([`Look`]), does what it answers ([`Action`]) and reports back ([`Machine::done`]). Time is
//! a number it is given, so the tests script it.
//!
//! Rules:
//! * Locked only on battery, and only after [`DEBOUNCE`] without interruption. Unlocked at once
//!   when power returns (or cannot be read: the loop then says "not on battery").
//! * A compositor that starts while the GPU is locked would lose the GPU's outputs until the next
//!   login, so the login screen stays unlocked, and a new desktop is given the time to open the
//!   GPU ([`LOGIN_GRACE`] at least, [`LOGIN_LIMIT`] at most).
//! * Without a desktop in front (a text console, the one NVIDIA's suspend script switches to, no
//!   logind) an engaged lock stays, and a missing one is not waited for longer than that either.
//! * A lock that fails its check is gone, and stays so until the next unplugging: plain Hybrid.

use std::time::Duration;

use legion_control_core::{GpuAutoReason, GpuAutoState};
use tracing::info;

use super::facts::Power;

/// Battery power without interruption before the lock engages. Also gives the daemon the time to
/// reset GPU clock offsets, and the cable the time to be plugged back in.
pub const DEBOUNCE: Duration = Duration::from_secs(3);
/// How long a new desktop may take to open the GPU, and how long no desktop is waited for.
pub const LOGIN_LIMIT: Duration = Duration::from_secs(60);
/// A new desktop is left alone at least this long: its Xwayland and sound server start around the
/// compositor and would miss the GPU's outputs and HDMI sound until they are restarted.
pub const LOGIN_GRACE: Duration = Duration::from_secs(10);
/// No verdict earlier than this after locking or resuming: the driver itself wakes the GPU for the
/// cable change (about 22 s on the 82RG). Also how long the GPU has to be awake without a break to
/// count as in use.
pub const SETTLE: Duration = Duration::from_secs(30);
/// Slack when the GPU's awake time is compared with the clock.
const TOLERANCE: Duration = Duration::from_millis(500);

/// Time until the next look when nothing happens.
const IDLE_TICK: Duration = Duration::from_secs(60);
const IN_USE_TICK: Duration = Duration::from_secs(15);
/// At the login screen; logind reports the login itself.
const GREETER_TICK: Duration = Duration::from_secs(15);
const NO_DESKTOP_TICK: Duration = DEBOUNCE;
const SETTLING_TICK: Duration = Duration::from_secs(5);
const WAITING_TICK: Duration = Duration::from_secs(1);

/// The active session of the laptop's own seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desktop {
    /// The login screen.
    Greeter,
    /// A user's graphical session, running for `age`; `drm`: a process of that user has a DRM
    /// node of the NVIDIA GPU open, so the compositor has set it up.
    User { age: Duration, drm: bool },
    /// A text console, no session, or logind does not say.
    None,
}

/// What the loop sees. Only `battery` matters while it is false.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    /// Certainly on battery power.
    pub battery: bool,
    /// The system was suspended since the last look.
    pub resumed: bool,
    pub desktop: Desktop,
}

/// What the loop has to do now; it reports the result to [`Machine::done`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Unlocked, and it stays so.
    Nothing,
    /// Remove the lock (always works).
    Unlock,
    /// Engage the lock and check it. A failure must leave nothing locked.
    Lock,
    /// Check the engaged lock and renew its lists. A failure must leave nothing locked.
    Check,
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    PluggedIn,
    Waiting,
    Locked(Locked),
    Failed(GpuAutoReason),
}

#[derive(Clone, Copy, Debug)]
struct Locked {
    /// Locked or resumed then; no verdict for [`SETTLE`].
    settling_since: Duration,
    verdict: Option<Verdict>,
    /// Awake without a break since then.
    awake_since: Option<Duration>,
    /// The last reading of the GPU's awake time.
    last: Option<(Duration, u64)>,
    /// The first one under this lock.
    first_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Asleep,
    InUse,
}

#[derive(Debug)]
pub struct Machine {
    phase: Phase,
    /// On battery without interruption since then.
    battery_since: Option<Duration>,
    /// No desktop in front since then.
    no_desktop_since: Option<Duration>,
    desktop: Desktop,
}

impl Machine {
    pub fn new() -> Self {
        Self {
            phase: Phase::PluggedIn,
            battery_since: None,
            no_desktop_since: None,
            desktop: Desktop::None,
        }
    }

    pub fn is_locked(&self) -> bool {
        matches!(self.phase, Phase::Locked(_))
    }

    /// The next thing to do. `now`: a clock that stands still while the system is suspended.
    pub fn next(&mut self, now: Duration, look: &Look) -> Action {
        let was_locked = self.is_locked();
        if !look.battery {
            self.phase = Phase::PluggedIn;
            self.battery_since = None;
            self.no_desktop_since = None;
            return if was_locked {
                Action::Unlock
            } else {
                Action::Nothing
            };
        }
        let battery_for = now.saturating_sub(*self.battery_since.get_or_insert(now));
        self.desktop = look.desktop;
        let no_desktop_for = match look.desktop {
            Desktop::None => now.saturating_sub(*self.no_desktop_since.get_or_insert(now)),
            _ => {
                self.no_desktop_since = None;
                Duration::ZERO
            }
        };
        let wanted = match look.desktop {
            Desktop::Greeter => false,
            Desktop::User { age, drm } => (drm && age >= LOGIN_GRACE) || age >= LOGIN_LIMIT,
            Desktop::None => was_locked || no_desktop_for >= LOGIN_LIMIT,
        };
        match &mut self.phase {
            Phase::Locked(_) if !wanted => {
                self.phase = Phase::Waiting;
                Action::Unlock
            }
            Phase::Locked(locked) => {
                if look.resumed {
                    *locked = Locked {
                        first_ms: locked.first_ms,
                        ..Locked::since(now)
                    };
                }
                Action::Check
            }
            // Not before the next unplugging.
            Phase::Failed(reason) if !is_missing(*reason) => Action::Nothing,
            Phase::Failed(_) | Phase::PluggedIn | Phase::Waiting => {
                if wanted && battery_for >= DEBOUNCE {
                    Action::Lock
                } else {
                    if !matches!(self.phase, Phase::Failed(_)) {
                        self.phase = Phase::Waiting;
                    }
                    Action::Nothing
                }
            }
        }
    }

    /// The result of [`Action::Lock`] or [`Action::Check`]; `power`: the GPU afterwards.
    pub fn done(&mut self, now: Duration, result: Result<(), GpuAutoReason>, power: Power) {
        if let Err(reason) = result {
            self.phase = Phase::Failed(reason);
            return;
        }
        if !self.is_locked() {
            self.phase = Phase::Locked(Locked::since(now));
        }
        if let Phase::Locked(locked) = &mut self.phase {
            locked.watch(now, power);
        }
    }

    pub fn state(&self) -> GpuAutoState {
        match &self.phase {
            Phase::PluggedIn => GpuAutoState::PluggedIn,
            Phase::Waiting => GpuAutoState::Waiting,
            Phase::Locked(locked) => match locked.verdict {
                None => GpuAutoState::Settling,
                Some(Verdict::Asleep) => GpuAutoState::Asleep,
                Some(Verdict::InUse) => GpuAutoState::InUse,
            },
            Phase::Failed(_) => GpuAutoState::Failed,
        }
    }

    pub fn failure(&self) -> Option<GpuAutoReason> {
        match self.phase {
            Phase::Failed(reason) => Some(reason),
            _ => None,
        }
    }

    /// How long the GPU has been awake since the lock engaged.
    pub fn awake_ms(&self) -> u64 {
        match &self.phase {
            Phase::Locked(Locked {
                last: Some((_, last)),
                first_ms: Some(first),
                ..
            }) => last.saturating_sub(*first),
            _ => 0,
        }
    }

    /// The longest time until the next look.
    pub fn tick(&self) -> Duration {
        match &self.phase {
            Phase::PluggedIn | Phase::Failed(_) => IDLE_TICK,
            Phase::Waiting => match self.desktop {
                Desktop::Greeter => GREETER_TICK,
                Desktop::None => NO_DESKTOP_TICK,
                Desktop::User { .. } => WAITING_TICK,
            },
            Phase::Locked(locked) => match locked.verdict {
                Some(Verdict::Asleep) if locked.awake_since.is_none() => IDLE_TICK,
                Some(Verdict::InUse) => IN_USE_TICK,
                // Too early to tell, or awake for a moment.
                _ => SETTLING_TICK,
            },
        }
    }
}

/// There was nothing to lock: no attempt failed, so a driver that loads later is locked at once,
/// and so is the GPU once it is certain that the desktop runs on another one.
fn is_missing(reason: GpuAutoReason) -> bool {
    matches!(
        reason,
        GpuAutoReason::NoDriver | GpuAutoReason::NoDeviceNumbers | GpuAutoReason::DisplayOnDgpu
    )
}

impl Locked {
    fn since(now: Duration) -> Self {
        Self {
            settling_since: now,
            verdict: None,
            awake_since: None,
            last: None,
            first_ms: None,
        }
    }

    /// Follows the GPU's sleep. The kernel's counter of its awake time shows the wakes between two
    /// looks, and whether one that began then has lasted ever since.
    fn watch(&mut self, now: Duration, power: Power) {
        let elapsed = self
            .last
            .map_or(Duration::ZERO, |(at, _)| now.saturating_sub(at));
        let grown = match (self.last, power.active_ms) {
            (Some((_, last)), Some(ms)) => Some(Duration::from_millis(ms.saturating_sub(last))),
            _ => None,
        };
        if power.asleep {
            let awake = grown.unwrap_or_default();
            if !awake.is_zero() && self.verdict == Some(Verdict::Asleep) {
                info!(
                    ms = awake.as_millis(),
                    "the NVIDIA GPU was awake for a moment"
                );
            }
            self.awake_since = None;
        } else {
            let unbroken = match grown {
                Some(grown) if power.active => grown + TOLERANCE >= elapsed,
                // Suspended with the power still on, or no counter: only the looks tell.
                _ => true,
            };
            if !unbroken || self.awake_since.is_none() {
                self.awake_since = Some(now.saturating_sub(grown.unwrap_or_default().min(elapsed)));
            }
        }
        if let Some(ms) = power.active_ms {
            self.last = Some((now, ms));
            self.first_ms.get_or_insert(ms);
        }
        if now.saturating_sub(self.settling_since) < SETTLE {
            return;
        }
        match self.awake_since {
            None => self.verdict = Some(Verdict::Asleep),
            Some(since) if now.saturating_sub(since) >= SETTLE => {
                self.verdict = Some(Verdict::InUse);
            }
            // Awake, but not for long: the last verdict stands.
            Some(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASLEEP: Power = Power {
        asleep: true,
        active: false,
        active_ms: None,
    };

    /// Scripts the machine: time passes in the machine's own ticks unless a test says otherwise,
    /// the lock works, and the GPU sleeps or not as told. Checks after every look that it is
    /// locked only on battery.
    struct Script {
        machine: Machine,
        now: Duration,
        battery: bool,
        resumed: bool,
        desktop: Desktop,
        /// What locking or checking returns.
        result: Result<(), GpuAutoReason>,
        /// The GPU is awake; its counter runs then.
        awake: bool,
        awake_ms: u64,
        actions: Vec<Action>,
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    fn user(age: u64, drm: bool) -> Desktop {
        Desktop::User {
            age: secs(age),
            drm,
        }
    }

    impl Script {
        /// Plugged in, a desktop that has been running for long, the GPU asleep.
        fn new() -> Self {
            Self {
                machine: Machine::new(),
                now: secs(1000),
                battery: false,
                resumed: false,
                desktop: user(900, true),
                result: Ok(()),
                awake: false,
                awake_ms: 7000,
                actions: Vec::new(),
            }
        }

        fn look(&mut self) -> GpuAutoState {
            let look = Look {
                battery: self.battery,
                resumed: std::mem::take(&mut self.resumed),
                desktop: self.desktop,
            };
            let action = self.machine.next(self.now, &look);
            if matches!(action, Action::Lock | Action::Check) {
                let power = Power {
                    asleep: !self.awake,
                    active: self.awake,
                    active_ms: Some(self.awake_ms),
                };
                self.machine.done(self.now, self.result, power);
            }
            self.actions.push(action);
            let state = self.machine.state();
            assert_eq!(state.is_locked(), self.machine.is_locked());
            assert!(self.battery || state == GpuAutoState::PluggedIn);
            assert_eq!(
                self.machine.failure().is_some(),
                state == GpuAutoState::Failed
            );
            assert!(!self.machine.tick().is_zero() && self.machine.tick() <= secs(60));
            state
        }

        fn pass(&mut self, time: Duration) {
            self.now += time;
            if self.awake {
                self.awake_ms += time.as_millis() as u64;
            }
            if let Desktop::User { age, .. } = &mut self.desktop {
                *age += time;
            }
        }

        /// Lets `time` pass with a look at every tick of the machine, and one at the end.
        fn run(&mut self, time: Duration) -> GpuAutoState {
            let end = self.now + time;
            while self.now < end {
                let step = self.machine.tick().min(end - self.now);
                self.pass(step);
                self.look();
            }
            self.machine.state()
        }

        fn unplug(&mut self) -> GpuAutoState {
            self.battery = true;
            self.look()
        }

        fn plug(&mut self) -> GpuAutoState {
            self.battery = false;
            self.look()
        }

        fn took(&mut self, action: Action) -> usize {
            let count = self.actions.iter().filter(|&&a| a == action).count();
            self.actions.clear();
            count
        }
    }

    use GpuAutoState::{Asleep, Failed, InUse, PluggedIn, Settling, Waiting};

    #[test]
    fn unplugging_locks_after_three_seconds_and_plugging_in_unlocks_at_once() {
        let mut s = Script::new();
        assert_eq!(s.look(), PluggedIn);
        assert_eq!(s.machine.tick(), IDLE_TICK);
        assert_eq!(s.run(secs(600)), PluggedIn);
        assert_eq!(s.took(Action::Lock), 0);

        assert_eq!(s.unplug(), Waiting);
        assert_eq!(s.machine.tick(), WAITING_TICK);
        assert_eq!(s.run(Duration::from_millis(2900)), Waiting);
        assert_eq!(s.run(Duration::from_millis(100)), Settling);
        // The driver wakes the GPU for the cable change: no verdict before 30 s.
        s.awake = true;
        assert_eq!(s.run(secs(22)), Settling);
        assert_eq!(s.machine.tick(), SETTLING_TICK);
        s.awake = false;
        assert_eq!(s.run(secs(7)), Settling);
        assert_eq!(s.run(secs(1)), Asleep);
        assert_eq!(s.machine.tick(), IDLE_TICK);
        assert_eq!(s.machine.awake_ms(), 22_000);
        assert_eq!(s.run(secs(3600)), Asleep);
        assert_eq!(s.took(Action::Lock), 1);

        assert_eq!(s.plug(), PluggedIn);
        assert_eq!(s.took(Action::Unlock), 1);
        assert_eq!(s.machine.awake_ms(), 0);
        s.run(secs(600));
        assert_eq!(s.took(Action::Unlock), 0);
    }

    #[test]
    fn a_glitch_never_locks_and_flapping_ends_right() {
        let mut s = Script::new();
        s.look();
        s.unplug();
        s.run(secs(2));
        assert_eq!(s.plug(), PluggedIn);
        assert_eq!(s.took(Action::Lock), 0);

        // Every interruption starts the 3 s again.
        for _ in 0..20 {
            assert_eq!(s.unplug(), Waiting);
            assert_eq!(s.run(Duration::from_millis(2900)), Waiting);
            assert_eq!(s.plug(), PluggedIn);
            s.run(Duration::from_millis(300));
        }
        assert_eq!(s.took(Action::Lock), 0);
        // Slow enough to lock: each one is released again.
        for _ in 0..20 {
            s.unplug();
            assert_eq!(s.run(secs(4)), Settling);
            assert_eq!(s.plug(), PluggedIn);
        }
        assert_eq!(s.actions.iter().filter(|&&a| a == Action::Lock).count(), 20);
        assert_eq!(s.took(Action::Unlock), 20);
        s.unplug();
        assert_eq!(s.run(secs(40)), Asleep);
    }

    #[test]
    fn booting_on_battery_waits_for_the_desktop() {
        let mut s = Script::new();
        s.battery = true;
        // The service starts before the login screen.
        s.desktop = Desktop::None;
        assert_eq!(s.look(), Waiting);
        assert_eq!(s.run(secs(5)), Waiting);
        s.desktop = Desktop::Greeter;
        assert_eq!(s.look(), Waiting);
        assert_eq!(s.machine.tick(), GREETER_TICK);
        assert_eq!(
            s.run(secs(3600)),
            Waiting,
            "the login screen stays unlocked"
        );
        // Logged in: the compositor has not opened the GPU yet.
        s.desktop = user(0, false);
        assert_eq!(s.look(), Waiting);
        assert_eq!(s.machine.tick(), WAITING_TICK);
        assert_eq!(s.run(secs(5)), Waiting);
        // It has, but the rest of the desktop is still starting.
        s.desktop = user(5, true);
        assert_eq!(s.run(secs(4)), Waiting);
        assert_eq!(s.run(secs(1)), Settling);
        assert_eq!(s.run(secs(30)), Asleep);
        assert_eq!(s.took(Action::Lock), 1);
    }

    #[test]
    fn a_desktop_that_never_opens_the_gpu_is_not_waited_for_longer_than_a_minute() {
        let mut s = Script::new();
        s.desktop = user(0, false);
        s.unplug();
        assert_eq!(s.run(secs(59)), Waiting);
        assert_eq!(s.run(secs(1)), Settling);

        // No desktop at all since the start (a text console, or no logind).
        let mut s = Script::new();
        s.desktop = Desktop::None;
        s.unplug();
        assert_eq!(s.run(secs(59)), Waiting);
        assert_eq!(s.run(secs(1)), Settling);
    }

    #[test]
    fn logging_out_unlocks_for_the_next_desktop() {
        let mut s = Script::new();
        s.unplug();
        assert_eq!(s.run(secs(60)), Asleep);
        s.took(Action::Lock);
        // Between two sessions the lock stays, at the login screen it goes.
        s.desktop = Desktop::None;
        assert_eq!(s.look(), Asleep);
        s.desktop = Desktop::Greeter;
        assert_eq!(s.look(), Waiting);
        assert_eq!(s.took(Action::Unlock), 1);
        s.run(secs(100));
        // Another user, whose compositor starts now.
        s.desktop = user(1, false);
        assert_eq!(s.run(secs(3)), Waiting);
        s.desktop = user(12, true);
        assert_eq!(s.look(), Settling);
        // A session that starts without a login screen in between.
        s.desktop = user(0, false);
        assert_eq!(s.look(), Waiting);
        s.desktop = user(11, true);
        assert_eq!(s.look(), Settling);
    }

    #[test]
    fn a_text_console_keeps_the_lock() {
        let mut s = Script::new();
        s.unplug();
        s.run(secs(60));
        s.actions.clear();
        // NVIDIA's suspend script switches to an empty console and back.
        s.desktop = Desktop::None;
        assert_eq!(s.run(secs(300)), Asleep);
        s.desktop = user(900, true);
        assert_eq!(s.run(secs(10)), Asleep);
        assert_eq!(s.took(Action::Unlock), 0);
    }

    #[test]
    fn resume_settles_again() {
        let mut s = Script::new();
        s.unplug();
        assert_eq!(s.run(secs(60)), Asleep);
        s.actions.clear();
        s.resumed = true;
        s.awake = true;
        assert_eq!(s.look(), Settling);
        assert_eq!(s.run(secs(20)), Settling);
        s.awake = false;
        assert_eq!(s.run(secs(10)), Asleep);
        assert_eq!(s.took(Action::Unlock), 0, "the lock itself outlives it");

        // Suspended plugged in, resumed on battery.
        let mut s = Script::new();
        s.look();
        s.resumed = true;
        assert_eq!(s.unplug(), Waiting);
        assert_eq!(s.run(secs(3)), Settling);
        // And the other way round: unlocked at the first look.
        s.resumed = true;
        assert_eq!(s.plug(), PluggedIn);
    }

    #[test]
    fn a_failure_lasts_until_the_next_unplugging() {
        for reason in [
            GpuAutoReason::FilterRefused,
            GpuAutoReason::NotRefused,
            GpuAutoReason::Unverifiable,
        ] {
            // While locking.
            let mut s = Script::new();
            s.result = Err(reason);
            s.unplug();
            assert_eq!(s.run(secs(3)), Failed, "{reason:?}");
            assert_eq!(s.machine.failure(), Some(reason));
            assert!(!s.machine.is_locked());
            s.result = Ok(());
            assert_eq!(s.run(secs(3600)), Failed, "not tried again on its own");
            assert_eq!(s.took(Action::Lock), 1);
            assert_eq!(s.plug(), PluggedIn);
            s.unplug();
            assert_eq!(s.run(secs(3)), Settling);

            // While locked.
            s.result = Err(reason);
            s.run(secs(5));
            assert_eq!(s.machine.state(), Failed, "{reason:?}");
            assert!(!s.machine.is_locked());
            assert_eq!(s.machine.awake_ms(), 0);
            s.took(Action::Lock);
            s.result = Ok(());
            s.run(secs(600));
            // Not through a new login either.
            s.desktop = Desktop::Greeter;
            s.run(secs(60));
            s.desktop = user(20, true);
            assert_eq!(s.run(secs(60)), Failed);
            assert_eq!(s.took(Action::Lock), 0);
        }
    }

    #[test]
    fn a_gpu_that_can_be_locked_later_is_locked_then() {
        for reason in [
            GpuAutoReason::NoDriver,
            GpuAutoReason::NoDeviceNumbers,
            GpuAutoReason::DisplayOnDgpu,
        ] {
            let mut s = Script::new();
            s.result = Err(reason);
            s.unplug();
            assert_eq!(s.run(secs(300)), Failed);
            assert_eq!(s.machine.tick(), IDLE_TICK);
            s.result = Ok(());
            assert_eq!(s.look(), Settling, "{reason:?}");
        }
    }

    #[test]
    fn only_a_gpu_awake_without_a_break_is_in_use() {
        let mut s = Script::new();
        s.awake = true;
        s.unplug();
        s.run(secs(3));
        assert_eq!(s.run(secs(29)), Settling);
        assert_eq!(s.run(secs(1)), InUse, "awake for all of the 30 s");
        assert_eq!(s.machine.tick(), IN_USE_TICK);
        assert_eq!(s.run(secs(300)), InUse);
        // The program was closed.
        s.awake = false;
        assert_eq!(s.run(secs(15)), Asleep);

        // A wake of 10 s changes nothing, whether a look falls into it or not.
        s.awake = true;
        s.pass(secs(10));
        s.awake = false;
        assert_eq!(s.run(secs(60)), Asleep);
        s.awake = true;
        s.pass(secs(4));
        assert_eq!(s.look(), Asleep);
        assert_eq!(s.machine.tick(), SETTLING_TICK, "now watched closely");
        s.run(secs(6));
        s.awake = false;
        assert_eq!(s.run(secs(5)), Asleep);
        assert_eq!(s.machine.tick(), IDLE_TICK);

        // Awake for 10 s of every 20 s, as a program that polls the GPU does it.
        for _ in 0..20 {
            s.awake = true;
            assert_eq!(s.run(secs(10)), Asleep);
            s.awake = false;
            assert_eq!(s.run(secs(10)), Asleep);
        }
        // 30 s without a break are use, counted from the wake, not from the look that saw it.
        s.run(secs(120));
        s.awake = true;
        s.pass(secs(20));
        assert_eq!(s.look(), Asleep);
        assert_eq!(s.run(secs(9)), Asleep);
        assert_eq!(s.run(secs(1)), InUse);
    }

    #[test]
    fn a_break_between_two_looks_shows_in_the_counter() {
        let mut s = Script::new();
        s.unplug();
        s.run(secs(60));
        s.awake = true;
        s.run(secs(20));
        // Asleep for a while between two looks that both see it awake.
        s.awake = false;
        s.pass(secs(3));
        s.awake = true;
        s.pass(secs(2));
        assert_eq!(s.look(), Asleep);
        assert_eq!(s.run(secs(27)), Asleep);
        assert_eq!(s.run(secs(1)), InUse);
    }

    #[test]
    fn a_verdict_without_the_counter() {
        let mut machine = Machine::new();
        let look = Look {
            battery: true,
            resumed: false,
            desktop: user(900, true),
        };
        // Suspended, but its power is never cut: not asleep.
        let half = Power {
            asleep: false,
            active: false,
            active_ms: None,
        };
        for (second, power, state) in [
            (0, half, Waiting),
            (3, half, Settling),
            (32, half, Settling),
            (33, half, InUse),
            (48, ASLEEP, Asleep),
            (108, half, Asleep),
            (113, half, Asleep),
            (138, half, InUse),
        ] {
            let now = secs(second);
            if machine.next(now, &look) != Action::Nothing {
                machine.done(now, Ok(()), power);
            }
            assert_eq!(machine.state(), state, "{second} s");
            assert_eq!(machine.awake_ms(), 0);
        }
    }
}
