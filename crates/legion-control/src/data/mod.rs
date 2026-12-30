//! Everything the pages display, in one [`UiModel`], kept current by a [`Controller`].
//!
//! Live mode: local metrics are sampled on worker threads ([`metrics`]); capabilities and
//! settings come from the daemon ([`daemon`]) when it runs, and from sysfs (read-only) when it
//! does not. The GTK main loop only applies finished results.
//! What the desktop does about the charger and the battery (adaptive refresh rate, power-profile
//! sync, GNOME's “Preserve Battery Health”) comes from the session, with or without the daemon
//! ([`desktop`]).
//! What an open tile of "System status" shows in addition is read only while it is on screen
//! ([`details`]), and so are the fan speeds of the firmware on a model whose owner tested them
//! ([`firmware_fans`]).
//! A risky change the service applied (a raised Custom limit, a fan curve, the GPU overclock set to
//! Always) can be set back for 10 seconds from its toast ([`undo`]).
//! The firmware test ("Test my laptop") is asked of the service only when the user runs it, once
//! per session; its answer stays in [`UiModel::firmware_test`]. Where the user turned on the
//! experimental fan speeds for this machine type and BIOS (settings.json, read once at the start),
//! it is asked at the start too, since they are shown only while it recognises the code of each fan
//! call as it did then ([`UiModel::experimental_fans`]).
//! Demo mode: fixed sample values from [`demo`], no I/O at all.

pub mod daemon;
pub mod demo;
pub mod desktop;
pub mod details;
pub mod firmware_fans;
pub mod gpu_awake;
pub mod lll_sensors;
pub mod metrics;
pub mod sensors_module;
pub mod undo;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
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
use gtk::{gio, glib};
use legion_control_core::{
    BatteryInfo, BatteryMode, BatteryModeRestore, Capabilities, CustomLimit, DgpuPower,
    FAN_CURVE_POINTS, FanCurve, Feature, FirmwareTest, GpuAutoStatus, GpuMode, GpuOverclock,
    LimitValue, PowerSource, PowerSourceModes, State, ThermalMode, ThermalWarning, Unavailable,
    WatchdogAction,
    profile::HardwareProfile,
    read,
    support::{LllSensors, Support},
};

pub use daemon::Command;
use daemon::{DaemonEvent, DaemonHandle, TestFailure};
use desktop::{AdaptiveRefresh, ChargeLimit, DesktopEvent, ProfileSync};
use details::{Detail, FanControl, FansDetail, Tile};
use firmware_fans::{FanSet, FanView, FanViews, FirmwareFan};
use metrics::MetricsEvent;
use sensors_module::SensorsState;

use crate::{
    i18n::verbatim,
    pages::{
        settings::store::{self, FansOptIn},
        system::module::NotLoaded,
    },
    strings,
};

/// What a sparkline shows, however often the sensors are read.
const HISTORY_SPAN: Duration = Duration::from_secs(60);
/// The sampler's notifications never come exactly on time.
const DUE_SLACK: Duration = Duration::from_millis(250);
/// A setter still unanswered after this long gets a visible "waiting" notice even when polkit
/// did not announce a password prompt (thermal-mode writes alone take about a second).
const SLOW_SETTER: Duration = Duration::from_secs(3);
/// Retry delays after the bus connection was lost.
const BUS_RETRY: [u64; 4] = [5, 10, 30, 60];
/// How often the service is asked for its state while the Dashboard can be seen, for the CPU
/// package power: StateChanged does not announce readings. As often as the service reads it while a
/// client is connected (`legion-controld`'s `POLL_INTERVAL`).
const CPU_POWER_EVERY: Duration = Duration::from_secs(2);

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
    /// That discrete GPU is an NVIDIA one (PCI vendor `0x10de`), whose staying awake on battery the
    /// app can tell (`gpu_awake`): the Settings switch of that warning. App-only.
    pub nvidia_dgpu: bool,
    /// DMI machine type, such as “82RG”.
    pub machine_type: Option<String>,
    /// DMI BIOS version, such as “JUCN68WW”: the experimental fan speeds were turned on for one.
    pub bios: Option<String>,
    /// The laptop is a Lenovo: “Send my model’s data” is offered.
    pub lenovo: bool,
    /// The hwmon device of `lenovo-wmi-other` has at least one fan (`fanN_input`), seen from its
    /// folder alone: a gate of the experimental fan speeds. Seen at the start, and where the
    /// sensors module is watched also later ([`SensorsState::mainline_fans`]).
    pub wmi_other_fans: bool,
    /// The running kernel is older than Linux 7.0, whose `lenovo-wmi-other` shows no fan speeds:
    /// the switch of the experimental fan speeds says that a newer one is needed.
    pub linux_before_7: bool,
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
            nvidia_dgpu: true,
            machine_type: None,
            bios: None,
            lenovo: false,
            wmi_other_fans: false,
            linux_before_7: false,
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
    /// How long the NVIDIA GPU has been awake on battery, while it is ([`gpu_awake`]). The
    /// Graphics page's `awake_now` tells what it means.
    pub awake: Option<gpu_awake::DgpuAwake>,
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
    /// When the app saw the charger go (`CLOCK_BOOTTIME`, so a sleep counts): the first sample on
    /// battery after one on a charger. `None` on a charger, and when the app started on battery. To
    /// show: [`UiModel::on_battery_minutes`].
    pub unplugged_at: Option<Duration>,
    /// When the last sample was taken, on the same clock.
    pub sampled_at: Option<Duration>,
}

/// Values of the hardware settings. Read them through the pending-aware accessors of
/// [`UiModel`] (`panel_overdrive()`, `gpu_mode_selected()`, …), which show a setter's value
/// while it is in flight.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub thermal_mode: Option<ThermalMode>,
    /// The firmware runs Extreme, turned on outside the app (`thermal_mode` is `None` then).
    pub extreme_active: bool,
    /// What the battery charges in now; the chosen mode is [`UiModel::battery_mode`].
    pub battery_mode: Option<BatteryMode>,
    /// Rapid charge was chosen and waits for the full-power adapter (daemon only).
    pub battery_mode_waiting: Option<BatteryMode>,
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
    /// The charging mode was set back, or could not be, in this boot (daemon only; told once,
    /// `tray::charging`).
    pub battery_mode_restore: Option<BatteryModeRestore>,
    /// What the CPU package draws, in whole watts: the service's mean over 2 s or more (daemon
    /// only, with `Capabilities::cpu_power`). Read it through [`UiModel::cpu_power_watts`].
    pub cpu_power_watts: Option<u32>,
}

/// Why Rapid charge is not there right now ([`UiModel::rapid_charge_lock`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RapidChargeLock {
    /// The laptop was started without its charger, and Linux looks for rapid charge only then.
    AfterRestart,
    /// It is chosen, and the full-power adapter is not connected.
    Adapter,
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

/// The firmware test of this session ("Test my laptop"). Nothing is asked before the user runs it,
/// except at the start where the user turned on the experimental fan speeds for this machine type
/// and BIOS (`Controller::test_for_fans`).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum FirmwareTestRun {
    #[default]
    NotRun,
    /// Asked; the service reads its tables.
    Running,
    /// The service's answer, kept for the session: the tables do not change while the laptop runs.
    Done(Arc<FirmwareTest>),
    /// The service is older than the test.
    ServiceTooOld,
    /// The service gave no answer; why, in English, for the log.
    Failed(String),
}

impl FirmwareTestRun {
    /// Takes the service's answer. A failure counts only while the test runs: one that comes after
    /// the service went away and came back changes nothing.
    fn answered(&mut self, answer: Result<Arc<FirmwareTest>, TestFailure>) {
        let running = *self == Self::Running;
        *self = match answer {
            Ok(test) => Self::Done(test),
            Err(_) if !running => return,
            Err(TestFailure::TooOld) => Self::ServiceTooOld,
            // The service is gone: the dialog says that it is needed.
            Err(TestFailure::Unreachable) => Self::NotRun,
            Err(TestFailure::Failed(why)) => Self::Failed(why),
        };
    }

    /// The service stopped: a test in flight gets no answer.
    fn service_lost(&mut self) {
        if *self == Self::Running {
            *self = Self::NotRun;
        }
    }

    /// The service answers again, perhaps a newer one: it may have the test now.
    fn service_back(&mut self) {
        if *self == Self::ServiceTooOld {
            *self = Self::NotRun;
        }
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
    /// An "Undo" button for 10 seconds instead of 5: the offer's ID for [`Controller::undo`]. A
    /// toast with the ID of one already shown takes its place.
    pub undo: Option<u64>,
}

impl Toast {
    /// The toast of an offer to undo.
    fn undo(shown: undo::Shown) -> Self {
        Self {
            tone: ToastTone::Positive,
            title: strings::undo_title(shown.kind, shown.count),
            detail: None,
            undo: Some(shown.id),
        }
    }
}

/// Fixed situations that `--demo --state` can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoScene {
    WaitingForAuth,
    ToastFailed,
    ToastApplied,
    /// A raised Custom limit, with "Undo".
    ToastUndo,
}

/// Where the fan speeds of the Dashboard and the Performance page come from when not from our
/// kernel module ([`UiModel::other_fans`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OtherFans {
    /// `lenovo-wmi-other`, every 5 s.
    Firmware,
    /// The LenovoLegionLinux module, as its confirmation says.
    Lll(&'static LllSensors),
    /// `lenovo-wmi-other`, every 5 s, as experimental: these fans only
    /// ([`UiModel::experimental_fans`]).
    Experimental(FanSet),
    /// The read-only sensors module, every 5 s, as experimental: these fans
    /// ([`UiModel::sensors_used`]).
    Module(FanSet),
}

/// The readings of the sensors module that the app shows ([`UiModel::sensors_used`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SensorsUsed {
    pub fans: FanSet,
    pub cpu_temp: bool,
    pub gpu_temp: bool,
}

impl SensorsUsed {
    /// How many there are.
    pub fn count(self) -> usize {
        self.fans.len() + usize::from(self.cpu_temp) + usize::from(self.gpu_temp)
    }
}

/// The experimental fan speeds of `lenovo-wmi-other` on this laptop
/// ([`UiModel::experimental_fans`]): whether they are shown, and what the switch of the dialog
/// "Test my laptop" says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExperimentalFans {
    /// Not for this laptop: its fan speeds come another way (our kernel module, the support list,
    /// the LenovoLegionLinux module), that module is bound, or it is no Lenovo; or
    /// `lenovo-wmi-other` shows no fan and a newer Linux would not change that (or no test says
    /// yet whether it would). No switch.
    NotHere,
    /// `lenovo-wmi-other` shows no fan here, on a Linux older than 7.0, and the firmware test
    /// recognised the fan calls of the G2 path: a newer Linux would show them.
    NoDriver,
    /// The firmware test has no result yet in this session.
    Untested,
    /// The firmware test did not recognise the code of every fan call.
    Blocked,
    /// Every gate holds but the user's choice: the switch can turn them on, for these keys and
    /// their code (`keys`, as stored) and these fans. `reset`: they were on for another BIOS.
    Offered {
        keys: BTreeMap<String, String>,
        fans: FanSet,
        reset: bool,
    },
    /// On: these fans are read and shown.
    On(FanSet),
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
    /// The fans of `lenovo-wmi-other` where its owner tested them, or of another source
    /// ([`Self::firmware_fans_offered`]), while the Dashboard or the Performance page can be seen;
    /// empty without the kernel's device.
    pub firmware_fans: Option<Vec<FirmwareFan>>,
    /// The LenovoLegionLinux module was loaded again after the service gave the load whose sensors
    /// may be read (`metrics::Sample::lll_reloaded`): the Dashboard and the Performance page read
    /// none of them until the service's next start gives a load they may read (not one loaded
    /// with `force=1`); System › Sensors reads every load.
    pub lll_reloaded: bool,
    /// The read-only sensors module, as the metrics thread sees it; as if it were not there on a
    /// laptop it is not for.
    pub sensors: SensorsState,
    /// Why it is not loaded although the user turned it on, once a page asked
    /// ([`Controller::ask_why_sensors_are_missing`]).
    pub sensors_not_loaded: Option<NotLoaded>,
    /// The processor's temperature from the EC, through the sensors module.
    pub ec_cpu_temp: Option<f64>,
    pub power: PowerInfo,
    pub settings: Settings,
    pub caps: Capabilities,
    /// The adaptive refresh rate, `None` before the first look at the desktop. Independent of the
    /// service.
    pub adaptive: Option<AdaptiveRefresh>,
    /// The position its switch was just put in, until that is done.
    pub adaptive_pending: Option<bool>,
    pub profile_sync: Option<ProfileSync>,
    /// GNOME's “Preserve Battery Health” (UPower's), `None` before the first look at the desktop
    /// and where UPower does not tell it. Independent of the service.
    pub charge_limit: Option<ChargeLimit>,
    /// It is being turned off at the user's request; then this charging mode is set again.
    pub charge_limit_pending: Option<BatteryMode>,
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
    /// The firmware test, once the user ran it (or the start did, for the experimental fan
    /// speeds the user turned on).
    pub firmware_test: FirmwareTestRun,
    /// The experimental fan speeds the user turned on, by machine type (settings.json); `None`
    /// until that was read.
    pub fans_opt_ins: Option<Vec<FansOptIn>>,
}

