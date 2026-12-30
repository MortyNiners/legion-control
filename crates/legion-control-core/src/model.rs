//! Data model shared by daemon and GUI. Serialized as JSON over D-Bus.

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

// Version tolerance: the GUI (user package) and the daemon (system package) can be updated
// separately. Unknown fields are ignored by serde already; missing fields fall back to defaults
// (`#[serde(default)]`), and enum values one side does not know are dropped instead of failing
// the whole message (`lenient_*`).

/// `Option<T>` that becomes `None` when the value is of an unknown variant/shape.
fn lenient_opt<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    d: D,
) -> Result<Option<T>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// `Vec<T>` that skips elements it cannot understand.
fn lenient_vec<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    let v = Option::<Vec<serde_json::Value>>::deserialize(d)?.unwrap_or_default();
    Ok(v.into_iter()
        .filter_map(|x| serde_json::from_value(x).ok())
        .collect())
}

/// `Vec<T>` that skips elements it cannot understand, and is empty when it is not a list.
fn lenient_list<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|x| serde_json::from_value(x).ok())
            .collect(),
        _ => Vec::new(),
    })
}

/// A value that becomes its default when it is of another type.
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

/// A count: a larger number saturates, anything but a number is 0.
fn lenient_u32<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::Number(n) => match (n.as_u64(), n.as_f64()) {
            (Some(n), _) => u32::try_from(n).unwrap_or(u32::MAX),
            (None, Some(f)) if f >= 0.0 => {
                if f >= f64::from(u32::MAX) {
                    u32::MAX
                } else {
                    f as u32
                }
            }
            _ => 0,
        },
        _ => 0,
    })
}

/// Firmware thermal / performance mode. The kernel's name for each depends on the driver
/// ([`crate::profiles`]); the firmware's Extreme mode is deliberately not one of them.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum ThermalMode {
    Quiet,
    Balanced,
    Performance,
    Custom,
}

impl ThermalMode {
    pub const ALL: [ThermalMode; 4] =
        [Self::Quiet, Self::Balanced, Self::Performance, Self::Custom];

    /// The generic `platform_profile` name, also the `value` of an [`Unavailable`] entry. What the
    /// kernel of this machine calls the mode is [`crate::profiles::Profiles::name`].
    pub fn as_profile(self) -> &'static str {
        match self {
            Self::Quiet => "low-power",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::Custom => "custom",
        }
    }

    /// The generic meaning of a `platform_profile` name. With Lenovo's GameZone driver the
    /// names mean other things: [`crate::profiles::Profiles::meaning`].
    pub fn from_profile(s: &str) -> Option<Self> {
        match s.trim() {
            "low-power" | "quiet" => Some(Self::Quiet),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    /// The JSON name, also the argument of the D-Bus setters.
    pub fn code(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::Custom => "custom",
        }
    }
}

/// What the laptop runs on ([`crate::read::Sysfs::power_source`]). Any charger counts as plugged in.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum PowerSource {
    PluggedIn,
    Battery,
}

impl PowerSource {
    pub const ALL: [PowerSource; 2] = [Self::PluggedIn, Self::Battery];

    /// The modes that can be chosen for it: all but Custom on battery, where the firmware does not
    /// run it.
    pub fn allows(self, mode: ThermalMode) -> bool {
        self == Self::PluggedIn || mode != ThermalMode::Custom
    }
}

/// The thermal mode the daemon switches to when the charger is connected or removed
/// Off by default; the modes are kept while it is off.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PowerSourceModes {
    pub enabled: bool,
    /// Custom is entered only with the full-power adapter; with any other it is Performance.
    pub plugged_in: ThermalMode,
    /// Never Custom.
    pub on_battery: ThermalMode,
}

impl Default for PowerSourceModes {
    fn default() -> Self {
        Self {
            enabled: false,
            plugged_in: ThermalMode::Performance,
            on_battery: ThermalMode::Quiet,
        }
    }
}

impl PowerSourceModes {
    pub fn mode_for(&self, source: PowerSource) -> ThermalMode {
        match source {
            PowerSource::PluggedIn => self.plugged_in,
            PowerSource::Battery => self.on_battery,
        }
    }
}

/// Battery charging behaviour. Maps to `charge_types` of the battery (BAT0 or BAT1)
/// (`Standard`, `Long_Life` = conservation, `Fast` = rapid charge).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum BatteryMode {
    Normal,
    Conservation,
    Rapid,
}

impl BatteryMode {
    pub const ALL: [BatteryMode; 3] = [Self::Normal, Self::Conservation, Self::Rapid];

    /// The JSON name, also the argument of SetBatteryMode.
    pub fn code(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Conservation => "conservation",
            Self::Rapid => "rapid",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.code() == code)
    }

    pub fn as_charge_type(self) -> &'static str {
        match self {
            Self::Normal => "Standard",
            Self::Conservation => "Long_Life",
            Self::Rapid => "Fast",
        }
    }

    pub fn from_charge_type(s: &str) -> Option<Self> {
        match s.trim() {
            "Standard" => Some(Self::Normal),
            "Long_Life" => Some(Self::Conservation),
            "Fast" => Some(Self::Rapid),
            _ => None,
        }
    }
}

/// The service set the user's charging mode back, or could not. Something had changed it while Linux
/// was not running, such as the firmware or BIOS setup: found after a start in a new boot or a sleep.
/// Or, never `restored`, the laptop did not take it with its charger connected.
/// [`State::battery_mode_restore`] reports it for the rest of that boot.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryModeRestore {
    /// The mode that was on instead of the chosen one; without `restored`, the one that is on still.
    pub found: BatteryMode,
    /// The mode the user chose.
    pub chosen: BatteryMode,
    /// The battery is in the chosen mode again. False: it did not get into it. That is tried again at
    /// the next start and, for Normal and Rapid charge, at the next change of the charger.
    pub restored: bool,
    /// When the service did it (Unix time, seconds). Tells one restore from the next.
    pub at_unix_s: u64,
}

/// Settings the user can change. Each variant is one daemon setter.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Feature {
    ThermalMode,
    BatteryMode,
    FnLock,
    UsbCharging,
    KeyboardBacklight,
    FanSensors,
    WinKeyLock,
    TouchpadLock,
    /// Firmware features.
    PanelOverdrive,
    FanFullSpeed,
    FanCurve,
    CustomLimits,
    GpuMode,
    GpuOverclock,
}

/// One tunable of the Custom thermal mode. The kebab-case names are the slider keys of
/// [`crate::profile::SliderSpec`] and the argument of SetCustomLimit.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum CustomLimit {
    /// CPU long-term power (STAPM), W.
    CpuLongTerm,
    /// CPU short-term power (slow PPT), W.
    CpuShortTerm,
    /// CPU peak power (fast PPT), W.
    CpuPeak,
    /// CPU temperature limit (Tctl), °C.
    CpuTempLimit,
    /// GPU configurable TGP, W. Through our kernel module (the 82RG) an **offset** above the GPU's
    /// base TGP. lenovo-wmi-other's `gpu_nv_ctgp` is not the same thing: there it can be the
    /// absolute TGP (as on the 82WM), so what it means depends on the firmware; nothing reads it
    /// ([`Self::mainline_attribute`]).
    GpuCtgp,
    /// GPU Dynamic Boost (PPAB), W.
    GpuDynamicBoost,
    /// GPU temperature target, °C.
    GpuTempLimit,
}

impl CustomLimit {
    /// The order the daemon writes them in after entering Custom.
    pub const ALL: [CustomLimit; 7] = [
        Self::CpuLongTerm,
        Self::CpuShortTerm,
        Self::CpuPeak,
        Self::CpuTempLimit,
        Self::GpuCtgp,
        Self::GpuDynamicBoost,
        Self::GpuTempLimit,
    ];

