//! The texts that more than one part of the app shows, and those of the window itself. Every page
//! has a `strings.rs` of its own. How a text is marked for translation: [`crate::i18n`].

use std::time::Duration;

use legion_control_core::{
    BatteryMode, GpuMode, PowerSource, ThermalMode, read,
    support::{self, Case},
};

use crate::{
    data::{
        Adapter, Command, Failure, OutsideMode,
        desktop::{AdaptiveLine, ProfileSync, RefreshLock},
    },
    i18n::{self, marked, texts, tr, trn, verbatim},
    refresh::Reason,
};

/// Product name shown in the sidebar, the narrow top bar, the window title and the service
/// banner. Every UI occurrence comes from this one constant.
pub const APP_NAME: &str = verbatim!("Legion Control");
/// Where a value is missing.
pub const NO_VALUE: &str = "—";

// ---- sidebar and page titles ----
texts! {
    /// Badge next to the app’s name: this is a test version. At most 8 letters.
    pub const BETA: &str = "beta";
    /// Page with an overview of everything. At most about 24 letters.
    pub const NAV_DASHBOARD: &str = "Dashboard";
    /// At most about 24 letters, in the sidebar the rest is cut off.
    pub const NAV_PERFORMANCE: &str = "Performance & cooling";
    /// At most about 24 letters. “Graphics”: the GPUs.
    pub const NAV_GRAPHICS: &str = "Graphics & display";
    /// At most about 24 letters. “Power”: the charger and what it supplies.
    pub const NAV_BATTERY: &str = "Battery & power";
    /// At most about 24 letters. “Lighting”: the light of the keys.
    pub const NAV_KEYBOARD: &str = "Keyboard & lighting";
    /// Recorded key sequences. At most about 24 letters.
    pub const NAV_MACROS: &str = "Macros";
    /// Page with what the app does for games. At most about 24 letters.
    pub const NAV_GAME_TOOLS: &str = "Game tools";
    /// Page about the laptop, its firmware and sensors. At most about 24 letters.
    pub const NAV_SYSTEM: &str = "System";
    /// The app’s own settings. At most about 24 letters.
    pub const NAV_SETTINGS: &str = "Settings";
    /// Button that shows the sidebar in a narrow window (tooltip).
    pub const NAV_OPEN: &str = "Open navigation";

    /// Under the title of the Dashboard, followed by “ · updates every second”.
    pub const SUB_DASHBOARD: &str = "How your laptop is doing right now";
    /// Under the title of the page.
    pub const SUB_PERFORMANCE: &str = "Thermal modes, your own power limits and fan curves";
    /// Under the title of the page. The screen refreshes when it draws its picture again.
    pub const SUB_GRAPHICS: &str = "How the two GPUs share work, and how the screen refreshes";
    /// Under the title of the page.
    pub const SUB_BATTERY: &str = "Charge level, battery health and how the laptop charges";
    /// Under the title of the page Keyboard & lighting.
    pub const SUB_KEYBOARD: &str = "Key behaviour and keyboard backlight";
    /// Under the title of the page. Numpad: the block of number keys on the right of a keyboard.
    pub const SUB_MACROS: &str = "Record key sequences and play them from the numpad";
    /// Under the title of the page Game tools.
    pub const SUB_GAME_TOOLS: &str = "What happens when a game starts, and the GPU overclock";
    /// Under the title of the page System.
    pub const SUB_SYSTEM: &str = "Firmware, drivers and what this laptop supports";
    /// Under the title of the page Settings.
    pub const SUB_SETTINGS: &str = "Appearance, start-up and the system service";

    /// Above the laptop’s name.
    pub const THIS_DEVICE: &str = "This device";
    /// Last line of the sidebar. At most about 30 letters. The system service is the part of the app that
    /// runs in the background with administrator rights.
    pub const SERVICE_RUNNING: &str = "System service running";
    /// Last line of the sidebar. At most about 30 letters.
    pub const SERVICE_NOT_RUNNING: &str = "System service not running";
    /// Last line of the sidebar. At most about 30 letters.
    pub const SERVICE_CONNECTING: &str = "Connecting to the system service…";
    /// Last line of the sidebar. At most about 30 letters.
    pub const SERVICE_STARTING: &str = "Starting the system service…";
    /// The laptop is connected to a charger. At most about 18 letters in the sidebar.
    pub const PLUGGED_IN: &str = "Plugged in";
    /// The laptop runs on its battery. At most about 18 letters in the sidebar.
    pub const ON_BATTERY: &str = "On battery";
    /// On the Power tile. At most about 30 letters.
    pub const POWER_SOURCE_UNKNOWN: &str = "Power source unknown";
}