impl UiModel {
    /// What the app knows of a laptop (a fake one, in tests) while the service does not run.
    #[cfg(test)]
    pub fn of_sysfs(sysfs: &legion_control_core::read::Sysfs) -> Self {
        let mut m = Self::empty(false);
        m.apply_device(metrics::device_info(sysfs));
        let watch = sensors_module::Watch::new(sysfs);
        if let Some(state) = watch.and_then(|mut watch| watch.look(sysfs, Instant::now())) {
            m.apply_sensors(state);
        }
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
            lll_reloaded: false,
            sensors: SensorsState::default(),
            sensors_not_loaded: None,
            ec_cpu_temp: None,
            power: PowerInfo::default(),
            settings: Settings::default(),
            caps: Capabilities::default(),
            adaptive: None,
            adaptive_pending: None,
            profile_sync: None,
            charge_limit: None,
            charge_limit_pending: None,
            service: ServiceStatus::Connecting,
            pending: Vec::new(),
            auth: None,
            sensor_refresh: metrics::DEFAULT_REFRESH,
            open_tile: None,
            detail: None,
            history: History::default(),
            shortcuts: Shortcuts::default(),
            firmware_test: FirmwareTestRun::NotRun,
            fans_opt_ins: None,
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

    fn pending_battery_mode(&self) -> Option<BatteryMode> {
        self.pending_value(|c| match c {
            Command::SetBatteryMode(m) => Some(*m),
            _ => None,
        })
    }

    /// The chosen charging mode. The battery is in another one while Rapid charge waits for its
    /// adapter ([`Self::battery_mode_now`]).
    pub fn battery_mode(&self) -> Option<BatteryMode> {
        self.pending_battery_mode()
            .or(self.settings.battery_mode_waiting)
            .or(self.settings.battery_mode)
    }

    /// The charging mode the battery is in.
    pub fn battery_mode_now(&self) -> Option<BatteryMode> {
        self.pending_battery_mode().or(self.settings.battery_mode)
    }

    /// What keeps Rapid charge from being picked, or from starting though it is the chosen mode.
    pub fn rapid_charge_lock(&self) -> Option<RapidChargeLock> {
        let later = |u: &Unavailable| {
            u.feature == Feature::BatteryMode && u.code == read::CODE_RAPID_AFTER_RESTART
        };
        if self.caps.unavailable.iter().any(later) {
            return Some(RapidChargeLock::AfterRestart);
        }
        // Recognised already: it starts within seconds.
        let waits = self.settings.battery_mode_waiting == Some(BatteryMode::Rapid)
            && self.battery_mode() == Some(BatteryMode::Rapid)
            && self.adapter() != Some(Adapter::Full);
        waits.then_some(RapidChargeLock::Adapter)
    }

    /// The charging mode `mode` (the one shown) when GNOME's “Preserve Battery Health” takes it back
    /// at the next start: UPower limits this battery, the switch is on, and the mode is Normal or
    /// Rapid charge, which the app could have set. UPower then sets Conservation at its start, and
    /// the service takes that as the choice.
    pub fn charge_limit_takes_back(&self, mode: Option<BatteryMode>) -> Option<BatteryMode> {
        let limit = self.charge_limit.as_ref()?;
        let applies = limit.supported && limit.enabled && !self.caps.battery_modes.is_empty();
        mode.filter(|&mode| applies && mode != BatteryMode::Conservation)
    }

    /// What the CPU package draws, where the service reports it.
    pub fn cpu_power_watts(&self) -> Option<u32> {
        self.settings
            .cpu_power_watts
            .filter(|_| self.caps.cpu_power)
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
        .or_else(|| self.custom_limit_applied(limit))
    }

    /// The value of one custom limit as the service last confirmed it, without one being written.
    pub fn custom_limit_applied(&self, limit: CustomLimit) -> Option<u32> {
        self.settings
            .custom_limits
            .iter()
            .find(|v| v.limit == limit)
            .map(|v| v.value)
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

    /// How long the laptop has been on battery, in whole minutes, with the time it slept: since the
    /// app saw the charger go. `None` on a charger, and when the app started on battery.
    pub fn on_battery_minutes(&self) -> Option<u32> {
        let p = &self.power;
        let since = p.unplugged_at.filter(|_| p.ac_online == Some(false))?;
        let on_battery = p.sampled_at?.checked_sub(since)?;
        u32::try_from(on_battery.as_secs() / 60).ok()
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
        let to_the_limit = self.battery_mode_now() == Some(BatteryMode::Conservation)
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

    /// The Dashboard and the Performance page show the fans of `lenovo-wmi-other`, of the
    /// LenovoLegionLinux module or of the sensors module ([`Self::firmware_fans`],
    /// [`Self::other_fans`]) in place of our full kernel module's.
    pub fn firmware_fans_offered(&self) -> bool {
        self.other_fans().is_some()
    }

    /// Where the fan speeds of the Dashboard and the Performance page come from when not from our
    /// kernel module: `lenovo-wmi-other`, whose fans the owner of this machine type tested or
    /// another project or person confirmed (`Support::firmware_fans`), else the LenovoLegionLinux
    /// module, whose sensors that project confirmed ([`Self::lll_sensors`]), else the experimental
    /// ones of `lenovo-wmi-other` that the user turned on, else the sensors module.
    pub fn other_fans(&self) -> Option<OtherFans> {
        let support = self.device.support.as_ref()?;
        if support.firmware_fans() {
            return Some(OtherFans::Firmware);
        }
        if let Some(entry) = self.lll_sensors() {
            return Some(OtherFans::Lll(entry));
        }
        if let ExperimentalFans::On(fans) = self.experimental_fans() {
            return Some(OtherFans::Experimental(fans));
        }
        let fans = self.sensors_used()?.fans;
        (!fans.is_empty()).then_some(OtherFans::Module(fans))
    }

    /// The laptop is one the read-only sensors module is for: a Lenovo whose machine type is not
    /// one of our full kernel module's. Elsewhere the app says nothing of it.
    pub fn sensors_here(&self) -> bool {
        self.device.lenovo && self.device.support.as_ref().is_some_and(|s| !s.module)
    }

    /// The LenovoLegionLinux module is bound to the laptop, or its sensors are the ones read: the
    /// sensors module is not read. As the metrics thread sees it now, not as it was at the start
    /// (`Support::lll`): that module may be unloaded while the app runs.
    pub fn sensors_yield_to_lll(&self) -> bool {
        self.sensors.lll_bound || self.lll_load().is_some()
    }

    /// The sensors module, not loaded, is not to be turned on or loaded now: the LenovoLegionLinux
    /// module is loaded, bound or not, and `legion-control-sensors` refuses while it is.
    pub fn sensors_kept_off_by_lll(&self) -> bool {
        self.sensors.lll_loaded || self.sensors_yield_to_lll()
    }

    /// The app says why the sensors module is not loaded although the user turned it on
    /// ([`NotLoaded`]). Not on a Linux before 7.0, which it is not built for, nor while
    /// LenovoLegionLinux is what keeps it off: the row of the System page says these by itself,
    /// with or without a firmware test.
    pub fn sensors_reason_wanted(&self) -> bool {
        !self.demo
            && self.sensors.missing()
            && !self.device.linux_before_7
            && !self.sensors_kept_off_by_lll()
    }

    /// The readings of the sensors module that the app shows: it is loaded, knows this firmware
    /// and did not stop, and the LenovoLegionLinux module is not bound. Its fans only where
    /// `lenovo-wmi-other` shows none and the support list does not take them from there
    /// (`Support::firmware_fans`), so no fan is read or shown twice.
    pub fn sensors_used(&self) -> Option<SensorsUsed> {
        let module = self.sensors.module.as_ref()?;
        if !self.sensors_here() || self.sensors_yield_to_lll() || !module.readable() {
            return None;
        }
        let mainline = self.sensors.mainline_fans
            || self
                .device
                .support
                .as_ref()
                .is_some_and(Support::firmware_fans);
        Some(SensorsUsed {
            fans: if mainline { FanSet::NONE } else { module.fans },
            cpu_temp: module.cpu_temp,
            gpu_temp: module.gpu_temp,
        })
    }

    /// The load of the sensors module that may be read: the metrics thread reads no other one.
    pub fn sensors_load(&self) -> Option<u64> {
        let used = self.sensors_used().filter(|used| used.count() > 0);
        used.and(self.sensors.module.as_ref()).map(|m| m.instance)
    }

    /// The experimental fan speeds of `lenovo-wmi-other`. They are shown only where all of these
    /// hold:
    /// - our kernel module does not know the machine type (`Support::module`), the support list
    ///   shows no fan speeds of its own (`Support::firmware_fans`), the LenovoLegionLinux module
    ///   was not bound at the start and its sensors are not read (the metrics thread checks the
    ///   binding again before each reading);
    /// - `lenovo-wmi-other` shows at least one fan;
    /// - the firmware test of this session (so of this boot) recognises the fan-rpm function on
    ///   the G2 path and every key of it ([`firmware_fans::recognised`]);
    /// - the user turned them on for this machine type, with this BIOS and with the same code
    ///   (path hash) of every key.
    ///
    /// None of this changes what the support list allows, its badge or its case: only the
    /// Dashboard and the Performance page show more.
    pub fn experimental_fans(&self) -> ExperimentalFans {
        let Some(support) = self.device.support.as_ref() else {
            return ExperimentalFans::NotHere;
        };
        let elsewhere = support.module
            || support.firmware_fans()
            || support.lll_refusal().is_some()
            || self.lll_sensors().is_some();
        let Some(bios) = self.device.bios.as_ref() else {
            return ExperimentalFans::NotHere;
        };
        if elsewhere || !self.device.lenovo || self.device.machine_type.is_none() {
            return ExperimentalFans::NotHere;
        }
        let test = match &self.firmware_test {
            FirmwareTestRun::Done(test) => Some(test),
            _ => None,
        };
        if !self.device.wmi_other_fans {
            // That driver shows the fans only from Linux 7.0 on, and only those of the G2 path.
            // The switch says so only where a newer Linux is what is missing: before 7.0, with a
            // test that found the fan calls on that path and the block that driver takes its list
            // of fans from. Elsewhere it would not help: no switch.
            return match test {
                Some(test)
                    if self.device.linux_before_7
                        && firmware_fans::on_g2_path(test)
                        && firmware_fans::driver_could_show(test) =>
                {
                    match firmware_fans::recognised(test) {
                        Some(_) => ExperimentalFans::NoDriver,
                        None => ExperimentalFans::Blocked,
                    }
                }
                _ => ExperimentalFans::NotHere,
            };
        }
        let Some(test) = test else {
            return ExperimentalFans::Untested;
        };
        let Some((keys, fans)) = firmware_fans::recognised(test) else {
            return ExperimentalFans::Blocked;
        };
        match self.fans_opt_in() {
            Some(opt_in) if opt_in.bios == *bios && opt_in.keys == keys => {
                ExperimentalFans::On(fans)
            }
            stored => ExperimentalFans::Offered {
                keys,
                fans,
                reset: stored.is_some_and(|o| o.bios != *bios),
            },
        }
    }

    /// The user turned the experimental fan speeds on for another BIOS of this machine type: they
    /// are off until turned on again, after a firmware test of this BIOS.
    pub fn experimental_fans_reset(&self) -> bool {
        let here = !matches!(
            self.experimental_fans(),
            ExperimentalFans::NotHere | ExperimentalFans::NoDriver
        );
        here && self
            .fans_opt_in()
            .is_some_and(|o| self.device.bios.as_ref() != Some(&o.bios))
    }

    /// The user's choice of experimental fan speeds for this machine type, if any.
    pub fn fans_opt_in(&self) -> Option<&FansOptIn> {
        let machine_type = self.device.machine_type.as_deref()?;
        self.fans_opt_ins
            .iter()
            .flatten()
            .find(|o| o.machine_type == machine_type)
    }

    /// The fans the metrics thread may read as experimental: none unless they are on.
    pub fn experimental_fans_read(&self) -> FanSet {
        match self.experimental_fans() {
            ExperimentalFans::On(fans) => fans,
            _ => FanSet::NONE,
        }
    }

    /// "Sensors through LenovoLegionLinux": the service says that they may be read
    /// (`Capabilities::lll_sensors`, which alone can read that module's `force`), with the
    /// confirmation of this machine type: how often they are read, and who said so.
    pub fn lll_sensors(&self) -> Option<&'static LllSensors> {
        if !self.caps.lll_sensors {
            return None;
        }
        // Only for the load of the module whose `force` the service read.
        self.caps.lll_instance?;
        self.device.support.as_ref()?.lll_confirmed()
    }

    /// The load of the LenovoLegionLinux module whose sensors may be read
    /// (`Capabilities::lll_instance`), where [`Self::lll_sensors`] allows them: the metrics thread
    /// reads no other one.
    pub fn lll_load(&self) -> Option<u64> {
        self.lll_sensors().and(self.caps.lll_instance)
    }

    /// The tooltip of those fan speeds, and the note under them: where they come from and how
    /// often they are read.
    pub fn other_fans_note(&self) -> String {
        match self.other_fans() {
            Some(OtherFans::Lll(entry)) => strings::lll_read_every(entry.access.every()),
            Some(OtherFans::Experimental(_) | OtherFans::Module(_)) => experimental_note(),
            Some(OtherFans::Firmware) | None => strings::firmware_read_every(firmware_fans::EVERY),
        }
    }

    /// How many of those fans can be shown: the first two, or fewer where the confirmation of the
    /// sensors through LenovoLegionLinux says so (the 83S0's second fan reads the first one's
    /// speed): also the number of places kept for them before the first reading and where there is
    /// none ([`Self::other_fans_numbers`]).
    pub fn other_fans_shown(&self) -> usize {
        self.other_fans_numbers().len()
    }

    /// The numbers of the fans [`Self::other_fans_shown`] counts, as the kernel numbers them: the
    /// places kept for them before the first reading and where there is none. The experimental
    /// ones are those that are read, which may skip a number (fans 1 and 4 where the second fan
    /// reads the first one's speed).
    pub fn other_fans_numbers(&self) -> Vec<u32> {
        let shown = firmware_fans::SHOWN;
        match self.other_fans() {
            Some(OtherFans::Lll(entry)) => (1..=entry.fans.min(shown) as u32).collect(),
            Some(OtherFans::Experimental(fans) | OtherFans::Module(fans)) => {
                fans.numbers().take(shown).collect()
            }
            _ => (1..=shown as u32).collect(),
        }
    }

    /// The fan speeds of the Dashboard and the Performance page are the experimental ones: both
    /// pages say so next to them, not only in the tooltip.
    pub fn other_fans_experimental(&self) -> bool {
        matches!(
            self.other_fans(),
            Some(OtherFans::Experimental(_) | OtherFans::Module(_))
        )
    }

    /// The tooltip of the GPU's temperature on the Dashboard and the Performance page, where it is
    /// not our full kernel module's (`ec_gpu_temp` of the sample): from LenovoLegionLinux's
    /// `legion_hwmon`, where it comes from and how often it is read; from the sensors module, that
    /// it is experimental, and how often.
    pub fn gpu_temp_tip(&self) -> Option<String> {
        self.gpu.temp_c?;
        match self.other_fans() {
            Some(OtherFans::Lll(entry)) => Some(strings::lll_read_every(entry.access.every())),
            _ => self
                .sensors_used()
                .filter(|used| used.gpu_temp)
                .map(|_| experimental_note()),
        }
    }

    /// The tooltip of the processor's temperature that the sensors module reads in the EC.
    pub fn ec_cpu_temp_tip(&self) -> Option<String> {
        self.ec_cpu_temp.map(|_| experimental_note())
    }

    /// The second line of the Dashboard's GPU tile ([`GpuMetrics::detail`]): a temperature read
    /// through LenovoLegionLinux is not said to come from the EC (that module reads it through WMI
    /// methods on most of its models).
    pub fn gpu_detail(&self) -> String {
        if self.gpu.reading.is_none()
            && self.gpu.power == DgpuPower::Active
            && self.gpu.temp_c.is_some()
            && matches!(self.other_fans(), Some(OtherFans::Lll(_)))
        {
            return strings::GPU_ACTIVE_LLL().to_owned();
        }
        self.gpu.detail()
    }

    /// The tooltip where those fan speeds are missing.
    pub fn other_fans_missing_tip(&self) -> &'static str {
        match self.other_fans() {
            Some(OtherFans::Lll(_)) if self.lll_reloaded => strings::LLL_RELOADED_TIP(),
            Some(OtherFans::Lll(_)) => strings::LLL_FANS_MISSING_TIP(),
            Some(OtherFans::Module(_)) => strings::SENSORS_FANS_MISSING_TIP(),
            _ => strings::FIRMWARE_FANS_MISSING_TIP(),
        }
    }

    /// The sensors through LenovoLegionLinux are read now ([`Self::lll_sensors`]), not kept from
    /// it by a load of the module that came after the one the service gave: what the System page
    /// says.
    pub fn lll_sensors_read(&self) -> Option<&'static LllSensors> {
        self.lll_sensors().filter(|_| !self.lll_reloaded)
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
        self.settings.battery_mode_waiting = state.battery_mode_waiting;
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
        self.settings.cpu_power_watts = state.cpu_power_watts;
        if self.fans.is_none() && self.caps.fan_sensors && state.fans.len() >= 2 {
            self.fans = Some([state.fans[0].rpm, state.fans[1].rpm]);
        }
        self.refresh_shortcuts();
    }