    /// Wire / slider key, e.g. "cpu-long-term".
    pub fn key(self) -> &'static str {
        match self {
            Self::CpuLongTerm => "cpu-long-term",
            Self::CpuShortTerm => "cpu-short-term",
            Self::CpuPeak => "cpu-peak",
            Self::CpuTempLimit => "cpu-temp-limit",
            Self::GpuCtgp => "gpu-ctgp",
            Self::GpuDynamicBoost => "gpu-dynamic-boost",
            Self::GpuTempLimit => "gpu-temp-limit",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.key() == key)
    }

    /// Attribute of our kernel module (in [`crate::paths::LCW_WMI_DIR`]); `<attr>_range` holds
    /// "min max step".
    pub fn attribute(self) -> &'static str {
        match self {
            Self::CpuLongTerm => crate::paths::PPT_PL1_SPL,
            Self::CpuShortTerm => crate::paths::PPT_PL2_SPPT,
            Self::CpuPeak => crate::paths::PPT_PL3_FPPT,
            Self::CpuTempLimit => crate::paths::CPU_TEMP,
            Self::GpuCtgp => crate::paths::GPU_CTGP,
            Self::GpuDynamicBoost => crate::paths::GPU_PPAB,
            Self::GpuTempLimit => crate::paths::GPU_TEMP_LIMIT,
        }
    }

    /// Its setting of lenovo-wmi-other ([`crate::paths::FIRMWARE_ATTRIBUTES_CLASS`]), which uses
    /// our module's names for the CPU limits. Only the four CPU limits: what the GPU's settings
    /// mean there nobody confirmed (its cTGP can be absolute where our module's is an offset,
    /// [`Self::GpuCtgp`]), and no GPU temperature can be watched without waking the GPU.
    pub fn mainline_attribute(self) -> Option<&'static str> {
        match self {
            Self::CpuLongTerm | Self::CpuShortTerm | Self::CpuPeak | Self::CpuTempLimit => {
                Some(self.attribute())
            }
            Self::GpuCtgp | Self::GpuDynamicBoost | Self::GpuTempLimit => None,
        }
    }
}

/// Range of one [`CustomLimit`] as the firmware getter reports it (the kernel enforces it).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitRange {
    pub limit: CustomLimit,
    pub min: u32,
    pub max: u32,
    pub step: u32,
    /// The firmware's own value for Custom mode, where it reports one (lenovo-wmi-other).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<u32>,
}

/// The value of one [`CustomLimit`].
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitValue {
    pub limit: CustomLimit,
    pub value: u32,
}

/// Number of points of the firmware fan curve.
pub const FAN_CURVE_POINTS: usize = 10;

/// The single firmware fan curve (FAN 6): a mode byte and one level (1..=10, an index into the
/// fan's RPM table) per temperature threshold. It cannot be read back from the firmware: the
/// daemon reports the last curve it wrote.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FanCurve {
    /// 1..=3 (firmware table selector; meaning in the EC unknown, 2 by default).
    pub mode: u8,
    pub levels: [u8; FAN_CURVE_POINTS],
}

/// What a fan curve may contain on this machine.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct FanCurveLimits {
    /// Lowest level per point: min(i + 1, DesignMaxFanSpeedNumber).
    pub min_levels: [u8; FAN_CURVE_POINTS],
    /// Highest level of any point (10).
    pub max_level: u8,
}

impl FanCurveLimits {
    /// Headroom of the Balanced preset: what the daemon sends on entering Custom when the user
    /// never chose a curve. Without any curve the EC runs its own Custom table, which stopped the
    /// fans at idle and held ~3800 rpm at 100 °C under load (measured on the 82RG).
    pub const BALANCED_HEADROOM: u8 = 1;

    /// A preset curve: the firmware minimum plus `headroom` levels, non-decreasing and below the
    /// top level. Levels index the fan's RPM table (measured on 82RG: level 4 = 2200 rpm,
    /// level 6 = 3400/3500 rpm).
    pub fn preset(&self, headroom: u8) -> [u8; FAN_CURVE_POINTS] {
        let cap = self.max_level.saturating_sub(1).max(1);
        let mut prev = 0;
        self.min_levels.map(|min| {
            let min = min.max(1);
            let level = (min.saturating_add(headroom)).min(cap).max(min).max(prev);
            prev = level;
            level
        })
    }

    /// The curve entering Custom sends when none is stored: the Balanced preset, mode 2.
    pub fn default_curve(&self) -> FanCurve {
        FanCurve {
            mode: 2,
            levels: self.preset(Self::BALANCED_HEADROOM),
        }
    }
}

/// GPU working mode. `Dgpu` is the MUX (display on the NVIDIA GPU); `IgpuOnly` keeps the NVIDIA
/// driver from loading at start-up, so the dGPU stays powered off. Both apply at
/// the next boot. `Auto` (Hybrid-Auto) is Hybrid plus a lock service: on battery no
/// new program can open the NVIDIA GPU, so it sleeps; plugged in it is exactly Hybrid. Between
/// `Hybrid` and `Auto` a change applies at once. A service without
/// [`Capabilities::gpu_auto_lock`] means something else by `auto` (the firmware ejecting the GPU
/// while the desktop runs): never send it there.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum GpuMode {
    Hybrid,
    IgpuOnly,
    Auto,
    Dgpu,
}

impl GpuMode {
    /// In display order.
    pub const ALL: [GpuMode; 4] = [Self::Hybrid, Self::Auto, Self::IgpuOnly, Self::Dgpu];

    /// Changing to or from `Dgpu` takes effect only after a reboot.
    pub fn is_mux(self) -> bool {
        self == Self::Dgpu
    }
}

/// The GPU modes the start-up helper (`legion-control-gpu-boot.service`) applies: what the user
/// asked for the next start-ups, and what it applied to the running one.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum GpuBootMode {
    #[default]
    Hybrid,
    IgpuOnly,
}

impl GpuBootMode {
    pub fn gpu_mode(self) -> GpuMode {
        match self {
            Self::Hybrid => GpuMode::Hybrid,
            Self::IgpuOnly => GpuMode::IgpuOnly,
        }
    }
}

/// Why the start-up helper left a boot in Hybrid. The kebab-case name ([`Self::code`]) is also
/// the [`Unavailable::code`] the daemon gives `igpu-only` after a boot it was not applied to
/// (except `NotRequested`; after `DisplayOnDgpu` it can still be chosen), and, where the GPU modes
/// go without the MUX (`support::GpuControl::WithoutMux`), the one it gives all GPU modes in a boot
/// whose display keeps them off.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum GpuBootReason {
    /// Hybrid was asked for.
    NotRequested,
    /// The NVIDIA GPU is the boot display: the MUX is on dGPU only (also when it was switched in
    /// the firmware setup or from another system), or a monitor wired to that GPU was used.
    DisplayOnDgpu,
    /// The NVIDIA GPU does not say it is not the boot display (not a VGA-class function, or no
    /// readable `boot_vga` of `0`), so the MUX position is unknown.
    DisplayUnconfirmed,
    /// `nvidia` or `nouveau` was already loaded (from the initramfs) when the helper ran.
    DriverAlreadyLoaded,
    /// No NVIDIA display controller at the dGPU's address.
    NoNvidiaGpu,
    /// No AMD or Intel display controller is the boot display.
    NoBootIgpu,
    /// Not a machine type of the support list with its tested GPU.
    UnknownModel,
    /// The files in /run could not be written.
    WriteFailed,
}

