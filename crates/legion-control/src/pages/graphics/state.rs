//! What the Graphics page shows, independent of widgets: the GPU modes and what
//! picking one does, what Hybrid-Auto is doing, the apps holding the dGPU, the internal panel, and
//! the page-local values that the shared [`UiModel`] does not carry.
//!
//! [`UiModel`]: crate::data::UiModel

use std::collections::HashMap;

use legion_control_core::{
    DgpuPower, Feature, GpuAutoHolder, GpuAutoReason, GpuAutoState, GpuMode, Unavailable,
    profile::HardwareProfile, read,
};

use super::strings;
use crate::{
    data::{Command, UiModel, desktop::AdaptiveView},
    strings as app_strings,
};

/// The wire name of iGPU only, the `value` of its [`legion_control_core::Unavailable`] entry.
pub const IGPU_ONLY_VALUE: &str = "igpu-only";
/// The wire name of Auto, likewise.
pub const AUTO_VALUE: &str = "auto";

/// Moving the display to or away from the dGPU (MUX) needs a restart, and so does iGPU only
/// (the NVIDIA driver is kept from loading at start-up) and leaving it. Between Hybrid and
/// Hybrid-Auto a change applies at once.
pub fn needs_restart(mode: GpuMode, current: Option<GpuMode>) -> bool {
    mode.is_mux()
        || mode == GpuMode::IgpuOnly
        || matches!(current, Some(GpuMode::Dgpu | GpuMode::IgpuOnly))
}

/// Whether the static profile has the mode, for when the service does not run. `None`: model
/// not known (yet) — show the full set rather than guessing it away. The service offers
/// Hybrid-Auto on every model it knows that has the MUX.
pub fn in_profile(mode: GpuMode, profile: Option<Option<&HardwareProfile>>) -> bool {
    match (mode, profile) {
        (GpuMode::Hybrid, _) | (_, None) => true,
        (_, Some(None)) => false,
        (GpuMode::IgpuOnly, Some(Some(p))) => p.has_igpu_modes,
        (GpuMode::Auto | GpuMode::Dgpu, Some(Some(p))) => p.has_mux,
    }
}

/// The mode a restart would lead to from `current`: the other side of the MUX.
pub fn restart_target(current: Option<GpuMode>) -> GpuMode {
    if current == Some(GpuMode::Dgpu) {
        GpuMode::Hybrid
    } else {
        GpuMode::Dgpu
    }
}

/// The running boot's mode: the service's reading, else what the metrics thread sees. That one
/// can't tell Hybrid-Auto from Hybrid, but a report of its lock service does (it runs only while
/// the mode is chosen, also without our kernel module).
pub fn running_mode(m: &UiModel) -> Option<GpuMode> {
    m.settings.gpu_mode_active.or(match m.settings.gpu_mode {
        Some(GpuMode::Hybrid) if m.settings.gpu_auto.is_some() => Some(GpuMode::Auto),
        mode => mode,
    })
}

/// A switch waiting for the restart (the banner, the "After restart" badge), also while it is
/// being asked for.
pub fn restart_pending(m: &UiModel) -> Option<GpuMode> {
    let current = running_mode(m);
    m.gpu_mode_pending()
        .filter(|&p| Some(p) != current && needs_restart(p, current))
}

/// The last change failed and may have reached the firmware, so the next start may run another
/// mode than shown. Asking for any mode again settles it; not shown while one is in flight.
pub fn unconfirmed(m: &UiModel) -> bool {
    m.settings.gpu_mode_unconfirmed && !switching(m)
}

fn switching(m: &UiModel) -> bool {
    m.pending
        .iter()
        .any(|c| matches!(c, Command::SetGpuMode(_)))
}

/// What Hybrid-Auto is doing: one text each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoLine {
    PluggedIn,
    Waiting,
    Settling,
    Asleep,
    /// Still awake: [`AutoNow::programs`] have the GPU open.
    Programs,
    ExternalScreen,
    SleepDisabled,
    /// Still awake, and no program to name.
    Unknown,
    /// Nothing is locked: the reason, unless a newer service gave one this app does not know.
    Failed(Option<GpuAutoReason>),
    /// Nothing is locked: the lock service does not run.
    NotRunning,
}

impl AutoLine {
    /// New programs can't open the GPU.
    pub fn is_locked(self) -> bool {
        match self {
            Self::Settling
            | Self::Asleep
            | Self::Programs
            | Self::ExternalScreen
            | Self::SleepDisabled
            | Self::Unknown => true,
            Self::PluggedIn | Self::Waiting | Self::Failed(_) | Self::NotRunning => false,
        }
    }

    /// The mode does not do what it was chosen for; it is plain Hybrid.
    pub fn is_broken(self) -> bool {
        matches!(self, Self::Failed(_) | Self::NotRunning)
    }
}

/// Hybrid-Auto in the running boot ([`auto_now`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoNow {
    pub line: AutoLine,
    /// While locked: the programs that have the GPU open and could be closed, the likeliest real
    /// users first. Never a part of the desktop or of the driver, nor this app, which only lists
    /// the GPUs when it starts.
    pub programs: Vec<GpuAutoHolder>,
}

/// What Hybrid-Auto is doing; `None` while another mode runs, and in an older service, whose
/// `auto` is something else.
pub fn auto_now(m: &UiModel) -> Option<AutoNow> {
    if running_mode(m) != Some(GpuMode::Auto) {
        return None;
    }
    let Some(status) = &m.settings.gpu_auto else {
        // While a change is in flight the lock service is about to start or stop.
        let missing = m.can_change() && m.caps.gpu_auto_lock && !switching(m);
        return missing.then_some(AutoNow {
            line: AutoLine::NotRunning,
            programs: Vec::new(),
        });
    };
    let programs: Vec<GpuAutoHolder> = if status.state.is_locked() {
        let own = std::process::id();
        let closable = |h: &&GpuAutoHolder| !h.desktop && h.pid != own;
        status.holders.iter().filter(closable).cloned().collect()
    } else {
        Vec::new()
    };
    let line = match (status.state, status.reason) {
        (GpuAutoState::PluggedIn, _) => AutoLine::PluggedIn,
        (GpuAutoState::Waiting, _) => AutoLine::Waiting,
        (GpuAutoState::Settling, _) => AutoLine::Settling,
        (GpuAutoState::Asleep, _) => AutoLine::Asleep,
        (GpuAutoState::InUse, Some(GpuAutoReason::ExternalScreen)) => AutoLine::ExternalScreen,
        (GpuAutoState::InUse, Some(GpuAutoReason::SleepDisabled)) => AutoLine::SleepDisabled,
        (GpuAutoState::InUse, _) if programs.is_empty() => AutoLine::Unknown,
        (GpuAutoState::InUse, _) => AutoLine::Programs,
        (GpuAutoState::Failed, reason) => AutoLine::Failed(reason),
    };
    Some(AutoNow { line, programs })
}

/// How long the NVIDIA GPU has to be awake on battery in plain Hybrid before the app says so: longer
/// than a short wake (a tool that lists the GPUs, the driver after a cable change, about 22 s on the
/// 82RG).
pub const AWAKE_WARN_MS: u64 = 2 * 60 * 1000;

/// The NVIDIA GPU has stayed awake on battery in plain Hybrid ([`awake_now`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AwakeNow {
    /// For this many whole minutes, without a break.
    Awake { minutes: u32 },
    /// Its runtime power management is off, so it can't sleep at all.
    SleepOff,
}

