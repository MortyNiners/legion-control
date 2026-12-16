//! The texts of the Performance & cooling page. Shared phrases (mode names, "Unavailable · …", the
//! read-only tooltip) come from `crate::strings`.
//!
//! Translators: Performance & cooling page

use legion_control_core::{PowerSource, ThermalMode};

use super::view::HoldCause;
pub use crate::strings::{EC_TIP, MODE_UNKNOWN, NEEDS_FULL_ADAPTER, PREPARING_CUSTOM};
use crate::{
    data::details::FanControl,
    i18n::{self, texts, tr},
    strings::{self as app, mode_name, thousands},
};

// ---- header ----
texts! {
    /// Badge next to the page's title. “Performance” is a thermal mode. At most about 50 letters.
    pub const BADGE_LIMITED_ADAPTER: &str = "Plugged in · weaker charger · Performance may wait";
    /// Badge next to the page's title. “Performance” is a thermal mode. At most about 50 letters.
    pub const BADGE_ON_BATTERY: &str = "On battery · Performance may wait for the charger";
}

// ---- thermal mode ----

/// Under the name of a thermal mode: what it does. `tested`: the project tested this laptop, which is
/// known to keep Performance waiting on battery.
pub fn mode_description(mode: ThermalMode, tested: bool) -> &'static str {
    match mode {
        ThermalMode::Quiet => tr!("Low power and noise. Performance is limited."),
        ThermalMode::Balanced => tr!("A balance between performance and noise."),
        ThermalMode::Performance if tested => {
            tr!("Maximum performance, faster fans. Some features need the charger.")
        }
        ThermalMode::Performance => tr!("Maximum performance, faster fans."),
        ThermalMode::Custom => tr!("Uses the limits and fan curve you set below."),
    }
}

/// Right of the heading “Thermal mode”. {mode} is the name of one. Fn+Q: keys.
pub fn selected_mode(mode: ThermalMode) -> String {
    tr!(
        "Selected: {mode} · Fn+Q also switches modes",
        mode = mode_name(mode)
    )
}

/// Right of the heading “Thermal mode”: the laptop doesn’t run the selected mode yet. {mode} and
/// {running} are names of thermal modes.
pub fn selected_running(mode: ThermalMode, running: Option<ThermalMode>) -> String {
    let mode = mode_name(mode);
    match running {
        Some(running) => tr!(
            "Selected: {mode} · running {running}",
            mode,
            running = mode_name(running)
        ),
        None => tr!("Selected: {mode} · waiting", mode),
    }
}

/// Right of the heading “Thermal mode”. {mode} is the name of one.
pub fn switching_to(mode: ThermalMode) -> String {
    tr!("Switching to {mode}…", mode = mode_name(mode))
}

texts! {
    /// Tooltip. “Performance” is a thermal mode.
    // Of the "Selected" line, when the kernel module does not report the running mode.
    pub const EFFECTIVE_UNKNOWN: &str = "Running mode: not reported by the kernel module. The \
         firmware can hold a mode back, e.g. Performance on battery.";

    /// Tooltip. “Custom” and “Balanced” are thermal modes.
    pub const NEEDS_FULL_ADAPTER_DETAIL: &str = "Custom mode needs the full-power adapter. On battery \
         or a weaker charger the firmware only keeps it waiting and runs Balanced.";
    /// Tooltip. “Custom” and “Balanced” are thermal modes.
    // Custom through the standard drivers (lenovo-wmi-other), which the service leaves on battery.
    pub const NEEDS_FULL_ADAPTER_DETAIL_MAINLINE: &str = "Custom mode needs the full-power adapter. \
         On battery the app switches to Balanced, and Custom mode has to be chosen again.";
    /// Tooltip. “Custom” is a thermal mode. Limit slots: where the firmware keeps the limits.
    // In the words of the service: `read::CUSTOM_MODE_REASON`.
    pub const CUSTOM_NOT_PREPARED: &str = "Custom mode needs the firmware CPU/GPU limit slots to be \
         initialised first (they are 0 after boot, which would give the GPU a 0 °C target); the loaded \
         kernel module cannot do that initialisation";
    /// After “Unavailable · ”.
    pub const NOT_SUPPORTED: &str = "not supported on this laptop";
    /// After a text such as “Custom waits for the charger: …”.
    const LIMITS_KEPT: &str = "Your limits and fan curve are kept and applied when it switches back.";
}

