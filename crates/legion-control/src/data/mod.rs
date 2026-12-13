//! Everything the pages display, in one [`UiModel`], kept current by a [`Controller`].
//!
//! Live mode: local metrics are sampled on worker threads ([`metrics`]); capabilities and
//! settings come from the daemon ([`daemon`]) when it runs, and from sysfs (read-only) when it
//! does not. The GTK main loop only applies finished results.
//! What the desktop does about the charger (adaptive refresh rate, power-profile sync) comes from the
//! session, with or without the daemon ([`desktop`]).
//! What an open tile of "System status" shows in addition is read only while it is on screen
//! ([`details`]), and so are the fan speeds of the firmware on a model whose owner tested them
//! ([`firmware_fans`]).
//! Demo mode: fixed sample values from [`demo`], no I/O at all.

pub mod daemon;
pub mod demo;
pub mod desktop;
pub mod details;
pub mod firmware_fans;
pub mod metrics;

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(test)]
use futures_channel::mpsc::UnboundedReceiver;
use futures_util::StreamExt;
use gtk::glib;
use legion_control_core::{
    BatteryInfo, BatteryMode, BatteryModeRestore, Capabilities, CustomLimit, DgpuPower,
    FAN_CURVE_POINTS, FanCurve, Feature, GpuAutoStatus, GpuMode, GpuOverclock, LimitValue,
    PowerSource, PowerSourceModes, State, ThermalMode, ThermalWarning, WatchdogAction,
    profile::HardwareProfile, support::Support,
};

pub use daemon::Command;
use daemon::{DaemonEvent, DaemonHandle};
use desktop::{AdaptiveRefresh, DesktopEvent, ProfileSync};
use details::{Detail, FanControl, FansDetail, Tile};
use firmware_fans::{FanView, FanViews, FirmwareFan};
use metrics::MetricsEvent;

use crate::{i18n::verbatim, strings};

/// What a sparkline shows, however often the sensors are read.
const HISTORY_SPAN: Duration = Duration::from_secs(60);
/// The sampler's notifications never come exactly on time.
const DUE_SLACK: Duration = Duration::from_millis(250);
/// A setter still unanswered after this long gets a visible "waiting" notice even when polkit
/// did not announce a password prompt (thermal-mode writes alone take about a second).
const SLOW_SETTER: Duration = Duration::from_secs(3);
/// Retry delays after the bus connection was lost.
const BUS_RETRY: [u64; 4] = [5, 10, 30, 60];

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub model: String,
    pub cpu_name: String,
    pub gpu_name: Option<String>,
    /// GPU mode as far as sysfs shows it (Hybrid, iGPU only or dGPU only).
    pub gpu_mode: Option<GpuMode>,
    /// The laptop has a discrete GPU: one is on the PCI bus, or the model is known to have one.
    /// Without it the GPU tile and the GPU mode row are hidden. App-only, not on D-Bus.
    pub has_dgpu: bool,
    /// DMI machine type, such as “82RG”.
    pub machine_type: Option<String>,
    /// The laptop is a Lenovo: “Send my model’s data” is offered.
    pub lenovo: bool,
    /// What the project tested of this configuration; `None` before the first reading.
    pub support: Option<Support>,
    /// GNOME's Performance (the kernel's `performance`) is the firmware's Extreme mode here:
    /// Linux 6.17 and 6.18 with the GameZone driver ([`legion_control_core::profiles`]).
    pub desktop_performance_is_extreme: bool,
}

impl Default for DeviceInfo {
    /// Before the first reading everything is shown, as before.
    fn default() -> Self {
        Self {
            model: String::new(),
            cpu_name: String::new(),
            gpu_name: None,
            gpu_mode: None,
            has_dgpu: true,
            machine_type: None,
            lenovo: false,
            support: None,
            desktop_performance_is_extreme: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CpuMetrics {
    pub temp_c: Option<f64>,
    pub freq_ghz: Option<f64>,
    pub load_pct: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GpuMetrics {
    pub power: DgpuPower,
    pub temp_c: Option<f64>,
    /// Clock in MHz, load in % and power in W; only the demo has it.
    pub reading: Option<(u32, u32, u32)>,
}

impl GpuMetrics {
    /// Second line of the GPU card.
    pub fn detail(&self) -> String {
        if let Some((mhz, load, watts)) = self.reading {
            return strings::gpu_detail(mhz, load, watts);
        }
        let state = match (self.power, self.temp_c) {
            (DgpuPower::Active, Some(_)) => strings::GPU_ACTIVE_EC(),
            (DgpuPower::Active, None) => strings::GPU_ACTIVE_NO_SENSOR(),
            (DgpuPower::Suspended, _) => strings::GPU_SLEEPING(),
            (DgpuPower::Off, _) => strings::GPU_OFF(),
            (DgpuPower::Unknown, _) => "",
        };
        state.to_owned()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryInfo {
    /// `MemTotal − MemAvailable`.
    pub used_bytes: u64,
    /// `MemTotal`: what Linux can use.
    pub total_bytes: u64,
    /// Installed RAM, when it can be told; the difference to `total_bytes` is set aside at start-up
    /// for the firmware, the integrated GPU and the kernel.
    pub installed_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct DiskInfo {
    pub device: String,
    pub mount: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
    /// "ext4".
    pub fs_type: String,
    /// The [`details::Drive`] it is on.
    pub drive: String,
}

/// What the laptop is plugged into. The firmware only tells the full-power adapter from everything
/// else, never the watts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adapter {
    Battery,
    Full,
    /// A weaker charger, such as a USB-C one.
    Limited,
    /// Plugged in, but the firmware's check can't be read.
    Plugged,
}

#[derive(Clone, Debug, Default)]
pub struct PowerInfo {
    /// On a charger, any kind; `None` when that cannot be told.
    pub ac_online: Option<bool>,
    pub battery: BatteryInfo,
    /// Minutes to full (charging) or to empty (discharging) at the power that flows now. To show:
    /// [`UiModel::battery_minutes`].
    pub minutes: Option<u32>,
}

/// Values of the hardware settings. Read them through the pending-aware accessors of
/// [`UiModel`] (`panel_overdrive()`, `gpu_mode_selected()`, …), which show a setter's value
/// while it is in flight.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub thermal_mode: Option<ThermalMode>,
    /// The firmware runs Extreme, turned on outside the app (`thermal_mode` is `None` then).
    pub extreme_active: bool,
    pub battery_mode: Option<BatteryMode>,
    pub fn_lock: Option<bool>,
    pub usb_charging: Option<bool>,
    pub keyboard_backlight: Option<u32>,
    /// GPU mode as far as sysfs shows it (metrics thread), for when the daemon does not say.
    pub gpu_mode: Option<GpuMode>,
    /// Panel overdrive (daemon `panel_overdrive`).
    pub display_overdrive: Option<bool>,
    pub touchpad_lock: Option<bool>,
    pub win_key_lock: Option<bool>,
    // Firmware features and GPU modes, straight from the daemon's State.
    pub effective_thermal_mode: Option<ThermalMode>,
    pub custom_active: Option<bool>,
    pub ac_full_power: Option<bool>,
    /// The laptop's own adapter input is online (daemon `ac_online`; [`PowerInfo::ac_online`]
    /// counts any charger).
    pub ac_online: Option<bool>,
    pub fan_full_speed: Option<bool>,
    pub fan_curve: Option<FanCurve>,
    pub custom_limits: Vec<LimitValue>,
    pub thermal_warning: Option<ThermalWarning>,
    /// GPU mode of the running boot (firmware and start-up helper), `None` without the kernel
    /// module's MUX interface.
    pub gpu_mode_active: Option<GpuMode>,
    /// GPU mode change waiting for a reboot.
    pub gpu_mode_pending: Option<GpuMode>,
    /// The last change failed and may have reached the firmware: the next boot's mode is in doubt.
    pub gpu_mode_unconfirmed: bool,
    /// What Hybrid-Auto's lock service reports, `None` while it does not run. The Graphics page's
    /// `auto_now` tells what it means.
    pub gpu_auto: Option<GpuAutoStatus>,
    pub gpu_overclock: Option<GpuOverclock>,
    pub gpu_overclock_applied: Option<bool>,
    /// What the laptop runs on, any charger included; `None` when that cannot be told.
    pub power_source: Option<PowerSource>,
    /// The thermal mode per power source (daemon only).
    pub power_source_modes: Option<PowerSourceModes>,
    /// The charging mode was set back, or could not be, when the service started in this boot
    /// (daemon only; told once, `tray::charging`).
    pub battery_mode_restore: Option<BatteryModeRestore>,
}

/// A thermal mode turned on outside the app, which the app does not offer ([`UiModel::outside_mode`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutsideMode {
    /// The firmware's Extreme mode: never written by the app.
    Extreme,
    /// Custom, where the app does not offer it.
    Custom,
}

/// Captions of the Shortcuts cards; `None` hides a card whose page does not exist yet.
#[derive(Clone, Debug, Default)]
pub struct Shortcuts {
    pub macros: Option<String>,
    pub lighting: String,
    pub game_tools: Option<String>,
    pub firmware: String,
    pub firmware_badge: Option<String>,
}

/// One sparkline's samples; `range` pins the vertical scale (demo data uses the SVG's 0–32).
#[derive(Clone, Debug, Default)]
pub struct Trace {
    pub values: VecDeque<f64>,
    pub range: Option<(f64, f64)>,
}

impl Trace {
    /// Adds a reading taken `every` so often and drops what is older than [`HISTORY_SPAN`].
    fn push(&mut self, v: Option<f64>, every: Duration) {
        if let Some(v) = v {
            let len = HISTORY_SPAN.div_duration_f64(every).round().max(2.0) as usize;
            while self.values.len() >= len {
                self.values.pop_front();
            }
            self.values.push_back(v);
        }
    }

    /// The same stretch of time with a reading every `to` instead of every `from`: the points are
    /// drawn evenly spaced, so one trace must not mix both.
    fn resample(&mut self, from: Duration, to: Duration) {
        let Some(last) = self.values.len().checked_sub(1) else {
            return;
        };
        let (last, step) = (last as f64, to.div_duration_f64(from));
        self.values = (0..=(last / step) as usize)
            .rev()
            .map(|steps_ago| {
                let at = (last - steps_ago as f64 * step).max(0.0);
                let (a, b) = (self.values[at as usize], self.values[at.ceil() as usize]);
                a + (b - a) * at.fract()
            })
            .collect();
    }

    pub fn to_vec(&self) -> Vec<f64> {
        self.values.iter().copied().collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct History {
    pub cpu: Trace,
    pub gpu: Trace,
    pub fan_cpu: Trace,
    pub fan_gpu: Trace,
    /// The first two fans of [`UiModel::firmware_fans`].
    pub firmware_fans: [Trace; firmware_fans::SHOWN],
}

/// Whether a reading taken `every` so often is due again, asked when the sampler notifies.
pub fn due(last: Option<Instant>, every: Duration) -> bool {
    last.is_none_or(|t| t.elapsed() + DUE_SLACK >= every)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceStatus {
    /// First contact after start-up.
    Connecting,
    /// The user asked to start the service and the answer is pending.
    Starting,
    Running {
        version: Option<String>,
    },
    NotRunning {
        reason: String,
    },
}

/// Why a change did not work. In English, for the log; [`strings::failure`] is for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The user may not, or did not enter the password.
    NotAuthorized,
    /// There is no connection to the system service.
    Unreachable,
    /// The background service of the adaptive refresh rate was started (or stopped) without effect.
    NoAnswer,
    /// In the words of whoever refused it: the service, systemd or D-Bus.
    Refused(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotAuthorized => verbatim!("not authorized"),
            Self::Unreachable => verbatim!("the system service is not available"),
            Self::NoAnswer => verbatim!("its background service didn't answer"),
            Self::Refused(reason) => reason,
        })
    }
}

/// Why a setter is still waiting, shown above the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthNotice {
    /// polkit announced a password prompt for this caller.
    Prompt,
    /// No announcement, but the call has been running for a while.
    Slow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastTone {
    Positive,
    Negative,
}

/// A short message about the outcome of something the user did (a toast).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    pub tone: ToastTone,
    pub title: String,
    /// Shown behind a "Details" button.
    pub detail: Option<String>,
}

/// Fixed situations that `--demo --state` can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoScene {
    WaitingForAuth,
    ToastFailed,
    ToastApplied,
}

/// Rows of the Quick settings panel, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuickRow {
    GpuMode,
    DisplayOverdrive,
    AdaptiveRefresh,
    TouchpadLock,
    FnLock,
    UsbCharging,
    KeyboardBacklight,
    ChargingMode,
}

impl QuickRow {
    pub const ALL: [QuickRow; 8] = [
        Self::GpuMode,
        Self::DisplayOverdrive,
        Self::AdaptiveRefresh,
        Self::TouchpadLock,
        Self::FnLock,
        Self::UsbCharging,
        Self::KeyboardBacklight,
        Self::ChargingMode,
    ];
}

#[derive(Clone, Debug)]
pub struct UiModel {
    pub demo: bool,
    pub device: DeviceInfo,
    pub cpu: CpuMetrics,
    pub gpu: GpuMetrics,
    pub memory: Option<MemoryInfo>,
    pub disks: Vec<DiskInfo>,
    /// CPU and GPU fan RPM; `None` when the fan sensors are not available.
    pub fans: Option<[u32; 2]>,
    /// The fans of `lenovo-wmi-other` where its owner tested them
    /// ([`Self::firmware_fans_offered`]), while the Dashboard or the Performance page can be seen;
    /// empty without the kernel's device.
    pub firmware_fans: Option<Vec<FirmwareFan>>,
    pub power: PowerInfo,
    pub settings: Settings,
    pub caps: Capabilities,
    /// The adaptive refresh rate, `None` before the first look at the desktop. Independent of the
    /// service.
    pub adaptive: Option<AdaptiveRefresh>,
    /// The position its switch was just put in, until that is done.
    pub adaptive_pending: Option<bool>,
    pub profile_sync: Option<ProfileSync>,
    pub service: ServiceStatus,
    /// Setter calls in flight; their values are shown until the daemon answers.
    pub pending: Vec<Command>,
    /// Shown while a setter waits for polkit or takes unusually long.
    pub auth: Option<AuthNotice>,
    /// How often the sensors are read (Settings › Sensor refresh).
    pub sensor_refresh: Duration,
    /// The open tile of "System status".
    pub open_tile: Option<Tile>,
    /// What was read for it last, `None` until then.
    pub detail: Option<Detail>,
    pub history: History,
    pub shortcuts: Shortcuts,
}

impl UiModel {
    /// What the app knows of a laptop (a fake one, in tests) while the service does not run.
    #[cfg(test)]
    pub fn of_sysfs(sysfs: &legion_control_core::read::Sysfs) -> Self {
        let mut m = Self::empty(false);
        m.apply_device(metrics::device_info(sysfs));
        m.caps = sysfs.capabilities();
        m.apply_state(&sysfs.state());
        m.refresh_shortcuts();
        m
    }