impl GpuBootReason {
    pub const ALL: [GpuBootReason; 8] = [
        Self::NotRequested,
        Self::DisplayOnDgpu,
        Self::DisplayUnconfirmed,
        Self::DriverAlreadyLoaded,
        Self::NoNvidiaGpu,
        Self::NoBootIgpu,
        Self::UnknownModel,
        Self::WriteFailed,
    ];

    /// The JSON name.
    pub fn code(self) -> &'static str {
        match self {
            Self::NotRequested => "not-requested",
            Self::DisplayOnDgpu => "display-on-dgpu",
            Self::DisplayUnconfirmed => "display-unconfirmed",
            Self::DriverAlreadyLoaded => "driver-already-loaded",
            Self::NoNvidiaGpu => "no-nvidia-gpu",
            Self::NoBootIgpu => "no-boot-igpu",
            Self::UnknownModel => "unknown-model",
            Self::WriteFailed => "write-failed",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.code() == code)
    }
}

/// The start-up helper's decision for the running boot ([`crate::paths::GPU_BOOT_STATUS`]):
/// `{"version":1,"requested":"hybrid"|"igpu-only","applied":"hybrid"|"igpu-only",
/// "reason":null|"not-requested"|...}`. Strict on purpose: a file that does not parse is not one
/// of ours.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuBootStatus {
    pub version: u32,
    pub requested: GpuBootMode,
    pub applied: GpuBootMode,
    /// `None` when iGPU only was applied.
    pub reason: Option<GpuBootReason>,
}

impl GpuBootStatus {
    pub const VERSION: u32 = 1;
}

/// What the lock service of Hybrid-Auto (`legion-control-gpu-auto.service`) is doing.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum GpuAutoState {
    /// Power is connected (or its state is unknown): no lock, exactly Hybrid.
    PluggedIn,
    /// On battery, not locked yet: the first seconds after unplugging, the login screen, or a
    /// desktop that has not started the NVIDIA GPU's outputs yet.
    Waiting,
    /// Locked a moment ago (or just resumed): too early to tell whether the GPU sleeps. The driver
    /// itself wakes it for a while on every cable change.
    Settling,
    /// Locked, and the GPU is powered off. Short wakes do not change this.
    Asleep,
    /// Locked, but something that had the GPU open before keeps it awake
    /// ([`GpuAutoStatus::reason`], [`GpuAutoStatus::holders`]).
    InUse,
    /// The lock does not work ([`GpuAutoStatus::reason`]): nothing is locked, plain Hybrid.
    Failed,
}

impl GpuAutoState {
    pub const ALL: [GpuAutoState; 6] = [
        Self::PluggedIn,
        Self::Waiting,
        Self::Settling,
        Self::Asleep,
        Self::InUse,
        Self::Failed,
    ];

    /// New programs cannot open the NVIDIA GPU right now.
    pub fn is_locked(self) -> bool {
        matches!(self, Self::Settling | Self::Asleep | Self::InUse)
    }

    /// The JSON name.
    pub fn code(self) -> &'static str {
        match self {
            Self::PluggedIn => "plugged-in",
            Self::Waiting => "waiting",
            Self::Settling => "settling",
            Self::Asleep => "asleep",
            Self::InUse => "in-use",
            Self::Failed => "failed",
        }
    }
}

/// Why the GPU stays awake ([`GpuAutoState::InUse`]) or the lock does not work
/// ([`GpuAutoState::Failed`]).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum GpuAutoReason {
    /// In use: a screen is connected to an output of the NVIDIA GPU.
    ExternalScreen,
    /// In use: runtime power management is switched off (`power/control` is `on`), so the GPU
    /// cannot sleep.
    SleepDisabled,
    /// In use: no screen, and no program that could be closed.
    Unknown,
    /// Failed: no driver is bound to the NVIDIA GPU.
    NoDriver,
    /// Failed: the driver has no device files the lock could cover.
    NoDeviceNumbers,
    /// Failed: the kernel refused the device filter.
    FilterRefused,
    /// Failed: the filter was in place, but a device file of the GPU could still be opened.
    NotRefused,
    /// Failed: a device file was refused before the lock was on, so the lock could not be checked.
    Unverifiable,
    /// Failed: the desktop may run on the NVIDIA GPU although the MUX is on Hybrid. No GPU reports
    /// the built-in screen, and the laptop started on a monitor wired to this one (or both report
    /// it). Nothing was tried; a restart without that monitor helps.
    DisplayOnDgpu,
}

impl GpuAutoReason {
    pub const ALL: [GpuAutoReason; 9] = [
        Self::ExternalScreen,
        Self::SleepDisabled,
        Self::Unknown,
        Self::NoDriver,
        Self::NoDeviceNumbers,
        Self::FilterRefused,
        Self::NotRefused,
        Self::Unverifiable,
        Self::DisplayOnDgpu,
    ];

    /// The JSON name.
    pub fn code(self) -> &'static str {
        match self {
            Self::ExternalScreen => "external-screen",
            Self::SleepDisabled => "sleep-disabled",
            Self::Unknown => "unknown",
            Self::NoDriver => "no-driver",
            Self::NoDeviceNumbers => "no-device-numbers",
            Self::FilterRefused => "filter-refused",
            Self::NotRefused => "not-refused",
            Self::Unverifiable => "unverifiable",
            Self::DisplayOnDgpu => "display-on-dgpu",
        }
    }
}

/// A process that has the NVIDIA GPU open while it is locked: it had it before, and keeps it until
/// it exits.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GpuAutoHolder {
    pub pid: u32,
    /// The kernel's process name (at most 15 characters).
    pub name: String,
    /// Part of the desktop or of the driver (compositor, Xwayland, sound server, nvidia-powerd):
    /// never to be offered for closing.
    #[serde(default)]
    pub desktop: bool,
}

/// The status file of Hybrid-Auto's lock service ([`crate::paths::GPU_AUTO_STATUS`]). It exists
/// only while the service runs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GpuAutoStatus {
    pub version: u32,
    pub state: GpuAutoState,
    /// Always set when `state` is [`GpuAutoState::Failed`]; for [`GpuAutoState::InUse`] `None`
    /// means the programs in `holders` that are not `desktop`.
    #[serde(default, deserialize_with = "lenient_opt")]
    pub reason: Option<GpuAutoReason>,
    /// While locked: who has the GPU open, the likeliest real users first.
    #[serde(default, deserialize_with = "lenient_vec")]
    pub holders: Vec<GpuAutoHolder>,
    /// How long the GPU has been awake since the lock engaged, in milliseconds (0 while unlocked).
    #[serde(default)]
    pub awake_ms: u64,
}

impl GpuAutoStatus {
    pub const VERSION: u32 = 1;
}

/// GPU clock offsets requested by the user (applied through the NVIDIA driver, volatile).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GpuOverclock {
    pub enabled: bool,
    pub core_mhz: u32,
    pub memory_mhz: u32,
}

/// Ranges of the GPU clock offsets (firmware OC table).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuOcLimits {
    pub core_max_mhz: u32,
    pub core_preset_mhz: u32,
    pub memory_max_mhz: u32,
    pub memory_preset_mhz: u32,
}

/// Raised by the daemon's temperature watchdog: the fans were forced to full speed because an
/// EC temperature stayed at or above the trip point while a custom curve or custom limits were
/// active, or (`action`) Custom mode through lenovo-wmi-other was left for Balanced because the
/// CPU stayed too hot. Cleared once the sensors are below the release point.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ThermalWarning {
    /// "cpu" | "gpu" | "unknown" (no CPU reading)
    pub sensor: String,
    /// Highest reading seen while tripped.
    pub celsius: f64,
    /// Unix time (seconds) when it tripped.
    pub since_unix_s: u64,
    /// What the watchdog did.
    #[serde(default, skip_serializing_if = "WatchdogAction::is_full_speed")]
    pub action: WatchdogAction,
}