// ---- Dashboard ----
texts! {
    /// Heading above the tiles.
    pub const SYSTEM_STATUS: &str = "System status";
    /// Heading above the most used settings.
    pub const QUICK_SETTINGS: &str = "Quick settings";
    /// Heading above links to other pages.
    pub const SHORTCUTS: &str = "Shortcuts";
    /// Tile: RAM. At most about 24 letters.
    pub const MEMORY: &str = "Memory";
    /// Tile: disks. At most about 24 letters.
    pub const STORAGE: &str = "Storage";
    /// Tile, and heading above the speeds of the fans. At most about 24 letters.
    pub const FANS: &str = "Fans";
    /// Tile: the charger and the battery. At most about 24 letters.
    pub const POWER: &str = "tile: charger and battery" | "Power";
    /// Under the fan’s speed. RPM: revolutions per minute. More than about 20 letters (18 in Cyrillic) take
    /// two lines.
    pub const CPU_FAN_RPM: &str = "CPU fan · RPM";
    /// Under the fan’s speed. RPM: revolutions per minute. More than about 20 letters (18 in Cyrillic) take
    /// two lines.
    pub const GPU_FAN_RPM: &str = "GPU fan · RPM";
    pub const NO_DISKS: &str = "No local disks found";

    /// Badge on the GPU’s tile: it works. At most about 12 letters.
    pub const BADGE_ACTIVE: &str = "GPU" | "Active";
    /// Badge on the GPU’s tile: it sleeps to save power. At most about 12 letters.
    pub const BADGE_SLEEPING: &str = "GPU" | "Sleeping";
    /// Badge on the GPU’s tile: it is turned off. At most about 12 letters.
    pub const BADGE_OFF: &str = "GPU" | "Off";
    /// Badge: the battery charges. At most about 16 letters.
    pub const BADGE_CHARGING: &str = "Charging";
    /// Badge: the battery gives power although the charger is connected. At most about 16 letters.
    pub const BADGE_DISCHARGING: &str = "Discharging";
    /// Badge: the battery is full. At most about 16 letters.
    pub const BADGE_FULL: &str = "battery" | "Full";
    /// Badge: the charger is connected, but the battery does not charge. At most about 16 letters.
    pub const BADGE_NOT_CHARGING: &str = "Not charging";

    /// In place of the name of the dedicated GPU, while it is not known. At most about 18 letters.
    pub const GPU_FALLBACK_NAME: &str = "Discrete GPU";
    /// On the GPU’s tile. At most about 30 letters, the rest is cut off.
    pub const GPU_SLEEPING: &str = "Sleeping to save power";
    /// On the GPU’s tile. At most about 30 letters, the rest is cut off.
    pub const GPU_OFF: &str = "Turned off · integrated graphics only";
    /// On the GPU’s tile: it does not sleep. At most about 30 letters, the rest is cut off.
    pub const GPU_ACTIVE_NO_SENSOR: &str = "Awake · no temperature reading";
    /// On the GPU’s tile: it does not sleep. EC: embedded controller, a chip of the laptop. It stays “EC”. At
    /// most about 30 letters, the rest is cut off.
    // Also where the sensors module reads it.
    pub const GPU_ACTIVE_EC: &str = "Awake · temperature from the EC";
    /// On the GPU’s tile: it does not sleep, and its temperature is read through LenovoLegionLinux,
    /// the name of another program; keep it. At most about 30 letters, the rest is cut off.
    pub const GPU_ACTIVE_LLL: &str = "Awake · via LenovoLegionLinux";

    /// Tooltip of a temperature. The embedded controller is a chip of the laptop; “EC” stays.
    // The tiles may show another sensor.
    pub const EC_TIP: &str = "From the embedded controller (EC), which the fans follow";

    /// How fast the laptop may work and how loud its fans may be: Quiet, Balanced, Performance or Custom.
    /// Also in the tray menu.
    pub const THERMAL_MODE: &str = "Thermal mode";
    /// Fn+Q: keys.
    pub const FN_Q_HINT: &str = "Fn+Q also switches modes";
    /// After “Custom unavailable · ” or “Unavailable · ”. The adapter that came with the laptop is meant.
    pub const NEEDS_FULL_ADAPTER: &str = "needs the full-power adapter";
    /// “Custom” is a thermal mode.
    pub const PREPARING_CUSTOM: &str = "Preparing Custom mode…";
    /// Which GPUs are used. Also in the tray menu, where the mode’s name follows.
    pub const GPU_MODE: &str = "GPU mode";
    /// Button next to the GPU mode. The dots say that a page opens.
    pub const GPU_MODE_CHANGE: &str = "Change…";
    /// Under “GPU mode”, and next to “Thermal mode”.
    pub const MODE_UNKNOWN: &str = "Current mode can’t be read";
    /// A setting of the laptop’s screen, as Lenovo calls it.
    pub const DISPLAY_OVERDRIVE: &str = "Display overdrive";
    pub const DISPLAY_OVERDRIVE_SUB: &str = "Faster pixel response, less motion blur";
    /// A chart: how fast the fans run at which temperature.
    pub const FAN_CURVE: &str = "Fan curve";
    /// Higher clock speeds for the dedicated GPU.
    pub const GPU_OVERCLOCK: &str = "GPU overclock";
    /// The screen refreshes less often on battery.
    pub const ADAPTIVE_REFRESH: &str = "Adaptive refresh rate";
    pub const TOUCHPAD_LOCK: &str = "Touchpad lock";
    pub const TOUCHPAD_LOCK_SUB: &str = "Turns off the built-in touchpad (needs a mouse)";
    /// Fn: a key.
    pub const FN_LOCK: &str = "Fn lock";
    pub const FN_LOCK_SUB: &str = "Use F1–F12 without holding Fn";
    pub const USB_CHARGING: &str = "Always-on USB charging";
    pub const USB_CHARGING_SUB: &str = "Charge phones from the USB port while the laptop sleeps";
    pub const KBD_BACKLIGHT: &str = "Keyboard backlight";
    /// Fn+Space: keys that switch the light of the keyboard.
    pub const KBD_BACKLIGHT_SUB: &str = "Also follows Fn+Space";
    /// How the battery charges: Normal, Conservation or Rapid.
    pub const CHARGING_MODE: &str = "Charging mode";
    pub const CHARGING_MODE_SUB: &str = "Conservation and rapid charge exclude each other";
    pub const NOT_SUPPORTED_HERE: &str = "Not supported on this laptop";
    /// After “Unavailable · ”.
    pub const VALUE_UNREADABLE: &str = "current setting can’t be read";

    /// Link to the page Macros.
    pub const SC_MACROS: &str = "Macros";
    /// Link to the page Keyboard & lighting: the light of the keys.
    pub const SC_LIGHTING: &str = "Lighting";
    pub const SC_LIGHTING_SUB: &str = "Backlight and key locks";
    /// Under “Lighting”, on a laptop whose keyboard light the app can't set. Key locks: keys that can be
    /// switched off, such as the Super key.
    pub const SC_KEY_LOCKS: &str = "Key locks";
    /// Link to the page Game tools.
    pub const SC_GAME_TOOLS: &str = "Game tools";
    pub const SC_FIRMWARE: &str = "Firmware updates";
    /// LVFS: a Linux service for firmware updates. Both names stay.
    pub const SC_FIRMWARE_SUB: &str = "BIOS via LVFS";
}

/// "Unavailable · kernel driver not loaded".
pub fn fan_driver_not_loaded() -> String {
    unavailable(&unavailable_reason(read::CODE_DRIVER_NOT_LOADED, ""))
}

/// Tooltip where there are no fan speeds. {module} is the name of a file. `not_tested`: the laptop's
/// model was not tested, so the module is not used.
pub fn fan_driver_tooltip(not_tested: bool) -> String {
    if not_tested {
        tr!(
            "Fan speeds come from the {module} kernel module, which is used only on the models it \
             was tested on",
            module = read::KERNEL_MODULE_NAME
        )
    } else {
        tr!(
            "Fan speeds come from the {module} kernel module, which is not loaded. The System page \
             says why.",
            module = read::KERNEL_MODULE_NAME
        )
    }
}

// ---- fan speeds from the firmware ----
texts! {
    /// Tooltip where there are no fan speeds, and the note of the Dashboard's Fans panel then.
    /// lenovo-wmi-other is a Linux driver's name; keep it.
    pub const FIRMWARE_FANS_MISSING_TIP: &str = "Fan speeds come from the kernel’s lenovo-wmi-other \
         driver (Linux 7.0 and newer), which reports none on this laptop";
    /// Tooltip of fan speeds that the user turned on as experimental (in the dialog “Test my
    /// laptop”) or that the app's sensors module reads, also of temperatures it reads, and the note
    /// under them in the Dashboard's Fans panel; how often they are read follows on its own line.
    /// Legion Control is the name of this app.
    pub const FAN_SPEEDS_EXPERIMENTAL_NOTE: &str = "Experimental: recognised in this laptop’s \
         firmware, not tested with Legion Control on this model.";
    /// Tooltip where there are no fan speeds right now, and the note of the Dashboard's Fans panel
    /// then. The sensors module is a separate driver of this app; Legion Control is the app's name.
    pub const SENSORS_FANS_MISSING_TIP: &str = "Fan speeds come from Legion Control’s sensors \
         module, which shows none right now";
}

/// A fan by the number the kernel gives it, which does not say what it cools: above its speed,
/// before it in the Dashboard's Fans panel, and on the System page for a fan sensor without a name.
/// At most about 24 letters with the number.
pub fn fan(number: u32) -> String {
    tr!("Fan {number}", number)
}

/// Under a fan's speed where the kernel numbers the fans and does not say which one cools what.
/// {number} is 1 or 2. RPM: revolutions per minute. About 20 letters fit (18 in Cyrillic).
pub fn fan_rpm(number: u32) -> String {
    tr!("Fan {number} · RPM", number)
}