/// The NVIDIA GPU has been awake for [`AWAKE_WARN_MS`] or longer on battery, while plain Hybrid runs
/// (Hybrid-Auto has its own line and notifications). Not while a screen is on one of its outputs:
/// that keeps it awake, and is meant to; nor before the app saw it asleep once, unless its power
/// management is off. The mode is the service's, else the app's own reading of which GPU drives the
/// built-in screen ([`running_mode`]), so this works on any laptop with an NVIDIA GPU.
pub fn awake_now(m: &UiModel) -> Option<AwakeNow> {
    let hybrid = running_mode(m) == Some(GpuMode::Hybrid) && m.settings.gpu_auto.is_none();
    let on_battery = m.power.ac_online == Some(false);
    if !hybrid || !on_battery || m.gpu.power != DgpuPower::Active {
        return None;
    }
    let awake = m.gpu.awake.filter(|a| !a.screen && a.ms >= AWAKE_WARN_MS)?;
    if awake.sleep_off {
        return Some(AwakeNow::SleepOff);
    }
    // Never seen asleep: its power management may be off in the driver (`gpu_awake`).
    awake.seen_asleep.then(|| AwakeNow::Awake {
        minutes: u32::try_from(awake.ms / 60_000).unwrap_or(u32::MAX),
    })
}

/// Hybrid-Auto can be switched on now from plain Hybrid, as its card would (applies at once): the
/// service offers it and runs, nothing is in flight and no change waits for a restart. The "Use
/// Hybrid-Auto" of the awake line and of its notification.
pub fn can_use_auto(m: &UiModel) -> bool {
    can_use_auto_view(&ModelView::new(m))
}

/// [`can_use_auto`] of the page's view.
pub fn can_use_auto_view(v: &ModelView) -> bool {
    v.current == Some(GpuMode::Hybrid)
        && v.pending.is_none()
        && !v.unconfirmed
        && !v.switching
        && v.offered.contains(&GpuMode::Auto)
        && card_lock(GpuMode::Auto, v).is_none()
        && choose(GpuMode::Auto, v.current, v.selected, v.unconfirmed)
            == Choice::Send(GpuMode::Auto)
}

/// The names of the apps a user could close: without the parts of the desktop, which have the GPU
/// open whatever runs on it ([`strings::PROCESS_NAMES`]).
pub fn closable(apps: &[DgpuApp]) -> Vec<&str> {
    let desktop = |name: &str| strings::PROCESS_NAMES.iter().any(|(_, n)| *n == name);
    apps.iter()
        .map(|app| app.name.as_str())
        .filter(|name| !desktop(name))
        .collect()
}

/// The programs as apps, in the same order, the processes of one app together. `names`: what is
/// known beyond the kernel's process name.
pub fn program_apps(programs: &[GpuAutoHolder], names: &HashMap<u32, String>) -> Vec<DgpuApp> {
    let mut apps: Vec<DgpuApp> = Vec::new();
    for program in programs {
        let name = names.get(&program.pid).unwrap_or(&program.name);
        match apps.iter_mut().find(|app| app.name == *name) {
            Some(app) => {
                app.pid = app.pid.min(program.pid);
                app.processes += 1;
            }
            None => apps.push(DgpuApp {
                name: name.clone(),
                pid: program.pid,
                processes: 1,
                vram_mb: None,
            }),
        }
    }
    apps
}

/// What picking a mode card does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Already selected.
    Nothing,
    /// Ask the service right away: Hybrid or Hybrid-Auto while the other one runs, or the running
    /// mode (cancels a pending restart, the banner's Undo; or makes sure of it while the next mode
    /// is unconfirmed).
    Send(GpuMode),
    /// A change that needs a restart: the restart dialog first.
    Dialog(GpuMode),
}

/// `unconfirmed`: the selected mode may not be what the next start runs ([`unconfirmed`]), so it
/// can be picked again.
pub fn choose(
    target: GpuMode,
    current: Option<GpuMode>,
    selected: Option<GpuMode>,
    unconfirmed: bool,
) -> Choice {
    if selected == Some(target) && !unconfirmed {
        Choice::Nothing
    } else if current != Some(target) && needs_restart(target, current) {
        Choice::Dialog(target)
    } else {
        Choice::Send(target)
    }
}

/// Why a mode card cannot be picked right now. Never because of the running or the chosen mode:
/// any mode can be picked from any other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lock {
    /// The service is not running (read-only).
    Service,
    /// The service does not offer the mode (reason from its capabilities, if it gave one).
    Unsupported(Option<String>),
    /// The start-up helper did not apply iGPU only in this boot (or did not run), so it can't be
    /// chosen until the next one: the short reason.
    NotAtStartUp(&'static str),
    /// The start-up helper has not run yet and nothing was asked of it (e.g. right after
    /// installing): iGPU only becomes available after a restart.
    AfterRestart,
    /// The running service is an older version whose iGPU only switches the dGPU off at once,
    /// while the desktop runs: not offered until the service is updated.
    UpdateService,
}

pub fn card_lock(mode: GpuMode, v: &ModelView) -> Option<Lock> {
    if !v.can_change {
        return Some(Lock::Service);
    }
    if mode == GpuMode::Hybrid && v.can_leave_auto {
        return None;
    }
    if !v.offered.contains(&mode) {
        let own = match mode {
            GpuMode::IgpuOnly => v.igpu_lock.clone(),
            GpuMode::Auto => v.auto_lock.clone(),
            GpuMode::Hybrid | GpuMode::Dgpu => None,
        };
        return own.or(Some(Lock::Unsupported(v.modes_unavailable.clone())));
    }
    None
}

/// What to know about a card that can be picked: iGPU only was chosen, but the start-up helper left
/// it out of this start although the MUX is on Hybrid, so the next one may do the same.
pub fn card_note(mode: GpuMode, v: &ModelView) -> Option<&Lock> {
    v.igpu_lock
        .as_ref()
        .filter(|_| mode == GpuMode::IgpuOnly && card_lock(mode, v).is_none())
}

/// Whether a mode card is shown: the modes the service offers (those of the static profile too
/// while it does not run or offers none), the running and the chosen one, and iGPU only or
/// Hybrid-Auto while the service says why it can't be chosen. Hybrid-Auto never with an older
/// service, which may still offer something else by that name.
pub fn card_visible(
    mode: GpuMode,
    v: &ModelView,
    profile: Option<Option<&HardwareProfile>>,
) -> bool {
    if mode == GpuMode::Auto && v.auto_unknown {
        return false;
    }
    // Without the service, the local reading knows only the modes of the MUX.
    let from_profile = v.offered.is_empty() || !v.can_change;
    v.offered.contains(&mode)
        || (from_profile && in_profile(mode, profile))
        || v.current == Some(mode)
        || v.selected == Some(mode)
        || (mode == GpuMode::IgpuOnly && v.igpu_lock.is_some())
        || (mode == GpuMode::Auto && v.auto_lock.is_some())
}

/// The service gives a reason for not offering any GPU mode, nothing can be taken back, and the
/// running mode can't be read: one line instead of the cards, why they stay off (an untested
/// model, another graphics card).
pub fn modes_off(v: &ModelView) -> Option<&str> {
    let nothing = v.offered.is_empty()
        && !v.can_leave_auto
        && v.current.is_none()
        && v.selected.is_none()
        && v.pending.is_none()
        && !v.unconfirmed
        && v.auto.is_none();
    v.modes_unavailable.as_deref().filter(|_| nothing)
}

/// Whether the service applies iGPU only at start-up. Its marker is `gpu_auto_lock` or, in the
/// version before that, the reason it gives for not offering Auto: an older service (the same app
/// and service versions are not guaranteed, e.g. a freshly built app) offers Auto and applies iGPU
/// only at once, as a firmware eject of the dGPU while the desktop runs, which this page must never
/// ask for.
fn igpu_at_start_up(m: &UiModel) -> bool {
    m.caps.gpu_auto_lock
        || mode_entry(m, AUTO_VALUE).is_some_and(|u| u.code == read::CODE_UNSAFE_NOT_IMPLEMENTED)
}

/// The modes the cards may ask the service for: what it offers, without Auto unless it is
/// Hybrid-Auto, and without iGPU only unless the service applies it at start-up.
fn offered(m: &UiModel) -> Vec<GpuMode> {
    let at_start_up = igpu_at_start_up(m);
    m.caps
        .gpu_modes
        .iter()
        .copied()
        .filter(|&g| match g {
            GpuMode::Auto => m.gpu_auto_offered(),
            GpuMode::IgpuOnly => at_start_up,
            GpuMode::Hybrid | GpuMode::Dgpu => true,
        })
        .collect()
}

