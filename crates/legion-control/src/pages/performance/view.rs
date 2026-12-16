//! What the page's controls show and send, derived from the [`UiModel`] and the hardware profile.
//! No GTK here, so every rule is unit-tested.
//!
//! Ranges and capabilities come from the daemon (`m.caps`); the static profile is only a fallback
//! for display while the daemon does not run, and for what the firmware does not report (stock
//! values, fan RPM per level, temperature thresholds, the cTGP base).

use legion_control_core::{
    CustomLimit, FAN_CURVE_POINTS, FanCurve, FanCurveLimits, Feature, LimitRange, PowerSource,
    PowerSourceModes, ThermalMode, ThermalWarning, WatchdogAction,
    profile::{HardwareProfile, SliderSpec},
    read,
    support::{self, Case},
};

use super::{stock, strings as s};
use crate::{
    data::{Adapter, Command, OutsideMode, UiModel, desktop::AdaptiveLine},
    refresh, strings,
};

/// Mode byte of the curves the editor writes (the firmware's default table selector; the editor
/// offers no other).
pub const CURVE_MODE: u8 = 2;

pub type Levels = [u8; FAN_CURVE_POINTS];

// ---------------------------------------------------------------------------------------------
// Thermal mode

/// Why something cannot be used: a short line for the card, a longer tooltip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reason {
    pub short: String,
    pub detail: String,
}

/// Why Custom cannot be chosen right now; `None` when it can.
pub fn custom_reason(m: &UiModel) -> Option<Reason> {
    // The watchdog left Custom for Balanced (Custom through lenovo-wmi-other): not again until it
    // releases.
    if let Some(w) = m.custom_held() {
        return Some(Reason {
            short: warning_title(w),
            detail: warning_body(w).to_owned(),
        });
    }
    if !m.thermal_mode_selectable(ThermalMode::Custom) {
        let entry = |value: Option<&str>| {
            m.caps
                .unavailable
                .iter()
                .find(|u| u.feature == Feature::ThermalMode && u.value.as_deref() == value)
        };
        // Its own reason, else why there are no thermal modes at all (an old kernel, say).
        let code = entry(Some(ThermalMode::Custom.as_profile()))
            .or_else(|| entry(None))
            .map_or(read::CODE_UNSAFE_NOT_IMPLEMENTED, |u| &u.code);
        let short = m
            .thermal_mode_unavailable(ThermalMode::Custom)
            .unwrap_or_else(|| strings::unavailable_reason(code, read::CUSTOM_MODE_REASON));
        let detail = if code == read::CODE_UNSAFE_NOT_IMPLEMENTED {
            s::CUSTOM_NOT_PREPARED().to_owned()
        } else {
            strings::unavailable(&short)
        };
        return Some(Reason { short, detail });
    }
    (!m.custom_adapter_ok()).then(|| Reason {
        short: s::NEEDS_FULL_ADAPTER().to_owned(),
        detail: if m.caps.mainline_custom {
            s::NEEDS_FULL_ADAPTER_DETAIL_MAINLINE()
        } else {
            s::NEEDS_FULL_ADAPTER_DETAIL()
        }
        .to_owned(),
    })
}