    fn apply_device(&mut self, device: DeviceInfo) {
        self.settings.gpu_mode = device.gpu_mode;
        self.device = device;
    }

    /// What there is of the sensors module now. What was read of an earlier load goes with it.
    pub(crate) fn apply_sensors(&mut self, state: SensorsState) {
        let load = |state: &SensorsState| state.module.as_ref().map(|m| m.instance);
        if load(&state) != load(&self.sensors) {
            if matches!(self.other_fans(), Some(OtherFans::Module(_))) {
                self.firmware_fans = None;
            }
            self.ec_cpu_temp = None;
        }
        self.device.wmi_other_fans = state.mainline_fans;
        self.sensors = state;
        // Looked up again by the page that shows it.
        self.sensors_not_loaded = None;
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
        self.gpu.awake = s.dgpu_awake.filter(|_| active);
        if !active {
            // The trace restarts when the GPU wakes instead of showing stale readings.
            self.history.gpu.values.clear();
        }
        self.memory = s.memory;
        self.fans = s.fans;
        self.firmware_fans = s.firmware_fans;
        self.lll_reloaded = s.lll_reloaded;
        self.ec_cpu_temp = s.ec_cpu_temp;
        self.power.minutes = s.minutes;
        self.power.battery = s.battery;
        // Only an unplugging the app saw has a time: one before it started is not known.
        match (self.power.ac_online, s.ac_online) {
            (_, Some(true)) => self.power.unplugged_at = None,
            (Some(true), Some(false)) => self.power.unplugged_at = s.boottime,
            _ => {}
        }
        self.power.ac_online = s.ac_online;
        self.power.sampled_at = s.boottime;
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

/// Next to experimental readings, two sentences, each whole: that they are experimental, then how
/// often they are read.
fn experimental_note() -> String {
    [
        strings::FAN_SPEEDS_EXPERIMENTAL_NOTE().to_owned(),
        strings::firmware_read_every(firmware_fans::EVERY),
    ]
    .join("\n")
}

type Listener = Rc<dyn Fn(&UiModel)>;
type ToastSink = Rc<dyn Fn(Toast)>;
/// Takes back the toast of an offer to undo that has nothing left to set back.
type WithdrawSink = Rc<dyn Fn(u64)>;
/// A callback for the service's first answer; empty once it ran.
type Waiter = Rc<Cell<Option<Box<dyn FnOnce()>>>>;
/// The fan curve that the user drew and did not apply yet.
pub type CurveDraft = Rc<Cell<Option<[u8; FAN_CURVE_POINTS]>>>;

struct Inner {
    model: RefCell<UiModel>,
    /// Set by the screenshot mode: the view must not change after it has been painted.
    frozen: Cell<bool>,
    /// Looking up why the sensors module is not loaded.
    asking_why: Cell<bool>,
    /// The window's content.
    listeners: RefCell<Vec<Listener>>,
    /// What stays when that is made again.
    followers: RefCell<Vec<Listener>>,
    toast_sink: RefCell<Option<ToastSink>>,
    withdraw_sink: RefCell<Option<WithdrawSink>>,
    metrics: Option<metrics::Handle>,
    daemon: Option<DaemonHandle>,
    desktop: Option<desktop::Handle>,
    details: Option<details::Handle>,
    /// The Dashboard is on screen ([`Controller::show_details`]).
    details_shown: Cell<bool>,
    /// When the service was last asked for its state for the CPU package power.
    cpu_power_asked: Cell<Option<Instant>>,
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
    /// What the toasts offer to undo ([`undo`]).
    undo: RefCell<undo::Book>,
    /// [`Controller::undo`] is sending: nothing it sets back is offered again.
    undoing: Cell<bool>,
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
            asking_why: Cell::default(),
            listeners: RefCell::default(),
            followers: RefCell::default(),
            toast_sink: RefCell::default(),
            withdraw_sink: RefCell::default(),
            metrics,
            daemon,
            desktop,
            details,
            details_shown: Cell::default(),
            cpu_power_asked: Cell::default(),
            fan_views,
            daemon_running,
            abandoned: RefCell::default(),
            user_reconnect: Cell::default(),
            bus_retries: Cell::default(),
            waiters: RefCell::default(),
            curve_draft: CurveDraft::default(),
            undo: RefCell::default(),
            undoing: Cell::default(),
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
        // The experimental fan speeds the user turned on, read once, off the main loop.
        let weak = ctrl.downgrade();
        glib::spawn_future_local(async move {
            let found = gio::spawn_blocking(store::experimental_fans)
                .await
                .unwrap_or_default();
            if let Some(ctrl) = Controller::upgrade(&weak) {
                ctrl.on_fans_opt_ins(found);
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
        self.0.withdraw_sink.replace(None);
        drop(views);
        self.0.model.borrow_mut().translate();
    }

    /// Where outcomes of user actions are reported (the window's toast area).
    pub fn set_toast_sink(&self, f: impl Fn(Toast) + 'static) {
        self.0.toast_sink.replace(Some(Rc::new(f)));
    }

    /// Where the toast of an offer to undo is taken back, by its ID, once a later change left it
    /// nothing to set back (the window's toast area).
    pub fn set_withdraw_sink(&self, f: impl Fn(u64) + 'static) {
        self.0.withdraw_sink.replace(Some(Rc::new(f)));
    }

    /// Drops every listener and callback, which hold the widgets; the window calls this when it
    /// is destroyed so the model, the pages and the worker threads are released.
    pub fn shutdown(&self) {
        self.0.listeners.borrow_mut().clear();
        self.0.followers.borrow_mut().clear();
        self.0.toast_sink.replace(None);
        self.0.withdraw_sink.replace(None);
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
        // The metrics thread reads the sensors of the LenovoLegionLinux module only while the
        // capabilities allow them, and only of the load they were given for.
        let load = self.with_model(UiModel::lll_load);
        self.0.fan_views.allow_lll(load);
        // And the experimental fans of lenovo-wmi-other only while every gate holds.
        let fans = self.with_model(UiModel::experimental_fans_read);
        self.0.fan_views.allow_experimental(fans);
        // And the load of the sensors module that the pages show.
        let load = self.with_model(UiModel::sensors_load);
        self.0.fan_views.allow_sensors(load);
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

    fn withdraw_toast(&self, id: u64) {
        let sink = self.0.withdraw_sink.borrow().clone();
        if let Some(sink) = sink {
            sink(id);
        }
    }

    /// Puts the demo into one of the fixed situations. Nothing outside the demo: its values were
    /// never applied, and "Undo" of its toast would send one to the service.
    pub fn demo_scene(&self, scene: DemoScene) {
        if !self.with_model(|m| m.demo) {
            tracing::warn!("--state is for --demo; ignored");
            return;
        }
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
                undo: None,
            }),
            DemoScene::ToastApplied => self.toast(Toast {
                tone: ToastTone::Positive,
                title: strings::SERVICE_STARTED().into(),
                detail: None,
                undo: None,
            }),
            DemoScene::ToastUndo => {
                let undo = undo::Step::Send(Command::SetCustomLimit(CustomLimit::CpuLongTerm, 85));
                self.expect_undo(None, undo);
            }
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
        // A risky change can be undone once it is applied; not what Undo sets back.
        let undo = match self.0.undoing.get() {
            false => self.with_model(|m| undo::risky(m, command)),
            true => None,
        };
        let Some(daemon) = &self.0.daemon else {
            // Demo: apply locally.
            self.update_demo(|m| demo::apply(m, command));
            if let Some(step) = undo {
                self.0.undo.borrow_mut().expect(command, step);
            }
            self.applied(command);
            return;
        };
        if command == Command::ReadState {
            if !daemon.send(command) {
                self.worker_gone();
                self.notify();
            }
            return;
        }
        if command == Command::RunFirmwareTest {
            self.run_firmware_test(daemon);
            return;
        }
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
            self.0.undo.borrow_mut().forget(command);
            return;
        }
        self.0.model.borrow_mut().pending.push(command);
        if !daemon.send(command) {
            self.0.model.borrow_mut().pending.pop();
            self.worker_gone();
        } else {
            if let Some(step) = undo {
                self.0.undo.borrow_mut().expect(command, step);
            }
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
        let mut set_again = None;
        {
            let mut m = self.0.model.borrow_mut();
            match event {
                DesktopEvent::Seen(seen) => {
                    m.adaptive = Some(seen.refresh);
                    m.profile_sync = Some(seen.sync);
                    m.charge_limit = seen.charge_limit;
                }
                DesktopEvent::ChargeLimitOff(result) => {
                    let keep = m.charge_limit_pending.take();
                    match result {
                        Ok(()) => set_again = keep,
                        Err(e) => {
                            tracing::warn!("GNOME's battery health setting: {e}");
                            toast = Some(Toast {
                                tone: ToastTone::Negative,
                                title: crate::pages::battery::CHARGE_LIMIT_OFF_FAILED().into(),
                                detail: Some(strings::failure(&e)),
                                undo: None,
                            });
                        }
                    }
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
                            undo: None,
                        });
                    }
                }
            }
        }
        if let Some(toast) = toast {
            self.toast(toast);
        }
        // UPower wrote a mode of its own as its switch went off: the mode shown is set again, as a
        // choice made through the service. If that stopped meanwhile, the user is told that the mode
        // was not set, as for a refusal.
        if let Some(mode) = set_again {
            let command = Command::SetBatteryMode(mode);
            if self.with_model(UiModel::can_change) {
                self.send(command);
            } else {
                tracing::warn!("{command:?} after GNOME's battery health setting: no service");
                self.toast(Toast {
                    tone: ToastTone::Negative,
                    title: strings::could_not_change(command).into(),
                    detail: Some(strings::SERVICE_UNREACHABLE().into()),
                    undo: None,
                });
            }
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

    /// Asks the service for the firmware test, once: not while it runs or after it answered, and
    /// not without the service.
    fn run_firmware_test(&self, daemon: &DaemonHandle) {
        let ask = self.with_model(|m| {
            m.can_change()
                && !matches!(
                    m.firmware_test,
                    FirmwareTestRun::Running | FirmwareTestRun::Done(_)
                )
        });
        if !ask {
            return;
        }
        self.0.model.borrow_mut().firmware_test = FirmwareTestRun::Running;
        if !daemon.send(Command::RunFirmwareTest) {
            self.worker_gone();
        }
        self.notify();
    }

    /// Why the sensors module is not loaded although the user turned it on: looked up once, off the
    /// main loop, for a page that is on screen and says it, and after something of it changed;
    /// `again` also when it is known already (the page was opened again). Only while the app says
    /// it ([`UiModel::sensors_reason_wanted`]). Looking at Secure Boot asks the firmware's runtime
    /// services (as `mokutil --sb-state`), so it is never done for nobody.
    pub fn ask_why_sensors_are_missing(&self, again: bool) {
        self.ask_why_sensors_are_missing_on(again, legion_control_core::read::Sysfs::from_env());
    }

    fn ask_why_sensors_are_missing_on(&self, again: bool, sysfs: legion_control_core::read::Sysfs) {
        let wanted = self
            .with_model(|m| m.sensors_reason_wanted() && (again || m.sensors_not_loaded.is_none()));
        if !wanted || self.0.asking_why.replace(true) {
            return;
        }
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let why = gio::spawn_blocking(move || {
                NotLoaded::read(&sysfs, &crate::pages::system::module::SENSORS)
            })
            .await;
            if let Some(ctrl) = Self::upgrade(&weak) {
                ctrl.0.asking_why.set(false);
                {
                    let mut m = ctrl.0.model.borrow_mut();
                    let why = why.unwrap_or(NotLoaded::NotInstalled);
                    m.sensors_not_loaded = m.sensors.missing().then_some(why);
                }
                ctrl.notify();
            }
        });
    }

    /// The experimental fan speeds the user turned on, as read from settings.json at the start.
    fn on_fans_opt_ins(&self, found: Vec<FansOptIn>) {
        self.0.model.borrow_mut().fans_opt_ins = Some(found);
        self.test_for_fans();
        self.notify();
    }

    /// Where the user turned on the experimental fan speeds for this machine type and this BIOS,
    /// they are shown only with a firmware test of this boot: it is asked for once the service
    /// runs, the machine type is known and the choice was read, as if the user had run it. Not
    /// after it ran (or failed) in this session, and not for a choice of another BIOS.
    fn test_for_fans(&self) {
        let Some(daemon) = &self.0.daemon else {
            return;
        };
        let wanted = self.with_model(|m| {
            let same_bios = m
                .fans_opt_in()
                .is_some_and(|o| m.device.bios.as_ref() == Some(&o.bios));
            same_bios
                && m.firmware_test == FirmwareTestRun::NotRun
                && matches!(m.experimental_fans(), ExperimentalFans::Untested)
        });
        if wanted {
            self.run_firmware_test(daemon);
        }
    }

