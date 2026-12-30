//! Read-only access to the kernel interfaces listed in [`crate::paths`].
//!
//! Nothing in this module writes. Every path is resolved against a configurable root
//! ([`Sysfs`]), so tests and the daemon's development mode can run against a fake tree of plain
//! files instead of the live `/sys` (see [`SYSFS_ROOT_ENV`]).
//!
//! Missing or unreadable attributes are reported as `None` / absent capabilities rather than
//! errors: a feature that the running kernel does not expose is a normal situation.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::io::Errno;

use crate::lll::{self, Lll};
use crate::model::{
    BatteryInfo, BatteryMode, Capabilities, CustomLimit, DgpuPower, FAN_CURVE_POINTS, FanCurve,
    FanCurveLimits, FanReading, Feature, GpuAutoStatus, GpuBootMode, GpuBootStatus, GpuMode,
    GpuOcLimits, LimitRange, LimitValue, PowerSource, State, TempReading, ThermalMode, Unavailable,
};
use crate::profiles::{ModeReading, Profiles, Status};
use crate::support::{self, GpuControl, Support};
use crate::{ids, paths};

/// Environment variable that overrides the root the absolute paths in [`crate::paths`] are
/// resolved against. Unset or empty means `/` (the live system).
pub const SYSFS_ROOT_ENV: &str = "LEGION_CONTROL_SYSFS_ROOT";

/// This boot's ID on the live system ([`Sysfs::boot_id`]): the service's unit sets it to
/// systemd's `%b`, because its `ProcSubset=pid` hides [`paths::BOOT_ID`].
pub const BOOT_ID_ENV: &str = "LEGION_CONTROL_BOOT_ID";

/// Stable [`Unavailable::code`] values.
pub const CODE_NO_KERNEL_INTERFACE: &str = "no-kernel-interface";
pub const CODE_NOT_ON_THIS_MODEL: &str = "not-on-this-model";
pub const CODE_UNSAFE_NOT_IMPLEMENTED: &str = "unsafe-not-implemented";
pub const CODE_DRIVER_NOT_LOADED: &str = "driver-not-loaded";
/// The kernel has the interface, but a file of it cannot be read.
pub const CODE_UNREADABLE: &str = "unreadable";
/// The running kernel is older than [`MODES_KERNEL`] and has no such interface.
pub const CODE_KERNEL_TOO_OLD: &str = "kernel-too-old";
/// The code of `rapid` ([`BatteryMode::Rapid`]) where the laptop has rapid charge, but not in this
/// boot: ideapad-laptop looks for it once, when it is loaded, and the firmware of most Legions tells
/// of none without the laptop's own charger. It comes with a start that has the charger connected.
pub const CODE_RAPID_AFTER_RESTART: &str = "rapid-charge-after-restart";
/// The code of `igpu-only` when `legion-control-gpu-boot.service` did not run in this boot. After
/// a boot it ran in but did not apply iGPU only, the code is the [`GpuBootReason`] instead.
///
/// [`GpuBootReason`]: crate::model::GpuBootReason
pub const CODE_GPU_BOOT_NOT_RUN: &str = "gpu-boot-not-run";
/// The code of `igpu-only` when the start-up helper did not run in this boot but nothing was asked
/// of it either (Hybrid stored, e.g. right after installing): the mode becomes available after a
/// restart, nothing failed. [`CODE_GPU_BOOT_NOT_RUN`] is for a stored iGPU-only request.
pub const CODE_GPU_BOOT_AFTER_RESTART: &str = "gpu-boot-after-restart";
/// The code of `igpu-only` when the start-up helper ran in this boot but did not see the iGPU-only
/// request stored before it: it could not read the state store then (a `/var` of its own is
/// mounted after it runs).
pub const CODE_GPU_BOOT_REQUEST_UNREAD: &str = "gpu-boot-request-unread";

/// Why `custom` is not offered without the kernel module's slot initialisation
/// (`custom_prepare`).
pub const CUSTOM_MODE_REASON: &str = "Custom mode needs the firmware CPU/GPU limit slots to be \
     initialised first (they are 0 after boot, which would give the GPU a 0 °C target); \
     the loaded kernel module cannot do that initialisation";

/// Why `custom` and the Custom limits are not offered on a machine type of
/// `support::MAINLINE_TESTED` whose owner tested Custom, when the kernel lacks a piece of it
/// ([`CODE_NO_KERNEL_INTERFACE`]).
pub const MAINLINE_CUSTOM_REASON: &str = "Custom mode through the standard drivers needs \
     GameZone's custom mode, lenovo-wmi-other's tested CPU limits and the CPU's temperature sensor";

/// The LenovoLegionLinux module's WMI driver holds GameZone's WMI device: the kernel's
/// `lenovo-wmi-gamezone` has none in this boot, so no thermal mode is offered, read or written
/// (through that module's own handler they would be untested firmware calls).
pub const CODE_GAMEZONE_HELD: &str = "gamezone-held";
pub const GAMEZONE_HELD_REASON: &str = "the LenovoLegionLinux module's legion_wmi driver holds \
     GameZone's WMI device in this boot, so the kernel's lenovo-wmi-gamezone driver is missing";

/// The LenovoLegionLinux module is bound to the laptop and the kernel has no GameZone handler for
/// another reason (its `lenovo-wmi-gamezone` not loaded, GameZone's WMI device without a driver or
/// with another one): only that module's own platform-profile handler would get a thermal mode,
/// so none is offered, read or written either ([`lll_thermal_refusal`]).
pub const CODE_LLL_HANDLER_ONLY: &str = "lll-handler-only";
pub const LLL_HANDLER_ONLY_REASON: &str = "the LenovoLegionLinux module is bound and the kernel's \
     lenovo-wmi-gamezone driver is missing, so only that module's platform-profile handler would get \
     the mode";

/// Why the LenovoLegionLinux module keeps the thermal modes from being offered, read or written,
/// when it does: its `legion_wmi` holds GameZone's WMI device ([`CODE_GAMEZONE_HELD`]), or it is
/// bound while the kernel has no GameZone handler for another reason ([`CODE_LLL_HANDLER_ONLY`]).
/// Either way only that module's own handler would get the name or answer the read, an untested
/// firmware call. Where GameZone's handler is there too, the module
/// keeps nothing here. Reads no file of the module.
pub fn lll_thermal_refusal(lll: &Lll, profiles: &Profiles) -> Option<support::Refusal> {
    let refusal = |reason: &str, code| support::Refusal {
        reason: reason.to_owned(),
        code,
    };
    if lll.holds_gamezone() {
        return Some(refusal(GAMEZONE_HELD_REASON, CODE_GAMEZONE_HELD));
    }
    // Without any handler there is nothing it could answer.
    (lll.bound() && !profiles.has_gamezone() && profiles.status() != Status::Missing)
        .then(|| refusal(LLL_HANDLER_ONLY_REASON, CODE_LLL_HANDLER_ONLY))
}

/// Reason for kernel-module attributes that a loaded but older module (or firmware) lacks.
pub const MODULE_TOO_OLD_REASON: &str =
    "the kernel module is too old or the firmware has no such interface";

/// Highest fan-curve level (index into the fan's 10-entry RPM table, 1-based).
pub const FAN_CURVE_MAX_LEVEL: u8 = 10;

/// Firmware values of `thermal_mode_selected` / `thermal_mode_effective` (GZ 45 / GZ 55).
pub const FW_MODE_QUIET: u32 = 1;
pub const FW_MODE_BALANCED: u32 = 2;
pub const FW_MODE_PERFORMANCE: u32 = 3;
pub const FW_MODE_CUSTOM: u32 = 255;

/// The first kernel whose drivers give a Legion its thermal modes (`lenovo-wmi-gamezone`) and
/// charging modes (`charge_types`): Linux 6.17.
pub const MODES_KERNEL: (u32, u32) = (6, 17);

/// The first kernel whose ideapad-laptop knows rapid charge: Linux 6.19.
pub const RAPID_CHARGE_KERNEL: (u32, u32) = (6, 19);

/// Name of our kernel module (`kernel/legion_control_wmi.c`), which registers the hwmon device
/// [`ids::HWMON_NAME`].
pub const KERNEL_MODULE_NAME: &str = "legion_control_wmi";

/// Attribute names inside [`paths::KBD_BACKLIGHT_DIR`].
pub const LED_BRIGHTNESS: &str = "brightness";
pub const LED_MAX_BRIGHTNESS: &str = "max_brightness";

/// Where every PCI device is listed, for finding the dGPU when it is not at [`paths::DGPU_PCI`].
const PCI_DEVICES: &str = paths::PCI_DEVICES;

/// PCI vendor IDs of the GPUs Legion and LOQ laptops ship with.
const PCI_VENDOR_NVIDIA: &str = "0x10de";
const PCI_VENDOR_AMD: &str = "0x1002";
const PCI_VENDOR_INTEL: &str = "0x8086";

/// Battery modes in display order.
const BATTERY_MODES: [BatteryMode; 3] = [
    BatteryMode::Normal,
    BatteryMode::Conservation,
    BatteryMode::Rapid,
];

/// The values listed in a power-supply `charge_types` attribute, e.g. `"[Fast] Standard Long_Life"`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChargeTypes {
    /// Every listed token, brackets removed, in kernel order.
    pub available: Vec<String>,
    /// The bracketed (active) token.
    pub active: Option<String>,
    /// Rapid charge is on underneath Conservation ([`ChargeTypes::both_on`]).
    pub both_on: bool,
    /// The answer took longer than [`LATE`], so it may be wrong: nothing is to be decided by it.
    pub late: bool,
}

/// A right answer about the charging mode takes some milliseconds. The firmware of some IdeaPads and
/// Legions has a lock for these calls that it waits a second for, and gives up then: its answer is
/// every bit set (both modes on, or Conservation) or none (Normal). It happens when many calls come
/// at once, as after the charger was connected. Others wait for as long as it takes, and what they
/// answer late is right (the 82RG, whose lock is taken for a second after the charger was connected or
/// unplugged), but nobody can tell.
const LATE: Duration = Duration::from_millis(500);

/// How many times a late answer is asked for in all, where something is to be decided by it at once
/// ([`Sysfs::charge_types_in_time`]).
const ASKS: u32 = 3;

/// What `ask` answers, and whether that took longer than [`LATE`].
fn timed<T>(ask: impl FnOnce() -> T) -> (T, bool) {
    let asked = Instant::now();
    let answer = ask();
    (answer, asked.elapsed() > LATE)
}

/// What `ask` answers, asked again while that comes late: [`ASKS`] times in all.
fn in_time(mut ask: impl FnMut() -> io::Result<ChargeTypes>) -> io::Result<ChargeTypes> {
    let mut types = ask()?;
    for _ in 1..ASKS {
        if !types.late {
            break;
        }
        types = ask()?;
    }
    Ok(types)
}

/// How often the charging types are read again while both modes are on ([`ChargeTypes::both_on`]) and
/// nothing can end it: each such read leaves an error in the kernel's log.
pub const BOTH_ON_EVERY: Duration = Duration::from_secs(60);

impl ChargeTypes {
    /// Conservation and rapid charge are both on in the firmware, which keeps a switch for each.
    /// ideapad-laptop then names no mode (`EINVAL`, with a line in the kernel's log for every read),
    /// until one is written. Conservation wins: the laptop holds its charge below full, and Linux
    /// 7.5 makes it that at its own start. Only a driver that knows rapid charge sees both, so all
    /// three modes are offered.
    pub fn both_on() -> Self {
        Self {
            both_on: true,
            ..parse_charge_types("Fast Standard [Long_Life]")
        }
    }
}

/// Parses a `charge_types` attribute. The kernel brackets the active value; a lone unbracketed
/// token (an older single-value attribute, or a fake tree after a write) counts as active too.
pub fn parse_charge_types(text: &str) -> ChargeTypes {
    let mut parsed = ChargeTypes::default();
    for token in text.split_whitespace() {
        match token.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
            Some(active) => {
                parsed.active = Some(active.to_owned());
                parsed.available.push(active.to_owned());
            }
            None => parsed.available.push(token.to_owned()),
        }
    }
    if parsed.active.is_none() && parsed.available.len() == 1 {
        parsed.active = parsed.available.first().cloned();
    }
    parsed
}

/// Parses a sysfs boolean the way `kstrtobool` does for the values ideapad and power-supply print.
pub fn parse_bool(text: &str) -> Option<bool> {
    match text.trim() {
        "1" | "y" | "Y" | "on" => Some(true),
        "0" | "n" | "N" | "off" => Some(false),
        _ => None,
    }
}

/// Parses a fan curve as the kernel prints it: "M L1 .. L10" (decimal, whitespace separated).
/// Only the shape is checked here; the kernel and the daemon validate the values.
pub fn parse_fan_curve(text: &str) -> Option<FanCurve> {
    let numbers: Vec<u8> = text
        .split_whitespace()
        .map(|t| t.parse().ok())
        .collect::<Option<_>>()?;
    let (&mode, levels) = numbers.split_first()?;
    Some(FanCurve {
        mode,
        levels: levels.try_into().ok()?,
    })
}

/// The kernel spelling of a fan curve, the inverse of [`parse_fan_curve`] (no newline).
pub fn format_fan_curve(curve: &FanCurve) -> String {
    std::iter::once(curve.mode)
        .chain(curve.levels)
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses `fan_curve_min`: exactly 10 levels.
pub fn parse_levels(text: &str) -> Option<[u8; FAN_CURVE_POINTS]> {
    let levels: Vec<u8> = text
        .split_whitespace()
        .map(|t| t.parse().ok())
        .collect::<Option<_>>()?;
    levels.try_into().ok()
}

/// Parses a `<limit>_range` attribute: "min max step" with min <= max and step >= 1.
pub fn parse_range(text: &str) -> Option<(u32, u32, u32)> {
    let mut it = text.split_whitespace().map(|t| t.parse::<u32>().ok());
    let (min, max, step) = (it.next()??, it.next()??, it.next()??);
    (it.next().is_none() && min <= max && step >= 1).then_some((min, max, step))
}

/// Maps a GZ 55 / GZ 45 value to a stock mode (custom has no stock mode).
pub fn stock_mode(fw: u32) -> Option<ThermalMode> {
    match fw {
        FW_MODE_QUIET => Some(ThermalMode::Quiet),
        FW_MODE_BALANCED => Some(ThermalMode::Balanced),
        FW_MODE_PERFORMANCE => Some(ThermalMode::Performance),
        _ => None,
    }
}

/// Major and minor of a kernel release: `"6.12.48+deb13-amd64"` is 6.12.
pub fn parse_kernel_version(release: &str) -> Option<(u32, u32)> {
    let mut numbers = release.split(|c: char| !c.is_ascii_digit());
    let major = numbers.next()?.parse().ok()?;
    let minor = numbers.next()?.parse().ok()?;
    Some((major, minor))
}

/// What a GPU is to the laptop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuKind {
    Integrated,
    Discrete,
}

/// A display controller on the PCI bus ([`Sysfs::gpus`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PciGpu {
    pub dir: PathBuf,
    /// `0x10de`, as the kernel spells it.
    pub vendor: Option<String>,
    pub kind: GpuKind,
}

/// Integrated or discrete, from the vendors and the boot display (`(vendor, boot_vga)` of every
/// display controller). NVIDIA is always discrete and Intel always integrated. The boot display
/// decides only between two AMD GPUs: it moves to the discrete one in dGPU-only mode. An AMD GPU
/// alone or next to an NVIDIA one is the processor's, next to an Intel one a graphics card.
pub fn gpu_kinds(gpus: &[(Option<&str>, bool)]) -> Vec<GpuKind> {
    let amd = gpus.iter().filter(|g| g.0 == Some(PCI_VENDOR_AMD)).count();
    let intel = gpus.iter().any(|g| g.0 == Some(PCI_VENDOR_INTEL));
    let by_boot_display = |boot_vga: bool| match boot_vga {
        true => GpuKind::Integrated,
        false => GpuKind::Discrete,
    };
    gpus.iter()
        .map(|&(vendor, boot_vga)| match vendor {
            Some(PCI_VENDOR_NVIDIA) => GpuKind::Discrete,
            Some(PCI_VENDOR_INTEL) => GpuKind::Integrated,
            Some(PCI_VENDOR_AMD) if amd > 1 => by_boot_display(boot_vga),
            Some(PCI_VENDOR_AMD) if intel => GpuKind::Discrete,
            Some(PCI_VENDOR_AMD) => GpuKind::Integrated,
            _ => by_boot_display(boot_vga),
        })
        .collect()
}

/// A view of the kernel interfaces below a root directory (`/` on a real system).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sysfs {
    root: PathBuf,
}

impl Default for Sysfs {
    fn default() -> Self {
        Self::new("/")
    }
}