/// Message while the laptop runs another thermal mode than the selected one. {selected} and {running}
/// are names of thermal modes. The adapter that came with the laptop is meant.
pub fn held_back(selected: ThermalMode, running: Option<ThermalMode>, cause: HoldCause) -> String {
    let custom = selected == ThermalMode::Custom;
    let selected = mode_name(selected);
    let text = match (cause, running.map(mode_name)) {
        (HoldCause::Battery, Some(running)) => tr!(
            "{selected} waits for the charger: on battery the firmware runs {running} until the \
             full-power adapter is connected.",
            selected,
            running
        ),
        (HoldCause::Battery, None) => tr!(
            "{selected} waits for the charger: on battery the firmware runs a lower mode until the \
             full-power adapter is connected.",
            selected
        ),
        (HoldCause::LimitedAdapter, Some(running)) => tr!(
            "{selected} waits for the full-power adapter: with this charger the firmware runs \
             {running}.",
            selected,
            running
        ),
        (HoldCause::LimitedAdapter, None) => tr!(
            "{selected} waits for the full-power adapter: with this charger the firmware runs a \
             lower mode.",
            selected
        ),
        (HoldCause::Unknown, Some(running)) => tr!(
            "The firmware runs {running} for now; {selected} resumes once the full-power adapter is \
             connected.",
            selected,
            running
        ),
        (HoldCause::Unknown, None) => tr!(
            "The firmware runs a lower mode for now; {selected} resumes once the full-power adapter \
             is connected.",
            selected
        ),
    };
    if custom {
        app::sentences(&text, LIMITS_KEPT())
    } else {
        text
    }
}

texts! {
    /// Setting: the power mode of the GNOME desktop and the thermal mode are always the same.
    pub const SYNC_TITLE: &str = "Sync with the system power profile";
    /// Tooltip of “Always in sync”: the two settings. power-profiles-daemon is the name of a program.
    pub const SYNC_TIP: &str = "power-profiles-daemon keeps them the same, whichever you change";
    /// Switch. “Mode”: the thermal mode.
    pub const AUTO_TITLE: &str = "Switch mode when the charger is connected or removed";
    /// Under that switch. The situations: plugged in and on battery.
    pub const AUTO_OFF: &str = "Pick a mode for each situation";
    /// Under that switch.
    pub const AUTO_ON: &str = "Switches a few seconds after each change. A mode you pick yourself \
         stays until the next one.";
    /// Under that switch, when Custom is chosen. “Custom” and “Performance” are thermal modes.
    pub const AUTO_CUSTOM: &str =
        "Custom needs the full-power adapter; with any other charger it’s Performance.";
    /// After “Unavailable · ”.
    pub const AUTO_OLD_SERVICE: &str = "the system service is older than this app";
}

/// Above a list of the thermal modes: the one for this situation.
pub fn auto_source(source: PowerSource) -> &'static str {
    match source {
        PowerSource::PluggedIn => app::PLUGGED_IN(),
        PowerSource::Battery => app::ON_BATTERY(),
    }
}

/// Tooltip of a list of the thermal modes: choosing another one does not switch now.
pub fn auto_list_tip(source: PowerSource) -> &'static str {
    match source {
        PowerSource::PluggedIn => tr!("A new choice applies the next time you connect the charger"),
        PowerSource::Battery => tr!("A new choice applies the next time you remove the charger"),
    }
}

texts! {
    /// Badge of a feature that this version of the app does not have.
    pub const COMING_LATER: &str = "Coming in a later version";
}