    /// Turns the experimental fan speeds of this machine type on or off (the switch of the dialog
    /// "Test my laptop"). On only while every other gate holds: stored with the BIOS and the code
    /// of every fan call the test recognised. Saved off the main loop (not in the demo).
    pub fn set_experimental_fans(&self, on: bool) {
        let change = self.with_model(|m| {
            let machine_type = m.device.machine_type.clone()?;
            match (on, m.experimental_fans()) {
                (true, ExperimentalFans::Offered { keys, .. }) => {
                    let opt_in = FansOptIn {
                        machine_type: machine_type.clone(),
                        bios: m.device.bios.clone()?,
                        keys,
                    };
                    Some((machine_type, Some(opt_in)))
                }
                (false, _) if m.fans_opt_in().is_some() => Some((machine_type, None)),
                _ => None,
            }
        });
        let Some((machine_type, opt_in)) = change else {
            return;
        };
        let demo = {
            let mut m = self.0.model.borrow_mut();
            let list = m.fans_opt_ins.get_or_insert_with(Vec::new);
            list.retain(|o| o.machine_type != machine_type);
            list.extend(opt_in.clone());
            m.demo
        };
        self.notify();
        // The tests never write the user's settings.
        if demo || cfg!(test) {
            return;
        }
        // Numbered now, in the order of the switch: a write that finishes late is skipped.
        let generation = store::next_generation();
        gio::spawn_blocking(move || {
            if let Err(e) = store::set_experimental_fans(generation, &machine_type, opt_in.as_ref())
            {
                tracing::warn!("could not remember the experimental fan speeds: {e}");
            }
        });
    }

    fn worker_gone(&self) {
        self.0.undo.borrow_mut().forget_all();
        let mut m = self.0.model.borrow_mut();
        m.service = ServiceStatus::NotRunning {
            reason: verbatim!("D-Bus worker stopped").into(),
        };
        m.firmware_test.service_lost();
        self.0.daemon_running.store(false, Ordering::Relaxed);
    }

    fn on_metrics(&self, event: MetricsEvent) {
        let interval = matches!(event, MetricsEvent::Refresh(_));
        let sample = matches!(event, MetricsEvent::Sample(_));
        // A driver that shows fans may have come later than the app.
        let device = matches!(event, MetricsEvent::Device(_) | MetricsEvent::Sensors(_));
        {
            let mut m = self.0.model.borrow_mut();
            match event {
                MetricsEvent::Refresh(every) => m.set_sensor_refresh(every),
                MetricsEvent::Device(device) => m.apply_device(device),
                MetricsEvent::Sensors(state) => m.apply_sensors(state),
                MetricsEvent::Sample(sample) => m.apply_sample(*sample),
                MetricsEvent::Disks(disks) => m.disks = disks,
            }
        }
        if interval {
            self.request_details();
        }
        if sample {
            self.ask_cpu_power();
        }
        if device {
            self.test_for_fans();
        }
        self.notify();
    }

    /// With the sensors' samples, while the Dashboard can be seen and the service reports the CPU
    /// package power: asks it for its state again, at most every [`CPU_POWER_EVERY`] (or as seldom
    /// as the sensors are read). StateChanged does not announce readings.
    fn ask_cpu_power(&self) {
        let wanted = self.0.details_shown.get()
            && self.with_model(|m| m.can_change() && m.caps.cpu_power)
            && due(self.0.cpu_power_asked.get(), CPU_POWER_EVERY);
        if wanted {
            self.0.cpu_power_asked.set(Some(Instant::now()));
            self.send(Command::ReadState);
        }
    }

    /// Turns GNOME's “Preserve Battery Health” off, as the user asked (the button under the
    /// charging modes), through UPower's own method; then sets the charging mode shown again,
    /// since UPower writes one of its own when the switch goes off (Fast where the battery has it,
    /// else Standard). Never without the user's request.
    pub fn turn_off_charge_limit(&self, keep: BatteryMode) {
        let Some(desktop) = &self.0.desktop else {
            self.update_demo(|m| {
                if let Some(limit) = &mut m.charge_limit {
                    limit.enabled = false;
                }
            });
            return;
        };
        if self.with_model(|m| m.charge_limit_pending.is_some()) {
            return;
        }
        if desktop.send(desktop::Request::ChargeLimitOff).is_ok() {
            self.0.model.borrow_mut().charge_limit_pending = Some(keep);
        } else {
            tracing::warn!("GNOME's battery health setting: the desktop's worker stopped");
            self.toast(Toast {
                tone: ToastTone::Negative,
                title: crate::pages::battery::CHARGE_LIMIT_OFF_FAILED().into(),
                detail: None,
                undo: None,
            });
        }
        self.notify();
    }

