//! "Undo" for 10 seconds after a risky change: a raised Custom limit, an applied fan curve, the GPU
//! overclock set to Always. No GTK here, so every rule is unit-tested.
//!
//! * What undoes a change is noted when it is sent ([`risky`], [`Book::expect`]) and offered only once
//!   the service applied it ([`Book::applied`]): a refused change has nothing to undo. The value it
//!   sets back is the one the service confirmed, never one still in flight, which it may refuse.
//! * Changes of one kind within the offer's time make one offer (a slider moved several times, "Start
//!   from Quiet" with its seven limits, Apply clicked twice): it keeps the value from before the
//!   first one, counts them, and its time starts again. Another kind gets an offer of its own.
//! * A later change of the same limit or of the curve that is not risky (a lower limit, the curve
//!   from before, a reset) is the last applied one: the offer no longer sets that back, and goes when
//!   nothing is left ([`Update::Gone`]).
//! * While its toast has the pointer or the keyboard focus, an offer lasts ([`Book::hold`]); then it
//!   has its full time again, as the toast does.
//! * Undo sets back the last offer of its kind, and only it, through the same setters as the pages
//!   (the service checks every value again); it is not offered once more for what it sets back.

use std::time::{Duration, Instant};

use legion_control_core::CustomLimit;

use super::{Command, UiModel};
use crate::games::overclock::Choice;

/// How long the offer stays.
pub const UNDO_TIME: Duration = Duration::from_secs(10);
/// A click in the last moment of the toast's slide-out still counts.
const GRACE: Duration = Duration::from_secs(1);

/// What an offer is about; it names the toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Custom limits raised; the number of limits.
    Limits,
    FanCurve,
    Overclock,
}

/// What sets one change back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A setter with the value from before.
    Send(Command),
    /// The GPU overclock's choice from before "Always" (the app's part of it included).
    Overclock(Choice),
}

impl Step {
    fn kind(self) -> Kind {
        match self {
            Self::Send(Command::SetFanCurve(_)) => Kind::FanCurve,
            Self::Overclock(_) => Kind::Overclock,
            Self::Send(_) => Kind::Limits,
        }
    }

    /// What it sets back: one limit, the curve, the overclock.
    fn target(self) -> Target {
        match self {
            Self::Send(command) => target_of(command).unwrap_or(Target::Other),
            Self::Overclock(_) => Target::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Limit(CustomLimit),
    FanCurve,
    Other,
}

/// What undoes `command`, sent now while the model is `m`, if it is a risky change: a Custom limit
/// set higher than the service confirmed, or a fan curve other than the one it applied. The value
/// from before is that confirmed one, not one still in flight (the service may refuse it), so Undo
/// sets back to what really ran; and it always lowers a limit. `None` where it is not known.
pub fn risky(m: &UiModel, command: Command) -> Option<Step> {
    match command {
        Command::SetCustomLimit(limit, value) => {
            let before = m.custom_limit_applied(limit)?;
            (value > before).then_some(Step::Send(Command::SetCustomLimit(limit, before)))
        }
        Command::SetFanCurve(curve) => {
            let before = m.settings.fan_curve?;
            (before != curve).then_some(Step::Send(Command::SetFanCurve(before)))
        }
        _ => None,
    }
}

/// What `command` sets, if an offer could set it back: a limit or the curve.
fn target_of(command: Command) -> Option<Target> {
    match command {
        Command::SetCustomLimit(limit, _) => Some(Target::Limit(limit)),
        Command::SetFanCurve(_) => Some(Target::FanCurve),
        _ => None,
    }
}

/// An offer, as the toast shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    /// The toast's, and Undo's argument.
    pub id: u64,
    pub kind: Kind,
    /// How many things it sets back (limits).
    pub count: usize,
}

/// What an applied change did to the offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    /// The offer to show: new, grown, or smaller after a later change of one of its limits. The toast
    /// with its ID takes the new title, and its time starts again.
    Show(Shown),
    /// The offer had nothing left to set back: its toast goes.
    Gone(u64),
}

#[derive(Debug)]
struct Offer {
    id: u64,
    kind: Kind,
    /// The first value of each thing, from before the first change.
    steps: Vec<Step>,
    until: Instant,
    /// Its toast has the pointer or the keyboard focus: it lasts until they leave.
    held: bool,
}

