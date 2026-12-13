//! The texts of the Macros page. The names of the keys are in
//! [`crate::macros::model`].
//!
//! Translators: Macros page

use crate::{
    i18n::{texts, tr, trn, verbatim},
    macros::Install,
};

// ---- state of the macros ----
texts! {
    /// Badge. The input service is the part of the app that records and plays macros.
    pub const BADGE_RUNNING: &str = "Input service running";
    /// Badge.
    pub const BADGE_OFF: &str = "Macros off";
    /// Badge: macros play only then.
    pub const BADGE_WAITING: &str = "Waiting for a game";
    /// Badge: the app may not read the keyboard.
    pub const BADGE_NO_ACCESS: &str = "No keyboard access";
    /// Badge while macros are off: the access they need is not set up yet. At most about 20
    /// letters.
    pub const BADGE_NOT_SET_UP: &str = "Not set up";
    /// Badge. Numpad: the block of number keys on the right of a keyboard.
    pub const BADGE_NO_KEYBOARD: &str = "No numpad found";
    /// Badge. The input service is the part of the app that records and plays macros.
    pub const BADGE_STOPPED: &str = "Input service stopped";

    pub const NO_ACCESS_TITLE: &str = "Macros can’t reach the keyboard";
    /// The access is set up, but this login does not have it. Only the user at the laptop's own
    /// screen gets it, not a remote or a second login.
    pub const NO_ACCESS_BODY: &str = "Keyboard access is set up, but this session doesn’t have it. \
         Log out and back in at the laptop’s own screen.";
    pub const NO_KEYBOARD_TITLE: &str = "No keyboard with a numpad was found";
    pub const NO_KEYBOARD_BODY: &str =
        "Macros play from the numpad keys. Connect a keyboard that has one.";
    pub const STOPPED_TITLE: &str = "The input service stopped";
    pub const STOPPED_BODY: &str = "Your keyboard works as usual. Macros try again in a few seconds.";
}

// ---- keyboard access ----
// Macros need a udev rule that lets the app read the keyboards. It is not installed by default,
// because every other program of the user can then read the keyboards too.
texts! {
    /// Title of a notice on the Macros page.
    pub const SET_UP_TITLE: &str = "Macros need access to your keyboards";
    /// “udev rule” is a term of Linux. The command follows below this text. Shown where Legion
    /// Control was installed from its source code.
    pub const SET_UP_BODY: &str = "To record and play macros, Legion Control reads your keyboards and \
         types through a virtual keyboard. The udev rule that allows this is not installed by default, \
         because it also lets every other program you run read what you type. To set it up, run this \
         in the folder of Legion Control’s source code, then log out and back in:";
    /// “udev rule” is a term of Linux. The command follows below this text. Shown where Legion
    /// Control was installed as a package (from a .deb file).
    pub const SET_UP_BODY_PACKAGE: &str = "To record and play macros, Legion Control reads your \
         keyboards and types through a virtual keyboard. The udev rule that allows this is not \
         installed by default, because it also lets every other program you run read what you type. \
         To set it up, run this in a terminal, then log out and back in:";
    /// Button next to the command: copies it.
    pub const COPY: &str = "Copy";
    /// On the button for a moment after a click.
    pub const COPIED: &str = "Copied";
    /// Tooltip: why recording can’t start.
    pub const SET_UP_FIRST: &str = "Set up keyboard access first";
}

/// Under the command that sets up keyboard access. {command} is a command; it stays as it is.
pub fn undo_note(command: &str) -> String {
    tr!(
        "To remove it again, run {command} and restart the laptop.",
        command
    )
}

/// Above the command that sets up keyboard access, for how Legion Control was installed.
pub fn set_up_body(install: Install) -> &'static str {
    match install {
        Install::Package => SET_UP_BODY_PACKAGE(),
        Install::Source => SET_UP_BODY(),
    }
}

/// At the bottom of the Macros page while keyboard access is set up. {command} is a command; it
/// stays as it is.
pub fn access_note(install: Install) -> String {
    let command = install.undo_command();
    match install {
        Install::Source => tr!(
            "Keyboard access for macros is set up, so other programs you run can read what you \
             type, too. To remove it, run {command} in the folder of Legion Control’s source code \
             and restart the laptop.",
            command
        ),
        Install::Package => tr!(
            "Keyboard access for macros is set up, so other programs you run can read what you \
             type, too. To remove it, run {command} and restart the laptop.",
            command
        ),
    }
}

// ---- when macros play ----
texts! {
    /// In front of the choices “On”, “Only while a game runs” and “Off”.
    pub const MODE_LABEL: &str = "Macros are";
    pub const MODE_SUB: &str = "Off keeps the numpad typing numbers as usual";
    /// Choice after “Macros are”.
    pub const MODE_ON: &str = "macros" | "On";
    /// Choice after “Macros are”.
    pub const MODE_GAMING: &str = "Only while a game runs";
    /// Choice after “Macros are”.
    pub const MODE_OFF: &str = "macros" | "Off";
    /// Tooltip. NumLock is a key: use the name that keyboards in your language have on it.
    pub const NUMLOCK_NOTE: &str = "Macros play while NumLock is on.";
}