/// The service can't change the GPU mode, because its kernel module is missing. Hybrid-Auto's lock
/// service does not need that module and goes on locking the GPU, so the service still takes Hybrid,
/// to leave Hybrid-Auto.
fn can_leave_auto(m: &UiModel) -> bool {
    m.caps.gpu_auto_lock
        && m.caps.gpu_modes.is_empty()
        && m.settings.gpu_auto.is_some()
        && running_mode(m) == Some(GpuMode::Auto)
}

/// The service's reason why no GPU mode can be chosen. Where the modes go without the MUX, a boot
/// whose display is not where they need it gives the start-up helper's reason, in its own words.
fn modes_unavailable(m: &UiModel) -> Option<String> {
    let entry = m
        .caps
        .unavailable
        .iter()
        .find(|u| u.feature == Feature::GpuMode && u.value.is_none())?;
    match strings::start_up_reason(&entry.code) {
        Some(reason) => Some(reason.to_owned()),
        None => m.unavailable(Feature::GpuMode, None),
    }
}

/// The service's entry about one GPU mode, by its wire name.
fn mode_entry<'a>(m: &'a UiModel, value: &str) -> Option<&'a Unavailable> {
    m.caps
        .unavailable
        .iter()
        .find(|u| u.feature == Feature::GpuMode && u.value.as_deref() == Some(value))
}

/// The lock of the Hybrid-Auto card from the service's reason for not offering it.
fn auto_lock(m: &UiModel) -> Option<Lock> {
    if !m.caps.gpu_auto_lock || m.gpu_auto_offered() {
        return None;
    }
    let entry = mode_entry(m, AUTO_VALUE)?;
    Some(Lock::Unsupported(Some(app_strings::unavailable_reason(
        &entry.code,
        &entry.reason,
    ))))
}

/// The lock of the iGPU-only card from the service's reason for not offering it; while it is
/// offered all the same, only a note ([`card_note`]).
fn igpu_lock(m: &UiModel) -> Option<Lock> {
    if m.caps.gpu_modes.contains(&GpuMode::IgpuOnly) && !igpu_at_start_up(m) {
        return Some(Lock::UpdateService);
    }
    let entry = mode_entry(m, IGPU_ONLY_VALUE)?;
    if entry.code == read::CODE_GPU_BOOT_AFTER_RESTART {
        return Some(Lock::AfterRestart);
    }
    Some(match strings::start_up_reason(&entry.code) {
        Some(reason) => Lock::NotAtStartUp(reason),
        None => Lock::Unsupported(Some(app_strings::unavailable_reason(
            &entry.code,
            &entry.reason,
        ))),
    })
}

/// Why the overdrive switch cannot be used right now.
pub fn overdrive_lock(v: &ModelView) -> Option<Lock> {
    if !v.can_change {
        Some(Lock::Service)
    } else if !v.overdrive_supported {
        Some(Lock::Unsupported(v.overdrive_unavailable.clone()))
    } else {
        None
    }
}

/// One app holding a `/dev/nvidia*` file open (processes grouped by app name).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DgpuApp {
    pub name: String,
    /// Lowest PID of the app's processes (usually the main one).
    pub pid: u32,
    pub processes: usize,
    /// Video memory in MB. Only demo data has it: reading it needs NVML, which wakes the GPU.
    pub vram_mb: Option<u32>,
}

/// The internal panel as the desktop reports it (GDK monitor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelMode {
    pub refresh_hz: u32,
    pub width: u32,
    pub height: u32,
}

/// The internal panel as sysfs shows it, for when the desktop does not say (or for a
/// screenshot display).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysfsPanel {
    /// No eDP/LVDS/DSI connector (desktop machine, or a driver without one).
    Absent,
    /// Connector present but not driving a picture (lid closed, external monitor only).
    Off,
    /// Enabled, with its preferred (native) mode when the mode list could be read.
    On(Option<(u32, u32)>),
}

/// Page-local values. Live: filled by the probe and the GDK monitor watch. Demo: sample data
/// of the demo's Graphics page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageData {
    /// `None` until read; `Some(None)` on a model without a hardware profile.
    pub profile: Option<Option<&'static HardwareProfile>>,
    /// `None` until the first scan finished.
    pub apps: Option<Vec<DgpuApp>>,
    /// Names of the programs Hybrid-Auto's lock service reports, by process.
    pub program_names: HashMap<u32, String>,
    /// `None` until read.
    pub sysfs_panel: Option<SysfsPanel>,
    /// From the desktop; `None` when no monitor is an internal panel.
    pub panel: Option<PanelMode>,
    /// dGPU board power, when known (demo; live it would need NVML).
    pub dgpu_watts: Option<u32>,
}

/// The values of the shared model this page uses, so it re-renders only when they change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelView {
    pub demo: bool,
    /// The laptop has no discrete GPU: nothing to show of GPU modes and the apps on the dGPU.
    pub no_dgpu: bool,
    /// The service runs and accepts setters.
    pub can_change: bool,
    /// The running boot's mode ([`running_mode`]).
    pub current: Option<GpuMode>,
    /// The user's choice: in flight, pending a restart, else the running mode.
    pub selected: Option<GpuMode>,
    /// A change waiting for the restart ([`restart_pending`]).
    pub pending: Option<GpuMode>,
    /// The next start may run another mode than `pending` or `current` ([`unconfirmed`]).
    pub unconfirmed: bool,
    /// A `SetGpuMode` is in flight: the cards wait for its answer.
    pub switching: bool,
    /// Modes the service offers and the cards may ask for (empty without the service or its
    /// kernel support; Auto and iGPU only only from a service that means the same by them).
    pub offered: Vec<GpuMode>,
    /// None is offered, but Hybrid can be picked all the same ([`can_leave_auto`]).
    pub can_leave_auto: bool,
    /// The service's reason why GPU modes are unavailable, if it gave one.
    pub modes_unavailable: Option<String>,
    /// Why the service does not offer iGPU only, or why this start left it out, if it said.
    pub igpu_lock: Option<Lock>,
    /// Why the service does not offer Hybrid-Auto, if it said.
    pub auto_lock: Option<Lock>,
    /// The running service is older than Hybrid-Auto.
    pub auto_unknown: bool,
    /// What Hybrid-Auto is doing, while it runs ([`auto_now`]).
    pub auto: Option<AutoNow>,
    /// The NVIDIA GPU stays awake on battery in plain Hybrid ([`awake_now`]).
    pub awake: Option<AwakeNow>,
    pub dgpu: DgpuPower,
    pub gpu_name: Option<String>,
    /// Overdrive on/off as the firmware reports it (`GZ 50`), in flight value first.
    pub overdrive: Option<bool>,
    /// The service can switch overdrive on this panel.
    pub overdrive_supported: bool,
    pub overdrive_unavailable: Option<String>,
    /// The adaptive refresh rate, once the desktop was looked at.
    pub adaptive: Option<AdaptiveView>,
}

impl ModelView {
    pub fn new(m: &UiModel) -> Self {
        let current = running_mode(m);
        Self {
            demo: m.demo,
            no_dgpu: !m.device.has_dgpu,
            can_change: m.can_change(),
            current,
            selected: m.gpu_mode_selected().or(current),
            pending: restart_pending(m),
            unconfirmed: unconfirmed(m),
            switching: switching(m),
            offered: offered(m),
            can_leave_auto: can_leave_auto(m),
            modes_unavailable: modes_unavailable(m),
            igpu_lock: igpu_lock(m),
            auto_lock: auto_lock(m),
            auto_unknown: m.can_change() && !m.caps.gpu_auto_lock,
            auto: auto_now(m),
            awake: awake_now(m),
            dgpu: m.gpu.power,
            gpu_name: m.device.gpu_name.clone(),
            overdrive: m.panel_overdrive(),
            overdrive_supported: m.caps.panel_overdrive,
            overdrive_unavailable: m.unavailable(Feature::PanelOverdrive, None),
            adaptive: m.adaptive.as_ref().map(|a| a.view(m.adaptive_pending)),
        }
    }
}