// ---- custom mode ----
texts! {
    /// Heading above the sliders. “Custom” is a thermal mode: your own limits.
    pub const CUSTOM_TITLE: &str = "Custom mode";
    /// Warning.
    pub const RISK_TITLE: &str = "Changing these limits can overheat or damage your laptop";
    /// Under that warning. Ticks: short lines on the sliders. “Quiet” and “Balanced” are thermal modes.
    pub const RISK_BODY: &str = "You use them at your own risk. Ranges come from the firmware; \
         the tall tick marks the default, the small ticks mark Quiet and Balanced.";
    pub const LOCK_TITLE: &str = "These limits only apply in Custom mode.";
    /// Under “These limits only apply in Custom mode.”, and tooltip while the laptop switches to it. Boot: the
    /// laptop starts. Limit slots: where the firmware keeps the limits.
    pub const LOCK_FIRST_ENTRY: &str = "The first switch after a boot sets up the firmware’s empty \
         limit slots; it takes a second or two.";
    /// Button. “Custom” is a thermal mode.
    pub const SWITCH_TO_CUSTOM: &str = "Switch to Custom";
    /// That button after a click.
    pub const PREPARING: &str = "Preparing…";
    /// Under the sliders. “Performance” and “Custom” are thermal modes.
    // Measured on the 82RG: with the same sustained CPU load, Performance drew 36–47 W and Custom
    // with these defaults 55–64 W at 100 °C.
    pub const CUSTOM_FOOTER: &str = "Changes apply when you release a slider and survive restarts \
         and resume from sleep. Defaults are the firmware’s Performance limits, but under long \
         loads Custom draws more power and runs hotter than Performance mode.";
    /// Under the sliders. “Custom” is a thermal mode.
    // Custom through the standard drivers (lenovo-wmi-other): the defaults are its own values.
    pub const CUSTOM_FOOTER_MAINLINE: &str = "Changes apply when you release a slider and are used \
         again whenever Custom mode is chosen. Defaults are the firmware’s own values for Custom \
         mode.";
    /// Button.
    pub const RESET_DEFAULTS: &str = "Reset to defaults";
    /// Tooltip of that button.
    pub const RESET_NOTHING: &str = "Every limit is at its default already.";
    /// Tooltip of that button. “Performance” and “Custom” are thermal modes. The hardware profile is the
    /// app's list of what this laptop can do.
    const RESET_TIP: &str = "Sets every limit to the firmware’s Performance value, the one entering \
         Custom applies (from the hardware profile of this model).";
    /// Tooltip of a slider.
    pub const LIMIT_NO_DRIVER: &str = "The kernel module does not report this limit: shown with the \
         hardware profile’s range.";
    /// Instead of the sliders, on laptops the app was not tested on.
    pub const NO_PROFILE_TITLE: &str = "Not available on this model yet";
    /// Under “Not available on this model yet”.
    pub const NO_PROFILE_BODY: &str =
        "Power limits and the fan curve are used only on models where they were tested.";
    /// Instead of the sliders, where this laptop's configuration keeps Custom off (another BIOS, another
    /// graphics card, another program). “Custom” is a thermal mode.
    pub const CUSTOM_OFF_TITLE: &str = "Custom mode stays off";
    /// Under “Custom mode stays off”. LenovoLegionLinux is the name of another program and legion_laptop the
    /// name of its kernel module: both stay. “Custom” is a thermal mode.
    pub const CUSTOM_OFF_CONFLICT: &str = "The LenovoLegionLinux kernel module (legion_laptop) is \
         in use on this laptop and changes the same settings. Custom mode, power limits and the fan \
         curve stay off while it is.";
}