/// On the System page's card of a device that is read less often than the others, under its name;
/// the tooltip of fan speeds from the firmware, and the note under them in the Dashboard's Fans
/// panel. {n} is 5.
pub fn firmware_read_every(every: Duration) -> String {
    let n = every.as_secs();
    trn!(
        n,
        "Updates every {n} second: each reading asks the firmware",
        "Updates every {n} seconds: each reading asks the firmware"
    )
}

// ---- sensors through LenovoLegionLinux ----

/// On the System page's card of the sensors of another program's driver (LenovoLegionLinux), under
/// its name: they are read less often than the others, since on some laptops each reading asks the
/// firmware and on others it does not. {n} is 5.
pub fn firmware_may_read_every(every: Duration) -> String {
    let n = every.as_secs();
    trn!(
        n,
        "Updates every {n} second: a reading may ask the firmware",
        "Updates every {n} seconds: a reading may ask the firmware"
    )
}

/// The temperatures and fan speeds of another program's driver, read only, never changed: the
/// title of its card under Sensors on the System page (on every laptop where that driver is), and,
/// on the models where the app reads them, the name of a line of the Compatibility list
/// and the start of the note under those fan speeds. LenovoLegionLinux is the name of that program;
/// keep it. About 40 letters fit.
pub fn lll_sensors() -> &'static str {
    tr!("Sensors through LenovoLegionLinux")
}

/// The tooltip of fan speeds read through LenovoLegionLinux (the name of another program; keep
/// it), and the note under them in the Dashboard's Fans panel: how often they are read. {n} is 5.
pub fn lll_read_every(every: Duration) -> String {
    let n = every.as_secs();
    if n == 1 {
        return tr!("Sensors through LenovoLegionLinux · updates every second").to_owned();
    }
    trn!(
        n,
        "Sensors through LenovoLegionLinux · updates every {n} second",
        "Sensors through LenovoLegionLinux · updates every {n} seconds"
    )
}

texts! {
    /// Tooltip where there are no fan speeds through LenovoLegionLinux (the name of another program;
    /// keep it) right now, and the note of the Dashboard's Fans panel then: its driver is no longer
    /// in use, or another driver is. legion_hwmon is the name of that driver's sensors; keep it.
    pub const LLL_FANS_MISSING_TIP: &str = "Fan speeds come from LenovoLegionLinux’s legion_hwmon, \
         which shows none right now";
    /// Tooltip where there are no fan speeds through LenovoLegionLinux (the name of another
    /// program; keep it), and the note of the Dashboard's Fans panel then: its driver was loaded
    /// again after the system service started, perhaps with other settings, and the Dashboard and
    /// the Performance & cooling page read only the load of the driver that the system service
    /// checked at its start (System › Sensors still shows its sensors). Whether they show them
    /// again after the service's next start depends on that check. “Performance & cooling” is a
    /// page of the app.
    pub const LLL_RELOADED_TIP: &str = "LenovoLegionLinux was loaded again after the system \
         service started, so the Dashboard and the Performance & cooling page don’t show its fan \
         speeds. The system service checks it again at its next start (restart it, or the \
         laptop).";
}

// ---- a message with “Undo”, for 10 seconds after a risky change ----
texts! {
    /// Button of that message: sets back what was just changed.
    pub const UNDO: &str = "message" | "Undo";
}

/// That message: what was changed. {n} is how many power or temperature limits of Custom mode were set
/// higher; “Custom” is a thermal mode. The fan curve is the one of the Performance page; “GPU overclock”
/// is the setting of the Game tools page, now set to “Always”.
pub fn undo_title(kind: crate::data::undo::Kind, count: usize) -> String {
    use crate::data::undo::Kind;
    match kind {
        Kind::Limits => trn!(count, "{n} Custom limit raised", "{n} Custom limits raised"),
        Kind::FanCurve => tr!("Fan curve applied").to_owned(),
        Kind::Overclock => tr!("GPU overclock on at all times").to_owned(),
    }
}

// ---- messages about the system service ----
texts! {
    /// After “The Legion Control service isn’t running”.
    pub const BANNER_NOT_RUNNING_BODY: &str = "Settings can’t be changed until it starts.";
    /// Link to a page in English, after that sentence.
    pub const BANNER_HOW_TO_INSTALL: &str = "How to install it";
    /// Button.
    pub const BANNER_START_SERVICE: &str = "Start service";
    /// The button after a click.
    pub const BANNER_STARTING: &str = "Starting…";
    pub const WAITING_AUTH_TITLE: &str = "Waiting for authorization…";
    pub const WAITING_AUTH_BODY: &str = "Enter your password in the system dialog.";
    pub const WAITING_SERVICE_TITLE: &str = "Waiting for the system service…";
    pub const WAITING_SERVICE_BODY: &str = "If a password dialog is open, enter your password there.";
    /// Button.
    pub const CANCEL: &str = "Cancel";
    /// Tooltip of a setting, and line of the tray menu.
    pub const SETTINGS_READ_ONLY: &str = "Read-only until the system service runs";

    pub const TOAST_NOT_AUTHORIZED: &str = "Not authorized to change this setting";
    /// Button that shows why something went wrong.
    pub const TOAST_DETAILS: &str = "Details";
    /// Button of a message.
    pub const TOAST_CLOSE: &str = "Close";
    pub const SERVICE_STARTED: &str = "System service started";
    pub const SERVICE_START_FAILED: &str = "Couldn’t start the system service";
    pub const SERVICE_UNREACHABLE: &str = "The system service is not available";
}

pub fn banner_not_running_title() -> String {
    tr!("The {app} service isn’t running", app = APP_NAME)
}

/// After “Settings can’t be changed until it starts.” when the service is installed, but did not
/// start. {command} shows the service's log; it stays as it is.
pub fn banner_service_log() -> String {
    tr!(
        "Its log says why: {command}",
        command = verbatim!("journalctl -b -u legion-controld")
    )
}

/// Why a change did not work, for the details of a message.
pub fn failure(failure: &Failure) -> String {
    match failure {
        Failure::NotAuthorized => TOAST_NOT_AUTHORIZED().to_owned(),
        Failure::Unreachable => SERVICE_UNREACHABLE().to_owned(),
        Failure::NoAnswer => REFRESH_NO_ANSWER().to_owned(),
        Failure::Refused(text) => refused(text),
    }
}

/// Details of a message: why the system service refused a change. {reason} is a text of its own, or in
/// English.
// The service speaks English; `ControlError` puts one of three words in front.
fn refused(text: &str) -> String {
    let (kind, reason) = text.split_once(": ").unwrap_or_default();
    match kind {
        verbatim!("not supported") => {
            tr!("not supported: {reason}", reason = service_reason(reason))
        }
        verbatim!("invalid value") => {
            tr!("invalid value: {reason}", reason = service_reason(reason))
        }
        verbatim!("kernel interface failed") => tr!(
            "kernel interface failed: {reason}",
            reason = service_reason(reason)
        ),
        _ => text.to_owned(),
    }
}