/// What the temperature watchdog did when it tripped.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum WatchdogAction {
    /// Custom mode was left for Balanced (Custom through lenovo-wmi-other, which has no full
    /// speed); it can be chosen again once it releases.
    LeftCustom,
    /// The fans run at full speed until it releases (our kernel module). Also what a word of a
    /// newer service is taken for.
    #[default]
    #[serde(other)]
    FullSpeed,
}

impl WatchdogAction {
    pub fn is_full_speed(&self) -> bool {
        *self == Self::FullSpeed
    }
}

/// Why a feature or a value is not available right now. `igpu-only` can have an entry while it is
/// offered: the start-up helper left it out of this boot, with the MUX on Hybrid
/// ([`GpuBootReason::DisplayOnDgpu`]).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Unavailable {
    pub feature: Feature,
    /// Optional specific value (e.g. "custom" for ThermalMode).
    pub value: Option<String>,
    /// Short human reason, English; the GUI translates known reasons by `code`.
    pub reason: String,
    /// Stable machine code: "no-kernel-interface", "not-on-this-model", "unsafe-not-implemented", "driver-not-loaded".
    pub code: String,
}

/// What this machine supports, decided by the daemon at start-up.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Capabilities {
    pub model: String,
    pub bios_version: String,
    /// Thermal modes that may be selected (the daemon removes unsafe ones, e.g. Custom until implemented).
    #[serde(deserialize_with = "lenient_vec")]
    pub thermal_modes: Vec<ThermalMode>,
    #[serde(deserialize_with = "lenient_vec")]
    pub battery_modes: Vec<BatteryMode>,
    pub fn_lock: bool,
    pub usb_charging: bool,
    /// Max brightness level of the white keyboard backlight, if present.
    pub keyboard_backlight_max: Option<u32>,
    /// True when our kernel module exports fan RPM / EC temperatures.
    pub fan_sensors: bool,
    /// Firmware Win-key lock and touchpad lock (our kernel module).
    pub win_key_lock: bool,
    pub touchpad_lock: bool,
    /// Panel overdrive (GZ 49/50/51).
    pub panel_overdrive: bool,
    /// Fans at full speed (FAN 1/2), switchable.
    pub fan_full_speed: bool,
    /// The fan curve can be written (FAN 6), with these limits.
    #[serde(deserialize_with = "lenient_opt")]
    pub fan_curve: Option<FanCurveLimits>,
    /// Custom-mode limits the kernel exposes, with the firmware ranges.
    #[serde(deserialize_with = "lenient_vec")]
    pub custom_limits: Vec<LimitRange>,
    /// Custom mode and its limits go through lenovo-wmi-other (`support::MAINLINE_TESTED`), not
    /// our kernel module: no slot initialisation, CPU limits only, and the firmware's own defaults
    /// (`LimitRange::default`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mainline_custom: bool,
    /// GPU modes that may be selected, in display order (empty: none can be chosen).
    #[serde(deserialize_with = "lenient_vec")]
    pub gpu_modes: Vec<GpuMode>,
    /// In this service `auto` is Hybrid-Auto (the lock on battery), and iGPU only is applied at
    /// start-up. False in an older service, where `auto` ejects the GPU while the desktop runs:
    /// offer and send `auto` only when this is true *and* `gpu_modes` has it.
    pub gpu_auto_lock: bool,
    /// GPU clock offsets are possible (firmware OC flag + NVIDIA driver), with these ranges.
    #[serde(deserialize_with = "lenient_opt")]
    pub gpu_overclock: Option<GpuOcLimits>,
    /// The service can switch the thermal mode with the power source (SetPowerSourceModes). False
    /// in an older service, which has no such method, and without any thermal mode.
    pub power_source_modes: bool,
    /// The service sets the charging mode chosen through it back after a start or a sleep in which
    /// something else changed it (`State::battery_mode_restore`). False in an older service, without
    /// charging modes and where the service cannot tell one boot from another.
    pub battery_mode_restore: bool,
    /// The service reports what the CPU package draws (`State::cpu_power_watts`), from the RAPL
    /// energy counter of powercap, which only root may read. False where the kernel has no such
    /// zone or the service cannot read it, and in an older service; left out of the JSON then.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cpu_power: bool,
    /// The app may read the sensors of the LenovoLegionLinux module (`support::LLL_CONFIRMED`,
    /// "Sensors through LenovoLegionLinux"), read only, as `Support::lll_sensors` says and only
    /// without that module's `force`, which only root can read. Nothing is offered or read by the
    /// service for them. False everywhere else and in an older service; left out of the JSON then.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lll_sensors: bool,
    /// The load of that module that `lll_sensors` is for: the inode of `/sys/module/legion_laptop`
    /// (`lll::instance`), the same before and after the service read its `force`. The app reads
    /// only that load, so a later one (`rmmod`, then `modprobe`, perhaps with `force=1`) is read
    /// only after the service's next start. Set with `lll_sensors` alone; left out of the JSON
    /// otherwise.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt"
    )]
    pub lll_instance: Option<u64>,
    #[serde(deserialize_with = "lenient_vec")]
    pub unavailable: Vec<Unavailable>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct FanReading {
    pub label: String,
    pub rpm: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TempReading {
    pub label: String,
    pub celsius: f64,
}

/// Runtime state of the discrete GPU as seen by PCI runtime PM (no NVML: it would wake the GPU).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DgpuPower {
    Active,
    Suspended,
    /// Powered off: absent from PCI, or no driver bound and in D3cold (iGPU only).
    Off,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct BatteryInfo {
    pub percent: Option<u32>,
    /// "Charging", "Discharging", "Full", "Not charging"
    pub status: Option<String>,
    pub cycle_count: Option<u32>,
    /// energy_full / energy_full_design in percent.
    pub health_percent: Option<f64>,
    pub power_watts: Option<f64>,
}

/// Hardware state snapshot (settings + sensors). CPU load / memory / disks are read by the GUI itself.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct State {
    /// `None` also while Extreme runs (`extreme_active`).
    #[serde(deserialize_with = "lenient_opt")]
    pub thermal_mode: Option<ThermalMode>,
    /// The firmware runs its Extreme mode, which this app never selects: something else turned
    /// it on (the desktop's Performance on Linux 6.17 and 6.18, another tool).
    pub extreme_active: bool,
    /// What the battery charges in now, as the kernel tells it.
    #[serde(deserialize_with = "lenient_opt")]
    pub battery_mode: Option<BatteryMode>,
    /// The mode the user chose, while the battery does not tell of it: Rapid, which the firmware may
    /// neither tell nor take without the laptop's own charger. It starts once that is connected, or,
    /// with the code `rapid-charge-after-restart` in `Capabilities::unavailable`, after the next start
    /// with it (filled by the daemon). Left out of the JSON otherwise.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_opt"
    )]
    pub battery_mode_waiting: Option<BatteryMode>,
    /// `battery_mode` is Conservation, and rapid charge is on underneath it: the firmware has a
    /// switch for each (`read::ChargeTypes::both_on`). For the service, which ends it.
    #[serde(skip)]
    pub battery_both_on: bool,
    /// `battery_mode` may be wrong: the firmware took too long for it (`read::ChargeTypes::late`). For
    /// the service, which decides nothing by it.
    #[serde(skip)]
    pub battery_mode_late: bool,
    pub fn_lock: Option<bool>,
    pub usb_charging: Option<bool>,
    pub keyboard_backlight: Option<u32>,
    pub win_key_lock: Option<bool>,
    pub touchpad_lock: Option<bool>,
    /// The laptop's own adapter input alone; see `power_source`.
    pub ac_online: Option<bool>,
    /// What the laptop runs on, any charger included; `None` when that cannot be told.
    #[serde(deserialize_with = "lenient_opt")]
    pub power_source: Option<PowerSource>,
    pub battery: BatteryInfo,
    pub fans: Vec<FanReading>,
    pub temps: Vec<TempReading>,
    pub dgpu: DgpuPower,

    // Firmware features.
    /// The mode the firmware really runs (GZ 55; Custom when `custom_active`). Differs from
    /// `thermal_mode` while a mode is held back, e.g. Performance on battery.
    #[serde(deserialize_with = "lenient_opt")]
    pub effective_thermal_mode: Option<ThermalMode>,
    /// The firmware is in Custom mode right now (GZ 45 == 0xFF and GZ 55 == 3).
    pub custom_active: Option<bool>,
    /// The full-power adapter is connected (GZ 47 == 1). `Some(false)` with `ac_online` = a
    /// limited adapter.
    pub ac_full_power: Option<bool>,
    pub panel_overdrive: Option<bool>,
    pub fan_full_speed: Option<bool>,
    /// The last fan curve the daemon wrote (the firmware cannot report it).
    #[serde(deserialize_with = "lenient_opt")]
    pub fan_curve: Option<FanCurve>,
    /// The custom limits the daemon applies in Custom mode (stored values, or the firmware's
    /// current ones once applied).
    #[serde(deserialize_with = "lenient_vec")]
    pub custom_limits: Vec<LimitValue>,
    /// Set while the temperature watchdog holds the fans at full speed.
    #[serde(deserialize_with = "lenient_opt")]
    pub thermal_warning: Option<ThermalWarning>,
    /// The GPU mode of the running boot (`dgpu`, `igpu-only` when the start-up helper applied
    /// it, else `auto` while Hybrid-Auto is chosen, else `hybrid`).
    #[serde(deserialize_with = "lenient_opt")]
    pub gpu_mode: Option<GpuMode>,
    /// The mode the next boot will run when it differs: a MUX change or iGPU only (or back).
    /// Never a change between `hybrid` and `auto`, which applies at once.
    #[serde(deserialize_with = "lenient_opt")]
    pub gpu_mode_pending: Option<GpuMode>,
    /// The last MUX write failed, maybe only after it reached the firmware: the next boot may run
    /// another mode than `gpu_mode_pending` (or `gpu_mode`) says. Any `SetGpuMode` that succeeds,
    /// also for the mode reported already, settles it.
    pub gpu_mode_unconfirmed: bool,
    /// What Hybrid-Auto's lock service reports; `None` while it does not run. `gpu_mode` `auto`
    /// without it means nothing is locked (plain Hybrid).
    #[serde(deserialize_with = "lenient_opt")]
    pub gpu_auto: Option<GpuAutoStatus>,
    /// The user's GPU overclock settings.
    pub gpu_overclock: Option<GpuOverclock>,
    /// The offsets are applied in the NVIDIA driver right now.
    pub gpu_overclock_applied: Option<bool>,
    /// The user's thermal mode per power source (filled by the daemon).
    #[serde(deserialize_with = "lenient_opt")]
    pub power_source_modes: Option<PowerSourceModes>,
    /// The charging mode was set back, or could not be, in this boot (filled by the daemon: for the
    /// rest of the boot, a failure until the battery is in the chosen mode or another one is chosen).
    #[serde(deserialize_with = "lenient_opt")]
    pub battery_mode_restore: Option<BatteryModeRestore>,
    /// What the CPU package drew, in whole watts: the mean over the last 2 to 10 seconds of the
    /// RAPL energy counter (filled by the daemon with `Capabilities::cpu_power`, never the counter
    /// itself). `None` until two of its reads lie far enough apart, and without the capability;
    /// left out of the JSON then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_power_watts: Option<u32>,
}

