//! The texts of the Battery & power page. Shared words (mode names, badges) come from
//! `crate::strings`.
//!
//! Translators: Battery & power page

use legion_control_core::BatteryMode;

use crate::{
    data::RapidChargeLock,
    i18n::{self, texts, tr, trn},
    strings as app,
};

// ---- battery panel ----
texts! {
    /// Heading.
    pub const BATTERY: &str = "Battery";
    /// Above a percentage: how much of its first capacity the battery still has.
    pub const HEALTH: &str = "battery" | "Health";
    /// Above their number. A cycle is one full charge.
    pub const CHARGE_CYCLES: &str = "Charge cycles";
    /// Above “Plugged in” or “On battery”: the charger of the laptop.
    pub const ADAPTER: &str = "Adapter";

    /// Badge: the battery charges in the charging mode Rapid charge. At most about 18 letters.
    pub const BADGE_RAPID_CHARGING: &str = "Rapid charging";

    // The conservation limit is not reported by the firmware and was not measured, so the texts
    // say "below full".
    /// Next to the charge level.
    pub const ETA_HOLDING_DISCHARGING: &str =
        "Plugged in · holding below full, discharging slowly to it";
    /// Next to the charge level.
    pub const ETA_HOLDING: &str = "Plugged in · holding below full";
    /// Next to the charge level.
    pub const ETA_CHARGING_TO_LIMIT: &str = "Plugged in · charging up to its limit below full";
    /// Next to the charge level.
    pub const ETA_CHARGING: &str = "Plugged in · charging";
    /// Next to the charge level.
    pub const ETA_ALMOST_FULL: &str = "Plugged in · almost full";
    /// Next to the charge level.
    pub const ETA_FULL: &str = "Plugged in · fully charged";
    /// Next to the charge level.
    pub const ETA_NOT_CHARGING: &str = "Plugged in · not charging right now";
    /// Next to the charge level.
    pub const ETA_UNKNOWN: &str = "Charge state can’t be read";

    /// Under the battery’s health.
    pub const CAPACITY_NOT_REPORTED: &str = "Capacity not reported";
    /// Under the number of charge cycles.
    pub const VOLTAGE_NOT_REPORTED: &str = "Voltage not reported";

    // The adapter is described by its class (the 82RG's firmware: full-power or limited, `GZ 47`),
    // never in watts.
    /// Under “Adapter”: a charger is connected.
    pub const ADAPTER_CONNECTED: &str = "Connected · type unknown";
    /// Under “Adapter”. The one that came with the laptop is meant.
    pub const ADAPTER_FULL: &str = "Connected · full-power adapter";
    /// Under “Adapter”.
    pub const ADAPTER_LIMITED: &str = "Connected · weaker charger, such as USB-C";
    /// Under “Adapter”.
    pub const ADAPTER_NOT_CONNECTED: &str = "Not connected";
    /// Under “Adapter”: whether a charger is connected is not known.
    pub const ADAPTER_UNKNOWN: &str = "Connection state can’t be read";
    /// Tooltip. Legion Control is the name of the app.
    pub const ADAPTER_CONNECTED_TOOLTIP: &str = "Whether this is the full-power adapter comes from \
         the firmware through the Legion Control kernel module, which doesn’t report it right now.";
    /// Tooltip. “Custom” is a thermal mode.
    pub const ADAPTER_LIMITED_TOOLTIP: &str = "The firmware doesn’t see the laptop’s full-power \
         adapter. Custom mode and GPU overclocking need it.";
    /// Tooltip of “Health”.
    pub const HEALTH_TOOLTIP: &str = "How much energy the battery holds when full, compared with \
         when it was new. Batteries lose capacity with age and charge cycles.";
}

