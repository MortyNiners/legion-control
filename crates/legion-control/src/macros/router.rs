//! What happens to each key event of a grabbed keyboard (pure; the engine does the I/O).
//!
//! * Recording: every press is swallowed and recorded.
//! * A press of a numpad digit with NumLock on, macros active and a macro in that slot is
//!   swallowed and triggers the slot (ignored while another macro plays: one at a time).
//! * Everything else is forwarded to the virtual keyboard.
//! * A release always follows its press: forwarded if the press was forwarded (so no key ever
//!   stays down on the virtual keyboard, whatever changed in between), swallowed / recorded if
//!   the press was. Auto-repeat follows the same rule.
//!
//! Played-back events go to a second virtual device that the engine never reads, so they can't
//! trigger a macro again.

use std::collections::BTreeSet;

use super::model::digit_of;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// Macros may play now (mode, game running).
    pub active: bool,
    pub numlock: bool,
    pub recording: bool,
    pub playing: bool,
    /// Index = digit: the slot holds a playable macro.
    pub slots: [bool; 10],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Forward,
    Swallow,
    Record,
    Trigger(u8),
}

#[derive(Debug, Default)]
pub struct Router {
    /// Keys held down on the forwarding device.
    forwarded: BTreeSet<u16>,
    /// Keys whose press was swallowed (trigger or recorded) and are still held.
    swallowed: BTreeSet<u16>,
}

impl Router {
    pub fn route(&mut self, ctx: &Context, code: u16, value: i32) -> Route {
        match value {
            0 => {
                if self.forwarded.remove(&code) {
                    Route::Forward
                } else if self.swallowed.remove(&code) && ctx.recording {
                    Route::Record
                } else {
                    Route::Swallow
                }
            }
            1 => {
                if self.forwarded.contains(&code) {
                    // Pressed again on a second keyboard while held: keep it on the forward path.
                    return Route::Forward;
                }
                if ctx.recording {
                    self.swallowed.insert(code);
                    return Route::Record;
                }
                let slot = digit_of(code)
                    .filter(|&d| ctx.active && ctx.numlock && ctx.slots[usize::from(d)]);
                match slot {
                    Some(d) => {
                        self.swallowed.insert(code);
                        if ctx.playing {
                            Route::Swallow
                        } else {
                            Route::Trigger(d)
                        }
                    }
                    None => {
                        self.forwarded.insert(code);
                        Route::Forward
                    }
                }
            }
            _ => {
                if self.forwarded.contains(&code) {
                    Route::Forward
                } else {
                    Route::Swallow
                }
            }
        }
    }

    /// Keys still held on the forwarding device (released before the grab ends).
    pub fn held(&self) -> Vec<u16> {
        self.forwarded.iter().copied().collect()
    }

    /// Forget everything (after the forwarding device was released or rebuilt).
    pub fn reset(&mut self) {
        self.forwarded.clear();
        self.swallowed.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KP5: u16 = 76;
    const KP1: u16 = 79;
    const A: u16 = 30;

    fn ctx() -> Context {
        let mut slots = [false; 10];
        slots[5] = true;
        Context {
            active: true,
            numlock: true,
            recording: false,
            playing: false,
            slots,
        }
    }

    #[test]
    fn slot_press_triggers_and_is_swallowed_with_its_release() {
        let mut r = Router::default();
        assert_eq!(r.route(&ctx(), KP5, 1), Route::Trigger(5));
        assert_eq!(r.route(&ctx(), KP5, 2), Route::Swallow);
        assert_eq!(r.route(&ctx(), KP5, 0), Route::Swallow);
        assert!(r.held().is_empty());
    }

    #[test]
    fn empty_slots_numlock_off_and_inactive_forward() {
        let mut r = Router::default();
        assert_eq!(r.route(&ctx(), KP1, 1), Route::Forward);
        assert_eq!(r.route(&ctx(), KP1, 0), Route::Forward);
        let off = Context {
            numlock: false,
            ..ctx()
        };
        assert_eq!(r.route(&off, KP5, 1), Route::Forward);
        assert_eq!(r.route(&off, KP5, 0), Route::Forward);
        let inactive = Context {
            active: false,
            ..ctx()
        };
        assert_eq!(r.route(&inactive, KP5, 1), Route::Forward);
        assert_eq!(r.route(&inactive, KP5, 2), Route::Forward);
        assert_eq!(r.route(&inactive, KP5, 0), Route::Forward);
        assert!(r.held().is_empty());
    }

    #[test]
    fn one_macro_at_a_time() {
        let mut r = Router::default();
        let playing = Context {
            playing: true,
            ..ctx()
        };
        assert_eq!(r.route(&playing, KP5, 1), Route::Swallow);
        assert_eq!(r.route(&playing, KP5, 0), Route::Swallow);
    }

    #[test]
    fn a_forwarded_press_is_always_released_on_the_forward_path() {
        let mut r = Router::default();
        // NumLock off: KP5 goes through; NumLock turns on while it is held.
        let off = Context {
            numlock: false,
            ..ctx()
        };
        assert_eq!(r.route(&off, KP5, 1), Route::Forward);
        assert_eq!(r.held(), [KP5]);
        assert_eq!(r.route(&ctx(), KP5, 2), Route::Forward);
        assert_eq!(r.route(&ctx(), KP5, 0), Route::Forward);
        // Held before recording started: the release still goes out.
        assert_eq!(r.route(&ctx(), A, 1), Route::Forward);
        let rec = Context {
            recording: true,
            ..ctx()
        };
        assert_eq!(r.route(&rec, A, 0), Route::Forward);
        assert!(r.held().is_empty());
    }

    #[test]
    fn recording_swallows_everything_new() {
        let mut r = Router::default();
        let rec = Context {
            recording: true,
            ..ctx()
        };
        assert_eq!(r.route(&rec, A, 1), Route::Record);
        assert_eq!(r.route(&rec, A, 2), Route::Swallow);
        assert_eq!(r.route(&rec, KP5, 1), Route::Record);
        assert_eq!(r.route(&rec, KP5, 0), Route::Record);
        // Recording ended while A is held: its release is swallowed, not forwarded.
        assert_eq!(r.route(&ctx(), A, 0), Route::Swallow);
        assert!(r.held().is_empty());
    }

    #[test]
    fn unknown_releases_are_swallowed() {
        let mut r = Router::default();
        assert_eq!(r.route(&ctx(), A, 0), Route::Swallow);
    }
}
