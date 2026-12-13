//! What the Macros page shows, derived from the macro service's state (pure, tested without
//! GTK).

use std::time::Duration;

use super::strings;
use crate::{
    macros::{
        Recording, Status,
        model::{MAX_ACTIONS, MAX_REPEAT, MacroSet, Mode, RECORD_IDLE_TIMEOUT_MS, key_name},
    },
    widgets::common::BadgeTone,
};

/// Keypad order: 7 8 9 / 4 5 6 / 1 2 3 / 0 (full width).
pub const KEYPAD: [u8; 10] = [7, 8, 9, 4, 5, 6, 1, 2, 3, 0];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub text: &'static str,
    pub tone: BadgeTone,
    pub tip: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The udev rule for keyboard access is not installed (it is not by default).
    NotSetUp,
    /// The rule is installed, but this session has no access.
    NoAccess,
    NoKeyboard,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub digit: u8,
    pub label: String,
    /// "12 actions", or `None` for an empty slot.
    pub count: Option<String>,
    pub aria: String,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub n: usize,
    pub kind: &'static str,
    pub key: String,
    pub ms: String,
    pub aria: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Card {
    Idle {
        /// Why "Start recording" is off, if it is.
        blocked: Option<&'static str>,
    },
    Recording {
        clock: String,
        caption: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub badge: Badge,
    pub problem: Option<Problem>,
    pub mode: Mode,
    pub keys: Vec<Key>,
    pub title: String,
    pub can_delete: bool,
    pub card: Card,
    pub rows: Vec<Row>,
    /// Shown instead of the rows while there are none.
    pub empty: &'static str,
    /// Rows can be removed (a macro exists and no recording runs).
    pub removable: bool,
    /// Pauses and repeat can be changed (the key holds a macro).
    pub editable: bool,
    /// Keyboard access is set up: the page says what that allows and how to remove it.
    pub access_note: bool,
    pub keep_pauses: bool,
    pub repeat: u8,
    pub can_less: bool,
    pub can_more: bool,
}

pub struct Input<'a> {
    pub set: &'a MacroSet,
    pub status: &'a Status,
    pub recording: Option<&'a Recording>,
    /// The key whose last recording caught nothing.
    pub nothing_recorded: Option<u8>,
    pub game_running: bool,
    pub selected: u8,
    /// The udev rule for keyboard access is installed; `None` when not known (demo).
    pub rule_installed: Option<bool>,
}

impl Input<'_> {
    /// No access, and no rule that would give it.
    fn not_set_up(&self) -> bool {
        matches!(self.status, Status::NoAccess(_)) && self.rule_installed == Some(false)
    }
}

fn badge(i: &Input) -> Badge {
    let problem = |text, detail: &str| Badge {
        text,
        tone: BadgeTone::Negative,
        tip: Some(detail.to_owned()),
    };
    let neutral = |text| Badge {
        text,
        tone: BadgeTone::Neutral,
        tip: None,
    };
    let idle = i.set.mode == Mode::Off && i.recording.is_none();
    match i.status {
        // Not set up is no fault while nothing wants the keyboard.
        Status::NoAccess(_) if i.not_set_up() && idle => {
            return neutral(strings::BADGE_NOT_SET_UP());
        }
        Status::NoAccess(d) => return problem(strings::BADGE_NO_ACCESS(), d),
        Status::Failed(d) => return problem(strings::BADGE_STOPPED(), d),
        Status::NoKeyboard if i.set.mode != Mode::Off || i.recording.is_some() => {
            return problem(strings::BADGE_NO_KEYBOARD(), strings::NO_KEYBOARD_BODY());
        }
        _ => {}
    }
    match i.set.mode {
        Mode::Off if i.recording.is_none() => neutral(strings::BADGE_OFF()),
        Mode::Gaming if !i.game_running && i.recording.is_none() => {
            neutral(strings::BADGE_WAITING())
        }
        _ => Badge {
            text: strings::BADGE_RUNNING(),
            tone: BadgeTone::Positive,
            tip: None,
        },
    }
}