impl Sysfs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root from [`SYSFS_ROOT_ENV`], or `/`.
    pub fn from_env() -> Self {
        Self::from_root_var(std::env::var_os(SYSFS_ROOT_ENV))
    }

    /// Root from a value of [`SYSFS_ROOT_ENV`]: unset or empty means `/`.
    pub fn from_root_var(value: Option<OsString>) -> Self {
        match value {
            Some(root) if !root.is_empty() => Self::new(root),
            _ => Self::default(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// True when paths resolve to the live system rather than a fake tree. The root is
    /// canonicalised first, so `/sys/..` or a symlink to `/` count as live as well. A root that
    /// cannot be resolved (it does not exist) is not live.
    pub fn is_live(&self) -> bool {
        fs::canonicalize(&self.root).is_ok_and(|root| root == Path::new("/"))
    }

    /// Resolves one of the absolute paths of [`crate::paths`] against the root.
    pub fn path(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }

    pub fn platform_profile_path(&self) -> PathBuf {
        self.path(paths::PLATFORM_PROFILE)
    }

    /// The platform-profile interface: which names the thermal modes have and where they are
    /// read and written ([`profiles`]). Calls no firmware.
    pub fn profiles(&self) -> Profiles {
        Profiles::read(self)
    }

    /// `charge_types` of the battery when the service may write it: the battery is called BAT0 or
    /// BAT1 ([`paths::BATTERY_NAMES`]).
    pub fn charge_types_path(&self) -> Option<PathBuf> {
        let dir = self.battery_dir()?;
        let name = dir.file_name()?.to_str()?;
        paths::BATTERY_NAMES
            .contains(&name)
            .then(|| dir.join(paths::CHARGE_TYPES))
    }

    /// The laptop's battery: by name the first power supply of type `Battery` that is not another
    /// device's (scope `Device`: a mouse, a phone, a game controller).
    pub fn battery_dir(&self) -> Option<PathBuf> {
        self.supply("Battery")
    }

    /// The laptop's own charger input: by name the first of type `Mains` that is not another
    /// device's.
    pub fn adapter_dir(&self) -> Option<PathBuf> {
        self.supply("Mains")
    }

    fn supply(&self, kind: &str) -> Option<PathBuf> {
        let mut dirs: Vec<PathBuf> = fs::read_dir(self.path(paths::POWER_SUPPLIES))
            .ok()?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .collect();
        dirs.sort();
        dirs.into_iter().find(|dir| {
            read_trimmed(&dir.join("type")).as_deref() == Some(kind)
                && read_trimmed(&dir.join("scope")).as_deref() != Some("Device")
        })
    }

    /// The running kernel's release (`"7.0.0-48-generic"`): `uname()` on the live system, the
    /// file of a fake tree ([`paths::KERNEL_RELEASE`]).
    pub fn kernel_release(&self) -> Option<String> {
        if self.is_live() {
            let uname = rustix::system::uname();
            uname.release().to_str().ok().map(str::to_owned)
        } else {
            read_trimmed(&self.path(paths::KERNEL_RELEASE)).filter(|r| !r.is_empty())
        }
    }

    /// This boot's ID, as [`parse_boot_id`] gives it: on the live system [`BOOT_ID_ENV`], else
    /// [`paths::BOOT_ID`] (readable outside the service's unit); the file of a fake tree.
    pub fn boot_id(&self) -> Option<String> {
        let file = || read_trimmed(&self.path(paths::BOOT_ID));
        if self.is_live() {
            let set = std::env::var(BOOT_ID_ENV).ok();
            set.as_deref()
                .and_then(parse_boot_id)
                .or_else(|| parse_boot_id(&file()?))
        } else {
            parse_boot_id(&file()?)
        }
    }

    /// GNOME's "Preserve battery health" is on: UPower's own file ([`paths::UPOWER_CHARGE_LIMIT`])
    /// holds exactly `1`, compared as UPower compares it (no newline, nothing around it). Then
    /// UPower sets Conservation (`Long_Life`) at each of its starts. A plain file, no firmware call.
    pub fn upower_charge_limit_on(&self) -> bool {
        let mut content = Vec::with_capacity(2);
        // UPower writes one character; a longer file is not one it wrote.
        fs::File::open(self.path(paths::UPOWER_CHARGE_LIMIT))
            .and_then(|file| file.take(2).read_to_end(&mut content))
            .is_ok_and(|_| content == b"1")
    }

    /// The kernel is known to be older than [`MODES_KERNEL`].
    pub fn kernel_too_old(&self) -> bool {
        self.kernel_release()
            .and_then(|release| parse_kernel_version(&release))
            .is_some_and(|version| version < MODES_KERNEL)
    }

    /// The laptop has rapid charge, and the kernel does not only because it was started without the
    /// laptop's own charger ([`CODE_RAPID_AFTER_RESTART`]), asked where it is not offered. `known`: it
    /// was offered in another boot.
    pub fn may_miss_rapid_charge(&self, known: bool) -> bool {
        let known = known || self.support().profile.is_some_and(|p| p.has_rapid_charge);
        let kernel = self.kernel_release();
        let new_enough = kernel
            .and_then(|release| parse_kernel_version(&release))
            .is_some_and(|version| version >= RAPID_CHARGE_KERNEL);
        // Another driver's `charge_types` never has it.
        let ideapad = |battery: PathBuf| battery.join(paths::IDEAPAD_EXTENSION).exists();
        known && new_enough && self.battery_dir().is_some_and(ideapad)
    }

    /// What this laptop may use ([`support`]).
    pub fn support(&self) -> Support {
        support::of(self)
    }

    pub fn ideapad_path(&self, attribute: &str) -> PathBuf {
        self.path(paths::IDEAPAD_DIR).join(attribute)
    }

    pub fn kbd_backlight_path(&self, attribute: &str) -> PathBuf {
        self.path(paths::KBD_BACKLIGHT_DIR).join(attribute)
    }

    /// Everything the daemon reports as [`Capabilities`].
    pub fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities {
            model: self.model(),
            bios_version: read_trimmed(&self.path(paths::DMI_BIOS_VERSION)).unwrap_or_default(),
            ..Capabilities::default()
        };

        let support = self.support();
        let kernel_too_old = self.kernel_too_old();
        let fan_sensors = support.module && self.our_hwmon().is_some();
        let custom_prepared = fan_sensors && self.lcw_path(paths::CUSTOM_PREPARE).is_file();
        let profiles = self.profiles();
        // Custom through lenovo-wmi-other, only where the support list allows it: GameZone's
        // `custom`, the tested CPU limits with a range that makes sense, and a CPU sensor for the
        // watchdog. Never a `current_value`.
        let mainline_tested = support.mainline_custom_limits();
        let mainline_limits: Vec<LimitRange> = match mainline_tested {
            Some(tested)
                if profiles.status() == Status::Ready
                    && profiles.has_gamezone()
                    && profiles.name(ThermalMode::Custom).is_some() =>
            {
                CustomLimit::ALL
                    .into_iter()
                    .filter(|limit| tested.contains(limit))
                    .filter_map(|limit| self.mainline_limit_range(limit))
                    .collect()
            }
            _ => Vec::new(),
        };
        let mainline_ready = !mainline_limits.is_empty() && self.cpu_package_sensor().is_some();
        let mainline_missing = || Unavailable {
            feature: Feature::ThermalMode,
            value: Some("custom".to_owned()),
            reason: MAINLINE_CUSTOM_REASON.to_owned(),
            code: CODE_NO_KERNEL_INTERFACE.to_owned(),
        };
        let lll_refusal = lll_thermal_refusal(&support.lll(), &profiles);
        match profiles.status() {
            // The module's handler is all the kernel has: in this boot, or while it is bound.
            _ if lll_refusal.is_some() => caps.unavailable.extend(
                lll_refusal
                    .iter()
                    .map(|refusal| refusal.unavailable(Feature::ThermalMode, None)),
            ),
            Status::Ready => {
                for mode in profiles.modes() {
                    if mode == ThermalMode::Custom && !custom_prepared && !mainline_ready {
                        caps.unavailable.push(if mainline_tested.is_some() {
                            mainline_missing()
                        } else {
                            Unavailable {
                                feature: Feature::ThermalMode,
                                value: Some("custom".to_owned()),
                                reason: CUSTOM_MODE_REASON.to_owned(),
                                code: CODE_UNSAFE_NOT_IMPLEMENTED.to_owned(),
                            }
                        });
                    } else {
                        caps.thermal_modes.push(mode);
                    }
                }
            }
            Status::Unreadable => caps.unavailable.push(Unavailable {
                feature: Feature::ThermalMode,
                value: None,
                reason: "the GameZone driver's list of thermal modes cannot be read".to_owned(),
                code: CODE_UNREADABLE.to_owned(),
            }),
            Status::Missing if kernel_too_old => caps.unavailable.push(too_old(
                Feature::ThermalMode,
                "this kernel has no thermal modes for Lenovo laptops (lenovo-wmi-gamezone came \
                 with Linux 6.17)",
            )),
            Status::Missing => caps.unavailable.push(missing(
                Feature::ThermalMode,
                "the kernel exposes no platform_profile interface",
            )),
        }

        self.battery_capabilities(&mut caps, kernel_too_old);

        caps.fn_lock = self.ideapad_path(paths::IDEAPAD_FN_LOCK).is_file();
        if !caps.fn_lock {
            caps.unavailable.push(missing(
                Feature::FnLock,
                "ideapad-laptop exposes no fn_lock",
            ));
        }
        caps.usb_charging = self.ideapad_path(paths::IDEAPAD_USB_CHARGING).is_file();
        if !caps.usb_charging {
            caps.unavailable.push(missing(
                Feature::UsbCharging,
                "ideapad-laptop exposes no usb_charging",
            ));
        }

        caps.keyboard_backlight_max =
            read_u32(&self.kbd_backlight_path(LED_MAX_BRIGHTNESS)).filter(|&max| max > 0);
        if caps.keyboard_backlight_max.is_none() {
            caps.unavailable.push(missing(
                Feature::KeyboardBacklight,
                "no platform::kbd_backlight LED is registered",
            ));
        }

        caps.fan_sensors = fan_sensors;
        if caps.fan_sensors {
            for (feature, attr, slot) in [
                (
                    Feature::WinKeyLock,
                    paths::WIN_KEY_LOCK,
                    &mut caps.win_key_lock,
                ),
                (
                    Feature::TouchpadLock,
                    paths::TOUCHPAD_LOCK,
                    &mut caps.touchpad_lock,
                ),
            ] {
                *slot = self.key_lock_path(attr).is_file();
                if !*slot {
                    caps.unavailable.push(missing(
                        feature,
                        "the kernel module is too old or the firmware has no GameZone interface",
                    ));
                }
            }
        }
        if caps.fan_sensors {
            self.firmware_capabilities(&mut caps, &support);
        }
        if !caps.fan_sensors && support.module {
            let reason = format!(
                "the {KERNEL_MODULE_NAME} kernel module is not loaded (no hwmon device named {})",
                ids::HWMON_NAME
            );
            for feature in [
                Feature::FanSensors,
                Feature::WinKeyLock,
                Feature::TouchpadLock,
                Feature::PanelOverdrive,
                Feature::FanFullSpeed,
                Feature::FanCurve,
                Feature::CustomLimits,
                Feature::GpuMode,
                Feature::GpuOverclock,
            ] {
                caps.unavailable.push(Unavailable {
                    feature,
                    value: None,
                    reason: reason.clone(),
                    code: CODE_DRIVER_NOT_LOADED.to_owned(),
                });
            }
        }

        // GPU modes without our module's MUX: Hybrid, after which the service puts Hybrid-Auto and
        // iGPU only.
        if support.gpu_control == GpuControl::WithoutMux {
            caps.gpu_modes = vec![GpuMode::Hybrid];
        }
        if mainline_tested.is_some() {
            if mainline_ready {
                caps.custom_limits = mainline_limits;
                caps.mainline_custom = true;
            } else {
                caps.unavailable.push(Unavailable {
                    feature: Feature::CustomLimits,
                    value: None,
                    ..mainline_missing()
                });
            }
        }
        // The module's `force` only now: the model report, which asks the support list, reads
        // nothing of it. The app reads only the load whose `force` this was.
        caps.lll_instance = support
            .lll_sensors()
            .and_then(|_| lll::unforced_instance(self));
        caps.lll_sensors = caps.lll_instance.is_some();
        support.restrict(&mut caps);
        caps
    }

    /// The charging modes: from `charge_types` of the battery, when the service may write it.
    fn battery_capabilities(&self, caps: &mut Capabilities, kernel_too_old: bool) {
        let feature = Feature::BatteryMode;
        let no_interface = |caps: &mut Capabilities| {
            caps.unavailable.push(if kernel_too_old {
                too_old(
                    feature,
                    "this kernel has no charging modes for Lenovo laptops (charge_types came \
                     with Linux 6.17)",
                )
            } else {
                missing(feature, "the battery exposes no charge_types attribute")
            });
        };
        let Some(battery) = self.battery_dir() else {
            return no_interface(caps);
        };
        let file = battery.join(paths::CHARGE_TYPES);
        let types = match self.read_charge_types(&file) {
            Ok(types) => types,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return no_interface(caps),
            Err(_) => {
                return caps.unavailable.push(Unavailable {
                    feature,
                    value: None,
                    reason: "the battery's charge_types cannot be read".to_owned(),
                    code: CODE_UNREADABLE.to_owned(),
                });
            }
        };
        if self.charge_types_path().is_none() {
            return caps.unavailable.push(Unavailable {
                feature,
                value: None,
                reason: "charging modes are used only on a battery called BAT0 or BAT1".to_owned(),
                code: support::CODE_NOT_TESTED.to_owned(),
            });
        }
        // From Linux 7.2 another driver may show it read-only.
        let writable = fs::metadata(&file).is_ok_and(|meta| meta.permissions().mode() & 0o200 != 0);
        if !writable {
            return caps.unavailable.push(missing(
                feature,
                "the kernel shows the battery's charge_types read-only",
            ));
        }
        caps.battery_modes = BATTERY_MODES
            .into_iter()
            .filter(|mode| types.available.iter().any(|t| t == mode.as_charge_type()))
            .collect();
    }

    /// Capabilities from the attributes of our kernel module (module loaded, and it
    /// knows the machine type).
    fn firmware_capabilities(&self, caps: &mut Capabilities, support: &Support) {
        let has = |attr: &str| self.lcw_path(attr).is_file();
        let mut missing_unless = |present: bool, feature: Feature| {
            if !present {
                caps.unavailable
                    .push(missing(feature, MODULE_TOO_OLD_REASON));
            }
        };

        let overdrive = has(paths::PANEL_OVERDRIVE);
        missing_unless(overdrive, Feature::PanelOverdrive);
        let full_speed = has(paths::FAN_FULLSPEED);
        missing_unless(full_speed, Feature::FanFullSpeed);
        let fan_curve = has(paths::FAN_CURVE)
            .then(|| read_trimmed(&self.lcw_path(paths::FAN_CURVE_MIN)))
            .flatten()
            .and_then(|t| parse_levels(&t))
            .map(|min_levels| FanCurveLimits {
                min_levels,
                max_level: FAN_CURVE_MAX_LEVEL,
            });
        missing_unless(fan_curve.is_some(), Feature::FanCurve);
        let limits: Vec<LimitRange> = CustomLimit::ALL
            .into_iter()
            .filter(|l| has(l.attribute()))
            .filter_map(|limit| {
                let range = self.lcw_path(&format!("{}{}", limit.attribute(), paths::RANGE_SUFFIX));
                let (min, max, step) = parse_range(&read_trimmed(&range)?)?;
                Some(LimitRange {
                    limit,
                    min,
                    max,
                    step,
                    default: None,
                })
            })
            .collect();
        missing_unless(!limits.is_empty(), Feature::CustomLimits);
        // The MUX only: iGPU only depends on the start-up helper, which the daemon checks
        // (`igpu_mode` is never used, see paths::IGPU_MODE).
        let gpu_modes = if has(paths::GPU_MUX) {
            vec![GpuMode::Hybrid, GpuMode::Dgpu]
        } else {
            Vec::new()
        };
        missing_unless(!gpu_modes.is_empty(), Feature::GpuMode);
        let oc_allowed = read_bool(&self.lcw_path(paths::GPU_OC_SUPPORTED)) == Some(true);
        let gpu_overclock = if oc_allowed {
            support
                .profile
                .and_then(|p| p.gpu_oc)
                .map(|oc| GpuOcLimits {
                    core_max_mhz: oc.core_max_mhz,
                    core_preset_mhz: oc.core_preset_mhz,
                    memory_max_mhz: oc.memory_max_mhz,
                    memory_preset_mhz: oc.memory_preset_mhz,
                })
        } else {
            None
        };
        missing_unless(gpu_overclock.is_some(), Feature::GpuOverclock);

        caps.panel_overdrive = overdrive;
        caps.fan_full_speed = full_speed;
        caps.fan_curve = fan_curve;
        caps.custom_limits = limits;
        caps.gpu_modes = gpu_modes;
        caps.gpu_overclock = gpu_overclock;
    }

    /// A full hardware [`State`] snapshot.
    pub fn state(&self) -> State {
        self.state_with(self.mode_reading(), None)
    }

    /// A snapshot with a thermal mode read before: everything else is read now. Reading the mode
    /// is a firmware call, so where nothing tells of a change it is read less often.
    /// Our kernel module's files are read only on the
    /// machine types it was tested on ([`Self::module_in_use`]). `types`: the charging types kept from
    /// a read before, while reading them again would only leave an error in the kernel's log
    /// ([`ChargeTypes::both_on`]).
    pub fn state_with(&self, mode: ModeReading, types: Option<ChargeTypes>) -> State {
        let module = self.module_in_use();
        let hwmon = if module { self.our_hwmon() } else { None };
        let (fans, temps) = match &hwmon {
            Some(dir) => (read_fans(dir), read_temps(dir)),
            None => (Vec::new(), Vec::new()),
        };
        // A file of the module's WMI device, `None` where the module is not used.
        let attr = |attr: &str| module.then(|| self.lcw_path(attr));
        let module_bool = |name: &str| attr(name).and_then(|path| read_bool(&path));
        let module_u32 = |name: &str| attr(name).and_then(|path| read_u32(&path));
        let selected = module_u32(paths::THERMAL_MODE_SELECTED);
        let effective = module_u32(paths::THERMAL_MODE_EFFECTIVE);
        let custom_active = is_custom_active(selected, effective);
        let effective_thermal_mode = if custom_active == Some(true) {
            Some(ThermalMode::Custom)
        } else {
            effective.and_then(stock_mode)
        };
        // Reading a limit runs a firmware getter; outside Custom the values mean nothing.
        let custom_limits = if custom_active == Some(true) {
            CustomLimit::ALL
                .into_iter()
                .filter_map(|limit| {
                    Some(LimitValue {
                        limit,
                        value: module_u32(limit.attribute())?,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        let fan_full_speed = module_bool(paths::FAN_FULLSPEED).or_else(|| {
            let hwmon = hwmon.as_ref()?;
            read_bool(&hwmon.join("fan_fullspeed"))
        });
        let gpu_auto = self.gpu_auto_status();
        let gpu_mode = module_bool(paths::GPU_MUX).map(|dgpu| match dgpu {
            true => GpuMode::Dgpu,
            // The MUX reads Hybrid in an iGPU-only boot too. The lock service runs only while
            // Hybrid-Auto is chosen (the choice itself is readable by root only).
            false => match self.gpu_boot_status().map(|boot| boot.applied) {
                Some(GpuBootMode::IgpuOnly) => GpuMode::IgpuOnly,
                _ if gpu_auto.is_some() => GpuMode::Auto,
                _ => GpuMode::Hybrid,
            },
        });
        let charging = types.or_else(|| self.charge_types()).unwrap_or_default();
        State {
            thermal_mode: mode.mode,
            extreme_active: mode.extreme,
            battery_mode: (charging.active.as_deref()).and_then(BatteryMode::from_charge_type),
            // Only the service knows what was chosen.
            battery_mode_waiting: None,
            battery_both_on: charging.both_on,
            battery_mode_late: charging.late,
            fn_lock: read_bool(&self.ideapad_path(paths::IDEAPAD_FN_LOCK)),
            usb_charging: read_bool(&self.ideapad_path(paths::IDEAPAD_USB_CHARGING)),
            keyboard_backlight: read_u32(&self.kbd_backlight_path(LED_BRIGHTNESS)),
            win_key_lock: module_bool(paths::WIN_KEY_LOCK),
            touchpad_lock: module_bool(paths::TOUCHPAD_LOCK),
            ac_online: self.ac_online(),
            power_source: self.power_source(),
            battery: self.battery(),
            fans,
            temps,
            dgpu: self.dgpu_power(),
            effective_thermal_mode,
            custom_active,
            ac_full_power: module_bool(paths::AC_FULL_POWER),
            panel_overdrive: module_bool(paths::PANEL_OVERDRIVE),
            fan_full_speed,
            fan_curve: attr(paths::FAN_CURVE)
                .and_then(|path| read_trimmed(&path))
                .and_then(|t| parse_fan_curve(&t)),
            custom_limits,
            // Daemon-only knowledge: filled by legion-controld.
            thermal_warning: None,
            gpu_mode,
            gpu_mode_pending: None,
            gpu_mode_unconfirmed: false,
            gpu_auto,
            gpu_overclock: None,
            gpu_overclock_applied: None,
            power_source_modes: None,
            battery_mode_restore: None,
            // Root's counter: only the service reads it (`paths::RAPL_ENERGY`).
            cpu_power_watts: None,
        }
    }

    /// The `online` of the laptop's own adapter input ([`Self::adapter_dir`]): what Custom mode
    /// through lenovo-wmi-other takes for the full-power adapter, which only our kernel module can
    /// tell (`State::ac_full_power`). Whether a USB-C charger turns it on too depends on the
    /// firmware.
    pub fn ac_online(&self) -> Option<bool> {
        self.adapter_dir()
            .and_then(|dir| read_bool(&dir.join("online")))
    }

    /// The firmware-attributes device of lenovo-wmi-other: exactly one device whose name is
    /// [`paths::WMI_OTHER_DEVICE_PREFIX`] and one of [`paths::WMI_OTHER_INSTANCES`] (the service's
    /// unit opens only their files). None, two, or another number: `None`. Lists a directory, no
    /// firmware call.
    pub fn wmi_other_dir(&self) -> Option<PathBuf> {
        let entries = fs::read_dir(self.path(paths::FIRMWARE_ATTRIBUTES_CLASS)).ok()?;
        let mut found = None;
        for entry in entries {
            // A listing that fails part way may hide a second device.
            let entry = entry.ok()?;
            let name = entry.file_name();
            let Some(number) = name
                .to_str()
                .and_then(|name| name.strip_prefix(paths::WMI_OTHER_DEVICE_PREFIX))
            else {
                continue;
            };
            if found.is_some() {
                return None;
            }
            // The kernel's "%u": one or two digits here, no leading zero.
            let decimal = (1..=2).contains(&number.len())
                && number.bytes().all(|b| b.is_ascii_digit())
                && (number == "0" || !number.starts_with('0'));
            found = Some(
                decimal
                    .then(|| number.parse::<u32>().ok())
                    .flatten()
                    .filter(|n| paths::WMI_OTHER_INSTANCES.contains(n))
                    .map(|_| entry.path()),
            );
        }
        found.flatten()
    }

    /// A file of the lenovo-wmi-other setting of `limit` ([`CustomLimit::mainline_attribute`]);
    /// `None` for a GPU limit and without the device.
    pub fn wmi_other_file(&self, limit: CustomLimit, file: &str) -> Option<PathBuf> {
        Some(self.wmi_other_setting(limit)?.join(file))
    }

    /// The directory of the lenovo-wmi-other setting of `limit`.
    fn wmi_other_setting(&self, limit: CustomLimit) -> Option<PathBuf> {
        let name = limit.mainline_attribute()?;
        Some(self.wmi_other_dir()?.join(paths::FW_ATTRIBUTES).join(name))
    }

    /// The range of a CPU limit as lenovo-wmi-other's table gives it, with the firmware's own
    /// value: an integer setting whose minimum is below its maximum, whose default lies inside on
    /// a step (a step of 0 counts as 1), and that has a `current_value`. Anything else: `None`.
    /// Reads the driver's table only, never `current_value` (a firmware call).
    pub fn mainline_limit_range(&self, limit: CustomLimit) -> Option<LimitRange> {
        let dir = self.wmi_other_setting(limit)?;
        let read = |file: &str| read_trimmed(&dir.join(file));
        if read(paths::FW_TYPE)? != paths::FW_TYPE_INTEGER {
            return None;
        }
        let number = |file: &str| read(file)?.parse::<u32>().ok();
        let min = number(paths::FW_MIN_VALUE)?;
        let max = number(paths::FW_MAX_VALUE)?;
        let default = number(paths::FW_DEFAULT_VALUE)?;
        let step = number(paths::FW_SCALAR_INCREMENT)?.max(1);
        let sane = min < max
            && (min..=max).contains(&default)
            && (default - min).is_multiple_of(step)
            && dir.join(paths::FW_CURRENT_VALUE).is_file();
        sane.then_some(LimitRange {
            limit,
            min,
            max,
            step,
            default: Some(default),
        })
    }

    /// The `tempN_input` of the CPU's package temperature ([`paths::CPU_PACKAGE_SENSORS`]): the
    /// first hwmon device by name with that channel's label. No firmware call.
    pub fn cpu_package_sensor(&self) -> Option<PathBuf> {
        let mut dirs: Vec<PathBuf> = fs::read_dir(self.path(paths::HWMON_ROOT))
            .ok()?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .collect();
        dirs.sort();
        dirs.into_iter().find_map(|dir| {
            let name = read_trimmed(&dir.join("name"))?;
            let (_, label) = paths::CPU_PACKAGE_SENSORS
                .iter()
                .find(|(chip, _)| *chip == name)?;
            channel_indices(&dir, "temp")
                .into_iter()
                .find(|i| {
                    read_trimmed(&dir.join(format!("temp{i}_label"))).as_deref() == Some(label)
                })
                .map(|i| dir.join(format!("temp{i}_input")))
        })
    }

    /// The CPU's package temperature in °C ([`Self::cpu_package_sensor`]).
    pub fn cpu_package_celsius(&self) -> Option<f64> {
        read_celsius(&self.cpu_package_sensor()?)
    }

    /// What the laptop runs on. Any charger counts, also a weak one: plugged in when a charger input
    /// (type Mains or USB, not the one of another device) reads online, on battery only when there
    /// is at least one and all of them read offline. `None` when it cannot be told; nothing may
    /// be done on a guess then.
    pub fn power_source(&self) -> Option<PowerSource> {
        let (mut offline, mut unknown) = (false, false);
        for supply in fs::read_dir(self.path(paths::POWER_SUPPLIES)).ok()? {
            let Ok(supply) = supply.map(|entry| entry.path()) else {
                unknown = true;
                continue;
            };
            let read = |attr: &str| read_trimmed(&supply.join(attr));
            let online = match read("type") {
                Some(kind) if kind == "Mains" || kind.starts_with("USB") => {
                    // The charger input of something else (a mouse dock, say).
                    if read("scope").as_deref() == Some("Device") {
                        continue;
                    }
                    read("online").and_then(|online| online.parse::<u32>().ok())
                }
                Some(_) => continue,
                None => None,
            };
            match online {
                Some(0) => offline = true,
                Some(_) => return Some(PowerSource::PluggedIn),
                // Unplugged altogether between listing and reading (a wireless mouse, say).
                None if !supply.exists() => {}
                None => unknown = true,
            }
        }
        (offline && !unknown).then_some(PowerSource::Battery)
    }

    /// The firmware runs Custom right now: `thermal_mode_selected` (GZ 45) is 255 and
    /// `thermal_mode_effective` (GZ 55) is 3. Custom armed on battery reads 255 / 2 and is not
    /// active. `None` without our kernel module's attributes, or where it is not used.
    pub fn custom_active(&self) -> Option<bool> {
        if !self.module_in_use() {
            return None;
        }
        is_custom_active(
            read_u32(&self.lcw_path(paths::THERMAL_MODE_SELECTED)),
            read_u32(&self.lcw_path(paths::THERMAL_MODE_EFFECTIVE)),
        )
    }

    /// Custom is the selected firmware mode (GZ 45 == 255), active or only armed on battery.
    pub fn custom_selected(&self) -> Option<bool> {
        if !self.module_in_use() {
            return None;
        }
        read_u32(&self.lcw_path(paths::THERMAL_MODE_SELECTED)).map(|s| s == FW_MODE_CUSTOM)
    }

    /// The full-power adapter is connected (GZ 47 == 1).
    pub fn ac_full_power(&self) -> Option<bool> {
        if !self.module_in_use() {
            return None;
        }
        read_bool(&self.lcw_path(paths::AC_FULL_POWER))
    }

    /// Our kernel module may be used on this machine type ([`support::module_known`]): only then
    /// are its files read, also when it was bound elsewhere with `force=1`. Reads DMI only.
    pub fn module_in_use(&self) -> bool {
        support::module_known(self)
    }

    /// The EC temperatures of our hwmon device in °C: (`temp1_input` CPU, `temp2_input` GPU).
    /// A channel that cannot be read is `None` (the GPU one reads ENODATA while the dGPU sleeps).
    pub fn ec_temperatures(&self) -> (Option<f64>, Option<f64>) {
        let Some(dir) = self.find_hwmon() else {
            return (None, None);
        };
        let channel = |i: u32| read_celsius(&dir.join(format!("temp{i}_input")));
        (channel(1), channel(2))
    }

    /// `"<marketing name> (<machine type>)"`, e.g. `"Legion 5 Pro 16ARH7H (82RG)"`.
    pub fn model(&self) -> String {
        let machine_type = read_trimmed(&self.path(paths::DMI_PRODUCT_NAME)).unwrap_or_default();
        let name = read_trimmed(&self.path(paths::DMI_PRODUCT_VERSION)).unwrap_or_default();
        match (name.is_empty(), machine_type.is_empty()) {
            (false, false) => format!("{name} ({machine_type})"),
            (false, true) => name,
            (true, _) => machine_type,
        }
    }

    /// A Lenovo whose DMI family names a Legion (`"Legion 5 Pro 16ARH7H"`), as the kernel's
    /// `yogafan` matches its entry for the whole family.
    pub fn legion_family(&self) -> bool {
        let dmi = |path: &str| read_trimmed(&self.path(path)).unwrap_or_default();
        dmi(paths::DMI_SYS_VENDOR) == "LENOVO" && dmi(paths::DMI_PRODUCT_FAMILY).contains("Legion")
    }

    /// DMI machine type (`product_name`), e.g. `"82RG"`.
    pub fn machine_type(&self) -> Option<String> {
        read_trimmed(&self.path(paths::DMI_PRODUCT_NAME)).filter(|s| !s.is_empty())
    }

    /// The thermal mode and whether Extreme runs: one firmware call ([`profiles`]). None while
    /// only the LenovoLegionLinux module's handler would answer ([`lll_thermal_refusal`]): its
    /// own handler would make the call.
    pub fn mode_reading(&self) -> ModeReading {
        let profiles = self.profiles();
        if lll_thermal_refusal(&Lll::detect(self), &profiles).is_some() {
            return ModeReading::default();
        }
        profiles.reading()
    }

    /// Why no thermal mode may be read now, if the LenovoLegionLinux module keeps it from being
    /// read ([`lll_thermal_refusal`]): for a reader of the mode other than [`Self::mode_reading`],
    /// such as the service's watcher of the legacy `platform_profile`. Links, names and the lists
    /// of the modes, no mode.
    pub fn lll_mode_refusal(&self) -> Option<support::Refusal> {
        lll_thermal_refusal(&Lll::detect(self), &self.profiles())
    }

    pub fn thermal_mode(&self) -> Option<ThermalMode> {
        self.mode_reading().mode
    }

    /// `charge_types` of the battery, whatever its name: what it charges in now.
    pub fn charge_types(&self) -> Option<ChargeTypes> {
        self.read_charge_types(&self.battery_dir()?.join(paths::CHARGE_TYPES))
            .ok()
    }

    /// The same where something is to be decided by it at once, and no later read can do it.
    pub fn charge_types_in_time(&self) -> Option<ChargeTypes> {
        self.read_charge_types_in_time(&self.battery_dir()?.join(paths::CHARGE_TYPES))
            .ok()
    }

    /// Reads a `charge_types` file, and again while the answer comes late. It is late in the end where
    /// the firmware is busy for longer than [`ASKS`] of them.
    pub fn read_charge_types_in_time(&self, file: &Path) -> io::Result<ChargeTypes> {
        in_time(|| self.read_charge_types(file))
    }

    /// Reads a `charge_types` file. `EINVAL` is an answer where the file is ideapad-laptop's: it
    /// has no other reason for one ([`ChargeTypes::both_on`]). Any other failure is one.
    pub fn read_charge_types(&self, file: &Path) -> io::Result<ChargeTypes> {
        let (answer, late) = timed(|| read_attr(file));
        // In a tree of files that takes no time, but on a machine that is too busy.
        #[cfg(any(test, feature = "fake-laptops"))]
        let late = match self.is_live() {
            true => late,
            false => crate::fake::is_late(file),
        };
        let types = match answer {
            Ok(text) => parse_charge_types(&text),
            Err(err) if err.raw_os_error() == Some(Errno::INVAL.raw_os_error()) => {
                match file.with_file_name(paths::IDEAPAD_EXTENSION).exists() {
                    true => ChargeTypes::both_on(),
                    false => return Err(err),
                }
            }
            Err(err) => return Err(err),
        };
        Ok(ChargeTypes { late, ..types })
    }

    /// True if a pointing device other than the built-in touchpad is connected (an external
    /// mouse), so the touchpad can be locked without leaving the user without a pointer.
    /// Each `mouseN` input handler is a pointing device; a built-in touchpad sits on I2C
    /// (`phys` "i2c-…"), so any other one is an external mouse.
    pub fn has_other_pointer(&self) -> bool {
        let Ok(entries) = fs::read_dir(self.path(paths::INPUT_CLASS)) else {
            return false;
        };
        entries.filter_map(Result::ok).any(|entry| {
            let name = entry.file_name();
            let is_mouse = name
                .to_str()
                .and_then(|n| n.strip_prefix("mouse"))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            let device = entry.path().join("device");
            let phys = read_trimmed(&device.join("phys")).unwrap_or_default();
            let dev_name = read_trimmed(&device.join("name")).unwrap_or_default();
            is_mouse
                && device.join("name").is_file()
                && !phys.starts_with("i2c-")
                && !dev_name.to_ascii_lowercase().contains("touchpad")
        })
    }

    /// A Win-key / touchpad lock attribute of our kernel module's WMI device.
    pub fn key_lock_path(&self, attr: &str) -> PathBuf {
        self.lcw_path(attr)
    }

    /// Any attribute of our kernel module's WMI device ([`paths::LCW_WMI_DIR`]).
    pub fn lcw_path(&self, attr: &str) -> PathBuf {
        self.path(paths::LCW_WMI_DIR).join(attr)
    }

    /// The hwmon directory exported by our kernel module, found by its `name` attribute; `None`
    /// where the module is not used ([`Self::module_in_use`]), even if it is bound there.
    pub fn find_hwmon(&self) -> Option<PathBuf> {
        if !self.module_in_use() {
            return None;
        }
        self.our_hwmon()
    }

    /// Our kernel module shows a sign of being bound, whether or not it is used here: it is
    /// loaded, its hwmon device is there, or its WMI device has a driver (any driver there counts,
    /// whatever its name: that fails closed). Links and names only.
    pub fn our_module_present(&self) -> bool {
        fs::symlink_metadata(self.path(paths::SYS_MODULE).join(KERNEL_MODULE_NAME)).is_ok()
            || fs::symlink_metadata(self.path(paths::LCW_WMI_DIR).join("driver")).is_ok()
            || self.our_hwmon().is_some()
    }

    /// [`Self::find_hwmon`] without asking whether the module is used here.
    fn our_hwmon(&self) -> Option<PathBuf> {
        let mut dirs: Vec<PathBuf> = fs::read_dir(self.path(paths::HWMON_ROOT))
            .ok()?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .collect();
        dirs.sort();
        dirs.into_iter()
            .find(|dir| read_trimmed(&dir.join("name")).as_deref() == Some(ids::HWMON_NAME))
    }

    pub fn battery(&self) -> BatteryInfo {
        let Some(dir) = self.battery_dir() else {
            return BatteryInfo::default();
        };
        let num = |name: &str| read_trimmed(&dir.join(name)).and_then(|s| s.parse::<i64>().ok());
        let ratio = |full: &str, design: &str| match (num(full), num(design)) {
            (Some(full), Some(design)) if design > 0 => Some(full as f64 / design as f64 * 100.0),
            _ => None,
        };

        // power_now is in µW; batteries that only report current use current_now (µA) × voltage_now (µV).
        let power_watts = num("power_now")
            .map(|uw| uw as f64 / 1e6)
            .or_else(|| Some(num("current_now")? as f64 * num("voltage_now")? as f64 / 1e12))
            .map(|w| round1(w.abs()));

        BatteryInfo {
            percent: num("capacity").and_then(|v| u32::try_from(v).ok()),
            status: read_trimmed(&dir.join("status")).filter(|s| !s.is_empty()),
            cycle_count: num("cycle_count").and_then(|v| u32::try_from(v).ok()),
            health_percent: ratio("energy_full", "energy_full_design")
                .or_else(|| ratio("charge_full", "charge_full_design"))
                .map(round1),
            power_watts,
        }
    }

    /// dGPU power as seen by PCI runtime PM. Never touches the GPU itself (no NVML, no config
    /// reads): `class`, `vendor`, `boot_vga` and `power_state` are cached by the PCI core.
    ///
    /// A missing dGPU is [`DgpuPower::Off`] only on the tested machine types, which are known to
    /// have one ([`support::dgpu_known`]); elsewhere there may be none, so the state is
    /// [`DgpuPower::Unknown`]. A device with no driver bound in D3cold is Off as well:
    /// in iGPU-only mode the NVIDIA driver never loads, and once the root port above the GPU
    /// suspends, its power resource cuts the GPU's rails.
    pub fn dgpu_power(&self) -> DgpuPower {
        let Some(dev) = self.dgpu_device() else {
            let known_model = self
                .machine_type()
                .is_some_and(|mt| support::dgpu_known(&mt));
            return if known_model {
                DgpuPower::Off
            } else {
                DgpuPower::Unknown
            };
        };
        let driverless = fs::symlink_metadata(dev.join("driver")).is_err();
        if driverless && read_trimmed(&dev.join("power_state")).as_deref() == Some("D3cold") {
            return DgpuPower::Off;
        }
        match read_trimmed(&dev.join("power/runtime_status")).as_deref() {
            Some("active") => DgpuPower::Active,
            Some("suspended") => DgpuPower::Suspended,
            _ => DgpuPower::Unknown,
        }
    }

    /// What `legion-control-gpu-boot.service` decided for the running boot
    /// ([`paths::GPU_BOOT_STATUS`]); `None` when it did not run, or the file is not one it wrote.
    /// Without a readable status, its modprobe file ([`paths::GPU_BOOT_MODPROBE`]) still means
    /// iGPU only: the helper writes it just before the status, so a status write that failed
    /// (or a helper stopped in between) left the NVIDIA driver blocked for this boot.
    pub fn gpu_boot_status(&self) -> Option<GpuBootStatus> {
        let written = read_trimmed(&self.path(paths::GPU_BOOT_STATUS))
            .and_then(|text| serde_json::from_str::<GpuBootStatus>(&text).ok())
            .filter(|s| s.version == GpuBootStatus::VERSION);
        written.or_else(|| {
            fs::symlink_metadata(self.path(paths::GPU_BOOT_MODPROBE))
                .is_ok()
                .then_some(GpuBootStatus {
                    version: GpuBootStatus::VERSION,
                    requested: GpuBootMode::IgpuOnly,
                    applied: GpuBootMode::IgpuOnly,
                    reason: None,
                })
        })
    }

    /// What Hybrid-Auto's lock service is doing ([`paths::GPU_AUTO_STATUS`]); `None` while it does
    /// not run, or when the file is not one it wrote.
    pub fn gpu_auto_status(&self) -> Option<GpuAutoStatus> {
        read_trimmed(&self.path(paths::GPU_AUTO_STATUS))
            .and_then(|text| serde_json::from_str::<GpuAutoStatus>(&text).ok())
            .filter(|s| s.version == GpuAutoStatus::VERSION)
    }

    /// The PCI device directory of the discrete GPU, if one is present: an NVIDIA GPU wherever it
    /// sits (at 02:00.0 on some models, where 01:00.0 may be an NVMe drive), else what
    /// [`gpu_kinds`] calls discrete.
    pub fn dgpu_device(&self) -> Option<PathBuf> {
        // Where the tested machine types have it: nothing to list (read every second).
        let known = self.path(paths::DGPU_PCI);
        if is_display_controller(&known)
            && read_trimmed(&known.join("vendor")).as_deref() == Some(PCI_VENDOR_NVIDIA)
        {
            return Some(known);
        }
        let gpus = self.gpus();
        let nvidia = gpus
            .iter()
            .find(|gpu| gpu.vendor.as_deref() == Some(PCI_VENDOR_NVIDIA));
        nvidia
            .or_else(|| gpus.iter().find(|gpu| gpu.kind == GpuKind::Discrete))
            .map(|gpu| gpu.dir.clone())
    }

    /// Every display controller on the PCI bus, by address, with what it is ([`gpu_kinds`]).
    /// Reads only what the PCI core caches (`class`, `vendor`, `boot_vga`), so no GPU wakes.
    pub fn gpus(&self) -> Vec<PciGpu> {
        let Ok(entries) = fs::read_dir(self.path(PCI_DEVICES)) else {
            return Vec::new();
        };
        let mut devices: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|dev| is_display_controller(dev))
            .collect();
        devices.sort();
        let facts: Vec<(Option<String>, bool)> = devices
            .iter()
            .map(|dev| {
                (
                    read_trimmed(&dev.join("vendor")),
                    read_trimmed(&dev.join("boot_vga")).as_deref() == Some("1"),
                )
            })
            .collect();
        let borrowed: Vec<(Option<&str>, bool)> =
            facts.iter().map(|(v, b)| (v.as_deref(), *b)).collect();
        let kinds = gpu_kinds(&borrowed);
        devices
            .into_iter()
            .zip(facts)
            .zip(kinds)
            .map(|((dir, (vendor, _)), kind)| PciGpu { dir, vendor, kind })
            .collect()
    }
}

/// Custom is active when GZ 45 reads 255 and GZ 55 reads 3 (custom armed on battery: 255 / 2).
fn is_custom_active(selected: Option<u32>, effective: Option<u32>) -> Option<bool> {
    Some(selected? == FW_MODE_CUSTOM && effective? == FW_MODE_PERFORMANCE)
}

/// PCI base class 0x03: VGA, 3D or other display controller.
fn is_display_controller(dev: &Path) -> bool {
    read_trimmed(&dev.join("class")).is_some_and(|class| class.starts_with("0x03"))
}

fn too_old(feature: Feature, reason: &str) -> Unavailable {
    Unavailable {
        feature,
        value: None,
        reason: reason.to_owned(),
        code: CODE_KERNEL_TOO_OLD.to_owned(),
    }
}

fn missing(feature: Feature, reason: &str) -> Unavailable {
    Unavailable {
        feature,
        value: None,
        reason: reason.to_owned(),
        code: CODE_NO_KERNEL_INTERFACE.to_owned(),
    }
}

/// A boot ID as systemd's `%b` writes it (32 hex digits) or as the kernel's file has it (a UUID
/// with dashes), in the first form, in lower case. Anything else, and all zeros, is none.
pub fn parse_boot_id(text: &str) -> Option<String> {
    let text = text.trim();
    let dashes = [8, 13, 18, 23];
    let hex: String = match text.len() {
        32 => text.to_owned(),
        36 if dashes.iter().all(|&i| text.as_bytes()[i] == b'-') => {
            text.chars().filter(|&c| c != '-').collect()
        }
        _ => return None,
    };
    let valid = hex.len() == 32
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
        && hex.bytes().any(|b| b != b'0');
    valid.then(|| hex.to_ascii_lowercase())
}

/// Reads a whole attribute and trims the trailing newline / whitespace.
pub fn read_trimmed(path: &Path) -> Option<String> {
    read_attr(path).ok().map(|s| s.trim().to_owned())
}

/// Like [`read_trimmed`] but keeps the I/O error, for callers that must report it.
pub fn read_attr(path: &Path) -> io::Result<String> {
    let text = fs::read_to_string(path)?;
    #[cfg(any(test, feature = "fake-laptops"))]
    if text == crate::fake::EINVAL {
        return Err(Errno::INVAL.into());
    }
    Ok(text)
}

pub fn read_u32(path: &Path) -> Option<u32> {
    read_trimmed(path)?.parse().ok()
}

pub fn read_bool(path: &Path) -> Option<bool> {
    parse_bool(&read_trimmed(path)?)
}

/// A hwmon `temp*_input` (millidegrees Celsius) in °C.
fn read_celsius(path: &Path) -> Option<f64> {
    let milli: i64 = read_trimmed(path)?.parse().ok()?;
    Some(milli as f64 / 1000.0)
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// Indices of `<prefix><N>_input` attributes in a hwmon directory, ascending.
fn channel_indices(dir: &Path, prefix: &str) -> Vec<u32> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut indices: Vec<u32> = entries
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.strip_prefix(prefix)?
                .strip_suffix("_input")?
                .parse()
                .ok()
        })
        .collect();
    indices.sort_unstable();
    indices
}

fn channel_label(dir: &Path, prefix: &str, index: u32, default: &str) -> String {
    read_trimmed(&dir.join(format!("{prefix}{index}_label")))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

/// Fan channels of our hwmon device. Channel 1 is the CPU-side fan, 2 the GPU-side fan.
fn read_fans(dir: &Path) -> Vec<FanReading> {
    channel_indices(dir, "fan")
        .into_iter()
        .filter_map(|i| {
            let rpm = read_u32(&dir.join(format!("fan{i}_input")))?;
            let default = match i {
                1 => "CPU fan".to_owned(),
                2 => "GPU fan".to_owned(),
                _ => format!("Fan {i}"),
            };
            Some(FanReading {
                label: channel_label(dir, "fan", i, &default),
                rpm,
            })
        })
        .collect()
}

/// Temperature channels (millidegrees Celsius). Channel 1 is the EC CPU sensor, 2 the EC GPU sensor.
fn read_temps(dir: &Path) -> Vec<TempReading> {
    channel_indices(dir, "temp")
        .into_iter()
        .filter_map(|i| {
            let celsius = read_celsius(&dir.join(format!("temp{i}_input")))?;
            let default = match i {
                1 => "CPU".to_owned(),
                2 => "GPU".to_owned(),
                _ => format!("Sensor {i}"),
            };
            Some(TempReading {
                label: channel_label(dir, "temp", i, &default),
                celsius,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A throw-away directory tree that mirrors the 82RG sysfs layout with plain files.
    struct FakeTree {
        root: PathBuf,
    }

    impl FakeTree {
        fn empty() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let root = std::env::temp_dir().join(format!(
                "legion-control-read-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        /// The reference laptop (the fake laptop `82rg`) without our kernel module.
        fn legion_82rg() -> Self {
            let tree = Self::empty();
            crate::fake::Model::named("82rg")
                .unwrap()
                .build(&tree.root)
                .unwrap();
            tree.remove(paths::LCW_WMI_DIR);
            tree.remove(&format!("{}/hwmon11", paths::HWMON_ROOT));
            tree
        }

        fn put(&self, absolute: &str, contents: &str) {
            let path = self.sysfs().path(absolute);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        fn remove(&self, absolute: &str) {
            let path = self.sysfs().path(absolute);
            if path.is_dir() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }

        fn add_legion_hwmon(&self) {
            let hw = format!("{}/hwmon11", paths::HWMON_ROOT);
            self.put(&format!("{hw}/name"), "legion_control\n");
            self.put(&format!("{hw}/fan1_input"), "1900\n");
            self.put(&format!("{hw}/fan2_input"), "2100\n");
            self.put(&format!("{hw}/temp1_input"), "62000\n");
            self.put(&format!("{hw}/temp2_input"), "0\n");
            self.put(&format!("{hw}/temp2_label"), "GPU (EC)\n");
            self.put(&format!("{}/win_key_lock", paths::LCW_WMI_DIR), "0\n");
            self.put(&format!("{}/touchpad_lock", paths::LCW_WMI_DIR), "1\n");
        }

        /// The attributes of our kernel module, in Custom mode.
        fn add_module_attributes(&self) {
            let dir = paths::LCW_WMI_DIR;
            for (attr, value) in [
                (paths::THERMAL_MODE_SELECTED, "255"),
                (paths::THERMAL_MODE_EFFECTIVE, "3"),
                (paths::AC_FULL_POWER, "1"),
                (paths::PANEL_OVERDRIVE, "1"),
                (paths::FAN_FULLSPEED, "0"),
                (paths::FAN_CURVE, "2 1 2 3 4 5 6 7 8 9 9"),
                (paths::FAN_CURVE_MIN, "1 2 3 4 5 6 7 8 9 9"),
                (paths::CUSTOM_PREPARE, ""),
                (paths::PPT_PL1_SPL, "85"),
                ("ppt_pl1_spl_range", "15 90 1"),
                (paths::GPU_CTGP, "10"),
                ("gpu_ctgp_range", "0 10 5"),
                (paths::GPU_MUX, "0"),
                (paths::IGPU_MODE, "0"),
                (paths::DGPU_NOTIFY, ""),
                (paths::GPU_OC_SUPPORTED, "1"),
            ] {
                self.put(&format!("{dir}/{attr}"), &format!("{value}\n"));
            }
        }

        fn sysfs(&self) -> Sysfs {
            Sysfs::new(&self.root)
        }
    }

    #[test]
    fn kernel_module_attributes() {
        let tree = FakeTree::legion_82rg();
        tree.add_legion_hwmon();
        tree.add_module_attributes();
        let sysfs = tree.sysfs();
        let caps = sysfs.capabilities();
        assert!(caps.thermal_modes.contains(&ThermalMode::Custom));
        assert!(caps.panel_overdrive && caps.fan_full_speed);
        assert_eq!(
            caps.fan_curve.map(|c| c.min_levels),
            Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 9])
        );
        assert_eq!(
            caps.custom_limits,
            [
                LimitRange {
                    limit: CustomLimit::CpuLongTerm,
                    min: 15,
                    max: 90,
                    step: 1,
                    default: None,
                },
                LimitRange {
                    limit: CustomLimit::GpuCtgp,
                    min: 0,
                    max: 10,
                    step: 5,
                    default: None,
                },
            ]
        );
        // iGPU only is added by the daemon (start-up helper), never from `igpu_mode`.
        assert_eq!(caps.gpu_modes, [GpuMode::Hybrid, GpuMode::Dgpu]);
        assert_eq!(caps.gpu_overclock.map(|oc| oc.core_max_mhz), Some(150));
        assert!(caps.unavailable.is_empty(), "{:?}", caps.unavailable);

        let state = sysfs.state();
        assert_eq!(state.custom_active, Some(true));
        assert_eq!(state.effective_thermal_mode, Some(ThermalMode::Custom));
        assert_eq!(state.ac_full_power, Some(true));
        assert_eq!(state.panel_overdrive, Some(true));
        assert_eq!(state.fan_full_speed, Some(false));
        assert_eq!(
            state.fan_curve,
            Some(FanCurve {
                mode: 2,
                levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9]
            })
        );
        assert_eq!(state.custom_limits.len(), 2);
        assert_eq!(state.gpu_mode, Some(GpuMode::Hybrid));

        // Performance held back on battery: selected 3, effective 2; limits are not read.
        tree.put(
            &format!("{}/thermal_mode_selected", paths::LCW_WMI_DIR),
            "3\n",
        );
        tree.put(
            &format!("{}/thermal_mode_effective", paths::LCW_WMI_DIR),
            "2\n",
        );
        let state = sysfs.state();
        assert_eq!(state.custom_active, Some(false));
        assert_eq!(state.effective_thermal_mode, Some(ThermalMode::Balanced));
        assert!(state.custom_limits.is_empty());
    }

    #[test]
    fn custom_status_ac_class_and_ec_temperatures() {
        let tree = FakeTree::legion_82rg();
        let sysfs = tree.sysfs();
        // Without our module nothing is known.
        assert_eq!(sysfs.custom_active(), None);
        assert_eq!(sysfs.custom_selected(), None);
        assert_eq!(sysfs.ac_full_power(), None);
        assert_eq!(sysfs.ec_temperatures(), (None, None));

        tree.add_legion_hwmon();
        tree.add_module_attributes();
        assert_eq!(sysfs.custom_active(), Some(true));
        assert_eq!(sysfs.custom_selected(), Some(true));
        assert_eq!(sysfs.ac_full_power(), Some(true));
        assert_eq!(sysfs.ec_temperatures(), (Some(62.0), Some(0.0)));

        // Armed on battery: selected, not active.
        let dir = paths::LCW_WMI_DIR;
        tree.put(&format!("{dir}/thermal_mode_effective"), "2\n");
        tree.put(&format!("{dir}/ac_full_power"), "0\n");
        assert_eq!(sysfs.custom_active(), Some(false));
        assert_eq!(sysfs.custom_selected(), Some(true));
        assert_eq!(sysfs.ac_full_power(), Some(false));
        tree.put(&format!("{dir}/thermal_mode_selected"), "2\n");
        assert_eq!(sysfs.custom_selected(), Some(false));

        // The GPU sensor has no reading while the dGPU sleeps (ENODATA): an unreadable file.
        let hw = format!("{}/hwmon11", paths::HWMON_ROOT);
        tree.remove(&format!("{hw}/temp2_input"));
        tree.put(&format!("{hw}/temp1_input"), "95500\n");
        assert_eq!(sysfs.ec_temperatures(), (Some(95.5), None));
    }

    #[test]
    fn fan_curve_and_range_parsing() {
        let curve = parse_fan_curve("2 1 2 3 4 5 6 7 8 9 10\n").unwrap();
        assert_eq!(curve.mode, 2);
        assert_eq!(format_fan_curve(&curve), "2 1 2 3 4 5 6 7 8 9 10");
        assert_eq!(parse_fan_curve("2 1 2 3"), None);
        assert_eq!(parse_fan_curve("2 1 2 3 4 5 6 7 8 9 10 11"), None);
        assert_eq!(parse_fan_curve("2 1 2 3 4 5 6 7 8 9 x"), None);
        assert_eq!(parse_fan_curve(""), None);
        assert_eq!(parse_range("15 90 1\n"), Some((15, 90, 1)));
        assert_eq!(parse_range("90 15 1"), None);
        assert_eq!(parse_range("0 10 0"), None);
        assert_eq!(parse_range("0 10 5 1"), None);
        assert_eq!(
            parse_levels("1 2 3 4 5 6 7 8 9 9"),
            Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 9])
        );
    }

    impl Drop for FakeTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn an_answer_that_takes_too_long_is_late() {
        assert_eq!(timed(|| "Standard"), ("Standard", false));
        let busy = || {
            std::thread::sleep(LATE + Duration::from_millis(20));
            "Standard"
        };
        assert_eq!(timed(busy), ("Standard", true));
        // The firmware gives up after a second, and answers right in some milliseconds.
        assert!((Duration::from_millis(100)..Duration::from_millis(900)).contains(&LATE));
    }

    /// Asked again until an answer comes in time, and no longer; but not for ever.
    #[test]
    fn a_late_answer_is_asked_for_again() {
        for (busy, asks, late) in [(0, 1, false), (1, 2, false), (2, 3, false), (9, 3, true)] {
            let mut asked = 0;
            let types = in_time(|| {
                asked += 1;
                Ok(ChargeTypes {
                    late: asked <= busy,
                    ..parse_charge_types("[Standard]")
                })
            });
            assert_eq!((asked, types.unwrap().late), (asks, late), "{busy}");
        }
        // A failure is one, late or not.
        let mut asked = 0;
        let failed = in_time(|| {
            asked += 1;
            Err(Errno::IO.into())
        });
        assert!(failed.is_err() && asked == 1);
    }

    #[test]
    fn charge_types_parsing() {
        let parsed = parse_charge_types("[Fast] Standard Long_Life\n");
        assert_eq!(parsed.available, ["Fast", "Standard", "Long_Life"]);
        assert_eq!(parsed.active.as_deref(), Some("Fast"));

        let parsed = parse_charge_types("Fast Standard [Long_Life]");
        assert_eq!(parsed.active.as_deref(), Some("Long_Life"));

        assert_eq!(
            parse_charge_types("Long_Life\n").active.as_deref(),
            Some("Long_Life")
        );
        assert_eq!(parse_charge_types("Fast Standard").active, None);
        assert_eq!(parse_charge_types(""), ChargeTypes::default());
    }

    #[test]
    fn profile_names_prefer_canonical_names() {
        let tree = FakeTree::legion_82rg();
        tree.remove(paths::PLATFORM_PROFILE_CLASS);
        tree.put(
            paths::PLATFORM_PROFILE_CHOICES,
            "low-power quiet balanced\n",
        );
        assert_eq!(
            tree.sysfs().profiles().name(ThermalMode::Quiet),
            Some("low-power")
        );
        tree.put(paths::PLATFORM_PROFILE_CHOICES, "quiet balanced\n");
        let profiles = tree.sysfs().profiles();
        assert_eq!(profiles.name(ThermalMode::Quiet), Some("quiet"));
        assert_eq!(profiles.name(ThermalMode::Performance), None);
        tree.put(paths::PLATFORM_PROFILE, "quiet\n");
        assert_eq!(tree.sysfs().thermal_mode(), Some(ThermalMode::Quiet));
    }

    use crate::fake::{FakeLaptop, Model};
    use crate::profiles::ModeReading;
    use ThermalMode::{Balanced, Custom, Performance, Quiet};

    const QBP: &[ThermalMode] = &[Quiet, Balanced, Performance];
    const QBPC: &[ThermalMode] = &[Quiet, Balanced, Performance, Custom];

    /// A fake laptop: its name, the modes it offers, the name of Performance and Extreme's name.
    type Tree = (
        &'static str,
        &'static [ThermalMode],
        Option<&'static str>,
        Option<&'static str>,
    );

    /// Every fake laptop. Custom needs our kernel module and the tested configuration
    /// ([`crate::support`]), or a machine type whose owner tested it through lenovo-wmi-other.
    const TREES: [Tree; 22] = [
        ("82rg", QBPC, Some("performance"), None),
        ("82rg-gpu-missing", QBP, Some("performance"), None),
        ("82rg-other-bios", QBP, Some("performance"), None),
        ("82rg-rtx3060", QBP, Some("performance"), None),
        (
            "82wm-linux-7.3",
            QBP,
            Some("performance"),
            Some("max-power"),
        ),
        (
            "82wq-linux-7.0",
            QBP,
            Some("performance"),
            Some("max-power"),
        ),
        ("83f5", QBP, Some("performance"), Some("max-power")),
        (
            "83f5-linux-7.2",
            QBP,
            Some("performance"),
            Some("max-power"),
        ),
        (
            "83ky-linux-6.17",
            QBP,
            Some("balanced-performance"),
            Some("performance"),
        ),
        (
            "83lu-linux-7.3",
            QBP,
            Some("performance"),
            Some("max-power"),
        ),
        (
            "83nn-linux-7.2",
            QBP,
            Some("performance"),
            Some("max-power"),
        ),
        ("linux-6.12", &[], None, None),
        (
            "lll-0.0.20-6.18",
            QBP,
            Some("balanced-performance"),
            Some("performance"),
        ),
        // Loaded but not bound: the 82RG as without it.
        ("lll-0.0.20-7.0-unbound", QBPC, Some("performance"), None),
        // Its legion_wmi holds GameZone's WMI device: no mode, and none is read.
        ("lll-0.1.11-7.0", &[], Some("performance"), None),
        (
            "lll-0.1.11-7.3-83n2",
            QBP,
            Some("performance"),
            Some("max-power"),
        ),
        ("loq-bat1", QBP, Some("performance"), None),
        (
            "mainline-tested",
            QBPC,
            Some("performance"),
            Some("max-power"),
        ),
        (
            "mainline-tested-6.17",
            QBPC,
            Some("balanced-performance"),
            Some("performance"),
        ),
        ("no-dgpu", QBP, Some("performance"), None),
        (
            "two-handlers-6.18",
            QBP,
            Some("balanced-performance"),
            Some("performance"),
        ),
        (
            "wmi-other-battery-7.2",
            QBP,
            Some("performance"),
            Some("max-power"),
        ),
    ];

    #[test]
    fn every_fake_laptop_reads_its_thermal_mode() {
        let names: Vec<&str> = TREES.iter().map(|tree| tree.0).collect();
        assert_eq!(names, Model::names(), "a row for every model");
        for (name, modes, performance, extreme) in TREES {
            let laptop = FakeLaptop::new(name);
            let sysfs = laptop.sysfs();
            assert_eq!(sysfs.capabilities().thermal_modes, modes, "{name}");
            let profiles = sysfs.profiles();
            assert_eq!(profiles.name(Performance), performance, "{name}");
            let read = profiles.read_path();
            let held = Lll::detect(sysfs).holds_gamezone();
            for &mode in ThermalMode::ALL
                .iter()
                .filter(|m| profiles.name(**m).is_some())
            {
                fs::write(&read, profiles.name(mode).unwrap()).unwrap();
                let reading = ModeReading {
                    mode: (!held).then_some(mode),
                    extreme: false,
                };
                assert_eq!(sysfs.mode_reading(), reading, "{name} {mode:?}");
                let state = sysfs.state();
                assert_eq!(ModeReading::of(&state), reading, "{name} {mode:?}");
            }
            if let Some(extreme) = extreme {
                fs::write(&read, extreme).unwrap();
                let state = sysfs.state();
                assert_eq!((state.thermal_mode, state.extreme_active), (None, true));
            }
            // A name nobody knows is no mode, and no Extreme.
            if profiles.status() == crate::profiles::Status::Ready {
                fs::write(&read, "cool").unwrap();
                assert_eq!(sysfs.mode_reading(), ModeReading::default(), "{name}");
            }
        }
    }

    /// Our kernel module bound with `force=1` on a model it was not tested on: its files are
    /// there, and none of them is read (each read is a firmware call). On the 82RG the same files
    /// are read.
    #[test]
    fn the_module_is_not_read_where_it_was_not_tested() {
        for name in Model::names() {
            let laptop = FakeLaptop::new(&name);
            laptop.bind_our_module();
            let sysfs = laptop.sysfs();
            assert!(sysfs.lcw_path(paths::GPU_MUX).is_file(), "{name}");
            let tested = sysfs.machine_type().as_deref() == Some("82RG");
            assert_eq!(sysfs.module_in_use(), tested, "{name}");
            assert_eq!(sysfs.find_hwmon().is_some(), tested, "{name}");
            let state = sysfs.state();
            let read = [
                state.win_key_lock.is_some(),
                state.touchpad_lock.is_some(),
                state.custom_active.is_some(),
                state.effective_thermal_mode.is_some(),
                state.ac_full_power.is_some(),
                state.panel_overdrive.is_some(),
                state.fan_full_speed.is_some(),
                state.gpu_mode.is_some(),
                !state.fans.is_empty(),
                !state.temps.is_empty(),
                sysfs.custom_active().is_some(),
                sysfs.custom_selected().is_some(),
                sysfs.ac_full_power().is_some(),
                sysfs.ec_temperatures().0.is_some(),
            ];
            assert_eq!(read, [tested; 14], "{name}");
            if !tested {
                assert_eq!(state.fan_curve, None, "{name}");
                assert!(!sysfs.capabilities().fan_sensors, "{name}");
            }
        }
    }

    #[test]
    fn an_unreadable_gamezone_list_offers_nothing() {
        for (name, ..) in TREES {
            let laptop = FakeLaptop::new(name);
            let Some(dir) = gamezone_dir(laptop.sysfs()) else {
                continue;
            };
            laptop.unreadable(&format!("{dir}/choices"));
            let caps = laptop.sysfs().capabilities();
            assert!(caps.thermal_modes.is_empty(), "{name}");
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == Feature::ThermalMode)
                .unwrap();
            assert_eq!(entry.code, CODE_UNREADABLE, "{name}");
            // Nor can the mode be told.
            assert_eq!(
                laptop.sysfs().mode_reading(),
                ModeReading::default(),
                "{name}"
            );
        }
    }

    /// The GameZone handler's directory as an absolute path of the tree.
    fn gamezone_dir(sysfs: &Sysfs) -> Option<String> {
        let class = sysfs.path(paths::PLATFORM_PROFILE_CLASS);
        let mut dirs: Vec<_> = fs::read_dir(&class).ok()?.flatten().collect();
        dirs.sort_by_key(|d| d.file_name());
        dirs.into_iter().find_map(|dir| {
            let name = read_trimmed(&dir.path().join("name"))?;
            (name == paths::GAMEZONE_PROFILE_HANDLER).then(|| {
                format!(
                    "{}/{}",
                    paths::PLATFORM_PROFILE_CLASS,
                    dir.file_name().to_string_lossy()
                )
            })
        })
    }

    #[test]
    fn the_mode_comes_from_gamezone_while_the_handlers_disagree() {
        // The legacy file reads `custom` then (drivers/acpi/platform_profile.c).
        for name in ["two-handlers-6.18", "lll-0.0.20-6.18"] {
            let laptop = FakeLaptop::new(name);
            let dir = gamezone_dir(laptop.sysfs()).unwrap();
            laptop.put(&format!("{dir}/profile"), "balanced-performance\n");
            laptop.remove(paths::PLATFORM_PROFILE);
            laptop.put(paths::PLATFORM_PROFILE, "custom\n");
            assert_eq!(laptop.sysfs().thermal_mode(), Some(Performance), "{name}");
        }
    }

    #[test]
    fn capabilities_of_the_reference_laptop() {
        let tree = FakeTree::legion_82rg();
        let caps = tree.sysfs().capabilities();

        assert_eq!(caps.model, "Legion 5 Pro 16ARH7H (82RG)");
        assert_eq!(caps.bios_version, "JUCN68WW");
        assert_eq!(
            caps.thermal_modes,
            [
                ThermalMode::Quiet,
                ThermalMode::Balanced,
                ThermalMode::Performance
            ]
        );
        assert_eq!(
            caps.battery_modes,
            [
                BatteryMode::Normal,
                BatteryMode::Conservation,
                BatteryMode::Rapid
            ]
        );
        assert!(caps.fn_lock && caps.usb_charging);
        assert_eq!(caps.keyboard_backlight_max, Some(2));
        assert!(!caps.fan_sensors);

        let custom = caps
            .unavailable
            .iter()
            .find(|u| u.feature == Feature::ThermalMode)
            .expect("custom mode must be reported");
        assert_eq!(custom.value.as_deref(), Some("custom"));
        assert_eq!(custom.code, CODE_UNSAFE_NOT_IMPLEMENTED);

        let fans = caps
            .unavailable
            .iter()
            .find(|u| u.feature == Feature::FanSensors)
            .unwrap();
        assert_eq!(fans.code, CODE_DRIVER_NOT_LOADED);
        assert!(!caps.win_key_lock && !caps.touchpad_lock);
        for feature in [Feature::WinKeyLock, Feature::TouchpadLock] {
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == feature)
                .unwrap();
            assert_eq!(entry.code, CODE_DRIVER_NOT_LOADED, "{feature:?}");
        }
        // Custom, the sensors, both locks and the six firmware features.
        assert_eq!(caps.unavailable.len(), 10, "{:?}", caps.unavailable);
    }

    #[test]
    fn key_locks_come_from_the_kernel_module() {
        let tree = FakeTree::legion_82rg();
        tree.add_legion_hwmon();
        let sysfs = tree.sysfs();
        let caps = sysfs.capabilities();
        assert!(caps.win_key_lock && caps.touchpad_lock);
        assert!(
            !caps
                .unavailable
                .iter()
                .any(|u| matches!(u.feature, Feature::WinKeyLock | Feature::TouchpadLock))
        );
        let state = sysfs.state();
        assert_eq!(state.win_key_lock, Some(false));
        assert_eq!(state.touchpad_lock, Some(true));
        assert!(sysfs.key_lock_path(paths::WIN_KEY_LOCK).is_file());

        // A module from before the locks: no attributes, reported as missing.
        tree.remove(&format!("{}/win_key_lock", paths::LCW_WMI_DIR));
        tree.remove(&format!("{}/touchpad_lock", paths::LCW_WMI_DIR));
        let caps = sysfs.capabilities();
        assert!(caps.fan_sensors && !caps.win_key_lock && !caps.touchpad_lock);
        let entry = caps
            .unavailable
            .iter()
            .find(|u| u.feature == Feature::TouchpadLock)
            .unwrap();
        assert_eq!(entry.code, CODE_NO_KERNEL_INTERFACE);
        assert_eq!(sysfs.state().win_key_lock, None);
    }

    #[test]
    fn capabilities_without_kernel_interfaces() {
        let tree = FakeTree::legion_82rg();
        tree.remove(paths::PLATFORM_PROFILE_CLASS);
        tree.remove(paths::PLATFORM_PROFILE_CHOICES);
        tree.remove(paths::BAT_CHARGE_TYPES);
        tree.remove(paths::IDEAPAD_DIR);
        tree.remove(paths::KBD_BACKLIGHT_DIR);
        let caps = tree.sysfs().capabilities();

        assert!(caps.thermal_modes.is_empty() && caps.battery_modes.is_empty());
        assert!(!caps.fn_lock && !caps.usb_charging);
        assert_eq!(caps.keyboard_backlight_max, None);
        for feature in [
            Feature::ThermalMode,
            Feature::BatteryMode,
            Feature::FnLock,
            Feature::UsbCharging,
            Feature::KeyboardBacklight,
        ] {
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == feature)
                .unwrap();
            assert_eq!(entry.code, CODE_NO_KERNEL_INTERFACE, "{feature:?}");
        }
    }

    #[test]
    fn hwmon_is_found_by_name() {
        let tree = FakeTree::legion_82rg();
        assert_eq!(tree.sysfs().find_hwmon(), None);
        tree.add_legion_hwmon();
        let sysfs = tree.sysfs();
        assert!(sysfs.find_hwmon().unwrap().ends_with("hwmon11"));
        assert!(sysfs.capabilities().fan_sensors);

        let state = sysfs.state();
        assert_eq!(
            state.fans,
            [
                FanReading {
                    label: "CPU fan".into(),
                    rpm: 1900
                },
                FanReading {
                    label: "GPU fan".into(),
                    rpm: 2100
                },
            ]
        );
        assert_eq!(
            state.temps,
            [
                TempReading {
                    label: "CPU".into(),
                    celsius: 62.0
                },
                TempReading {
                    label: "GPU (EC)".into(),
                    celsius: 0.0
                },
            ]
        );
    }

    #[test]
    fn state_of_the_reference_laptop() {
        let tree = FakeTree::legion_82rg();
        let state = tree.sysfs().state();

        assert_eq!(state.thermal_mode, Some(ThermalMode::Performance));
        assert_eq!(state.battery_mode, Some(BatteryMode::Rapid));
        assert_eq!(state.fn_lock, Some(false));
        assert_eq!(state.usb_charging, Some(true));
        assert_eq!(state.keyboard_backlight, Some(0));
        assert_eq!(state.ac_online, Some(true));
        assert_eq!(state.dgpu, DgpuPower::Suspended);
        assert!(state.fans.is_empty() && state.temps.is_empty());
        assert_eq!(
            state.battery,
            BatteryInfo {
                percent: Some(95),
                status: Some("Not charging".into()),
                cycle_count: Some(367),
                health_percent: Some(87.4),
                power_watts: Some(12.3),
            }
        );
    }

    #[test]
    fn dgpu_power_follows_runtime_pm() {
        let tree = FakeTree::legion_82rg();
        let status = format!("{}/power/runtime_status", paths::DGPU_PCI);
        tree.put(&status, "active\n");
        assert_eq!(tree.sysfs().dgpu_power(), DgpuPower::Active);
        tree.put(&status, "resuming\n");
        assert_eq!(tree.sysfs().dgpu_power(), DgpuPower::Unknown);
        // iGPU-only mode on the reference laptop: the dGPU has left the bus.
        tree.remove(paths::DGPU_PCI);
        assert_eq!(
            tree.sysfs().dgpu_device(),
            None,
            "the boot VGA iGPU is not the dGPU"
        );
        assert_eq!(tree.sysfs().dgpu_power(), DgpuPower::Off);
    }

    #[test]
    fn a_driverless_dgpu_in_d3cold_is_off() {
        let tree = FakeTree::legion_82rg();
        let dev = paths::DGPU_PCI;
        tree.put(&format!("{dev}/power_state"), "D3cold\n");
        // iGPU only: no driver bound, the root port cut the power.
        assert_eq!(tree.sysfs().dgpu_power(), DgpuPower::Off);
        // Not yet in D3cold: what runtime PM says.
        tree.put(&format!("{dev}/power_state"), "D0\n");
        assert_eq!(tree.sysfs().dgpu_power(), DgpuPower::Suspended);
        // With the NVIDIA driver bound, D3cold is the driver's own sleep (RTD3).
        tree.put(&format!("{dev}/power_state"), "D3cold\n");
        fs::create_dir_all(tree.sysfs().path(&format!("{dev}/driver"))).unwrap();
        assert_eq!(tree.sysfs().dgpu_power(), DgpuPower::Suspended);
    }

    #[test]
    fn gpu_boot_status_is_read_strictly() {
        let tree = FakeTree::legion_82rg();
        assert_eq!(
            tree.sysfs().gpu_boot_status(),
            None,
            "the helper did not run"
        );
        tree.put(
            paths::GPU_BOOT_STATUS,
            r#"{"version":1,"requested":"igpu-only","applied":"hybrid","reason":"display-on-dgpu"}"#,
        );
        let status = tree.sysfs().gpu_boot_status().unwrap();
        assert_eq!(
            (status.requested, status.applied, status.reason),
            (
                crate::GpuBootMode::IgpuOnly,
                crate::GpuBootMode::Hybrid,
                Some(crate::GpuBootReason::DisplayOnDgpu)
            )
        );
        for text in [
            r#"{"version":2,"requested":"hybrid","applied":"hybrid","reason":"not-requested"}"#,
            r#"{"version":1,"requested":"hybrid","applied":"auto","reason":"not-requested"}"#,
            "{not json",
        ] {
            tree.put(paths::GPU_BOOT_STATUS, text);
            assert_eq!(tree.sysfs().gpu_boot_status(), None, "{text}");
        }

        // The helper blocked the driver but could not write a valid status: still iGPU only.
        tree.put(paths::GPU_BOOT_MODPROBE, "blacklist nvidia\n");
        let blocked = tree.sysfs().gpu_boot_status().unwrap();
        assert_eq!(
            (blocked.applied, blocked.reason),
            (crate::GpuBootMode::IgpuOnly, None)
        );
        fs::remove_file(tree.sysfs().path(paths::GPU_BOOT_STATUS)).unwrap();
        assert_eq!(tree.sysfs().gpu_boot_status(), Some(blocked));
        // A status it did write wins.
        tree.put(
            paths::GPU_BOOT_STATUS,
            r#"{"version":1,"requested":"hybrid","applied":"hybrid","reason":"not-requested"}"#,
        );
        let written = tree.sysfs().gpu_boot_status().unwrap();
        assert_eq!(written.applied, crate::GpuBootMode::Hybrid);
    }

    #[test]
    fn the_lock_service_status_is_read_and_means_hybrid_auto() {
        let tree = FakeTree::legion_82rg();
        let mux = format!("{}/{}", paths::LCW_WMI_DIR, paths::GPU_MUX);
        tree.put(&mux, "0\n");
        assert_eq!(tree.sysfs().gpu_auto_status(), None, "it does not run");
        let state = tree.sysfs().state();
        assert_eq!(
            (state.gpu_mode, state.gpu_auto),
            (Some(GpuMode::Hybrid), None)
        );

        tree.put(
            paths::GPU_AUTO_STATUS,
            r#"{"version":1,"state":"asleep","reason":null,"holders":[],"awake_ms":22000}"#,
        );
        let state = tree.sysfs().state();
        assert_eq!(state.gpu_mode, Some(GpuMode::Auto));
        let status = state.gpu_auto.unwrap();
        assert!(status.state.is_locked());
        assert_eq!(status.awake_ms, 22000);
        // It does not run in a dGPU-only boot; a left-over file would not change the mode.
        tree.put(&mux, "1\n");
        assert_eq!(tree.sysfs().state().gpu_mode, Some(GpuMode::Dgpu));

        for text in [
            r#"{"version":2,"state":"asleep"}"#,
            r#"{"version":1,"state":"dancing"}"#,
            r#"{"version":1}"#,
            "{not json",
        ] {
            tree.put(paths::GPU_AUTO_STATUS, text);
            assert_eq!(tree.sysfs().gpu_auto_status(), None, "{text}");
        }
    }

    /// What the app shows while the service does not run.
    #[test]
    fn the_running_gpu_mode_follows_the_start_up_helper_too() {
        let tree = FakeTree::legion_82rg();
        let mux = format!("{}/{}", paths::LCW_WMI_DIR, paths::GPU_MUX);
        let applied =
            r#"{"version":1,"requested":"igpu-only","applied":"igpu-only","reason":null}"#;
        let skipped =
            r#"{"version":1,"requested":"igpu-only","applied":"hybrid","reason":"write-failed"}"#;
        for (gpu_mux, status, mode) in [
            ("0\n", None, GpuMode::Hybrid),
            ("0\n", Some(skipped), GpuMode::Hybrid),
            ("0\n", Some(applied), GpuMode::IgpuOnly),
            ("1\n", Some(applied), GpuMode::Dgpu),
        ] {
            tree.put(&mux, gpu_mux);
            if let Some(status) = status {
                tree.put(paths::GPU_BOOT_STATUS, status);
            }
            let state = tree.sysfs().state();
            assert_eq!(state.gpu_mode, Some(mode), "{gpu_mux:?} {status:?}");
        }
        // Without the MUX interface there is no GPU mode at all.
        tree.remove(&mux);
        assert_eq!(tree.sysfs().state().gpu_mode, None);
    }

    /// GPU modes without our module's MUX (a machine type of `support::MAINLINE_TESTED`): Hybrid is
    /// offered, and only the service tells the running mode, from the start-up helper and the
    /// choice of Hybrid-Auto.
    #[test]
    fn without_the_mux_the_service_tells_the_gpu_mode() {
        let laptop = FakeLaptop::new("mainline-tested");
        assert_eq!(laptop.sysfs().capabilities().gpu_modes, [GpuMode::Hybrid]);
        assert_eq!(laptop.sysfs().state().gpu_mode, None);
        let applied =
            r#"{"version":1,"requested":"igpu-only","applied":"igpu-only","reason":null}"#;
        laptop.put(paths::GPU_BOOT_STATUS, applied);
        assert_eq!(laptop.sysfs().state().gpu_mode, None);
    }

    #[test]
    fn missing_dgpu_on_an_unknown_model_is_unknown() {
        let tree = FakeTree::legion_82rg();
        tree.put(paths::DMI_PRODUCT_NAME, "83DG\n");
        tree.remove(paths::DGPU_PCI);
        assert_eq!(tree.sysfs().dgpu_power(), DgpuPower::Unknown);
    }

    #[test]
    fn dgpu_elsewhere_than_the_known_address() {
        let tree = FakeTree::legion_82rg();
        tree.put(paths::DMI_PRODUCT_NAME, "83DG\n");
        // An NVMe controller at the 82RG dGPU address must not be taken for the GPU.
        let known = paths::DGPU_PCI;
        tree.remove(known);
        tree.put(&format!("{known}/class"), "0x010802\n");
        tree.put(&format!("{known}/vendor"), "0x144d\n");
        tree.put(&format!("{known}/power/runtime_status"), "active\n");
        // A 3D controller has no boot_vga attribute at all.
        let dgpu = format!("{PCI_DEVICES}/0000:02:00.0");
        tree.put(&format!("{dgpu}/class"), "0x030200\n");
        tree.put(&format!("{dgpu}/vendor"), "0x10de\n");
        tree.put(&format!("{dgpu}/power/runtime_status"), "suspended\n");

        let sysfs = tree.sysfs();
        assert!(sysfs.dgpu_device().unwrap().ends_with("0000:02:00.0"));
        assert_eq!(sysfs.dgpu_power(), DgpuPower::Suspended);
    }

    #[test]
    fn battery_power_falls_back_to_current_times_voltage() {
        let tree = FakeTree::legion_82rg();
        let bat = paths::BAT_DIR;
        tree.remove(&format!("{bat}/power_now"));
        tree.remove(&format!("{bat}/energy_full"));
        tree.put(&format!("{bat}/current_now"), "-2000000\n");
        tree.put(&format!("{bat}/voltage_now"), "17000000\n");
        tree.put(&format!("{bat}/charge_full"), "4000000\n");
        tree.put(&format!("{bat}/charge_full_design"), "5000000\n");
        let battery = tree.sysfs().battery();
        assert_eq!(battery.power_watts, Some(34.0));
        assert_eq!(battery.health_percent, Some(80.0));
    }

    #[test]
    fn root_resolution() {
        let sysfs = Sysfs::new("/tmp/fake");
        assert_eq!(
            sysfs.path(paths::PLATFORM_PROFILE),
            Path::new("/tmp/fake/sys/firmware/acpi/platform_profile")
        );
        assert!(!sysfs.is_live());
        assert!(Sysfs::default().is_live());
        assert_eq!(Sysfs::from_root_var(None), Sysfs::default());
        assert_eq!(Sysfs::from_root_var(Some("".into())), Sysfs::default());
        assert_eq!(Sysfs::from_root_var(Some("/tmp/fake".into())), sysfs);
        assert_eq!(
            Sysfs::default().ideapad_path(paths::IDEAPAD_FN_LOCK),
            Path::new("/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00/fn_lock")
        );
    }

    #[test]
    fn spellings_of_the_live_root_are_live() {
        // A lexical comparison would let these pass as a fake tree.
        assert!(Sysfs::new("/sys/..").is_live());
        assert!(Sysfs::new("//").is_live());
        let tree = FakeTree::empty();
        let link = tree.root.join("to-root");
        std::os::unix::fs::symlink("/", &link).unwrap();
        assert!(Sysfs::new(&link).is_live());
        assert!(!tree.sysfs().is_live());
        assert!(!Sysfs::new(tree.root.join("missing")).is_live());
    }

    #[test]
    fn fan_sensors_reason_names_the_module() {
        let caps = FakeTree::legion_82rg().sysfs().capabilities();
        let fans = caps
            .unavailable
            .iter()
            .find(|u| u.feature == Feature::FanSensors)
            .unwrap();
        assert!(
            fans.reason.contains("legion_control_wmi kernel module"),
            "{}",
            fans.reason
        );
    }

    #[test]
    fn missing_dmi_falls_back() {
        let tree = FakeTree::legion_82rg();
        tree.remove(paths::DMI_PRODUCT_VERSION);
        assert_eq!(tree.sysfs().model(), "82RG");
        assert_eq!(tree.sysfs().machine_type().as_deref(), Some("82RG"));
    }
    #[test]
    fn only_a_certain_power_source_counts() {
        use PowerSource::{Battery, PluggedIn};
        let tree = FakeTree::legion_82rg();
        let source = || tree.sysfs().power_source();
        let adapter = |online: &str| tree.put(paths::AC_ONLINE, online);
        assert_eq!(source(), Some(PluggedIn));
        assert_eq!(tree.sysfs().state().power_source, Some(PluggedIn));
        adapter("0\n");
        assert_eq!(source(), Some(Battery));

        // Any charger input counts, also a weak one; 2 is a programmable supply.
        let usb = format!("{}/ucsi-source-psy-1", paths::POWER_SUPPLIES);
        tree.put(&format!("{usb}/type"), "USB\n");
        tree.put(&format!("{usb}/online"), "0\n");
        assert_eq!(source(), Some(Battery));
        for online in ["1", "2"] {
            tree.put(&format!("{usb}/online"), online);
            assert_eq!(source(), Some(PluggedIn), "{online}");
        }
        // The charger of another device says nothing about the laptop.
        tree.put(&format!("{usb}/scope"), "Device\n");
        assert_eq!(source(), Some(Battery));
        tree.put(&format!("{usb}/scope"), "System\n");
        assert_eq!(source(), Some(PluggedIn));

        // Never a guess: neither on battery nor plugged in, unless another input is online.
        for garbage in ["", "unknown", "-1"] {
            adapter(garbage);
            tree.put(&format!("{usb}/online"), "1");
            assert_eq!(source(), Some(PluggedIn), "{garbage:?}");
            tree.put(&format!("{usb}/online"), "0");
            assert_eq!(source(), None, "{garbage:?}");
        }
        tree.remove(paths::AC_ONLINE);
        assert_eq!(source(), None, "unreadable");
        adapter("0");
        assert_eq!(source(), Some(Battery));
        tree.remove(&format!("{}/ADP0/type", paths::POWER_SUPPLIES));
        assert_eq!(
            source(),
            None,
            "a supply of unknown type may be the charger"
        );
        tree.remove(&format!("{}/ADP0", paths::POWER_SUPPLIES));
        tree.remove(&usb);
        assert_eq!(source(), None, "only a battery: no way to tell");
        tree.remove(paths::POWER_SUPPLIES);
        assert_eq!(source(), None, "nothing at all");
    }

    #[test]
    fn the_battery_and_the_adapter_are_found_by_type() {
        for name in Model::names() {
            let laptop = FakeLaptop::new(&name);
            let sysfs = laptop.sysfs();
            let battery = sysfs.battery_dir().unwrap();
            let expected = if name == "loq-bat1" { "BAT1" } else { "BAT0" };
            assert!(battery.ends_with(expected), "{name}");
            assert!(sysfs.battery().percent.is_some(), "{name}");
            let adapter = sysfs.adapter_dir().unwrap();
            assert_eq!(
                sysfs.state().ac_online,
                read_bool(&adapter.join("online")),
                "{name}"
            );
            assert!(sysfs.state().ac_online.is_some(), "{name}");
        }
        let laptop = FakeLaptop::new("loq-bat1");
        let sysfs = laptop.sysfs();
        assert_eq!(
            sysfs.capabilities().battery_modes,
            [
                BatteryMode::Normal,
                BatteryMode::Conservation,
                BatteryMode::Rapid
            ]
        );
        assert_eq!(sysfs.state().battery_mode, Some(BatteryMode::Conservation));
        assert_eq!(sysfs.battery().percent, Some(78));
        assert_eq!(sysfs.state().ac_online, Some(true));
        // The battery of a mouse or a phone is not the laptop's, whatever its name.
        for (supply, kind) in [("AAA-mouse", "Battery"), ("AC-dock", "Mains")] {
            let dir = format!("{}/{supply}", paths::POWER_SUPPLIES);
            laptop.put(&format!("{dir}/type"), kind);
            laptop.put(&format!("{dir}/scope"), "Device");
            laptop.put(&format!("{dir}/online"), "0");
        }
        assert!(sysfs.battery_dir().unwrap().ends_with("BAT1"));
        assert!(sysfs.adapter_dir().unwrap().ends_with("ADP1"));
        assert_eq!(sysfs.state().ac_online, Some(true));
    }

    #[test]
    fn charging_modes_only_where_the_service_may_write_them() {
        let code = |laptop: &FakeLaptop| {
            let caps = laptop.sysfs().capabilities();
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == Feature::BatteryMode);
            (caps.battery_modes.is_empty(), entry.map(|u| u.code.clone()))
        };
        let bat = paths::BAT_DIR;
        // Another name than BAT0 or BAT1: the service may not write it.
        let laptop = FakeLaptop::new("82rg");
        let other = format!("{}/CMB0", paths::POWER_SUPPLIES);
        fs::rename(laptop.sysfs().path(bat), laptop.sysfs().path(&other)).unwrap();
        assert_eq!(laptop.sysfs().charge_types_path(), None);
        assert_eq!(
            code(&laptop),
            (true, Some(crate::support::CODE_NOT_TESTED.to_owned()))
        );
        // It still tells the mode.
        assert_eq!(
            laptop.sysfs().state().battery_mode,
            Some(BatteryMode::Rapid)
        );
        // Read-only (lenovo-wmi-other from Linux 7.2).
        let laptop = FakeLaptop::new("82rg");
        let file = laptop.sysfs().path(paths::BAT_CHARGE_TYPES);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(
            code(&laptop),
            (true, Some(CODE_NO_KERNEL_INTERFACE.to_owned()))
        );
        // There, but it cannot be read.
        let laptop = FakeLaptop::new("82rg");
        laptop.unreadable(paths::BAT_CHARGE_TYPES);
        assert_eq!(code(&laptop), (true, Some(CODE_UNREADABLE.to_owned())));
        // So is EINVAL from a driver other than ideapad-laptop (see the test below).
        let laptop = FakeLaptop::new("wmi-other-battery-7.2");
        laptop.put(paths::BAT_CHARGE_TYPES, crate::fake::EINVAL);
        assert_eq!(code(&laptop), (true, Some(CODE_UNREADABLE.to_owned())));
        assert_eq!(laptop.sysfs().state().battery_mode, None);
        // Missing: on Linux 6.12 the kernel is too old, on 7.0 it has no interface.
        let laptop = FakeLaptop::new("linux-6.12");
        assert_eq!(code(&laptop), (true, Some(CODE_KERNEL_TOO_OLD.to_owned())));
        let laptop = FakeLaptop::new("82rg");
        laptop.remove(paths::BAT_CHARGE_TYPES);
        assert_eq!(
            code(&laptop),
            (true, Some(CODE_NO_KERNEL_INTERFACE.to_owned()))
        );
        // No battery at all.
        laptop.remove(bat);
        assert_eq!(
            code(&laptop),
            (true, Some(CODE_NO_KERNEL_INTERFACE.to_owned()))
        );
        assert_eq!(laptop.sysfs().battery(), BatteryInfo::default());
        // Every other tree offers them.
        for name in Model::names().iter().filter(|n| *n != "linux-6.12") {
            let laptop = FakeLaptop::new(name);
            assert_eq!(code(&laptop), (false, None), "{name}");
        }
    }

    /// Seen on the reference 82RG: conservation and rapid charge both on in the firmware, so
    /// ideapad-laptop answers every read with EINVAL. The modes are offered all the same (a write is
    /// what ends it), and it reads as Conservation, which wins.
    #[test]
    fn both_charging_modes_on_reads_as_conservation() {
        for model in ["82rg", "83f5"] {
            let laptop = FakeLaptop::new(model);
            let before = laptop.sysfs().capabilities();
            assert_eq!(before.battery_modes, BATTERY_MODES);
            assert!(!laptop.sysfs().state().battery_both_on);

            laptop.put(paths::BAT_CHARGE_TYPES, crate::fake::EINVAL);
            let sysfs = laptop.sysfs();
            let file = sysfs.path(paths::BAT_CHARGE_TYPES);
            let refused = read_attr(&file).unwrap_err().raw_os_error();
            assert_eq!(refused, Some(Errno::INVAL.raw_os_error()));
            assert_eq!(sysfs.capabilities(), before, "{model}");
            let state = sysfs.state();
            assert_eq!(state.battery_mode, Some(BatteryMode::Conservation));
            assert!(state.battery_both_on, "{model}");

            // Read-only, it is as with any other content: nothing is offered.
            fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
            assert!(sysfs.capabilities().battery_modes.is_empty());
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();

            // One mode written: the kernel names it again.
            laptop.put(paths::BAT_CHARGE_TYPES, "Fast Standard [Long_Life]\n");
            let state = sysfs.state();
            assert_eq!(state.battery_mode, Some(BatteryMode::Conservation));
            assert!(!state.battery_both_on);
        }
        // An answer that took too long is told as one; what it says is shown all the same.
        let laptop = FakeLaptop::new("82rg");
        assert!(!laptop.sysfs().state().battery_mode_late);
        let late_file = Path::new(paths::BAT_CHARGE_TYPES).with_file_name(crate::fake::LATE);
        let late_file = late_file.to_str().unwrap();
        laptop.put(late_file, "");
        for (text, mode, both_on) in [
            ("[Fast] Standard Long_Life\n", BatteryMode::Rapid, false),
            (crate::fake::EINVAL, BatteryMode::Conservation, true),
        ] {
            laptop.put(paths::BAT_CHARGE_TYPES, text);
            let state = laptop.sysfs().state();
            assert!(state.battery_mode_late, "{text}");
            assert_eq!(
                (state.battery_mode, state.battery_both_on),
                (Some(mode), both_on)
            );
            let told = serde_json::to_string(&state).unwrap();
            assert!(!told.contains("late"), "for the service alone: {told}");
            assert!(laptop.sysfs().charge_types_in_time().unwrap().late, "still");
        }
        // Asked again, the next answer comes in time.
        laptop.put(late_file, "1");
        let types = laptop.sysfs().charge_types_in_time().unwrap();
        assert_eq!((types.late, types.both_on), (false, true));
        // Another error is a failure, also with ideapad-laptop.
        let laptop = FakeLaptop::new("82rg");
        laptop.unreadable(paths::BAT_CHARGE_TYPES);
        let state = laptop.sysfs().state();
        assert_eq!((state.battery_mode, state.battery_both_on), (None, false));
    }

    /// Linux 7.2's lenovo-wmi-other on a Legion whose ideapad device has no battery methods: its
    /// `charge_types` has Standard and Long_Life alone, so Normal and Conservation are offered and
    /// Rapid charge is not. The same generic path as ideapad's, on BAT0 or BAT1; its
    /// `charge_behaviour` is never read.
    #[test]
    fn the_charging_modes_of_lenovo_wmi_other_have_no_rapid_charge() {
        let laptop = FakeLaptop::new("wmi-other-battery-7.2");
        let sysfs = laptop.sysfs();
        let caps = sysfs.capabilities();
        assert_eq!(
            caps.battery_modes,
            [BatteryMode::Normal, BatteryMode::Conservation]
        );
        let said = |caps: &Capabilities| {
            caps.unavailable
                .iter()
                .any(|u| u.feature == Feature::BatteryMode)
        };
        assert!(!said(&caps));
        assert_eq!(sysfs.state().battery_mode, Some(BatteryMode::Normal));
        assert_eq!(
            sysfs.charge_types_path(),
            Some(sysfs.path(paths::BAT_CHARGE_TYPES))
        );
        // Not read: the same answers while it cannot be.
        let before = (caps.clone(), sysfs.state());
        laptop.unreadable("/sys/class/power_supply/BAT0/charge_behaviour");
        assert_eq!((sysfs.capabilities(), sysfs.state()), before);
        // Where the firmware does not mark it settable, the driver shows it read-only: nothing is
        // offered, as for any other driver.
        let file = sysfs.path(paths::BAT_CHARGE_TYPES);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        let caps = sysfs.capabilities();
        assert!(caps.battery_modes.is_empty() && said(&caps));
        assert_eq!(sysfs.state().battery_mode, Some(BatteryMode::Normal));
    }

    #[test]
    fn the_boot_id() {
        let id = "0f8e2d6c4b1a49e8a7c3d5b9e1f20a64";
        for (text, parsed) in [
            (id, Some(id)),
            ("0F8E2D6C4B1A49E8A7C3D5B9E1F20A64\n", Some(id)),
            ("0f8e2d6c-4b1a-49e8-a7c3-d5b9e1f20a64\n", Some(id)),
            ("0f8e2d6c4b1a49e8a7c3d5b9e1f20a6", None),
            ("0f8e2d6c-4b1a-49e8-a7c3-d5b9e1f20a6g", None),
            ("0f8e2d6c4-b1a-49e8-a7c3-d5b9e1f20a64", None),
            ("00000000-0000-0000-0000-000000000000", None),
            ("%b", None),
            ("", None),
        ] {
            assert_eq!(parse_boot_id(text).as_deref(), parsed, "{text:?}");
        }
        // A fake tree has its own, or none.
        let laptop = FakeLaptop::new("loq-bat1");
        assert_eq!(laptop.sysfs().boot_id(), None);
        laptop.put(paths::BOOT_ID, "0f8e2d6c-4b1a-49e8-a7c3-d5b9e1f20a64");
        assert_eq!(laptop.sysfs().boot_id().as_deref(), Some(id));
        laptop.unreadable(paths::BOOT_ID);
        assert_eq!(laptop.sysfs().boot_id(), None);
        assert!(FakeLaptop::new("82rg").sysfs().boot_id().is_some());
        // The live system: the kernel's file (a test does not run in the service's unit).
        if std::env::var_os(BOOT_ID_ENV).is_none() {
            assert!(Sysfs::default().boot_id().is_some());
        }
    }

    /// UPower 1.91 compares its file with `g_strcmp0(data, "1")`: nothing else means on.
    #[test]
    fn gnomes_battery_health_switch_as_upower_reads_it() {
        let laptop = FakeLaptop::new("82rg");
        assert!(!laptop.sysfs().upower_charge_limit_on(), "no file: off");
        for (text, on) in [
            ("1", true),
            ("0", false),
            ("1\n", false),
            (" 1", false),
            ("11", false),
            ("", false),
        ] {
            laptop.put(paths::UPOWER_CHARGE_LIMIT, text);
            assert_eq!(laptop.sysfs().upower_charge_limit_on(), on, "{text:?}");
        }
        laptop.put(paths::UPOWER_CHARGE_LIMIT, "1");
        laptop.unreadable(paths::UPOWER_CHARGE_LIMIT);
        assert!(!laptop.sysfs().upower_charge_limit_on(), "unreadable: off");
    }

    #[test]
    fn older_kernels_say_so() {
        for (release, version) in [
            ("7.0.0-48-generic", Some((7, 0))),
            ("6.12.48+deb13-amd64", Some((6, 12))),
            ("6.17.13", Some((6, 17))),
            ("6.19-rc1", Some((6, 19))),
            ("", None),
            ("linux", None),
        ] {
            assert_eq!(parse_kernel_version(release), version, "{release:?}");
        }
        let laptop = FakeLaptop::new("linux-6.12");
        let sysfs = laptop.sysfs();
        assert!(sysfs.kernel_too_old());
        let caps = sysfs.capabilities();
        let entry = caps
            .unavailable
            .iter()
            .find(|u| u.feature == Feature::ThermalMode)
            .unwrap();
        assert_eq!(entry.code, CODE_KERNEL_TOO_OLD);
        // The keyboard settings work.
        assert!(caps.fn_lock && caps.usb_charging && caps.keyboard_backlight_max == Some(2));
        // A newer kernel without the driver has no interface; an unknown one is not too old.
        laptop.put(paths::KERNEL_RELEASE, "6.17.1");
        assert!(!sysfs.kernel_too_old());
        let code = |sysfs: &Sysfs| {
            let caps = sysfs.capabilities();
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == Feature::ThermalMode);
            entry.unwrap().code.clone()
        };
        assert_eq!(code(sysfs), CODE_NO_KERNEL_INTERFACE);
        laptop.remove(paths::KERNEL_RELEASE);
        assert!(!sysfs.kernel_too_old());
        assert_eq!(code(sysfs), CODE_NO_KERNEL_INTERFACE);
        // The live system answers through uname().
        let live = Sysfs::default().kernel_release().unwrap();
        assert!(parse_kernel_version(&live).is_some(), "{live}");
        // Every other tree is new enough.
        for name in Model::names().iter().filter(|n| *n != "linux-6.12") {
            assert!(!FakeLaptop::new(name).sysfs().kernel_too_old(), "{name}");
        }
    }

    #[test]
    fn what_a_gpu_is() {
        use GpuKind::{Discrete, Integrated};
        const NVIDIA: Option<&str> = Some(PCI_VENDOR_NVIDIA);
        const AMD: Option<&str> = Some(PCI_VENDOR_AMD);
        const INTEL: Option<&str> = Some(PCI_VENDOR_INTEL);
        for (gpus, kinds) in [
            // Hybrid and dGPU only: the boot display does not matter.
            (
                vec![(AMD, true), (NVIDIA, false)],
                vec![Integrated, Discrete],
            ),
            (
                vec![(AMD, false), (NVIDIA, true)],
                vec![Integrated, Discrete],
            ),
            (
                vec![(INTEL, false), (NVIDIA, true)],
                vec![Integrated, Discrete],
            ),
            // An AMD graphics card next to an Intel processor.
            (
                vec![(INTEL, false), (AMD, true)],
                vec![Integrated, Discrete],
            ),
            // Two AMD GPUs: the boot display is the processor's in Hybrid.
            (vec![(AMD, true), (AMD, false)], vec![Integrated, Discrete]),
            (vec![(AMD, false), (AMD, true)], vec![Discrete, Integrated]),
            // Alone.
            (vec![(AMD, true)], vec![Integrated]),
            (vec![(AMD, false)], vec![Integrated]),
            (vec![(INTEL, true)], vec![Integrated]),
            (vec![(NVIDIA, true)], vec![Discrete]),
            // Unknown vendors: the boot display.
            (
                vec![(None, true), (Some("0x1234"), false)],
                vec![Integrated, Discrete],
            ),
        ] {
            assert_eq!(gpu_kinds(&gpus), kinds, "{gpus:?}");
        }
    }

    #[test]
    fn the_nvidia_gpu_is_found_wherever_it_sits() {
        let laptop = FakeLaptop::new("83f5");
        let sysfs = laptop.sysfs();
        assert!(sysfs.dgpu_device().unwrap().ends_with("0000:02:00.0"));
        assert_eq!(sysfs.dgpu_power(), DgpuPower::Suspended);
        // dGPU only: the NVIDIA GPU is the boot display, the Intel GPU is not.
        laptop.put("/sys/bus/pci/devices/0000:02:00.0/boot_vga", "1");
        laptop.put("/sys/bus/pci/devices/0000:00:02.0/boot_vga", "0");
        assert!(sysfs.dgpu_device().unwrap().ends_with("0000:02:00.0"));
        let kinds: Vec<GpuKind> = sysfs.gpus().iter().map(|g| g.kind).collect();
        assert_eq!(kinds, [GpuKind::Integrated, GpuKind::Discrete]);
        // The same on the reference laptop in dGPU only.
        let laptop = FakeLaptop::new("82rg");
        laptop.put("/sys/bus/pci/devices/0000:01:00.0/boot_vga", "1");
        laptop.put("/sys/bus/pci/devices/0000:34:00.0/boot_vga", "0");
        assert!(
            laptop
                .sysfs()
                .dgpu_device()
                .unwrap()
                .ends_with("0000:01:00.0")
        );
        // No discrete GPU: none, and nobody knows whether it is off.
        let laptop = FakeLaptop::new("no-dgpu");
        assert_eq!(laptop.sysfs().dgpu_device(), None);
        assert_eq!(laptop.sysfs().dgpu_power(), DgpuPower::Unknown);
        // The reference laptop has one: gone from the bus, it is off.
        let laptop = FakeLaptop::new("82rg-gpu-missing");
        assert_eq!(laptop.sysfs().dgpu_device(), None);
        assert_eq!(laptop.sysfs().dgpu_power(), DgpuPower::Off);
        for name in Model::names().iter().filter(|n| !n.contains("no-dgpu")) {
            let laptop = FakeLaptop::new(name);
            let found = laptop.sysfs().dgpu_device();
            let vendor = found.and_then(|dir| read_trimmed(&dir.join("vendor")));
            let expected = (name != "82rg-gpu-missing").then(|| PCI_VENDOR_NVIDIA.to_owned());
            assert_eq!(vendor, expected, "{name}");
        }
    }

    /// The CPU limits of Custom through lenovo-wmi-other come from the driver's table: four on
    /// Linux 7.2, three before it, never a GPU setting although the driver has them, and nothing
    /// on an untested model.
    #[test]
    fn mainline_limits_come_from_the_firmware_attributes() {
        use CustomLimit::{CpuLongTerm, CpuPeak, CpuShortTerm, CpuTempLimit};
        let range = |limit, min, max, default| LimitRange {
            limit,
            min,
            max,
            step: 1,
            default: Some(default),
        };
        let all = [
            range(CpuLongTerm, 40, 85, 70),
            range(CpuShortTerm, 55, 130, 85),
            range(CpuPeak, 60, 150, 102),
            range(CpuTempLimit, 85, 100, 100),
        ];
        let laptop = FakeLaptop::new("mainline-tested");
        let caps = laptop.sysfs().capabilities();
        assert!(caps.mainline_custom);
        assert!(caps.thermal_modes.contains(&Custom));
        assert_eq!(caps.custom_limits, all);
        assert!(
            laptop
                .sysfs()
                .path("/sys/class/firmware-attributes/lenovo-wmi-other-0/attributes/gpu_nv_ctgp")
                .is_dir()
        );
        let custom = |caps: &Capabilities, feature, value: Option<&str>| {
            caps.unavailable
                .iter()
                .any(|u| u.feature == feature && u.value.as_deref() == value)
        };
        assert!(!custom(&caps, Feature::ThermalMode, Some("custom")));
        assert!(!custom(&caps, Feature::CustomLimits, None));

        let caps = FakeLaptop::new("mainline-tested-6.17")
            .sysfs()
            .capabilities();
        assert!(caps.mainline_custom);
        assert_eq!(caps.custom_limits, all[..3]);

        // The untested 83F5 on 7.2: Custom stays off as everywhere without our module.
        let laptop = FakeLaptop::new("83f5-linux-7.2");
        let sysfs = laptop.sysfs();
        let caps = sysfs.capabilities();
        assert!(!caps.mainline_custom && caps.custom_limits.is_empty());
        assert!(!caps.thermal_modes.contains(&Custom));
        let code = |caps: &Capabilities, feature, value: Option<&str>| {
            caps.unavailable
                .iter()
                .find(|u| u.feature == feature && u.value.as_deref() == value)
                .map(|u| u.code.clone())
        };
        assert_eq!(
            code(&caps, Feature::ThermalMode, Some("custom")).as_deref(),
            Some(support::CODE_NOT_TESTED)
        );
        // Before the support list's restriction it is the reason of every untested model.
        let support = sysfs.support();
        assert_eq!(support.mainline_custom_limits(), None);
        assert!(sysfs.mainline_limit_range(CpuLongTerm).is_some());
        // The real 83F5 has two CPU power limits and the CPU temperature, and no peak limit.
        let ranges: Vec<_> = CustomLimit::ALL
            .into_iter()
            .filter_map(|limit| sysfs.mainline_limit_range(limit))
            .collect();
        assert_eq!(
            ranges,
            [
                range(CpuLongTerm, 50, 165, 90),
                range(CpuShortTerm, 60, 210, 125),
                range(CpuTempLimit, 85, 100, 100),
            ]
        );
        // Another Intel model on 7.3 without the peak limit, and one on 7.0 whose peak limit
        // reads 0 in every field: left out, the others stay.
        let laptop = FakeLaptop::new("83lu-linux-7.3");
        let ranges: Vec<_> = CustomLimit::ALL
            .into_iter()
            .filter_map(|limit| laptop.sysfs().mainline_limit_range(limit))
            .collect();
        assert_eq!(
            ranges,
            [
                range(CpuLongTerm, 50, 135, 80),
                range(CpuShortTerm, 60, 210, 120)
            ]
        );
        let laptop = FakeLaptop::new("82wq-linux-7.0");
        let sysfs = laptop.sysfs();
        assert!(
            sysfs
                .wmi_other_file(CpuPeak, "max_value")
                .unwrap()
                .is_file()
        );
        assert_eq!(sysfs.mainline_limit_range(CpuPeak), None);
        assert!(sysfs.mainline_limit_range(CpuLongTerm).is_some());
        assert!(sysfs.mainline_limit_range(CpuShortTerm).is_some());
        assert!(!sysfs.capabilities().mainline_custom);
    }

    /// What the discovery of lenovo-wmi-other takes: one device, numbered 0 or 1; an integer
    /// setting with a range that makes sense; GameZone's `custom`; the CPU's sensor.
    #[test]
    fn mainline_discovery_takes_only_what_makes_sense() {
        use CustomLimit::{CpuLongTerm, CpuPeak, CpuShortTerm, CpuTempLimit};
        let class = "/sys/class/firmware-attributes";
        let attr =
            |name: &str, file: &str| format!("{class}/lenovo-wmi-other-0/attributes/{name}/{file}");
        let offered = |laptop: &FakeLaptop| {
            let caps = laptop.sysfs().capabilities();
            let custom = caps.thermal_modes.contains(&Custom);
            assert_eq!(custom, caps.mainline_custom);
            assert_eq!(custom, !caps.custom_limits.is_empty());
            if !custom {
                for (feature, value) in [
                    (Feature::ThermalMode, Some("custom")),
                    (Feature::CustomLimits, None),
                ] {
                    let entry = caps
                        .unavailable
                        .iter()
                        .find(|u| u.feature == feature && u.value.as_deref() == value)
                        .unwrap();
                    assert_eq!(entry.code, CODE_NO_KERNEL_INTERFACE, "{feature:?}");
                    assert_eq!(entry.reason, MAINLINE_CUSTOM_REASON);
                }
            }
            caps.custom_limits
                .iter()
                .map(|r| r.limit)
                .collect::<Vec<_>>()
        };
        let all = vec![CpuLongTerm, CpuShortTerm, CpuPeak, CpuTempLimit];

        // The device numbered 1 is found too; 2, two of them, a leading zero or a listing that
        // cannot be read are none.
        let laptop = FakeLaptop::new("mainline-tested");
        let root = laptop.sysfs().path(class);
        fs::rename(
            root.join("lenovo-wmi-other-0"),
            root.join("lenovo-wmi-other-1"),
        )
        .unwrap();
        assert_eq!(offered(&laptop), all);
        for other in [
            "lenovo-wmi-other-2",
            "lenovo-wmi-other-00",
            "lenovo-wmi-other-x",
        ] {
            let laptop = FakeLaptop::new("mainline-tested");
            let root = laptop.sysfs().path(class);
            fs::rename(root.join("lenovo-wmi-other-0"), root.join(other)).unwrap();
            assert_eq!(offered(&laptop), [], "{other}");
        }
        let laptop = FakeLaptop::new("mainline-tested");
        fs::create_dir(laptop.sysfs().path(class).join("lenovo-wmi-other-1")).unwrap();
        assert_eq!(offered(&laptop), []);
        let laptop = FakeLaptop::new("mainline-tested");
        laptop.remove(class);
        assert_eq!(offered(&laptop), []);

        // A setting that makes no sense is left out, the others stay.
        type Change = fn(&FakeLaptop, &dyn Fn(&str, &str) -> String);
        let broken: [(&str, Change); 7] = [
            ("enumeration", |l, a| {
                l.put(&a("ppt_pl3_fppt", "type"), "enumeration\n")
            }),
            ("min above max", |l, a| {
                l.put(&a("ppt_pl3_fppt", "min_value"), "160\n")
            }),
            ("min equal to max", |l, a| {
                l.put(&a("ppt_pl3_fppt", "min_value"), "150\n")
            }),
            ("default off the step", |l, a| {
                l.put(&a("ppt_pl3_fppt", "scalar_increment"), "5\n")
            }),
            ("default outside", |l, a| {
                l.put(&a("ppt_pl3_fppt", "default_value"), "151\n")
            }),
            ("not a number", |l, a| {
                l.put(&a("ppt_pl3_fppt", "max_value"), "lots\n")
            }),
            ("no current value", |l, a| {
                l.remove(&a("ppt_pl3_fppt", "current_value"))
            }),
        ];
        for (case, change) in broken {
            let laptop = FakeLaptop::new("mainline-tested");
            change(&laptop, &attr);
            assert_eq!(
                offered(&laptop),
                [CpuLongTerm, CpuShortTerm, CpuTempLimit],
                "{case}"
            );
        }
        // A step of 0 counts as 1.
        let laptop = FakeLaptop::new("mainline-tested");
        laptop.put(&attr("ppt_pl3_fppt", "scalar_increment"), "0\n");
        assert_eq!(
            laptop.sysfs().mainline_limit_range(CpuPeak).map(|r| r.step),
            Some(1)
        );
        // None at all: no Custom.
        let laptop = FakeLaptop::new("mainline-tested-6.17");
        for name in ["ppt_pl1_spl", "ppt_pl2_sppt", "ppt_pl3_fppt"] {
            laptop.put(&attr(name, "type"), "string\n");
        }
        assert_eq!(offered(&laptop), []);
        // No CPU sensor with its label: no Custom (the watchdog could not watch).
        let laptop = FakeLaptop::new("mainline-tested");
        laptop.put("/sys/class/hwmon/hwmon6/temp1_label", "Core 0\n");
        assert_eq!(laptop.sysfs().cpu_package_sensor(), None);
        assert_eq!(offered(&laptop), []);
        // AMD's sensor counts as well.
        let laptop = FakeLaptop::new("mainline-tested");
        laptop.put("/sys/class/hwmon/hwmon6/name", "k10temp\n");
        laptop.put("/sys/class/hwmon/hwmon6/temp1_label", "Tctl\n");
        assert_eq!(laptop.sysfs().cpu_package_celsius(), Some(50.0));
        assert_eq!(offered(&laptop), all);
        // GameZone without `custom`.
        let laptop = FakeLaptop::new("mainline-tested");
        laptop.put(
            "/sys/class/platform-profile/platform-profile-0/choices",
            "low-power balanced performance max-power\n",
        );
        let caps = laptop.sysfs().capabilities();
        assert!(!caps.mainline_custom && caps.custom_limits.is_empty());
        assert!(!caps.thermal_modes.contains(&Custom));
    }

    /// Neither the capabilities nor the state read a `current_value` (a firmware call), nor
    /// anything of the two settings nobody checked: with every `current_value` write-only and
    /// those settings unreadable, the answers are the same.
    #[test]
    fn capabilities_and_state_never_read_current_value() {
        let attributes = "/sys/class/firmware-attributes/lenovo-wmi-other-0/attributes";
        for name in ["mainline-tested", "mainline-tested-6.17", "83f5-linux-7.2"] {
            let laptop = FakeLaptop::new(name);
            let sysfs = laptop.sysfs();
            let (caps, state) = (sysfs.capabilities(), sysfs.state());
            for setting in fs::read_dir(sysfs.path(attributes)).unwrap().flatten() {
                let setting = setting.file_name().into_string().unwrap();
                let absolute = format!("{attributes}/{setting}");
                if matches!(setting.as_str(), "gpu_mode" | "dgpu_enable") {
                    for file in fs::read_dir(sysfs.path(&absolute)).unwrap().flatten() {
                        let file = file.file_name().into_string().unwrap();
                        laptop.unreadable(&format!("{absolute}/{file}"));
                    }
                } else {
                    let value = sysfs.path(&format!("{absolute}/current_value"));
                    fs::set_permissions(&value, fs::Permissions::from_mode(0o200)).unwrap();
                }
            }
            assert_eq!(sysfs.capabilities(), caps, "{name}");
            assert_eq!(sysfs.state(), state, "{name}");
        }
    }

    /// ideapad-laptop's LED: two levels and off, or only on and off; none without the driver's
    /// keyboard light.
    #[test]
    fn the_keyboard_light_has_the_levels_of_its_led() {
        for name in Model::names() {
            let laptop = FakeLaptop::new(&name);
            let caps = laptop.sysfs().capabilities();
            let expected = match name.as_str() {
                "loq-bat1" => Some(1),
                "83f5"
                | "83f5-linux-7.2"
                | "83nn-linux-7.2"
                | "mainline-tested"
                | "82wq-linux-7.0"
                | "lll-0.0.20-6.18"
                | "no-dgpu"
                | "wmi-other-battery-7.2" => None,
                _ => Some(2),
            };
            assert_eq!(caps.keyboard_backlight_max, expected, "{name}");
            let said = caps
                .unavailable
                .iter()
                .any(|u| u.feature == Feature::KeyboardBacklight);
            assert_eq!(said, expected.is_none(), "{name}");
        }
    }
}