/// Errors returned by daemon setters (mapped to D-Bus errors `io.github.legioncontrol.Error.*`).
#[derive(Debug, thiserror::Error, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub enum ControlError {
    #[error("not supported: {0}")]
    NotSupported(String),
    #[error("invalid value: {0}")]
    InvalidValue(String),
    #[error("not authorized")]
    NotAuthorized,
    #[error("kernel interface failed: {0}")]
    Io(String),
}

// The firmware test ([`crate::fwtest`], `GetFirmwareTest`). Every value is derived from the
// firmware's code and is the same on every laptop with this BIOS and the same tables loaded (the
// SSDTs the firmware loads at run time may depend on the BIOS settings): hashes of normalised
// code, NameSegs of the fields that code uses, and values from fixed lists; `kernel` adds digests
// of whole methods where they hold no address of the machine, and the paths of those methods. No
// byte of a table, no value of a `Name` and no memory address is in it. Like the rest of the model it is lenient:
// a value of a newer service that this side does not know becomes `Unknown` (or its default).

/// What the firmware test found.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct FirmwareTest {
    /// The version of the analysis: hashes of another engine are other hashes.
    #[serde(deserialize_with = "lenient_u32")]
    pub engine: u32,
    #[serde(deserialize_with = "lenient")]
    pub tables: TableFacts,
    #[serde(deserialize_with = "lenient_list")]
    pub interfaces: Vec<InterfaceFacts>,
    #[serde(deserialize_with = "lenient_list")]
    pub functions: Vec<FunctionResult>,
    #[serde(deserialize_with = "lenient_list")]
    pub keys: Vec<KeyResult>,
    /// The second fan's code is the first one's: the app shows one fan.
    #[serde(rename = "fans_mirrored", deserialize_with = "lenient")]
    pub mirrored_fans: bool,
    /// What the sensors module would say of this firmware. Left out on a machine type the
    /// project tested, where that module does not load; an older service does not give it.
    #[serde(
        deserialize_with = "lenient_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub kernel: Option<KernelFacts>,
}

impl FirmwareTest {
    /// The result for one function of the catalogue.
    pub fn function(&self, function: FirmwareFunction) -> Option<&FunctionResult> {
        self.functions.iter().find(|f| f.function == function)
    }

    /// The result for one key (`FAN.7.0`, `OTHER.17.04030001` …).
    pub fn key(&self, key: &str) -> Option<&KeyResult> {
        self.keys.iter().find(|k| k.key == key)
    }
}

/// How many tables were read.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct TableFacts {
    /// `DSDT` and `SSDTn` read, the dynamic ones included.
    #[serde(deserialize_with = "lenient_u32")]
    pub count: u32,
    /// Of those, the SSDTs the firmware loaded at run time.
    #[serde(deserialize_with = "lenient_u32")]
    pub dynamic: u32,
    /// Tables that could not be read or are not whole: then every key is `unreadable`.
    #[serde(deserialize_with = "lenient_u32")]
    pub unreadable: u32,
    #[serde(deserialize_with = "lenient")]
    pub unparsed_bytes: UnparsedBytes,
}

/// How many bytes between declarations could not be decoded, in classes.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnparsedBytes {
    #[serde(rename = "0")]
    None,
    #[serde(rename = "<1k")]
    Below1k,
    #[serde(rename = "<64k")]
    Below64k,
    #[serde(rename = "more")]
    More,
    #[default]
    #[serde(other, rename = "unknown")]
    Unknown,
}

impl UnparsedBytes {
    pub fn of(bytes: u64) -> Self {
        match bytes {
            0 => Self::None,
            1..1024 => Self::Below1k,
            1024..65536 => Self::Below64k,
            _ => Self::More,
        }
    }
}