// ---- keys of the numpad ----
texts! {
    /// Heading above a picture of the numpad.
    pub const PICK_A_KEY: &str = "Pick a key";
    /// Name of that picture, for screen readers.
    pub const KEYPAD_LABEL: &str = "Numpad keys";
    /// NumLock is a key: use the name that keyboards in your language have on it.
    pub const KEYPAD_NOTE: &str = "Keys with a macro show how many actions they hold. Macros play while \
         NumLock is on.";
}

/// Name of a key of the numpad. At most about 6 letters with the number.
pub fn key_label(digit: u8) -> String {
    tr!("NUM {digit}", digit)
}

/// On a key: how much its macro does. An action is a key that is pressed or released. At most about 12
/// letters.
pub fn actions_count(n: usize) -> String {
    trn!(n, "{n} action", "{n} actions")
}

/// A key of the numpad, for screen readers: "NUM 7, 12 actions".
pub fn key_aria(digit: u8, n: usize) -> String {
    let key = key_label(digit);
    if n == 0 {
        tr!("{key}, empty", key)
    } else {
        tr!("{key}, {actions}", key, actions = actions_count(n))
    }
}

// ---- the macro of a key ----

/// Heading: the macro that this key plays. {key} is "NUM 7".
pub fn editor_title(digit: u8) -> String {
    tr!("Macro on {key}", key = key_label(digit))
}

/// Question before a macro is deleted. {key} is "NUM 7".
pub fn delete_heading(digit: u8) -> String {
    tr!("Delete the macro on {key}?", key = key_label(digit))
}

/// Under “Delete the macro on NUM 7?”.
pub fn delete_body(n: usize) -> String {
    trn!(
        n,
        "Its {n} action is removed and the key types its number again.",
        "Its {n} actions are removed and the key types its number again."
    )
}

texts! {
    /// Button. The dots say that a question comes first.
    pub const DELETE: &str = "Delete macro…";
    /// Button.
    pub const CANCEL: &str = "Cancel";
    /// Button that answers “Delete the macro on NUM 7?”.
    pub const DELETE_CONFIRM: &str = "Delete";

    pub const READY: &str = "Ready to record";
    pub const READY_SUB: &str = "Press keys after you start. Up to 20 actions.";
    /// Button.
    pub const START_RECORDING: &str = "Start recording";
    /// Button.
    pub const STOP_RECORDING: &str = "Stop recording";

    /// Column of a table: the key and whether it is pressed or released. At most about 16 letters.
    pub const COL_ACTION: &str = "Key action";
    /// Column of a table: the time before the action, in milliseconds. At most about 14 letters.
    pub const COL_INTERVAL: &str = "Interval (ms)";
    /// The key goes down. At most about 10 letters.
    pub const PRESS: &str = "key" | "Press";
    /// The key goes up. At most about 10 letters.
    pub const RELEASE: &str = "key" | "Release";
    pub const NO_ACTIONS: &str = "No actions yet. Start recording and press the keys of your macro.";
    pub const NOTHING_RECORDED: &str = "The recording ended without any key press, so nothing was saved. \
         Start it again and press the keys of your macro.";

    /// For screen readers: the choice between “Keep pauses” and “Ignore pauses”.
    pub const PAUSES_LABEL: &str = "Pauses";
    /// Choice: the macro plays as slowly as it was recorded.
    pub const KEEP_PAUSES: &str = "Keep pauses";
    /// Choice: the macro plays as fast as it can.
    pub const IGNORE_PAUSES: &str = "Ignore pauses";
    /// In front of how many times the macro plays: “3×”.
    pub const REPEAT: &str = "Repeat";
    /// Button − (tooltip).
    pub const FEWER: &str = "Fewer repeats";
    /// Button + (tooltip).
    pub const MORE: &str = "More repeats";

    /// Tooltip: why recording can’t start.
    pub const CANT_RECORD: &str = "Macros can’t reach the keyboard";
    /// Tooltip: why recording can’t start.
    pub const NOT_RUNNING: &str = "The input service is not running";
}

/// While a macro is recorded: "Recording · 8 of 20 actions · stops after 15 s without input".
pub fn recording_caption(n: usize, max: usize, timeout_s: u64) -> String {
    trn!(
        max,
        "Recording · {recorded} of {n} action · stops after {seconds} s without input",
        "Recording · {recorded} of {n} actions · stops after {seconds} s without input",
        recorded = n,
        seconds = timeout_s
    )
}

/// `00:06`
pub fn clock(secs: u64) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// The column with the number of the action.
pub const COL_NUMBER: &str = "#";

/// Button next to an action (tooltip). {number} is its place in the macro.
pub fn remove_aria(number: usize) -> String {
    tr!("Remove action {number}", number)
}

pub fn repeat_value(n: u8) -> String {
    format!(verbatim!("{}×"), n)
}