    fn empty(demo: bool) -> Self {
        Self {
            demo,
            device: DeviceInfo::default(),
            cpu: CpuMetrics::default(),
            gpu: GpuMetrics::default(),
            memory: None,
            disks: Vec::new(),
            fans: None,
            firmware_fans: None,
            power: PowerInfo::default(),
            settings: Settings::default(),
            caps: Capabilities::default(),
            adaptive: None,
            adaptive_pending: None,
            profile_sync: None,
            service: ServiceStatus::Connecting,
            pending: Vec::new(),
            auth: None,
            sensor_refresh: metrics::DEFAULT_REFRESH,
            open_tile: None,
            detail: None,
            history: History::default(),
            shortcuts: Shortcuts::default(),
        }
    }

    /// Setters are enabled only while the daemon runs (always in demo mode).
    pub fn can_change(&self) -> bool {
        matches!(self.service, ServiceStatus::Running { .. })
    }

    /// The daemon answered at least once, either way.
    pub fn service_known(&self) -> bool {
        matches!(
            self.service,
            ServiceStatus::Running { .. } | ServiceStatus::NotRunning { .. }
        )
    }

    fn pending_value<T>(&self, pick: impl Fn(&Command) -> Option<T>) -> Option<T> {
        self.pending.iter().rev().find_map(pick)
    }

    pub fn thermal_mode(&self) -> Option<ThermalMode> {
        self.pending_value(|c| match c {
            Command::SetThermalMode(m) => Some(*m),
            _ => None,
        })
        .or(self.settings.thermal_mode)
    }

    pub fn battery_mode(&self) -> Option<BatteryMode> {
        self.pending_value(|c| match c {
            Command::SetBatteryMode(m) => Some(*m),
            _ => None,
        })
        .or(self.settings.battery_mode)
    }

    pub fn fn_lock(&self) -> Option<bool> {
        self.pending_value(|c| match c {
            Command::SetFnLock(v) => Some(*v),
            _ => None,
        })
        .or(self.settings.fn_lock)
    }

    pub fn usb_charging(&self) -> Option<bool> {
        self.pending_value(|c| match c {
            Command::SetUsbCharging(v) => Some(*v),
            _ => None,
        })
        .or(self.settings.usb_charging)
    }

    pub fn win_key_lock(&self) -> Option<bool> {
        self.pending_value(|c| match c {
            Command::SetWinKeyLock(v) => Some(*v),
            _ => None,
        })
        .or(self.settings.win_key_lock)
    }

    pub fn touchpad_lock(&self) -> Option<bool> {
        self.pending_value(|c| match c {
            Command::SetTouchpadLock(v) => Some(*v),
            _ => None,
        })
        .or(self.settings.touchpad_lock)
    }

    pub fn keyboard_backlight(&self) -> Option<u32> {
        self.pending_value(|c| match c {
            Command::SetKeyboardBacklight(v) => Some(*v),
            _ => None,
        })
        .or(self.settings.keyboard_backlight)
    }

    // Firmware-feature accessors (pending-aware like `fn_lock()`).

    pub fn panel_overdrive(&self) -> Option<bool> {
        self.pending_value(|c| match c {
            Command::SetPanelOverdrive(v) => Some(*v),
            _ => None,
        })
        .or(self.settings.display_overdrive)
    }

    pub fn fan_full_speed(&self) -> Option<bool> {
        self.pending_value(|c| match c {
            Command::SetFanFullSpeed(v) => Some(*v),
            _ => None,
        })
        .or(self.settings.fan_full_speed)
    }

    /// The curve being written, else the last one the daemon wrote.
    pub fn fan_curve(&self) -> Option<FanCurve> {
        self.pending_value(|c| match c {
            Command::SetFanCurve(curve) => Some(*curve),
            _ => None,
        })
        .or(self.settings.fan_curve)
    }

    /// The value of one custom limit (being written, else stored / applied by the daemon).
    pub fn custom_limit(&self, limit: CustomLimit) -> Option<u32> {
        self.pending_value(|c| match c {
            Command::SetCustomLimit(l, v) if *l == limit => Some(*v),
            _ => None,
        })
        .or_else(|| {
            self.settings
                .custom_limits
                .iter()
                .find(|v| v.limit == limit)
                .map(|v| v.value)
        })
    }

    /// The firmware's own value of one custom limit for Custom mode, where it reports one
    /// (lenovo-wmi-other).
    pub fn custom_limit_default(&self, limit: CustomLimit) -> Option<u32> {
        self.custom_limit_range(limit)?.default
    }