impl Offer {
    fn shown(&self) -> Shown {
        Shown {
            id: self.id,
            kind: self.kind,
            count: self.steps.len(),
        }
    }

    fn alive(&self, now: Instant) -> bool {
        self.held || now < self.until
    }
}

#[derive(Debug, Default)]
pub struct Book {
    last_id: u64,
    offers: Vec<Offer>,
    /// Sent, not answered yet: the command and what undoes it.
    expected: Vec<(Command, Step)>,
}

impl Book {
    /// `command` is being sent; `step` undoes it once it is applied.
    pub fn expect(&mut self, command: Command, step: Step) {
        self.expected.push((command, step));
    }

    /// The service refused `command`, or it was never sent: nothing to offer.
    pub fn forget(&mut self, command: Command) {
        if let Some(i) = self.expected.iter().position(|(c, _)| *c == command) {
            self.expected.remove(i);
        }
    }

    /// The service is gone: no answer will come for what was sent.
    pub fn forget_all(&mut self) {
        self.expected.clear();
    }

    /// `command` was applied: the offer to show, new or grown, if it was a risky one. Any other change
    /// of a limit or of the curve (lowered, the curve from before, a reset, what Undo sent) is the last
    /// applied one of it: an open offer no longer sets that back, and goes once it is empty.
    pub fn applied(&mut self, command: Command, now: Instant) -> Option<Update> {
        if let Some(i) = self.expected.iter().position(|(c, _)| *c == command) {
            let (_, step) = self.expected.remove(i);
            return Some(Update::Show(self.offer(step, now)));
        }
        let target = target_of(command)?;
        self.offers.retain(|o| o.alive(now));
        let i = self
            .offers
            .iter()
            .position(|o| o.steps.iter().any(|s| s.target() == target))?;
        let offer = &mut self.offers[i];
        offer.steps.retain(|s| s.target() != target);
        if offer.steps.is_empty() {
            let id = offer.id;
            self.offers.remove(i);
            return Some(Update::Gone(id));
        }
        offer.until = now + UNDO_TIME;
        Some(Update::Show(offer.shown()))
    }

    /// Offers `step` now, for a change that needs no answer of the service.
    pub fn offer(&mut self, step: Step, now: Instant) -> Shown {
        self.offers.retain(|o| o.alive(now));
        let kind = step.kind();
        if let Some(offer) = self.offers.iter_mut().find(|o| o.kind == kind) {
            let target = step.target();
            if target == Target::Other {
                // The overclock's choice: the one from before the first change stays.
            } else if !offer.steps.iter().any(|s| s.target() == target) {
                offer.steps.push(step);
            }
            offer.until = now + UNDO_TIME;
            return offer.shown();
        }
        self.last_id += 1;
        let offer = Offer {
            id: self.last_id,
            kind,
            steps: vec![step],
            until: now + UNDO_TIME,
            held: false,
        };
        let shown = offer.shown();
        self.offers.push(offer);
        shown
    }

    /// Undo of the toast `id`: what to set back, while the offer lasts; it is gone afterwards.
    pub fn take(&mut self, id: u64, now: Instant) -> Option<Vec<Step>> {
        let i = self.offers.iter().position(|o| o.id == id)?;
        let offer = self.offers.remove(i);
        (offer.held || now < offer.until + GRACE).then_some(offer.steps)
    }

    /// The toast `id` has the pointer or the keyboard focus (`held`), or no longer has: while it has,
    /// the offer lasts; afterwards its full time starts again, as the toast's does. Nothing for an
    /// offer that is over.
    pub fn hold(&mut self, id: u64, held: bool, now: Instant) {
        if let Some(offer) = self.offers.iter_mut().find(|o| o.id == id && o.alive(now)) {
            offer.held = held;
            if !held {
                offer.until = now + UNDO_TIME;
            }
        }
    }