// The temperature watchdog left Custom mode (Custom through the standard drivers).
texts! {
    /// Warning; also after “Unavailable · ” on the card of Custom mode and after “Custom
    /// unavailable · ” on the Dashboard: the app left Custom mode because the CPU’s temperature
    /// can’t be read. “Custom” and “Balanced” are thermal modes.
    pub const WARNING_LEFT_CUSTOM_NO_SENSOR: &str =
        "Custom mode left for Balanced · the CPU temperature can’t be read";
    /// Under the warning “Custom mode left for Balanced · CPU at …”, and tooltip of the card of
    /// Custom mode and of the button “Switch to Custom” then. “Custom” and “Balanced” are thermal
    /// modes.
    pub const WARNING_BODY_MAINLINE: &str = "In Custom mode the CPU stayed at least 5 °C above its \
         temperature limit for 5 seconds, so the app switched to Balanced. Custom mode can be \
         chosen again once the CPU is below 85 °C.";
    /// Under “Custom mode left for Balanced · the CPU temperature can’t be read”, and tooltip of the
    /// card of Custom mode and of the button “Switch to Custom” then. “Custom” and “Balanced” are
    /// thermal modes.
    pub const WARNING_BODY_MAINLINE_NO_SENSOR: &str = "In Custom mode the CPU temperature couldn’t \
         be read for 5 seconds, so the app switched to Balanced. Custom mode can be chosen again \
         once it can be read and is below 85 °C.";
}

/// Warning; also after “Unavailable · ” on the card of Custom mode and after “Custom unavailable · ”
/// on the Dashboard: the app left Custom mode because the CPU was too hot. “Custom” and “Balanced”
/// are thermal modes. {temperature} is “97 °C”.
pub fn warning_left_custom(celsius: f64) -> String {
    tr!(
        "Custom mode left for Balanced · CPU at {temperature}",
        temperature = app::celsius(celsius)
    )
}

/// Tooltip of the button “Reset to defaults”, a sentence after another. The stock modes are those that
/// the laptop came with: Quiet, Balanced and Performance. {limits} are names of sliders, such as “CPU
/// peak power limit”.
pub fn reset_tip(differing: &[&str]) -> String {
    if differing.is_empty() {
        return RESET_TIP().to_owned();
    }
    let differ = tr!(
        "Where the stock modes differ from the firmware table ({limits}), the slider’s tooltip gives \
         both values.",
        limits = app::commas(differing)
    );
    app::sentences(RESET_TIP(), &differ)
}

texts! {
    /// Before three buttons named after the thermal modes Quiet, Balanced and Performance; each sets the
    /// limits below to that mode's values. At most about 20 letters.
    pub const START_FROM: &str = "Start from";
}

/// Tooltip of such a button. {mode} is “Quiet”, “Balanced” or “Performance”, a thermal mode as the laptop
/// came with it; “Custom” is a thermal mode too. {limits} are names of sliders, such as “GPU temperature
/// limit”.
// `nothing`: every limit has that value already.
pub fn start_from_tip(mode: ThermalMode, outside: &[&str], nothing: bool) -> String {
    let mut tip = tr!(
        "Sets the limits to the values of {mode} mode, which the ticks under the sliders show.",
        mode = mode_name(mode)
    );
    if !outside.is_empty() {
        let left = tr!(
            "Outside the Custom range, so left as they are: {limits}.",
            limits = app::commas(outside)
        );
        tip = app::sentences(&tip, &left);
    }
    if nothing {
        // Translators: After the first sentence, when the button has nothing left to change.
        tip = app::sentences(&tip, tr!("Every limit has this value already."));
    }
    tip
}

/// Tooltip and name of the small button beside a slider's number, while the slider is not at its
/// default: it sets the default again. {value} is “85 W” or “87 °C”.
pub fn reset_limit(value: &str) -> String {
    tr!("Back to the default, {value}", value)
}

/// Under the slider “CPU short-term power limit” while it is lower than the CPU long-term power limit.
/// {value} is the long-term limit, such as “85 W”.
pub fn below_long_term(value: &str) -> String {
    tr!(
        "Below the long-term limit of {value}: under long loads the CPU stays at this lower limit.",
        value
    )
}