fn service_reason(reason: &str) -> String {
    // Around another failure, which has its own word in front.
    let custom = reason
        .strip_prefix(verbatim!("entering Custom failed ("))
        .and_then(|rest| rest.strip_suffix(verbatim!("); reverted to Balanced")));
    if let Some(why) = custom {
        // Translators: After “kernel interface failed: ”. Custom and Balanced are thermal modes. {reason} is
        // such a failure again.
        return tr!(
            "entering Custom failed ({reason}); reverted to Balanced",
            reason = refused(why)
        );
    }
    let known = SERVICE_REASONS.iter().find(|known| **known == reason);
    known
        .map_or(reason, |known| i18n::text(known, known))
        .to_owned()
}

/// What the service may answer in everyday use. Others are for bug reports.
const SERVICE_REASONS: [&str; 7] = [
    // Translators: After “not supported: ”. A setting of the keyboard page.
    marked!("touchpad lock while no other mouse is connected"),
    // Translators: After “not supported: ”. Custom is a thermal mode; the adapter that came with the
    // laptop is meant.
    marked!("custom thermal mode needs the full-power adapter"),
    // Translators: After “not supported: ”. The app turned the fans to full speed because of the heat. EC:
    // a chip of the laptop, it stays “EC”.
    marked!(
        "switching full speed off while the temperature watchdog holds it (an EC temperature is too high)"
    ),
    // Translators: After “not supported: ”. The app turned the fans to full speed because of the heat.
    marked!("changing the fan curve while the temperature watchdog holds the fans"),
    // Translators: After “not supported: ”. “dGPU only” and “Hybrid” are GPU modes.
    marked!("dGPU only while the NVIDIA GPU is missing from the PCI bus: restart in Hybrid first"),
    // Translators: After “not supported: ”. “dGPU only” is a GPU mode. prime-select is a program; intel
    // and on-demand are its words: they stay.
    marked!(
        "dGPU only while prime-select blocks the NVIDIA driver (intel profile): switch it to on-demand first"
    ),
    // Translators: In the brackets of “entering Custom failed (kernel interface failed: …)”. Custom is a
    // thermal mode.
    marked!("the firmware does not report Custom as active after the switch"),
];

/// Title of a message. Why it failed shows behind the button “Details”.
pub fn could_not_change(command: Command) -> &'static str {
    match command {
        Command::SetThermalMode(_) => tr!("Couldn’t change thermal mode"),
        Command::SetBatteryMode(_) => tr!("Couldn’t change charging mode"),
        Command::SetFnLock(_) => tr!("Couldn’t change Fn lock"),
        Command::SetUsbCharging(_) => tr!("Couldn’t change always-on USB charging"),
        Command::SetKeyboardBacklight(_) => tr!("Couldn’t change keyboard backlight"),
        Command::SetWinKeyLock(_) => tr!("Couldn’t change Super key lock"),
        Command::SetTouchpadLock(_) => tr!("Couldn’t change touchpad lock"),
        Command::SetPanelOverdrive(_) => tr!("Couldn’t change display overdrive"),
        Command::SetFanFullSpeed(_) => tr!("Couldn’t change fans at full speed"),
        Command::SetFanCurve(_) => tr!("Couldn’t change fan curve"),
        Command::SetCustomLimit(..) => tr!("Couldn’t change custom limits"),
        Command::SetGpuMode(_) => tr!("Couldn’t change GPU mode"),
        Command::SetGpuOverclock(_) => tr!("Couldn’t change GPU overclock"),
        Command::SetPowerSourceModes(_) => tr!("Couldn’t change automatic mode switching"),
        // Not changes: no message names them (the firmware test answers in its dialog).
        Command::Reconnect | Command::ReadState | Command::RunFirmwareTest => {
            SERVICE_START_FAILED()
        }
    }
}

// ---- names of the modes ----

/// A thermal mode, also in the tray menu. Use the same word wherever the mode is meant. Up to about 14
/// letters keep the choices in one row and leave room for the power source after it in the sidebar.
pub fn mode_name(mode: ThermalMode) -> &'static str {
    match mode {
        ThermalMode::Quiet => tr!("thermal mode" | "Quiet"),
        ThermalMode::Balanced => tr!("thermal mode" | "Balanced"),
        ThermalMode::Performance => tr!("thermal mode" | "Performance"),
        // Translators: The user's own limits.
        ThermalMode::Custom => tr!("thermal mode" | "Custom"),
    }
}

/// What a thermal mode does. Also the text of a notification, under the mode's name.
pub fn mode_hint(mode: ThermalMode) -> &'static str {
    match mode {
        ThermalMode::Quiet => tr!("Low noise and power, limited performance"),
        ThermalMode::Balanced => tr!("Balance between performance and noise"),
        ThermalMode::Performance => tr!("Maximum performance, louder fans"),
        // Translators: “Performance & cooling” is a page of the app.
        ThermalMode::Custom => tr!("Uses your limits from Performance & cooling"),
    }
}

/// Badge on the Dashboard, and title of a notification.
pub fn mode_badge(mode: ThermalMode) -> &'static str {
    match mode {
        ThermalMode::Quiet => tr!("Quiet mode"),
        ThermalMode::Balanced => tr!("Balanced mode"),
        ThermalMode::Performance => tr!("Performance mode"),
        ThermalMode::Custom => tr!("Custom mode"),
    }
}

/// How the battery charges. Up to about 14 letters keep the choices in one row.
pub fn battery_mode_name(mode: BatteryMode) -> &'static str {
    match mode {
        BatteryMode::Normal => tr!("charging mode" | "Normal"),
        // Translators: Stops charging below full, so that the battery lasts longer.
        BatteryMode::Conservation => tr!("charging mode" | "Conservation"),
        BatteryMode::Rapid => tr!("charging mode" | "Rapid"),
    }
}

/// A GPU mode, also in the tray menu. Use the same words wherever the mode is meant.
pub fn gpu_mode_name(mode: GpuMode) -> &'static str {
    match mode {
        // Translators: Both GPUs are used. Stays English: it is the name in the laptop’s BIOS.
        GpuMode::Hybrid => tr!("Hybrid"),
        // Translators: Only the integrated GPU is used. “iGPU” stays.
        GpuMode::IgpuOnly => tr!("iGPU only"),
        // Translators: Like Hybrid, but on battery the NVIDIA GPU sleeps. Stays English: it is a name.
        GpuMode::Auto => tr!("Hybrid-Auto"),
        // Translators: The screen is connected to the dedicated GPU. “dGPU” stays.
        GpuMode::Dgpu => tr!("dGPU only"),
    }
}

// ---- why something is not available ----