    /// Custom mode may be entered as far as the charger goes, as the service checks it: the
    /// full-power adapter where our kernel module tells it (`ac_full_power`); where Custom goes
    /// through lenovo-wmi-other, which cannot tell it, the laptop's own adapter input online.
    pub fn custom_adapter_ok(&self) -> bool {
        match self.settings.ac_full_power {
            Some(full) => full,
            None => self.caps.mainline_custom && self.settings.ac_online == Some(true),
        }
    }

    /// The watchdog's warning while it holds Custom: it left Custom for Balanced (Custom through
    /// lenovo-wmi-other), and the service refuses Custom until the CPU is cool again.
    pub fn custom_held(&self) -> Option<&ThermalWarning> {
        self.settings
            .thermal_warning
            .as_ref()
            .filter(|w| w.action == WatchdogAction::LeftCustom)
    }

    /// The firmware's range for one custom limit, if the kernel exposes it.
    pub fn custom_limit_range(
        &self,
        limit: CustomLimit,
    ) -> Option<legion_control_core::LimitRange> {
        self.caps
            .custom_limits
            .iter()
            .copied()
            .find(|r| r.limit == limit)
    }

    /// The GPU mode the user chose: a request in flight, else a change waiting for the reboot,
    /// else the running boot's mode.
    pub fn gpu_mode_selected(&self) -> Option<GpuMode> {
        self.pending_value(|c| match c {
            Command::SetGpuMode(m) => Some(*m),
            _ => None,
        })
        .or(self.settings.gpu_mode_pending)
        .or(self.settings.gpu_mode_active)
    }

    /// A change waiting for a reboot (none while a new request is in flight that cancels it).
    pub fn gpu_mode_pending(&self) -> Option<GpuMode> {
        let selected = self.gpu_mode_selected()?;
        (Some(selected) != self.settings.gpu_mode_active).then_some(selected)
    }

    /// Hybrid-Auto may be asked for. In a service without the marker, `auto` ejects the dGPU while
    /// the desktop runs.
    pub fn gpu_auto_offered(&self) -> bool {
        self.caps.gpu_auto_lock && self.caps.gpu_modes.contains(&GpuMode::Auto)
    }

    pub fn gpu_overclock(&self) -> Option<GpuOverclock> {
        self.pending_value(|c| match c {
            Command::SetGpuOverclock(oc) => Some(*oc),
            _ => None,
        })
        .or(self.settings.gpu_overclock)
    }

    /// The thermal mode per power source, as chosen last.
    pub fn power_source_modes(&self) -> Option<PowerSourceModes> {
        self.pending_value(|c| match c {
            Command::SetPowerSourceModes(modes) => Some(*modes),
            _ => None,
        })
        .or(self.settings.power_source_modes)
    }

    /// What the laptop is plugged into, `None` when not even that can be told.
    pub fn adapter(&self) -> Option<Adapter> {
        // Read together with the class. Still on battery there: the class is from before the cable
        // was plugged in and says nothing about this charger.
        let before = self.settings.power_source == Some(PowerSource::Battery);
        match (self.power.ac_online, self.settings.ac_full_power) {
            (Some(false), _) => Some(Adapter::Battery),
            (_, Some(true)) => Some(Adapter::Full),
            (Some(true), Some(false)) if !before => Some(Adapter::Limited),
            (Some(true), _) => Some(Adapter::Plugged),
            (None, _) => None,
        }
    }

    /// Minutes until the battery is full or empty. `None` also while Conservation mode takes it to its
    /// limit, up or down: it gets neither full nor empty then.
    pub fn battery_minutes(&self) -> Option<u32> {
        let charging = self.power.battery.status.as_deref() == Some(verbatim!("Charging"));
        let to_the_limit = self.battery_mode() == Some(BatteryMode::Conservation)
            && (charging || self.power.ac_online == Some(true));
        self.power.minutes.filter(|_| !to_the_limit)
    }

    /// The highest CPU temperature in the minute that the tile's chart shows.
    pub fn cpu_peak_c(&self) -> Option<f64> {
        if self.demo {
            return Some(demo::CPU_PEAK_C);
        }
        self.history.cpu.values.iter().copied().reduce(f64::max)
    }

    /// The mounted filesystems of a [`details::Drive`].
    pub fn filesystems<'a>(&'a self, drive: &'a str) -> impl Iterator<Item = &'a DiskInfo> {
        self.disks.iter().filter(move |d| d.drive == drive)
    }

    /// What decides about the fans right now; `None` without fan sensors, and in Custom mode while
    /// nobody can say whether the firmware runs it.
    pub fn fan_control(&self, fans: &FansDetail) -> Option<FanControl> {
        self.fans?;
        let s = &self.settings;
        Some(if s.thermal_warning.is_some() {
            FanControl::Watchdog
        } else if self.fan_full_speed().or(fans.full_speed) == Some(true) {
            FanControl::FullSpeed
        } else {
            match s.custom_active {
                Some(true) if s.fan_curve.is_some() => FanControl::Curve,
                None if s.thermal_mode == Some(ThermalMode::Custom) => return None,
                _ => FanControl::Automatic,
            }
        })
    }

    /// Custom is being entered (the daemon initialises the firmware slots; takes over a second).
    pub fn custom_preparing(&self) -> bool {
        self.pending
            .contains(&Command::SetThermalMode(ThermalMode::Custom))
    }

    /// Short translated reason why `feature` (optionally one `value` of it) cannot be used.
    pub fn unavailable(&self, feature: Feature, value: Option<&str>) -> Option<String> {
        self.caps
            .unavailable
            .iter()
            .find(|u| u.feature == feature && u.value.as_deref() == value)
            .map(|u| strings::unavailable_reason(&u.code, &u.reason))
    }

    pub fn thermal_mode_selectable(&self, mode: ThermalMode) -> bool {
        self.caps.thermal_modes.contains(&mode)
    }

    /// Why a thermal mode can't be chosen: its own reason, else, while it is not offered, why there
    /// are no thermal modes at all (a kernel before 6.17, a list that can't be read).
    pub fn thermal_mode_unavailable(&self, mode: ThermalMode) -> Option<String> {
        self.unavailable(Feature::ThermalMode, Some(mode.as_profile()))
            .or_else(|| {
                (!self.thermal_mode_selectable(mode))
                    .then(|| self.unavailable(Feature::ThermalMode, None))
                    .flatten()
            })
    }

    /// Why no thermal mode is offered at all, when that is known.
    pub fn thermal_modes_missing(&self) -> Option<String> {
        self.caps
            .thermal_modes
            .is_empty()
            .then(|| self.unavailable(Feature::ThermalMode, None))
            .flatten()
    }

    /// Why the support list keeps `feature` off on this laptop (not tested here, another BIOS or
    /// graphics card, a conflicting module), rather than a driver that is missing right now.
    pub fn refused_here(&self, feature: Feature) -> Option<String> {
        self.caps
            .unavailable
            .iter()
            .find(|u| {
                u.feature == feature
                    && u.value.is_none()
                    && legion_control_core::support::is_gate_code(&u.code)
            })
            .map(|u| strings::unavailable_reason(&u.code, &u.reason))
    }

    /// The Dashboard and the Performance page show the fans of `lenovo-wmi-other`
    /// ([`Self::firmware_fans`]) in place of our kernel module's: the owner of this machine type
    /// tested them.
    pub fn firmware_fans_offered(&self) -> bool {
        self.device
            .support
            .as_ref()
            .is_some_and(Support::firmware_fans)
    }

    /// The fan speeds stay off because the app was not tested on this model.
    pub fn fans_not_tested(&self) -> bool {
        self.caps.unavailable.iter().any(|u| {
            u.feature == Feature::FanSensors
                && u.code == legion_control_core::support::CODE_NOT_TESTED
        })
    }

    /// The hardware profile, where the project tested this configuration
    /// ([`legion_control_core::support`]).
    pub fn profile(&self) -> Option<&'static HardwareProfile> {
        self.device.support.as_ref()?.profile
    }

    /// A mode that runs although it was not chosen here and cannot be chosen here: Extreme, or
    /// Custom where it is not offered. Nothing while a mode change is on its way.
    pub fn outside_mode(&self) -> Option<OutsideMode> {
        let switching = self
            .pending
            .iter()
            .any(|c| matches!(c, Command::SetThermalMode(_)));
        if switching {
            return None;
        }
        if self.settings.extreme_active {
            return Some(OutsideMode::Extreme);
        }
        let offered = &self.caps.thermal_modes;
        (self.settings.thermal_mode == Some(ThermalMode::Custom)
            && !offered.is_empty()
            && !offered.contains(&ThermalMode::Custom))
        .then_some(OutsideMode::Custom)
    }

    pub fn quick_rows(&self) -> Vec<QuickRow> {
        QuickRow::ALL
            .into_iter()
            .filter(|row| match row {
                // Neither a mode to show nor one to choose: no row.
                QuickRow::GpuMode => {
                    let shown = self.settings.gpu_mode_active.or(self.settings.gpu_mode);
                    self.device.has_dgpu && (shown.is_some() || !self.caps.gpu_modes.is_empty())
                }
                QuickRow::DisplayOverdrive => {
                    self.caps.panel_overdrive || self.settings.display_overdrive.is_some()
                }
                QuickRow::AdaptiveRefresh => self.adaptive.is_some(),
                QuickRow::TouchpadLock => self.settings.touchpad_lock.is_some(),
                QuickRow::FnLock => self.caps.fn_lock,
                QuickRow::UsbCharging => self.caps.usb_charging,
                QuickRow::KeyboardBacklight => self.caps.keyboard_backlight_max.is_some(),
                QuickRow::ChargingMode => !self.caps.battery_modes.is_empty(),
            })
            .collect()
    }