/// Name of a slider.
// By its stable key from the hardware profile.
pub fn slider_name(key: &str) -> &str {
    match key {
        "cpu-long-term" => tr!("CPU long-term power limit"),
        "cpu-short-term" => tr!("CPU short-term power limit"),
        "cpu-peak" => tr!("CPU peak power limit"),
        "cpu-cross-load" => tr!("CPU limit under combined CPU+GPU load"),
        "cpu-temp-limit" => tr!("CPU temperature limit"),
        // Translators: cTGP is NVIDIA’s short name for it and stays.
        "gpu-ctgp" => tr!("GPU configurable power (cTGP)"),
        // Translators: Dynamic Boost is NVIDIA’s name for it and stays.
        "gpu-dynamic-boost" => tr!("GPU Dynamic Boost"),
        "gpu-temp-limit" => tr!("GPU temperature limit"),
        other => other,
    }
}

/// Tooltip of a slider's question mark.
pub fn slider_help(key: &str) -> &'static str {
    match key {
        "cpu-long-term" => tr!("Sustained power the CPU may draw under long loads."),
        "cpu-short-term" => tr!("Power allowed for bursts of a few seconds."),
        "cpu-peak" => tr!("Highest instant power the CPU may reach."),
        "cpu-cross-load" => tr!("CPU power when the GPU is also busy, as in most games."),
        "cpu-temp-limit" => tr!("The CPU slows down above this temperature."),
        "gpu-ctgp" => tr!("Power added on top of the GPU’s base power budget."),
        "gpu-dynamic-boost" => tr!("Extra power moved between CPU and GPU when one is idle."),
        "gpu-temp-limit" => tr!("The GPU slows down above this temperature."),
        _ => "",
    }
}

/// Name of a slider's question mark, for screen readers. {name} is the slider's, such as “CPU peak power
/// limit”.
pub fn about(name: &str) -> String {
    tr!("About {name}", name)
}

/// Under the slider “GPU configurable power (cTGP)”. {power} is "115 W". Offset: what the firmware adds.
pub fn ctgp_note(base_w: u32) -> String {
    tr!(
        "Shown as the GPU’s {power} base plus the offset the firmware allows.",
        power = app::watts(base_w.into(), 0)
    )
}

/// Under a slider. “Stock Performance” is the thermal mode as the laptop came with it. The values are
/// "20 W" or "87 °C".
// Dynamic Boost: its stock Performance value is above what Custom allows.
pub fn above_custom_note(stock: &str, max: &str) -> String {
    tr!(
        "Stock Performance uses {stock}; in Custom the reported maximum is {max}.",
        stock,
        max
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Watts,
    Celsius,
}

impl Unit {
    /// Right of a field for a number. At most about 4 letters.
    pub fn name(self) -> &'static str {
        match self {
            Self::Watts => tr!("unit" | "W"),
            Self::Celsius => tr!("unit" | "°C"),
        }
    }

    // `value` can have a sign in front: "+10 W".
    pub fn with(self, value: &str) -> String {
        match self {
            Self::Watts => tr!("{value} W", value),
            Self::Celsius => tr!("{value} °C", value),
        }
    }
}

/// Under a slider: its default value, such as "85 W" or "125 W (+10)".
pub fn default_caption(value: &str, offset: Option<u32>, changed: bool) -> String {
    let value = match offset {
        Some(offset) => format!("{value} (+{offset})"),
        None => value.to_owned(),
    };
    if changed {
        // Translators: The slider is not at its default value. At most about 30 letters with the value.
        tr!("Changed · default {value}", value)
    } else {
        // Translators: At most about 30 letters with the value.
        tr!("Default {value}", value)
    }
}

/// Where a stock value sits against the Custom range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Inside,
    Below,
    Above,
}

/// Tooltip of a slider: the value of a thermal mode that the laptop came with, such as "Quiet 75 °C (below
/// the Custom range)". “Custom” is a thermal mode, too.
pub fn stock_value(mode: ThermalMode, value: &str, placement: Placement) -> String {
    let mode = mode_name(mode);
    match placement {
        Placement::Inside => format!("{mode} {value}"),
        Placement::Below => tr!("{mode} {value} (below the Custom range)", mode, value),
        Placement::Above => tr!("{mode} {value} (above the Custom range)", mode, value),
    }
}