/// One WMI GUID of the catalogue that the firmware declares.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct InterfaceFacts {
    #[serde(deserialize_with = "lenient")]
    pub guid: String,
    /// The two characters of its handler's name (`WM<object>`, `WQ<object>`).
    #[serde(deserialize_with = "lenient_opt")]
    pub object: Option<String>,
    /// The NameSeg of the ACPI device that declares it.
    #[serde(deserialize_with = "lenient_opt")]
    pub device: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub source: MapSource,
    /// Declared more than once: the kernel's calls use the first device with it, so which handler
    /// they run cannot be told.
    #[serde(deserialize_with = "lenient")]
    pub duplicated: bool,
    #[serde(deserialize_with = "lenient")]
    pub handler: HandlerFact,
}

/// Where the GUID's device and object id come from.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MapSource {
    /// The kernel's WMI devices.
    Live,
    /// The `_WDG` buffer of the tables.
    Static,
    /// The kernel's WMI devices, with no `_WDG` record of it in the tables (the `_WDG` is a
    /// method): its flags are not known, and the call is analysed with a buffer as its input.
    MethodLiveOnly,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Whether the GUID's handler method is in the tables.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum HandlerFact {
    Found,
    Missing,
    Unparsed,
    #[default]
    #[serde(other)]
    Unknown,
}

/// The functions of the catalogue (`fwtest::catalogue`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum FirmwareFunction {
    FanRpm,
    EcTemp,
    ModeReadout,
    AdapterReadout,
    FanCurve,
    FanMax,
    Overdrive,
    SuperKeyLock,
    TouchpadLock,
    CustomLimits,
    GpuLimits,
    Mux,
    OcTable,
    IgpuOnly,
    HybridAuto,
    #[default]
    #[serde(other)]
    Unknown,
}

/// What the test says of a key, a path or a function.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// The code is a version Legion Control knows as a getter, and passes the property check.
    Recognised,
    /// A version Legion Control knows and never calls.
    KnownAvoid,
    /// Not a known version, but it passes the property check. Report data only.
    Similar,
    Different,
    /// Not in this firmware: no GUID, no handler, or nothing for this call.
    Missing,
    /// Code on the way could not be decoded or followed.
    Unparsed,
    /// The GUID or the handler is declared more than once, or only at run time.
    Ambiguous,
    /// The tables could not be read whole.
    Unreadable,
    /// Not a firmware function.
    NotApplicable,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Why a key is `unparsed` (or `unreadable`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Incomplete {
    /// Bytes on the way could not be decoded.
    Unparsed,
    /// A name on the way is not found, or not defined once and for sure.
    Unresolved,
    /// A method called may not be followed (only `External`, defined twice …).
    Closure,
    /// A limit of the analysis was reached.
    TooComplex,
    #[serde(other)]
    Unknown,
}

/// The family of firmware of a path of the catalogue: G0 GameZone only, G1 the fan, CPU and
/// GPU methods, G2 "Other". A function that only GameZone has is G0.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Generation {
    G0,
    G1,
    G2,
    #[serde(other)]
    Unknown,
}

/// The result of one function.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct FunctionResult {
    #[serde(deserialize_with = "lenient")]
    pub function: FirmwareFunction,
    /// The verdict of the function's best path. It says nothing of its other paths: a reader
    /// that calls one path's code checks that path's keys.
    #[serde(deserialize_with = "lenient")]
    pub verdict: Verdict,
    /// The family of the path the verdict comes from, when one has code.
    #[serde(deserialize_with = "lenient_opt")]
    pub generation: Option<Generation>,
    /// The id of the known version (`g2-fan-a`), when the verdict comes from the known table.
    #[serde(deserialize_with = "lenient_opt")]
    pub implementation: Option<String>,
}

/// What the property check found of mutexes on the code of a key.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MutexFact {
    /// No mutex is acquired or released.
    Unused,
    Balanced,
    MayHold,
    ReleaseUnheld,
    MayBlockForever,
    #[default]
    #[serde(other)]
    Unknown,
}

/// The kind of an object the code notifies.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum NotifyKind {
    Device,
    ThermalZone,
    Processor,
    #[serde(other)]
    Other,
}

/// The result of one key: one concrete call (`FAN.7.0`, `GZ.45` …), or a setter checked without
/// its input.
///
/// The facts from `mutex` on are those of the code; a key without code (no `path`: missing,
/// ambiguous, unparsed, unreadable) has none, and no `mutex`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct KeyResult {
    #[serde(deserialize_with = "lenient")]
    pub key: String,
    #[serde(deserialize_with = "lenient")]
    pub verdict: Verdict,
    #[serde(deserialize_with = "lenient_opt")]
    pub reason: Option<Incomplete>,
    /// The path hash (32 hex digits): of the code this call runs, normalised.
    #[serde(deserialize_with = "lenient_opt")]
    pub path: Option<String>,
    /// The shape hash: as the path, but with the helpers it calls left out.
    #[serde(deserialize_with = "lenient_opt")]
    pub shape: Option<String>,
    #[serde(deserialize_with = "lenient_opt")]
    pub implementation: Option<String>,
    /// `None` when there is no code to check.
    #[serde(
        deserialize_with = "lenient_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub mutex: Option<MutexFact>,
    #[serde(deserialize_with = "lenient_list")]
    pub notifies: Vec<NotifyKind>,
    /// NameSegs of the fields read and written.
    #[serde(deserialize_with = "lenient_list")]
    pub reads: Vec<String>,
    #[serde(deserialize_with = "lenient_list")]
    pub writes: Vec<String>,
    /// SystemIO ports, `0xB2`.
    #[serde(deserialize_with = "lenient_list")]
    pub io_ports: Vec<String>,
    /// The longest a path of the code sleeps, in milliseconds (rounded up).
    #[serde(deserialize_with = "lenient_u32")]
    pub sleeps_ms: u32,
    /// A local may be read before it is assigned.
    #[serde(deserialize_with = "lenient")]
    pub uninit: bool,
    /// A loop other than a `Switch` stays.
    #[serde(rename = "loop", deserialize_with = "lenient")]
    pub loops: bool,
    /// A condition on the call's arguments stayed unknown.
    #[serde(deserialize_with = "lenient")]
    pub dispatch_unfolded: bool,
    #[serde(deserialize_with = "lenient")]
    pub writes_arg: bool,
    /// The known table says getter, but the property check fails: a generator bug.
    #[serde(deserialize_with = "lenient")]
    pub known_but_unsafe: bool,
}

/// What the sensors module (`legion_control_sensors`) would find in this firmware, worked out from
/// the tables by its own rules ([`crate::aml::raw`]) and from the kernel's WMI devices.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct KernelFacts {
    #[serde(deserialize_with = "lenient")]
    pub index: KernelIndex,
    /// One for each firmware the module knows.
    #[serde(deserialize_with = "lenient_list")]
    pub codes: Vec<ManifestCode>,
    /// The handlers of the recognised readings the module may make.
    #[serde(deserialize_with = "lenient_list")]
    pub handlers: Vec<KernelHandler>,
}

/// Whether the module reads the tables whole.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum KernelIndex {
    Whole,
    Incomplete,
    /// A limit of the module, or (in a report) a list that was cut.
    Limit,
    #[default]
    #[serde(other)]
    Unknown,
}

/// The module's answer for one firmware it knows (`g2-fan-d`), as a line of its `status`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ManifestCode {
    #[serde(deserialize_with = "lenient")]
    pub id: String,
    #[serde(deserialize_with = "lenient")]
    pub code: KernelCode,
}

