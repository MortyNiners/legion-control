//! The texts of the tray menu and the notifications. Words the rest of the app already uses (mode
//! names, "Thermal mode", "Plugged in", the product name) come from [`crate::strings`].
//!
//! Translators: Tray

use legion_control_core::{BatteryMode, ThermalMode};

use crate::{
    data::Command,
    i18n::{texts, tr, trn},
    pages::battery,
    strings::{self as app, APP_NAME, NO_VALUE},
};

// ---- menu of the icon in the top bar ----
texts! {
    /// Ends the app.
    pub const QUIT: &str = "Quit";
}

/// Shows the window.
pub fn open_app() -> String {
    tr!("Open {app}", app = APP_NAME)
}

/// First line of the menu: product name and power source ("Legion Control · Plugged in · 87 %").
pub fn header(ac_online: Option<bool>, percent: Option<u32>) -> String {
    let source = match ac_online {
        Some(true) => app::PLUGGED_IN(),
        Some(false) => app::ON_BATTERY(),
        None => return APP_NAME.to_owned(),
    };
    match percent {
        Some(p) => format!("{APP_NAME} · {source} · {}", app::percent(p.into())),
        None => format!("{APP_NAME} · {source}"),
    }
}

/// A thermal mode that can't be chosen now: "Custom · needs the full-power adapter". The adapter that
/// came with the laptop is meant.
// The firmware enters Custom only on that one.
pub fn mode_item(mode: ThermalMode, needs_adapter: bool) -> String {
    let mode = app::mode_name(mode);
    if needs_adapter {
        tr!("{mode} · needs the full-power adapter", mode)
    } else {
        mode.to_owned()
    }
}

fn celsius_or_dash(v: Option<f64>) -> String {
    v.map(app::celsius).unwrap_or_else(|| NO_VALUE.to_owned())
}

/// "CPU 54 °C · GPU 61 °C": the temperatures.
// The GPU reads "—" while the dGPU sleeps (no reading then).
pub fn temperatures(cpu: Option<f64>, gpu: Option<f64>) -> String {
    let (cpu, gpu) = (celsius_or_dash(cpu), celsius_or_dash(gpu));
    tr!("CPU {cpu} · GPU {gpu}", cpu, gpu)
}

/// "Fans 2 950 · 3 100 RPM": the speed of the CPU fan and of the GPU fan in revolutions per minute.
// The EC already reports 100 rpm steps.
pub fn fans(rpm: Option<[u32; 2]>) -> String {
    match rpm {
        Some([cpu, gpu]) => tr!(
            "Fans {cpu} · {gpu} RPM",
            cpu = app::thousands(cpu.into()),
            gpu = app::thousands(gpu.into())
        ),
        None => format!("{} {NO_VALUE}", app::FANS()),
    }
}

/// "GPU mode · Hybrid"; `state`: what Hybrid-Auto is doing ("GPU mode · Hybrid-Auto · GPU asleep").
pub fn gpu_mode(mode: Option<&str>, state: Option<&str>) -> String {
    let line = format!("{} · {}", app::GPU_MODE(), mode.unwrap_or(NO_VALUE));
    match state {
        Some(state) => format!("{line} · {state}"),
        None => line,
    }
}

/// Tooltip of the tray icon (KDE shows it; the GNOME extension does not).
pub fn tooltip(mode: Option<ThermalMode>, cpu: Option<f64>, gpu: Option<f64>) -> String {
    let temps = temperatures(cpu, gpu);
    match mode {
        Some(m) => format!("{} · {temps}", app::mode_badge(m)),
        None => temps,
    }
}

// ---- notifications ----

/// Title of the mode-change notification ("Performance mode").
pub fn mode_changed_title(mode: ThermalMode) -> &'static str {
    app::mode_badge(mode)
}

/// Body of the mode-change notification: what the mode does.
pub fn mode_changed_body(mode: ThermalMode) -> &'static str {
    app::mode_hint(mode)
}

/// Title of the notification when a mode picked in the tray menu was not applied.
pub fn change_failed_title(mode: ThermalMode) -> &'static str {
    app::could_not_change(Command::SetThermalMode(mode))
}

/// Under “Couldn’t change thermal mode”.
pub fn change_failed_body(current: Option<ThermalMode>) -> String {
    let app = APP_NAME;
    match current {
        Some(ThermalMode::Quiet) => tr!("Still in Quiet mode · open {app} for details", app),
        Some(ThermalMode::Balanced) => tr!("Still in Balanced mode · open {app} for details", app),
        Some(ThermalMode::Performance) => {
            tr!("Still in Performance mode · open {app} for details", app)
        }
        Some(ThermalMode::Custom) => tr!("Still in Custom mode · open {app} for details", app),
        None => tr!("Open {app} for details", app),
    }
}