    fn on_event(&self, event: DaemonEvent) {
        let mut toast = None;
        let mut applied = None;
        let bus_lost = matches!(event, DaemonEvent::BusLost(_));
        let connected = matches!(event, DaemonEvent::Connected { .. });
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
                            undo: None,
                        });
                    }
                    self.0.user_reconnect.set(false);
                    self.0.bus_retries.set(0);
                    m.caps = *caps;
                    m.service = ServiceStatus::Running { version };
                    m.apply_state(&state);
                    m.firmware_test.service_back();
                }
                DaemonEvent::State(state) => m.apply_state(&state),
                DaemonEvent::Disconnected(reason) | DaemonEvent::BusLost(reason) => {
                    tracing::info!("daemon not available: {reason}");
                    if user_reconnect {
                        toast = Some(Toast {
                            tone: ToastTone::Negative,
                            title: strings::SERVICE_START_FAILED().into(),
                            detail: Some(reason.clone()),
                            undo: None,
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
                    m.firmware_test.service_lost();
                    self.0.undo.borrow_mut().forget_all();
                }
                DaemonEvent::FirmwareTest(answer) => {
                    if let Err(e) = &answer {
                        tracing::warn!("the firmware test gave no answer: {e:?}");
                    }
                    m.firmware_test.answered(answer);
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
                        self.0.undo.borrow_mut().forget(command);
                        if !was_abandoned {
                            toast = Some(Toast {
                                tone: ToastTone::Negative,
                                title: strings::could_not_change(command).into(),
                                detail: Some(strings::failure(&e)),
                                undo: None,
                            });
                        }
                    } else {
                        applied = Some(command);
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
        if let Some(command) = applied {
            self.applied(command);
        }
        if connected {
            self.test_for_fans();
        }
        self.notify();
    }

    /// `command` was applied: offers to undo it if it was a risky change; otherwise an offer that
    /// set back the same limit or the curve no longer does (its toast updated, or gone).
    fn applied(&self, command: Command) {
        let update = self.0.undo.borrow_mut().applied(command, Instant::now());
        match update {
            Some(undo::Update::Show(shown)) => self.toast(Toast::undo(shown)),
            Some(undo::Update::Gone(id)) => self.withdraw_toast(id),
            None => {}
        }
    }

    /// For a risky change that [`undo::risky`] does not see (the GPU overclock set to Always):
    /// `undo` sets it back. Offered once `command` is applied, which the caller sends right after
    /// this; at once without one (only the app's part changed). Not while Undo itself sends.
    pub fn expect_undo(&self, command: Option<Command>, undo: undo::Step) {
        if self.0.undoing.get() {
            return;
        }
        match command {
            Some(command) => self.0.undo.borrow_mut().expect(command, undo),
            None => {
                let shown = self.0.undo.borrow_mut().offer(undo, Instant::now());
                self.toast(Toast::undo(shown));
            }
        }
    }

    /// "Undo" of the toast `id`: sets back what it offered, through the same setters as the pages,
    /// while the offer lasts. Nothing it sends is offered again, and it never raises a limit: one
    /// that is lower now than the value it would set back stays (a later change took it out of the
    /// offer already, [`undo::Book::applied`]; this is the last check).
    pub fn undo(&self, id: u64) {
        let steps = self.0.undo.borrow_mut().take(id, Instant::now());
        let Some(steps) = steps else {
            return;
        };
        self.0.undoing.set(true);
        for step in steps {
            match step {
                undo::Step::Send(command @ Command::SetCustomLimit(limit, value)) => {
                    let now = self.with_model(|m| m.custom_limit_applied(limit));
                    if now.is_some_and(|now| value <= now) {
                        self.send(command);
                    } else {
                        tracing::info!("{limit:?} not set back to {value}: it is {now:?} now");
                    }
                }
                undo::Step::Send(command) => self.send(command),
                undo::Step::Overclock(choice) => crate::games::undo_overclock(choice),
            }
        }
        self.0.undoing.set(false);
    }

    /// Ctrl+Z: "Undo" of the newest offer that still lasts. False without one, so that the key goes
    /// on to whatever else uses it.
    pub fn undo_newest(&self) -> bool {
        let newest = self.0.undo.borrow().newest(Instant::now());
        let Some(id) = newest else {
            return false;
        };
        self.undo(id);
        self.withdraw_toast(id);
        true
    }

    /// The toast `id` has the pointer or the keyboard focus, or no longer has: its offer lasts while
    /// it has, and has its full time again afterwards, as the toast does.
    pub fn hold_undo(&self, id: u64, held: bool) {
        self.0.undo.borrow_mut().hold(id, held, Instant::now());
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

    /// How long the laptop has been on battery counts from the unplugging the app saw, on the clock
    /// of the samples (`CLOCK_BOOTTIME`, so a sleep in between counts too).
    #[test]
    fn on_battery_since_the_unplugging_the_app_saw() {
        let mut m = UiModel::empty(false);
        let sample = |ac_online, at_s: u64| metrics::Sample {
            ac_online,
            boottime: Some(Duration::from_secs(at_s)),
            ..metrics::Sample::default()
        };
        // Started on battery: since when is not known.
        m.apply_sample(sample(Some(false), 1000));
        m.apply_sample(sample(Some(false), 5000));
        assert_eq!(m.on_battery_minutes(), None);
        // Plugged in, then unplugged: from that sample on.
        m.apply_sample(sample(Some(true), 6000));
        assert_eq!(m.on_battery_minutes(), None);
        m.apply_sample(sample(Some(false), 6010));
        assert_eq!(m.on_battery_minutes(), Some(0));
        m.apply_sample(sample(Some(false), 6010 + 59));
        assert_eq!(m.on_battery_minutes(), Some(0));
        // An hour asleep in between: the clock went on.
        m.apply_sample(sample(Some(false), 6010 + 3600 + 600));
        assert_eq!(m.on_battery_minutes(), Some(70));
        // A sample that can't tell the power source keeps the time.
        m.apply_sample(sample(None, 6010 + 4260));
        assert_eq!(
            m.on_battery_minutes(),
            None,
            "not on battery as far as known"
        );
        m.apply_sample(sample(Some(false), 6010 + 4320));
        assert_eq!(m.on_battery_minutes(), Some(72));
        // The charger again: gone, and a new unplugging starts over.
        m.apply_sample(sample(Some(true), 20_000));
        assert_eq!(m.power.unplugged_at, None);
        m.apply_sample(sample(Some(false), 20_100));
        m.apply_sample(sample(Some(false), 20_100 + 120));
        assert_eq!(m.on_battery_minutes(), Some(2));
        // A clock that can't be read gives no time.
        m.apply_sample(metrics::Sample {
            ac_online: Some(false),
            ..metrics::Sample::default()
        });
        assert_eq!(m.on_battery_minutes(), None);
        assert!(metrics::boottime().is_some(), "this system's clock");
    }

    /// Held for the whole of every test that makes a [`Controller`] (five tests, and the helper that
    /// runs inside [`controller_flows`] under its lock): the controller schedules GLib timeouts on
    /// the default main context, which only one thread at a time may own, and `controller_flows`
    /// owns it while it waits in `iteration(true)`. Without the lock the tests running beside it
    /// fail now and then with "default main context already acquired by another thread". It is a
    /// plain `Mutex`, which one thread cannot take twice: a helper that a test holding it calls
    /// must not take it again. Taken twice on one thread, it panics rather than wait for itself.
    fn main_context() -> MainContext {
        static MAIN_CONTEXT: std::sync::Mutex<()> = std::sync::Mutex::new(());
        assert!(
            !MAIN_CONTEXT_HELD.get(),
            "main_context() taken twice on one thread: it would wait for itself"
        );
        let lock = MAIN_CONTEXT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        MAIN_CONTEXT_HELD.set(true);
        MainContext { _lock: lock }
    }

    thread_local! {
        /// This thread holds [`main_context`].
        static MAIN_CONTEXT_HELD: Cell<bool> = const { Cell::new(false) };
    }

    /// The lock of [`main_context`], until it is dropped.
    struct MainContext {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for MainContext {
        fn drop(&mut self) {
            MAIN_CONTEXT_HELD.set(false);
        }
    }

    /// A second [`main_context`] on the thread that holds it fails at once instead of waiting for
    /// itself (which hung the whole test run once).
    #[test]
    #[should_panic(expected = "taken twice on one thread")]
    fn main_context_cannot_be_taken_twice_on_one_thread() {
        let _context = main_context();
        let _again = main_context();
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

    /// A risky change is offered for undo once the service applied it, several of one kind in one
    /// toast; Undo sends the values from before through the same setters, and offers nothing for
    /// them.
    #[test]
    fn undo_sets_back_what_the_service_applied() {
        let _context = main_context();
        let (ctrl, mut commands, toasts) = controller();
        let limits = |long, peak| {
            vec![
                LimitValue {
                    limit: CustomLimit::CpuLongTerm,
                    value: long,
                },
                LimitValue {
                    limit: CustomLimit::CpuPeak,
                    value: peak,
                },
            ]
        };
        let curve = FanCurve {
            mode: 2,
            levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9],
        };
        let state = |long, peak, curve| State {
            thermal_mode: Some(ThermalMode::Custom),
            custom_limits: limits(long, peak),
            fan_curve: Some(curve),
            ..State::default()
        };
        ctrl.on_event(DaemonEvent::Connected {
            caps: Box::default(),
            state: Box::new(state(50, 60, curve)),
            version: None,
        });
        toasts.borrow_mut().clear();
        while commands.try_recv().is_ok() {}
        let done = |command| {
            ctrl.on_event(DaemonEvent::CommandDone {
                command,
                result: Ok(()),
            });
        };

        let raise = Command::SetCustomLimit(CustomLimit::CpuLongTerm, 70);
        ctrl.send(raise);
        assert_eq!(commands.try_recv().ok(), Some(raise));
        assert!(toasts.borrow().is_empty(), "not before it is applied");
        done(raise);
        let toast = toasts.borrow_mut().pop().expect("a toast with Undo");
        let id = toast.undo.expect("its offer");
        assert_eq!(
            (toast.tone, toast.title.as_str()),
            (ToastTone::Positive, "1 Custom limit raised")
        );
        ctrl.on_event(DaemonEvent::State(Box::new(state(70, 60, curve))));

        // The same slider again and another one: the same offer, from the first values.
        for command in [
            Command::SetCustomLimit(CustomLimit::CpuLongTerm, 80),
            Command::SetCustomLimit(CustomLimit::CpuPeak, 90),
        ] {
            ctrl.send(command);
            done(command);
        }
        // Each one updates the same toast (the window shows one for an ID).
        let shown: Vec<Toast> = toasts.borrow_mut().drain(..).collect();
        assert!(shown.len() == 2 && shown.iter().all(|t| t.undo == Some(id)));
        assert_eq!(shown[1].title, "2 Custom limits raised");
        ctrl.on_event(DaemonEvent::State(Box::new(state(80, 90, curve))));
        // Refused: nothing to undo.
        let refused = Command::SetCustomLimit(CustomLimit::CpuPeak, 95);
        ctrl.send(refused);
        ctrl.on_event(DaemonEvent::CommandDone {
            command: refused,
            result: Err(Failure::Refused("out of range".into())),
        });
        assert!(toasts.borrow_mut().pop().is_some_and(|t| t.undo.is_none()));
        assert!(toasts.borrow().is_empty());
        // A fan curve has its own.
        let quieter = FanCurve {
            levels: [1, 1, 2, 3, 4, 5, 6, 7, 8, 9],
            ..curve
        };
        ctrl.send(Command::SetFanCurve(quieter));
        done(Command::SetFanCurve(quieter));
        let fans = toasts.borrow_mut().pop().unwrap();
        assert_eq!(fans.title, "Fan curve applied");
        assert_ne!(fans.undo, Some(id));
        ctrl.on_event(DaemonEvent::State(Box::new(state(80, 90, quieter))));
        while commands.try_recv().is_ok() {}

        // Undo: the values from before the first change, through the setters.
        ctrl.undo(id);
        let sent: Vec<Command> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert_eq!(
            sent,
            [
                Command::SetCustomLimit(CustomLimit::CpuLongTerm, 50),
                Command::SetCustomLimit(CustomLimit::CpuPeak, 60),
            ]
        );
        for command in sent {
            done(command);
        }
        assert!(
            toasts.borrow().is_empty(),
            "nothing offered for what Undo set back"
        );
        // Once only.
        ctrl.undo(id);
        assert!(commands.try_recv().is_err());
        ctrl.undo(fans.undo.unwrap());
        assert_eq!(commands.try_recv().ok(), Some(Command::SetFanCurve(curve)));

        // What needs no answer is offered at once; the service gone takes what waits for one.
        ctrl.expect_undo(
            None,
            undo::Step::Overclock(crate::games::overclock::Choice::Off),
        );
        let oc = toasts.borrow_mut().pop().unwrap();
        assert_eq!(oc.title, "GPU overclock on at all times");
        let raise = Command::SetCustomLimit(CustomLimit::CpuLongTerm, 75);
        ctrl.send(raise);
        ctrl.on_event(DaemonEvent::Disconnected("stopped".into()));
        done(raise);
        assert!(toasts.borrow().is_empty());
    }

    /// Undo sets back exactly the last applied set: never a value the service refused, and nothing
    /// for a limit that a later change lowered (the toast says one fewer, or goes). It never raises a
    /// limit, and the demo's made-up toast is not offered outside the demo.
    #[test]
    fn undo_follows_what_was_applied_last() {
        let _context = main_context();
        let (ctrl, mut commands, toasts) = controller();
        let withdrawn = Rc::new(RefCell::new(Vec::new()));
        let sink = withdrawn.clone();
        ctrl.set_withdraw_sink(move |id| sink.borrow_mut().push(id));
        let (long, peak) = (CustomLimit::CpuLongTerm, CustomLimit::CpuPeak);
        let state = |long_value, peak_value| {
            Box::new(State {
                thermal_mode: Some(ThermalMode::Custom),
                custom_limits: vec![
                    LimitValue {
                        limit: long,
                        value: long_value,
                    },
                    LimitValue {
                        limit: peak,
                        value: peak_value,
                    },
                ],
                ..State::default()
            })
        };
        ctrl.on_event(DaemonEvent::Connected {
            caps: Box::default(),
            state: state(50, 60),
            version: None,
        });
        let sent = |commands: &mut UnboundedReceiver<Command>| -> Vec<Command> {
            std::iter::from_fn(|| commands.try_recv().ok()).collect()
        };
        let answer = |command, result| {
            ctrl.on_event(DaemonEvent::CommandDone { command, result });
        };
        let apply = |command, after: Box<State>| {
            ctrl.send(command);
            ctrl.on_event(DaemonEvent::State(after));
            ctrl.on_event(DaemonEvent::CommandDone {
                command,
                result: Ok(()),
            });
        };
        toasts.borrow_mut().clear();

        // Two raises in flight; the first is refused, the second applied: back to 50, never 60.
        let (first, second) = (
            Command::SetCustomLimit(long, 60),
            Command::SetCustomLimit(long, 70),
        );
        ctrl.send(first);
        ctrl.send(second);
        answer(first, Err(Failure::Refused("firmware error".into())));
        ctrl.on_event(DaemonEvent::State(state(70, 60)));
        answer(second, Ok(()));
        let offer = toasts.borrow_mut().pop().expect("a toast with Undo");
        assert_eq!(offer.title, "1 Custom limit raised");
        sent(&mut commands);
        ctrl.undo(offer.undo.unwrap());
        assert_eq!(sent(&mut commands), [Command::SetCustomLimit(long, 50)]);
        ctrl.on_event(DaemonEvent::State(state(50, 60)));
        answer(Command::SetCustomLimit(long, 50), Ok(()));
        toasts.borrow_mut().clear();

        // Raise two, then lower one below where it was: Undo leaves that one alone.
        apply(Command::SetCustomLimit(long, 90), state(90, 60));
        apply(Command::SetCustomLimit(peak, 95), state(90, 95));
        let id = toasts.borrow().last().and_then(|t| t.undo).unwrap();
        assert_eq!(
            toasts.borrow().last().unwrap().title,
            "2 Custom limits raised"
        );
        apply(Command::SetCustomLimit(long, 40), state(40, 95));
        let smaller = toasts.borrow_mut().pop().unwrap();
        assert_eq!(
            (smaller.undo, smaller.title.as_str()),
            (Some(id), "1 Custom limit raised")
        );
        sent(&mut commands);
        ctrl.undo(id);
        assert_eq!(sent(&mut commands), [Command::SetCustomLimit(peak, 60)]);
        ctrl.on_event(DaemonEvent::State(state(40, 60)));
        answer(Command::SetCustomLimit(peak, 60), Ok(()));
        toasts.borrow_mut().clear();

        // Raise, then lower: nothing is left, the toast goes and Undo sends nothing.
        apply(Command::SetCustomLimit(long, 90), state(90, 60));
        let id = toasts.borrow_mut().pop().and_then(|t| t.undo).unwrap();
        apply(Command::SetCustomLimit(long, 45), state(45, 60));
        assert!(toasts.borrow().is_empty());
        assert_eq!(*withdrawn.borrow(), [id]);
        sent(&mut commands);
        ctrl.undo(id);
        assert!(sent(&mut commands).is_empty());

        // Lowered by someone else meanwhile (another client): Undo does not raise it again.
        apply(Command::SetCustomLimit(long, 90), state(90, 60));
        let id = toasts.borrow_mut().pop().and_then(|t| t.undo).unwrap();
        ctrl.on_event(DaemonEvent::State(state(30, 60)));
        sent(&mut commands);
        ctrl.undo(id);
        assert!(sent(&mut commands).is_empty());
        // Ctrl+Z takes the newest offer that lasts, and the key goes on without one.
        apply(Command::SetCustomLimit(peak, 80), state(30, 80));
        let id = toasts.borrow_mut().pop().and_then(|t| t.undo).unwrap();
        sent(&mut commands);
        assert!(ctrl.undo_newest());
        assert_eq!(sent(&mut commands), [Command::SetCustomLimit(peak, 60)]);
        assert_eq!(withdrawn.borrow().last(), Some(&id));
        assert!(!ctrl.undo_newest());

        // The demo's situations do nothing outside the demo.
        ctrl.demo_scene(DemoScene::ToastUndo);
        assert!(toasts.borrow().is_empty());
        assert!(!ctrl.undo_newest());
        assert!(sent(&mut commands).is_empty());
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

    /// Sensors through LenovoLegionLinux: where its sensors are read, where they come from and how
    /// often they are read, as the confirmation of the machine type says; only while the
    /// capabilities allow them.
    #[test]
    fn the_sensors_through_lll_say_how_often_they_are_read() {
        use legion_control_core::{fake::FakeLaptop, paths};
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let mut m = UiModel::of_sysfs(laptop.sysfs());
        assert!(m.caps.lll_sensors);
        assert_eq!(
            m.other_fans_note(),
            "Sensors through LenovoLegionLinux · updates every 5 seconds"
        );
        assert_eq!(m.other_fans_missing_tip(), strings::LLL_FANS_MISSING_TIP());
        assert_eq!(m.lll_load(), m.caps.lll_instance);
        assert!(m.lll_load().is_some() && m.lll_sensors_read().is_some());
        // Loaded again after the service's start: not read here until its next start gives that
        // load, and said so.
        m.apply_sample(metrics::Sample {
            lll_reloaded: true,
            ..metrics::Sample::default()
        });
        assert_eq!(m.other_fans_missing_tip(), strings::LLL_RELOADED_TIP());
        assert!(m.lll_sensors().is_some() && m.lll_sensors_read().is_none());
        // Its words name the two pages that leave them out (System › Sensors reads every load)
        // and promise nothing for the service's next start: a load with force=1 is not given
        // then, and these pages take our module's fans, untested.
        for page in [strings::NAV_DASHBOARD(), strings::NAV_PERFORMANCE()] {
            assert!(strings::LLL_RELOADED_TIP().contains(page), "{page}");
        }
        let forced = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        forced.remove("/sys/module/legion_laptop/parameters/force");
        forced.put("/sys/module/legion_laptop/parameters/force", "Y\n");
        let next_start = UiModel::of_sysfs(forced.sysfs());
        assert!(!next_start.caps.lll_sensors && next_start.lll_load().is_none());
        assert_eq!(next_start.other_fans(), None);
        m.apply_sample(metrics::Sample::default());
        assert_eq!(m.other_fans_missing_tip(), strings::LLL_FANS_MISSING_TIP());
        // The GPU's temperature through it: credited to it, not to the EC.
        assert_eq!(m.other_fans_shown(), 2);
        m.gpu.power = DgpuPower::Active;
        m.gpu.temp_c = Some(41.0);
        assert_eq!(
            m.gpu_temp_tip().as_deref(),
            Some("Sensors through LenovoLegionLinux · updates every 5 seconds")
        );
        assert_eq!(m.gpu_detail(), strings::GPU_ACTIVE_LLL());
        m.gpu.temp_c = None;
        assert_eq!(m.gpu_temp_tip(), None);
        assert_eq!(m.gpu_detail(), strings::GPU_ACTIVE_NO_SENSOR());
        // Our module's EC on the tested laptop, as before.
        let mut tested = UiModel::of_sysfs(FakeLaptop::new("82rg").sysfs());
        tested.gpu.power = DgpuPower::Active;
        tested.gpu.temp_c = Some(41.0);
        assert_eq!(tested.gpu_temp_tip(), None);
        assert_eq!(tested.gpu_detail(), strings::GPU_ACTIVE_EC());
        // The 83S0's second fan reads the first one's speed: one place.
        let s0 = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        s0.put(paths::DMI_PRODUCT_NAME, "83S0\n");
        s0.put(paths::DMI_BIOS_VERSION, "SUCN15WW\n");
        assert_eq!(UiModel::of_sysfs(s0.sysfs()).other_fans_shown(), 1);
        // A service that gives no load: nothing.
        let mut without_load = m.clone();
        without_load.caps.lll_instance = None;
        assert_eq!(without_load.lll_sensors(), None);
        assert_eq!(without_load.lll_load(), None);
        // Where the module reads them in the EC: every second.
        laptop.put(paths::DMI_PRODUCT_NAME, "82JU\n");
        laptop.put(paths::DMI_BIOS_VERSION, "GKCN65WW\n");
        let ec = UiModel::of_sysfs(laptop.sysfs());
        assert_eq!(
            ec.other_fans_note(),
            "Sensors through LenovoLegionLinux · updates every second"
        );
        // Not allowed (the module's force, an older service): our module's, untested.
        m.caps.lll_sensors = false;
        assert_eq!(m.other_fans(), None);
        assert!(!m.firmware_fans_offered());
        // The fans of lenovo-wmi-other keep their words.
        let mainline = UiModel::of_sysfs(FakeLaptop::new("mainline-tested").sysfs());
        assert_eq!(
            mainline.other_fans_note(),
            "Updates every 5 seconds: each reading asks the firmware"
        );
        assert_eq!(
            mainline.other_fans_missing_tip(),
            strings::FIRMWARE_FANS_MISSING_TIP()
        );
    }

    /// The fans of the firmware: offered only where the owner of the machine type tested them, or
    /// another project or person confirmed them (the 83NN, and the 83KY of 83ky-linux-6.17 and
    /// two-handlers-6.18); their lines run only while a page shows them.
    #[test]
    fn firmware_fans_where_their_owner_tested_them() {
        use legion_control_core::fake::{FakeLaptop, Model};
        for model in Model::names() {
            let m = UiModel::of_sysfs(FakeLaptop::new(&model).sysfs());
            let confirmed = matches!(
                model.as_str(),
                "83nn-linux-7.2" | "83ky-linux-6.17" | "two-handlers-6.18"
            );
            let offered = model.starts_with("mainline-tested") || confirmed;
            // The 83N2's sensors through LenovoLegionLinux: in a fake tree its `force` can be read
            // without the service, which only root can on a live system.
            let lll = model == "lll-0.1.11-7.3-83n2";
            assert_eq!(m.firmware_fans_offered(), offered || lll, "{model}");
            let other = match (offered, lll) {
                (true, _) => Some(OtherFans::Firmware),
                (_, true) => m.lll_sensors().map(OtherFans::Lll),
                _ => None,
            };
            assert_eq!(m.other_fans(), other, "{model}");
            assert_eq!(m.lll_sensors().is_some(), lll, "{model}");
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
        let _context = main_context();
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

    // One test for these flows, and every other test that makes a controller holds
    // [`main_context`]: the controller schedules GLib timeouts on the default main context, which
    // only one thread at a time may use.
    #[test]
    fn controller_flows() {
        let _context = main_context();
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
                charge_limit: None,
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

        gnomes_battery_health_is_turned_off_only_when_asked();
    }

    /// The G2 laptop of the tests (`firmware_fans::testing`) as the app sees it while the service
    /// runs, with this firmware test and the choices read from the settings (none).
    fn g2_model(
        laptop: &legion_control_core::fake::FakeLaptop,
        test: Option<FirmwareTest>,
    ) -> UiModel {
        let mut m = UiModel::of_sysfs(laptop.sysfs());
        m.service = ServiceStatus::Running { version: None };
        if let Some(test) = test {
            m.firmware_test = FirmwareTestRun::Done(Arc::new(test));
        }
        m.fans_opt_ins = Some(Vec::new());
        m
    }

    /// The choice the switch stores now, for the keys and code the test recognised.
    fn turned_on(m: &UiModel) -> FansOptIn {
        let ExperimentalFans::Offered { keys, .. } = m.experimental_fans() else {
            panic!("not offered: {:?}", m.experimental_fans());
        };
        FansOptIn {
            machine_type: m.device.machine_type.clone().unwrap(),
            bios: m.device.bios.clone().unwrap(),
            keys,
        }
    }

    /// The experimental fan speeds are on only while every gate holds: the user's choice for this
    /// machine type, a firmware test of this session that recognises every fan call, the same BIOS
    /// and the same code as when they were turned on, a fan of lenovo-wmi-other, and no other source
    /// of fan speeds. Each missing gate says why the switch can't be used, or hides it.
    #[test]
    fn experimental_fans_follow_every_gate() {
        use firmware_fans::testing;
        use legion_control_core::fake::{Shape, SyntheticFirmware};
        let two = FanSet::NONE.with(1).with(2);
        let laptop = testing::laptop();
        let recognised = testing::recognised(&laptop);
        let mut m = g2_model(&laptop, Some(recognised.clone()));
        assert!(m.device.wmi_other_fans);
        let ExperimentalFans::Offered { keys, fans, reset } = m.experimental_fans() else {
            panic!("{:?}", m.experimental_fans());
        };
        assert_eq!((keys.len(), fans, reset), (2, two, false));
        assert_eq!(m.other_fans(), None);
        assert_eq!(m.experimental_fans_read(), FanSet::NONE);
        // Turned on: shown, read, and said to be experimental.
        let choice = turned_on(&m);
        m.fans_opt_ins = Some(vec![choice.clone()]);
        assert_eq!(m.experimental_fans(), ExperimentalFans::On(two));
        assert_eq!(m.other_fans(), Some(OtherFans::Experimental(two)));
        assert_eq!(m.experimental_fans_read(), two);
        assert!(m.firmware_fans_offered());
        assert_eq!(m.other_fans_shown(), 2);
        let note = m.other_fans_note();
        assert!(
            note.starts_with(strings::FAN_SPEEDS_EXPERIMENTAL_NOTE()),
            "{note}"
        );
        assert!(
            note.ends_with(&strings::firmware_read_every(firmware_fans::EVERY)),
            "{note}"
        );
        assert_eq!(
            m.other_fans_missing_tip(),
            strings::FIRMWARE_FANS_MISSING_TIP()
        );
        assert_eq!(m.gpu_temp_tip(), None);
        assert!(!m.experimental_fans_reset());

        // No result yet, or one that does not recognise the fans: off.
        let mut untested = m.clone();
        untested.firmware_test = FirmwareTestRun::NotRun;
        assert_eq!(untested.experimental_fans(), ExperimentalFans::Untested);
        let mut blocked = m.clone();
        blocked.firmware_test = FirmwareTestRun::Done(Arc::new(testing::as_is(&laptop)));
        assert_eq!(blocked.experimental_fans(), ExperimentalFans::Blocked);
        // Another BIOS: off until turned on again; the dialog says why.
        let mut other_bios = m.clone();
        other_bios.device.bios = Some("Q7CN99WW".into());
        assert!(matches!(
            other_bios.experimental_fans(),
            ExperimentalFans::Offered { reset: true, .. }
        ));
        assert!(other_bios.experimental_fans_reset());
        untested.device.bios = Some("Q7CN99WW".into());
        assert!(untested.experimental_fans_reset(), "before a result too");
        // Other code: off, and offered again.
        let mut other_code = m.clone();
        let mut changed = choice.clone();
        changed
            .keys
            .insert(testing::FAN_KEYS[1].into(), "00".repeat(16));
        other_code.fans_opt_ins = Some(vec![changed]);
        assert!(matches!(
            other_code.experimental_fans(),
            ExperimentalFans::Offered { reset: false, .. }
        ));
        // The choice of another machine type counts for nothing here.
        let mut other_type = m.clone();
        other_type.fans_opt_ins = Some(vec![FansOptIn {
            machine_type: "83KY".into(),
            ..choice.clone()
        }]);
        assert!(matches!(
            other_type.experimental_fans(),
            ExperimentalFans::Offered { .. }
        ));
        // lenovo-wmi-other shows no fan. Before Linux 7.0, where the test recognised the fan calls
        // of the G2 path, the switch says that a newer Linux is needed; where it did not, that the
        // firmware does not match.
        let mut no_driver = m.clone();
        no_driver.device.wmi_other_fans = false;
        no_driver.device.linux_before_7 = true;
        assert_eq!(no_driver.experimental_fans(), ExperimentalFans::NoDriver);
        assert!(!no_driver.experimental_fans_reset());
        let mut old_blocked = no_driver.clone();
        let g2_unknown = FirmwareTest {
            functions: vec![legion_control_core::FunctionResult {
                function: legion_control_core::FirmwareFunction::FanRpm,
                verdict: legion_control_core::Verdict::Different,
                generation: Some(legion_control_core::Generation::G2),
                implementation: None,
            }],
            interfaces: recognised.interfaces.clone(),
            ..FirmwareTest::default()
        };
        old_blocked.firmware_test = FirmwareTestRun::Done(Arc::new(g2_unknown));
        assert_eq!(old_blocked.experimental_fans(), ExperimentalFans::Blocked);
        // A newer Linux would not help, or nobody knows yet: no switch. On Linux 7.0 or later, on
        // a laptop whose fan calls are on another path, and before a result.
        let mut no_switch = Vec::new();
        // The firmware lacks the block that driver takes its list of fans from.
        let mut no_list = no_driver.clone();
        let mut without = recognised.clone();
        without
            .interfaces
            .retain(|i| i.guid != legion_control_core::ids::WMI_FAN_TEST_DATA);
        assert!(without.interfaces.len() < recognised.interfaces.len());
        no_list.firmware_test = FirmwareTestRun::Done(Arc::new(without));
        no_switch.push(no_list);
        let mut newer = no_driver.clone();
        newer.device.linux_before_7 = false;
        no_switch.push(newer);
        let mut other_path = no_driver.clone();
        other_path.firmware_test = FirmwareTestRun::Done(Arc::new(FirmwareTest {
            functions: vec![legion_control_core::FunctionResult {
                function: legion_control_core::FirmwareFunction::FanRpm,
                verdict: legion_control_core::Verdict::Recognised,
                generation: Some(legion_control_core::Generation::G1),
                implementation: None,
            }],
            ..FirmwareTest::default()
        }));
        no_switch.push(other_path);
        let mut no_result = no_driver.clone();
        no_result.firmware_test = FirmwareTestRun::NotRun;
        no_switch.push(no_result);
        for case in &no_switch {
            assert_eq!(case.experimental_fans(), ExperimentalFans::NotHere);
            assert_eq!(case.other_fans(), None);
        }
        // Not a Lenovo.
        let mut other_vendor = m.clone();
        other_vendor.device.lenovo = false;
        assert_eq!(other_vendor.experimental_fans(), ExperimentalFans::NotHere);
        // The LenovoLegionLinux module bound at the start.
        let bound = testing::laptop();
        bound.bind_lll();
        let mut lll = g2_model(&bound, Some(recognised.clone()));
        lll.fans_opt_ins = Some(vec![choice.clone()]);
        assert_eq!(lll.experimental_fans(), ExperimentalFans::NotHere);
        assert_eq!(lll.other_fans(), None);
        for case in [
            untested,
            blocked,
            other_bios,
            other_code,
            other_type,
            no_driver,
            old_blocked,
            other_vendor,
            lll,
        ] {
            assert_eq!(case.experimental_fans_read(), FanSet::NONE);
            assert_eq!(case.other_fans(), None);
        }
        // A firmware whose second fan reads the first one's speed: one fan.
        let mirrored = testing::laptop_with(&SyntheticFirmware {
            mirrored_fans: true,
            ..SyntheticFirmware::new(Shape::G2)
        });
        let mut one = g2_model(&mirrored, Some(testing::recognised(&mirrored)));
        one.fans_opt_ins = Some(vec![turned_on(&one)]);
        assert_eq!(
            one.experimental_fans(),
            ExperimentalFans::On(FanSet::NONE.with(1))
        );
        assert_eq!(one.other_fans_shown(), 1);
        assert_eq!(one.other_fans_numbers(), [1]);
        assert!(one.other_fans_experimental());
    }

    /// The places kept for the experimental fans before the first reading are numbered as the
    /// fans that are read: fans 1 and 4 where the second reads the first one's speed and the fourth
    /// has code of its own. Both pages say that they are experimental; other fan speeds are not.
    #[test]
    fn experimental_fans_keep_their_numbers_and_say_what_they_are() {
        use firmware_fans::testing;
        use legion_control_core::fake::FakeLaptop;
        let m = testing::turned_on(&testing::laptop(), testing::first_and_fourth());
        let fans = FanSet::NONE.with(1).with(4);
        assert_eq!(m.experimental_fans(), ExperimentalFans::On(fans));
        assert_eq!(m.experimental_fans_read(), fans);
        assert_eq!(m.other_fans_numbers(), [1, 4]);
        assert_eq!(m.other_fans_shown(), 2);
        assert!(m.other_fans_experimental());
        // Elsewhere: the first two, or as many as the confirmation says; never experimental.
        for model in ["83nn-linux-7.2", "82rg", "83f5-linux-7.2"] {
            let other = UiModel::of_sysfs(FakeLaptop::new(model).sysfs());
            assert_eq!(other.other_fans_numbers(), [1, 2], "{model}");
            assert!(!other.other_fans_experimental(), "{model}");
        }
    }

    /// Where the fan readings were confirmed (`FAN_READINGS_CONFIRMED`), and on the 82RG, the
    /// experimental fan speeds change nothing, whatever the user chose and the test found: the
    /// same source of fan speeds and the same words.
    #[test]
    fn confirmed_fans_and_the_82rg_keep_their_fans_and_words() {
        use firmware_fans::testing;
        use legion_control_core::fake::FakeLaptop;
        let recognised = testing::recognised(&testing::laptop());
        let (keys, _) = firmware_fans::recognised(&recognised).unwrap();
        for model in [
            "83nn-linux-7.2",
            "83ky-linux-6.17",
            "two-handlers-6.18",
            "82rg",
        ] {
            let laptop = FakeLaptop::new(model);
            let before = g2_model(&laptop, None);
            let mut m = g2_model(&laptop, Some(recognised.clone()));
            m.device.wmi_other_fans = true;
            m.fans_opt_ins = Some(vec![FansOptIn {
                machine_type: m.device.machine_type.clone().unwrap(),
                bios: m.device.bios.clone().unwrap(),
                keys: keys.clone(),
            }]);
            assert_eq!(m.experimental_fans(), ExperimentalFans::NotHere, "{model}");
            assert_eq!(m.experimental_fans_read(), FanSet::NONE, "{model}");
            assert_eq!(m.other_fans(), before.other_fans(), "{model}");
            assert_eq!(m.other_fans_note(), before.other_fans_note(), "{model}");
            if model == "82rg" {
                assert_eq!(m.other_fans(), None);
            } else {
                assert_eq!(m.other_fans(), Some(OtherFans::Firmware), "{model}");
                assert_eq!(
                    m.other_fans_note(),
                    strings::firmware_read_every(firmware_fans::EVERY),
                    "{model}"
                );
            }
        }
    }

    /// The experimental fan speeds decide nothing of the support list: on every fake laptop, its
    /// answer, the case, the badge and the capabilities are the same with and without them turned
    /// on (with a firmware test that recognises the fans), and the support list read again after
    /// the app showed them is the one from before.
    #[test]
    fn experimental_fans_change_no_support_decision() {
        use firmware_fans::testing;
        use legion_control_core::fake::{FakeLaptop, Model};
        let recognised = testing::recognised(&testing::laptop());
        let (keys, _) = firmware_fans::recognised(&recognised).unwrap();
        let names = Model::names();
        assert_eq!(names.len(), 22);
        let mut shown = Vec::new();
        let mut newer_linux = Vec::new();
        for model in &names {
            let laptop = FakeLaptop::new(model);
            let without = g2_model(&laptop, None);
            let mut with = g2_model(&laptop, Some(recognised.clone()));
            with.fans_opt_ins = Some(
                with.device
                    .machine_type
                    .clone()
                    .zip(with.device.bios.clone())
                    .map(|(machine_type, bios)| FansOptIn {
                        machine_type,
                        bios,
                        keys: keys.clone(),
                    })
                    .into_iter()
                    .collect(),
            );
            match with.experimental_fans() {
                ExperimentalFans::On(_) => shown.push(model.as_str()),
                // "It needs Linux 7.0 or later" only where that is so.
                ExperimentalFans::NoDriver => {
                    assert!(with.device.linux_before_7, "{model}");
                    newer_linux.push(model.as_str());
                }
                _ => {}
            }
            let support = |m: &UiModel| m.device.support.clone().unwrap();
            assert_eq!(support(&with), support(&without), "{model}");
            let case = support(&with).case();
            assert_eq!(case, support(&without).case(), "{model}");
            assert_eq!(
                strings::case_badge(case),
                strings::case_badge(support(&without).case()),
                "{model}"
            );
            assert_eq!(with.caps, without.caps, "{model}");
            assert_eq!(with.profile(), without.profile(), "{model}");
            assert_eq!(
                legion_control_core::support::of(laptop.sysfs()),
                support(&without),
                "{model}"
            );
        }
        // Shown only where nothing else shows fan speeds and lenovo-wmi-other has fans: the two
        // trees of the 83F5 on Linux 7.2 (the others have no fan of that driver, or another
        // source of fan speeds).
        assert_eq!(shown, ["83f5-linux-7.2", "wmi-other-battery-7.2"]);
        // With that test, "it needs Linux 7.0 or later" only on the trees of older kernels whose
        // lenovo-wmi-other has no fan; never on 7.0 or later (the 82WM and the 83LU on 7.3, the
        // 82WQ on 7.0 have no fan of that driver either).
        assert_eq!(newer_linux, ["83f5", "linux-6.12", "loq-bat1", "no-dgpu"]);
    }

    /// Which source of fan speeds is shown where there are several: one, never two. The sensors
    /// module's come last, as experimental, and only while `lenovo-wmi-other` shows none; its
    /// temperatures do not depend on that, and are not said to come from LenovoLegionLinux.
    #[test]
    fn the_sensors_module_comes_last() {
        use legion_control_core::fake::FakeLaptop;
        use sensors_module::testing::{G1, G2, add_mainline_fans, laptop};
        let two = FanSet::NONE.with(1).with(2);
        let mut m = UiModel::of_sysfs(laptop(&G1).sysfs());
        assert_eq!(m.other_fans(), Some(OtherFans::Module(two)));
        assert!(m.other_fans_experimental() && m.firmware_fans_offered());
        assert_eq!(m.other_fans_numbers(), [1, 2]);
        assert_eq!(m.sensors_used().unwrap().count(), 4);
        assert!(m.sensors_load().is_some());
        assert_eq!(
            m.other_fans_missing_tip(),
            strings::SENSORS_FANS_MISSING_TIP()
        );
        let note = m.other_fans_note();
        assert!(note.starts_with(strings::FAN_SPEEDS_EXPERIMENTAL_NOTE()));
        // The GPU's tile: the EC's temperature, never "via LenovoLegionLinux".
        m.gpu.power = DgpuPower::Active;
        assert_eq!(m.gpu_temp_tip(), None, "no temperature, no tooltip");
        assert_eq!(m.gpu_detail(), strings::GPU_ACTIVE_NO_SENSOR());
        m.gpu.temp_c = Some(47.0);
        assert_eq!(m.gpu_temp_tip().as_deref(), Some(note.as_str()));
        assert_eq!(m.gpu_detail(), strings::GPU_ACTIVE_EC());
        // The kernel's own driver shows its fans: ours go, the temperatures stay.
        let both = laptop(&G1);
        add_mainline_fans(&both);
        let m = UiModel::of_sysfs(both.sysfs());
        let used = m.sensors_used().unwrap();
        assert_eq!((used.fans, used.count()), (FanSet::NONE, 2));
        assert_eq!(m.other_fans(), None);
        assert!(m.sensors_load().is_some());
        // Of a module with fans alone nothing is left to read.
        let both = laptop(&G2);
        add_mainline_fans(&both);
        let m = UiModel::of_sysfs(both.sysfs());
        assert_eq!((m.other_fans(), m.sensors_load()), (None, None));

        // The experimental fans of that driver, turned on: those.
        let g2 = firmware_fans::testing::laptop();
        g2.bind_sensors_module(&G1);
        let test = firmware_fans::testing::recognised(&g2);
        let m = firmware_fans::testing::turned_on(&g2, test);
        assert_eq!(m.other_fans(), Some(OtherFans::Experimental(two)));
        // Confirmed readings of that driver, also where it shows none; the sensors through
        // LenovoLegionLinux.
        for model in ["83nn-linux-7.2", "83ky-linux-6.17"] {
            let laptop = FakeLaptop::new(model);
            laptop.bind_sensors_module(&G1);
            let m = UiModel::of_sysfs(laptop.sysfs());
            assert_eq!(m.other_fans(), Some(OtherFans::Firmware), "{model}");
            assert!(m.sensors_used().unwrap().fans.is_empty(), "{model}");
        }
        let lll = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        lll.bind_sensors_module(&G1);
        let mut m = UiModel::of_sysfs(lll.sysfs());
        assert!(matches!(m.other_fans(), Some(OtherFans::Lll(_))));
        assert_eq!((m.sensors_used(), m.sensors_load()), (None, None));
        m.gpu.power = DgpuPower::Active;
        m.gpu.temp_c = Some(47.0);
        assert_eq!(m.gpu_detail(), strings::GPU_ACTIVE_LLL());
        // That one unloaded since: while the service says that its sensors are the ones to read,
        // the metrics thread reads no others, so nothing else is said here.
        m.sensors.lll_bound = false;
        m.sensors.lll_loaded = false;
        assert!(matches!(m.other_fans(), Some(OtherFans::Lll(_))));
        assert_eq!((m.sensors_used(), m.sensors_load()), (None, None));
    }

    /// The sensors module on the 82RG, whatever is there: the app's model is the one without it.
    #[test]
    fn the_82rg_has_no_sensors_module() {
        use legion_control_core::fake::{FakeLaptop, Model};
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let without = UiModel::of_sysfs(laptop.sysfs());
            assert_eq!(without.sensors_used(), None, "{model}");
            let module = without.device.support.as_ref().unwrap().module;
            assert_eq!(without.sensors_here(), !module, "{model}");
            if !module {
                continue;
            }
            laptop.bind_sensors_module(&sensors_module::testing::G1);
            laptop.put(
                legion_control_core::paths::SENSORS_OPT_IN,
                "legion_control_sensors\n",
            );
            let with = UiModel::of_sysfs(laptop.sysfs());
            assert_eq!(with.sensors, SensorsState::default(), "{model}");
            assert_eq!(with.other_fans(), without.other_fans(), "{model}");
            assert_eq!(with.sensors_load(), None, "{model}");
            assert_eq!(with.caps, without.caps, "{model}");
        }
    }

    /// The controller tells the metrics thread which load it may read, as soon as the pages know
    /// it, and takes the word back; a driver with fans that came later is seen.
    #[test]
    fn the_metrics_thread_reads_the_load_the_pages_know() {
        use sensors_module::testing::{G1, laptop};
        let _context = main_context();
        let laptop = laptop(&G1);
        let (ctrl, _commands, _toasts) = controller();
        let mut watch = sensors_module::Watch::new(laptop.sysfs()).unwrap();
        ctrl.on_metrics(MetricsEvent::Device(metrics::device_info(laptop.sysfs())));
        assert_eq!(ctrl.0.fan_views.sensors_load(), None);
        let state = watch.look(laptop.sysfs(), Instant::now()).unwrap();
        ctrl.on_metrics(MetricsEvent::Sensors(state.clone()));
        let load = sensors_module::instance(laptop.sysfs());
        assert!(load.is_some());
        assert_eq!(ctrl.0.fan_views.sensors_load(), load);
        assert!(!ctrl.with_model(|m| m.device.wmi_other_fans));
        ctrl.on_metrics(MetricsEvent::Sensors(SensorsState {
            mainline_fans: true,
            ..state
        }));
        assert!(ctrl.with_model(|m| m.device.wmi_other_fans));
        ctrl.on_metrics(MetricsEvent::Sensors(SensorsState::default()));
        assert_eq!(ctrl.0.fan_views.sensors_load(), None);
    }

    /// What was read of one load of the sensors module, and why it was not loaded, do not stay for
    /// the next state; a look that found the same load keeps the readings.
    #[test]
    fn a_new_state_of_the_sensors_module_takes_the_old_readings_along() {
        use sensors_module::testing::{G1, laptop};
        let laptop = laptop(&G1);
        let state = || {
            let mut watch = sensors_module::Watch::new(laptop.sysfs()).unwrap();
            watch.look(laptop.sysfs(), Instant::now()).unwrap()
        };
        let mut m = UiModel::of_sysfs(laptop.sysfs());
        let read = |m: &mut UiModel| {
            m.firmware_fans = Some(vec![FirmwareFan {
                number: 1,
                rpm: Some(2200),
                max: None,
            }]);
            m.ec_cpu_temp = Some(52.0);
        };
        read(&mut m);
        m.apply_sensors(state());
        assert!(m.firmware_fans.is_some() && m.ec_cpu_temp.is_some());
        // Loaded again, then unloaded: nothing of the load before.
        laptop.bind_sensors_module(&G1);
        m.apply_sensors(state());
        assert_eq!((m.firmware_fans.clone(), m.ec_cpu_temp), (None, None));
        read(&mut m);
        laptop.unload_sensors_module();
        m.sensors_not_loaded = Some(NotLoaded::KeyPending);
        m.apply_sensors(state());
        assert_eq!((m.firmware_fans.clone(), m.ec_cpu_temp), (None, None));
        assert_eq!(m.sensors_not_loaded, None, "looked up again");
    }

    /// Why the sensors module is not loaded is looked up only while the app says it: turned on and
    /// not there, on a Linux it is for, without LenovoLegionLinux; once, and again when asked to
    /// or after something of the module changed.
    #[test]
    fn why_the_sensors_module_is_missing_is_looked_up_when_it_is_said() {
        use legion_control_core::{fake::FakeLaptop, paths};
        use sensors_module::testing::MODEL;
        let _context = main_context();
        let laptop = FakeLaptop::new(MODEL);
        let kernel = laptop.sysfs().kernel_release().unwrap();
        let state = || {
            let mut watch = sensors_module::Watch::new(laptop.sysfs()).unwrap();
            watch.look(laptop.sysfs(), Instant::now()).unwrap()
        };
        let (ctrl, _commands, _toasts) = controller();
        // The answer comes from another thread, through the main loop.
        let ask = |again: bool| {
            ctrl.ask_why_sensors_are_missing_on(again, laptop.sysfs().clone());
            while ctrl.0.asking_why.get() {
                glib::MainContext::default().iteration(true);
            }
            ctrl.with_model(|m| m.sensors_not_loaded.clone())
        };
        ctrl.on_metrics(MetricsEvent::Device(metrics::device_info(laptop.sysfs())));
        ctrl.on_metrics(MetricsEvent::Sensors(state()));
        assert_eq!(ask(true), None, "not turned on");
        laptop.put(paths::SENSORS_OPT_IN, "legion_control_sensors\n");
        ctrl.on_metrics(MetricsEvent::Sensors(state()));
        assert_eq!(ask(false), Some(NotLoaded::NotInstalled));
        // Built since: only a page opened again looks again.
        laptop.put(
            &format!("/lib/modules/{kernel}/modules.dep"),
            "updates/dkms/legion_control_sensors.ko.zst:\n",
        );
        assert_eq!(ask(false), Some(NotLoaded::NotInstalled));
        assert_eq!(ask(true), Some(NotLoaded::Installed));
        // Something else is said: nothing is looked up.
        laptop.bind_lll();
        ctrl.on_metrics(MetricsEvent::Sensors(state()));
        assert_eq!(ask(true), None);
        laptop.unload_lll();
        ctrl.on_metrics(MetricsEvent::Sensors(state()));
        assert_eq!(ask(false), Some(NotLoaded::Installed));
        laptop.put(paths::KERNEL_RELEASE, "6.17.0-5-generic\n");
        ctrl.on_metrics(MetricsEvent::Device(metrics::device_info(laptop.sysfs())));
        ctrl.on_metrics(MetricsEvent::Sensors(state()));
        assert_eq!(ask(true), None);
    }

    /// `lenovo-wmi-other` shows its fans only after the app started: the firmware test that the
    /// experimental fans turned on earlier need is asked for then.
    #[test]
    fn a_driver_that_comes_later_starts_the_test_for_the_experimental_fans() {
        use firmware_fans::testing;
        let _context = main_context();
        let laptop = testing::laptop();
        let (ctrl, mut commands, _toasts) = controller();
        let mut asked = || {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|c| *c == Command::RunFirmwareTest)
                .count()
        };
        let device = DeviceInfo {
            wmi_other_fans: false,
            ..metrics::device_info(laptop.sysfs())
        };
        let opt_in = FansOptIn {
            machine_type: device.machine_type.clone().unwrap(),
            bios: device.bios.clone().unwrap(),
            keys: Default::default(),
        };
        ctrl.on_metrics(MetricsEvent::Device(device));
        ctrl.on_metrics(MetricsEvent::Sensors(SensorsState::default()));
        ctrl.on_fans_opt_ins(vec![opt_in]);
        ctrl.on_event(connected());
        assert_eq!(asked(), 0, "no fan of that driver yet");
        ctrl.on_metrics(MetricsEvent::Sensors(SensorsState {
            mainline_fans: true,
            ..SensorsState::default()
        }));
        assert_eq!(asked(), 1);
    }

    /// The switch turns them on and off; the choice is asked for a firmware test at the start
    /// (once the service runs), only for this BIOS, and the metrics thread is told which fans it
    /// may read.
    #[test]
    fn experimental_fans_are_turned_on_and_tested_at_the_start() {
        use firmware_fans::testing;
        let _context = main_context();
        let laptop = testing::laptop();
        let recognised = Arc::new(testing::recognised(&laptop));
        let asked = |commands: &mut UnboundedReceiver<Command>| {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|c| *c == Command::RunFirmwareTest)
                .count()
        };
        let two = FanSet::NONE.with(1).with(2);

        // Turned on in an earlier session, for this BIOS.
        let (ctrl, mut commands, _toasts) = controller();
        ctrl.on_metrics(MetricsEvent::Device(metrics::device_info(laptop.sysfs())));
        let choice = {
            let mut m = g2_model(&laptop, Some((*recognised).clone()));
            m.device = ctrl.with_model(|c| c.device.clone());
            turned_on(&m)
        };
        ctrl.on_fans_opt_ins(vec![choice.clone()]);
        assert_eq!(asked(&mut commands), 0, "not without the service");
        ctrl.on_event(connected());
        assert_eq!(asked(&mut commands), 1, "asked at the start");
        assert_eq!(
            ctrl.0.fan_views.experimental(),
            FanSet::NONE,
            "not before the answer"
        );
        ctrl.on_event(DaemonEvent::FirmwareTest(Ok(recognised.clone())));
        assert_eq!(
            ctrl.with_model(UiModel::experimental_fans),
            ExperimentalFans::On(two)
        );
        assert_eq!(ctrl.0.fan_views.experimental(), two);
        ctrl.on_event(connected());
        assert_eq!(asked(&mut commands), 0, "once");
        // Off with the switch, and on again.
        ctrl.set_experimental_fans(false);
        assert_eq!(ctrl.with_model(|m| m.fans_opt_in().cloned()), None);
        assert_eq!(ctrl.0.fan_views.experimental(), FanSet::NONE);
        ctrl.set_experimental_fans(true);
        assert_eq!(
            ctrl.with_model(|m| m.fans_opt_in().cloned()),
            Some(choice.clone())
        );
        assert_eq!(ctrl.0.fan_views.experimental(), two);
        // The service gone: the result stays, so do the fans.
        ctrl.on_event(DaemonEvent::Disconnected("stopped".into()));
        assert_eq!(ctrl.0.fan_views.experimental(), two);

        // A test that does not recognise them: the switch turns nothing on.
        let (ctrl, mut commands, _toasts) = controller();
        ctrl.on_metrics(MetricsEvent::Device(metrics::device_info(laptop.sysfs())));
        ctrl.on_event(connected());
        ctrl.on_fans_opt_ins(Vec::new());
        assert_eq!(asked(&mut commands), 0, "no choice: not asked");
        ctrl.send(Command::RunFirmwareTest);
        ctrl.on_event(DaemonEvent::FirmwareTest(Ok(Arc::new(testing::as_is(
            &laptop,
        )))));
        ctrl.set_experimental_fans(true);
        assert_eq!(ctrl.with_model(|m| m.fans_opt_in().cloned()), None);
        assert_eq!(ctrl.0.fan_views.experimental(), FanSet::NONE);

        // Turned on for another BIOS: not asked at the start, off, and the dialog says why.
        let (ctrl, mut commands, _toasts) = controller();
        ctrl.on_metrics(MetricsEvent::Device(metrics::device_info(laptop.sysfs())));
        ctrl.on_fans_opt_ins(vec![FansOptIn {
            bios: "Q7CN94WW".into(),
            ..choice
        }]);
        ctrl.on_event(connected());
        assert_eq!(asked(&mut commands), 0);
        assert!(ctrl.with_model(UiModel::experimental_fans_reset));
        assert_eq!(ctrl.0.fan_views.experimental(), FanSet::NONE);
    }

    /// "Test my laptop": the service is asked once per session, only while it runs, and the dialog
    /// learns how it went: an answer, a service without the method, a failure, or no service.
    #[test]
    fn the_firmware_test_is_asked_for_once() {
        let _context = main_context();
        let (ctrl, mut commands, toasts) = controller();
        let run = || ctrl.with_model(|m| m.firmware_test.clone());
        let asked = |commands: &mut UnboundedReceiver<Command>| {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|c| *c == Command::RunFirmwareTest)
                .count()
        };

        // No service yet: nothing is asked.
        ctrl.send(Command::RunFirmwareTest);
        assert_eq!(asked(&mut commands), 0);
        assert_eq!(run(), FirmwareTestRun::NotRun);

        // A service without the method: it is older. A newer one may have it.
        ctrl.on_event(connected());
        ctrl.send(Command::RunFirmwareTest);
        assert_eq!(asked(&mut commands), 1);
        assert_eq!(run(), FirmwareTestRun::Running);
        ctrl.send(Command::RunFirmwareTest);
        assert_eq!(asked(&mut commands), 0, "asked once while it runs");
        ctrl.on_event(DaemonEvent::FirmwareTest(Err(TestFailure::TooOld)));
        assert_eq!(run(), FirmwareTestRun::ServiceTooOld);
        ctrl.on_event(connected());
        assert_eq!(run(), FirmwareTestRun::NotRun);

        // A failure can be tried again.
        ctrl.send(Command::RunFirmwareTest);
        ctrl.on_event(DaemonEvent::FirmwareTest(Err(TestFailure::Failed(
            "bad firmware test".into(),
        ))));
        assert_eq!(run(), FirmwareTestRun::Failed("bad firmware test".into()));
        ctrl.send(Command::RunFirmwareTest);
        assert_eq!(asked(&mut commands), 2);
        assert_eq!(run(), FirmwareTestRun::Running);

        // The service stops while it runs: no answer comes, and a late failure changes nothing.
        ctrl.on_event(DaemonEvent::Disconnected("service stopped".into()));
        assert_eq!(run(), FirmwareTestRun::NotRun);
        ctrl.on_event(DaemonEvent::FirmwareTest(Err(TestFailure::Failed(
            "no reply".into(),
        ))));
        assert_eq!(run(), FirmwareTestRun::NotRun);
        ctrl.send(Command::RunFirmwareTest);
        assert_eq!(asked(&mut commands), 0, "not without the service");

        // The worker without a connection: like no service.
        ctrl.on_event(connected());
        ctrl.send(Command::RunFirmwareTest);
        ctrl.on_event(DaemonEvent::FirmwareTest(Err(TestFailure::Unreachable)));
        assert_eq!(run(), FirmwareTestRun::NotRun);

        // The answer stays for the session, also while the service is away.
        ctrl.send(Command::RunFirmwareTest);
        let test = Arc::new(FirmwareTest {
            engine: 1,
            ..FirmwareTest::default()
        });
        ctrl.on_event(DaemonEvent::FirmwareTest(Ok(test.clone())));
        assert_eq!(run(), FirmwareTestRun::Done(test.clone()));
        ctrl.send(Command::RunFirmwareTest);
        assert_eq!(asked(&mut commands), 2, "never again once answered");
        ctrl.on_event(DaemonEvent::Disconnected("service stopped".into()));
        ctrl.on_event(connected());
        assert_eq!(run(), FirmwareTestRun::Done(test));
        // It is no change of a setting: no message.
        assert!(
            toasts
                .borrow()
                .iter()
                .all(|t| t.tone == ToastTone::Positive)
        );
    }

    /// The CPU package power is a reading, which StateChanged does not announce: the app asks the
    /// service for its state again, but only while the Dashboard can be seen, the service runs and
    /// reports it, and at most every 2 s.
    #[test]
    fn the_cpu_power_is_asked_for_only_while_the_dashboard_shows_it() {
        let _context = main_context();
        let (ctrl, mut commands, _) = controller();
        let sample = || MetricsEvent::Sample(Box::default());
        let asked = |commands: &mut UnboundedReceiver<Command>| {
            let mut asked = 0;
            while let Ok(command) = commands.try_recv() {
                assert_eq!(command, Command::ReadState);
                asked += 1;
            }
            asked
        };
        let with_power = |watts| DaemonEvent::Connected {
            caps: Box::new(Capabilities {
                cpu_power: true,
                ..Capabilities::default()
            }),
            state: Box::new(State {
                cpu_power_watts: watts,
                ..State::default()
            }),
            version: None,
        };
        // The Dashboard is not on screen, or the service does not report it.
        ctrl.on_event(with_power(None));
        ctrl.on_metrics(sample());
        assert_eq!(asked(&mut commands), 0);
        ctrl.on_event(connected());
        ctrl.show_details(true);
        ctrl.on_metrics(sample());
        assert_eq!(asked(&mut commands), 0);
        // Both: once now, not again within 2 s.
        ctrl.on_event(with_power(None));
        ctrl.on_metrics(sample());
        assert_eq!(asked(&mut commands), 1);
        ctrl.on_metrics(sample());
        assert_eq!(asked(&mut commands), 0);
        ctrl.0
            .cpu_power_asked
            .set(Instant::now().checked_sub(CPU_POWER_EVERY));
        ctrl.on_metrics(sample());
        assert_eq!(asked(&mut commands), 1);
        // The answer: on the tile and in the panel.
        ctrl.on_event(DaemonEvent::State(Box::new(State {
            cpu_power_watts: Some(38),
            ..State::default()
        })));
        assert_eq!(ctrl.with_model(UiModel::cpu_power_watts), Some(38));
        assert!(ctrl.with_model(|m| m.pending.is_empty()), "not a setter");
        // Out of sight, or without the service: not asked.
        ctrl.0.cpu_power_asked.set(None);
        ctrl.show_details(false);
        ctrl.on_metrics(sample());
        assert_eq!(asked(&mut commands), 0);
        ctrl.show_details(true);
        ctrl.on_event(DaemonEvent::Disconnected("service stopped".into()));
        ctrl.on_metrics(sample());
        assert_eq!(asked(&mut commands), 0);
        // A service that does not report it: nothing to show, whatever its state says.
        let mut m = UiModel::empty(false);
        m.apply_state(&State {
            cpu_power_watts: Some(38),
            ..State::default()
        });
        assert_eq!(m.cpu_power_watts(), None);
        m.caps.cpu_power = true;
        assert_eq!(m.cpu_power_watts(), Some(38));
        // While the service does not run, the app's own reading has none.
        use legion_control_core::fake::FakeLaptop;
        let m = UiModel::of_sysfs(FakeLaptop::new("82rg").sysfs());
        assert_eq!(
            (m.caps.cpu_power, m.settings.cpu_power_watts),
            (false, None)
        );
    }

    /// GNOME's “Preserve Battery Health” sets Conservation again at UPower's next start, which the
    /// service takes as the choice: Normal and Rapid charge picked in the app would not last.
    #[test]
    fn gnomes_battery_health_takes_back_normal_and_rapid_charge() {
        use BatteryMode::{Conservation, Normal, Rapid};
        let limit = |supported, enabled| {
            Some(ChargeLimit {
                supported,
                enabled,
                strategy: None,
            })
        };
        let mut m = UiModel::empty(false);
        m.caps.battery_modes = BatteryMode::ALL.to_vec();
        m.charge_limit = limit(true, true);
        assert_eq!(m.charge_limit_takes_back(Some(Normal)), Some(Normal));
        assert_eq!(m.charge_limit_takes_back(Some(Rapid)), Some(Rapid));
        assert_eq!(m.charge_limit_takes_back(Some(Conservation)), None);
        assert_eq!(m.charge_limit_takes_back(None), None);
        // Off, not this battery's, unknown, or no charging modes in the app.
        for (charge_limit, modes) in [
            (limit(true, false), BatteryMode::ALL.to_vec()),
            (limit(false, true), BatteryMode::ALL.to_vec()),
            (None, BatteryMode::ALL.to_vec()),
            (limit(true, true), Vec::new()),
        ] {
            m.charge_limit = charge_limit.clone();
            m.caps.battery_modes = modes.clone();
            assert_eq!(
                m.charge_limit_takes_back(Some(Normal)),
                None,
                "{charge_limit:?}, {modes:?}"
            );
        }
    }

    /// Only the user's click turns it off, through UPower (the desktop's worker); then the mode
    /// shown is set again, as UPower writes one of its own. A failure says so and sets nothing. Part of
    /// [`controller_flows`]: a setter schedules a GLib timeout. It takes no [`main_context`] of its
    /// own: `controller_flows` holds it while it runs this, and the lock cannot be taken twice.
    fn gnomes_battery_health_is_turned_off_only_when_asked() {
        let (handle, mut commands) = daemon::channel();
        let (requests_tx, requests) = std::sync::mpsc::channel();
        let views = FanViews::default();
        let ctrl = Controller::new(
            UiModel::empty(false),
            None,
            Some(handle),
            Some(requests_tx),
            None,
            Arc::default(),
            views,
        );
        let toasts = Rc::new(RefCell::new(Vec::new()));
        let sink = toasts.clone();
        ctrl.set_toast_sink(move |t| sink.borrow_mut().push(t));
        ctrl.on_event(connected());
        let seen = |enabled| {
            DesktopEvent::Seen(desktop::Seen {
                refresh: AdaptiveRefresh::default(),
                sync: ProfileSync::InSync,
                charge_limit: Some(ChargeLimit {
                    supported: true,
                    enabled,
                    strategy: Some(128),
                }),
            })
        };
        ctrl.on_desktop(seen(true));
        assert!(requests.try_recv().is_err(), "looking changes nothing");
        assert!(commands.try_recv().is_err());

        ctrl.turn_off_charge_limit(BatteryMode::Rapid);
        assert_eq!(requests.try_recv(), Ok(desktop::Request::ChargeLimitOff));
        assert_eq!(
            ctrl.with_model(|m| m.charge_limit_pending),
            Some(BatteryMode::Rapid)
        );
        // A second click while it runs asks nothing more.
        ctrl.turn_off_charge_limit(BatteryMode::Rapid);
        assert!(requests.try_recv().is_err());
        ctrl.on_desktop(seen(false));
        ctrl.on_desktop(DesktopEvent::ChargeLimitOff(Ok(())));
        assert_eq!(
            commands.try_recv().ok(),
            Some(Command::SetBatteryMode(BatteryMode::Rapid))
        );
        assert_eq!(ctrl.with_model(|m| m.charge_limit_pending), None);
        assert!(toasts.borrow().is_empty());

        // Refused (polkit, an older UPower): told, and the mode is not set again.
        ctrl.on_desktop(seen(true));
        ctrl.turn_off_charge_limit(BatteryMode::Normal);
        assert_eq!(requests.try_recv(), Ok(desktop::Request::ChargeLimitOff));
        ctrl.on_desktop(seen(true));
        ctrl.on_desktop(DesktopEvent::ChargeLimitOff(Err(Failure::NotAuthorized)));
        assert!(commands.try_recv().is_err());
        let toast = toasts.borrow_mut().pop().expect("error toast");
        assert_eq!(toast.title, "Couldn’t turn off “Preserve Battery Health”");
        assert_eq!(ctrl.with_model(|m| m.charge_limit_pending), None);

        // The service stopped before UPower answered: the mode can't be set again, and that is said.
        ctrl.turn_off_charge_limit(BatteryMode::Rapid);
        assert_eq!(requests.try_recv(), Ok(desktop::Request::ChargeLimitOff));
        ctrl.on_event(DaemonEvent::Disconnected("stopped".into()));
        ctrl.on_desktop(seen(false));
        ctrl.on_desktop(DesktopEvent::ChargeLimitOff(Ok(())));
        assert!(commands.try_recv().is_err());
        let toast = toasts.borrow_mut().pop().expect("error toast");
        assert_eq!(
            (toast.tone, toast.title.as_str()),
            (ToastTone::Negative, "Couldn’t change charging mode")
        );
        assert_eq!(
            toast.detail.as_deref(),
            Some("The system service is not available")
        );
        // The desktop's worker is gone: the click says so instead of doing nothing.
        ctrl.on_event(connected());
        ctrl.on_desktop(seen(true));
        drop(requests);
        ctrl.turn_off_charge_limit(BatteryMode::Normal);
        let toast = toasts.borrow_mut().pop().expect("error toast");
        assert_eq!(toast.title, "Couldn’t turn off “Preserve Battery Health”");
        assert_eq!(ctrl.with_model(|m| m.charge_limit_pending), None);

        // The demo plays it.
        let demo = Controller::demo(false);
        assert_eq!(
            demo.with_model(|m| m.charge_limit.as_ref().map(|l| l.enabled)),
            Some(false)
        );
        demo.update_demo(|m| m.charge_limit.as_mut().unwrap().enabled = true);
        demo.turn_off_charge_limit(BatteryMode::Normal);
        assert_eq!(
            demo.with_model(|m| m.charge_limit.as_ref().map(|l| l.enabled)),
            Some(false)
        );
    }
}