    /// The newest offer that still lasts, for Ctrl+Z.
    pub fn newest(&self, now: Instant) -> Option<u64> {
        self.offers
            .iter()
            .filter(|o| o.alive(now))
            .map(|o| o.id)
            .max()
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::{FanCurve, GpuOverclock, LimitValue, ThermalMode};

    use super::*;
    use crate::data::demo;

    fn limit(limit: CustomLimit, value: u32) -> Command {
        Command::SetCustomLimit(limit, value)
    }

    fn custom_model() -> UiModel {
        let mut m = demo::model(false);
        m.settings.thermal_mode = Some(ThermalMode::Custom);
        m.settings.custom_limits = vec![
            LimitValue {
                limit: CustomLimit::CpuLongTerm,
                value: 50,
            },
            LimitValue {
                limit: CustomLimit::GpuTempLimit,
                value: 80,
            },
        ];
        m
    }

    #[test]
    fn only_raised_limits_and_changed_curves_are_risky() {
        let mut m = custom_model();
        let long = CustomLimit::CpuLongTerm;
        assert_eq!(
            risky(&m, limit(long, 60)),
            Some(Step::Send(limit(long, 50)))
        );
        assert_eq!(risky(&m, limit(long, 40)), None, "lowered");
        assert_eq!(risky(&m, limit(long, 50)), None, "the same");
        // One still being written may be refused: what the service confirmed is set back.
        m.pending.push(limit(long, 70));
        assert_eq!(m.custom_limit(long), Some(70));
        assert_eq!(
            risky(&m, limit(long, 80)),
            Some(Step::Send(limit(long, 50)))
        );
        // Above the value shown but below the confirmed one: Undo would raise it, so not risky.
        m.pending = vec![limit(long, 40)];
        assert_eq!(risky(&m, limit(long, 45)), None);
        // Below the value shown but above the confirmed one: still a raise of what runs.
        m.pending = vec![limit(long, 90)];
        assert_eq!(
            risky(&m, limit(long, 60)),
            Some(Step::Send(limit(long, 50)))
        );
        // Not known before: nothing to set back.
        m.settings.custom_limits.clear();
        m.pending.clear();
        assert_eq!(m.custom_limit(long), None);
        assert_eq!(risky(&m, limit(long, 95)), None);

        let before = m.fan_curve().expect("the demo has a curve");
        let mut other = before;
        other.levels[0] = other.levels[0].wrapping_add(1);
        assert_eq!(
            risky(&m, Command::SetFanCurve(other)),
            Some(Step::Send(Command::SetFanCurve(before)))
        );
        assert_eq!(risky(&m, Command::SetFanCurve(before)), None);
        // A curve in flight is not the one to go back to.
        m.pending.push(Command::SetFanCurve(other));
        let mut third = other;
        third.levels[1] = third.levels[1].wrapping_add(1);
        assert_eq!(
            risky(&m, Command::SetFanCurve(third)),
            Some(Step::Send(Command::SetFanCurve(before)))
        );
        assert_eq!(risky(&m, Command::SetFanCurve(before)), None);
        m.pending.clear();
        m.settings.fan_curve = None;
        assert_eq!(risky(&m, Command::SetFanCurve(other)), None);
        // Everything else is not.
        assert_eq!(
            risky(&m, Command::SetThermalMode(ThermalMode::Performance)),
            None
        );
        let oc = GpuOverclock {
            enabled: true,
            core_mhz: 100,
            memory_mhz: 200,
        };
        assert_eq!(risky(&m, Command::SetGpuOverclock(oc)), None);
    }

    #[test]
    fn offers_only_what_was_applied() {
        let mut book = Book::default();
        let now = Instant::now();
        let long = CustomLimit::CpuLongTerm;
        // Never expected: no offer.
        assert_eq!(book.applied(limit(long, 60), now), None);
        // Refused by the service.
        book.expect(limit(long, 60), Step::Send(limit(long, 50)));
        book.forget(limit(long, 60));
        assert_eq!(book.applied(limit(long, 60), now), None);
        // The service went away.
        book.expect(limit(long, 60), Step::Send(limit(long, 50)));
        book.forget_all();
        assert_eq!(book.applied(limit(long, 60), now), None);
        // Applied.
        book.expect(limit(long, 60), Step::Send(limit(long, 50)));
        let Some(Update::Show(shown)) = book.applied(limit(long, 60), now) else {
            panic!("an offer");
        };
        assert_eq!((shown.kind, shown.count), (Kind::Limits, 1));
        assert_eq!(
            book.take(shown.id, now + Duration::from_secs(9)),
            Some(vec![Step::Send(limit(long, 50))])
        );
        // Once.
        assert_eq!(book.take(shown.id, now), None);
    }

    #[test]
    fn changes_of_one_kind_make_one_offer() {
        let mut book = Book::default();
        let t0 = Instant::now();
        let (long, temp) = (CustomLimit::CpuLongTerm, CustomLimit::GpuTempLimit);
        let first = book.offer(Step::Send(limit(long, 50)), t0);
        // The same slider again, a moment later: the value from before the first move stays.
        let t1 = t0 + Duration::from_secs(4);
        let again = book.offer(Step::Send(limit(long, 60)), t1);
        assert_eq!(again, first);
        // Another limit joins the offer, whose time starts again.
        let t2 = t1 + Duration::from_secs(8);
        let grown = book.offer(Step::Send(limit(temp, 80)), t2);
        assert_eq!((grown.id, grown.count), (first.id, 2));
        // A fan curve is an offer of its own.
        let curve = FanCurve {
            mode: 2,
            levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9],
        };
        let fans = book.offer(Step::Send(Command::SetFanCurve(curve)), t2);
        assert_ne!(fans.id, first.id);
        assert_eq!((fans.kind, fans.count), (Kind::FanCurve, 1));
        // The overclock keeps the choice from before the first change.
        let oc = book.offer(Step::Overclock(Choice::Off), t2);
        let oc2 = book.offer(Step::Overclock(Choice::InGames), t2);
        assert_eq!((oc2.id, oc2.count), (oc.id, 1));
        assert_eq!(oc.kind, Kind::Overclock);
        assert_eq!(
            book.take(oc.id, t2),
            Some(vec![Step::Overclock(Choice::Off)])
        );
        // 10 s after the last change (and the toast's last moment) it is too late.
        let late = t2 + UNDO_TIME + GRACE;
        assert_eq!(book.take(fans.id, late), None);
        assert_eq!(
            book.take(first.id, t2 + UNDO_TIME),
            Some(vec![
                Step::Send(limit(long, 50)),
                Step::Send(limit(temp, 80))
            ])
        );
        // After its time a change starts a new offer.
        let later = book.offer(Step::Send(limit(long, 70)), late);
        assert!(later.id > fans.id);
        let after = book.offer(Step::Send(limit(long, 80)), late + UNDO_TIME);
        assert_ne!(after.id, later.id);
    }