fn thermal_pending(m: &UiModel) -> Option<ThermalMode> {
    m.pending.iter().rev().find_map(|c| match c {
        Command::SetThermalMode(x) => Some(*x),
        _ => None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldCause {
    Battery,
    LimitedAdapter,
    Unknown,
}

/// The selected mode is held back by the firmware: it runs `running` instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldBack {
    pub selected: ThermalMode,
    pub running: Option<ThermalMode>,
    pub cause: HoldCause,
}

/// Selected ≠ effective (Performance or Custom on battery / a weaker charger). Nothing while a
/// mode change is in flight. Without the running mode (no kernel module) it is the tested
/// laptop's knowledge, so only where there is a hardware profile.
pub fn held_back(m: &UiModel) -> Option<HeldBack> {
    if thermal_pending(m).is_some() {
        return None;
    }
    let selected = m.settings.thermal_mode?;
    let running = m.settings.effective_thermal_mode;
    let held = match running {
        Some(running) => running != selected,
        // Kernel without the effective mode: on battery these two are known to wait on the
        // tested laptop.
        None => {
            m.profile().is_some()
                && m.power.ac_online == Some(false)
                && matches!(selected, ThermalMode::Performance | ThermalMode::Custom)
        }
    };
    let cause = match m.adapter() {
        Some(Adapter::Battery) => HoldCause::Battery,
        Some(Adapter::Limited) => HoldCause::LimitedAdapter,
        _ => HoldCause::Unknown,
    };
    held.then_some(HeldBack {
        selected,
        running,
        cause,
    })
}

/// The line at the end of the Thermal-mode title row.
pub fn selected_line(m: &UiModel) -> String {
    let mode = m.thermal_mode();
    if m.outside_mode() == Some(OutsideMode::Extreme) {
        return strings::EXTREME_MODE().to_owned();
    }
    match (thermal_pending(m), mode) {
        (Some(ThermalMode::Custom), _) if m.custom_preparing() => s::PREPARING_CUSTOM().to_owned(),
        (Some(p), _) if Some(p) != m.settings.thermal_mode => s::switching_to(p),
        (_, Some(md)) => match held_back(m) {
            Some(h) => s::selected_running(md, h.running),
            None => s::selected_mode(md),
        },
        // No thermal mode at all: why (a kernel before 6.17, say).
        (_, None) => m.thermal_modes_missing().map_or_else(
            || s::MODE_UNKNOWN().to_owned(),
            |r| strings::unavailable(&r),
        ),
    }
}

/// Why the Custom card shows no limits: the support list keeps Custom, its limits and the fan
/// curve off on this laptop. The card's title and body instead; `None` when it does not.
pub fn custom_off(m: &UiModel) -> Option<(&'static str, String)> {
    let entry = m
        .caps
        .unavailable
        .iter()
        .find(|u| u.feature == Feature::CustomLimits && u.value.is_none())?;
    let case = m.device.support.as_ref().map(support::Support::case);
    let body = match entry.code.as_str() {
        support::CODE_NOT_TESTED => {
            return Some((s::NO_PROFILE_TITLE(), s::NO_PROFILE_BODY().to_owned()));
        }
        support::CODE_OTHER_BIOS => match case {
            Some(case @ Case::OtherBios(_)) => {
                let bios = Some(m.caps.bios_version.as_str()).filter(|b| !b.is_empty());
                strings::case_detail(case, bios)
            }
            _ => strings::custom_unavailable(&strings::unavailable_reason(
                &entry.code,
                &entry.reason,
            )),
        },
        support::CODE_OTHER_GPU => strings::case_detail(Case::OtherGpu, None),
        support::CODE_GPU_NOT_FOUND => strings::case_detail(Case::GpuNotFound, None),
        support::CODE_CONFLICTING_MODULE => s::CUSTOM_OFF_CONFLICT().to_owned(),
        _ => return None,
    };
    Some((s::CUSTOM_OFF_TITLE(), body))
}

// ---------------------------------------------------------------------------------------------
// Thermal mode per power source

/// "Waiting · the power source can’t be read".
fn waiting() -> String {
    strings::adaptive_line(AdaptiveLine::Waiting(refresh::Reason::PowerUnknown))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerModes {
    pub modes: PowerSourceModes,
    pub can_change: bool,
    /// The caption, or why the row cannot be used.
    pub text: Result<String, String>,
    pub tip: Option<&'static str>,
    thermal_modes: Vec<ThermalMode>,
}

impl PowerModes {
    /// The modes to choose from: what the service offers, and the stored one even if it is not
    /// offered right now. Each list starts with its default.
    pub fn offered(&self, source: PowerSource) -> Vec<ThermalMode> {
        use ThermalMode::{Balanced, Custom, Performance, Quiet};
        let order = match source {
            PowerSource::PluggedIn => [Performance, Balanced, Quiet, Custom],
            PowerSource::Battery => [Quiet, Balanced, Performance, Custom],
        };
        order
            .into_iter()
            .filter(|&mode| {
                let offered = source.allows(mode) && self.thermal_modes.contains(&mode);
                offered || self.modes.mode_for(source) == mode
            })
            .collect()
    }
}

pub fn power_modes(m: &UiModel) -> PowerModes {
    let stored = m.power_source_modes();
    let modes = stored.unwrap_or_default();
    let running = m.can_change();
    let missing = if !running {
        // The line under the cards says why nothing can be changed.
        None
    } else if !m.caps.power_source_modes {
        let no_modes = m.unavailable(Feature::ThermalMode, None);
        Some(no_modes.unwrap_or_else(|| s::AUTO_OLD_SERVICE().to_owned()))
    } else {
        stored
            .is_none()
            .then(|| strings::VALUE_UNREADABLE().to_owned())
    };
    let can_change = running && missing.is_none();
    let text = match missing {
        Some(reason) => Err(reason),
        None if modes.enabled && m.settings.power_source.is_none() => Ok(waiting()),
        None => {
            let text = if modes.enabled {
                s::AUTO_ON()
            } else {
                s::AUTO_OFF()
            };
            Ok(match modes.plugged_in {
                ThermalMode::Custom if modes.enabled => strings::sentences(text, s::AUTO_CUSTOM()),
                ThermalMode::Custom => s::AUTO_CUSTOM().to_owned(),
                _ => text.to_owned(),
            })
        }
    };
    PowerModes {
        modes,
        can_change,
        text,
        tip: (!running).then_some(strings::SETTINGS_READ_ONLY()),
        thermal_modes: m.caps.thermal_modes.clone(),
    }
}

// ---------------------------------------------------------------------------------------------
// Custom limits

/// A limit's range: min, max and step in the firmware's unit (cTGP: W offset).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub min: u32,
    pub max: u32,
    pub step: u32,
}

impl From<LimitRange> for Range {
    fn from(r: LimitRange) -> Self {
        Self {
            min: r.min,
            max: r.max,
            step: r.step.max(1),
        }
    }
}

impl Range {
    fn from_spec(spec: &SliderSpec) -> Option<Self> {
        Some(Self {
            min: u32::try_from(spec.min).ok()?,
            max: u32::try_from(spec.max).ok()?,
            step: u32::try_from(spec.step).ok()?.max(1),
        })
    }

    /// The firmware accepts it (in range, on a step).
    pub fn accepts(self, v: u32) -> bool {
        (self.min..=self.max).contains(&v) && (v - self.min).is_multiple_of(self.step)
    }

    /// The nearest value the firmware accepts.
    pub fn snap(self, v: f64) -> u32 {
        let top = self.min + (self.max - self.min) / self.step * self.step;
        let steps = ((v - f64::from(self.min)) / f64::from(self.step)).round();
        let snapped = f64::from(self.min) + steps.max(0.0) * f64::from(self.step);
        (snapped as u32).clamp(self.min, top)
    }

    /// Position of `v` along the slider, 0..=1 inside the range.
    pub fn fraction(self, v: f64) -> f64 {
        let span = f64::from(self.max.saturating_sub(self.min)).max(1.0);
        (v - f64::from(self.min)) / span
    }
}

/// The profile's slider for a limit.
pub fn profile_slider(
    profile: Option<&'static HardwareProfile>,
    limit: CustomLimit,
) -> Option<&'static SliderSpec> {
    profile?
        .custom_sliders
        .iter()
        .find(|spec| spec.key == limit.key())
}

pub fn unit(limit: CustomLimit) -> s::Unit {
    match limit {
        CustomLimit::CpuTempLimit | CustomLimit::GpuTempLimit => s::Unit::Celsius,
        _ => s::Unit::Watts,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitView {
    /// Firmware range when the daemon reports one, else the profile's (display only).
    pub range: Option<Range>,
    /// The range is the firmware's.
    pub live: bool,
    pub value: Option<u32>,
    /// What entering Custom applies (the firmware's Performance row, from the profile; else the
    /// firmware's own value for Custom, from lenovo-wmi-other).
    pub default: Option<u32>,
    pub editable: bool,
}

pub fn limit_view(
    m: &UiModel,
    profile: Option<&'static HardwareProfile>,
    limit: CustomLimit,
) -> LimitView {
    let spec = profile_slider(profile, limit);
    let live = m.custom_limit_range(limit).map(Range::from);
    let range = live.or_else(|| spec.and_then(Range::from_spec));
    // The profile's, else the firmware's own (lenovo-wmi-other).
    let default = spec
        .and_then(|s| u32::try_from(s.custom_default).ok())
        .or_else(|| m.custom_limit_default(limit));
    let editable = live.is_some()
        && m.can_change()
        && m.thermal_mode() == Some(ThermalMode::Custom)
        && !m.custom_preparing();
    LimitView {
        range,
        live: live.is_some(),
        value: m.custom_limit(limit).or(default),
        default,
        editable,
    }
}

/// cTGP is an offset above the GPU's base power: shown as base + offset when the base is known.
pub fn shown_value(limit: CustomLimit, v: u32, base_w: Option<u32>) -> String {
    match (limit, base_w) {
        (CustomLimit::GpuCtgp, Some(base)) => (base + v).to_string(),
        (CustomLimit::GpuCtgp, None) => format!("+{v}"),
        _ => v.to_string(),
    }
}

/// The number typed into a limit's field, as the firmware value; `None` when it is not one the
/// firmware accepts (the field then goes back to the current value: never clamped silently).
pub fn parse_entry(
    text: &str,
    limit: CustomLimit,
    range: Range,
    base_w: Option<u32>,
) -> Option<u32> {
    let text = text.trim().trim_end_matches(unit(limit).name()).trim();
    let typed: i64 = text.trim_start_matches('+').parse().ok()?;
    let v = match (limit, base_w) {
        (CustomLimit::GpuCtgp, Some(base)) if !text.starts_with('+') => typed - i64::from(base),
        _ => typed,
    };
    let v = u32::try_from(v).ok()?;
    range.accepts(v).then_some(v)
}

/// "Reset to defaults": the profile's Custom default (the firmware's Performance row) for every
/// limit whose value differs from it and that the firmware accepts.
pub fn reset_commands(m: &UiModel, profile: Option<&'static HardwareProfile>) -> Vec<Command> {
    CustomLimit::ALL
        .into_iter()
        .filter_map(|limit| reset_command(m, profile, limit))
        .collect()
}

/// The reset of one card: its default, where it differs and the firmware accepts it.
pub fn reset_command(
    m: &UiModel,
    profile: Option<&'static HardwareProfile>,
    limit: CustomLimit,
) -> Option<Command> {
    let v = limit_view(m, profile, limit);
    let (range, default) = (v.range.filter(|_| v.live)?, v.default?);
    (range.accepts(default) && v.value != Some(default))
        .then_some(Command::SetCustomLimit(limit, default))
}

/// The stock modes that "Start from" offers, in the order of its buttons.
pub const START_FROM: [ThermalMode; 3] = [
    ThermalMode::Quiet,
    ThermalMode::Balanced,
    ThermalMode::Performance,
];

/// "Start from Quiet / Balanced / Performance": each limit set to the mode's own value, the one of the
/// ticks under the sliders (`stock::values`), exactly and never moved into the range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartFrom {
    /// For the limits whose value differs.
    pub commands: Vec<Command>,
    /// The mode's value is outside the Custom range (or off its steps): left as they are.
    pub outside: Vec<CustomLimit>,
}

/// What "Start from `mode`" sets. `None` without the stock values (no hardware profile, as on every
/// model but the tested one).
pub fn start_from(
    m: &UiModel,
    profile: Option<&'static HardwareProfile>,
    mode: ThermalMode,
) -> Option<StartFrom> {
    let profile = profile?;
    let i = START_FROM.iter().position(|&x| x == mode)?;
    let mut out = StartFrom::default();
    for limit in CustomLimit::ALL {
        let v = limit_view(m, Some(profile), limit);
        let Some(range) = v.range.filter(|_| v.live) else {
            continue;
        };
        let Some(spec) =
            profile_slider(Some(profile), limit).filter(|spec| stock::shown(profile, spec))
        else {
            continue;
        };
        let value = stock::values(profile, spec)[i].value;
        match u32::try_from(value).ok().filter(|&v| range.accepts(v)) {
            Some(value) if v.value != Some(value) => {
                out.commands.push(Command::SetCustomLimit(limit, value));
            }
            Some(_) => {}
            None => out.outside.push(limit),
        }
    }
    Some(out)
}

/// The CPU's short-term power limit set below its long-term one: the long-term value, for the note
/// under the short-term slider.
pub fn short_below_long(m: &UiModel, profile: Option<&'static HardwareProfile>) -> Option<u32> {
    let short = limit_view(m, profile, CustomLimit::CpuShortTerm);
    let long = limit_view(m, profile, CustomLimit::CpuLongTerm);
    short.range.and(long.range)?;
    let (short, long) = (short.value?, long.value?);
    (short < long).then_some(long)
}

// ---------------------------------------------------------------------------------------------
// Fan curve

/// What a curve may contain: the firmware's limits when the daemon reports them (`live`), else
/// the profile's for display.
pub fn curve_limits(
    m: &UiModel,
    profile: Option<&'static HardwareProfile>,
) -> Option<(FanCurveLimits, bool)> {
    m.caps.fan_curve.map(|l| (l, true)).or_else(|| {
        profile.map(|p| {
            (
                FanCurveLimits {
                    min_levels: p.fan_curve.min_levels,
                    max_level: p.fan_curve.levels,
                },
                false,
            )
        })
    })
}

/// The firmware's rules: non-decreasing, every point within [its minimum, the top level].
pub fn curve_valid(levels: &Levels, limits: &FanCurveLimits) -> bool {
    levels.windows(2).all(|w| w[0] <= w[1])
        && levels
            .iter()
            .zip(limits.min_levels)
            .all(|(&l, min)| l >= min.max(1) && l <= limits.max_level)
}

/// What is left of the curve that the user drew: nothing once it is applied, back where it was
/// (`shown` is the curve without it) or no longer allowed.
pub fn curve_draft(
    draft: Option<Levels>,
    shown: &Levels,
    limits: &FanCurveLimits,
) -> Option<Levels> {
    draft.filter(|d| d != shown && curve_valid(d, limits))
}

/// Moves point `i` to `target` (clamped to its own bounds) and pushes the other points just far
/// enough to keep the curve non-decreasing. A valid curve stays valid.
pub fn move_point(levels: Levels, i: usize, target: i32, limits: &FanCurveLimits) -> Levels {
    let mut out = levels;
    let Some(&min) = limits.min_levels.get(i) else {
        return out;
    };
    let level = target.clamp(i32::from(min.max(1)), i32::from(limits.max_level)) as u8;
    out[i] = level;
    for later in &mut out[i + 1..] {
        *later = (*later).max(level);
    }
    for (earlier, &min) in out[..i].iter_mut().zip(&limits.min_levels) {
        *earlier = (*earlier).min(level).max(min.max(1));
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Silent,
    Balanced,
    Aggressive,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Silent, Preset::Balanced, Preset::Aggressive];
    /// The editor's curve while the daemon has never written one.
    pub const DEFAULT: Preset = Preset::Balanced;

    pub fn name(self) -> &'static str {
        match self {
            Preset::Silent => s::PRESET_SILENT(),
            Preset::Balanced => s::PRESET_BALANCED(),
            Preset::Aggressive => s::PRESET_AGGRESSIVE(),
        }
    }

    /// Levels above the firmware's minimum curve.
    fn headroom(self) -> u8 {
        match self {
            Preset::Silent => 0,
            // Also what the daemon sends on entering Custom when no curve is stored.
            Preset::Balanced => FanCurveLimits::BALANCED_HEADROOM,
            Preset::Aggressive => 2,
        }
    }

    /// The firmware minimum plus this preset's headroom, non-decreasing and below the top level
    /// (whether the top level may be written is not confirmed yet).
    pub fn levels(self, limits: &FanCurveLimits) -> Levels {
        limits.preset(self.headroom())
    }

    pub fn matching(levels: &Levels, limits: &FanCurveLimits) -> Option<usize> {
        Preset::ALL.iter().position(|p| p.levels(limits) == *levels)
    }
}

/// The curve card's controls for a draft curve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurveControls {
    pub editable: bool,
    pub can_apply: bool,
    pub status: String,
    /// Why the curve cannot be changed, for the tooltips.
    pub reason: Option<String>,
}