/// Short reason after “Unavailable · ”.
pub fn unavailable_reason(code: &str, fallback: &str) -> String {
    let known = match code {
        read::CODE_NO_KERNEL_INTERFACE => tr!("no kernel interface on this laptop"),
        read::CODE_NOT_ON_THIS_MODEL => tr!("not on this model"),
        read::CODE_UNSAFE_NOT_IMPLEMENTED => tr!("needs firmware limits set up safely first"),
        read::CODE_DRIVER_NOT_LOADED => tr!("kernel driver not loaded"),
        // Translators: The kernel has the setting, but the file that tells about it gives no answer.
        read::CODE_UNREADABLE => tr!("can’t be read"),
        // Translators: Linux is the name of the system; 6.17 is its version.
        read::CODE_KERNEL_TOO_OLD => tr!("needs Linux 6.17 or newer"),
        // Translators: The project did not test this setting on this laptop model, so it stays off.
        support::CODE_NOT_TESTED => tr!("not tested on this model"),
        // Translators: BIOS: the firmware of the laptop. The setting was tested only with another
        // version of it, so it stays off.
        support::CODE_OTHER_BIOS => tr!("tested with another BIOS only"),
        // Translators: The setting was tested only with another graphics card in this model.
        support::CODE_OTHER_GPU => tr!("tested with another graphics card only"),
        // Translators: The laptop's NVIDIA graphics card is not there right now (switched off by
        // the firmware or another program).
        support::CODE_GPU_NOT_FOUND => tr!("the graphics card can’t be found"),
        // Translators: LenovoLegionLinux is the name of another program; keep it. Its driver
        // works with this laptop and changes the same settings, so this one stays off.
        support::CODE_CONFLICTING_MODULE => tr!("the LenovoLegionLinux module is in use"),
        // Translators: LenovoLegionLinux is the name of another program, GameZone the part of the
        // firmware that the thermal modes go through: keep both. That program's driver took it
        // before Linux's own driver could, for as long as the laptop runs this time.
        read::CODE_GAMEZONE_HELD => {
            tr!("LenovoLegionLinux holds the GameZone interface in this start")
        }
        // Translators: LenovoLegionLinux is the name of another program, GameZone the part of the
        // firmware that the thermal modes go through: keep both. Linux's own driver for it is not
        // there, so only that program's driver could set the mode, and this app does not use it.
        read::CODE_LLL_HANDLER_ONLY => {
            tr!("Linux’s GameZone driver is missing while LenovoLegionLinux is in use")
        }
        // The service's own words, in English.
        _ => fallback,
    };
    known.to_owned()
}

// ---- how far this laptop was tested ----

/// Badge next to the machine type on the System page: how far the app was tested on this laptop. At
/// most about 18 letters.
pub fn case_badge(case: Case) -> &'static str {
    match case {
        // Translators: The project tested the app on this laptop model.
        Case::Verified => tr!("model" | "Verified"),
        // Translators: BIOS: the firmware of the laptop. The model was tested with another version of
        // it.
        Case::OtherBios(_) => tr!("Other BIOS"),
        // Translators: Only the simple settings work on this laptop: it is not a fault.
        Case::OtherGpu | Case::NotTested => tr!("Basic functions"),
        // Translators: GPU: the laptop's NVIDIA graphics card, which isn't there right now.
        Case::GpuNotFound => tr!("GPU not found"),
        // Translators: People who use the app reported that it works on this model.
        Case::UserTested => tr!("Tested by users"),
    }
}

/// Under the machine type on the System page: what was tested of this laptop. {bios} and {tested} are
/// versions of the BIOS, the laptop's firmware, such as “JUCN68WW”. “Custom” is a thermal mode.
pub fn case_detail(case: Case, bios: Option<&str>) -> String {
    match (case, bios) {
        (Case::Verified, Some(bios)) => tr!("Tested by the project with BIOS {bios}", bios),
        (Case::Verified, None) => tr!("Tested by the project").to_owned(),
        (Case::OtherBios(tested), Some(bios)) => tr!(
            "Tested with BIOS {tested}. With {bios}, Custom mode stays off.",
            tested,
            bios
        ),
        (Case::OtherBios(tested), None) => tr!(
            "Tested with BIOS {tested}. With another BIOS, Custom mode stays off.",
            tested
        ),
        (Case::OtherGpu, _) => tr!(
            "Tested only with another graphics card. Custom mode, GPU modes and overclocking stay off."
        )
        .to_owned(),
        (Case::GpuNotFound, _) => tr!(
            "The NVIDIA graphics card can’t be found right now. Custom mode and overclocking stay off \
             until it is back."
        )
        .to_owned(),
        (Case::UserTested, _) => {
            tr!("Users reported that thermal and charging modes work on this model").to_owned()
        }
        // Translators: {app} is the name of this app.
        (Case::NotTested, _) => tr!(
            "Not tested yet. {app} uses only the standard Linux drivers here.",
            app = APP_NAME
        ),
    }
}

texts! {
    /// Title of a notice on the Dashboard, on laptops the app was not tested on. Basic functions: only the
    /// simple settings work; it is not a fault.
    pub const BASIC_NOTICE_TITLE: &str = "Basic functions on this laptop";
    /// Button: opens a dialog with what the app reads about the laptop, to post it on GitHub.
    pub const SEND_MODEL_DATA: &str = "Send my model’s data";
    /// Button: opens a dialog with what the app reads about the laptop, to post it on GitHub. The dots say
    /// that a dialog opens.
    pub const SEND_MODEL_DATA_DIALOG: &str = "Send my model’s data…";
    /// Button: opens a dialog that checks the laptop's firmware against the versions the app knows,
    /// without changing anything. The dots say that a dialog opens.
    pub const TEST_MY_LAPTOP_BUTTON: &str = "Test my laptop…";
    /// Badge: the laptop runs the firmware's Extreme thermal mode, turned on by another program.
    pub const EXTREME_MODE: &str = "Extreme mode";
}

/// Body of the notice “Basic functions on this laptop”. {type} is a short code such as “82WM”. Thermal
/// modes: Quiet, Balanced, Performance. The app can't know about reports sent after this version was made,
/// so it must not say that nobody tested the model.
pub fn basic_notice_body(case: Case, machine_type: &str) -> String {
    match case {
        Case::OtherGpu => case_detail(case, None),
        _ => tr!(
            "This version has no test reports for the {type}. Thermal modes, charging and keyboard \
             settings use the standard Linux drivers. Fan control, power limits and GPU modes stay off.",
            type = machine_type
        ),
    }
}

/// A line under the thermal modes while a mode runs that was turned on outside the app. {app} is the name
/// of this app. “Extreme” and “Custom” are thermal modes.
pub fn outside_mode(mode: OutsideMode) -> String {
    match mode {
        OutsideMode::Extreme => tr!(
            "Extreme mode was turned on outside {app}. Choose another mode to leave it.",
            app = APP_NAME
        ),
        OutsideMode::Custom => tr!(
            "Custom mode was turned on outside {app}. Choose another mode to leave it.",
            app = APP_NAME
        ),
    }
}

/// Under a setting. {reason} is a text of its own, such as “kernel driver not loaded”.
pub fn unavailable(reason: &str) -> String {
    tr!("Unavailable · {reason}", reason)
}

/// Under the thermal modes when Custom can't be selected. {reason} is a text of its own, such as
/// “kernel driver not loaded”.
pub fn custom_unavailable(reason: &str) -> String {
    tr!("Custom unavailable · {reason}", reason)
}

// ---- what follows the charger ----

/// Under “Adaptive refresh rate”: "165 Hz plugged in, 60 Hz on battery".
pub fn adaptive_rates(rates: Option<(u32, u32)>) -> String {
    match rates {
        Some((high, low)) => tr!(
            "{high} plugged in, {low} on battery",
            high = hz(high),
            low = hz(low)
        ),
        None => tr!("Highest rate plugged in, about 60 Hz on battery").to_owned(),
    }
}

/// Why the adaptive refresh rate can’t be turned on, after “Unavailable · ”.
pub fn refresh_lock(lock: RefreshLock) -> &'static str {
    match lock {
        RefreshLock::NotInstalled => tr!("its background service isn’t installed"),
        RefreshLock::Because(reason) => refresh_reason(reason),
    }
}

