//! Macro data (docs/DESIGN.md §6): ten numpad slots, the recorded actions,
//! the on / gaming / off mode, the JSON file format and key names. Pure: no I/O besides the
//! explicit `load` / `save` helpers.
//!
//! Translators: Macros page

use std::{
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::i18n::tr;

/// At most 20 actions per macro.
pub const MAX_ACTIONS: usize = 20;
pub const MAX_REPEAT: u8 = 10;
/// Pause before every step when the recorded pauses are ignored.
pub const FIXED_DELAY_MS: u32 = 50;
/// Recording stops after this long without a key event.
pub const RECORD_IDLE_TIMEOUT_MS: u64 = 15_000;
/// Longest pause kept between two recorded actions (the idle timeout bounds it anyway).
pub const MAX_DELAY_MS: u32 = RECORD_IDLE_TIMEOUT_MS as u32;

/// evdev codes of the numpad digits; index = digit (`KEY_KP0` … `KEY_KP9`).
pub const KP_CODES: [u16; 10] = [82, 79, 80, 81, 75, 76, 77, 71, 72, 73];

/// Key codes the playback device can send: the keyboard ranges of `linux/input-event-codes.h`
/// without the mouse / joystick button ranges (`BTN_*`), so the virtual device stays a keyboard.
pub fn playable(code: u16) -> bool {
    (1..=0xff).contains(&code) || (0x160..=0x2bf).contains(&code)
}

/// The numpad digit of a key code (`KEY_KP5` → 5).
pub fn digit_of(code: u16) -> Option<u8> {
    KP_CODES.iter().position(|&c| c == code).map(|d| d as u8)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    On,
    /// Only while a game runs (game detection of `crate::games`).
    Gaming,
    #[default]
    #[serde(other)]
    Off,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::On, Mode::Gaming, Mode::Off];
}

/// One recorded key event; `delay_ms` is the pause after the previous action (0 for the first).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub key: u16,
    pub down: bool,
    pub delay_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Macro {
    pub actions: Vec<Action>,
    /// Play the recorded pauses; otherwise wait [`FIXED_DELAY_MS`] before every step.
    pub keep_pauses: bool,
    /// How many times the whole sequence runs, 1..=[`MAX_REPEAT`].
    pub repeat: u8,
}

impl Default for Macro {
    fn default() -> Self {
        Self {
            actions: Vec::new(),
            keep_pauses: true,
            repeat: 1,
        }
    }
}

impl Macro {
    /// Drops what the engine must never play and clamps the settings.
    pub fn sanitized(mut self) -> Self {
        self.actions.retain(|a| playable(a.key));
        self.actions.truncate(MAX_ACTIONS);
        for a in &mut self.actions {
            a.delay_ms = a.delay_ms.min(MAX_DELAY_MS);
        }
        if let Some(first) = self.actions.first_mut() {
            first.delay_ms = 0;
        }
        self.repeat = self.repeat.clamp(1, MAX_REPEAT);
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacroSet {
    pub mode: Mode,
    /// Index = numpad digit.
    pub slots: [Option<Macro>; 10],
}

impl MacroSet {
    /// Slots that hold at least one action.
    pub fn assigned(&self) -> usize {
        self.slots.iter().filter(|s| playable_slot(s)).count()
    }

    pub fn action_count(&self, digit: u8) -> usize {
        self.slot(digit).map_or(0, |m| m.actions.len())
    }

    pub fn slot(&self, digit: u8) -> Option<&Macro> {
        self.slots.get(usize::from(digit)).and_then(Option::as_ref)
    }

    /// The macros the engine may play (empty slots as `None`).
    pub fn playable(&self) -> [Option<Macro>; 10] {
        std::array::from_fn(|d| self.slots[d].clone().filter(|m| !m.actions.is_empty()))
    }
}

fn playable_slot(s: &Option<Macro>) -> bool {
    s.as_ref().is_some_and(|m| !m.actions.is_empty())
}

// ---- file format ----------------------------------------------------------------------------

const FILE_VERSION: u32 = 1;
pub const FILE_NAME: &str = "macros.json";

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(default)]
    mode: Mode,
    #[serde(default)]
    macros: Vec<SlotEntry>,
}

#[derive(Serialize, Deserialize)]
struct SlotEntry {
    digit: u8,
    #[serde(default = "yes")]
    keep_pauses: bool,
    #[serde(default = "one")]
    repeat: u8,
    #[serde(default)]
    actions: Vec<Action>,
}

fn yes() -> bool {
    true
}

fn one() -> u8 {
    1
}

pub fn to_json(set: &MacroSet) -> String {
    let file = File {
        version: FILE_VERSION,
        mode: set.mode,
        macros: set
            .slots
            .iter()
            .enumerate()
            .filter_map(|(d, m)| {
                let m = m.as_ref()?;
                Some(SlotEntry {
                    digit: d as u8,
                    keep_pauses: m.keep_pauses,
                    repeat: m.repeat,
                    actions: m.actions.clone(),
                })
            })
            .collect(),
    };
    serde_json::to_string_pretty(&file).unwrap_or_default()
}