pub fn curve_controls(
    m: &UiModel,
    live: bool,
    limits: &FanCurveLimits,
    draft: &Levels,
) -> CurveControls {
    let applied = m.fan_curve().map(|c| c.levels);
    let reason = if !m.can_change() {
        Some(strings::SETTINGS_READ_ONLY().to_owned())
    } else if !live {
        // Kept off by the support list (another BIOS, say), else the kernel module lacks it.
        Some(m.refused_here(Feature::FanCurve).map_or_else(
            || s::CURVE_NO_DRIVER().to_owned(),
            |r| strings::unavailable(&r),
        ))
    } else if m.settings.thermal_warning.is_some() {
        Some(s::CURVE_LOCKED().to_owned())
    } else {
        None
    };
    let in_custom = m.settings.custom_active == Some(true);
    let status = match (&reason, applied) {
        (Some(r), _) => r.clone(),
        (None, Some(a)) if a == *draft && in_custom => s::CURVE_IN_USE().to_owned(),
        (None, Some(a)) if a == *draft => s::CURVE_SAVED().to_owned(),
        (None, None) => s::CURVE_UNKNOWN().to_owned(),
        (None, Some(_)) if in_custom => s::CURVE_NOT_APPLIED().to_owned(),
        (None, Some(_)) => s::CURVE_NOT_APPLIED_SAVED().to_owned(),
    };
    CurveControls {
        editable: reason.is_none(),
        can_apply: reason.is_none() && curve_valid(draft, limits) && applied != Some(*draft),
        status,
        reason,
    }
}