/// Tooltip of a slider: its tall line. {value} is "85 W". “Performance” and “Custom” are thermal modes.
pub fn default_tick(value: &str) -> String {
    tr!(
        "Tall tick: default {value}, the firmware’s Performance value; entering Custom applies it.",
        value
    )
}

/// Tooltip of a slider: its tall line. {value} and {table} are like "15 W". “Performance” and “Custom”
/// are thermal modes; the row is that of the firmware's table.
// The firmware's Performance value is outside the Custom range.
pub fn default_tick_capped(value: &str, table: &str) -> String {
    tr!(
        "Tall tick: default {value}, the Custom maximum; the firmware’s Performance row lists {table}.",
        value,
        table
    )
}

/// Tooltip of a slider: {mode} is a thermal mode, {table} and {applied} are like "85 W". The stock mode
/// is the one that the laptop came with.
// The stock mode applies something else than the firmware table lists.
pub fn table_differs(mode: ThermalMode, table: &str, applied: &str, on_ac: bool) -> String {
    let mode = mode_name(mode);
    if on_ac {
        tr!(
            // Translators: “On AC”: plugged in.
            "{mode}: {table} in the firmware table, {applied} applied on AC.",
            mode,
            table,
            applied
        )
    } else {
        tr!(
            "{mode}: {table} in the firmware table, {applied} applied by the stock mode.",
            mode,
            table,
            applied
        )
    }
}

// ---- fans ----
texts! {
    /// Above the speed of the fan.
    pub const CPU_FAN: &str = "CPU fan";
    /// Above the speed of the fan.
    pub const GPU_FAN: &str = "GPU fan";
    /// Above its value.
    pub const CPU_TEMP: &str = "CPU temperature";
    /// Above its value.
    pub const GPU_TEMP: &str = "GPU temperature";
    /// Under the speed of a fan: revolutions per minute. More than about 10 letters take two lines.
    pub const RPM: &str = "RPM";
    /// Instead of the GPU's temperature. “dGPU” (dedicated GPU) stays. More than about 18 letters take two
    /// lines.
    pub const GPU_SLEEPING: &str = "dGPU sleeping";
    /// Instead of the GPU's temperature. “dGPU” (dedicated GPU) stays. More than about 18 letters take two
    /// lines.
    pub const GPU_OFF: &str = "dGPU off";
    /// Instead of the speed of a fan. More than about 24 letters take two lines.
    pub const NO_DRIVER: &str = "driver not loaded";
    /// Tooltip of a temperature.
    pub const CPU_TEMP_SOC_TIP: &str = "From the processor’s own sensor";
}

/// Under the heading “Fans”: what decides how fast they turn right now, so that loud fans have a
/// reason. Short; more than about 45 letters take two lines.
// `UiModel::fan_control`, as the Dashboard's “Controlled by”.
pub fn fan_control(control: FanControl) -> &'static str {
    match control {
        // Translators: The fans follow the firmware's own curve for the thermal mode.
        FanControl::Automatic => tr!("Firmware curve in control"),
        // Translators: The fan curve below, which the user drew. “Custom” is a thermal mode.
        FanControl::Curve => tr!("Your fan curve in control (Custom mode)"),
        // Translators: The fans run at full speed because the switch “Fans at full speed”, below this
        // line, is on.
        FanControl::FullSpeed => tr!("Full speed · the switch below is on"),
        // Translators: The watchdog is the part of the app that turns the fans up when the laptop is
        // too hot.
        FanControl::Watchdog => tr!("Full speed · temperature watchdog"),
    }
}