/// Parses the file; anything unreadable gives the defaults (macros off, no slots).
pub fn from_json(text: &str) -> MacroSet {
    let Ok(file) = serde_json::from_str::<File>(text) else {
        return MacroSet::default();
    };
    if file.version != FILE_VERSION {
        return MacroSet::default();
    }
    let mut set = MacroSet {
        mode: file.mode,
        ..MacroSet::default()
    };
    for e in file.macros {
        if let Some(slot) = set.slots.get_mut(usize::from(e.digit)) {
            *slot = Some(
                Macro {
                    actions: e.actions,
                    keep_pauses: e.keep_pauses,
                    repeat: e.repeat,
                }
                .sanitized(),
            );
        }
    }
    set
}

/// `$XDG_CONFIG_HOME/legion-control/macros.json`.
pub fn default_path() -> PathBuf {
    gtk::glib::user_config_dir()
        .join("legion-control")
        .join(FILE_NAME)
}

pub fn load(path: &Path) -> MacroSet {
    std::fs::read_to_string(path)
        .map(|t| from_json(&t))
        .unwrap_or_default()
}

/// Writes atomically (temporary file + rename) so a crash never leaves half a file.
pub fn save(path: &Path, set: &MacroSet) -> io::Result<()> {
    crate::games::model::write_atomic(path, &to_json(set))
}

// ---- key names ------------------------------------------------------------------------------