pub fn curve_command(levels: Levels) -> Command {
    Command::SetFanCurve(FanCurve {
        mode: CURVE_MODE,
        levels,
    })
}

// ---------------------------------------------------------------------------------------------
// Full speed and the watchdog

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FullSpeed {
    pub active: bool,
    pub sensitive: bool,
    /// The daemon's temperature watchdog holds the fans at full speed.
    pub held: bool,
}

/// `ec`: the hwmon reading, used when the model has none (no daemon, old kernel module).
pub fn full_speed(m: &UiModel, ec: Option<bool>) -> FullSpeed {
    // Only a watchdog that holds the fans; one that left Custom holds nothing here.
    let held = m
        .settings
        .thermal_warning
        .as_ref()
        .is_some_and(|w| w.action == WatchdogAction::FullSpeed);
    FullSpeed {
        active: held || m.fan_full_speed().or(ec).unwrap_or(false),
        sensitive: m.can_change() && m.caps.fan_full_speed && !held,
        held,
    }
}

/// Title of the watchdog banner.
pub fn warning_title(w: &ThermalWarning) -> String {
    match (w.action, w.sensor.as_str()) {
        (WatchdogAction::LeftCustom, "cpu") => s::warning_left_custom(w.celsius),
        (WatchdogAction::LeftCustom, _) => s::WARNING_LEFT_CUSTOM_NO_SENSOR().to_owned(),
        (WatchdogAction::FullSpeed, "cpu") => s::warning_hot("CPU", w.celsius),
        (WatchdogAction::FullSpeed, "gpu") => s::warning_hot("GPU", w.celsius),
        (WatchdogAction::FullSpeed, _) => s::WARNING_NO_SENSOR().to_owned(),
    }
}