    fn apply_state(&mut self, state: &State) {
        self.settings.thermal_mode = state.thermal_mode;
        self.settings.extreme_active = state.extreme_active;
        self.settings.battery_mode = state.battery_mode;
        self.settings.fn_lock = state.fn_lock;
        self.settings.usb_charging = state.usb_charging;
        self.settings.keyboard_backlight = state.keyboard_backlight;
        self.settings.win_key_lock = state.win_key_lock;
        self.settings.touchpad_lock = state.touchpad_lock;
        self.settings.display_overdrive = state.panel_overdrive;
        self.settings.effective_thermal_mode = state.effective_thermal_mode;
        self.settings.custom_active = state.custom_active;
        self.settings.ac_full_power = state.ac_full_power;
        self.settings.ac_online = state.ac_online;
        self.settings.fan_full_speed = state.fan_full_speed;
        self.settings.fan_curve = state.fan_curve;
        self.settings.custom_limits = state.custom_limits.clone();
        self.settings.thermal_warning = state.thermal_warning.clone();
        self.settings.gpu_mode_active = state.gpu_mode;
        self.settings.gpu_mode_pending = state.gpu_mode_pending;
        self.settings.gpu_mode_unconfirmed = state.gpu_mode_unconfirmed;
        self.settings.gpu_auto = state.gpu_auto.clone();
        self.settings.gpu_overclock = state.gpu_overclock;
        self.settings.gpu_overclock_applied = state.gpu_overclock_applied;
        self.settings.power_source = state.power_source;
        self.settings.power_source_modes = state.power_source_modes;
        self.settings.battery_mode_restore = state.battery_mode_restore;
        if self.fans.is_none() && self.caps.fan_sensors && state.fans.len() >= 2 {
            self.fans = Some([state.fans[0].rpm, state.fans[1].rpm]);
        }
        self.refresh_shortcuts();
    }

    fn apply_device(&mut self, device: DeviceInfo) {
        self.settings.gpu_mode = device.gpu_mode;
        self.device = device;
    }

    fn apply_sample(&mut self, s: metrics::Sample) {
        self.cpu = s.cpu;
        // `resuming`/`suspending` read as Unknown; keep the settled state through the transition
        // so the GPU card does not flicker.
        if s.dgpu != DgpuPower::Unknown || self.gpu.power == DgpuPower::Unknown {
            self.gpu.power = s.dgpu;
        }
        let active = self.gpu.power == DgpuPower::Active;
        self.gpu.temp_c = if active { s.ec_gpu_temp } else { None };
        if !active {
            // The trace restarts when the GPU wakes instead of showing stale readings.
            self.history.gpu.values.clear();
        }
        self.memory = s.memory;
        self.fans = s.fans;
        self.firmware_fans = s.firmware_fans;
        self.power.minutes = s.minutes;
        self.power.battery = s.battery;
        self.power.ac_online = s.ac_online;
        // A local reading may race with the daemon's first answer: the daemon wins.
        if !self.can_change() {
            if let Some(caps) = s.local_caps {
                self.caps = caps;
            }
            if let Some(state) = &s.local_state {
                self.apply_state(state);
            }
        }
        let every = self.sensor_refresh;
        self.history.cpu.push(self.cpu.temp_c, every);
        self.history.gpu.push(self.gpu.temp_c, every);
        if let Some([a, b]) = self.fans {
            self.history.fan_cpu.push(Some(a as f64), every);
            self.history.fan_gpu.push(Some(b as f64), every);
        }
        let traces = &mut self.history.firmware_fans;
        match &self.firmware_fans {
            Some(fans) => {
                for (trace, fan) in traces.iter_mut().zip(fans) {
                    trace.push(fan.rpm.map(f64::from), every);
                }
                // A fan the chip no longer reports: its line goes, and starts again if it comes back.
                for trace in traces.iter_mut().skip(fans.len()) {
                    trace.values.clear();
                }
            }
            // Out of sight: the lines start again when a page shows them.
            None => traces.iter_mut().for_each(|t| t.values.clear()),
        }
        self.refresh_shortcuts();
    }

    fn set_sensor_refresh(&mut self, every: Duration) {
        let before = std::mem::replace(&mut self.sensor_refresh, every);
        // Demo data is fixed, not samples.
        if before != every && !self.demo {
            let h = &mut self.history;
            let traces = [&mut h.cpu, &mut h.gpu, &mut h.fan_cpu, &mut h.fan_gpu];
            for trace in traces.into_iter().chain(&mut h.firmware_fans) {
                trace.resample(before, every);
            }
        }
    }

    /// Puts the texts that the model holds into the app's language.
    fn translate(&mut self) {
        if self.demo {
            self.shortcuts = demo::shortcuts();
        } else {
            self.refresh_shortcuts();
        }
    }

    /// Under the shortcut to the Keyboard page: the backlight's level, else what the page has.
    /// Empty when it has neither a backlight nor a key lock.
    fn lighting_caption(&self) -> String {
        let caps = &self.caps;
        let backlight = caps.keyboard_backlight_max;
        let locks = caps.win_key_lock || caps.touchpad_lock;
        match (self.keyboard_backlight(), backlight) {
            (Some(level), Some(max)) => strings::keyboard_level(level, max),
            // Before the first answer, as the page will be.
            _ if !self.service_known() && caps.model.is_empty() => {
                strings::SC_LIGHTING_SUB().into()
            }
            (_, Some(_)) if locks || caps.fn_lock => strings::SC_LIGHTING_SUB().into(),
            (_, Some(_)) => strings::KBD_BACKLIGHT().into(),
            (_, None) if locks => strings::SC_KEY_LOCKS().into(),
            (_, None) if caps.fn_lock => strings::FN_LOCK().into(),
            (_, None) => String::new(),
        }
    }

    fn refresh_shortcuts(&mut self) {
        if self.demo {
            return;
        }
        self.shortcuts = Shortcuts {
            // The user-session engines know their own counts; `None` hides the card.
            macros: crate::macros::shortcut_caption(),
            lighting: self.lighting_caption(),
            game_tools: crate::games::shortcut_caption(),
            firmware: strings::SC_FIRMWARE_SUB().into(),
            firmware_badge: None,
        };
    }
}

type Listener = Rc<dyn Fn(&UiModel)>;
type ToastSink = Rc<dyn Fn(Toast)>;
/// A callback for the service's first answer; empty once it ran.
type Waiter = Rc<Cell<Option<Box<dyn FnOnce()>>>>;
/// The fan curve that the user drew and did not apply yet.
pub type CurveDraft = Rc<Cell<Option<[u8; FAN_CURVE_POINTS]>>>;

struct Inner {
    model: RefCell<UiModel>,
    /// Set by the screenshot mode: the view must not change after it has been painted.
    frozen: Cell<bool>,
    /// The window's content.
    listeners: RefCell<Vec<Listener>>,
    /// What stays when that is made again.
    followers: RefCell<Vec<Listener>>,
    toast_sink: RefCell<Option<ToastSink>>,
    metrics: Option<metrics::Handle>,
    daemon: Option<DaemonHandle>,
    desktop: Option<desktop::Handle>,
    details: Option<details::Handle>,
    /// The Dashboard is on screen ([`Controller::show_details`]).
    details_shown: Cell<bool>,
    /// Shared with the metrics thread: which pages that show the fans of the firmware can be seen
    /// ([`Controller::show_fans`]).
    fan_views: FanViews,
    /// Shared with the metrics thread: while true it does not read settings from sysfs.
    daemon_running: Arc<AtomicBool>,
    /// Commands the user stopped waiting for (Cancel); their outcome is not reported.
    abandoned: RefCell<Vec<Command>>,
    /// The next service answer replies to the user's "Start service".
    user_reconnect: Cell<bool>,
    bus_retries: Cell<usize>,
    /// Callbacks waiting for the first service answer (see [`Controller::on_service_known`]).
    waiters: RefCell<Vec<Waiter>>,
    curve_draft: CurveDraft,
}

/// Owns the [`UiModel`] and fans changes out to the pages.
#[derive(Clone)]
pub struct Controller(Rc<Inner>);

impl Controller {
    fn new(
        model: UiModel,
        metrics: Option<metrics::Handle>,
        daemon: Option<DaemonHandle>,
        desktop: Option<desktop::Handle>,
        details: Option<details::Handle>,
        daemon_running: Arc<AtomicBool>,
        fan_views: FanViews,
    ) -> Self {
        Self(Rc::new(Inner {
            model: RefCell::new(model),
            frozen: Cell::default(),
            listeners: RefCell::default(),
            followers: RefCell::default(),
            toast_sink: RefCell::default(),
            metrics,
            daemon,
            desktop,
            details,
            details_shown: Cell::default(),
            fan_views,
            daemon_running,
            abandoned: RefCell::default(),
            user_reconnect: Cell::default(),
            bus_retries: Cell::default(),
            waiters: RefCell::default(),
            curve_draft: CurveDraft::default(),
        }))
    }

    pub fn demo(service_down: bool) -> Self {
        let model = demo::start(service_down);
        let views = FanViews::default();
        Self::new(model, None, None, None, None, Arc::default(), views)
    }

    /// Starts the metrics threads and connects to the daemon (on its own thread).
    pub fn live() -> Self {
        let daemon_running = Arc::new(AtomicBool::new(false));
        let fan_views = FanViews::default();
        let (metrics, mut samples) = metrics::spawn(daemon_running.clone(), fan_views.clone());
        let (handle, mut events) = daemon::spawn();
        let (desktop, mut seen) = desktop::spawn();
        let (details, mut read) = details::spawn();
        let model = UiModel::empty(false);
        let ctrl = Self::new(
            model,
            Some(metrics),
            Some(handle),
            Some(desktop),
            Some(details),
            daemon_running,
            fan_views,
        );

        let weak = ctrl.downgrade();
        glib::spawn_future_local(async move {
            while let Some(event) = samples.next().await {
                let Some(ctrl) = Controller::upgrade(&weak) else {
                    break;
                };
                ctrl.on_metrics(event);
            }
        });
        let weak = ctrl.downgrade();
        glib::spawn_future_local(async move {
            while let Some(event) = events.next().await {
                let Some(ctrl) = Controller::upgrade(&weak) else {
                    break;
                };
                ctrl.on_event(event);
            }
        });
        let weak = ctrl.downgrade();
        glib::spawn_future_local(async move {
            while let Some(event) = seen.next().await {
                let Some(ctrl) = Controller::upgrade(&weak) else {
                    break;
                };
                ctrl.on_desktop(event);
            }
        });
        let weak = ctrl.downgrade();
        glib::spawn_future_local(async move {
            while let Some(detail) = read.next().await {
                let Some(ctrl) = Controller::upgrade(&weak) else {
                    break;
                };
                ctrl.on_detail(detail);
            }
        });
        ctrl
    }