    /// Two raises in flight, the first refused and the second applied: Undo goes back to the value
    /// that ran before them, never to the refused one. The same for two curves.
    #[test]
    fn a_refused_value_in_between_is_never_set_back() {
        let mut m = custom_model();
        let mut book = Book::default();
        let now = Instant::now();
        let long = CustomLimit::CpuLongTerm;
        for value in [60, 70] {
            let step = risky(&m, limit(long, value)).expect("a raise");
            book.expect(limit(long, value), step);
            m.pending.push(limit(long, value));
        }
        book.forget(limit(long, 60));
        let Some(Update::Show(shown)) = book.applied(limit(long, 70), now) else {
            panic!("an offer");
        };
        assert_eq!(
            book.take(shown.id, now),
            Some(vec![Step::Send(limit(long, 50))])
        );

        let a = m.settings.fan_curve.expect("the demo's curve");
        let (mut b, mut c) = (a, a);
        b.levels[0] = b.levels[0].wrapping_add(1);
        c.levels[1] = c.levels[1].wrapping_add(1);
        for curve in [b, c] {
            let step = risky(&m, Command::SetFanCurve(curve)).expect("another curve");
            book.expect(Command::SetFanCurve(curve), step);
            m.pending.push(Command::SetFanCurve(curve));
        }
        book.forget(Command::SetFanCurve(b));
        let Some(Update::Show(shown)) = book.applied(Command::SetFanCurve(c), now) else {
            panic!("an offer");
        };
        assert_eq!(
            book.take(shown.id, now),
            Some(vec![Step::Send(Command::SetFanCurve(a))])
        );
    }