/// The codes of the module, in the order of its checks: the first that holds is the answer.
#[derive(
    Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum KernelCode {
    /// The tables are larger than the module reads.
    Limit,
    /// The tables hold something the module does not read.
    Incomplete,
    /// Which device and object a GUID means cannot be told from the tables.
    WdgDynamic,
    NoGuid,
    DupGuid,
    /// The GUID's record is not the reviewed one.
    WdgMap,
    NoHandler,
    /// The handler is defined twice, or only under a condition.
    Conditional,
    /// The handler is other code.
    Digest,
    /// An object the handler uses is another one.
    Resolve,
    /// The mainline driver shows the fans, and the module has nothing else here.
    FansMainline,
    /// The kernel's WMI device is not the reviewed one.
    NotLive,
    Ok,
    #[default]
    #[serde(other)]
    Unknown,
}

impl KernelCode {
    /// Every code the module gives, in the order of its checks.
    pub const ALL: [Self; 13] = [
        Self::Limit,
        Self::Incomplete,
        Self::WdgDynamic,
        Self::NoGuid,
        Self::DupGuid,
        Self::WdgMap,
        Self::NoHandler,
        Self::Conditional,
        Self::Digest,
        Self::Resolve,
        Self::FansMainline,
        Self::NotLive,
        Self::Ok,
    ];

    /// As the module's `status` and the report write it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Limit => "LIMIT",
            Self::Incomplete => "INCOMPLETE",
            Self::WdgDynamic => "WDG_DYNAMIC",
            Self::NoGuid => "NO_GUID",
            Self::DupGuid => "DUP_GUID",
            Self::WdgMap => "WDG_MAP",
            Self::NoHandler => "NO_HANDLER",
            Self::Conditional => "CONDITIONAL",
            Self::Digest => "DIGEST",
            Self::Resolve => "RESOLVE",
            Self::FansMainline => "FANS_MAINLINE",
            Self::NotLive => "NOT_LIVE",
            Self::Ok => "OK",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// The handler of readings that are recognised.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct KernelHandler {
    /// `GZ`, `FAN` or `OTHER`.
    #[serde(deserialize_with = "lenient")]
    pub interface: String,
    /// The path of the ACPI device.
    #[serde(deserialize_with = "lenient")]
    pub device: String,
    #[serde(deserialize_with = "lenient")]
    pub object: String,
    /// The path of the handler.
    #[serde(deserialize_with = "lenient")]
    pub handler: String,
    /// The raw digest of the handler's bytes; left out when they may hold an address of this
    /// machine ([`KernelHandler::machine_specific`]).
    #[serde(
        deserialize_with = "lenient_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub raw: Option<String>,
    #[serde(deserialize_with = "lenient_u32")]
    pub bytes: u32,
    /// The recognised readings.
    #[serde(deserialize_with = "lenient_list")]
    pub keys: Vec<String>,
    /// The code, or what it uses, may hold an address the firmware gives per machine.
    #[serde(deserialize_with = "lenient")]
    pub machine_specific: bool,
    #[serde(deserialize_with = "lenient")]
    pub wdg: WdgFact,
    /// Only for `OTHER`.
    #[serde(
        deserialize_with = "lenient_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub fan_test_data: Option<FanTestData>,
}

/// What `_WDG` is on the handler's device.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct WdgFact {
    #[serde(deserialize_with = "lenient")]
    pub kind: WdgKind,
    /// The raw digest of a method.
    #[serde(
        deserialize_with = "lenient_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub raw: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum WdgKind {
    Static,
    Method,
    #[default]
    #[serde(other)]
    Unknown,
}