// ---- charging mode ----
texts! {
    /// Under the heading “Charging mode”. “Conservation” and “Rapid charge” are two of the modes.
    pub const CHARGING_MODE_BODY: &str = "Pick one. Conservation and rapid charge can’t run together, \
         so choosing one turns the other off.";
    /// Under the charging modes. BIOS setup is the laptop's settings screen, before the system
    /// starts. Legion Control is the name of the app.
    pub const CHARGING_MODE_KEPT: &str = "If something else, such as BIOS setup, changes the mode \
         while the laptop is off, Legion Control sets your choice back at the next start.";
    /// On the charging mode Rapid charge, which is chosen and does not run on battery or with a
    /// weaker charger.
    pub const RAPID_NEEDS_ADAPTER: &str = "Needs the full-power adapter";
    /// On the charging mode Rapid charge: it can’t be chosen, because the laptop was started without
    /// its charger.
    // ideapad-laptop looks for rapid charge once, when it is loaded.
    pub const RAPID_AFTER_RESTART: &str =
        "Available after a restart with the full-power adapter connected";
    /// Button next to the text that GNOME’s “Preserve Battery Health” is on: turns it off (GNOME
    /// then has “Maximize Charge”).
    pub const CHARGE_LIMIT_OFF: &str = "Turn it off";
    /// Title of a message after that button. “Preserve Battery Health” is the name of one of two
    /// choices in GNOME Settings › Power › Battery Charging (the other is “Maximize Charge”): use the
    /// name it has in your language's GNOME.
    pub const CHARGE_LIMIT_OFF_FAILED: &str = "Couldn’t turn off “Preserve Battery Health”";
}

/// Under the charging modes while GNOME’s “Preserve Battery Health” is on and {mode} is chosen:
/// Normal or Rapid charge. “Preserve Battery Health” is the name of one of two choices in GNOME
/// Settings › Power › Battery Charging (the other is “Maximize Charge”): use the name it has in your
/// language's GNOME. Conservation is a charging mode. A button “Turn it off” follows.
pub fn charge_limit_takes_back(mode: BatteryMode) -> String {
    tr!(
        "GNOME’s “Preserve Battery Health” is on: it sets Conservation again at the next start. \
         Turn it off to keep {mode}.",
        mode = mode_title(mode)
    )
}

/// Title of a charging mode.
pub fn mode_title(mode: BatteryMode) -> &'static str {
    match mode {
        // Translators: The charging mode that is “Rapid” elsewhere. At most about 22 letters.
        BatteryMode::Rapid => tr!("Rapid charge"),
        _ => app::battery_mode_name(mode),
    }
}

/// Under the title of a charging mode: what it does.
pub fn mode_description(mode: BatteryMode) -> &'static str {
    match mode {
        BatteryMode::Normal => tr!("Charges to 100 % at the usual speed."),
        BatteryMode::Conservation => tr!(
            "Stops charging below full to make the battery last longer. Best if you stay plugged in."
        ),
        // Translators: “Wear” of the battery.
        BatteryMode::Rapid => {
            tr!("Charges faster when you need to leave soon. Slightly more wear.")
        }
    }
}

/// What keeps Rapid charge from being picked or from starting.
pub fn rapid_charge_lock(lock: RapidChargeLock) -> &'static str {
    match lock {
        RapidChargeLock::AfterRestart => RAPID_AFTER_RESTART(),
        RapidChargeLock::Adapter => RAPID_NEEDS_ADAPTER(),
    }
}

/// The same where it does not stand on the card of Rapid charge.
pub fn rapid_charge_lock_line(lock: RapidChargeLock) -> String {
    let title = mode_title(BatteryMode::Rapid);
    format!("{title} · {}", rapid_charge_lock(lock))
}

/// Warning on one charging mode while another is on that it excludes.
pub fn turns_off(selected: BatteryMode) -> Option<&'static str> {
    match selected {
        BatteryMode::Normal => None,
        BatteryMode::Conservation => Some(tr!("Choosing this turns Conservation off")),
        BatteryMode::Rapid => Some(tr!("Choosing this turns Rapid charge off")),
    }
}

// ---- more options ----
texts! {
    /// Heading.
    pub const MORE_OPTIONS: &str = "More options";
    /// Switch: a USB port gives power while the laptop is off.
    pub const USB_ALWAYS_ON: &str = "USB always on";
    pub const USB_ALWAYS_ON_SUB: &str = "Charge phones and accessories while the laptop sleeps or is \
         off. On battery it depends on a firmware setting this app can’t change.";
    /// The lid: the part of the laptop with the screen.
    pub const LID_POWER_ON: &str = "Power on when the lid opens";
    /// “More Settings”, “Configuration” and “Flip to Boot” are menus of BIOS setup, which is in
    /// English: they stay.
    // As the user guide for the 82RG gives them.
    pub const LID_POWER_ON_SUB: &str = "Starts the laptop as soon as you open it. Change it in BIOS \
         setup: press F2 while the laptop starts, then More Settings, Configuration, Flip to Boot.";
    /// The power mode of the desktop, such as Balanced or Power Saver.
    pub const POWER_PROFILE: &str = "System power profile";
}

// ---- battery panel ----