/// Why the refresh rate is not switched, after “Unavailable · ”, “Waiting · ” or “Not switched · ”.
fn refresh_reason(reason: Reason) -> &'static str {
    match reason {
        Reason::PowerUnknown => tr!("the power source can’t be read"),
        Reason::NoDesktop => tr!("works only in a GNOME session"),
        Reason::NotAllowed => tr!("display settings are locked by the administrator"),
        Reason::NoPanel => tr!("no built-in screen found"),
        Reason::PanelOff => tr!("the built-in screen is off"),
        Reason::Mirrored => tr!("the built-in screen is mirrored"),
        Reason::JustChanged => tr!("the display settings were just changed"),
        Reason::OneRate => tr!("the screen has one refresh rate at this resolution"),
        Reason::Layout => tr!("the display setup couldn’t be kept exactly as it is"),
        Reason::Refused => tr!("GNOME refused the change"),
    }
}

/// Under “Adaptive refresh rate”. {reason} is a text of its own, such as “the built-in screen is off”.
pub fn adaptive_line(line: AdaptiveLine) -> String {
    match line {
        AdaptiveLine::Locked(lock) => unavailable(refresh_lock(lock)),
        AdaptiveLine::Waiting(reason) => {
            tr!("Waiting · {reason}", reason = refresh_reason(reason))
        }
        AdaptiveLine::NotSwitched(reason) => {
            tr!("Not switched · {reason}", reason = refresh_reason(reason))
        }
        AdaptiveLine::NotRunning => {
            tr!("Not working · its background service stopped. Turn it off and on again.")
                .to_owned()
        }
        AdaptiveLine::Picked(PowerSource::PluggedIn) => {
            tr!("The rate you picked stays until the charger is removed").to_owned()
        }
        AdaptiveLine::Picked(PowerSource::Battery) => {
            tr!("The rate you picked stays until the charger is connected").to_owned()
        }
    }
}

texts! {
    /// Title of a message.
    pub const REFRESH_FAILED: &str = "Couldn’t change adaptive refresh rate";
    /// Details of the message “Couldn’t change adaptive refresh rate”. The command after “Details: ” stays as it is.
    pub const REFRESH_NO_ANSWER: &str = "Its background service didn’t answer. \
         Details: journalctl --user -u legion-control-refresh-rate";
    /// Badge: two settings always have the same value.
    pub const IN_SYNC: &str = "Always in sync";
}

/// Under “Sync with the system power profile”. `performance_is_extreme`: GNOME's Performance turns on the
/// firmware's Extreme mode on this kernel.
// Custom has no GNOME counterpart, so only the other three are named.
pub fn profile_sync(
    sync: Option<ProfileSync>,
    performance_is_extreme: bool,
) -> Result<&'static str, &'static str> {
    match sync {
        // Translators: “Performance” is the name of the mode in the desktop's settings, “Extreme” a
        // thermal mode of the laptop.
        None | Some(ProfileSync::InSync) if performance_is_extreme => Ok(tr!(
            "On this kernel, Performance in the system settings turns on Extreme mode. Choose the \
             mode here."
        )),
        // Translators: “Quiet, Balanced and Performance” are the thermal modes.
        None | Some(ProfileSync::InSync) => Ok(tr!(
            "The GNOME power mode and Quiet, Balanced and Performance follow each other"
        )),
        // Translators: After “Unavailable · ”. power-profiles-daemon is the name of a program.
        Some(ProfileSync::NotRunning) => Err(tr!("power-profiles-daemon isn’t running")),
        // Translators: After “Unavailable · ”.
        Some(ProfileSync::Other) => Err(tr!(
            "the system power profiles here don’t use the thermal mode"
        )),
    }
}

// ---- lists of names ----

/// Names of programs or modes, in a sentence.
// "Blender", "Blender, Steam", "Blender, Steam, Files and 2 more"; `and`: "Blender and Steam" when all
// are named.
pub fn name_list(names: &[&str], and: bool) -> String {
    const MAX_NAMES: usize = 3;
    match names {
        [first @ .., last] if and && !first.is_empty() && names.len() <= MAX_NAMES => {
            let names = commas(first);
            // Translators: "A and B", "A, B and C".
            tr!("{names} and {last}", names, last)
        }
        _ if names.len() <= MAX_NAMES => commas(names),
        _ => trn!(
            names.len() - MAX_NAMES,
            // Translators: "A, B, C and 2 more".
            "{names} and {n} more",
            "{names} and {n} more",
            names = commas(&names[..MAX_NAMES])
        ),
    }
}

/// Two names in a list, with what your language puts between them. Longer lists are made the same way.
pub fn commas(names: &[&str]) -> String {
    let list = names.iter().map(|name| (*name).to_owned());
    list.reduce(|first, next| tr!("{first}, {next}", first, next))
        .unwrap_or_default()
}

/// Two sentences, one after the other. Leave out the space if your language puts none there.
pub fn sentences(first: &str, next: &str) -> String {
    tr!("{first} {next}", first, next)
}

// ---- numbers and units ----

/// Groups thousands, in English with a space ("1 410 MHz", "2 950").
pub fn thousands(v: u64) -> String {
    i18n::integer(v)
}

pub fn percent(v: f64) -> String {
    i18n::percent(v, 0)
}

/// A value with its unit. Use the unit as your language writes it.
pub fn celsius(v: f64) -> String {
    tr!("{value} °C", value = i18n::decimal(v, 0))
}

/// A value with its unit. Use the unit as your language writes it.
pub fn hz(v: u32) -> String {
    tr!("{value} Hz", value = v)
}

/// A value with its unit. Use the unit as your language writes it.
pub fn mhz(v: u32) -> String {
    tr!("{value} MHz", value = thousands(v.into()))
}

/// A value with its unit. Use the unit as your language writes it.
pub fn ghz(v: f64) -> String {
    tr!("{value} GHz", value = i18n::decimal(v, 2))
}

/// A value with its unit. Use the unit as your language writes it.
pub fn watts(v: f64, digits: usize) -> String {
    tr!("{value} W", value = i18n::decimal(v, digits))
}

/// A value with its unit. Use the unit as your language writes it.
pub fn gigabytes(v: f64, digits: usize) -> String {
    tr!("{value} GB", value = i18n::decimal(v, digits))
}

/// A value with its unit. Use the unit as your language writes it.
pub fn megabytes(v: f64) -> String {
    tr!("{value} MB", value = i18n::decimal(v, 0))
}

/// A stretch of time: h are hours, min are minutes. Use the short forms of your language.
pub fn duration(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, min) => tr!("{min} min", min),
        (h, 0) => tr!("{h} h", h),
        (h, min) => tr!("{h} h {min} min", h, min),
    }
}

// ---- tiles of the Dashboard ----

/// On the CPU’s tile: "4.52 GHz · 27 % load". At most about 20 letters with the number, the rest is cut
/// off. Where the service reports what the processor draws, the tile shows clock, load and power as the
/// GPU's tile does, "4.52 GHz · 27 % · 38 W", without this text.
pub fn cpu_detail(clock_ghz: Option<f64>, load: Option<f64>, power_w: Option<u32>) -> String {
    let load = load.map(|l| match power_w {
        Some(_) => percent(l),
        None => tr!("{percent} load", percent = percent(l)),
    });
    let power = power_w.map(|w| watts(w.into(), 0));
    let parts: Vec<String> = clock_ghz
        .map(ghz)
        .into_iter()
        .chain(load)
        .chain(power)
        .collect();
    parts.join(" · ")
}