fn problem(i: &Input) -> Option<Problem> {
    match i.status {
        Status::NoAccess(_) if i.not_set_up() => Some(Problem::NotSetUp),
        Status::NoAccess(_) => Some(Problem::NoAccess),
        Status::Failed(_) => Some(Problem::Stopped),
        Status::NoKeyboard if i.set.mode != Mode::Off => Some(Problem::NoKeyboard),
        _ => None,
    }
}

pub fn derive(i: &Input) -> View {
    let recording = i.recording;
    // While recording, the editor shows the key being recorded.
    let selected = recording.map_or(i.selected, |r| r.digit);
    let keys = KEYPAD
        .iter()
        .map(|&d| {
            let n = i.set.action_count(d);
            Key {
                digit: d,
                label: strings::key_label(d),
                count: (n > 0).then(|| strings::actions_count(n)),
                aria: strings::key_aria(d, n),
                selected: d == selected,
            }
        })
        .collect();

    let slot = i.set.slot(selected).filter(|m| !m.actions.is_empty());
    let actions = match recording {
        Some(r) => r.actions.as_slice(),
        None => slot.map_or(&[][..], |m| m.actions.as_slice()),
    };
    let rows = actions
        .iter()
        .enumerate()
        .map(|(k, a)| Row {
            n: k + 1,
            kind: if a.down {
                strings::PRESS()
            } else {
                strings::RELEASE()
            },
            key: key_name(a.key),
            ms: a.delay_ms.to_string(),
            aria: strings::remove_aria(k + 1),
        })
        .collect();

    let card = match recording {
        Some(r) => Card::Recording {
            clock: strings::clock(r.elapsed().as_secs()),
            caption: strings::recording_caption(
                r.actions.len(),
                MAX_ACTIONS,
                Duration::from_millis(RECORD_IDLE_TIMEOUT_MS).as_secs(),
            ),
        },
        None => Card::Idle {
            blocked: match i.status {
                Status::NoAccess(_) if i.not_set_up() => Some(strings::SET_UP_FIRST()),
                Status::NoAccess(_) => Some(strings::CANT_RECORD()),
                Status::Failed(_) => Some(strings::NOT_RUNNING()),
                _ => None,
            },
        },
    };

    let editable = slot.is_some();
    let repeat = slot.map_or(1, |m| m.repeat);
    View {
        badge: badge(i),
        problem: problem(i),
        mode: i.set.mode,
        keys,
        title: strings::editor_title(selected),
        can_delete: editable,
        card,
        rows,
        empty: if recording.is_none() && i.nothing_recorded == Some(selected) {
            strings::NOTHING_RECORDED()
        } else {
            strings::NO_ACTIONS()
        },
        removable: editable && recording.is_none(),
        editable,
        access_note: i.rule_installed == Some(true),
        keep_pauses: slot.is_none_or(|m| m.keep_pauses),
        repeat,
        can_less: editable && repeat > 1,
        can_more: editable && repeat < MAX_REPEAT,
    }
}

/// The key shown first: a recording's, else the first key with a macro in keypad order, else
/// NUM 1.
pub fn initial_selection(set: &MacroSet, recording: Option<&Recording>) -> u8 {
    recording.map(|r| r.digit).unwrap_or_else(|| {
        KEYPAD
            .iter()
            .copied()
            .find(|&d| set.action_count(d) > 0)
            .unwrap_or(1)
    })
}