/// How the apps card presents what the scan found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppsLayout {
    /// The first scan has not finished.
    Looking,
    /// No app holds the dGPU: a single message.
    Empty,
    /// The list is the content (dGPU awake, or its state unknown).
    List,
    /// The dGPU sleeps or is off although apps hold it open, or something else keeps it awake: a
    /// message, with the list behind a disclosure.
    Collapsed,
}

impl AppsLayout {
    pub fn new(apps: Option<usize>, power: DgpuPower) -> Self {
        match (apps, power) {
            (None, _) => Self::Looking,
            (Some(0), _) => Self::Empty,
            (Some(_), DgpuPower::Suspended | DgpuPower::Off) => Self::Collapsed,
            (Some(_), _) => Self::List,
        }
    }

    /// While Hybrid-Auto has the GPU locked: the list is the content only when the programs on it
    /// are what keeps the GPU awake.
    pub fn locked(line: AutoLine, programs: usize) -> Self {
        match (line, programs) {
            (_, 0) => Self::Empty,
            (AutoLine::Programs, _) => Self::List,
            _ => Self::Collapsed,
        }
    }
}

/// Physical pixels of a monitor from its logical geometry and (fractional) scale.
pub fn physical(logical: i32, scale: f64) -> u32 {
    (f64::from(logical.max(0)) * scale.max(1.0)).round() as u32
}

/// GDK reports mHz; panels run at e.g. 165.003 or 59.997 Hz.
pub fn refresh_hz(millihertz: i32) -> Option<u32> {
    (millihertz > 0).then(|| ((millihertz as u32) + 500) / 1000)
}

/// Connector names of internal panels (GDK and DRM spell them the same way).
pub fn is_internal_connector(name: &str) -> bool {
    ["eDP", "LVDS", "DSI"].iter().any(|p| name.starts_with(p))
}