pub fn card_title(kind: &str, name: &str) -> String {
    if name.is_empty() {
        kind.to_owned()
    } else {
        format!("{kind} · {name}")
    }
}

pub fn memory_value(used_gb: f64) -> String {
    gigabytes(used_gb, 1)
}

/// Next to the memory in use, which is large: "9.4 GB", then "of 16 GB · 59 %". At most about 26 letters
/// with the numbers.
pub fn memory_detail(total_gb: f64, pct: f64) -> String {
    let total = gigabytes(total_gb, 0);
    tr!("of {total} · {percent}", total, percent = percent(pct))
}

/// Tooltip. {installed} and {usable} have their unit: "16 GB", "14.3 GB".
pub fn memory_tooltip(installed_gb: f64, usable_gb: f64) -> String {
    tr!(
        "{installed} installed · {usable} usable, the rest is set aside at start-up \
         for the firmware, the integrated graphics and the system",
        installed = gigabytes(installed_gb, 0),
        usable = gigabytes(usable_gb, 1)
    )
}

pub fn disk_label(device: &str, mount: &str) -> String {
    format!("{device} · {mount}")
}

/// A disk: used and total space.
pub fn disk_usage(used_gb: u64, total_gb: u64) -> String {
    tr!(
        "{used} / {total} GB",
        used = thousands(used_gb),
        total = thousands(total_gb)
    )
}

/// What the laptop is plugged into: the adapter it came with, or another one. At most about 30 letters: on
/// the Power tile the rest is cut off.
// In the same words on every page.
pub fn power_source(adapter: Adapter) -> &'static str {
    match adapter {
        Adapter::Battery => ON_BATTERY(),
        Adapter::Full => tr!("Plugged in · full-power adapter"),
        Adapter::Limited => tr!("Plugged in · weaker charger"),
        Adapter::Plugged => PLUGGED_IN(),
    }
}

pub fn power_badge(adapter: Adapter, charge: Option<u32>) -> String {
    match (adapter, charge) {
        (Adapter::Battery, Some(p)) => format!("{} · {}", ON_BATTERY(), percent(p.into())),
        _ => power_source(adapter).to_owned(),
    }
}

/// On the Power tile. {power} is what the laptop uses: "41.0 W". At most about 30 letters with it.
pub fn power_detail(adapter: Option<Adapter>, draw_watts: Option<f64>) -> String {
    match (adapter, draw_watts) {
        (None, _) => POWER_SOURCE_UNKNOWN().to_owned(),
        (Some(Adapter::Battery), Some(d)) if d > 0.05 => {
            tr!("On battery · drawing {power}", power = watts(d, 1))
        }
        (Some(adapter), _) => power_source(adapter).to_owned(),
    }
}

/// On the Power tile: how long until the battery is full. {time} is "1 h 10 min". At most about 44
/// letters with it.
pub fn full_in(minutes: u32) -> String {
    tr!("Full in about {time}", time = duration(minutes))
}

/// On the Power tile: how long the battery lasts. {time} is "3 h 10 min". At most about 44 letters with
/// it.
pub fn time_left(minutes: u32) -> String {
    tr!("About {time} left", time = duration(minutes))
}

/// On the Power tile: "Battery health 87 % · 367 cycles". A cycle is one full charge. At most about 44
/// letters together.
pub fn battery_health(health: f64, cycles: Option<u32>) -> String {
    let health = tr!("Battery health {percent}", percent = percent(health));
    match cycles {
        Some(c) => format!("{health} · {}", trn!(c, "{n} cycle", "{n} cycles")),
        None => health,
    }
}

/// "1 410 MHz · 38 % · 62 W": clock, load and power.
pub fn gpu_detail(clock_mhz: u32, util: u32, power_w: u32) -> String {
    [
        mhz(clock_mhz),
        percent(util.into()),
        watts(power_w.into(), 0),
    ]
    .join(" · ")
}

/// The Dashboard's subtitle with the interval chosen in Settings.
pub fn sub_dashboard(every: Duration) -> String {
    format!("{} · {}", SUB_DASHBOARD(), updates_every(every))
}

/// How often the values on the page change, after “ · ”.
pub fn updates_every(every: Duration) -> String {
    match every.as_secs() {
        1 => tr!("updates every second").to_owned(),
        // Translators: {n} is 2 or 5.
        n => trn!(n, "updates every {n} second", "updates every {n} seconds"),
    }
}

// ---- settings and links of the Dashboard ----

/// One choice of the keyboard-backlight control.
#[derive(Clone, Copy)]
enum Step {
    Off,
    On,
    Low,
    Medium,
    High,
    Level(u32),
    Number(u32),
}

impl Step {
    /// Brightness of the keyboard's light. Up to about 10 letters keep the choices in one row.
    fn name(self) -> String {
        match self {
            Self::Off => tr!("keyboard backlight" | "Off").to_owned(),
            Self::On => tr!("keyboard backlight" | "On").to_owned(),
            Self::Low => tr!("keyboard backlight" | "Low").to_owned(),
            Self::Medium => tr!("keyboard backlight" | "Medium").to_owned(),
            Self::High => tr!("keyboard backlight" | "High").to_owned(),
            Self::Level(number) => tr!("Level {number}", number),
            Self::Number(n) => n.to_string(),
        }
    }

    /// Under the link “Lighting”: the light of the keyboard.
    fn caption(self) -> String {
        match self {
            Self::Off => tr!("Backlight off").to_owned(),
            Self::On => tr!("Backlight on").to_owned(),
            Self::Low => tr!("Backlight low").to_owned(),
            Self::Medium => tr!("Backlight medium").to_owned(),
            Self::High => tr!("Backlight high").to_owned(),
            Self::Level(number) => tr!("Backlight level {number}", number),
            Self::Number(number) => tr!("Backlight {number}", number),
        }
    }
}

/// The choices for a LED with `max` brightness steps, with their levels: named steps up to three
/// levels, numbered steps up to six, and four evenly spread steps for finer LEDs.
fn keyboard_steps(max: u32) -> Vec<(u32, Step)> {
    match max {
        0 => vec![(0, Step::Off)],
        1 => vec![(0, Step::Off), (1, Step::On)],
        // Two lit steps, as on the 82RG: they are named by number.
        2 => vec![(0, Step::Off), (1, Step::Level(1)), (2, Step::Level(2))],
        4..=6 => std::iter::once((0, Step::Off))
            .chain((1..=max).map(|l| (l, Step::Number(l))))
            .collect(),
        _ => vec![
            (0, Step::Off),
            (max / 3, Step::Low),
            (max * 2 / 3, Step::Medium),
            (max, Step::High),
        ],
    }
}

/// Segments of the keyboard-backlight control, as (level, label).
pub fn keyboard_levels(max: u32) -> Vec<(u32, String)> {
    let steps = keyboard_steps(max).into_iter();
    steps.map(|(level, step)| (level, step.name())).collect()
}

/// Index of the segment closest to `level` in [`keyboard_levels`].
pub fn keyboard_level_index<T>(levels: &[(u32, T)], level: u32) -> Option<usize> {
    levels
        .iter()
        .enumerate()
        .min_by_key(|(_, (l, _))| l.abs_diff(level))
        .map(|(i, _)| i)
}