    fn downgrade(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    fn upgrade(weak: &Weak<Inner>) -> Option<Self> {
        weak.upgrade().map(Self)
    }

    /// Calls `f` now and after every change, for as long as the window's content exists.
    pub fn subscribe(&self, f: impl Fn(&UiModel) + 'static) {
        f(&self.0.model.borrow());
        self.0.listeners.borrow_mut().push(Rc::new(f));
    }

    /// [`Self::subscribe`] for what is not part of the window.
    pub fn follow(&self, f: impl Fn(&UiModel) + 'static) {
        f(&self.0.model.borrow());
        self.0.followers.borrow_mut().push(Rc::new(f));
    }

    /// Before the window's content is made again in another language: releases the old one.
    pub fn release_views(&self) {
        // Dropped without a borrow: a page may use the controller on its way out.
        let views = self.0.listeners.take();
        self.0.toast_sink.replace(None);
        drop(views);
        self.0.model.borrow_mut().translate();
    }

    /// Where outcomes of user actions are reported (the window's toast area).
    pub fn set_toast_sink(&self, f: impl Fn(Toast) + 'static) {
        self.0.toast_sink.replace(Some(Rc::new(f)));
    }

    /// Drops every listener and callback, which hold the widgets; the window calls this when it
    /// is destroyed so the model, the pages and the worker threads are released.
    pub fn shutdown(&self) {
        self.0.listeners.borrow_mut().clear();
        self.0.followers.borrow_mut().clear();
        self.0.toast_sink.replace(None);
        self.0.waiters.borrow_mut().clear();
    }

    /// Kept here because the page is made again in another language.
    pub fn curve_draft(&self) -> CurveDraft {
        self.0.curve_draft.clone()
    }

    /// Runs `f` once the service has answered (either way) or after its own `timeout`, whichever
    /// comes first. The window is presented this way so the "service not running" banner is part of
    /// the first frame instead of pushing the page down a moment later.
    pub fn on_service_known(&self, timeout: Duration, f: impl FnOnce() + 'static) {
        if self.with_model(UiModel::service_known) {
            return f();
        }
        let waiter: Waiter = Rc::new(Cell::new(Some(Box::new(f))));
        // Weak: `shutdown` drops the callback.
        let weak = Rc::downgrade(&waiter);
        self.0.waiters.borrow_mut().push(waiter);
        glib::timeout_add_local_once(timeout, move || {
            if let Some(f) = weak.upgrade().and_then(|w| w.take()) {
                f();
            }
        });
    }

    fn release_waiters(&self) {
        let waiters = std::mem::take(&mut *self.0.waiters.borrow_mut());
        for f in waiters.iter().filter_map(|w| w.take()) {
            f();
        }
    }

    /// True once live data is complete enough to show: the daemon answered (either way), the
    /// desktop too, CPU load has two samples and an open tile its details. Demo data is always
    /// settled.
    pub fn is_settled(&self) -> bool {
        self.with_model(|m| {
            let seen = m.service_known() && m.adaptive.is_some();
            let details = m.open_tile.is_none() || m.detail.is_some();
            m.demo || (seen && details && m.cpu.load_pct.is_some())
        })
    }

    pub fn with_model<R>(&self, f: impl FnOnce(&UiModel) -> R) -> R {
        f(&self.0.model.borrow())
    }

    /// Stops pushing model changes to the pages (screenshots).
    pub fn freeze(&self) {
        self.0.frozen.set(true);
    }

    pub fn notify(&self) {
        if self.0.frozen.get() {
            return;
        }
        let followers = self.0.followers.borrow().clone();
        let listeners = self.0.listeners.borrow().clone();
        let model = self.0.model.borrow().clone();
        for l in followers.into_iter().chain(listeners) {
            l(&model);
        }
    }

    pub fn update_demo(&self, f: impl FnOnce(&mut UiModel)) {
        {
            let mut m = self.0.model.borrow_mut();
            f(&mut m);
            m.detail = m.open_tile.map(|tile| demo::detail(tile, &m));
        }
        self.notify();
    }

    pub fn toast(&self, toast: Toast) {
        let sink = self.0.toast_sink.borrow().clone();
        if let Some(sink) = sink {
            sink(toast);
        }
    }

    /// Puts the demo into one of the fixed situations.
    pub fn demo_scene(&self, scene: DemoScene) {
        match scene {
            DemoScene::WaitingForAuth => self.update_demo(|m| {
                m.pending.push(Command::SetThermalMode(ThermalMode::Quiet));
                m.auth = Some(AuthNotice::Prompt);
            }),
            DemoScene::ToastFailed => self.toast(Toast {
                tone: ToastTone::Negative,
                title: strings::could_not_change(Command::SetThermalMode(ThermalMode::Quiet))
                    .into(),
                detail: Some(strings::TOAST_NOT_AUTHORIZED().into()),
            }),
            DemoScene::ToastApplied => self.toast(Toast {
                tone: ToastTone::Positive,
                title: strings::SERVICE_STARTED().into(),
                detail: None,
            }),
        }
    }

    pub fn send(&self, command: Command) {
        // Whatever a page asks for: this one must never reach an older service.
        if command == Command::SetGpuMode(GpuMode::Auto)
            && !self.with_model(UiModel::gpu_auto_offered)
        {
            tracing::warn!("Hybrid-Auto is not offered by this service; not asked for");
            return;
        }
        if matches!(command, Command::SetPowerSourceModes(_))
            && !self.with_model(|m| m.caps.power_source_modes)
        {
            tracing::warn!("this service has no thermal mode per power source; not asked for");
            return;
        }
        let Some(daemon) = &self.0.daemon else {
            // Demo: apply locally.
            self.update_demo(|m| demo::apply(m, command));
            return;
        };
        if command == Command::Reconnect {
            {
                let mut m = self.0.model.borrow_mut();
                if matches!(m.service, ServiceStatus::NotRunning { .. }) {
                    m.service = ServiceStatus::Starting;
                }
            }
            self.0.user_reconnect.set(true);
            if !daemon.send(command) {
                self.worker_gone();
            }
            self.notify();
            return;
        }

        if !self.with_model(UiModel::can_change) {
            return;
        }
        self.0.model.borrow_mut().pending.push(command);
        if !daemon.send(command) {
            self.0.model.borrow_mut().pending.pop();
            self.worker_gone();
        } else {
            let weak = self.downgrade();
            glib::timeout_add_local_once(SLOW_SETTER, move || {
                let Some(ctrl) = Controller::upgrade(&weak) else {
                    return;
                };
                let changed = {
                    let mut m = ctrl.0.model.borrow_mut();
                    let waiting = m.pending.contains(&command) && m.auth.is_none();
                    if waiting {
                        m.auth = Some(AuthNotice::Slow);
                    }
                    waiting
                };
                if changed {
                    ctrl.notify();
                }
            });
        }
        self.notify();
    }

    /// How often the sensors are read from now on. Saving it is the Settings page's part.
    pub fn set_sensor_refresh(&self, every: Duration) {
        self.0.model.borrow_mut().set_sensor_refresh(every);
        if let Some(metrics) = &self.0.metrics {
            let _ = metrics.send(every);
        }
        self.request_details();
        self.notify();
    }

    /// Opens a tile of "System status"; `None` closes it. What it shows in addition follows in
    /// [`UiModel::detail`], and is read only while [`Self::show_details`] says that it can be seen.
    pub fn open_tile(&self, tile: Option<Tile>) {
        {
            let mut m = self.0.model.borrow_mut();
            if m.open_tile == tile {
                return;
            }
            m.open_tile = tile;
            m.detail = tile.filter(|_| m.demo).map(|tile| demo::detail(tile, &m));
        }
        self.request_details();
        self.notify();
    }

    /// Whether the Dashboard is on screen.
    pub fn show_details(&self, shown: bool) {
        if self.0.details_shown.replace(shown) != shown {
            self.request_details();
        }
        self.show_fans(FanView::Dashboard, shown);
    }

    /// Whether a page that shows the fans of the firmware is on screen: the metrics thread reads
    /// them only while one is ([`firmware_fans`]). The first reading comes with the next sample.
    pub fn show_fans(&self, view: FanView, shown: bool) {
        self.0.fan_views.set(view, shown);
    }

    fn request_details(&self) {
        if let Some(details) = &self.0.details {
            let tile = self.with_model(|m| Some((m.open_tile?, m.sensor_refresh)));
            let _ = details.send(tile.filter(|_| self.0.details_shown.get()));
        }
    }

    fn on_detail(&self, detail: Detail) {
        {
            let mut m = self.0.model.borrow_mut();
            if m.open_tile != Some(detail.tile()) {
                return; // closed while it was being read
            }
            m.detail = Some(detail);
        }
        self.notify();
    }

    /// Turns the adaptive refresh rate on or off. Not a service setting: it belongs to the user's
    /// session.
    pub fn set_adaptive_refresh(&self, on: bool) {
        let Some(desktop) = &self.0.desktop else {
            self.update_demo(|m| demo::set_adaptive_refresh(m, on));
            return;
        };
        if desktop.send(desktop::Request::AdaptiveRefresh(on)).is_ok() {
            self.0.model.borrow_mut().adaptive_pending = Some(on);
        }
        self.notify();
    }

    /// Asks the desktop again, for a page that shows what it does.
    pub fn look_at_desktop(&self) {
        if let Some(desktop) = &self.0.desktop {
            let _ = desktop.send(desktop::Request::Look);
        }
    }

    fn on_desktop(&self, event: DesktopEvent) {
        let mut toast = None;
        {
            let mut m = self.0.model.borrow_mut();
            match event {
                DesktopEvent::Seen(seen) => {
                    m.adaptive = Some(seen.refresh);
                    m.profile_sync = Some(seen.sync);
                }
                DesktopEvent::Status(status) => {
                    if let Some(adaptive) = &mut m.adaptive {
                        adaptive.status = status;
                    }
                }
                DesktopEvent::Switched(result) => {
                    m.adaptive_pending = None;
                    if let Err(e) = result {
                        tracing::warn!("adaptive refresh rate: {e}");
                        toast = Some(Toast {
                            tone: ToastTone::Negative,
                            title: strings::REFRESH_FAILED().into(),
                            detail: Some(strings::failure(&e)),
                        });
                    }
                }
            }
        }
        if let Some(toast) = toast {
            self.toast(toast);
        }
        self.notify();
    }

    /// Stops waiting for the setters in flight: their optimistic values give way to the last
    /// known state again. The daemon may still apply them if the user authenticates, which then
    /// shows up through its StateChanged signal.
    pub fn cancel_pending(&self) {
        {
            let mut m = self.0.model.borrow_mut();
            self.0.abandoned.borrow_mut().append(&mut m.pending);
            m.auth = None;
        }
        self.notify();
    }

    fn worker_gone(&self) {
        let mut m = self.0.model.borrow_mut();
        m.service = ServiceStatus::NotRunning {
            reason: verbatim!("D-Bus worker stopped").into(),
        };
        self.0.daemon_running.store(false, Ordering::Relaxed);
    }

    fn on_metrics(&self, event: MetricsEvent) {
        let interval = matches!(event, MetricsEvent::Refresh(_));
        {
            let mut m = self.0.model.borrow_mut();
            match event {
                MetricsEvent::Refresh(every) => m.set_sensor_refresh(every),
                MetricsEvent::Device(device) => m.apply_device(device),
                MetricsEvent::Sample(sample) => m.apply_sample(*sample),
                MetricsEvent::Disks(disks) => m.disks = disks,
            }
        }
        if interval {
            self.request_details();
        }
        self.notify();
    }

    fn on_event(&self, event: DaemonEvent) {
        let mut toast = None;
        let bus_lost = matches!(event, DaemonEvent::BusLost(_));
        {
            let mut m = self.0.model.borrow_mut();
            let user_reconnect = self.0.user_reconnect.get();
            match event {
                DaemonEvent::Connected {
                    caps,
                    state,
                    version,
                } => {
                    tracing::info!(
                        "connected to legion-controld {}",
                        version.as_deref().unwrap_or("?")
                    );
                    if user_reconnect && !m.can_change() {
                        toast = Some(Toast {
                            tone: ToastTone::Positive,
                            title: strings::SERVICE_STARTED().into(),
                            detail: None,
                        });
                    }
                    self.0.user_reconnect.set(false);
                    self.0.bus_retries.set(0);
                    m.caps = *caps;
                    m.service = ServiceStatus::Running { version };
                    m.apply_state(&state);
                }
                DaemonEvent::State(state) => m.apply_state(&state),
                DaemonEvent::Disconnected(reason) | DaemonEvent::BusLost(reason) => {
                    tracing::info!("daemon not available: {reason}");
                    if user_reconnect {
                        toast = Some(Toast {
                            tone: ToastTone::Negative,
                            title: strings::SERVICE_START_FAILED().into(),
                            detail: Some(reason.clone()),
                        });
                        self.0.user_reconnect.set(false);
                    }
                    if !bus_lost {
                        // The bus works; the owner watch notices when the service appears.
                        self.0.bus_retries.set(0);
                    }
                    m.service = ServiceStatus::NotRunning { reason };
                    m.pending.clear();
                    m.auth = None;
                }
                DaemonEvent::AuthPrompt(command) => {
                    if m.pending.contains(&command) {
                        m.auth = Some(AuthNotice::Prompt);
                    }
                }
                DaemonEvent::CommandDone { command, result } => {
                    if let Some(i) = m.pending.iter().position(|c| *c == command) {
                        m.pending.remove(i);
                    }
                    if m.pending.is_empty() {
                        m.auth = None;
                    }
                    let mut abandoned = self.0.abandoned.borrow_mut();
                    let was_abandoned = match abandoned.iter().position(|c| *c == command) {
                        Some(i) => {
                            abandoned.remove(i);
                            true
                        }
                        None => false,
                    };
                    if let Err(e) = result {
                        tracing::warn!("{command:?} failed: {e}");
                        if !was_abandoned {
                            toast = Some(Toast {
                                tone: ToastTone::Negative,
                                title: strings::could_not_change(command).into(),
                                detail: Some(strings::failure(&e)),
                            });
                        }
                    }
                }
            }
            self.0
                .daemon_running
                .store(m.can_change(), Ordering::Relaxed);
        }
        if bus_lost {
            self.schedule_bus_retry();
        }
        if self.with_model(UiModel::service_known) {
            self.release_waiters();
        }
        if let Some(toast) = toast {
            self.toast(toast);
        }
        self.notify();
    }

    /// Reopens a lost bus connection after a growing delay, without touching the banner.
    fn schedule_bus_retry(&self) {
        let attempt = self.0.bus_retries.get();
        self.0.bus_retries.set(attempt + 1);
        let delay = BUS_RETRY[attempt.min(BUS_RETRY.len() - 1)];
        let weak = self.downgrade();
        glib::timeout_add_seconds_local_once(delay as u32, move || {
            let Some(ctrl) = Controller::upgrade(&weak) else {
                return;
            };
            let lost = matches!(
                ctrl.with_model(|m| m.service.clone()),
                ServiceStatus::NotRunning { .. }
            );
            if let (true, Some(daemon)) = (lost, &ctrl.0.daemon)
                && !daemon.send(Command::Reconnect)
            {
                ctrl.worker_gone();
                ctrl.notify();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shortcut to the Keyboard page names what the page has.
    #[test]
    fn the_lighting_shortcut_names_what_there_is() {
        use legion_control_core::fake::FakeLaptop;
        let caption = |name: &str| {
            UiModel::of_sysfs(FakeLaptop::new(name).sysfs())
                .shortcuts
                .lighting
        };
        // The backlight's level where it is known.
        assert_eq!(caption("82wm-linux-7.3"), strings::keyboard_level(0, 2));
        // Neither a backlight nor a key lock but Fn lock (an RGB keyboard).
        assert_eq!(caption("83f5"), strings::FN_LOCK());
        let mut m = UiModel::of_sysfs(FakeLaptop::new("83f5").sysfs());
        m.caps.fn_lock = false;
        assert_eq!(m.lighting_caption(), "");
        m.caps.touchpad_lock = true;
        assert_eq!(m.lighting_caption(), strings::SC_KEY_LOCKS());
        m.caps.keyboard_backlight_max = Some(2);
        assert_eq!(m.lighting_caption(), strings::SC_LIGHTING_SUB());
        m.caps.touchpad_lock = false;
        assert_eq!(m.lighting_caption(), strings::KBD_BACKLIGHT());
        // Before anything is known, as before.
        assert_eq!(
            UiModel::empty(false).lighting_caption(),
            strings::SC_LIGHTING_SUB()
        );
    }

    fn controller() -> (
        Controller,
        UnboundedReceiver<Command>,
        Rc<RefCell<Vec<Toast>>>,
    ) {
        let (handle, commands) = daemon::channel();
        let model = UiModel::empty(false);
        let views = FanViews::default();
        let ctrl = Controller::new(model, None, Some(handle), None, None, Arc::default(), views);
        let toasts = Rc::new(RefCell::new(Vec::new()));
        let sink = toasts.clone();
        ctrl.set_toast_sink(move |t| sink.borrow_mut().push(t));
        (ctrl, commands, toasts)
    }

    fn connected() -> DaemonEvent {
        let state = State {
            fn_lock: Some(false),
            ..State::default()
        };
        let caps = Capabilities {
            fn_lock: true,
            ..Capabilities::default()
        };
        DaemonEvent::Connected {
            caps: Box::new(caps),
            state: Box::new(state),
            version: None,
        }
    }

    fn service(ctrl: &Controller) -> ServiceStatus {
        ctrl.with_model(|m| m.service.clone())
    }

    #[test]
    fn firmware_accessors_show_pending_values() {
        let mut m = UiModel::empty(false);
        m.apply_state(&State {
            gpu_mode: Some(GpuMode::Hybrid),
            gpu_mode_pending: Some(GpuMode::Dgpu),
            panel_overdrive: Some(true),
            custom_limits: vec![LimitValue {
                limit: CustomLimit::CpuPeak,
                value: 90,
            }],
            ..State::default()
        });
        assert_eq!(m.gpu_mode_selected(), Some(GpuMode::Dgpu));
        assert_eq!(m.gpu_mode_pending(), Some(GpuMode::Dgpu));
        assert_eq!(m.panel_overdrive(), Some(true));
        assert_eq!(m.custom_limit(CustomLimit::CpuPeak), Some(90));
        assert_eq!(m.custom_limit(CustomLimit::GpuCtgp), None);

        // Undo in flight: the running mode cancels the pending MUX change.
        m.pending.push(Command::SetGpuMode(GpuMode::Hybrid));
        m.pending
            .push(Command::SetCustomLimit(CustomLimit::CpuPeak, 70));
        m.pending.push(Command::SetPanelOverdrive(false));
        assert_eq!(m.gpu_mode_selected(), Some(GpuMode::Hybrid));
        assert_eq!(m.gpu_mode_pending(), None);
        assert_eq!(m.custom_limit(CustomLimit::CpuPeak), Some(70));
        assert_eq!(m.panel_overdrive(), Some(false));
        assert!(!m.custom_preparing());
        m.pending.push(Command::SetThermalMode(ThermalMode::Custom));
        assert!(m.custom_preparing());
    }

    #[test]
    fn demo_handles_every_firmware_command() {
        let mut m = demo::model(false);
        assert!(m.caps.fan_curve.is_some() && m.caps.gpu_overclock.is_some());
        assert_eq!(m.caps.custom_limits.len(), CustomLimit::ALL.len());
        assert_eq!(m.settings.custom_limits.len(), CustomLimit::ALL.len());
        demo::apply(&mut m, Command::SetGpuMode(GpuMode::Dgpu));
        assert_eq!(m.gpu_mode_pending(), Some(GpuMode::Dgpu));
        demo::apply(&mut m, Command::SetGpuMode(GpuMode::Hybrid));
        assert_eq!(m.gpu_mode_pending(), None);
        demo::apply(&mut m, Command::SetCustomLimit(CustomLimit::GpuCtgp, 5));
        assert_eq!(m.custom_limit(CustomLimit::GpuCtgp), Some(5));
        demo::apply(&mut m, Command::SetFanFullSpeed(true));
        assert_eq!(m.fan_full_speed(), Some(true));
        let curve = FanCurve {
            mode: 2,
            levels: [2, 3, 4, 5, 6, 7, 8, 9, 10, 10],
        };
        demo::apply(&mut m, Command::SetFanCurve(curve));
        assert_eq!(m.fan_curve(), Some(curve));
        demo::apply(
            &mut m,
            Command::SetGpuOverclock(GpuOverclock {
                enabled: true,
                core_mhz: 100,
                memory_mhz: 200,
            }),
        );
        assert_eq!(m.settings.gpu_overclock_applied, Some(true));
        demo::apply(&mut m, Command::SetPanelOverdrive(false));
        assert_eq!(m.panel_overdrive(), Some(false));
    }

    #[test]
    fn the_adapter_is_what_firmware_and_kernel_say() {
        use PowerSource::{Battery, PluggedIn};
        let adapter = |ac_online, ac_full_power, power_source| {
            let mut m = UiModel::empty(false);
            m.apply_state(&State {
                ac_full_power,
                power_source,
                ..State::default()
            });
            m.power.ac_online = ac_online;
            m.adapter()
        };
        let plugged = Some(PluggedIn);
        assert_eq!(
            adapter(Some(true), Some(true), plugged),
            Some(Adapter::Full)
        );
        assert_eq!(
            adapter(Some(true), Some(false), plugged),
            Some(Adapter::Limited)
        );
        // An older service reports no power source.
        assert_eq!(
            adapter(Some(true), Some(false), None),
            Some(Adapter::Limited)
        );
        assert_eq!(adapter(Some(true), None, plugged), Some(Adapter::Plugged));
        // Just plugged in: the service's reading is still the one from battery.
        assert_eq!(
            adapter(Some(true), Some(false), Some(Battery)),
            Some(Adapter::Plugged)
        );
        // Just unplugged.
        assert_eq!(
            adapter(Some(false), Some(true), plugged),
            Some(Adapter::Battery)
        );
        assert_eq!(adapter(None, Some(false), None), None);
        assert_eq!(adapter(None, None, None), None);
    }

    #[test]
    fn a_trace_keeps_its_minute_at_every_refresh() {
        let secs = Duration::from_secs;
        for (every, points) in [(1, 60), (2, 30), (5, 12)] {
            let mut t = Trace::default();
            for i in 0..200 {
                t.push(Some(f64::from(i)), secs(every));
            }
            assert_eq!(t.values.len(), points, "{every} s");
            assert_eq!(t.values.back(), Some(&199.0));
        }

        // Another interval keeps the time each reading stands for: a value per second, rising by 1.
        let mut m = UiModel::empty(false);
        for i in 0..60 {
            m.history.cpu.push(Some(f64::from(i)), m.sensor_refresh);
        }
        m.set_sensor_refresh(secs(5));
        let is = |t: &Trace, points: usize, first: f64, step: f64| {
            let expected = (0..points).map(|i| first + step * i as f64);
            t.values.len() == points
                && t.values
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| (a - b).abs() < 1e-9)
        };
        assert!(is(&m.history.cpu, 12, 4.0, 5.0));
        m.set_sensor_refresh(secs(2));
        assert!(is(&m.history.cpu, 28, 5.0, 2.0));
        m.set_sensor_refresh(secs(1));
        assert!(is(&m.history.cpu, 55, 5.0, 1.0));
        // Nothing to convert.
        assert!(m.history.gpu.values.is_empty());

        // The demo's lines are drawings, not samples.
        let mut demo = demo::model(false);
        let before = demo.history.cpu.to_vec();
        demo.set_sensor_refresh(secs(5));
        assert_eq!(demo.history.cpu.to_vec(), before);
    }

    /// The fans of the firmware: offered only where the owner of the machine type tested them; their
    /// lines run only while a page shows them.
    #[test]
    fn firmware_fans_where_their_owner_tested_them() {
        use legion_control_core::fake::{FakeLaptop, Model};
        for model in Model::names() {
            let m = UiModel::of_sysfs(FakeLaptop::new(&model).sysfs());
            let offered = model.starts_with("mainline-tested");
            assert_eq!(m.firmware_fans_offered(), offered, "{model}");
        }
        assert!(!demo::model(false).firmware_fans_offered());
        assert!(
            !UiModel::empty(false).firmware_fans_offered(),
            "nothing read yet"
        );

        let mut m = UiModel::empty(false);
        let fan = |number, rpm| FirmwareFan {
            number,
            rpm,
            max: Some(5000),
        };
        let sample = |firmware_fans| metrics::Sample {
            firmware_fans,
            ..metrics::Sample::default()
        };
        m.apply_sample(sample(Some(vec![fan(1, Some(2200)), fan(2, Some(2400))])));
        // A reading that failed leaves no point.
        m.apply_sample(sample(Some(vec![fan(1, None), fan(2, Some(2500))])));
        assert_eq!(m.firmware_fans.as_ref().map(Vec::len), Some(2));
        let lines = |m: &UiModel| m.history.firmware_fans.clone().map(|t| t.to_vec());
        assert_eq!(lines(&m), [vec![2200.0], vec![2400.0, 2500.0]]);
        assert_eq!(m.fans, None, "our kernel module's fans stay apart");
        // Another refresh keeps the minute of each line.
        m.set_sensor_refresh(Duration::from_secs(2));
        assert_eq!(lines(&m), [vec![2200.0], vec![2500.0]]);
        // One fan left: the other's line goes.
        m.apply_sample(sample(Some(vec![fan(1, Some(2300))])));
        assert_eq!(lines(&m), [vec![2200.0, 2300.0], Vec::new()]);
        // Out of sight: the lines start again.
        m.apply_sample(sample(None));
        assert_eq!(m.firmware_fans, None);
        assert_eq!(lines(&m), [Vec::<f64>::new(), Vec::new()]);
    }

    #[test]
    fn details_are_asked_for_only_while_they_show() {
        let secs = Duration::from_secs;
        let (handle, requests) = std::sync::mpsc::channel();
        let model = UiModel::empty(false);
        let views = FanViews::default();
        let ctrl = Controller::new(model, None, None, None, Some(handle), Arc::default(), views);
        let last = || requests.try_iter().last();
        let fans = |cpu_c| {
            Detail::Fans(FansDetail {
                cpu_c: Some(cpu_c),
                ..FansDetail::default()
            })
        };

        // Nothing is open: the Dashboard alone asks for nothing.
        ctrl.show_details(true);
        assert_eq!(last(), Some(None));
        ctrl.show_details(false);
        ctrl.open_tile(Some(Tile::Fans));
        assert_eq!(last(), Some(None), "open, but out of sight");
        ctrl.show_details(true);
        assert_eq!(last(), Some(Some((Tile::Fans, secs(1)))));
        ctrl.show_details(true);
        assert_eq!(last(), None, "nothing new");
        ctrl.set_sensor_refresh(secs(5));
        assert_eq!(last(), Some(Some((Tile::Fans, secs(5)))));

        assert_eq!(ctrl.with_model(|m| m.detail.clone()), None);
        ctrl.on_detail(fans(50.0));
        assert_eq!(ctrl.with_model(|m| m.detail.clone()), Some(fans(50.0)));
        // Out of sight and back: the last values stay until there are new ones.
        ctrl.show_details(false);
        assert_eq!(last(), Some(None));
        assert_eq!(ctrl.with_model(|m| m.detail.clone()), Some(fans(50.0)));
        ctrl.show_details(true);

        // Another tile, then none: what was still being read for the one before is dropped.
        ctrl.open_tile(Some(Tile::Cpu));
        assert_eq!(last(), Some(Some((Tile::Cpu, secs(5)))));
        ctrl.on_detail(fans(51.0));
        assert_eq!(ctrl.with_model(|m| m.detail.clone()), None);
        ctrl.open_tile(None);
        assert_eq!(last(), Some(None));
        ctrl.on_detail(fans(52.0));
        assert_eq!(ctrl.with_model(|m| m.detail.clone()), None);
    }

    #[test]
    fn who_controls_the_fans() {
        let mut m = demo::model(false);
        let ec = |full_speed| FansDetail {
            full_speed,
            ..FansDetail::default()
        };
        assert_eq!(m.fan_control(&ec(None)), Some(FanControl::Automatic));
        demo::apply(&mut m, Command::SetThermalMode(ThermalMode::Custom));
        assert_eq!(m.fan_control(&ec(Some(false))), Some(FanControl::Curve));
        // Selected, but the firmware runs another mode (on battery).
        m.settings.custom_active = Some(false);
        assert_eq!(m.fan_control(&ec(None)), Some(FanControl::Automatic));
        m.settings.custom_active = None;
        assert_eq!(m.fan_control(&ec(None)), None);
        demo::apply(&mut m, Command::SetFanFullSpeed(true));
        assert_eq!(m.fan_control(&ec(None)), Some(FanControl::FullSpeed));
        m.settings.fan_full_speed = None;
        assert_eq!(m.fan_control(&ec(Some(true))), Some(FanControl::FullSpeed));
        m.settings.thermal_warning = Some(ThermalWarning {
            sensor: "cpu".into(),
            celsius: 96.0,
            since_unix_s: 0,
            action: legion_control_core::WatchdogAction::FullSpeed,
        });
        assert_eq!(m.fan_control(&ec(Some(true))), Some(FanControl::Watchdog));
        m.fans = None;
        assert_eq!(m.fan_control(&ec(None)), None);
    }

    // One test: the controller schedules GLib timeouts on the default main context, which only
    // one thread at a time may use.
    #[test]
    fn controller_flows() {
        let (ctrl, mut commands, toasts) = controller();
        let ran = Rc::new(RefCell::new(Vec::new()));
        for (name, timeout) in [
            ("window", Duration::from_millis(1)),
            ("game", Duration::from_secs(60)),
        ] {
            let ran = ran.clone();
            ctrl.on_service_known(timeout, move || ran.borrow_mut().push(name));
        }
        assert!(ran.borrow().is_empty());
        // No answer yet: each waits for its own time.
        while ran.borrow().is_empty() {
            glib::MainContext::default().iteration(true);
        }
        assert_eq!(*ran.borrow(), ["window"]);

        // First answer: not running. Who still waits runs at once, nobody twice.
        ctrl.on_event(DaemonEvent::Disconnected("not activatable".into()));
        assert_eq!(*ran.borrow(), ["window", "game"]);
        assert!(matches!(service(&ctrl), ServiceStatus::NotRunning { .. }));

        // "Start service" keeps the banner (Starting) and reports a failure as a toast.
        ctrl.send(Command::Reconnect);
        assert_eq!(commands.try_recv().ok(), Some(Command::Reconnect));
        assert_eq!(service(&ctrl), ServiceStatus::Starting);
        ctrl.on_event(DaemonEvent::Disconnected("not activatable".into()));
        let failed = toasts.borrow_mut().pop().expect("failure toast");
        assert_eq!(failed.tone, ToastTone::Negative);
        assert_eq!(failed.detail.as_deref(), Some("not activatable"));

        // A successful start says so once.
        ctrl.send(Command::Reconnect);
        ctrl.on_event(connected());
        assert!(ctrl.with_model(UiModel::can_change));
        assert_eq!(
            toasts.borrow_mut().pop().map(|t| t.tone),
            Some(ToastTone::Positive)
        );
        assert!(ctrl.0.daemon_running.load(Ordering::Relaxed));

        // A setter shows its value at once; the auth card only when polkit announces a prompt.
        let _ = commands.try_recv();
        ctrl.send(Command::SetFnLock(true));
        assert_eq!(commands.try_recv().ok(), Some(Command::SetFnLock(true)));
        assert_eq!(ctrl.with_model(UiModel::fn_lock), Some(true));
        assert_eq!(ctrl.with_model(|m| m.auth), None);
        ctrl.on_event(DaemonEvent::AuthPrompt(Command::SetFnLock(true)));
        assert_eq!(ctrl.with_model(|m| m.auth), Some(AuthNotice::Prompt));
        ctrl.on_event(DaemonEvent::CommandDone {
            command: Command::SetFnLock(true),
            result: Ok(()),
        });
        assert_eq!(ctrl.with_model(|m| (m.pending.len(), m.auth)), (0, None));

        // Cancel drops the optimistic value and silences the late refusal.
        ctrl.send(Command::SetFnLock(true));
        ctrl.on_event(DaemonEvent::AuthPrompt(Command::SetFnLock(true)));
        ctrl.cancel_pending();
        assert_eq!(ctrl.with_model(UiModel::fn_lock), Some(false));
        assert_eq!(ctrl.with_model(|m| m.auth), None);
        ctrl.on_event(DaemonEvent::CommandDone {
            command: Command::SetFnLock(true),
            result: Err(Failure::NotAuthorized),
        });
        assert!(toasts.borrow().is_empty());

        // Other failures get a short title with the reason behind "Details".
        ctrl.send(Command::SetFnLock(true));
        ctrl.on_event(DaemonEvent::CommandDone {
            command: Command::SetFnLock(true),
            result: Err(Failure::Refused("kernel interface failed".into())),
        });
        let toast = toasts.borrow_mut().pop().expect("error toast");
        assert_eq!(toast.title, "Couldn’t change Fn lock");
        assert_eq!(toast.detail.as_deref(), Some("kernel interface failed"));

        // Hybrid-Auto reaches only a service that means the lock by it and offers it, whatever a
        // page asks for.
        let auto = Command::SetGpuMode(GpuMode::Auto);
        let offer = |modes: &[GpuMode], gpu_auto_lock| DaemonEvent::Connected {
            caps: Box::new(Capabilities {
                gpu_modes: modes.to_vec(),
                gpu_auto_lock,
                ..Capabilities::default()
            }),
            state: Box::default(),
            version: None,
        };
        while commands.try_recv().is_ok() {}
        for (modes, marker) in [
            (&GpuMode::ALL[..], false),
            (&[GpuMode::Hybrid, GpuMode::Dgpu], true),
        ] {
            ctrl.on_event(offer(modes, marker));
            ctrl.send(auto);
            assert!(commands.try_recv().is_err(), "{modes:?}, {marker}");
            assert!(ctrl.with_model(|m| m.pending.is_empty()));
        }
        ctrl.on_event(offer(&GpuMode::ALL, true));
        ctrl.send(auto);
        assert_eq!(commands.try_recv().ok(), Some(auto));
        ctrl.on_event(DaemonEvent::CommandDone {
            command: auto,
            result: Ok(()),
        });

        // The same for the thermal mode per power source, which an older service has no method for.
        let modes = PowerSourceModes {
            enabled: true,
            ..PowerSourceModes::default()
        };
        ctrl.send(Command::SetPowerSourceModes(modes));
        assert!(commands.try_recv().is_err());
        ctrl.on_event(DaemonEvent::Connected {
            caps: Box::new(Capabilities {
                power_source_modes: true,
                ..Capabilities::default()
            }),
            state: Box::new(State {
                power_source: Some(PowerSource::Battery),
                power_source_modes: Some(PowerSourceModes::default()),
                ..State::default()
            }),
            version: None,
        });
        ctrl.send(Command::SetPowerSourceModes(modes));
        assert!(commands.try_recv().is_ok());
        assert_eq!(
            ctrl.with_model(UiModel::power_source_modes),
            Some(modes),
            "shown while it is in flight"
        );
        ctrl.on_event(DaemonEvent::CommandDone {
            command: Command::SetPowerSourceModes(modes),
            result: Err(Failure::Refused("the mode could not be applied".into())),
        });
        let toast = toasts.borrow_mut().pop().expect("error toast");
        assert_eq!(toast.title, "Couldn’t change automatic mode switching");
        let shown = ctrl.with_model(UiModel::power_source_modes);
        assert_eq!(shown, Some(PowerSourceModes::default()), "still off");

        // Losing the bus stops changes and lets the metrics thread read settings again.
        ctrl.send(Command::SetFnLock(false));
        ctrl.on_event(DaemonEvent::BusLost("bus connection closed".into()));
        assert!(matches!(service(&ctrl), ServiceStatus::NotRunning { .. }));
        assert_eq!(ctrl.with_model(|m| m.pending.len()), 0);
        assert!(!ctrl.0.daemon_running.load(Ordering::Relaxed));
        assert!(toasts.borrow().is_empty(), "nothing the user did failed");

        // The adaptive refresh rate goes to the desktop's worker, with or without the service.
        let (requests_tx, requests) = std::sync::mpsc::channel();
        let model = UiModel::empty(false);
        let views = FanViews::default();
        let desktop = Some(requests_tx);
        let alone = Controller::new(model, None, None, desktop, None, Arc::default(), views);
        let sink = toasts.clone();
        alone.set_toast_sink(move |t| sink.borrow_mut().push(t));
        let seen = |on| {
            DesktopEvent::Seen(desktop::Seen {
                refresh: AdaptiveRefresh {
                    on,
                    ..AdaptiveRefresh::default()
                },
                sync: ProfileSync::InSync,
            })
        };
        assert!(!alone.with_model(|m| m.quick_rows().contains(&QuickRow::AdaptiveRefresh)));
        alone.on_desktop(seen(false));
        assert!(alone.with_model(|m| m.quick_rows().contains(&QuickRow::AdaptiveRefresh)));
        let view = |c: &Controller| {
            c.with_model(|m| {
                let view = m.adaptive.as_ref().unwrap().view(m.adaptive_pending);
                (view.on, view.can_switch)
            })
        };
        alone.set_adaptive_refresh(true);
        let request = desktop::Request::AdaptiveRefresh(true);
        assert_eq!(requests.try_recv(), Ok(request));
        assert_eq!(view(&alone), (true, false));
        alone.on_desktop(seen(false));
        alone.on_desktop(DesktopEvent::Switched(Err(Failure::NoAnswer)));
        assert_eq!(view(&alone), (false, true));
        let toast = toasts.borrow_mut().pop().expect("error toast");
        assert_eq!(toast.title, "Couldn’t change adaptive refresh rate");
        alone.on_desktop(seen(true));
        alone.on_desktop(DesktopEvent::Switched(Ok(())));
        assert_eq!(view(&alone), (true, true));
        assert!(toasts.borrow().is_empty());

        // The window's destroy handler releases the pages.
        ctrl.subscribe(|_| {});
        ctrl.shutdown();
        assert!(ctrl.0.listeners.borrow().is_empty());
        assert!(ctrl.0.toast_sink.borrow().is_none());
    }
}