/// The first line of a DRM connector's `modes` file ("2560x1600"), the preferred mode.
pub fn parse_mode(line: &str) -> Option<(u32, u32)> {
    let (w, h) = line.trim().split_once('x')?;
    // Interlaced modes end in "i".
    let h = h.trim_end_matches('i');
    Some((w.parse().ok()?, h.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::demo::{
        self,
        LockService::{NotRunning, Reports},
    };
    use legion_control_core::profile::PROFILE_82RG;

    /// Where no GPU mode is used and none can be read, one line says why instead of a card that
    /// can't be chosen; a laptop without a discrete GPU shows nothing of them.
    #[test]
    fn gpu_modes_off_where_none_is_used_and_none_can_be_read() {
        use legion_control_core::fake::FakeLaptop;
        let view = |name: &str| ModelView::new(&UiModel::of_sysfs(FakeLaptop::new(name).sysfs()));
        for name in ["82wm-linux-7.3", "83ky-linux-6.17", "loq-bat1"] {
            let v = view(name);
            assert_eq!(modes_off(&v), Some("not tested on this model"), "{name}");
            assert!(!v.no_dgpu, "{name}");
            // A mode that runs is shown (dGPU only, set in BIOS setup).
            let running = ModelView {
                current: Some(GpuMode::Dgpu),
                ..v
            };
            assert_eq!(modes_off(&running), None, "{name}");
        }
        assert_eq!(modes_off(&view("82rg")), None);
        assert!(view("no-dgpu").no_dgpu);
    }

    /// GPU modes without the MUX (a machine type of `support::MAINLINE_TESTED`): no dGPU-only card,
    /// and a boot whose display keeps every mode off says why in the start-up helper's words. The
    /// reasons of every other laptop stay as they were.
    #[test]
    fn gpu_modes_without_the_mux() {
        use legion_control_core::fake::FakeLaptop;
        use legion_control_core::{GpuBootReason, Unavailable};
        let mut m = demo::model(false);
        m.caps.gpu_modes = vec![GpuMode::Hybrid, GpuMode::Auto, GpuMode::IgpuOnly];
        m.caps.gpu_overclock = None;
        m.caps.unavailable = vec![Unavailable {
            feature: Feature::GpuMode,
            value: Some("dgpu".into()),
            reason: "not tested on this laptop model".into(),
            code: legion_control_core::support::CODE_NOT_TESTED.into(),
        }];
        m.settings.gpu_mode_active = Some(GpuMode::Hybrid);
        m.settings.gpu_mode = Some(GpuMode::Hybrid);
        let v = ModelView::new(&m);
        assert_eq!(
            v.offered,
            [GpuMode::Hybrid, GpuMode::Auto, GpuMode::IgpuOnly]
        );
        assert!(!card_visible(GpuMode::Dgpu, &v, Some(None)));
        assert_eq!(modes_off(&v), None);

        // The display of this boot is elsewhere: no mode, and the reason of the start-up.
        for reason in [
            GpuBootReason::DisplayOnDgpu,
            GpuBootReason::DisplayUnconfirmed,
            GpuBootReason::NoBootIgpu,
        ] {
            m.caps.gpu_modes.clear();
            m.caps.unavailable.push(Unavailable {
                feature: Feature::GpuMode,
                value: None,
                reason: "not applied at this start-up: English reason".into(),
                code: reason.code().into(),
            });
            m.settings.gpu_mode_active = None;
            m.settings.gpu_mode = None;
            let v = ModelView::new(&m);
            let said = strings::start_up_reason(reason.code()).unwrap();
            assert_eq!(v.modes_unavailable.as_deref(), Some(said), "{reason:?}");
            assert_eq!(modes_off(&v), Some(said), "{reason:?}");
            m.caps.unavailable.pop();
        }

        // Every fake laptop's own reason, the 82RG's included, is the one it had.
        for name in legion_control_core::fake::Model::names() {
            let m = UiModel::of_sysfs(FakeLaptop::new(&name).sysfs());
            let v = ModelView::new(&m);
            let before = m.unavailable(Feature::GpuMode, None);
            assert_eq!(v.modes_unavailable, before, "{name}");
        }
    }

    #[test]
    fn wire_names_match_the_contract() {
        for (mode, value) in [
            (GpuMode::IgpuOnly, IGPU_ONLY_VALUE),
            (GpuMode::Auto, AUTO_VALUE),
        ] {
            let wire = serde_json::to_value(mode).unwrap();
            assert_eq!(wire.as_str(), Some(value));
        }
    }

    #[test]
    fn every_mode_change_but_hybrid_and_hybrid_auto_needs_a_restart() {
        use GpuMode::*;
        let (h, i, d) = (Some(Hybrid), Some(IgpuOnly), Some(Dgpu));
        for hybrid in [Hybrid, Auto] {
            assert!(needs_restart(IgpuOnly, Some(hybrid)));
            assert!(needs_restart(Dgpu, Some(hybrid)));
            assert!(needs_restart(hybrid, d));
            assert!(needs_restart(hybrid, i));
            // The running mode itself (the Undo of a pending change) does not.
            assert!(!needs_restart(hybrid, Some(hybrid)));
        }
        assert!(!needs_restart(Auto, h));
        assert!(!needs_restart(Hybrid, Some(Auto)));
        assert!(needs_restart(Dgpu, i));
        assert!(needs_restart(IgpuOnly, d));
        assert_eq!(restart_target(h), Dgpu);
        assert_eq!(restart_target(d), Hybrid);
        assert_eq!(restart_target(None), Dgpu);
    }

    #[test]
    fn profile_fallback() {
        let p = Some(Some(&PROFILE_82RG));
        for mode in GpuMode::ALL {
            assert!(in_profile(mode, p), "{mode:?}");
            assert!(in_profile(mode, None), "{mode:?}");
            assert_eq!(
                in_profile(mode, Some(None)),
                mode == GpuMode::Hybrid,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn picking_a_card() {
        use GpuMode::*;
        let choose = |target, current, selected| choose(target, current, selected, false);
        let (h, i, d) = (Some(Hybrid), Some(IgpuOnly), Some(Dgpu));
        assert_eq!(choose(Hybrid, h, h), Choice::Nothing);
        // Across the MUX: the dialog, both ways.
        assert_eq!(choose(Dgpu, h, h), Choice::Dialog(Dgpu));
        assert_eq!(choose(Hybrid, d, d), Choice::Dialog(Hybrid));
        assert_eq!(choose(Dgpu, None, None), Choice::Dialog(Dgpu));
        // iGPU only and back: the dialog too.
        assert_eq!(choose(IgpuOnly, h, h), Choice::Dialog(IgpuOnly));
        assert_eq!(choose(Hybrid, i, i), Choice::Dialog(Hybrid));
        assert_eq!(choose(Dgpu, i, h), Choice::Dialog(Dgpu));
        // The running mode while a restart is pending: Undo, no dialog.
        assert_eq!(choose(Hybrid, h, d), Choice::Send(Hybrid));
        assert_eq!(choose(Hybrid, h, i), Choice::Send(Hybrid));
        assert_eq!(choose(Dgpu, d, h), Choice::Send(Dgpu));
        assert_eq!(choose(IgpuOnly, i, h), Choice::Send(IgpuOnly));
        assert_eq!(choose(IgpuOnly, i, d), Choice::Send(IgpuOnly));
        // Hybrid and Hybrid-Auto: at once, also while another change waits for the restart.
        let a = Some(Auto);
        assert_eq!(choose(Auto, h, h), Choice::Send(Auto));
        assert_eq!(choose(Hybrid, a, a), Choice::Send(Hybrid));
        assert_eq!(choose(Auto, h, d), Choice::Send(Auto));
        assert_eq!(choose(Hybrid, a, i), Choice::Send(Hybrid));
        assert_eq!(choose(Auto, d, d), Choice::Dialog(Auto));
        assert_eq!(choose(Auto, d, h), Choice::Dialog(Auto));
        assert_eq!(choose(Dgpu, a, a), Choice::Dialog(Dgpu));
        // Every pair, also without a stop in Hybrid, and whatever already waits for the restart.
        let at_once = |a, b| [a, b] == [Hybrid, Auto] || [a, b] == [Auto, Hybrid];
        for current in GpuMode::ALL {
            for target in GpuMode::ALL {
                for selected in GpuMode::ALL {
                    let expected = if target == selected {
                        Choice::Nothing
                    } else if target == current || at_once(target, current) {
                        Choice::Send(target)
                    } else {
                        Choice::Dialog(target)
                    };
                    assert_eq!(
                        choose(target, Some(current), Some(selected)),
                        expected,
                        "{current:?}, {selected:?} chosen -> {target:?}"
                    );
                }
            }
        }
    }

    /// After a failed change any card can be picked, also the one that looks selected.
    #[test]
    fn an_unconfirmed_mode_can_be_picked_again() {
        use GpuMode::*;
        for current in [Hybrid, IgpuOnly, Dgpu] {
            for selected in [Hybrid, IgpuOnly, Dgpu] {
                for target in [Hybrid, IgpuOnly, Dgpu] {
                    let expected = if target == current {
                        Choice::Send(target)
                    } else {
                        Choice::Dialog(target)
                    };
                    assert_eq!(
                        choose(target, Some(current), Some(selected), true),
                        expected,
                        "{current:?}, {selected:?} chosen -> {target:?}"
                    );
                }
            }
        }

        let mut m = demo::model(false);
        m.settings.gpu_mode_unconfirmed = true;
        let v = ModelView::new(&m);
        assert!(v.unconfirmed);
        assert_eq!((v.current, v.pending), (Some(Hybrid), None));
        // Asked again: no warning while the answer is awaited.
        m.pending.push(Command::SetGpuMode(Hybrid));
        let v = ModelView::new(&m);
        assert!(v.switching && !v.unconfirmed);
    }

    /// This start left iGPU only out, but the service still offers it: the card can be picked and
    /// says why nothing happened.
    #[test]
    fn igpu_only_says_why_a_start_left_it_out() {
        use GpuMode::*;
        let mut m = demo::model(false);
        assert_eq!(card_note(IgpuOnly, &ModelView::new(&m)), None);
        m.caps.unavailable.push(demo::igpu_not_applied());
        m.settings.gpu_mode_pending = Some(IgpuOnly);
        let v = ModelView::new(&m);
        for mode in [Hybrid, IgpuOnly, Dgpu] {
            assert_eq!(card_lock(mode, &v), None, "{mode:?}");
        }
        assert_eq!(
            card_note(IgpuOnly, &v).map(strings::lock_line).as_deref(),
            Some("Not applied at this start-up: the display started on the NVIDIA GPU")
        );
        assert_eq!(card_note(Hybrid, &v), None);
        assert_eq!(card_note(Dgpu, &v), None);
        // Not offered: the same reason locks the card instead.
        m.caps.gpu_modes = vec![Hybrid, Dgpu];
        let v = ModelView::new(&m);
        assert!(card_lock(IgpuOnly, &v).is_some());
        assert_eq!(card_note(IgpuOnly, &v), None);
    }

    /// `auto` ejects the dGPU while the desktop runs in a service without the marker.
    #[test]
    fn an_older_service_gets_neither_auto_nor_its_runtime_igpu_only() {
        use GpuMode::*;
        let mut m = demo::model(false);
        // The previous service offers all four modes and applies iGPU only and Auto at once (a
        // firmware eject while the desktop runs); it gives no reason for Auto.
        m.caps.gpu_modes = GpuMode::ALL.to_vec();
        m.caps.gpu_auto_lock = false;
        m.caps.unavailable.clear();
        let v = ModelView::new(&m);
        assert_eq!(v.offered, [Hybrid, Dgpu]);
        assert!(!card_visible(Auto, &v, None));
        assert_eq!(card_lock(Auto, &v), Some(Lock::Unsupported(None)));
        // iGPU only stays visible, locked with the reason.
        assert!(card_visible(IgpuOnly, &v, None));
        assert_eq!(card_lock(IgpuOnly, &v), Some(Lock::UpdateService));
        assert_eq!(
            strings::lock_line(&Lock::UpdateService),
            "Needs an updated system service"
        );
        assert_eq!(card_lock(Hybrid, &v), None);
        assert_eq!(card_lock(Dgpu, &v), None);
        // Even while it runs Auto, the card stays hidden, and nothing is said about a lock.
        m.settings.gpu_mode_active = Some(Auto);
        let v = ModelView::new(&m);
        assert!(!card_visible(Auto, &v, None));
        assert_eq!(v.auto, None);

        // The service before Hybrid-Auto: Auto reported unsafe, iGPU only offered.
        let mut m = demo::model(false);
        demo::old_service(&mut m);
        let p = Some(Some(&PROFILE_82RG));
        let v = ModelView::new(&m);
        assert_eq!(v.offered, [Hybrid, IgpuOnly, Dgpu]);
        assert_eq!(card_lock(IgpuOnly, &v), None);
        assert!(!card_visible(Auto, &v, p));
        // Nor without its kernel module, where the profile fills in.
        m.caps.gpu_modes.clear();
        let v = ModelView::new(&m);
        assert!(card_visible(Dgpu, &v, p) && !card_visible(Auto, &v, p));

        // The current one offers Hybrid-Auto, marked as such, and iGPU only.
        let m = demo::model(false);
        let v = ModelView::new(&m);
        assert_eq!(v.offered, GpuMode::ALL);
        for mode in GpuMode::ALL {
            assert_eq!(card_lock(mode, &v), None, "{mode:?}");
            assert!(card_visible(mode, &v, p), "{mode:?}");
        }
    }

    #[test]
    fn hybrid_auto_says_why_it_is_not_offered() {
        use GpuMode::*;
        let mut m = demo::model(false);
        // A laptop the service does not know.
        m.caps.gpu_modes = vec![Hybrid, Dgpu];
        m.caps.unavailable = vec![Unavailable {
            feature: Feature::GpuMode,
            value: Some(AUTO_VALUE.into()),
            reason: "English reason".into(),
            code: read::CODE_NOT_ON_THIS_MODEL.into(),
        }];
        let v = ModelView::new(&m);
        assert!(card_visible(Auto, &v, Some(None)));
        let lock = card_lock(Auto, &v).unwrap();
        assert_eq!(strings::lock_line(&lock), "Unavailable · not on this model");
        assert_eq!(card_lock(Hybrid, &v), None);
        // Its kernel module is missing: every card of the profile, locked.
        let mut m = demo::model(false);
        m.caps.gpu_modes.clear();
        let v = ModelView::new(&m);
        assert!(card_visible(Auto, &v, Some(Some(&PROFILE_82RG))));
        assert_eq!(card_lock(Auto, &v), Some(Lock::Unsupported(None)));
    }

    /// The lock service goes on without the kernel module, so there is a way out without it.
    #[test]
    fn hybrid_auto_can_be_left_without_the_kernel_module() {
        use GpuMode::*;
        let mut m = demo::model(false);
        demo::run_gpu_mode(&mut m, Auto);
        demo::run_lock_service(&mut m, Reports(GpuAutoState::Asleep, None));
        demo::no_module(&mut m);
        let p = Some(Some(&PROFILE_82RG));
        let v = ModelView::new(&m);
        assert_eq!((v.current, v.selected), (Some(Auto), Some(Auto)));
        assert!(GpuMode::ALL.iter().all(|&mode| card_visible(mode, &v, p)));
        let locked = GpuMode::ALL.map(|mode| card_lock(mode, &v).is_some());
        assert_eq!(GpuMode::ALL.map(|mode| mode != Hybrid), locked);
        assert_eq!(
            choose(Hybrid, v.current, v.selected, v.unconfirmed),
            Choice::Send(Hybrid)
        );
        demo::apply(&mut m, Command::SetGpuMode(Hybrid));
        let v = ModelView::new(&m);
        assert_eq!((v.current, v.selected), (Some(Hybrid), Some(Hybrid)));
        assert_eq!((v.pending, v.auto.as_ref()), (None, None));
        assert!(card_lock(Hybrid, &v).is_some(), "nothing left to leave");

        // Not from a service without Hybrid-Auto, nor without any service.
        demo::run_lock_service(&mut m, Reports(GpuAutoState::Asleep, None));
        assert_eq!(card_lock(Hybrid, &ModelView::new(&m)), None);
        m.caps.gpu_auto_lock = false;
        assert!(card_lock(Hybrid, &ModelView::new(&m)).is_some());
        m.caps.gpu_auto_lock = true;
        m.service = crate::data::ServiceStatus::NotRunning {
            reason: "test".into(),
        };
        let lock = card_lock(Hybrid, &ModelView::new(&m));
        assert_eq!(lock, Some(Lock::Service));
    }

    /// Without the service the app reads the MUX and the lock service's report itself.
    #[test]
    fn without_the_service_every_card_of_the_model_stays() {
        use GpuMode::*;
        let mut m = demo::model(true);
        demo::run_lock_service(&mut m, Reports(GpuAutoState::Asleep, None));
        m.caps = legion_control_core::Capabilities {
            gpu_modes: vec![Hybrid, Dgpu],
            ..Default::default()
        };
        // With our kernel module, and without.
        for active in [Some(Auto), None] {
            m.settings.gpu_mode_active = active;
            let v = ModelView::new(&m);
            assert_eq!((v.current, v.selected), (Some(Auto), Some(Auto)));
            assert_eq!(v.auto.as_ref().map(|a| a.line), Some(AutoLine::Asleep));
            for mode in GpuMode::ALL {
                assert!(
                    card_visible(mode, &v, Some(Some(&PROFILE_82RG))),
                    "{mode:?}"
                );
                assert_eq!(card_lock(mode, &v), Some(Lock::Service), "{mode:?}");
            }
            m.caps.gpu_modes.clear();
        }
        // No report: Hybrid, as far as the app can tell, and nothing claimed about a lock.
        m.settings.gpu_auto = None;
        assert_eq!(running_mode(&m), Some(Hybrid));
        assert_eq!(auto_now(&m), None);
        // The report does not outweigh a panel on the NVIDIA GPU.
        demo::run_lock_service(&mut m, Reports(GpuAutoState::PluggedIn, None));
        m.settings.gpu_mode = Some(GpuMode::Dgpu);
        assert_eq!(running_mode(&m), Some(Dgpu));
    }

    fn line_of(m: &UiModel) -> String {
        let auto = auto_now(m).expect("Hybrid-Auto runs");
        let names = demo::PROGRAMS.map(|(pid, _, app)| (pid, app.to_owned()));
        let apps = program_apps(&auto.programs, &HashMap::from(names));
        let names: Vec<&str> = apps.iter().map(|app| app.name.as_str()).collect();
        strings::auto_status(auto.line, &names)
    }

    #[test]
    fn one_text_per_state_of_hybrid_auto() {
        use GpuAutoReason::*;
        use GpuAutoState::*;
        let mut m = demo::model(false);
        assert_eq!(auto_now(&m), None, "Hybrid runs");
        demo::run_gpu_mode(&mut m, GpuMode::Auto);
        #[rustfmt::skip]
        let texts = [
            (Reports(PluggedIn, None), "Plugged in: works like Hybrid."),
            (Reports(Waiting, None), "Locks in a moment, once your desktop has started."),
            (Reports(Settling, None), "Locking the NVIDIA GPU…"),
            (Reports(Asleep, None), "NVIDIA GPU asleep. New programs can’t use it until you plug in."),
            (
                Reports(InUse, None),
                "New programs are locked out. Still using the GPU: Blender, Steam. Close them to let it sleep.",
            ),
            (
                Reports(InUse, Some(ExternalScreen)),
                "New programs are locked out. An external screen keeps the GPU on.",
            ),
            (
                Reports(InUse, Some(SleepDisabled)),
                "New programs are locked out, but the GPU’s power saving is switched off, so it stays on.",
            ),
            (
                Reports(InUse, Some(Unknown)),
                "New programs are locked out, but something keeps the GPU awake.",
            ),
            (
                Reports(Failed, Some(NoDriver)),
                "The lock isn’t working: no driver is loaded for the NVIDIA GPU. Running as plain Hybrid.",
            ),
            (
                Reports(Failed, Some(NoDeviceNumbers)),
                "The lock isn’t working: the driver has no device files to lock. Running as plain Hybrid.",
            ),
            (
                Reports(Failed, Some(FilterRefused)),
                "The lock isn’t working: the kernel refused it. Running as plain Hybrid.",
            ),
            (
                Reports(Failed, Some(NotRefused)),
                "The lock isn’t working: the GPU could still be opened. Running as plain Hybrid.",
            ),
            (
                Reports(Failed, Some(Unverifiable)),
                "The lock isn’t working: it couldn’t be checked. Running as plain Hybrid.",
            ),
            (
                Reports(Failed, Some(DisplayOnDgpu)),
                "The display started on the NVIDIA GPU, so it can’t be locked until you restart without the external screen. Running as plain Hybrid.",
            ),
            // A reason of a newer service.
            (Reports(Failed, None), "The lock isn’t working. Running as plain Hybrid."),
            (NotRunning, "The lock service isn’t running. Running as plain Hybrid."),
        ];
        for (lock, text) in texts {
            demo::run_lock_service(&mut m, lock);
            assert_eq!(line_of(&m), text);
            let line = auto_now(&m).unwrap().line;
            let (locked, broken) = match lock {
                Reports(state, _) => (state.is_locked(), state == Failed),
                NotRunning => (false, true),
            };
            assert_eq!((line.is_locked(), line.is_broken()), (locked, broken));
            assert_eq!(
                strings::auto_short(line).is_none(),
                line == AutoLine::PluggedIn
            );
        }
        // Every state and reason has its text above.
        for state in GpuAutoState::ALL {
            assert!(
                texts
                    .iter()
                    .any(|t| matches!(t.0, Reports(s, _) if s == state))
            );
        }
        for reason in GpuAutoReason::ALL {
            assert!(
                texts
                    .iter()
                    .any(|t| matches!(t.0, Reports(_, r) if r == Some(reason)))
            );
        }

        // Starting or stopping: the missing report means nothing yet.
        demo::run_lock_service(&mut m, NotRunning);
        m.pending.push(Command::SetGpuMode(GpuMode::Hybrid));
        assert_eq!(auto_now(&m), None);
    }

    #[test]
    fn only_programs_that_can_be_closed_are_named() {
        let mut m = demo::model(false);
        demo::run_gpu_mode(&mut m, GpuMode::Auto);
        demo::run_lock_service(&mut m, Reports(GpuAutoState::InUse, None));
        let auto = auto_now(&m).unwrap();
        assert!(auto.programs.iter().all(|p| !p.desktop));
        let reported = m.settings.gpu_auto.as_mut().unwrap();
        assert!(reported.holders.iter().any(|h| h.name == "gnome-shell"));
        // One entry per app, in the order of the report, by its kernel name if nothing is known.
        let names = HashMap::from([(3104, "Steam".to_owned()), (3190, "Steam".to_owned())]);
        let apps = program_apps(&auto.programs, &names);
        let summary: Vec<_> = apps
            .iter()
            .map(|a| (a.name.as_str(), a.pid, a.processes))
            .collect();
        assert_eq!(summary, [("blender", 48211, 1), ("Steam", 3104, 2)]);

        // One program, and this app, which has the GPU open without using it.
        let holder = |pid: u32, name: &str| GpuAutoHolder {
            pid,
            name: name.into(),
            desktop: false,
        };
        let own = holder(std::process::id(), "legion-control");
        reported.holders = vec![own.clone(), holder(48211, "blender")];
        assert_eq!(
            line_of(&m),
            "New programs are locked out. Still using the GPU: Blender. Close it to let the GPU \
             sleep."
        );
        m.settings.gpu_auto.as_mut().unwrap().holders = vec![own];
        let auto = auto_now(&m).unwrap();
        assert_eq!((auto.line, auto.programs.len()), (AutoLine::Unknown, 0));
    }

    /// Plain Hybrid on battery: the line once the NVIDIA GPU has been awake for 2 minutes without a
    /// break, never with a screen on it, nor in another mode or on a charger.
    #[test]
    fn the_gpu_awake_on_battery_in_plain_hybrid() {
        use crate::data::gpu_awake::DgpuAwake;
        let awake = |ms, sleep_off, screen| {
            Some(DgpuAwake {
                ms,
                sleep_off,
                screen,
                seen_asleep: true,
            })
        };
        let mut m = demo::model(false);
        assert_eq!(awake_now(&m), None, "plugged in");
        demo::unplug(&mut m);
        assert_eq!(awake_now(&m), Some(AwakeNow::Awake { minutes: 38 }));
        m.gpu.awake = awake(AWAKE_WARN_MS - 1, false, false);
        assert_eq!(awake_now(&m), None, "a short wake");
        m.gpu.awake = awake(AWAKE_WARN_MS, false, false);
        assert_eq!(awake_now(&m), Some(AwakeNow::Awake { minutes: 2 }));
        m.gpu.awake = awake(AWAKE_WARN_MS, true, false);
        assert_eq!(awake_now(&m), Some(AwakeNow::SleepOff));
        m.gpu.awake = awake(AWAKE_WARN_MS * 30, false, true);
        assert_eq!(awake_now(&m), None, "a screen on it");
        // Never seen asleep: its power management may be off in the driver (RTX 20, GTX 16).
        let never = DgpuAwake {
            seen_asleep: false,
            ..awake(AWAKE_WARN_MS * 30, false, false).unwrap()
        };
        m.gpu.awake = Some(never);
        assert_eq!(awake_now(&m), None, "never seen asleep");
        m.gpu.awake = Some(DgpuAwake {
            sleep_off: true,
            ..never
        });
        assert_eq!(awake_now(&m), Some(AwakeNow::SleepOff));
        m.gpu.awake = awake(AWAKE_WARN_MS, false, false);
        // The power source or the GPU's state not known, or the GPU asleep since.
        for change in [
            |m: &mut UiModel| m.power.ac_online = None,
            |m: &mut UiModel| m.gpu.power = DgpuPower::Unknown,
            |m: &mut UiModel| m.gpu.power = DgpuPower::Suspended,
            |m: &mut UiModel| m.gpu.awake = None,
        ] {
            let mut m = m.clone();
            change(&mut m);
            assert_eq!(awake_now(&m), None);
        }
        // Another mode: Hybrid-Auto has its own line; dGPU only is awake by design.
        for mode in [GpuMode::Auto, GpuMode::Dgpu, GpuMode::IgpuOnly] {
            let mut m = m.clone();
            m.settings.gpu_mode_active = Some(mode);
            assert_eq!(awake_now(&m), None, "{mode:?}");
        }
        let mut lock = m.clone();
        lock.settings.gpu_mode_active = None;
        demo::run_lock_service(&mut lock, Reports(GpuAutoState::InUse, None));
        lock.gpu.power = DgpuPower::Active;
        lock.gpu.awake = awake(AWAKE_WARN_MS, false, false);
        assert_eq!(awake_now(&lock), None, "the lock service runs");
        // Without the service, the app's own reading of the mode (the GPU of the built-in screen;
        // `the_gpu_awake_warning_on_a_laptop_of_the_mainline_drivers` reads it from a fake tree).
        let mut alone = m.clone();
        alone.settings.gpu_mode_active = None;
        alone.service = crate::data::ServiceStatus::NotRunning {
            reason: "stopped".into(),
        };
        assert_eq!(awake_now(&alone), Some(AwakeNow::Awake { minutes: 2 }));
        assert!(!can_use_auto(&alone), "nothing can be chosen");

        // "Use Hybrid-Auto": where it can be chosen now, as its card would.
        assert!(can_use_auto(&m));
        let mut old = m.clone();
        demo::old_service(&mut old);
        assert!(!can_use_auto(&old), "an older service");
        let mut pending = m.clone();
        demo::apply(&mut pending, Command::SetGpuMode(GpuMode::Dgpu));
        assert!(!can_use_auto(&pending), "a change waits for the restart");
        let mut asking = m.clone();
        asking.pending.push(Command::SetGpuMode(GpuMode::Auto));
        assert!(!can_use_auto(&asking));
        let mut no_module = m.clone();
        demo::no_module(&mut no_module);
        assert!(!can_use_auto(&no_module));

        // The line: the time, and the user's programs without the parts of the desktop.
        let apps = demo_apps(&["Blender", "GNOME Shell", "Steam", "Xwayland"]);
        assert_eq!(closable(&apps), ["Blender", "Steam"]);
        let line = |programs: Option<&[&str]>| {
            strings::awake_status(AwakeNow::Awake { minutes: 75 }, programs)
        };
        assert_eq!(
            line(None),
            "On battery, the NVIDIA GPU has been awake for 1 h 15 min."
        );
        assert_eq!(
            line(Some(&["Blender", "Steam"])),
            "On battery, the NVIDIA GPU has been awake for 1 h 15 min. Used by Blender and Steam. \
             Closing them may let the GPU sleep."
        );
        assert_eq!(
            line(Some(&[])),
            "On battery, the NVIDIA GPU has been awake for 1 h 15 min. None of your apps has it \
             open. A system service may be keeping it awake."
        );
        assert_eq!(
            strings::awake_status(AwakeNow::SleepOff, Some(&["Blender"])),
            "The dedicated GPU’s power saving is switched off, so closing apps won’t let it sleep."
        );
    }

    fn demo_apps(names: &[&str]) -> Vec<DgpuApp> {
        names
            .iter()
            .zip(100..)
            .map(|(name, pid)| DgpuApp {
                name: (*name).into(),
                pid,
                processes: 1,
                vram_mb: None,
            })
            .collect()
    }

    #[test]
    fn names_are_listed_up_to_three() {
        let list = |names: &[&str]| app_strings::name_list(names, true);
        assert_eq!(list(&[]), "");
        assert_eq!(list(&["A"]), "A");
        assert_eq!(list(&["A", "B"]), "A and B");
        assert_eq!(list(&["A", "B", "C"]), "A, B and C");
        assert_eq!(list(&["A", "B", "C", "D"]), "A, B, C and 1 more");
        assert_eq!(app_strings::name_list(&["A", "B", "C"], false), "A, B, C");
    }

    #[test]
    fn pending_and_locks_follow_the_model() {
        use GpuMode::*;
        let mut m = demo::model(false);
        let v = ModelView::new(&m);
        assert_eq!(
            (v.current, v.selected, v.pending),
            (Some(Hybrid), Some(Hybrid), None)
        );
        assert_eq!(overdrive_lock(&v), None);

        // Hybrid-Auto in flight: selected, but nothing waits for a restart.
        m.pending.push(Command::SetGpuMode(Auto));
        let v = ModelView::new(&m);
        assert_eq!(
            (v.current, v.selected, v.pending),
            (Some(Hybrid), Some(Auto), None)
        );
        assert!(v.switching);
        m.pending.clear();

        // iGPU only in flight, then pending: a restart like the MUX.
        m.pending.push(Command::SetGpuMode(IgpuOnly));
        let v = ModelView::new(&m);
        assert_eq!((v.selected, v.pending), (Some(IgpuOnly), Some(IgpuOnly)));
        assert!(v.switching);
        m.pending.clear();
        m.settings.gpu_mode_pending = Some(IgpuOnly);
        let v = ModelView::new(&m);
        assert_eq!(v.pending, Some(IgpuOnly));

        // Whatever runs and whatever waits for the restart, no card is locked.
        for running in GpuMode::ALL {
            for next in GpuMode::ALL {
                // The service never reports one of them as waiting while the other runs.
                if running != next && !needs_restart(next, Some(running)) {
                    continue;
                }
                m.settings.gpu_mode_active = Some(running);
                m.settings.gpu_mode_pending = (next != running).then_some(next);
                let v = ModelView::new(&m);
                let case = format!("{running:?}, then {next:?}");
                assert_eq!(
                    (v.current, v.selected),
                    (Some(running), Some(next)),
                    "{case}"
                );
                assert_eq!(v.pending, (next != running).then_some(next), "{case}");
                for mode in GpuMode::ALL {
                    assert_eq!(card_lock(mode, &v), None, "{case}: {mode:?}");
                    assert!(card_visible(mode, &v, None), "{case}: {mode:?}");
                }
            }
        }

        // Without the service's support: from the metrics reading, every card locked.
        m.settings.gpu_mode_active = None;
        m.settings.gpu_mode = Some(GpuMode::Dgpu);
        m.caps.gpu_modes.clear();
        m.caps.panel_overdrive = false;
        let v = ModelView::new(&m);
        assert_eq!(v.current, Some(Dgpu));
        assert_eq!(card_lock(Hybrid, &v), Some(Lock::Unsupported(None)));
        assert_eq!(overdrive_lock(&v), Some(Lock::Unsupported(None)));
        m.service = crate::data::ServiceStatus::NotRunning {
            reason: "test".into(),
        };
        let v = ModelView::new(&m);
        assert_eq!(card_lock(Hybrid, &v), Some(Lock::Service));
    }

    #[test]
    fn igpu_only_says_why_it_is_not_offered() {
        use legion_control_core::{GpuBootReason, Unavailable};
        let mut m = demo::model(false);
        m.caps.gpu_modes = vec![GpuMode::Hybrid, GpuMode::Dgpu];
        let entry = |code: &str| Unavailable {
            feature: Feature::GpuMode,
            value: Some(IGPU_ONLY_VALUE.into()),
            reason: "English reason".into(),
            code: code.into(),
        };
        // Old service without a reason: hidden, as any mode it does not offer.
        let v = ModelView::new(&m);
        assert!(!card_visible(GpuMode::IgpuOnly, &v, None));

        for (code, line) in [
            // Nothing asked of the helper yet (e.g. right after installing): no failure.
            (
                read::CODE_GPU_BOOT_AFTER_RESTART,
                "Available after a restart",
            ),
            // iGPU only was chosen but the helper did not run.
            (
                read::CODE_GPU_BOOT_NOT_RUN,
                "Not applied at this start-up: the start-up helper did not run",
            ),
            (
                GpuBootReason::DisplayUnconfirmed.code(),
                "Not applied at this start-up: it couldn’t be confirmed that the display \
                 started on the integrated GPU",
            ),
            (
                GpuBootReason::DisplayOnDgpu.code(),
                "Not applied at this start-up: the display started on the NVIDIA GPU",
            ),
            (
                GpuBootReason::UnknownModel.code(),
                "Not applied at this start-up: not verified on this laptop model",
            ),
            (
                read::CODE_NOT_ON_THIS_MODEL,
                "Unavailable · not on this model",
            ),
            ("something-new", "Unavailable · English reason"),
        ] {
            m.caps.unavailable = vec![entry(code)];
            let v = ModelView::new(&m);
            assert!(card_visible(GpuMode::IgpuOnly, &v, None), "{code}");
            let lock = card_lock(GpuMode::IgpuOnly, &v).expect(code);
            assert_eq!(strings::lock_line(&lock), line);
            // Only the iGPU card takes it.
            assert_eq!(card_lock(GpuMode::Hybrid, &v), None);
        }
        // Every reason the start-up helper can give reads as a start-up reason.
        for reason in GpuBootReason::ALL {
            let mapped = strings::start_up_reason(reason.code());
            assert_eq!(
                mapped.is_some(),
                reason != GpuBootReason::NotRequested,
                "{reason:?}"
            );
        }
    }

    #[test]
    fn apps_layout_follows_the_power_state() {
        assert_eq!(
            AppsLayout::new(None, DgpuPower::Active),
            AppsLayout::Looking
        );
        assert_eq!(
            AppsLayout::new(Some(0), DgpuPower::Active),
            AppsLayout::Empty
        );
        assert_eq!(
            AppsLayout::new(Some(0), DgpuPower::Suspended),
            AppsLayout::Empty
        );
        assert_eq!(
            AppsLayout::new(Some(3), DgpuPower::Active),
            AppsLayout::List
        );
        assert_eq!(
            AppsLayout::new(Some(3), DgpuPower::Unknown),
            AppsLayout::List
        );
        assert_eq!(
            AppsLayout::new(Some(4), DgpuPower::Suspended),
            AppsLayout::Collapsed
        );
        assert_eq!(
            AppsLayout::new(Some(1), DgpuPower::Off),
            AppsLayout::Collapsed
        );
        // Locked by Hybrid-Auto: what keeps the GPU awake decides, not a short wake.
        for line in [
            AutoLine::Settling,
            AutoLine::Asleep,
            AutoLine::ExternalScreen,
            AutoLine::SleepDisabled,
            AutoLine::Unknown,
        ] {
            assert_eq!(AppsLayout::locked(line, 2), AppsLayout::Collapsed);
            assert_eq!(AppsLayout::locked(line, 0), AppsLayout::Empty);
        }
        assert_eq!(AppsLayout::locked(AutoLine::Programs, 2), AppsLayout::List);
    }

    #[test]
    fn panel_numbers() {
        assert_eq!(physical(2048, 1.25), 2560);
        assert_eq!(physical(2560, 1.0), 2560);
        assert_eq!(physical(1280, 0.0), 1280);
        assert_eq!(refresh_hz(165_003), Some(165));
        assert_eq!(refresh_hz(59_997), Some(60));
        assert_eq!(refresh_hz(0), None);
        assert_eq!(parse_mode("2560x1600\n"), Some((2560, 1600)));
        assert_eq!(parse_mode("1920x1080i"), Some((1920, 1080)));
        assert_eq!(parse_mode(""), None);
        assert!(is_internal_connector("eDP-2"));
        assert!(!is_internal_connector("DP-3"));
    }
}