// ---- fan curve ----
// A chart: how fast the fans run at which temperature.
texts! {
    /// Under the heading “Fan curve”. Level: one of ten speeds of the fans.
    pub const CURVE_SUB: &str = "One curve for both fans, in levels. Drag a point up or down; arrow \
         keys move the focused point by one level.";
    /// Tooltip of the button “Apply curve”. “Custom” is a thermal mode.
    pub const APPLY_CURVE_TIP: &str = "The curve is used while Custom mode runs. If the CPU or GPU \
         stays at 95 °C or more for 5 seconds, the fans are forced to full speed until both are below \
         85 °C.";
    /// What the vertical axis of the chart shows (tooltip). RPM: revolutions per minute.
    pub const CURVE_LEGEND_Y: &str =
        "Fan level and its target speed in RPM (CPU fan / GPU fan where they differ)";
    /// What the horizontal axis of the chart shows (tooltip).
    pub const CURVE_LEGEND_X: &str =
        "The CPU and GPU temperatures at which each step applies, fixed by the firmware";
    /// For screen readers: the arrow keys.
    const CURVE_KEYS: &str = "Left and right choose a point, up and down change its level by one.";
    /// Before a choice between “Silent”, “Balanced” and “Aggressive”: ready-made fan curves.
    pub const PRESET: &str = "fan curve" | "Preset";
    /// A ready-made fan curve. Up to about 12 letters keep the choices in one row.
    pub const PRESET_SILENT: &str = "fan curve" | "Silent";
    /// A ready-made fan curve. Up to about 12 letters keep the choices in one row.
    pub const PRESET_BALANCED: &str = "fan curve" | "Balanced";
    /// A ready-made fan curve. Up to about 12 letters keep the choices in one row.
    pub const PRESET_AGGRESSIVE: &str = "fan curve" | "Aggressive";
    /// Button next to “Apply curve”.
    pub const RESET: &str = "fan curve" | "Reset";
    /// Tooltip of the button “Reset”.
    pub const RESET_CURVE_TIP: &str = "Back to the curve that was applied last";
    /// Button.
    pub const APPLY_CURVE: &str = "Apply curve";

    /// Under the chart.
    pub const CURVE_NO_DRIVER: &str = "The kernel module does not offer the fan curve";
    /// Under the chart.
    pub const CURVE_LOCKED: &str = "Locked while the fans are forced to full speed";
    /// Under the chart: the state of the curve.
    pub const CURVE_IN_USE: &str = "Applied · in use";
    /// Under the chart: the state of the curve. “Custom” is a thermal mode.
    pub const CURVE_SAVED: &str = "Saved · used while Custom mode runs";
    /// Under the chart: the state of the curve.
    // No curve written yet (the firmware's own one can't be read back).
    pub const CURVE_UNKNOWN: &str = "Not applied · the firmware’s curve is unknown";
    /// Under the chart: the state of the curve.
    pub const CURVE_NOT_APPLIED: &str = "Not applied yet";
    /// Under the chart: the state of the curve. “Custom” is a thermal mode.
    pub const CURVE_NOT_APPLIED_SAVED: &str = "Not applied yet · used while Custom mode runs";

    /// Left of a row of temperatures. At most about 8 letters.
    pub const CHART_CPU: &str = "CPU °C";
    /// Left of a row of temperatures. At most about 8 letters.
    pub const CHART_GPU: &str = "GPU °C";
}

/// In the chart, at the current temperatures: {readings} is "CPU 62 °C · GPU 55 °C" or one of them.
pub fn chart_now(readings: &str) -> String {
    tr!("Now {readings}", readings)
}

/// Tooltip in the chart: the speeds of the two fans.
pub fn chart_fans_now(cpu: &str, gpu: &str) -> String {
    tr!("Fans now: CPU {cpu} RPM · GPU {gpu} RPM", cpu, gpu)
}

pub fn chart_sensor(sensor: &str, celsius: f64) -> String {
    format!("{sensor} {}", app::celsius(celsius))
}

/// Tooltip of a point of the curve. Step: which of the ten points; level: how high it is. {rpm} is "2 800"
/// or "3 400 / 3 500".
pub fn chart_point_tip(step: usize, level: u8, rpm: &str, cpu_c: u32, gpu_c: u32) -> String {
    let point = tr!("Step {step} · level {level} · {rpm} RPM", step, level, rpm);
    let (cpu, gpu) = (
        chart_sensor("CPU", cpu_c.into()),
        chart_sensor("GPU", gpu_c.into()),
    );
    format!("{point}\n{cpu} · {gpu}")
}