/// Name of a key, in the list of what a macro does. Use what keyboards in your language have printed on
/// it, which is often the English name. At most about 16 letters.
// For an evdev key code.
pub fn key_name(code: u16) -> String {
    const LETTERS: &[(u16, &str)] = &[
        (16, "Q"),
        (17, "W"),
        (18, "E"),
        (19, "R"),
        (20, "T"),
        (21, "Y"),
        (22, "U"),
        (23, "I"),
        (24, "O"),
        (25, "P"),
        (30, "A"),
        (31, "S"),
        (32, "D"),
        (33, "F"),
        (34, "G"),
        (35, "H"),
        (36, "J"),
        (37, "K"),
        (38, "L"),
        (44, "Z"),
        (45, "X"),
        (46, "C"),
        (47, "V"),
        (48, "B"),
        (49, "N"),
        (50, "M"),
    ];
    if let Some((_, name)) = LETTERS.iter().find(|(c, _)| *c == code) {
        return (*name).into();
    }
    if (2..=11).contains(&code) {
        return ((code - 1) % 10).to_string();
    }
    if (59..=68).contains(&code) {
        return format!("F{}", code - 58);
    }
    if (183..=194).contains(&code) {
        return format!("F{}", code - 170);
    }
    let sign = match code {
        55 => Some("*".to_owned()),
        74 => Some("-".to_owned()),
        78 => Some("+".to_owned()),
        83 => Some(".".to_owned()),
        98 => Some("/".to_owned()),
        _ => digit_of(code).map(|d| d.to_string()),
    };
    if let Some(sign) = sign {
        // Translators: The key of the numpad with this number or sign on it.
        return tr!("Num {sign}", sign);
    }
    let name = match code {
        1 => tr!("key" | "Esc"),
        12 => "-",
        13 => "=",
        14 => tr!("key" | "Backspace"),
        15 => tr!("key" | "Tab"),
        26 => "[",
        27 => "]",
        28 => tr!("key" | "Enter"),
        29 => tr!("key" | "Ctrl"),
        39 => ";",
        40 => "'",
        41 => "`",
        42 => tr!("key" | "Shift"),
        43 => "\\",
        51 => ",",
        52 => ".",
        53 => "/",
        54 => tr!("key" | "Right Shift"),
        56 => tr!("key" | "Alt"),
        // Translators: The space bar.
        57 => tr!("key" | "Space"),
        58 => tr!("key" | "Caps Lock"),
        69 => tr!("key" | "Num Lock"),
        70 => tr!("key" | "Scroll Lock"),
        86 => "<",
        87 => "F11",
        88 => "F12",
        // Translators: On the numpad.
        96 => tr!("key" | "Num Enter"),
        97 => tr!("key" | "Right Ctrl"),
        99 => tr!("key" | "Print Screen"),
        100 => tr!("key" | "AltGr"),
        102 => tr!("key" | "Home"),
        // Translators: Arrow key.
        103 => tr!("key" | "Up"),
        104 => tr!("key" | "Page Up"),
        // Translators: Arrow key.
        105 => tr!("key" | "Left"),
        // Translators: Arrow key.
        106 => tr!("key" | "Right"),
        107 => tr!("key" | "End"),
        // Translators: Arrow key.
        108 => tr!("key" | "Down"),
        109 => tr!("key" | "Page Down"),
        110 => tr!("key" | "Insert"),
        111 => tr!("key" | "Delete"),
        // Translators: Turns the sound off.
        113 => tr!("key" | "Mute"),
        114 => tr!("key" | "Volume Down"),
        115 => tr!("key" | "Volume Up"),
        119 => tr!("key" | "Pause"),
        // Translators: The key with the Windows logo.
        125 => tr!("key" | "Super"),
        126 => tr!("key" | "Right Super"),
        // Translators: The key that opens the menu of the right mouse button.
        127 => tr!("key" | "Menu"),
        163 => tr!("key" | "Next Track"),
        164 => tr!("key" | "Play/Pause"),
        165 => tr!("key" | "Previous Track"),
        // Translators: A key without a name, by its number.
        _ => return tr!("Key {code}", code),
    };
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(key: u16, down: bool, delay_ms: u32) -> Action {
        Action {
            key,
            down,
            delay_ms,
        }
    }

    #[test]
    fn digits_map_to_keypad_codes() {
        assert_eq!(digit_of(82), Some(0));
        assert_eq!(digit_of(79), Some(1));
        assert_eq!(digit_of(73), Some(9));
        assert_eq!(digit_of(2), None);
        for d in 0..10u8 {
            assert_eq!(digit_of(KP_CODES[usize::from(d)]), Some(d));
        }
    }

    #[test]
    fn key_names_match_the_design() {
        assert_eq!(key_name(29), "Ctrl");
        assert_eq!(key_name(42), "Shift");
        assert_eq!(key_name(18), "E");
        assert_eq!(key_name(28), "Enter");
        assert_eq!(key_name(2), "1");
        assert_eq!(key_name(11), "0");
        assert_eq!(key_name(59), "F1");
        assert_eq!(key_name(88), "F12");
        assert_eq!(key_name(183), "F13");
        assert_eq!(key_name(76), "Num 5");
        assert_eq!(key_name(600), "Key 600");
    }

    #[test]
    fn json_round_trip() {
        let mut set = MacroSet {
            mode: Mode::Gaming,
            ..MacroSet::default()
        };
        set.slots[5] = Some(Macro {
            actions: vec![act(29, true, 0), act(29, false, 42)],
            keep_pauses: false,
            repeat: 3,
        });
        let text = to_json(&set);
        assert_eq!(from_json(&text), set);
        assert_eq!(set.assigned(), 1);
        assert_eq!(set.action_count(5), 2);
        assert_eq!(set.action_count(4), 0);
    }

    #[test]
    fn corrupt_or_foreign_files_give_defaults() {
        assert_eq!(from_json("not json"), MacroSet::default());
        assert_eq!(
            from_json(r#"{"version":2,"mode":"on","macros":[]}"#),
            MacroSet::default()
        );
        assert_eq!(from_json(r#"{"version":1,"mode":"later"}"#).mode, Mode::Off);
    }

    #[test]
    fn loading_sanitizes_slots() {
        let mut actions: Vec<String> = (0..30)
            .map(|i| {
                format!(
                    r#"{{"key":30,"down":{},"delay_ms":{}}}"#,
                    i % 2 == 0,
                    99_999
                )
            })
            .collect();
        // A mouse button and a code past KEY_MAX are dropped.
        actions.push(r#"{"key":272,"down":true,"delay_ms":0}"#.into());
        actions.insert(0, r#"{"key":1000,"down":true,"delay_ms":0}"#.into());
        let text = format!(
            r#"{{"version":1,"mode":"on","macros":[
                {{"digit":3,"repeat":99,"actions":[{}]}},
                {{"digit":12,"actions":[]}}]}}"#,
            actions.join(",")
        );
        let set = from_json(&text);
        assert_eq!(set.mode, Mode::On);
        let m = set.slot(3).unwrap();
        assert_eq!(m.actions.len(), MAX_ACTIONS);
        assert_eq!(m.repeat, MAX_REPEAT);
        assert!(m.keep_pauses);
        assert_eq!(m.actions[0].delay_ms, 0);
        assert!(m.actions.iter().all(|a| a.key == 30));
        assert!(m.actions[1..].iter().all(|a| a.delay_ms == MAX_DELAY_MS));
    }

    #[test]
    fn empty_slots_are_not_playable() {
        let mut set = MacroSet::default();
        set.slots[1] = Some(Macro::default());
        set.slots[2] = Some(Macro {
            actions: vec![act(30, true, 0)],
            ..Macro::default()
        });
        let p = set.playable();
        assert!(p[1].is_none());
        assert!(p[2].is_some());
        assert_eq!(set.assigned(), 1);
    }

    #[test]
    fn playable_excludes_button_ranges() {
        assert!(playable(1));
        assert!(playable(0xff));
        assert!(!playable(0));
        assert!(!playable(0x110)); // BTN_LEFT
        assert!(!playable(0x2c0)); // BTN_TRIGGER_HAPPY
        assert!(playable(0x160));
    }
}