/// Next to the charge level. {time} is "1 h 10 min".
pub fn eta_full_in(minutes: u32) -> String {
    tr!(
        "Plugged in · full in about {time}",
        time = app::duration(minutes)
    )
}

/// Next to the charge level. The charger is weaker than what the laptop uses. {time} is "1 h 10 min".
pub fn eta_plugged_discharging(minutes: Option<u32>) -> String {
    match minutes {
        Some(m) => tr!(
            "Plugged in · discharging, about {time} left",
            time = app::duration(m)
        ),
        None => tr!("Plugged in · discharging").to_owned(),
    }
}

/// Next to the charge level. {time} is "3 h 10 min".
pub fn eta_on_battery(minutes: Option<u32>) -> String {
    match minutes {
        Some(m) => tr!("On battery · about {time} left", time = app::duration(m)),
        None => app::ON_BATTERY().to_owned(),
    }
}

// Watt-hours: one decimal, none for whole numbers ("71.6", "80").
fn wh(v: f64) -> String {
    let whole = (v - v.round()).abs() < 0.05;
    i18n::decimal(v, usize::from(!whole))
}

/// Under the battery’s health: how much energy it holds now, and how much when it was new, in watt-hours.
pub fn capacity(full_wh: Option<f64>, design_wh: Option<f64>) -> String {
    match (full_wh, design_wh) {
        (Some(full), Some(design)) => tr!(
            "{full} of {design}\u{a0}Wh design capacity",
            full = i18n::decimal(full, 1),
            design = wh(design)
        ),
        (None, Some(design)) => tr!("{design}\u{a0}Wh design capacity", design = wh(design)),
        (Some(full), None) => tr!(
            "Holds {full}\u{a0}Wh when full",
            full = i18n::decimal(full, 1)
        ),
        (None, None) => CAPACITY_NOT_REPORTED().to_owned(),
    }
}

/// Under the number of charge cycles.
pub fn voltage(v: Option<f64>) -> String {
    match v {
        Some(v) => tr!("Voltage {value}\u{a0}V", value = i18n::decimal(v, 1)),
        None => VOLTAGE_NOT_REPORTED().to_owned(),
    }
}

/// Under the time to full: how fast the battery takes in energy now. {power} is "22.3 W".
pub fn charging_at(watts: f64) -> String {
    tr!("Charging at {power}", power = app::watts(watts, 1))
}

/// Under the time left: how long the laptop has run on battery since the charger was unplugged, the
/// time it slept included.
pub fn on_battery_for(minutes: u32) -> String {
    match minutes {
        // Translators: Unplugged less than a minute ago.
        0 => tr!("On battery for less than a minute").to_owned(),
        // Translators: {time} is “1 h 10 min”.
        m => tr!("On battery for {time}", time = app::duration(m)),
    }
}

texts! {
    /// Tooltip of “On battery for 1 h 10 min”. Asleep: in suspend, with the lid closed.
    // CLOCK_BOOTTIME, counted from the unplugging the app saw.
    pub const ON_BATTERY_FOR_TIP: &str = "Since the charger was unplugged, time asleep included";
}

/// Under “Adapter”. {power} is what the laptop uses: "41.0 W".
pub fn adapter_drawing(watts: f64) -> String {
    tr!(
        "Not connected · drawing {power}",
        power = app::watts(watts, 1)
    )
}

/// The charge level, for screen readers.
pub fn battery_level_a11y(p: u32) -> String {
    trn!(p, "Battery at {n} percent", "Battery at {n} percent")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_the_design() {
        assert_eq!(
            capacity(Some(71.6), Some(80.0)),
            "71.6 of 80\u{a0}Wh design capacity"
        );
        assert_eq!(
            capacity(Some(69.89), Some(80.0)),
            "69.9 of 80\u{a0}Wh design capacity"
        );
        assert_eq!(capacity(None, Some(57.5)), "57.5\u{a0}Wh design capacity");
        assert_eq!(eta_full_in(25), "Plugged in · full in about 25 min");
        assert_eq!(
            eta_on_battery(Some(130)),
            "On battery · about 2 h 10 min left"
        );
        assert_eq!(
            turns_off(BatteryMode::Conservation),
            Some("Choosing this turns Conservation off")
        );
        assert_eq!(
            turns_off(BatteryMode::Rapid),
            Some("Choosing this turns Rapid charge off")
        );
        assert_eq!(voltage(Some(17.389)), "Voltage 17.4\u{a0}V");
    }
}