// Hybrid-Auto on battery.
texts! {
    /// Title, when the laptop runs on battery.
    pub const GPU_IN_USE_TITLE: &str = "NVIDIA GPU still in use";
    /// Title. “Hybrid-Auto” is the name of a GPU mode: it stays.
    pub const AUTO_NOT_WORKING_TITLE: &str = "Hybrid-Auto isn’t working";
    /// “Locked”: new programs can't use it.
    pub const AUTO_NOT_WORKING_BODY: &str = "The NVIDIA GPU isn’t locked on battery.";
}

// Plain Hybrid on battery: the NVIDIA GPU has not slept for 2 minutes. The text under the title is
// the Graphics page's (“Used by Blender. Closing it may let the GPU sleep.”).
texts! {
    /// Title, when the laptop runs on battery in the GPU mode Hybrid and the NVIDIA GPU has not slept
    /// for a while.
    pub const GPU_AWAKE_TITLE: &str = "NVIDIA GPU awake on battery";
    /// Title, once: the NVIDIA GPU never sleeps on this laptop.
    pub const GPU_SLEEP_OFF_TITLE: &str = "The NVIDIA GPU can’t sleep";
    /// Under “The NVIDIA GPU can’t sleep”. Power saving: its runtime power management, which lets it
    /// sleep while unused. “RTX 30” is a series of NVIDIA GPUs: it stays.
    // The NVIDIA driver's default enables runtime D3 only on Ampere and newer notebook GPUs; Turing
    // needs NVreg_DynamicPowerManagement=0x02.
    pub const GPU_SLEEP_OFF_BODY: &str = "Its power saving is switched off, so it uses the battery \
         even when idle. The NVIDIA driver switches it on by default only for RTX 30 and newer laptop \
         GPUs.";
}

/// Under “NVIDIA GPU still in use”: "Blender and Steam keep it on. Close them to save battery."
/// {names} are programs; the form goes by how many they are.
pub fn gpu_in_use_body(apps: &[&str]) -> String {
    trn!(
        apps.len(),
        "{names} keeps it on. Close it to save battery.",
        "{names} keep it on. Close them to save battery.",
        names = app::name_list(apps, true)
    )
}

// The charging mode after a start: the firmware or BIOS setup changed it while the laptop was off,
// and the system service set the user's choice back (or could not).

/// Title of a notification after the laptop started: the app set the charging mode the user had
/// chosen back. {mode} is its name, as on the Battery & power page: “Conservation”.
pub fn charging_restored_title(mode: BatteryMode) -> String {
    tr!(
        "Charging mode set back to {mode}",
        mode = battery::mode_title(mode)
    )
}

/// Under “Charging mode set back to …”. {found} is the name of another charging mode, which the
/// firmware or BIOS setup had set: “Rapid charge”.
pub fn charging_restored_body(found: BatteryMode) -> String {
    tr!(
        "It had been changed to {found} while the laptop was off.",
        found = battery::mode_title(found)
    )
}

/// Title of a notification after the laptop started: the charging mode the user had chosen could
/// not be set again. {mode} is its name, as on the Battery & power page: “Conservation”.
pub fn charging_not_restored_title(mode: BatteryMode) -> String {
    tr!(
        "Couldn’t set the charging mode back to {mode}",
        mode = battery::mode_title(mode)
    )
}

/// Under “Couldn’t set the charging mode back to …”. {found} is the name of another charging mode,
/// which the firmware or BIOS setup had set and which is still on: “Rapid charge”. “Battery &
/// power” is the name of the page.
pub fn charging_not_restored_body(found: BatteryMode) -> String {
    tr!(
        "It was changed to {found} while the laptop was off. Choose a mode on the Battery & power page.",
        found = battery::mode_title(found)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_lines_follow_the_design() {
        assert_eq!(
            header(Some(true), Some(87)),
            "Legion Control · Plugged in · 87 %"
        );
        assert_eq!(header(None, Some(87)), "Legion Control");
        assert_eq!(temperatures(Some(54.0), None), "CPU 54 °C · GPU —");
        assert_eq!(fans(Some([2950, 3100])), "Fans 2 950 · 3 100 RPM");
        assert_eq!(fans(None), "Fans —");
        assert_eq!(
            mode_item(ThermalMode::Custom, true),
            "Custom · needs the full-power adapter"
        );
    }
}
