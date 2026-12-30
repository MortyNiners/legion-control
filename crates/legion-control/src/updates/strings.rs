//! The texts of the new versions: the question whether to look for them, the notice of one, its
//! dialog, and "What's new" after an update.
//!
//! Translators: New versions of the app

use crate::{
    i18n::{texts, tr},
    strings::APP_NAME,
};

// ---- the question ----
texts! {
    /// Title of a small dialog shown once, at a start.
    pub const ASK_TITLE: &str = "Check for new versions?";
    /// Button of that dialog: yes.
    pub const ASK_YES: &str = "new versions" | "Check";
    /// Button of that dialog: no.
    pub const ASK_NO: &str = "new versions" | "Don’t check";
}

/// The text of that dialog. GitHub is the site where the app is published; {app} is the name of
/// this app. “Settings” is a page of the app.
pub fn ask_body() -> String {
    tr!(
        "{app} can ask GitHub at most once a day for the list of its versions. Nothing about your \
         laptop is sent, and you can change this in Settings.",
        app = APP_NAME
    )
}

// ---- Settings ----
texts! {
    /// Switch on the Settings page.
    pub const SWITCH: &str = "Check for new versions";
    /// Under that switch. GitHub is the site where the app is published.
    pub const SWITCH_SUB: &str =
        "Asks GitHub for the list of versions at most once a day. Nothing about your laptop is sent";
}

// ---- a new version ----

/// Above the pages, in the title of its dialog and of a desktop notification. {app} is the name of
/// this app, {version} a version such as “0.2.0-beta.4”.
pub fn available(version: &str) -> String {
    tr!("{app} {version} is available", app = APP_NAME, version)
}

/// Body of the desktop notification. {app} is the name of this app.
pub fn notification_body() -> String {
    tr!(
        "Open {app} to see what is new and how to update.",
        app = APP_NAME
    )
}

texts! {
    /// Button next to the notice of a new version: opens its dialog.
    pub const DETAILS: &str = "new version" | "Details";
    /// Tooltip of the button that hides the notice of a new version until the next start.
    pub const HIDE: &str = "new version" | "Hide";
    /// Heading in the dialog of a new version, above what its publisher wrote about it.
    pub const NOTES: &str = "Release notes";
    /// In place of the release notes, where there are none.
    pub const NO_NOTES: &str = "This version has no release notes.";
    /// Heading in the dialog of a new version.
    pub const HOW: &str = "How to update";
    /// Installed from the app’s package source for Ubuntu (a PPA), which the system’s updates
    /// include. A command follows; it is not run by the app.
    pub const HOW_PPA: &str = "Install it with your system’s updates, or in a terminal:";
    /// Installed from a .deb file (the package format of Debian and Ubuntu). “Open the release
    /// page” is a button.
    pub const HOW_DEB: &str = "Download the new .deb file from the release page and install it \
         as you did the first time.";
    /// Installed another way, for example on Arch Linux or from the source code. “Open the release
    /// page” is a button.
    pub const HOW_OTHER: &str = "See the release page for how to update.";
    /// Button: copies the command above.
    pub const COPY: &str = "Copy";
    /// On that button for a moment after a click.
    pub const COPIED: &str = "Copied";
    /// Button: opens the page of the new version on GitHub in the browser.
    pub const OPEN_PAGE: &str = "Open the release page";
}

/// Under how to update, for every way of installing: the app keeps running with the old version.
/// {app} is the name of this app.
pub fn restart() -> String {
    tr!(
        "Then quit {app} with Ctrl+Q and start it again: the old version runs until you do.",
        app = APP_NAME
    )
}

// ---- what's new ----

/// Title of a dialog shown once after an update. {app} is the name of this app, {version} a
/// version such as “0.2.0-beta.4”.
pub fn whats_new_title(version: &str) -> String {
    tr!("What’s new in {app} {version}", app = APP_NAME, version)
}

texts! {
    /// A line of “What’s new” for version 0.2.0-beta.4. “Test my laptop” is a button of the
    /// System page; the firmware is the laptop’s own software, under the system.
    pub const NEW_TEST: &str = "“Test my laptop” on the System page checks other Legion and LOQ \
         models: it reads the firmware’s code and changes nothing. Its result can be sent to help \
         support more models.";
    /// A line of “What’s new” for version 0.2.0-beta.4.
    pub const NEW_FANS: &str = "Experimental fan speeds on some 2023 and newer models, shown only \
         if you turn them on after the test.";
    /// A line of “What’s new” for version 0.2.0-beta.4.
    pub const NEW_VERSIONS: &str = "Notices of new versions, only if you allow them.";
    /// A line of “What’s new” for version 0.2.0-beta.5. The sensors module is a separate driver of
    /// this app; Legion and LOQ are laptop names.
    pub const NEW_SENSORS: &str = "A separate sensors module shows fan speeds on more Legion and \
         LOQ models. It only reads, and it is off until you turn it on.";
    /// A line of “What’s new” for version 0.2.0-beta.5. “Test my laptop” is a button of the System
    /// page.
    pub const NEW_SENSORS_TEST: &str = "“Test my laptop” says whether that module knows your \
         laptop’s firmware, and its result helps add new BIOS versions.";
    /// A line of “What’s new” for version 0.2.0-beta.5.
    pub const NEW_SENSORS_TESTED: &str = "Nothing changes on the models the project tested.";
    /// A line of “What’s new” for version 0.2.0-beta.6. Conservation and Rapid charge are charging
    /// modes of the Battery page, where only one can be chosen.
    pub const NEW_CHARGING: &str = "The charging modes no longer become unavailable when the \
         laptop has Conservation and Rapid charge on at the same time. Legion Control turns Rapid \
         charge off then, unless you chose it.";
    /// A line of “What’s new” for version 0.2.0-beta.6. The full-power adapter is the laptop’s own
    /// charger.
    pub const NEW_CHARGING_KEPT: &str = "Your charging mode is also kept when you unplug the \
         charger, start the laptop on battery or hibernate. Where Rapid charge needs the \
         full-power adapter, it waits for it.";
    /// A line of “What’s new” for version 0.2.0-beta.6. GNOME’s power mode is a setting of the
    /// desktop; the thermal modes are Quiet, Balanced and Performance.
    pub const NEW_POWER_MODE: &str = "GNOME’s power mode no longer stays behind when the thermal \
         mode changes. Before, Quiet could leave the processor set for performance.";
}

/// The highlights of `version`, in the order shown; none for a version without any.
pub fn highlights(version: &str) -> Vec<&'static str> {
    match version {
        "0.2.0-beta.4" => vec![NEW_TEST(), NEW_FANS(), NEW_VERSIONS()],
        "0.2.0-beta.5" => vec![NEW_SENSORS(), NEW_SENSORS_TEST(), NEW_SENSORS_TESTED()],
        "0.2.0-beta.6" => vec![NEW_CHARGING(), NEW_CHARGING_KEPT(), NEW_POWER_MODE()],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three to five highlights a version.
    #[test]
    fn a_version_has_a_few_highlights() {
        for version in ["0.2.0-beta.4", "0.2.0-beta.5", "0.2.0-beta.6"] {
            let found = highlights(version);
            assert!((3..=5).contains(&found.len()), "{found:?}");
        }
        assert!(highlights("0.1.0").is_empty());
    }
}