/// What the Fan Test Data of "Other" returns, by its code. The mainline driver takes a buffer.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum FanTestData {
    /// The firmware does not declare it.
    Absent,
    Buffer,
    Package,
    #[default]
    #[serde(other)]
    Unclear,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tolerates_newer_peer() {
        let caps: Capabilities = serde_json::from_str(
            r#"{"thermal_modes":["quiet","turbo","balanced"],"battery_modes":["normal","overnight"],
                "unavailable":[{"feature":"future-thing","value":null,"reason":"x","code":"y"}],
                "brand_new_field":42}"#,
        )
        .unwrap();
        assert_eq!(
            caps.thermal_modes,
            vec![ThermalMode::Quiet, ThermalMode::Balanced]
        );
        assert_eq!(caps.battery_modes, vec![BatteryMode::Normal]);
        assert!(caps.unavailable.is_empty());

        let state: State = serde_json::from_str(
            r#"{"thermal_mode":"turbo","dgpu":"hibernating","fans":[{"label":"Fan 1"}]}"#,
        )
        .unwrap();
        assert_eq!(state.thermal_mode, None);
        assert_eq!(state.dgpu, DgpuPower::Unknown);
        assert_eq!(state.fans[0].rpm, 0);
    }

    #[test]
    fn firmware_fields_round_trip_and_tolerate_unknowns() {
        let state = State {
            custom_limits: vec![LimitValue {
                limit: CustomLimit::GpuCtgp,
                value: 10,
            }],
            fan_curve: Some(FanCurve {
                mode: 2,
                levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9],
            }),
            gpu_mode: Some(GpuMode::IgpuOnly),
            ..State::default()
        };
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains(r#""limit":"gpu-ctgp""#), "{json}");
        assert!(json.contains(r#""gpu_mode":"igpu-only""#), "{json}");
        assert_eq!(serde_json::from_str::<State>(&json).unwrap(), state);

        let state: State = serde_json::from_str(
            r#"{"gpu_mode":"egpu","fan_curve":{"mode":2,"levels":[1,2]},
                "custom_limits":[{"limit":"npu-power","value":3},{"limit":"cpu-peak","value":90}]}"#,
        )
        .unwrap();
        assert_eq!(state.gpu_mode, None);
        assert_eq!(state.fan_curve, None, "a curve needs exactly 10 points");
        assert_eq!(state.custom_limits.len(), 1);

        for limit in CustomLimit::ALL {
            assert_eq!(CustomLimit::from_key(limit.key()), Some(limit));
            let wire = serde_json::to_value(limit).unwrap();
            assert_eq!(wire.as_str(), Some(limit.key()));
        }
        let keys: Vec<&str> = crate::profile::PROFILE_82RG
            .custom_sliders
            .iter()
            .map(|s| s.key)
            .filter(|k| *k != "cpu-cross-load")
            .collect();
        let ours: Vec<&str> = CustomLimit::ALL.iter().map(|l| l.key()).collect();
        assert_eq!(keys, ours, "slider keys and limits must match");
    }

    #[test]
    fn gpu_boot_status_wire_format() {
        for reason in GpuBootReason::ALL {
            let wire = serde_json::to_value(reason).unwrap();
            assert_eq!(wire.as_str(), Some(reason.code()));
            assert_eq!(GpuBootReason::from_code(reason.code()), Some(reason));
        }
        assert_eq!(GpuBootReason::from_code("driver-not-loaded"), None);
        let status: GpuBootStatus = serde_json::from_str(
            r#"{"version":1,"requested":"igpu-only","applied":"igpu-only","reason":null}"#,
        )
        .unwrap();
        assert_eq!(status.applied.gpu_mode(), GpuMode::IgpuOnly);
        assert_eq!(status.reason, None);
        // Strict: a mode it does not know, or a missing field, is not a status.
        for text in [
            r#"{"version":1,"requested":"dgpu","applied":"hybrid","reason":null}"#,
            r#"{"version":1,"requested":"hybrid","reason":"not-requested"}"#,
        ] {
            assert!(
                serde_json::from_str::<GpuBootStatus>(text).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn gpu_auto_status_wire_format() {
        for state in GpuAutoState::ALL {
            let wire = serde_json::to_value(state).unwrap();
            assert_eq!(wire.as_str(), Some(state.code()));
        }
        for reason in GpuAutoReason::ALL {
            let wire = serde_json::to_value(reason).unwrap();
            assert_eq!(wire.as_str(), Some(reason.code()));
        }
        let locked: Vec<&str> = GpuAutoState::ALL
            .into_iter()
            .filter(|s| s.is_locked())
            .map(GpuAutoState::code)
            .collect();
        assert_eq!(locked, ["settling", "asleep", "in-use"]);

        let json = r#"{"version":1,"state":"in-use","reason":null,
            "holders":[{"pid":42,"name":"blender","desktop":false}],"awake_ms":61000}"#;
        let status: GpuAutoStatus = serde_json::from_str(json).unwrap();
        assert_eq!(status.holders[0].name, "blender");
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            serde_json::from_str::<serde_json::Value>(json).unwrap()
        );
        // In a state, a status of a newer service never breaks the rest.
        let state: State = serde_json::from_str(
            r#"{"fn_lock":true,"gpu_auto":{"version":1,"state":"hibernating"}}"#,
        )
        .unwrap();
        assert_eq!((state.fn_lock, state.gpu_auto), (Some(true), None));
        let state: State = serde_json::from_str(
            r#"{"gpu_auto":{"version":1,"state":"failed","reason":"moon-phase"}}"#,
        )
        .unwrap();
        let status = state.gpu_auto.unwrap();
        assert_eq!(
            (status.state, status.reason),
            (GpuAutoState::Failed, None),
            "an unknown reason is dropped"
        );
        // An older service has no marker, so its `auto` is never asked for.
        let caps: Capabilities =
            serde_json::from_str(r#"{"gpu_modes":["hybrid","auto","dgpu"]}"#).unwrap();
        assert!(!caps.gpu_auto_lock);
    }

    #[test]
    fn power_source_modes_wire_format() {
        for mode in ThermalMode::ALL {
            assert_eq!(serde_json::to_value(mode).unwrap(), mode.code());
        }
        let state = State {
            power_source: Some(PowerSource::PluggedIn),
            power_source_modes: Some(PowerSourceModes::default()),
            ..State::default()
        };
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["power_source"], "plugged-in");
        assert_eq!(
            json["power_source_modes"],
            serde_json::json!({
                "enabled": false, "plugged_in": "performance", "on_battery": "quiet",
            })
        );
        assert_eq!(serde_json::from_value::<State>(json).unwrap(), state);

        // A newer service's values never break the rest of the state.
        let state: State = serde_json::from_str(
            r#"{"fn_lock":true,"power_source":"solar",
                "power_source_modes":{"enabled":true,"plugged_in":"turbo","on_battery":"quiet"}}"#,
        )
        .unwrap();
        assert_eq!(state.fn_lock, Some(true));
        assert_eq!((state.power_source, state.power_source_modes), (None, None));
        // An older service has no marker, so the setter is never called.
        let caps: Capabilities = serde_json::from_str(r#"{"thermal_modes":["quiet"]}"#).unwrap();
        assert!(!caps.power_source_modes);
    }

    #[test]
    fn battery_mode_restore_wire_format() {
        for mode in BatteryMode::ALL {
            assert_eq!(serde_json::to_value(mode).unwrap(), mode.code());
            assert_eq!(BatteryMode::from_code(mode.code()), Some(mode));
            let charge_type = mode.as_charge_type();
            assert_eq!(BatteryMode::from_charge_type(charge_type), Some(mode));
        }
        assert_eq!(BatteryMode::from_code("Long_Life"), None);
        let state = State {
            battery_mode_restore: Some(BatteryModeRestore {
                found: BatteryMode::Rapid,
                chosen: BatteryMode::Conservation,
                restored: true,
                at_unix_s: 1_797_000_000,
            }),
            ..State::default()
        };
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(
            json["battery_mode_restore"],
            serde_json::json!({
                "found": "rapid", "chosen": "conservation", "restored": true,
                "at_unix_s": 1_797_000_000u64,
            })
        );
        assert_eq!(serde_json::from_value::<State>(json).unwrap(), state);
        // A mode of a newer service drops the report, never the rest of the state.
        let state: State = serde_json::from_str(
            r#"{"fn_lock":true,"battery_mode_restore":{"found":"adaptive",
                "chosen":"conservation","restored":true,"at_unix_s":1}}"#,
        )
        .unwrap();
        assert_eq!(
            (state.fn_lock, state.battery_mode_restore),
            (Some(true), None)
        );
        let caps: Capabilities = serde_json::from_str(r#"{"battery_modes":["normal"]}"#).unwrap();
        assert!(!caps.battery_mode_restore, "an older service");
    }

    #[test]
    fn tolerates_older_peer() {
        let state: State = serde_json::from_str("{}").unwrap();
        assert_eq!(state, State::default());
        let caps: Capabilities = serde_json::from_str(r#"{"model":"82RG"}"#).unwrap();
        assert_eq!(caps.model, "82RG");
    }

    #[test]
    fn lenovo_wmi_other_has_the_cpu_limits_only() {
        let mainline: Vec<CustomLimit> = CustomLimit::ALL
            .into_iter()
            .filter(|l| l.mainline_attribute().is_some())
            .collect();
        assert_eq!(
            mainline,
            [
                CustomLimit::CpuLongTerm,
                CustomLimit::CpuShortTerm,
                CustomLimit::CpuPeak,
                CustomLimit::CpuTempLimit
            ]
        );
        for limit in mainline {
            assert_eq!(limit.mainline_attribute(), Some(limit.attribute()));
        }
    }

    /// The fields of Custom through lenovo-wmi-other are left out at their defaults, so the
    /// answers of every other laptop stay as they were, and an older peer reads them as defaults.
    #[test]
    fn mainline_custom_fields_on_the_wire() {
        let range = LimitRange {
            limit: CustomLimit::CpuPeak,
            min: 60,
            max: 150,
            step: 1,
            default: None,
        };
        let warning = ThermalWarning {
            sensor: "cpu".into(),
            celsius: 96.0,
            since_unix_s: 1,
            action: WatchdogAction::FullSpeed,
        };
        let caps = Capabilities {
            custom_limits: vec![range],
            ..Capabilities::default()
        };
        let text = serde_json::to_string(&caps).unwrap();
        assert!(
            !text.contains("default") && !text.contains("mainline_custom"),
            "{text}"
        );
        let text = serde_json::to_string(&warning).unwrap();
        assert!(!text.contains("action"), "{text}");

        let caps = Capabilities {
            custom_limits: vec![LimitRange {
                default: Some(102),
                ..range
            }],
            mainline_custom: true,
            ..Capabilities::default()
        };
        let json = serde_json::to_value(&caps).unwrap();
        assert_eq!(json["mainline_custom"], true);
        assert_eq!(json["custom_limits"][0]["default"], 102);
        assert_eq!(serde_json::from_value::<Capabilities>(json).unwrap(), caps);
        let left = ThermalWarning {
            action: WatchdogAction::LeftCustom,
            ..warning.clone()
        };
        let json = serde_json::to_value(&left).unwrap();
        assert_eq!(json["action"], "left-custom");
        assert_eq!(
            serde_json::from_value::<ThermalWarning>(json).unwrap(),
            left
        );

        // An older service's warning, and a word of a newer one.
        let older: ThermalWarning =
            serde_json::from_str(r#"{"sensor":"gpu","celsius":95.0,"since_unix_s":2}"#).unwrap();
        assert_eq!(older.action, WatchdogAction::FullSpeed);
        let newer: ThermalWarning = serde_json::from_str(
            r#"{"sensor":"cpu","celsius":99.0,"since_unix_s":3,"action":"left-everything"}"#,
        )
        .unwrap();
        assert_eq!(newer.action, WatchdogAction::FullSpeed);
        let range: LimitRange =
            serde_json::from_str(r#"{"limit":"cpu-peak","min":60,"max":150,"step":1}"#).unwrap();
        assert_eq!(range.default, None);
    }
}