    /// A later change of a limit in an open offer that is not a raise (lowered, reset) is the last
    /// applied one: the offer no longer sets that limit back, and goes once it is empty.
    #[test]
    fn a_later_change_takes_its_limit_out_of_the_offer() {
        let mut book = Book::default();
        let t0 = Instant::now();
        let (long, peak) = (CustomLimit::CpuLongTerm, CustomLimit::CpuPeak);
        book.expect(limit(long, 90), Step::Send(limit(long, 50)));
        book.expect(limit(peak, 95), Step::Send(limit(peak, 60)));
        book.applied(limit(long, 90), t0);
        let Some(Update::Show(first)) = book.applied(limit(peak, 95), t0) else {
            panic!("an offer");
        };
        assert_eq!(first.count, 2);
        // The long-term limit lowered to 40: one left, and its time starts again.
        let t1 = t0 + Duration::from_secs(8);
        let Some(Update::Show(smaller)) = book.applied(limit(long, 40), t1) else {
            panic!("the offer, smaller");
        };
        assert_eq!((smaller.id, smaller.count), (first.id, 1));
        // A change of something no offer sets back, or of another kind, leaves it.
        assert_eq!(book.applied(limit(CustomLimit::GpuCtgp, 80), t1), None);
        let mode = Command::SetThermalMode(ThermalMode::Quiet);
        assert_eq!(book.applied(mode, t1), None);
        // The peak limit reset too: nothing left, the toast goes.
        assert_eq!(
            book.applied(limit(peak, 60), t1 + UNDO_TIME - Duration::from_secs(1)),
            Some(Update::Gone(first.id))
        );
        assert_eq!(book.take(first.id, t1), None);

        // Raise, then lower: Undo sends nothing for that limit.
        book.expect(limit(long, 90), Step::Send(limit(long, 40)));
        book.expect(limit(peak, 95), Step::Send(limit(peak, 60)));
        book.applied(limit(long, 90), t1);
        let Some(Update::Show(offer)) = book.applied(limit(peak, 95), t1) else {
            panic!("an offer");
        };
        book.applied(limit(long, 30), t1);
        assert_eq!(
            book.take(offer.id, t1),
            Some(vec![Step::Send(limit(peak, 60))])
        );
        // The curve from before, sent again: the curve's offer goes.
        let curve = FanCurve {
            mode: 2,
            levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9],
        };
        let mut steeper = curve;
        steeper.levels[9] = 10;
        book.expect(
            Command::SetFanCurve(steeper),
            Step::Send(Command::SetFanCurve(curve)),
        );
        let Some(Update::Show(fans)) = book.applied(Command::SetFanCurve(steeper), t1) else {
            panic!("an offer");
        };
        assert_eq!(
            book.applied(Command::SetFanCurve(curve), t1),
            Some(Update::Gone(fans.id))
        );
    }

    /// While its toast has the pointer or the focus, an offer lasts; afterwards it has its full time
    /// again. Ctrl+Z takes the newest one that lasts.
    #[test]
    fn a_held_offer_lasts() {
        let mut book = Book::default();
        let t0 = Instant::now();
        let long = CustomLimit::CpuLongTerm;
        let first = book.offer(Step::Send(limit(long, 50)), t0);
        let oc = book.offer(Step::Overclock(Choice::Off), t0);
        assert_eq!(book.newest(t0), Some(oc.id));
        book.hold(first.id, true, t0 + Duration::from_secs(5));
        let late = t0 + Duration::from_secs(60);
        assert_eq!(book.newest(late), Some(first.id), "only the held one lasts");
        // A change of its kind joins it, also after its first time.
        let grown = book.offer(Step::Send(limit(CustomLimit::CpuPeak, 60)), late);
        assert_eq!((grown.id, grown.count), (first.id, 2));
        // Let go: 10 s from then.
        book.hold(first.id, false, late);
        assert_eq!(book.newest(late + UNDO_TIME), None);
        assert!(book.take(first.id, late + UNDO_TIME).is_some());
        // An offer that is over is not held again.
        let old = book.offer(Step::Send(limit(long, 50)), t0);
        book.hold(old.id, true, t0 + UNDO_TIME);
        assert_eq!(book.newest(t0 + UNDO_TIME), None);
        assert_eq!(book.take(old.id, t0 + UNDO_TIME + GRACE), None);
    }
}