/// Shortcut caption for the Lighting card ("Backlight low").
pub fn keyboard_level(level: u32, max: u32) -> String {
    let steps = keyboard_steps(max);
    let step = keyboard_level_index(&steps, level).map(|i| steps[i].1);
    step.unwrap_or(Step::Number(level)).caption()
}

/// Under the link “Macros”: how many keys have a macro.
pub fn macros_assigned(n: u32) -> String {
    trn!(n, "{n} key assigned", "{n} keys assigned")
}

/// Under the link “Game tools”.
pub fn games_detected(n: u32) -> String {
    trn!(n, "{n} game detected", "{n} games detected")
}

/// Badge on the link “Firmware updates”: how many updates there are. At most about 14 letters.
pub fn updates_available(n: u32) -> String {
    trn!(n, "{n} available", "{n} available")
}

/// Under “GPU mode”. {mode} is the mode’s name: “Hybrid”.
pub fn gpu_mode_caption(mode: &str) -> String {
    tr!("{mode} · switching may need a restart", mode)
}

/// Under “GPU mode”. {mode} is the name of the one in use, {next} that of the one after a restart.
pub fn gpu_mode_pending(mode: &str, next: &str) -> String {
    tr!("{mode} · {next} after restart", mode, next)
}

/// Under “GPU mode”. {mode} is the mode’s name: “Hybrid”.
// The last change failed, so the next start may use another mode.
pub fn gpu_mode_unconfirmed(mode: &str) -> String {
    tr!("{mode} · last change not confirmed", mode)
}

/// Under “GPU mode”. {mode} is the mode’s name: “Hybrid”.
pub fn gpu_mode_fixed(mode: &str) -> String {
    tr!("{mode} · switching isn’t available on this laptop", mode)
}

/// Under “Thermal mode”: the laptop runs another one than the selected one. {mode} is its name.
pub fn running_as(mode: ThermalMode) -> String {
    tr!("Running as {mode} right now", mode = mode_name(mode))
}

#[cfg(test)]
mod tests {
    use legion_control_core::ControlError;

    use super::*;
    use crate::i18n::tests::in_pseudo;

    /// The CPU's tile: clock and load, and where the service reports it what the package draws,
    /// as the GPU's tile has them.
    #[test]
    fn the_cpu_tile_with_and_without_the_power() {
        assert_eq!(
            cpu_detail(Some(4.523), Some(27.0), None),
            "4.52 GHz · 27 % load"
        );
        assert_eq!(
            cpu_detail(Some(4.523), Some(27.0), Some(38)),
            "4.52 GHz · 27 % · 38 W"
        );
        assert_eq!(cpu_detail(None, None, Some(5)), "5 W");
        assert_eq!(cpu_detail(None, None, None), "");
    }

    #[test]
    fn groups_thousands_like_the_design() {
        assert_eq!(thousands(950), "950");
        assert_eq!(thousands(1410), "1 410");
        assert_eq!(thousands(1_000_000), "1 000 000");
    }

    #[test]
    fn keyboard_segments_follow_the_led() {
        let labels = |max| {
            keyboard_levels(max)
                .into_iter()
                .map(|(_, n)| n)
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(1), ["Off", "On"]);
        assert_eq!(labels(2), ["Off", "Level 1", "Level 2"]);
        assert_eq!(labels(5), ["Off", "1", "2", "3", "4", "5"]);
        let fine = keyboard_levels(255);
        assert_eq!(
            fine.iter().map(|(l, _)| *l).collect::<Vec<_>>(),
            [0, 85, 170, 255]
        );
        assert_eq!(keyboard_level_index(&fine, 100), Some(1));
        assert_eq!(keyboard_level(1, 1), "Backlight on");
        assert_eq!(keyboard_level(1, 2), "Backlight level 1");
    }

    #[test]
    fn the_dashboard_names_the_chosen_interval() {
        let sub = |secs| sub_dashboard(Duration::from_secs(secs));
        assert_eq!(
            sub(1),
            "How your laptop is doing right now · updates every second"
        );
        assert_eq!(
            sub(5),
            "How your laptop is doing right now · updates every 5 seconds"
        );
    }

    #[test]
    fn the_power_source_is_never_guessed() {
        assert_eq!(
            power_badge(Adapter::Full, Some(87)),
            "Plugged in · full-power adapter"
        );
        assert_eq!(power_badge(Adapter::Battery, Some(64)), "On battery · 64 %");
        assert_eq!(power_badge(Adapter::Battery, None), "On battery");
        let detail = |adapter| power_detail(adapter, Some(41.0));
        assert_eq!(
            detail(Some(Adapter::Battery)),
            "On battery · drawing 41.0 W"
        );
        assert_eq!(
            detail(Some(Adapter::Limited)),
            "Plugged in · weaker charger"
        );
        assert_eq!(detail(Some(Adapter::Plugged)), "Plugged in");
        assert_eq!(detail(None), "Power source unknown");
    }

    #[test]
    fn the_services_reasons_are_known() {
        let refused = |text: &str| failure(&Failure::Refused(text.into()));
        let english = format!("not supported: {}", SERVICE_REASONS[0]);
        assert_eq!(refused(&english), english);
        let odd = "The name is not activatable";
        assert_eq!(refused(odd), odd);
        in_pseudo(|| {
            assert_eq!(refused(&english).matches('[').count(), 2, "both parts");
            let unknown = refused("not supported: Fn lock");
            assert!(unknown.starts_with('[') && unknown.contains("Fn lock"));
            assert_eq!(refused(odd), odd);
        });
        // The whole message when Custom can't be entered: a failure in a failure.
        let io = |reason: &str| ControlError::Io(reason.into()).to_string();
        let custom = |why: &str| {
            io(&format!(
                "entering Custom failed ({}); reverted to Balanced",
                io(why)
            ))
        };
        let inactive = custom("the firmware does not report Custom as active after the switch");
        assert_eq!(refused(&inactive), inactive);
        in_pseudo(|| {
            let whole = refused(&inactive);
            assert_eq!(whole.matches('[').count(), 4, "{whole}");
            assert!(!whole.contains("failed") && !whole.contains("active"));
            assert!(refused(&custom("cannot read X")).contains("cannot read X"));
        });
        // Word for word as in its source, where a text may go on in the next line.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../legion-controld/src/");
        let files = ["setter.rs", "firmware/mod.rs", "gpu/mux.rs"];
        let source = files.map(|f| std::fs::read_to_string(format!("{dir}{f}")).unwrap());
        let source: Vec<&str> = source
            .iter()
            .flat_map(|s| s.lines())
            .map(str::trim)
            .collect();
        let source = source.join("\n").replace("\\\n", "");
        for reason in SERVICE_REASONS {
            assert!(source.contains(&format!("\"{reason}\"")), "{reason}");
        }
        for part in [
            "\"entering Custom failed ({err}); {reverted}\"",
            "\"reverted to Balanced\"",
        ] {
            assert!(source.contains(part), "{part}");
        }
    }

    #[test]
    fn formats_durations() {
        assert_eq!(full_in(25), "Full in about 25 min");
        assert_eq!(time_left(190), "About 3 h 10 min left");
    }
}
