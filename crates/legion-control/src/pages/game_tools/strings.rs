//! The texts of the Game tools page and the Add apps dialog.
//!
//! Translators: Game tools page

use crate::{
    i18n::{texts, tr, trn},
    strings as app,
};

// ---- page ----
texts! {
    /// Under the title of the page Game tools, on a laptop without a dedicated GPU (which has no GPU
    /// overclock).
    pub const SUB_NO_DGPU: &str = "What happens when a game starts";
}

// ---- Detected games ----
texts! {
    /// Heading.
    pub const DETECTED: &str = "Detected games";
    /// Steam, Lutris and Heroic are programs that start games.
    pub const DETECTED_SUB: &str = "From Steam, Lutris and Heroic, plus any you add";
    /// Button.
    pub const ADD_GAME: &str = "Add game";
    /// Badge: this game runs now. At most about 10 letters.
    pub const RUNNING: &str = "game" | "Running";
    /// Badge: the user added this game. At most about 10 letters.
    pub const MANUAL: &str = "game" | "Manual";
    /// Under the name of a game. At most about 24 letters.
    pub const ADDED_BY_YOU: &str = "game" | "Added by you";
    /// Under the name of a game. At most about 24 letters.
    pub const RUNNING_NOW: &str = "game" | "Running now";
    /// “Add game” is the button above.
    pub const NO_GAMES: &str = "No games found yet. Start one and add it with Add game.";
    /// Link at the end of a long list.
    pub const SHOW_LESS: &str = "Show fewer";
}

/// Link at the end of a list: how many games it does not show.
pub fn more(n: usize) -> String {
    trn!(n, "games" | "+ {n} more", "+ {n} more")
}

/// Button next to a game or an app (tooltip). {name} is its name.
pub fn remove_aria(name: &str) -> String {
    tr!("Remove {name}", name)
}

// ---- When a game starts ----
texts! {
    /// Heading above switches: what the app does then.
    pub const WHEN_STARTS: &str = "When a game starts";
    pub const WHEN_STARTS_SUB: &str =
        "Undone when it closes. Legion Control has to run in the background";
    /// “Performance” is a thermal mode.
    pub const ACT_PERFORMANCE: &str = "Switch to Performance";
    pub const ACT_PERFORMANCE_SUB: &str = "Goes back to the previous mode when the game closes";
    /// The key with the Windows logo, which Linux calls Super.
    pub const ACT_SUPER: &str = "Block the Super key";
    /// The overview of the GNOME desktop.
    pub const ACT_SUPER_SUB: &str = "Stops the overview opening mid-game";
    /// “Do Not Disturb” is a switch of the GNOME desktop: use its name in your language.
    pub const ACT_DND: &str = "Turn on Do Not Disturb";
    pub const ACT_DND_SUB: &str = "Silences notifications until the game closes";
    /// Recorded key sequences. Whether they play in games is under it.
    pub const MACROS: &str = "Macros";
    /// Under “Macros”.
    pub const MACROS_ON: &str = "macros" | "Always on";
    /// Under “Macros”.
    pub const MACROS_GAMING: &str = "macros" | "On while a game runs";
    /// Under “Macros”.
    pub const MACROS_OFF: &str = "macros" | "Off, also in games";
    /// Button. The dots say that a page opens.
    pub const MACROS_CHANGE: &str = "Change…";
    /// Tooltip of that button.
    pub const MACROS_CHANGE_TIP: &str = "Opens the Macros page";
}