/// Text under the watchdog banner's title.
pub fn warning_body(w: &ThermalWarning) -> &'static str {
    match (w.action, w.sensor.as_str()) {
        (WatchdogAction::LeftCustom, "cpu") => s::WARNING_BODY_MAINLINE(),
        (WatchdogAction::LeftCustom, _) => s::WARNING_BODY_MAINLINE_NO_SENSOR(),
        (WatchdogAction::FullSpeed, _) => s::WARNING_BODY(),
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::{LimitValue, profile::PROFILE_82RG};

    use super::*;
    use crate::data::demo;

    const P: Option<&'static HardwareProfile> = Some(&PROFILE_82RG);

    fn custom(m: &mut UiModel) {
        m.settings.thermal_mode = Some(ThermalMode::Custom);
        m.settings.effective_thermal_mode = Some(ThermalMode::Custom);
        m.settings.custom_active = Some(true);
    }

    #[test]
    fn custom_needs_the_offer_and_the_full_power_adapter() {
        let mut m = demo::model(false);
        assert_eq!(custom_reason(&m), None);
        m.settings.ac_full_power = Some(false);
        let r = custom_reason(&m).unwrap();
        assert_eq!(r.short, s::NEEDS_FULL_ADAPTER());
        m.settings.ac_full_power = None;
        assert!(custom_reason(&m).is_some());
        m.settings.ac_full_power = Some(true);
        m.caps.thermal_modes.retain(|&x| x != ThermalMode::Custom);
        let r = custom_reason(&m).unwrap();
        assert_eq!(r.detail, read::CUSTOM_MODE_REASON);
    }

    /// Custom through lenovo-wmi-other: the laptop's own adapter input stands for the full-power
    /// adapter, the firmware's defaults for the profile's, and the watchdog leaves Custom instead
    /// of holding the fans.
    #[test]
    fn custom_through_the_standard_drivers() {
        let mut m = demo::model(false);
        // With our kernel module only its own word counts: unknown is not the full-power adapter.
        m.settings.ac_full_power = None;
        m.settings.ac_online = Some(true);
        assert!(!m.custom_adapter_ok());
        assert_eq!(
            custom_reason(&m).unwrap().detail,
            s::NEEDS_FULL_ADAPTER_DETAIL()
        );

        m.caps.mainline_custom = true;
        m.caps.custom_limits = vec![LimitRange {
            limit: CustomLimit::CpuPeak,
            min: 60,
            max: 150,
            step: 1,
            default: Some(102),
        }];
        m.settings.custom_limits.clear();
        assert!(m.custom_adapter_ok());
        assert_eq!(custom_reason(&m), None);
        for online in [Some(false), None] {
            m.settings.ac_online = online;
            assert!(!m.custom_adapter_ok(), "{online:?}");
            let r = custom_reason(&m).unwrap();
            assert_eq!(r.short, s::NEEDS_FULL_ADAPTER());
            assert_eq!(r.detail, s::NEEDS_FULL_ADAPTER_DETAIL_MAINLINE());
        }
        // Where the service reports the adapter's class, that decides.
        m.settings.ac_full_power = Some(true);
        assert!(m.custom_adapter_ok());
        m.settings.ac_full_power = None;
        m.settings.ac_online = Some(true);

        // No profile: the firmware's own default, also for "Reset to defaults".
        assert_eq!(m.custom_limit_default(CustomLimit::CpuPeak), Some(102));
        assert_eq!(m.custom_limit_default(CustomLimit::CpuLongTerm), None);
        let v = limit_view(&m, None, CustomLimit::CpuPeak);
        assert!(v.live);
        assert_eq!((v.default, v.value), (Some(102), Some(102)));
        m.settings.custom_limits = vec![LimitValue {
            limit: CustomLimit::CpuPeak,
            value: 120,
        }];
        assert_eq!(limit_view(&m, None, CustomLimit::CpuPeak).value, Some(120));
        custom(&mut m);
        assert_eq!(
            reset_commands(&m, None),
            [Command::SetCustomLimit(CustomLimit::CpuPeak, 102)]
        );

        // The watchdog left Custom: why, until it releases; the fans are not held.
        m.settings.thermal_mode = Some(ThermalMode::Balanced);
        let mut warning = ThermalWarning {
            sensor: "cpu".into(),
            celsius: 105.0,
            since_unix_s: 0,
            action: WatchdogAction::LeftCustom,
        };
        m.settings.thermal_warning = Some(warning.clone());
        let r = custom_reason(&m).unwrap();
        assert_eq!(r.short, s::warning_left_custom(105.0));
        assert_eq!(r.detail, s::WARNING_BODY_MAINLINE());
        assert_eq!(warning_title(&warning), s::warning_left_custom(105.0));
        assert_eq!(warning_body(&warning), s::WARNING_BODY_MAINLINE());
        warning.sensor = "unknown".into();
        assert_eq!(warning_title(&warning), s::WARNING_LEFT_CUSTOM_NO_SENSOR());
        assert_eq!(warning_body(&warning), s::WARNING_BODY_MAINLINE_NO_SENSOR());
        m.settings.thermal_warning = Some(warning.clone());
        let r = custom_reason(&m).unwrap();
        assert_eq!(r.short, s::WARNING_LEFT_CUSTOM_NO_SENSOR());
        assert_eq!(r.detail, s::WARNING_BODY_MAINLINE_NO_SENSOR());
        let f = full_speed(&m, Some(false));
        assert!(!f.held && !f.active);
        m.settings.thermal_warning = None;
        assert_eq!(custom_reason(&m), None);
    }

    #[test]
    fn shows_selected_and_effective() {
        let mut m = demo::model(false);
        assert_eq!(held_back(&m), None);
        assert_eq!(
            selected_line(&m),
            s::selected_mode(ThermalMode::Performance)
        );

        // Custom armed on battery: the firmware runs Balanced.
        m.settings.thermal_mode = Some(ThermalMode::Custom);
        m.settings.effective_thermal_mode = Some(ThermalMode::Balanced);
        m.power.ac_online = Some(false);
        let h = held_back(&m).unwrap();
        assert_eq!(
            (h.selected, h.running, h.cause),
            (
                ThermalMode::Custom,
                Some(ThermalMode::Balanced),
                HoldCause::Battery
            )
        );
        assert_eq!(
            selected_line(&m),
            s::selected_running(ThermalMode::Custom, Some(ThermalMode::Balanced))
        );

        // A weaker charger.
        m.power.ac_online = Some(true);
        m.settings.ac_full_power = Some(false);
        assert_eq!(held_back(&m).unwrap().cause, HoldCause::LimitedAdapter);

        // No banner while a change is in flight; Custom shows its preparation.
        m.pending.push(Command::SetThermalMode(ThermalMode::Custom));
        assert_eq!(held_back(&m), None);
        assert_eq!(selected_line(&m), s::PREPARING_CUSTOM());
        m.pending.clear();

        // Old kernel (no effective mode): Performance on battery is known to wait.
        m.settings.thermal_mode = Some(ThermalMode::Performance);
        m.settings.effective_thermal_mode = None;
        m.power.ac_online = Some(false);
        assert_eq!(held_back(&m).unwrap().running, None);
        m.settings.thermal_mode = Some(ThermalMode::Quiet);
        assert_eq!(held_back(&m), None);

        // Elsewhere nobody knows: on other models Performance may well run on battery.
        m.settings.thermal_mode = Some(ThermalMode::Performance);
        m.device.support = None;
        assert_eq!(held_back(&m), None);
        assert_eq!(
            selected_line(&m),
            s::selected_mode(ThermalMode::Performance)
        );
    }

    #[test]
    fn the_mode_per_power_source_has_a_text_for_every_state() {
        use PowerSource::{Battery, PluggedIn};
        use ThermalMode::{Balanced, Custom, Performance, Quiet};
        let mut m = demo::model(false);
        let off = power_modes(&m);
        assert!(off.can_change && !off.modes.enabled);
        assert_eq!(off.text.as_deref(), Ok(s::AUTO_OFF()));
        assert_eq!(
            off.offered(PluggedIn),
            [Performance, Balanced, Quiet, Custom]
        );
        assert_eq!(off.offered(Battery), [Quiet, Balanced, Performance]);

        // In flight: the new position.
        let mut modes = PowerSourceModes {
            enabled: true,
            ..PowerSourceModes::default()
        };
        m.pending.push(Command::SetPowerSourceModes(modes));
        assert!(power_modes(&m).modes.enabled);
        m.pending.clear();
        m.settings.power_source_modes = Some(modes);
        assert_eq!(power_modes(&m).text.as_deref(), Ok(s::AUTO_ON()));
        m.settings.power_source = None;
        assert_eq!(power_modes(&m).text.as_deref(), Ok(waiting().as_str()));
        m.settings.power_source = Some(PluggedIn);

        // Custom says when it is not Custom, and stays in its list without the kernel module.
        modes.plugged_in = Custom;
        m.settings.power_source_modes = Some(modes);
        assert!(power_modes(&m).text.unwrap().ends_with(s::AUTO_CUSTOM()));
        m.caps.thermal_modes.retain(|&mode| mode != Custom);
        assert!(power_modes(&m).offered(PluggedIn).contains(&Custom));
        modes.plugged_in = Performance;
        m.settings.power_source_modes = Some(modes);
        assert!(!power_modes(&m).offered(PluggedIn).contains(&Custom));

        // Not readable, an older service, no thermal modes at all.
        m.settings.power_source_modes = None;
        let locked = |m: &UiModel| {
            let view = power_modes(m);
            assert!(!view.can_change);
            view.text.unwrap_err()
        };
        assert_eq!(locked(&m), strings::VALUE_UNREADABLE());
        m.caps.power_source_modes = false;
        assert_eq!(locked(&m), s::AUTO_OLD_SERVICE());
        m.caps.unavailable.push(legion_control_core::Unavailable {
            feature: Feature::ThermalMode,
            value: None,
            reason: String::new(),
            code: read::CODE_NO_KERNEL_INTERFACE.into(),
        });
        assert_eq!(locked(&m), "no kernel interface on this laptop");

        // Without the service nothing can be changed, and nothing is claimed to be missing.
        let down = power_modes(&demo::model(true));
        assert!(!down.can_change && down.text.is_ok());
        assert_eq!(down.tip, Some(strings::SETTINGS_READ_ONLY()));
    }

    #[test]
    fn limits_use_the_firmware_range_and_edit_only_in_custom() {
        let mut m = demo::model(false);
        m.caps.custom_limits = vec![LimitRange {
            limit: CustomLimit::CpuLongTerm,
            min: 20,
            max: 80,
            step: 1,
            default: None,
        }];
        let v = limit_view(&m, P, CustomLimit::CpuLongTerm);
        assert_eq!(
            v.range,
            Some(Range {
                min: 20,
                max: 80,
                step: 1
            })
        );
        assert!(v.live && !v.editable, "Performance selected: read-only");
        assert_eq!(v.value, Some(85));
        assert_eq!(v.default, Some(85));

        custom(&mut m);
        assert!(limit_view(&m, P, CustomLimit::CpuLongTerm).editable);
        // Not reported by the kernel: the profile's range, display only.
        let v = limit_view(&m, P, CustomLimit::CpuPeak);
        assert_eq!(v.range.map(|r| (r.min, r.max)), Some((35, 95)));
        assert!(!v.live && !v.editable);
        // Without a profile and without the kernel: nothing to show.
        assert_eq!(limit_view(&m, None, CustomLimit::CpuPeak).range, None);

        // A value being written wins.
        m.pending
            .push(Command::SetCustomLimit(CustomLimit::CpuLongTerm, 60));
        let v = limit_view(&m, P, CustomLimit::CpuLongTerm);
        assert_eq!(v.value, Some(60));
        // While Custom is being entered nothing can be edited.
        m.pending.push(Command::SetThermalMode(ThermalMode::Custom));
        assert!(!limit_view(&m, P, CustomLimit::CpuLongTerm).editable);

        // Service down: read-only.
        let mut m = demo::model(true);
        custom(&mut m);
        assert!(!limit_view(&m, P, CustomLimit::CpuLongTerm).editable);
    }

    #[test]
    fn snaps_and_parses_without_clamping() {
        let ctgp = Range {
            min: 0,
            max: 10,
            step: 5,
        };
        assert_eq!(ctgp.snap(7.4), 5);
        assert_eq!(ctgp.snap(7.6), 10);
        assert_eq!(ctgp.snap(-3.0), 0);
        assert_eq!(ctgp.snap(99.0), 10);
        let odd = Range {
            min: 0,
            max: 12,
            step: 5,
        };
        assert_eq!(odd.snap(12.0), 10, "the top must be on a step");
        assert!(ctgp.accepts(5) && !ctgp.accepts(7) && !ctgp.accepts(15));

        let g = CustomLimit::GpuCtgp;
        assert_eq!(parse_entry("120", g, ctgp, Some(115)), Some(5));
        assert_eq!(parse_entry(" 125 W", g, ctgp, Some(115)), Some(10));
        assert_eq!(parse_entry("+5", g, ctgp, Some(115)), Some(5));
        assert_eq!(parse_entry("118", g, ctgp, Some(115)), None, "off-step");
        assert_eq!(parse_entry("130", g, ctgp, Some(115)), None, "above");
        assert_eq!(parse_entry("100", g, ctgp, Some(115)), None, "below");
        assert_eq!(parse_entry("10", g, ctgp, None), Some(10));
        assert_eq!(shown_value(g, 10, Some(115)), "125");
        assert_eq!(shown_value(g, 10, None), "+10");

        let w = Range {
            min: 15,
            max: 90,
            step: 1,
        };
        let l = CustomLimit::CpuLongTerm;
        assert_eq!(parse_entry("70", l, w, Some(115)), Some(70));
        assert_eq!(parse_entry("91", l, w, None), None);
        assert_eq!(parse_entry("abc", l, w, None), None);
        assert_eq!(parse_entry("-5", l, w, None), None);
    }

    #[test]
    fn reset_sends_the_profile_defaults_that_differ() {
        let mut m = demo::model(false);
        custom(&mut m);
        // Demo: stored values are the defaults already.
        assert!(reset_commands(&m, P).is_empty());
        m.settings.custom_limits = vec![
            LimitValue {
                limit: CustomLimit::CpuLongTerm,
                value: 40,
            },
            LimitValue {
                limit: CustomLimit::GpuCtgp,
                value: 0,
            },
        ];
        let cmds = reset_commands(&m, P);
        assert_eq!(
            cmds,
            vec![
                Command::SetCustomLimit(CustomLimit::CpuLongTerm, 85),
                Command::SetCustomLimit(CustomLimit::GpuCtgp, 10),
            ]
        );
        // A default the firmware's range refuses is never sent.
        m.caps.custom_limits.iter_mut().for_each(|r| {
            if r.limit == CustomLimit::GpuCtgp {
                r.max = 5;
            }
        });
        assert!(
            !reset_commands(&m, P).contains(&Command::SetCustomLimit(CustomLimit::GpuCtgp, 10))
        );
        // Nothing without the firmware's ranges.
        m.caps.custom_limits.clear();
        assert!(reset_commands(&m, P).is_empty());
    }

    #[test]
    fn a_card_resets_its_own_limit_only() {
        let mut m = demo::model(false);
        custom(&mut m);
        let long = CustomLimit::CpuLongTerm;
        assert_eq!(reset_command(&m, P, long), None, "at its default");
        demo::apply(&mut m, Command::SetCustomLimit(long, 40));
        demo::apply(&mut m, Command::SetCustomLimit(CustomLimit::CpuPeak, 60));
        assert_eq!(
            reset_command(&m, P, long),
            Some(Command::SetCustomLimit(long, 85))
        );
        assert_eq!(reset_command(&m, P, CustomLimit::CpuShortTerm), None);
        // The firmware's own default where there is no profile (lenovo-wmi-other).
        m.caps
            .custom_limits
            .iter_mut()
            .for_each(|r| r.default = Some(r.min));
        assert_eq!(
            reset_command(&m, None, long),
            Some(Command::SetCustomLimit(long, 15))
        );
    }

    /// The 82RG's stock values, exactly as the ticks show them: Quiet's GPU target of 75 °C is below
    /// Custom's 76 °C and Performance's Dynamic Boost of 25 W above its 15 W, so both stay as they are.
    #[test]
    fn start_from_sets_the_stock_values_exactly() {
        use CustomLimit::*;
        let mut m = demo::model(false);
        custom(&mut m);
        let set = |pairs: &[(CustomLimit, u32)]| -> Vec<Command> {
            pairs
                .iter()
                .map(|&(l, v)| Command::SetCustomLimit(l, v))
                .collect()
        };
        let quiet = start_from(&m, P, ThermalMode::Quiet).unwrap();
        assert_eq!(
            quiet.commands,
            set(&[
                (CpuLongTerm, 25),
                (CpuShortTerm, 41),
                (CpuPeak, 51),
                (CpuTempLimit, 90),
                (GpuCtgp, 0),
                (GpuDynamicBoost, 0),
            ])
        );
        assert_eq!(quiet.outside, [GpuTempLimit]);
        // Balanced: what is at its value already is not sent again.
        let balanced = start_from(&m, P, ThermalMode::Balanced).unwrap();
        assert_eq!(
            balanced.commands,
            set(&[
                (CpuLongTerm, 50),
                (CpuShortTerm, 54),
                (CpuPeak, 65),
                (GpuCtgp, 0),
                (GpuDynamicBoost, 5),
            ])
        );
        assert!(balanced.outside.is_empty());
        let performance = start_from(&m, P, ThermalMode::Performance).unwrap();
        assert!(
            performance.commands.is_empty(),
            "the defaults are its values"
        );
        assert_eq!(performance.outside, [GpuDynamicBoost]);
        // From Quiet's values back to Performance's.
        for command in quiet.commands {
            demo::apply(&mut m, command);
        }
        let performance = start_from(&m, P, ThermalMode::Performance).unwrap();
        assert_eq!(
            performance.commands,
            set(&[
                (CpuLongTerm, 85),
                (CpuShortTerm, 90),
                (CpuPeak, 90),
                (CpuTempLimit, 100),
                (GpuCtgp, 10),
            ])
        );
        // A range that refuses a value keeps that limit.
        m.caps.custom_limits.iter_mut().for_each(|r| {
            if r.limit == CpuLongTerm {
                r.max = 80;
            }
        });
        let performance = start_from(&m, P, ThermalMode::Performance).unwrap();
        assert_eq!(performance.outside, [CpuLongTerm, GpuDynamicBoost]);
        // Not without the stock values (every model but the tested one), nor for Custom itself.
        assert_eq!(start_from(&m, None, ThermalMode::Quiet), None);
        assert_eq!(start_from(&m, P, ThermalMode::Custom), None);
        // Nothing without the firmware's ranges.
        m.caps.custom_limits.clear();
        assert_eq!(
            start_from(&m, P, ThermalMode::Quiet),
            Some(StartFrom::default())
        );
    }

    #[test]
    fn notes_a_short_term_limit_below_the_long_term_one() {
        let mut m = demo::model(false);
        custom(&mut m);
        // The defaults: 90 W short-term over 85 W long-term.
        assert_eq!(short_below_long(&m, P), None);
        demo::apply(
            &mut m,
            Command::SetCustomLimit(CustomLimit::CpuShortTerm, 85),
        );
        assert_eq!(short_below_long(&m, P), None, "the same is fine");
        demo::apply(
            &mut m,
            Command::SetCustomLimit(CustomLimit::CpuShortTerm, 60),
        );
        assert_eq!(short_below_long(&m, P), Some(85));
        // A value being written counts at once.
        m.pending
            .push(Command::SetCustomLimit(CustomLimit::CpuLongTerm, 50));
        assert_eq!(short_below_long(&m, P), None);
        // Neither card shown: no note.
        m.caps.custom_limits.clear();
        assert_eq!(short_below_long(&m, None), None);
    }

    fn limits() -> FanCurveLimits {
        FanCurveLimits {
            min_levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9],
            max_level: 10,
        }
    }

    #[test]
    fn presets_and_moves_keep_the_firmware_rules() {
        let l = limits();
        for p in Preset::ALL {
            let levels = p.levels(&l);
            assert!(curve_valid(&levels, &l), "{p:?}: {levels:?}");
            assert!(levels.iter().all(|&x| x < l.max_level));
        }
        assert_eq!(Preset::Silent.levels(&l), l.min_levels);
        assert_eq!(
            Preset::matching(&Preset::Aggressive.levels(&l), &l),
            Some(2)
        );
        assert!(!curve_valid(&[1; 10], &l));
        assert!(!curve_valid(&[2, 3, 4, 5, 6, 7, 8, 9, 9, 8], &l));
        assert!(!curve_valid(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 11], &l));

        let base = Preset::Balanced.levels(&l);
        // Up pushes the later points, down pulls the earlier ones, minimums hold.
        let up = move_point(base, 2, 8, &l);
        assert_eq!(&up[2..5], &[8, 8, 8]);
        assert!(curve_valid(&up, &l));
        let down = move_point(up, 6, 1, &l);
        assert_eq!(down[6], 7, "point 7 never goes below its minimum");
        assert!(down[..6].iter().all(|&x| x <= 7));
        assert!(curve_valid(&down, &l));
        let top = move_point(base, 0, 99, &l);
        assert!(top.iter().all(|&x| x == 10));
        assert!(curve_valid(&top, &l));
        assert_eq!(move_point(base, 10, 5, &l), base, "no such point");
    }

    #[test]
    fn a_drawn_curve_stays_until_it_is_applied() {
        let m = demo::model(false);
        let (l, _) = curve_limits(&m, P).unwrap();
        let shown = Preset::Balanced.levels(&l);
        let drawn = Preset::Aggressive.levels(&l);
        assert_eq!(curve_draft(Some(drawn), &shown, &l), Some(drawn));
        assert_eq!(curve_draft(Some(drawn), &drawn, &l), None, "applied");
        assert_eq!(curve_draft(Some([1; 10]), &shown, &l), None, "not allowed");
        assert_eq!(curve_draft(None, &shown, &l), None);
    }

    #[test]
    fn curve_apply_needs_the_driver_and_a_change() {
        let mut m = demo::model(false);
        let (l, live) = curve_limits(&m, P).unwrap();
        assert!(live);
        let applied = m.fan_curve().unwrap().levels;
        let c = curve_controls(&m, live, &l, &applied);
        assert!(c.editable && !c.can_apply);
        assert_eq!(c.status, s::CURVE_SAVED());

        let edited = Preset::Aggressive.levels(&l);
        let c = curve_controls(&m, live, &l, &edited);
        assert!(c.can_apply);
        assert_eq!(c.status, s::CURVE_NOT_APPLIED_SAVED());
        custom(&mut m);
        assert_eq!(
            curve_controls(&m, live, &l, &edited).status,
            s::CURVE_NOT_APPLIED()
        );
        assert_eq!(
            curve_controls(&m, live, &l, &applied).status,
            s::CURVE_IN_USE()
        );

        // The written curve is shown while the command is in flight.
        m.pending.push(curve_command(edited));
        assert!(!curve_controls(&m, live, &l, &edited).can_apply);
        m.pending.clear();

        // Watchdog tripped: locked.
        m.settings.thermal_warning = Some(ThermalWarning {
            sensor: "cpu".into(),
            celsius: 96.0,
            since_unix_s: 0,
            action: WatchdogAction::FullSpeed,
        });
        let c = curve_controls(&m, live, &l, &edited);
        assert!(!c.editable && !c.can_apply);
        assert_eq!(c.reason.as_deref(), Some(s::CURVE_LOCKED()));
        m.settings.thermal_warning = None;

        // No kernel support: the profile's limits, display only.
        m.caps.fan_curve = None;
        let (pl, live) = curve_limits(&m, P).unwrap();
        assert!(!live);
        assert_eq!(pl.min_levels, PROFILE_82RG.fan_curve.min_levels);
        assert!(!curve_controls(&m, live, &pl, &edited).can_apply);
        assert!(curve_limits(&m, None).is_none());

        // Invalid drafts never apply.
        m.caps.fan_curve = Some(l);
        assert!(!curve_controls(&m, true, &l, &[1; 10]).can_apply);
        assert_eq!(
            curve_command(edited),
            Command::SetFanCurve(FanCurve {
                mode: 2,
                levels: edited
            })
        );
    }

    #[test]
    fn the_watchdog_holds_full_speed_on() {
        let mut m = demo::model(false);
        assert_eq!(
            full_speed(&m, None),
            FullSpeed {
                active: false,
                sensitive: true,
                held: false
            }
        );
        m.pending.push(Command::SetFanFullSpeed(true));
        assert!(full_speed(&m, None).active);
        m.pending.clear();
        m.settings.thermal_warning = Some(ThermalWarning {
            sensor: "gpu".into(),
            celsius: 95.4,
            since_unix_s: 0,
            action: WatchdogAction::FullSpeed,
        });
        let f = full_speed(&m, Some(false));
        assert!(f.active && f.held && !f.sensitive);
        assert_eq!(
            warning_body(m.settings.thermal_warning.as_ref().unwrap()),
            s::WARNING_BODY()
        );
        assert_eq!(
            warning_title(m.settings.thermal_warning.as_ref().unwrap()),
            s::warning_hot("GPU", 95.4)
        );
        // Without the daemon's value the hwmon reading is used.
        let mut m = demo::model(true);
        m.settings.fan_full_speed = None;
        let f = full_speed(&m, Some(true));
        assert!(f.active && !f.sensitive);
    }

    /// Where the support list keeps Custom off, the card says why once, in the words of the case;
    /// the curve too, instead of blaming the kernel module.
    #[test]
    fn the_custom_card_names_the_reason() {
        use legion_control_core::fake::FakeLaptop;
        let model = |laptop: &FakeLaptop| UiModel::of_sysfs(laptop.sysfs());
        let limits = |m: &UiModel| curve_limits(m, P).unwrap().0;
        let curve_reason = |m: &UiModel| {
            let mut m = m.clone();
            // As with the service running, so the reason is not "read-only".
            m.service = crate::data::ServiceStatus::Running { version: None };
            curve_controls(&m, false, &limits(&m), &[2; 10]).reason
        };

        let verified = model(&FakeLaptop::new("82rg"));
        assert_eq!(custom_off(&verified), None);

        let other_bios = model(&FakeLaptop::new("82rg-other-bios"));
        assert_eq!(
            custom_off(&other_bios),
            Some((
                s::CUSTOM_OFF_TITLE(),
                "Tested with BIOS JUCN68WW. With JUCN99WW, Custom mode stays off.".to_owned()
            ))
        );
        assert_eq!(
            curve_reason(&other_bios).as_deref(),
            Some("Unavailable · tested with another BIOS only")
        );

        let laptop = FakeLaptop::new("82rg");
        laptop.bind_lll();
        let conflict = model(&laptop);
        assert_eq!(
            custom_off(&conflict),
            Some((s::CUSTOM_OFF_TITLE(), s::CUSTOM_OFF_CONFLICT().to_owned()))
        );
        assert_eq!(
            curve_reason(&conflict).as_deref(),
            Some("Unavailable · the LenovoLegionLinux module is in use")
        );
        // Loaded alone, it changes nothing.
        let idle = model(&FakeLaptop::new("lll-0.0.20-7.0-unbound"));
        let reference = model(&FakeLaptop::new("82rg"));
        assert_eq!(custom_off(&idle), None);
        assert_eq!(curve_reason(&idle), curve_reason(&reference));

        for (name, case) in [
            ("82rg-rtx3060", Case::OtherGpu),
            ("82rg-gpu-missing", Case::GpuNotFound),
        ] {
            let m = model(&FakeLaptop::new(name));
            assert_eq!(
                custom_off(&m),
                Some((s::CUSTOM_OFF_TITLE(), strings::case_detail(case, None))),
                "{name}"
            );
        }
        let untested = model(&FakeLaptop::new("82wm-linux-7.3"));
        assert_eq!(
            custom_off(&untested),
            Some((s::NO_PROFILE_TITLE(), s::NO_PROFILE_BODY().to_owned()))
        );
        // The kernel module of another version: the old words.
        let mut m = demo::model(false);
        m.service = crate::data::ServiceStatus::Running { version: None };
        m.caps.fan_curve = None;
        assert_eq!(
            curve_controls(&m, false, &limits(&m), &[2; 10])
                .reason
                .as_deref(),
            Some(s::CURVE_NO_DRIVER())
        );
    }

    /// "Start from" needs the stock values of a tested profile and the firmware's ranges: on the fake
    /// laptops only the 82RG itself sets anything (its variants with another BIOS or GPU keep Custom
    /// off), and there exactly the values of the ticks.
    #[test]
    fn start_from_only_on_the_tested_laptop() {
        use legion_control_core::{
            fake::{FakeLaptop, Model},
            support,
        };
        for name in Model::names() {
            let laptop = FakeLaptop::new(&name);
            let profile = support::of(laptop.sysfs()).profile;
            let mut m = UiModel::of_sysfs(laptop.sysfs());
            custom(&mut m);
            let start = start_from(&m, profile, ThermalMode::Quiet);
            let sets = start.as_ref().is_some_and(|s| !s.commands.is_empty());
            // The LenovoLegionLinux module loaded alone changes nothing.
            assert_eq!(
                sets,
                matches!(name.as_str(), "82rg" | "lll-0.0.20-7.0-unbound"),
                "{name}"
            );
            if let Some(start) = start {
                let ticks = |limit: CustomLimit| {
                    let spec = profile_slider(profile, limit).unwrap();
                    stock::values(profile.unwrap(), spec)[0].value
                };
                for command in start.commands {
                    let Command::SetCustomLimit(limit, value) = command else {
                        panic!("{command:?}");
                    };
                    assert_eq!(i64::from(value), i64::from(ticks(limit)), "{limit:?}");
                }
            }
        }
    }

    /// No thermal mode at all (Linux 6.12): every card, Custom included, and the selected line say
    /// why, not "can't be read" or a firmware reason.
    #[test]
    fn without_thermal_modes_every_card_says_why() {
        let laptop = legion_control_core::fake::FakeLaptop::new("linux-6.12");
        let m = UiModel::of_sysfs(laptop.sysfs());
        let why = "needs Linux 6.17 or newer";
        for mode in ThermalMode::ALL {
            assert_eq!(
                m.thermal_mode_unavailable(mode).as_deref(),
                Some(why),
                "{mode:?}"
            );
        }
        assert_eq!(m.thermal_modes_missing().as_deref(), Some(why));
        let custom = custom_reason(&m).unwrap();
        assert_eq!(custom.short, why);
        assert_eq!(custom.detail, strings::unavailable(why));
        assert_eq!(selected_line(&m), strings::unavailable(why));
        // Where the modes are there, a mode that is not offered has no such reason.
        let m =
            UiModel::of_sysfs(legion_control_core::fake::FakeLaptop::new("82wm-linux-7.3").sysfs());
        assert_eq!(m.thermal_modes_missing(), None);
        assert_eq!(m.thermal_mode_unavailable(ThermalMode::Quiet), None);
    }
}