/// The chart, for screen readers. {levels} is a list of numbers, one for each step; {last} is the number of
/// steps.
pub fn chart_description(levels: &[u8]) -> String {
    let list: Vec<String> = levels.iter().map(u8::to_string).collect();
    let list: Vec<&str> = list.iter().map(String::as_str).collect();
    tr!(
        "Fan curve: levels {levels} for steps 1 to {last}",
        levels = app::commas(&list),
        last = levels.len()
    )
}

/// The chart's axes, for screen readers. {vertical} is “Fan level and its target speed …”, {horizontal} is
/// “The CPU and GPU temperatures …”.
pub fn chart_long_description() -> String {
    let axes = tr!(
        "Up: {vertical}. Across: {horizontal}.",
        vertical = CURVE_LEGEND_Y(),
        horizontal = CURVE_LEGEND_X()
    );
    app::sentences(&axes, CURVE_KEYS())
}

/// In the chart, next to a point: "Level 5 · 2 800 RPM".
pub fn chart_focus(level: u8, rpm: &str) -> String {
    tr!("Level {level} · {rpm} RPM", level, rpm)
}

/// In the chart, in narrow windows: "3.4k" are 3 400 RPM. Use your language's shortest way to say “thousand”.
// One speed when both fans share it, else "CPU / GPU".
pub fn level_rpm(fan1: u32, fan2: u32, compact: bool) -> String {
    let fmt = |v: u32| {
        if compact {
            let value = i18n::decimal(f64::from(v) / 1000.0, 1);
            tr!("{value}k", value)
        } else {
            thousands(u64::from(v))
        }
    };
    if fan1 == fan2 {
        fmt(fan1)
    } else {
        format!("{} / {}", fmt(fan1), fmt(fan2))
    }
}

// ---- fans at full speed ----
texts! {
    /// Switch.
    pub const FULL_SPEED_TITLE: &str = "Fans at full speed";
    pub const FULL_SPEED_SUB: &str = "Maximum cooling, louder";
    /// Under the switch. The watchdog is the part of the app that turns the fans up when the laptop is too
    /// hot.
    pub const FULL_SPEED_HELD: &str =
        "Held on by the temperature watchdog until the CPU and GPU are below 85 °C";
    /// Tooltip of the switch.
    pub const FULL_SPEED_NO_DRIVER: &str = "The kernel module does not offer this switch";
    /// Warning.
    pub const WARNING_NO_SENSOR: &str =
        "Fans forced to full speed · the CPU temperature can’t be read";
    /// Under that warning.
    pub const WARNING_BODY: &str = "With your own limits or fan curve a temperature stayed at 95 °C \
         or more for 5 seconds. The fans return to normal once the CPU and GPU are below 85 °C; \
         until then the fan curve can’t be changed.";

    /// Switch: a thermal mode of other laptops, with higher limits.
    pub const EXTREME_TITLE: &str = "Extreme mode";
    /// Badge of “Extreme mode”.
    pub const EXTREME_BADGE: &str = "Louder, hotter";
    /// Under “Extreme mode”. “Performance” is a thermal mode.
    pub const EXTREME_SUB: &str = "Raises limits beyond Performance. Only while plugged in.";
}

/// Warning. {sensor} is “CPU” or “GPU”, {temperature} is "97 °C".
pub fn warning_hot(sensor: &str, celsius: f64) -> String {
    tr!(
        "Fans forced to full speed · {sensor} at {temperature}",
        sensor,
        temperature = app::celsius(celsius)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_levels_with_both_fans() {
        assert_eq!(level_rpm(4800, 4800, false), "4 800");
        assert_eq!(level_rpm(3400, 3500, false), "3 400 / 3 500");
        assert_eq!(level_rpm(3400, 3500, true), "3.4k / 3.5k");
    }
}