// ---- GPU overclock ----
texts! {
    /// Heading: higher clock speeds for the dedicated GPU.
    pub const OC_TITLE: &str = "GPU overclock";
    /// “Quiet” is a thermal mode. The adapter that came with the laptop is meant.
    pub const OC_SUB: &str = "Needs the full-power adapter · not in Quiet";
    /// Name of the choice between “Off”, “Only in games” and “Always”, for screen readers.
    pub const OC_CHOICE: &str = "When to overclock the GPU";
    /// Choice. Up to about 14 letters keep the choices in one row.
    pub const OC_OFF: &str = "overclock" | "Off";
    /// Choice. Up to about 14 letters keep the choices in one row.
    pub const OC_IN_GAMES: &str = "overclock" | "Only in games";
    /// Choice. Up to about 14 letters keep the choices in one row.
    pub const OC_ALWAYS: &str = "overclock" | "Always";
    /// Under the choice “Off”. Offsets: by how much the clocks are raised.
    pub const OC_OFF_SUB: &str = "The offsets below are kept for when you turn it on";
    /// Under the choice “Only in games”.
    // The service keeps its switch, also over a restart; only the app turns it off after a game.
    pub const OC_IN_GAMES_SUB: &str = "On while a game runs, if the app runs too. After a crash in a \
         game it may stay on until you start the app";
    /// Under the choice “Always”.
    // The service is started by the app (or by the switch with the charger), not at boot.
    pub const OC_ALWAYS_SUB: &str = "Stays on with the app closed. After a restart, start the app once";
    /// Warning.
    pub const OC_RISK: &str = "At your own risk: it can freeze, crash or damage the laptop.";

    /// Slider: how much faster the GPU itself runs.
    pub const OC_CORE: &str = "GPU core offset";
    pub const OC_CORE_SUB: &str = "Raises the core clock by this much";
    /// Slider: how much faster the memory of the GPU runs.
    pub const OC_MEMORY: &str = "Video memory offset";
    // Measured on the 82RG: +200 gives 7101 MHz and +300 gives 7151 MHz, from 7001 MHz.
    pub const OC_MEMORY_SUB: &str = "Raises the memory clock by half of this";
    /// Button: back to the recommended values.
    pub const OC_RESET: &str = "Reset to presets";

    /// The overclock is in effect; “+100 MHz core · +200 MHz memory” is under it.
    pub const OC_APPLIED: &str = "overclock" | "Applied";
    /// The overclock is not in effect; the reason is under it.
    pub const OC_NOT_APPLIED: &str = "overclock" | "Not applied";
    /// Tooltip.
    pub const OC_STATUS_TIP: &str = "Legion Control doesn’t read offsets set by other tools: that \
         would wake the GPU";
    /// Why the overclock is not applied.
    pub const OC_WHY_OFF: &str = "Overclocking is off";
    /// Why the overclock is not applied.
    pub const OC_WHY_NO_GAME: &str = "Waiting for a game";
    /// Why the overclock is not applied.
    pub const OC_WHY_NOT_THIS_GAME: &str = "Wasn’t turned on for this game";
    /// The overclock is about to be applied.
    pub const OC_WHY_APPLYING: &str = "Applying…";
    /// Why the overclock is not applied. Offsets: by how much the clocks are raised.
    pub const OC_WHY_ZERO: &str = "Both offsets are 0";
    /// Why the overclock is not applied.
    pub const OC_WHY_BATTERY: &str = "On battery · needs the full-power adapter";
    /// Why the overclock is not applied.
    pub const OC_WHY_WEAK: &str = "Weaker charger · needs the full-power adapter";
    /// Why the overclock is not applied.
    pub const OC_WHY_ADAPTER: &str = "Needs the full-power adapter";
    /// Why the overclock is not applied. “Quiet” is a thermal mode.
    pub const OC_WHY_QUIET: &str = "Not in Quiet mode";
    /// Why the overclock is not applied.
    pub const OC_WHY_GPU_OFF: &str = "The discrete GPU is off";
    /// Why the overclock is not applied.
    pub const OC_WHY_GPU_ASLEEP: &str = "The GPU sleeps · applied when it wakes";
    /// Why the overclock is not applied.
    pub const OC_WHY_WAITING: &str = "Waiting for the system service";
    /// Instead of the sliders.
    pub const OC_NO_SERVICE: &str = "Needs the system service, which isn’t running.";
    /// Instead of the sliders.
    // The service runs but does not offer it, and gives no reason.
    pub const OC_NOT_OFFERED: &str = "Not available on this laptop: it needs the firmware’s \
         overclocking support and the NVIDIA driver.";
}

/// "+100 MHz", "0 MHz".
pub fn offset(mhz: u32) -> String {
    let value = app::mhz(mhz);
    if mhz == 0 { value } else { format!("+{value}") }
}

/// Middle caption under a slider, for its tick: the recommended value, such as "+100 MHz". At most about
/// 24 letters with it.
pub fn preset(mhz: u32) -> String {
    tr!("Preset {value}", value = offset(mhz))
}

/// Under “Applied”: "+100 MHz core · +200 MHz memory".
pub fn applied_offsets(core: u32, memory: u32) -> String {
    let (core, memory) = (offset(core), offset(memory));
    tr!("{core} core · {memory} memory", core, memory)
}

// ---- Close apps automatically ----
texts! {
    /// Heading above a list of apps.
    pub const CLOSE_APPS: &str = "Close apps automatically";
    pub const CLOSE_APPS_SUB: &str = "Frees memory, CPU and bandwidth when a game starts";
    /// Tooltip: the apps in the list.
    pub const CLOSE_APPS_REOPEN: &str = "They open again when the game closes.";
    /// Button: to add apps or games to a list.
    pub const ADD: &str = "Add";
    pub const NO_CLOSE_APPS: &str = "No apps yet. Add the ones that should quit while you play.";
}

// ---- dialog to add apps or games ----
texts! {
    /// Title.
    pub const DIALOG_CLOSE_TITLE: &str = "Add apps";
    pub const DIALOG_CLOSE_SUB: &str = "Apps running now. Pick the ones to close when a game starts.";
    /// Title.
    pub const DIALOG_GAMES_TITLE: &str = "Add games";
    pub const DIALOG_GAMES_SUB: &str = "Apps running now. Pick the ones that are games.";
    /// In the empty search field.
    pub const SEARCH: &str = "Search running apps";
    /// Name of the list, for screen readers.
    pub const RUNNING_APPS: &str = "Running apps";
    pub const LOADING: &str = "Looking for running apps…";
    pub const NO_APPS: &str = "No other apps are running.";
    /// The search found nothing.
    pub const NO_MATCH: &str = "No running app matches.";
    /// Button.
    pub const CANCEL: &str = "Cancel";
}

/// How many apps or games are picked. In a narrow window, more than about 16 letters go above the
/// buttons.
pub fn selected(n: usize, games: bool) -> String {
    if games {
        // Translators: In the dialog “Add games”.
        trn!(n, "games" | "{n} selected", "{n} selected")
    } else {
        // Translators: In the dialog “Add apps”.
        trn!(n, "apps" | "{n} selected", "{n} selected")
    }
}

/// Button: adds what is picked.
pub fn add_button(n: usize, games: bool) -> String {
    match (n, games) {
        (0, _) => ADD().into(),
        (n, false) => trn!(n, "Add {n} app", "Add {n} apps"),
        (n, true) => trn!(n, "Add {n} game", "Add {n} games"),
    }
}

/// Under the name of an app, how much memory it uses: "612 MB memory", "1.1 GB memory".
pub fn memory(bytes: u64) -> String {
    let mb = bytes as f64 / f64::from(1 << 20);
    let size = if mb >= 1024.0 {
        app::gigabytes(mb / 1024.0, 1)
    } else {
        app::megabytes(mb)
    };
    tr!("{size} memory", size)
}
