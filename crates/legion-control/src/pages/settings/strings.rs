//! The texts of the Settings page.
//!
//! Translators: Settings page

use crate::i18n::{all_languages, marked, texts, tr, trn};

// ---- Appearance ----
texts! {
    /// Heading.
    pub const APPEARANCE: &str = "Appearance";
    /// Light or dark.
    pub const THEME: &str = "Theme";
    pub const THEME_SUB: &str = "Follow the system, or always use the light or dark look";
    /// The same as the desktop. Up to about 12 letters keep the choices in one row.
    pub const THEME_SYSTEM: &str = "theme" | "System";
    /// Up to about 12 letters keep the choices in one row.
    pub const THEME_LIGHT: &str = "theme" | "Light";
    /// Up to about 12 letters keep the choices in one row.
    pub const THEME_DARK: &str = "theme" | "Dark";
    pub const LANGUAGE: &str = "Language";
    pub const LANGUAGE_SUB: &str = "For the window, the menu in the top bar and notifications";
    /// First choice in the list of languages: the same language as the desktop.
    pub const LANGUAGE_SYSTEM: &str = "language" | "System default";
}

// ---- Start-up and notifications ----
texts! {
    /// Heading.
    pub const STARTUP: &str = "Start-up and notifications";
    /// The top bar is the desktop’s, with the clock.
    pub const TRAY: &str = "Show icon in the top bar";
    pub const TRAY_ON_SUB: &str =
        "Mode, temperatures and quick switching. Closing the window keeps the app running there";
    pub const TRAY_OFF_SUB: &str = "Closing the window quits the app, unless macros or game actions are on: then it keeps running for them without an icon. Start Legion Control again to see it; Ctrl+Q quits";
    pub const START_AT_LOGIN: &str = "Start at login";
    // Caption while the entry opens the window: the top-bar icon or "Start hidden" is off.
    pub const START_AT_LOGIN_SUB: &str = "Opens the Legion Control window when you log in";
    // Caption while the entry starts with the icon only: the icon and "Start hidden" are on.
    pub const START_AT_LOGIN_BACKGROUND_SUB: &str =
        "Starts Legion Control in the background when you log in, with its icon in the top bar";
    pub const NOTIFY: &str = "Notify when the thermal mode changes";
    /// Fn+Q: keys that switch the thermal mode.
    pub const NOTIFY_SUB: &str =
        "While the window is in the background, for example after Fn+Q or a change by another app";
    /// Switch under “Start at login”, while the icon in the top bar is shown. The top bar is the
    /// desktop’s, with the clock.
    pub const START_HIDDEN: &str = "Start hidden in the top bar";
    /// Under that switch. Game actions: what the app does when a game starts (Game tools page).
    pub const START_HIDDEN_SUB: &str = "At login only the icon appears, not the window. \
         Notifications and game actions work without it";
    /// Switch. The NVIDIA GPU is the dedicated one, which can sleep.
    pub const NOTIFY_GPU_AWAKE: &str = "Notify when the NVIDIA GPU stays awake on battery";
    /// Under that switch. “Hybrid” is the name of a GPU mode: it stays.
    pub const NOTIFY_GPU_AWAKE_SUB: &str = "In Hybrid, after 2 minutes, with the programs that use \
         it. At most once until you plug in again";
    /// Switch. The charging mode: Normal, Conservation or Rapid charge, as chosen in the app.
    pub const NOTIFY_CHARGING: &str = "Notify when the charging mode is set back";
    /// Under that switch. BIOS setup: the firmware’s own settings before the system starts.
    pub const NOTIFY_CHARGING_SUB: &str = "After a start, when the firmware or BIOS setup had \
         changed the mode you chose. If it can’t be set back, you are always told";
    /// How often the sensors are read; the choices are “1 second” to “5 seconds”.
    pub const REFRESH: &str = "Sensor refresh";
    pub const REFRESH_SUB: &str = "How often live temperatures, fan speeds and loads update";
}

/// A choice of “Sensor refresh”. Up to about 14 letters keep the choices in one row.
pub fn seconds(n: u64) -> String {
    trn!(n, "{n} second", "{n} seconds")
}

/// A setting could not be written to its file. {error} comes from the system.
pub fn could_not_save(error: &str) -> String {
    tr!("Couldn’t save: {error}", error)
}

// ---- System service ----
/// The name of the program.
pub const SERVICE_ROW: &str = "legion-controld";

texts! {
    /// Heading. The part of the app that runs in the background with administrator rights.
    pub const SERVICE: &str = "System service";
    pub const SERVICE_SUB: &str =
        "Changes settings for the app with your permission; runs as a system service";
    /// Button.
    pub const SERVICE_START: &str = "Start service";
    pub const SERVICE_STARTING: &str = "Starting…";
    /// Badge. “Read-only”: they can be seen, but not changed.
    pub const SERVICE_NOT_RUNNING: &str = "Not running · settings are read-only";
    pub const SERVICE_CONNECTING: &str = "Connecting…";
}

/// Badge: the system service runs.
pub fn service_running(version: Option<&str>) -> String {
    match version {
        Some(version) => tr!("Running · version {version}", version),
        None => tr!("system service" | "Running").to_owned(),
    }
}

// ---- About ----
pub const LICENCE_VALUE: &str = "GPL-3.0-or-later";

texts! {
    /// Heading: about the app.
    pub const ABOUT: &str = "About";
    pub const UNOFFICIAL: &str = "Unofficial, not affiliated with Lenovo";
    /// A legal notice: translate it closely.
    pub const UNOFFICIAL_BODY: &str = "Not endorsed or sponsored by Lenovo. “Lenovo” and “Legion” are trademarks of Lenovo, used here only to say which laptops this app works with. No Lenovo code, text or assets are included.";
    pub const LICENCE: &str = "Licence";
    /// “GPL-2.0-only” is the name of a licence: it stays.
    pub const LICENCE_DETAIL: &str = "Kernel module: GPL-2.0-only";
    pub const SOURCE: &str = "Source code";
    /// Button.
    pub const SOURCE_OPEN: &str = "Open on GitHub";
    /// Where the app stores its settings: the path follows.
    pub const SETTINGS_FILE: &str = "Settings file";
}

/// Under the app’s name. The version says itself whether it is a test version (“0.2.0-beta.1”).
pub fn version_line(version: &str) -> String {
    tr!("Version {version}", version)
}

// ---- entry in the desktop’s list of start-up programs ----

/// The app in one line, in the desktop's list of programs that start at login.
// The `Comment` lines of a desktop entry: the desktop picks the one of its language.
pub fn autostart_comments() -> String {
    let text =
        marked!("Unofficial control app for Lenovo Legion laptops, not affiliated with Lenovo");
    let english = format!("Comment={text}\n");
    let others = all_languages(text).map(|(tag, text)| format!("Comment[{tag}]={text}\n"));
    others.fold(english, |lines, line| lines + &line)
}