pub fn mode_index(mode: Mode) -> usize {
    Mode::ALL.iter().position(|&m| m == mode).unwrap_or(2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macros::model::{Action, Macro};

    fn set_with(digit: u8, n: usize, mode: Mode) -> MacroSet {
        let mut set = MacroSet {
            mode,
            ..MacroSet::default()
        };
        set.slots[usize::from(digit)] = Some(Macro {
            actions: (0..n)
                .map(|k| Action {
                    key: 29,
                    down: k % 2 == 0,
                    delay_ms: k as u32 * 10,
                })
                .collect(),
            keep_pauses: false,
            repeat: 3,
        });
        set
    }

    fn input<'a>(set: &'a MacroSet, status: &'a Status, selected: u8) -> Input<'a> {
        Input {
            set,
            status,
            recording: None,
            nothing_recorded: None,
            game_running: false,
            selected,
            rule_installed: Some(true),
        }
    }

    #[test]
    fn a_recording_without_keys_is_reported_on_its_key() {
        let (set, status) = (MacroSet::default(), Status::Idle);
        let after = |nothing_recorded, selected| {
            derive(&Input {
                nothing_recorded,
                ..input(&set, &status, selected)
            })
            .empty
        };
        assert_eq!(after(None, 5), strings::NO_ACTIONS());
        assert_eq!(after(Some(5), 5), strings::NOTHING_RECORDED());
        assert_eq!(after(Some(5), 4), strings::NO_ACTIONS());
    }

    #[test]
    fn keypad_order_and_counts() {
        let set = set_with(7, 12, Mode::On);
        let status = Status::Running(1);
        let v = derive(&input(&set, &status, 7));
        let digits: Vec<u8> = v.keys.iter().map(|k| k.digit).collect();
        assert_eq!(digits, KEYPAD);
        let seven = &v.keys[0];
        assert_eq!(seven.label, "NUM 7");
        assert_eq!(seven.count.as_deref(), Some("12 actions"));
        assert_eq!(seven.aria, "NUM 7, 12 actions");
        assert!(seven.selected);
        assert_eq!(v.keys[1].count, None);
        assert_eq!(v.keys[1].aria, "NUM 8, empty");
        assert_eq!(v.title, "Macro on NUM 7");
        assert_eq!(v.rows.len(), 12);
        assert_eq!(v.rows[0].kind, "Press");
        assert_eq!(v.rows[1].kind, "Release");
        assert_eq!(v.rows[0].key, "Ctrl");
        assert_eq!(v.rows[3].ms, "30");
        assert!(v.editable && v.removable && v.can_delete && v.can_less && v.can_more);
        assert!(!v.keep_pauses);
        assert_eq!(v.repeat, 3);
    }

    #[test]
    fn empty_slot_is_not_editable() {
        let set = MacroSet::default();
        let status = Status::Idle;
        let v = derive(&input(&set, &status, 4));
        assert!(v.rows.is_empty());
        assert!(!v.editable && !v.can_delete && !v.can_less && !v.can_more);
        assert!(v.keep_pauses);
        assert_eq!(v.repeat, 1);
        assert_eq!(v.card, Card::Idle { blocked: None });
    }

    #[test]
    fn recording_shows_progress_and_locks_the_rows() {
        let set = set_with(5, 2, Mode::Gaming);
        let status = Status::Running(2);
        let rec = Recording::fixed_for_tests(
            5,
            Duration::from_secs(6),
            vec![Action {
                key: 18,
                down: true,
                delay_ms: 0,
            }],
        );
        let v = derive(&Input {
            recording: Some(&rec),
            ..input(&set, &status, 1)
        });
        assert_eq!(v.title, "Macro on NUM 5");
        assert!(v.keys.iter().find(|k| k.digit == 5).unwrap().selected);
        assert_eq!(
            v.card,
            Card::Recording {
                clock: "00:06".into(),
                caption: "Recording · 1 of 20 actions · stops after 15 s without input".into()
            }
        );
        assert_eq!(v.rows.len(), 1);
        assert_eq!(v.rows[0].key, "E");
        // The key's existing macro keeps its options and can be deleted;
        // the rows being recorded can't be removed.
        assert!(v.editable && v.can_delete && !v.removable);
        assert_eq!(v.badge.text, strings::BADGE_RUNNING());
    }

    #[test]
    fn badges() {
        let off = MacroSet::default();
        let gaming = set_with(1, 2, Mode::Gaming);
        let on = set_with(1, 2, Mode::On);
        let idle = Status::Idle;
        assert_eq!(
            derive(&input(&off, &idle, 1)).badge.text,
            strings::BADGE_OFF()
        );
        assert_eq!(
            derive(&input(&gaming, &idle, 1)).badge.text,
            strings::BADGE_WAITING()
        );
        let playing = Input {
            game_running: true,
            ..input(&gaming, &idle, 1)
        };
        assert_eq!(derive(&playing).badge.tone, BadgeTone::Positive);
        assert_eq!(
            derive(&input(&on, &idle, 1)).badge.text,
            strings::BADGE_RUNNING()
        );

        let denied = Status::NoAccess("/dev/uinput".into());
        let v = derive(&input(&off, &denied, 1));
        assert_eq!(v.badge.tone, BadgeTone::Negative);
        assert_eq!(v.badge.tip.as_deref(), Some("/dev/uinput"));
        assert_eq!(v.problem, Some(Problem::NoAccess));
        assert_eq!(
            v.card,
            Card::Idle {
                blocked: Some(strings::CANT_RECORD())
            }
        );
        assert!(v.access_note);
        // No numpad only matters once macros are on.
        let none = Status::NoKeyboard;
        assert_eq!(derive(&input(&off, &none, 1)).problem, None);
        assert_eq!(
            derive(&input(&on, &none, 1)).problem,
            Some(Problem::NoKeyboard)
        );
    }

    /// The rule is not installed by default: the page explains it, neutral while macros are
    /// off, and says how to set it up.
    #[test]
    fn keyboard_access_not_set_up() {
        let off = MacroSet::default();
        let on = set_with(1, 2, Mode::On);
        let denied = Status::NoAccess("/dev/uinput: permission denied".into());
        let without = |set| Input {
            rule_installed: Some(false),
            ..input(set, &denied, 1)
        };
        let v = derive(&without(&off));
        assert_eq!(v.problem, Some(Problem::NotSetUp));
        assert_eq!(
            v.badge,
            Badge {
                text: strings::BADGE_NOT_SET_UP(),
                tone: BadgeTone::Neutral,
                tip: None
            }
        );
        assert_eq!(
            v.card,
            Card::Idle {
                blocked: Some(strings::SET_UP_FIRST())
            }
        );
        assert!(!v.access_note);
        // Macros turned on without it: they can't work, so the badge says so.
        let v = derive(&without(&on));
        assert_eq!(v.problem, Some(Problem::NotSetUp));
        assert_eq!(v.badge.text, strings::BADGE_NO_ACCESS());
        assert_eq!(v.badge.tone, BadgeTone::Negative);
        // With the rule, no access is this session's problem.
        assert_eq!(
            derive(&input(&off, &denied, 1)).problem,
            Some(Problem::NoAccess)
        );
        // Access without our rule (another rule, a group): nothing to say.
        let idle = Status::Idle;
        let v = derive(&Input {
            rule_installed: Some(false),
            ..input(&off, &idle, 1)
        });
        assert_eq!(v.problem, None);
        assert!(!v.access_note);
        // The demo knows nothing about it.
        let v = derive(&Input {
            rule_installed: None,
            ..input(&off, &denied, 1)
        });
        assert_eq!(v.problem, Some(Problem::NoAccess));
        assert!(!v.access_note);
    }

    #[test]
    fn repeat_limits() {
        let mut set = set_with(2, 2, Mode::On);
        set.slots[2].as_mut().unwrap().repeat = 1;
        let status = Status::Idle;
        let v = derive(&input(&set, &status, 2));
        assert!(!v.can_less && v.can_more);
        set.slots[2].as_mut().unwrap().repeat = MAX_REPEAT;
        let v = derive(&input(&set, &status, 2));
        assert!(v.can_less && !v.can_more);
    }

    #[test]
    fn first_selection() {
        let set = set_with(2, 2, Mode::On);
        assert_eq!(initial_selection(&set, None), 2);
        let mut both = set.clone();
        both.slots[8] = set.slots[2].clone();
        // NUM 8 comes before NUM 2 on the keypad.
        assert_eq!(initial_selection(&both, None), 8);
        assert_eq!(initial_selection(&MacroSet::default(), None), 1);
        assert_eq!(mode_index(Mode::On), 0);
        assert_eq!(mode_index(Mode::Off), 2);
    }

    #[test]
    fn clock_and_counts() {
        assert_eq!(strings::clock(6), "00:06");
        assert_eq!(strings::clock(75), "01:15");
        assert_eq!(strings::actions_count(1), "1 action");
        assert_eq!(strings::repeat_value(3), "3×");
    }
}
