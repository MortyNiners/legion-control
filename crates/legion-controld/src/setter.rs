//! Validation and the write allowlist. Everything here is synchronous; callers run it on the
//! blocking pool because a `platform_profile` write blocks for over a second in firmware.
//!
//! The only files this module can name are the [`Target`]s. There is
//! deliberately no way to express ideapad `fan_mode` or any other attribute.
//!
//! [`execute`] is the entry point of every setter. The settings of the standard drivers and the
//! key locks are a single validated write ([`plan`] + [`apply`]); the firmware features, GPU
//! modes and the mode per power source are multi-step and stateful,
//! so [`execute`] hands them to their owner modules ([`crate::firmware`], [`crate::gpu`],
//! [`crate::power_modes`], which only calls [`execute`] again for a thermal mode), which
//! write only through [`write_value`] / [`write_checked`] / [`enter_custom_profile`] here.
//! `custom` is refused by [`plan`] and again by [`apply`]; the only way to write it is
//! [`enter_custom_profile`], called by the Custom entry sequence after the slot initialisation.
//! Extreme's name is never written: [`apply`] and [`enter_custom_profile`] read the platform-profile
//! interface again and write only the name of Quiet, Balanced or Performance on this machine
//! ([`legion_control_core::profiles`]).

use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use legion_control_core::lll::Lll;
use legion_control_core::profiles::{Meaning, Profiles, Status};
use legion_control_core::read::{self, LED_BRIGHTNESS, Sysfs};
use legion_control_core::{
    BatteryMode, Capabilities, ControlError, CustomLimit, FanCurve, GpuMode, GpuOverclock,
    PowerSourceModes, ThermalMode, paths,
};
use rustix::fs::OFlags;
use rustix::io::Errno;
use tracing::info;

use crate::charging::Charging;
use crate::cpu_power::CpuPower;
use crate::firmware::Firmware;
use crate::gpu::Gpu;
use crate::power_modes::PowerModes;

/// Everything a setter or a re-apply hook may touch. Cheap to clone, so it can move onto the
/// blocking pool.
#[derive(Clone)]
pub struct Hw {
    pub sysfs: Sysfs,
    /// Detected once at start-up.
    pub caps: Arc<Capabilities>,
    pub firmware: Arc<Firmware>,
    pub gpu: Arc<Gpu>,
    pub power_modes: Arc<PowerModes>,
    pub charging: Arc<Charging>,
    /// Read only: the CPU package power of each read of the state.
    pub cpu_power: Arc<CpuPower>,
}

/// The capabilities the service offers for its whole run ([`Hw::caps`]): what sysfs and the support
/// list allow, then what each feature module adds. Once at start-up, on the blocking pool.
pub fn start_capabilities(
    sysfs: &Sysfs,
    firmware: &Firmware,
    gpu: &Gpu,
    power_modes: &PowerModes,
    charging: &Charging,
    cpu_power: &CpuPower,
) -> Capabilities {
    let mut caps = sysfs.capabilities();
    firmware.extend_capabilities(sysfs, &mut caps);
    gpu.extend_capabilities(sysfs, &mut caps);
    power_modes.extend_capabilities(&mut caps);
    charging.extend_capabilities(sysfs, &mut caps);
    cpu_power.extend_capabilities(&mut caps);
    caps
}

/// Longest mode name accepted from the bus. The contract's longest is "conservation" (12).
pub const MAX_MODE_NAME_LEN: usize = 32;

/// A change request, decoded from the D-Bus arguments but not yet validated.
///
/// Mode names are only ever built by [`Request::thermal_mode`] / [`Request::battery_mode`], so
/// they are short and printable wherever a request is logged or quoted in an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    ThermalMode(String),
    BatteryMode(String),
    FnLock(bool),
    UsbCharging(bool),
    KeyboardBacklight(u32),
    WinKeyLock(bool),
    TouchpadLock(bool),
    // Multi-step: delegated to crate::firmware / crate::gpu by `execute`.
    PanelOverdrive(bool),
    FanFullSpeed(bool),
    FanCurve(FanCurve),
    /// Limit name (shape-checked, see [`Request::custom_limit`]) and value.
    CustomLimit(String, u32),
    /// Mode name (shape-checked, see [`Request::gpu_mode`]).
    GpuMode(String),
    GpuOverclock(GpuOverclock),
    /// Mode names shape-checked, see [`Request::power_source_modes`].
    PowerSourceModes {
        enabled: bool,
        plugged_in: String,
        on_battery: String,
    },
}

impl Request {
    /// Decodes the argument of SetThermalMode.
    pub fn thermal_mode(raw: &str) -> Result<Self, ControlError> {
        mode_name(raw, "thermal mode").map(Self::ThermalMode)
    }

    /// Decodes the argument of SetBatteryMode.
    pub fn battery_mode(raw: &str) -> Result<Self, ControlError> {
        mode_name(raw, "battery mode").map(Self::BatteryMode)
    }

    /// Decodes the arguments of SetCustomLimit.
    pub fn custom_limit(raw: &str, value: u32) -> Result<Self, ControlError> {
        mode_name(raw, "custom limit").map(|name| Self::CustomLimit(name, value))
    }

    /// Decodes the argument of SetGpuMode.
    pub fn gpu_mode(raw: &str) -> Result<Self, ControlError> {
        mode_name(raw, "GPU mode").map(Self::GpuMode)
    }

    /// Decodes the arguments of SetPowerSourceModes.
    pub fn power_source_modes(
        enabled: bool,
        plugged_in: &str,
        on_battery: &str,
    ) -> Result<Self, ControlError> {
        Ok(Self::PowerSourceModes {
            enabled,
            plugged_in: mode_name(plugged_in, "thermal mode when plugged in")?,
            on_battery: mode_name(on_battery, "thermal mode on battery")?,
        })
    }

    /// Decodes the arguments of SetFanCurve: exactly [`legion_control_core::FAN_CURVE_POINTS`]
    /// levels. Values are validated by the firmware module.
    pub fn fan_curve(mode: u8, levels: &[u8]) -> Result<Self, ControlError> {
        let levels = levels.try_into().map_err(|_| {
            ControlError::InvalidValue(format!(
                "fan curve: exactly {} levels are needed",
                legion_control_core::FAN_CURVE_POINTS
            ))
        })?;
        Ok(Self::FanCurve(FanCurve { mode, levels }))
    }
}

/// The shape check that runs before authorization: any local user may call the setters, so an
/// argument must not be able to make the daemon log or echo an arbitrary amount of text. The
/// error deliberately does not repeat the argument.
fn mode_name(raw: &str, what: &str) -> Result<String, ControlError> {
    let well_formed =
        raw.len() <= MAX_MODE_NAME_LEN && raw.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
    if well_formed {
        Ok(raw.to_owned())
    } else {
        Err(ControlError::InvalidValue(format!(
            "{what}: a name is at most {MAX_MODE_NAME_LEN} lowercase ASCII letters or '-'"
        )))
    }
}

/// The complete list of kernel attributes the daemon may write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The thermal mode: the legacy `platform_profile` or the GameZone handler's own `profile`,
    /// chosen per name ([`Profiles::write_path`]).
    PlatformProfile,
    ChargeTypes,
    FnLock,
    UsbCharging,
    KeyboardBacklight,
    WinKeyLock,
    TouchpadLock,
    // Attributes of our kernel module. Written only by the
    // owner modules through `write_value` / `write_checked`.
    PanelOverdrive,
    FanFullSpeed,
    FanCurve,
    /// Write-only.
    CustomPrepare,
    CustomLimit(CustomLimit),
    GpuMux,
    /// `current_value` of a CPU limit of lenovo-wmi-other, only through
    /// [`write_verified`], on a machine type of `support::MAINLINE_TESTED` whose owner tested
    /// Custom. A GPU limit names no file, and neither does a laptop without the device.
    MainlineLimit(CustomLimit),
    // Deliberately absent: `igpu_mode` and `dgpu_notify` (GZ 65/66). The firmware's own iGPU
    // switching ejects the dGPU while the desktop runs, which is not safe with the NVIDIA
    // driver; iGPU only is a driver block applied at start-up instead (crate::gpu::boot).
}

impl Target {
    pub fn path(self, sysfs: &Sysfs) -> PathBuf {
        match self {
            Self::PanelOverdrive => sysfs.lcw_path(paths::PANEL_OVERDRIVE),
            Self::FanFullSpeed => sysfs.lcw_path(paths::FAN_FULLSPEED),
            Self::FanCurve => sysfs.lcw_path(paths::FAN_CURVE),
            Self::CustomPrepare => sysfs.lcw_path(paths::CUSTOM_PREPARE),
            Self::CustomLimit(limit) => sysfs.lcw_path(limit.attribute()),
            Self::GpuMux => sysfs.lcw_path(paths::GPU_MUX),
            // An empty path names no file.
            Self::MainlineLimit(limit) => sysfs
                .wmi_other_file(limit, paths::FW_CURRENT_VALUE)
                .unwrap_or_default(),
            Self::PlatformProfile => sysfs.platform_profile_path(),
            // Only the battery the service may write (BAT0 or BAT1); an empty path names no file.
            Self::ChargeTypes => sysfs.charge_types_path().unwrap_or_default(),
            Self::FnLock => sysfs.ideapad_path(paths::IDEAPAD_FN_LOCK),
            Self::UsbCharging => sysfs.ideapad_path(paths::IDEAPAD_USB_CHARGING),
            Self::KeyboardBacklight => sysfs.kbd_backlight_path(LED_BRIGHTNESS),
            Self::WinKeyLock => sysfs.key_lock_path(paths::WIN_KEY_LOCK),
            Self::TouchpadLock => sysfs.key_lock_path(paths::TOUCHPAD_LOCK),
        }
    }

    /// The current value in the same spelling [`plan`] writes, for skip-if-equal and read-back.
    /// How many times [`apply`] reads a written value back before calling it a failure.
    /// The keyboard backlight is a deferred write: ideapad's LED has only a blocking
    /// setter, so the LED core queues the write on a workqueue and returns at once, and an
    /// immediate read (which asks the EC) still sees the old level (measured on 82RG: every
    /// change read back the previous value). Up to 1 s (20 × 50 ms) before it is an error.
    fn read_back_tries(self) -> u32 {
        match self {
            Self::KeyboardBacklight => 20,
            // One firmware (83AG) only queues the change for the EC.
            Self::ChargeTypes => 6,
            _ => 1,
        }
    }

    fn current(self, sysfs: &Sysfs) -> io::Result<String> {
        if self == Self::CustomPrepare {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "write-only attribute",
            ));
        }
        let path = match self {
            Self::PlatformProfile => sysfs.profiles().read_path(),
            _ => self.path(sysfs),
        };
        if self == Self::ChargeTypes {
            let types = sysfs.read_charge_types_in_time(&path)?;
            // Both modes on is neither of them, and an answer that may be wrong is none: any mode is
            // written.
            return Ok(match (types.late, types.both_on) {
                (true, _) => CHARGE_TYPES_LATE.to_owned(),
                (_, true) => CHARGE_TYPES_BOTH_ON.to_owned(),
                _ => types.active.unwrap_or_default(),
            });
        }
        let text = read::read_attr(&path)?;
        Ok(match self {
            Self::FnLock
            | Self::UsbCharging
            | Self::WinKeyLock
            | Self::TouchpadLock
            | Self::PanelOverdrive
            | Self::FanFullSpeed
            | Self::GpuMux => match read::parse_bool(&text) {
                Some(on) => bool_value(on).to_owned(),
                None => text.trim().to_owned(),
            },
            Self::FanCurve => match read::parse_fan_curve(&text) {
                Some(curve) => read::format_fan_curve(&curve),
                None => text.trim().to_owned(),
            },
            Self::PlatformProfile
            | Self::KeyboardBacklight
            | Self::CustomLimit(_)
            | Self::MainlineLimit(_)
            | Self::ChargeTypes
            | Self::CustomPrepare => text.trim().to_owned(),
        })
    }
}

/// The current value of [`Target::ChargeTypes`] while conservation and rapid charge are both on
/// (`read::ChargeTypes::both_on`): none that is ever written.
const CHARGE_TYPES_BOTH_ON: &str = "Fast and Long_Life";

/// The same for an answer that took too long (`read::ChargeTypes::late`).
const CHARGE_TYPES_LATE: &str = "too late to be sure";

/// A validated write: one allowlisted attribute and the exact value the kernel accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub target: Target,
    pub value: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Written,
    /// The attribute already held the value, so the hardware was not touched.
    Unchanged,
}

/// Validates `request` against the start-up capabilities and the live attribute values.
pub fn plan(request: &Request, caps: &Capabilities, sysfs: &Sysfs) -> Result<Write, ControlError> {
    match request {
        Request::ThermalMode(name) => {
            let mode = parse_thermal_mode(name)?;
            if mode == ThermalMode::Custom {
                return Err(ControlError::NotSupported(format!(
                    "custom thermal mode: {}",
                    read::CUSTOM_MODE_REASON
                )));
            }
            if !caps.thermal_modes.contains(&mode) {
                return Err(ControlError::NotSupported(format!(
                    "thermal mode {name:?} on this machine"
                )));
            }
            // Asked again: the LenovoLegionLinux module may have taken GameZone's WMI device after
            // the start, or been bound while the kernel has no GameZone handler, and then only its
            // own handler would get the name.
            let profiles = sysfs.profiles();
            if let Some(refusal) = read::lll_thermal_refusal(&Lll::detect(sysfs), &profiles) {
                return Err(ControlError::NotSupported(format!(
                    "thermal mode {name:?}: {}",
                    refusal.reason
                )));
            }
            let value = profiles.name(mode).ok_or_else(|| match profiles.status() {
                Status::Unreadable => ControlError::Io(
                    "the GameZone driver's list of thermal modes cannot be read".into(),
                ),
                _ => ControlError::Io(format!(
                    "platform_profile no longer offers {:?}",
                    mode.code()
                )),
            })?;
            Ok(Write {
                target: Target::PlatformProfile,
                value: value.to_owned(),
            })
        }
        Request::BatteryMode(name) => {
            let mode = serde_json::from_value::<BatteryMode>(json_string(name))
                .map_err(|_| unknown("battery mode", name, "normal, conservation, rapid"))?;
            if !caps.battery_modes.contains(&mode) {
                return Err(ControlError::NotSupported(format!(
                    "battery mode {name:?} on this machine"
                )));
            }
            Ok(Write {
                target: Target::ChargeTypes,
                value: mode.as_charge_type().to_owned(),
            })
        }
        Request::FnLock(on) => {
            if !caps.fn_lock {
                return Err(ControlError::NotSupported("Fn lock on this machine".into()));
            }
            Ok(Write {
                target: Target::FnLock,
                value: bool_value(*on).to_owned(),
            })
        }
        Request::UsbCharging(on) => {
            if !caps.usb_charging {
                return Err(ControlError::NotSupported(
                    "USB charging on this machine".into(),
                ));
            }
            Ok(Write {
                target: Target::UsbCharging,
                value: bool_value(*on).to_owned(),
            })
        }
        Request::WinKeyLock(on) => {
            if !caps.win_key_lock {
                return Err(ControlError::NotSupported(
                    "Win-key lock on this machine".into(),
                ));
            }
            Ok(Write {
                target: Target::WinKeyLock,
                value: bool_value(*on).to_owned(),
            })
        }
        Request::TouchpadLock(on) => {
            if !caps.touchpad_lock {
                return Err(ControlError::NotSupported(
                    "touchpad lock on this machine".into(),
                ));
            }
            // Locking the only pointing device would leave the user without a pointer.
            if *on && !sysfs.has_other_pointer() {
                return Err(ControlError::NotSupported(
                    "touchpad lock while no other mouse is connected".into(),
                ));
            }
            Ok(Write {
                target: Target::TouchpadLock,
                value: bool_value(*on).to_owned(),
            })
        }
        Request::KeyboardBacklight(level) => {
            let max = caps.keyboard_backlight_max.ok_or_else(|| {
                ControlError::NotSupported("keyboard backlight on this machine".into())
            })?;
            if *level > max {
                return Err(ControlError::InvalidValue(format!(
                    "keyboard backlight level {level} (maximum is {max})"
                )));
            }
            Ok(Write {
                target: Target::KeyboardBacklight,
                value: level.to_string(),
            })
        }
        Request::PanelOverdrive(_)
        | Request::FanFullSpeed(_)
        | Request::FanCurve(_)
        | Request::CustomLimit(..)
        | Request::GpuMode(_)
        | Request::GpuOverclock(_)
        | Request::PowerSourceModes { .. } => Err(ControlError::NotSupported(
            "not a single write; use setter::execute".into(),
        )),
    }
}

/// Writes `write.value` to its attribute unless it already holds it, reading back every step.
pub fn apply(sysfs: &Sysfs, write: &Write) -> Result<Outcome, ControlError> {
    if write.target == Target::PlatformProfile {
        return apply_profile(sysfs, &write.value);
    }
    apply_attribute(sysfs, write)?.map_err(|after| {
        ControlError::Io(format!(
            "{} reads {after:?} after writing {:?}",
            write.target.path(sysfs).display(),
            write.value
        ))
    })
}

/// [`apply`] for one attribute. The inner error: the kernel took the value, and this is what the
/// attribute reads.
fn apply_attribute(sysfs: &Sysfs, write: &Write) -> Result<Result<Outcome, String>, ControlError> {
    let path = write.target.path(sysfs);
    let io_error = |what: &str, err: io::Error| io_to_control(what, &path, err);

    let before = write
        .target
        .current(sysfs)
        .map_err(|e| io_error("cannot read", e))?;
    if before == write.value {
        return Ok(Ok(Outcome::Unchanged));
    }

    let live = sysfs.is_live();
    let tries = if live {
        write.target.read_back_tries()
    } else {
        1
    };
    write_attribute(&path, &write.value, live).map_err(|e| io_error("cannot write", e))?;
    let after = read_back(&write.value, tries, DEFERRED_READ_BACK_GAP, || {
        write.target.current(sysfs)
    })
    .map_err(|e| io_error("cannot read back", e))?;
    Ok(match after == write.value {
        true => Ok(Outcome::Written),
        false => Err(after),
    })
}

/// A thermal mode by its name, through Balanced where [`profile_steps`] says so.
///
/// The second lock: whatever [`plan`] decided, the interface is read again and every name about
/// to be written must be the name of Quiet, Balanced or Performance on this machine now. So
/// Extreme's name and `custom` are refused, and so is everything while the GameZone driver's
/// list cannot be read.
fn apply_profile(sysfs: &Sysfs, name: &str) -> Result<Outcome, ControlError> {
    let profiles = sysfs.profiles();
    refuse_unless_writable(&profiles, name)?;
    let before = read_profile(&profiles)?;
    if before == name {
        return Ok(Outcome::Unchanged);
    }
    let steps = profile_steps(&profiles, &before, name);
    for step in &steps {
        refuse_unless_writable(&profiles, step)?;
    }
    if steps.len() > 1 {
        info!(from = %before, via = ?&steps[..steps.len() - 1], to = %name,
            "switching thermal mode in steps (firmware GPU temperature target trap)");
    }
    write_profile_steps(sysfs, &profiles, &steps)?;
    Ok(Outcome::Written)
}

fn refuse_unless_writable(profiles: &Profiles, name: &str) -> Result<(), ControlError> {
    if profiles.may_write(name) {
        Ok(())
    } else {
        Err(ControlError::NotSupported(format!(
            "writing the thermal mode name {name:?} on this machine"
        )))
    }
}

/// The current name, from GameZone's own file where it has one ([`Profiles::read_path`]).
fn read_profile(profiles: &Profiles) -> Result<String, ControlError> {
    let path = profiles.read_path();
    read::read_attr(&path)
        .map(|text| text.trim().to_owned())
        .map_err(|e| io_to_control("cannot read", &path, e))
}

/// Writes each name to its file ([`Profiles::write_path`]) and reads it back from GameZone's own
/// file, where the handler reports what it runs.
fn write_profile_steps(
    sysfs: &Sysfs,
    profiles: &Profiles,
    steps: &[String],
) -> Result<(), ControlError> {
    let live = sysfs.is_live();
    for name in steps {
        let path = profiles.write_path(name).ok_or_else(|| {
            ControlError::NotSupported(format!("no file takes the thermal mode name {name:?}"))
        })?;
        write_attribute(&path, name, live).map_err(|e| io_to_control("cannot write", &path, e))?;
        let after = read_profile(profiles)?;
        if &after != name {
            return Err(ControlError::Io(format!(
                "{} reads {after:?} after writing {name:?} to {}",
                profiles.read_path().display(),
                path.display()
            )));
        }
    }
    Ok(())
}

/// Gap between read-backs of a target whose kernel driver applies the write later.
const DEFERRED_READ_BACK_GAP: std::time::Duration = std::time::Duration::from_millis(50);

/// Reads up to `tries` times, `gap` apart, until the value equals `want`; returns the last read. Does
/// not go on where the firmware is too busy to answer ([`CHARGE_TYPES_LATE`]): each read takes seconds.
fn read_back(
    want: &str,
    tries: u32,
    gap: std::time::Duration,
    mut read: impl FnMut() -> io::Result<String>,
) -> io::Result<String> {
    let mut after = read()?;
    for _ in 1..tries {
        if after == want || after == CHARGE_TYPES_LATE {
            break;
        }
        std::thread::sleep(gap);
        after = read()?;
    }
    Ok(after)
}

/// Runs one setter: the single-write settings through [`plan`] + [`apply`], the multi-step
/// features through their owner modules. Called with the hardware lock held, on the blocking
/// pool.
pub fn execute(hw: &Hw, request: &Request) -> Result<Outcome, ControlError> {
    match request {
        Request::ThermalMode(name) => {
            let mode = parse_thermal_mode(name)?;
            if mode == ThermalMode::Custom {
                if !hw.caps.thermal_modes.contains(&ThermalMode::Custom) {
                    return Err(ControlError::NotSupported(format!(
                        "custom thermal mode: {}",
                        read::CUSTOM_MODE_REASON
                    )));
                }
                let outcome = hw.firmware.enter_custom(hw)?;
                // GPU offsets follow the mode (e.g. Quiet -> Custom turns them back on). A
                // failed entry reverts to Balanced; the next poll shows that change to the GPU
                // module like any other thermal-mode change.
                hw.gpu.after_thermal_mode(hw, mode);
                return Ok(outcome);
            }
            let write = plan(request, &hw.caps, &hw.sysfs)?;
            let outcome = apply(&hw.sysfs, &write)?;
            hw.firmware.after_thermal_mode(hw, mode);
            hw.gpu.after_thermal_mode(hw, mode);
            Ok(outcome)
        }
        Request::PanelOverdrive(on) => hw.firmware.set_panel_overdrive(hw, *on),
        Request::FanFullSpeed(on) => hw.firmware.set_fan_full_speed(hw, *on),
        Request::FanCurve(curve) => hw.firmware.set_fan_curve(hw, *curve),
        Request::CustomLimit(name, value) => {
            let limit = CustomLimit::from_key(name).ok_or_else(|| {
                let keys: Vec<&str> = CustomLimit::ALL.iter().map(|l| l.key()).collect();
                unknown("custom limit", name, &keys.join(", "))
            })?;
            hw.firmware.set_custom_limit(hw, limit, *value)
        }
        Request::GpuMode(name) => {
            let mode = serde_json::from_value::<GpuMode>(json_string(name))
                .map_err(|_| unknown("GPU mode", name, "hybrid, igpu-only, auto, dgpu"))?;
            hw.gpu.set_gpu_mode(hw, mode)
        }
        Request::GpuOverclock(oc) => hw.gpu.set_overclock(hw, *oc),
        Request::PowerSourceModes {
            enabled,
            plugged_in,
            on_battery,
        } => {
            let wanted = PowerSourceModes {
                enabled: *enabled,
                plugged_in: parse_thermal_mode(plugged_in)?,
                on_battery: parse_thermal_mode(on_battery)?,
            };
            hw.power_modes.set(hw, wanted)
        }
        Request::BatteryMode(_) => {
            let write = plan(request, &hw.caps, &hw.sysfs)?;
            apply_charge_type(hw, &write)
        }
        Request::FnLock(_)
        | Request::UsbCharging(_)
        | Request::KeyboardBacklight(_)
        | Request::WinKeyLock(_)
        | Request::TouchpadLock(_) => {
            let write = plan(request, &hw.caps, &hw.sysfs)?;
            apply(&hw.sysfs, &write)
        }
    }
}

/// A charging mode through [`apply_attribute`]. Two things are no failure. Rapid charge that the kernel
/// took and that reads as Normal: the firmware takes it later ([`Charging::rapid_ignored`]). And an
/// error that leaves the battery in the mode: the driver sets one switch of the firmware after the
/// other, and the call that failed had nothing to change.
fn apply_charge_type(hw: &Hw, write: &Write) -> Result<Outcome, ControlError> {
    let (rapid, normal) = (BatteryMode::Rapid, BatteryMode::Normal);
    let now = || write.target.current(&hw.sysfs);
    let after = match apply_attribute(&hw.sysfs, write) {
        Ok(Ok(outcome)) => return Ok(outcome),
        // The kernel took it, and the firmware was too busy to tell: once more.
        Ok(Err(after)) if after == CHARGE_TYPES_LATE => now().unwrap_or(after),
        Ok(Err(after)) => after,
        Err(err) => match now() {
            Ok(now) if now == write.value => now,
            _ => return Err(err),
        },
    };
    if after == write.value {
        return Ok(Outcome::Written);
    }
    if write.value == rapid.as_charge_type() && after == normal.as_charge_type() {
        hw.charging.rapid_ignored();
        return Ok(Outcome::Written);
    }
    Err(ControlError::Io(format!(
        "the charging type reads {after:?} after writing {:?}",
        write.value
    )))
}

/// Writes `value` to `target` once, without reading back. For write-only attributes
/// (`custom_prepare`) and for attributes whose effect cannot be read back (`gpu_mux`, which
/// applies at the next boot). Kernel errors map as [`io_to_control`] describes.
pub fn write_value(sysfs: &Sysfs, target: Target, value: &str) -> Result<(), ControlError> {
    if target == Target::PlatformProfile {
        // Thermal modes have their own paths (plan/apply, enter_custom_profile).
        return Err(ControlError::NotSupported(
            "platform_profile through write_value".into(),
        ));
    }
    let path = target.path(sysfs);
    write_attribute(&path, value, sysfs.is_live())
        .map_err(|e| io_to_control("cannot write", &path, e))
}

/// Writes `value` unless the attribute already reads it, then reads it back (the kernel module
/// reads the firmware back as well). [`Outcome::Unchanged`] when nothing was written.
pub fn write_checked(sysfs: &Sysfs, target: Target, value: &str) -> Result<Outcome, ControlError> {
    let write = Write {
        target,
        value: value.to_owned(),
    };
    if target == Target::PlatformProfile {
        return Err(ControlError::NotSupported(
            "platform_profile through write_checked".into(),
        ));
    }
    apply(sysfs, &write)
}

/// Writes `value` even if the attribute already reads it, then reads it back. For setters whose
/// getter reports a firmware slot rather than what the hardware applies: the Custom limits (the
/// getters report the stored slots while the SMU may hold a stock row after a mode switch, an AC
/// change or a resume), so skip-if-equal would skip the real write.
pub fn write_verified(sysfs: &Sysfs, target: Target, value: &str) -> Result<(), ControlError> {
    if target == Target::PlatformProfile {
        return Err(ControlError::NotSupported(
            "platform_profile through write_verified".into(),
        ));
    }
    let path = target.path(sysfs);
    write_attribute(&path, value, sysfs.is_live())
        .map_err(|e| io_to_control("cannot write", &path, e))?;
    let after = target
        .current(sysfs)
        .map_err(|e| io_to_control("cannot read back", &path, e))?;
    if after != value {
        return Err(ControlError::Io(format!(
            "{} reads {after:?} after writing {value:?}",
            path.display()
        )));
    }
    Ok(())
}

/// The current value of a readable target, in the spelling the writers use.
pub fn read_value(sysfs: &Sysfs, target: Target) -> Result<String, ControlError> {
    let path = target.path(sysfs);
    target
        .current(sysfs)
        .map_err(|e| io_to_control("cannot read", &path, e))
}

/// The `platform_profile` part of entering Custom:
/// Performance first (through Balanced when coming from Quiet), then `custom`, each read back.
/// The ONLY code path that writes `custom`; call it after `custom_prepare` succeeded or, through
/// lenovo-wmi-other (`firmware::mainline`), after its checks.
pub fn enter_custom_profile(sysfs: &Sysfs) -> Result<(), ControlError> {
    // GameZone's own files when it has them: the legacy file reads `custom` whenever several
    // handlers disagree, which would skip the detour below.
    let profiles = sysfs.profiles();
    let name = |mode: ThermalMode| {
        profiles
            .name(mode)
            .ok_or_else(|| ControlError::NotSupported(format!("platform_profile has no {mode:?}")))
    };
    let (performance, custom) = (name(ThermalMode::Performance)?, name(ThermalMode::Custom)?);
    let before = read_profile(&profiles)?;
    let mut steps = if profiles.meaning(&before) == Meaning::Mode(ThermalMode::Custom) {
        Vec::new()
    } else {
        profile_steps(&profiles, &before, performance)
    };
    steps.retain(|step| *step != before);
    for step in &steps {
        refuse_unless_writable(&profiles, step)?;
    }
    write_profile_steps(sysfs, &profiles, &steps)?;
    // The legacy file lists `custom` but refuses it (EINVAL on kernel 7.0); the GameZone
    // handler's own profile file accepts it. The legacy file stays the fallback for kernels or
    // fake trees without the class device.
    let path = profiles
        .write_path(custom)
        .ok_or_else(|| ControlError::NotSupported("no file takes `custom`".into()))?;
    write_attribute(&path, custom, sysfs.is_live())
        .map_err(|e| io_to_control("cannot write", &path, e))?;
    let after = read_profile(&profiles)?;
    if after != custom {
        return Err(ControlError::Io(format!(
            "{} reads {after:?} after writing {custom:?}",
            profiles.read_path().display()
        )));
    }
    Ok(())
}

/// Kernel errors of our module's attributes and of lenovo-wmi-other's:
/// EINVAL = out of range, EBUSY = only in Custom mode / wrong GPU mode, EAGAIN = needs the
/// full-power adapter; anything else is an I/O failure.
pub fn io_to_control(what: &str, path: &Path, err: io::Error) -> ControlError {
    let detail = format!("{what} {}: {err}", path.display());
    match err.raw_os_error().map(Errno::from_raw_os_error) {
        Some(Errno::INVAL) => ControlError::InvalidValue(detail),
        Some(Errno::BUSY) => ControlError::NotSupported(format!("{detail} (not in this mode)")),
        Some(Errno::AGAIN) => {
            ControlError::NotSupported(format!("{detail} (needs the full-power adapter)"))
        }
        _ => ControlError::Io(detail),
    }
}

fn parse_thermal_mode(name: &str) -> Result<ThermalMode, ControlError> {
    serde_json::from_value::<ThermalMode>(json_string(name))
        .map_err(|_| unknown("thermal mode", name, "quiet, balanced, performance, custom"))
}

/// Unlocks the Win key and the touchpad if either is locked. Run once at start-up, so a lock
/// never outlives a reboot or a daemon restart. Failures are logged, not fatal.
pub fn unlock_key_locks(sysfs: &Sysfs, caps: &Capabilities) {
    for request in [Request::TouchpadLock(false), Request::WinKeyLock(false)] {
        let result = plan(&request, caps, sysfs).and_then(|write| apply(sysfs, &write));
        match result {
            Ok(Outcome::Written) => info!(?request, "unlocked at start-up"),
            Ok(Outcome::Unchanged) | Err(ControlError::NotSupported(_)) => {}
            Err(err) => tracing::warn!(?request, "cannot unlock at start-up: {err}"),
        }
    }
}

/// The `platform_profile` values to write, in order, to get from `before` to `target`.
///
/// Firmware trap (SetSmartFanMode): Quiet on AC raises the flag that caps the
/// NVIDIA temperature target at 75 °C instead of 87 °C, and switching straight to Performance
/// does not clear it; a switch to Balanced does. So Quiet → Performance passes through Balanced
/// whenever the kernel offers it. Harmless on firmware without the trap: one extra mode switch.
///
/// Leaving Custom always goes through Balanced, so the firmware drops the
/// custom limits before any other mode.
///
/// Modes are compared, not names: on Linux 6.17 and 6.18 Performance is `balanced-performance`.
fn profile_steps(profiles: &Profiles, before: &str, target: &str) -> Vec<String> {
    use ThermalMode::{Balanced, Custom, Performance, Quiet};
    let (from, to) = (profiles.meaning(before), profiles.meaning(target));
    let detour = (from == Meaning::Mode(Quiet) && to == Meaning::Mode(Performance))
        || (from == Meaning::Mode(Custom) && to != Meaning::Mode(Balanced));
    match profiles.name(Balanced) {
        Some(balanced) if detour => vec![balanced.to_owned(), target.to_owned()],
        _ => vec![target.to_owned()],
    }
}

/// Writes one value to an allowlisted attribute.
fn write_attribute(path: &Path, value: &str, live: bool) -> io::Result<()> {
    #[cfg(test)]
    if let Some(answer) = written::record(path, value) {
        return answer;
    }
    let mut options = OpenOptions::new();
    // No O_CREAT: an attribute that vanished must fail instead of becoming a regular file.
    // O_NOFOLLOW: a sysfs attribute itself is never a symlink, so one in its place (a planted
    // link in a fake tree) is refused. Links among the parent directories, such as
    // /sys/class/power_supply/BAT0, are still followed.
    options
        .write(true)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32);
    // sysfs ignores O_TRUNC; a fake tree of plain files needs it to stay consistent.
    if !live {
        options.truncate(true);
    }
    options.open(path)?.write_all(value.as_bytes())
}

fn bool_value(on: bool) -> &'static str {
    if on { "1" } else { "0" }
}

/// The model enums are parsed through serde so the accepted names are exactly the kebab-case
/// spelling the GUI serialises.
fn json_string(name: &str) -> serde_json::Value {
    serde_json::Value::String(name.to_owned())
}

fn unknown(what: &str, name: &str, expected: &str) -> ControlError {
    ControlError::InvalidValue(format!(
        "unknown {what} {name:?}; expected one of {expected}"
    ))
}

/// Every thermal-mode request on every fake laptop.
#[cfg(test)]
mod fake_laptops;

/// Every write this thread tried, for the tests: each test runs on a thread of its own.
#[cfg(test)]
pub mod written {
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};

    /// A driver in place of the plain file: what the write comes to, `None` where it is not its.
    type Driver = Box<dyn FnMut(&Path, &str) -> Option<io::Result<()>>>;

    thread_local! {
        static LOG: RefCell<Vec<(PathBuf, String)>> = const { RefCell::new(Vec::new()) };
        static DRIVER: RefCell<Option<Driver>> = const { RefCell::new(None) };
    }

    pub(super) fn record(path: &Path, value: &str) -> Option<io::Result<()>> {
        LOG.with(|log| log.borrow_mut().push((path.to_owned(), value.to_owned())));
        DRIVER.with(|driver| driver.borrow_mut().as_mut()?(path, value))
    }

    /// Has `driver` answer every write of this thread from now on.
    pub fn answer(driver: impl FnMut(&Path, &str) -> Option<io::Result<()>> + 'static) {
        DRIVER.with(|slot| *slot.borrow_mut() = Some(Box::new(driver)));
    }

    /// What was written since the last call, in order.
    pub fn take() -> Vec<(PathBuf, String)> {
        LOG.with(|log| std::mem::take(&mut *log.borrow_mut()))
    }
}

/// Fixtures for the unit tests of every daemon module (setter, firmware, gpu).
#[cfg(test)]
pub mod testing {
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;

    use legion_control_core::GpuMode;
    use legion_control_core::fake::Model;
    use legion_control_core::read::Sysfs;

    use super::Hw;
    use crate::charging::Charging;
    use crate::cpu_power::CpuPower;
    use crate::firmware::Firmware;
    use crate::gpu::Gpu;
    use crate::power_modes::PowerModes;
    use crate::store::Store;

    /// Writes one attribute of a fake tree (creating its directories).
    pub fn put(sysfs: &Sysfs, absolute: &str, contents: &str) {
        let path = sysfs.path(absolute);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// The fake laptop `82rg` (the core's `tests/models/82rg.txt`) under `root`: every attribute
    /// of our kernel module as plain files, AC with the
    /// full-power adapter, Performance, Hybrid (the AMD iGPU is the boot display), dGPU
    /// suspended, no Custom yet. The kernel module's `igpu_mode` and `dgpu_notify` are there too,
    /// so tests can check that nothing writes them.
    pub fn fake_82rg(root: &Path) -> Sysfs {
        fake_laptop("82rg", root)
    }

    /// Any fake laptop of the core's `tests/models/` under `root`.
    pub fn fake_laptop(model: &str, root: &Path) -> Sysfs {
        Model::named(model)
            .and_then(|model| model.build(root))
            .unwrap_or_else(|err| panic!("fake laptop {model}: {err}"))
    }

    /// An [`Hw`] over `sysfs` with the stores under `state_dir`, as the service starts (the boot is
    /// the one of the tree).
    pub fn hw(sysfs: Sysfs, state_dir: &Path) -> Hw {
        let mut caps = sysfs.capabilities();
        let power_modes = PowerModes::load(Store::new(state_dir.join("state")));
        power_modes.extend_capabilities(&mut caps);
        let charging = Charging::load(Store::new(state_dir.join("state")), sysfs.boot_id());
        charging.extend_capabilities(&sysfs, &mut caps);
        let cpu_power = CpuPower::find(&sysfs);
        cpu_power.extend_capabilities(&mut caps);
        let gpu = Gpu::load(
            &sysfs,
            Store::new(state_dir.join("state")),
            Store::new(state_dir.join("run")),
        );
        Hw {
            sysfs,
            caps: Arc::new(caps),
            firmware: Arc::new(Firmware::load(Store::new(state_dir.join("state")))),
            gpu: Arc::new(gpu),
            power_modes: Arc::new(power_modes),
            charging: Arc::new(charging),
            cpu_power: Arc::new(cpu_power),
        }
    }

    /// Like [`hw`], but with the capabilities exactly as `main` makes them
    /// ([`super::start_capabilities`]): the firmware and GPU modules add theirs too, from the
    /// start-up helper's status in the tree and the stores under `state_dir`.
    pub fn hw_started(sysfs: Sysfs, state_dir: &Path) -> Hw {
        let firmware = Firmware::load(Store::new(state_dir.join("state")));
        let gpu = Gpu::load(
            &sysfs,
            Store::new(state_dir.join("state")),
            Store::new(state_dir.join("run")),
        );
        let power_modes = PowerModes::load(Store::new(state_dir.join("state")));
        let charging = Charging::load(Store::new(state_dir.join("state")), sysfs.boot_id());
        let cpu_power = CpuPower::find(&sysfs);
        let caps =
            super::start_capabilities(&sysfs, &firmware, &gpu, &power_modes, &charging, &cpu_power);
        Hw {
            sysfs,
            caps: Arc::new(caps),
            firmware: Arc::new(firmware),
            gpu: Arc::new(gpu),
            power_modes: Arc::new(power_modes),
            charging: Arc::new(charging),
            cpu_power: Arc::new(cpu_power),
        }
    }

    #[test]
    fn the_fake_tree_offers_every_module_feature() {
        let dir = tempfile::TempDir::new().unwrap();
        let hw = hw(fake_82rg(&dir.path().join("sys")), dir.path());
        let caps = &hw.caps;
        assert!(caps.panel_overdrive && caps.fan_full_speed && caps.fan_curve.is_some());
        assert_eq!(caps.custom_limits.len(), 7);
        // Hybrid and dGPU only; iGPU only comes from the daemon (the start-up helper's status).
        assert_eq!(caps.gpu_modes, [GpuMode::Hybrid, GpuMode::Dgpu]);
        assert!(caps.gpu_overclock.is_some());
        assert!(caps.unavailable.is_empty(), "{:?}", caps.unavailable);
        assert_eq!(hw.sysfs.state().fan_curve, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use legion_control_core::fake::FakeLaptop;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    struct Fixture {
        _dir: TempDir,
        sysfs: Sysfs,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let sysfs = Sysfs::new(dir.path());
            let fixture = Self { _dir: dir, sysfs };
            // The machine type of our kernel module, so its key locks may be used.
            fixture.put(paths::DMI_SYS_VENDOR, "LENOVO\n");
            fixture.put(paths::DMI_PRODUCT_NAME, "82RG\n");
            fixture.put(paths::PLATFORM_PROFILE, "performance\n");
            fixture.put(
                paths::PLATFORM_PROFILE_CHOICES,
                "low-power balanced performance custom\n",
            );
            fixture.put(&format!("{}/type", paths::BAT_DIR), "Battery\n");
            fixture.put(paths::BAT_CHARGE_TYPES, "[Fast] Standard Long_Life\n");
            fixture.put(&format!("{}/fn_lock", paths::IDEAPAD_DIR), "0\n");
            fixture.put(&format!("{}/usb_charging", paths::IDEAPAD_DIR), "1\n");
            fixture.put(&format!("{}/fan_mode", paths::IDEAPAD_DIR), "0\n");
            fixture.put(&format!("{}/brightness", paths::KBD_BACKLIGHT_DIR), "0\n");
            fixture.put(
                &format!("{}/max_brightness", paths::KBD_BACKLIGHT_DIR),
                "2\n",
            );
            fixture.put(
                &format!("{}/hwmon7/name", paths::HWMON_ROOT),
                "legion_control\n",
            );
            fixture.put(&format!("{}/win_key_lock", paths::LCW_WMI_DIR), "0\n");
            fixture.put(&format!("{}/touchpad_lock", paths::LCW_WMI_DIR), "0\n");
            fixture.add_mouse(2, "ELAN06FA:00 04F3:31AD Touchpad", "i2c-ELAN06FA:00");
            fixture.add_mouse(1, "ELAN06FA:00 04F3:31AD Mouse", "i2c-ELAN06FA:00");
            fixture.add_mouse(
                0,
                "YICHIP Wireless Device Mouse",
                "usb-0000:34:00.4-2.1/input1",
            );
            fixture
        }

        fn add_mouse(&self, n: u32, name: &str, phys: &str) {
            let dir = format!("{}/mouse{n}/device", paths::INPUT_CLASS);
            self.put(&format!("{dir}/name"), &format!("{name}\n"));
            self.put(&format!("{dir}/phys"), &format!("{phys}\n"));
        }

        fn put(&self, absolute: &str, contents: &str) {
            let path = self.sysfs.path(absolute);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        fn get(&self, absolute: &str) -> String {
            fs::read_to_string(self.sysfs.path(absolute)).unwrap()
        }

        fn caps(&self) -> Capabilities {
            self.sysfs.capabilities()
        }

        fn set(&self, request: Request) -> Result<Outcome, ControlError> {
            let write = plan(&request, &self.caps(), &self.sysfs)?;
            apply(&self.sysfs, &write)
        }
    }

    const HWMON: &str = paths::LCW_WMI_DIR;

    #[test]
    fn key_locks_round_trip() {
        let f = Fixture::new();
        assert_eq!(f.set(Request::WinKeyLock(true)), Ok(Outcome::Written));
        assert_eq!(f.get(&format!("{HWMON}/win_key_lock")), "1");
        assert_eq!(f.set(Request::TouchpadLock(true)), Ok(Outcome::Written));
        assert_eq!(f.get(&format!("{HWMON}/touchpad_lock")), "1");

        unlock_key_locks(&f.sysfs, &f.caps());
        assert_eq!(f.get(&format!("{HWMON}/win_key_lock")), "0");
        assert_eq!(f.get(&format!("{HWMON}/touchpad_lock")), "0");
        assert_eq!(f.get(&fan_mode()), "0\n");
    }

    #[test]
    fn touchpad_lock_needs_another_pointer() {
        let f = Fixture::new();
        fs::remove_dir_all(f.sysfs.path(&format!("{}/mouse0", paths::INPUT_CLASS))).unwrap();
        let err = f.set(Request::TouchpadLock(true)).unwrap_err();
        assert!(matches!(err, ControlError::NotSupported(_)), "{err:?}");
        assert_eq!(f.get(&format!("{HWMON}/touchpad_lock")), "0\n");
        // Unlocking is always allowed.
        f.put(&format!("{HWMON}/touchpad_lock"), "1\n");
        assert_eq!(f.set(Request::TouchpadLock(false)), Ok(Outcome::Written));
    }

    #[test]
    fn key_locks_without_the_module_are_not_supported() {
        let f = Fixture::new();
        fs::remove_dir_all(f.sysfs.path(HWMON)).unwrap();
        for request in [Request::WinKeyLock(true), Request::TouchpadLock(false)] {
            let err = f.set(request).unwrap_err();
            assert!(matches!(err, ControlError::NotSupported(_)), "{err:?}");
        }
    }

    /// The interface of a kernel with only the legacy files, listing `choices`.
    fn legacy(choices: &str) -> Profiles {
        let f = Fixture::new();
        f.put(paths::PLATFORM_PROFILE_CHOICES, choices);
        f.sysfs.profiles()
    }

    fn fan_mode() -> String {
        format!("{}/fan_mode", paths::IDEAPAD_DIR)
    }

    #[test]
    fn thermal_mode_writes_the_kernel_token() {
        let f = Fixture::new();
        assert_eq!(
            f.set(Request::ThermalMode("quiet".into())),
            Ok(Outcome::Written)
        );
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "low-power");
        assert_eq!(f.sysfs.thermal_mode(), Some(ThermalMode::Quiet));
        assert_eq!(f.get(&fan_mode()), "0\n", "fan_mode must never be touched");
    }

    /// The LenovoLegionLinux module's legion_wmi takes GameZone's WMI device after the start: no
    /// thermal mode is written any more, through any file, whatever the start-up capabilities said.
    #[test]
    fn no_thermal_mode_once_the_lenovo_legion_linux_module_holds_gamezone() {
        let f = Fixture::new();
        let caps = f.caps();
        assert!(caps.thermal_modes.contains(&ThermalMode::Quiet));
        let device = f.sysfs.path(paths::GAMEZONE_WMI_DEVICE);
        fs::create_dir_all(&device).unwrap();
        std::os::unix::fs::symlink("../../drivers/legion_wmi", device.join("driver")).unwrap();
        for name in ["quiet", "balanced", "performance"] {
            let err = plan(&Request::ThermalMode(name.into()), &caps, &f.sysfs).unwrap_err();
            match err {
                ControlError::NotSupported(reason) => {
                    assert!(reason.contains("GameZone"), "{reason}")
                }
                other => panic!("{name}: {other:?}"),
            }
        }
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "performance\n");
        // Held by the kernel's own driver, as usual: written.
        fs::remove_file(device.join("driver")).unwrap();
        std::os::unix::fs::symlink("../../drivers/lenovo_wmi_gamezone", device.join("driver"))
            .unwrap();
        assert_eq!(
            f.set(Request::ThermalMode("quiet".into())),
            Ok(Outcome::Written)
        );
    }

    /// The LenovoLegionLinux module bound while the kernel's GameZone handler goes away after the
    /// start (its device let go, or held by another driver): only that module's handler would get
    /// the name, so nothing is written, through any file.
    #[test]
    fn no_thermal_mode_once_only_the_lenovo_legion_linux_handler_is_left() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let caps = laptop.sysfs().capabilities();
        assert!(caps.thermal_modes.contains(&ThermalMode::Quiet));
        // Both handlers: planned as usual.
        assert!(plan(&Request::ThermalMode("quiet".into()), &caps, laptop.sysfs()).is_ok());
        laptop.remove("/sys/class/platform-profile/platform-profile-0");
        laptop.remove(&format!("{}/driver", paths::GAMEZONE_WMI_DEVICE));
        for name in ["quiet", "balanced", "performance"] {
            let err = plan(&Request::ThermalMode(name.into()), &caps, laptop.sysfs()).unwrap_err();
            match err {
                ControlError::NotSupported(reason) => {
                    assert!(reason.contains(read::LLL_HANDLER_ONLY_REASON), "{reason}")
                }
                other => panic!("{name}: {other:?}"),
            }
        }
        assert_eq!(laptop.get(paths::PLATFORM_PROFILE), "balanced\n");
        assert_eq!(
            laptop.get("/sys/class/platform-profile/platform-profile-1/profile"),
            "balanced\n"
        );
    }

    #[test]
    fn thermal_mode_uses_alias_offered_by_kernel() {
        let f = Fixture::new();
        f.put(
            paths::PLATFORM_PROFILE_CHOICES,
            "quiet balanced performance\n",
        );
        assert_eq!(
            f.set(Request::ThermalMode("quiet".into())),
            Ok(Outcome::Written)
        );
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "quiet");
    }

    #[test]
    fn custom_is_never_written() {
        let f = Fixture::new();
        let err = f.set(Request::ThermalMode("custom".into())).unwrap_err();
        assert!(matches!(err, ControlError::NotSupported(_)), "{err:?}");
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "performance\n");

        // Even a hand-made plan is refused at the last step.
        let forged = Write {
            target: Target::PlatformProfile,
            value: "custom".into(),
        };
        assert!(matches!(
            apply(&f.sysfs, &forged),
            Err(ControlError::NotSupported(_))
        ));
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "performance\n");
    }

    #[test]
    fn unknown_names_are_invalid() {
        let f = Fixture::new();
        for name in ["turbo", "low-power", "Quiet", "", "balanced\n"] {
            let err = f.set(Request::ThermalMode(name.into())).unwrap_err();
            assert!(
                matches!(err, ControlError::InvalidValue(_)),
                "{name:?}: {err:?}"
            );
        }
        let err = f.set(Request::BatteryMode("Long_Life".into())).unwrap_err();
        assert!(matches!(err, ControlError::InvalidValue(_)), "{err:?}");
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "performance\n");
    }

    #[test]
    fn mode_names_are_checked_before_anything_else() {
        assert_eq!(
            Request::thermal_mode("balanced"),
            Ok(Request::ThermalMode("balanced".into()))
        );
        assert_eq!(
            Request::battery_mode("conservation"),
            Ok(Request::BatteryMode("conservation".into()))
        );
        // Empty and unknown-but-well-formed names are left to `plan`, which names the choices.
        assert!(Request::thermal_mode("").is_ok());
        assert!(Request::thermal_mode("turbo").is_ok());

        let huge = "a".repeat(4 << 20);
        for raw in [
            huge.as_str(),
            "Quiet",
            "balanced\n",
            "low_power",
            "q\u{1b}[2J",
            &"a".repeat(33),
        ] {
            let err = Request::thermal_mode(raw).unwrap_err();
            let ControlError::InvalidValue(message) = &err else {
                panic!("{err:?}")
            };
            assert!(message.len() < 100, "the reply must not echo the argument");
            assert!(Request::battery_mode(raw).is_err());
        }
        assert!(Request::thermal_mode(&"a".repeat(MAX_MODE_NAME_LEN)).is_ok());
    }

    #[test]
    fn quiet_to_performance_passes_through_balanced() {
        let all = legacy("low-power balanced performance custom");
        assert_eq!(
            profile_steps(&all, "low-power", "performance"),
            ["balanced", "performance"]
        );
        assert_eq!(
            profile_steps(
                &legacy("quiet balanced performance"),
                "quiet",
                "performance"
            ),
            ["balanced", "performance"]
        );
        // Every other transition is direct.
        for (from, to) in [
            ("balanced", "performance"),
            ("performance", "low-power"),
            ("low-power", "balanced"),
            ("balanced", "low-power"),
            ("custom", "balanced"),
        ] {
            assert_eq!(profile_steps(&all, from, to), [to], "{from} -> {to}");
        }
        // Without Balanced there is nothing better than going direct.
        assert_eq!(
            profile_steps(&legacy("low-power performance"), "low-power", "performance"),
            ["performance"]
        );
    }

    #[test]
    fn the_detour_compares_modes_not_names() {
        // Linux 6.17: Performance is `balanced-performance`.
        let laptop = FakeLaptop::new("83ky-linux-6.17");
        let profiles = laptop.sysfs().profiles();
        assert_eq!(
            profile_steps(&profiles, "low-power", "balanced-performance"),
            ["balanced", "balanced-performance"]
        );
        // Leaving Extreme is direct (nobody could test a detour).
        assert_eq!(
            profile_steps(&profiles, "performance", "balanced-performance"),
            ["balanced-performance"]
        );
    }

    #[test]
    fn leaving_custom_passes_through_balanced() {
        let all = legacy("low-power balanced performance custom");
        for to in ["performance", "low-power"] {
            assert_eq!(profile_steps(&all, "custom", to), ["balanced", to]);
        }
    }

    #[test]
    fn custom_is_entered_through_performance() {
        let f = Fixture::new();
        f.put(paths::PLATFORM_PROFILE, "low-power\n");
        enter_custom_profile(&f.sysfs).unwrap();
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "custom");
        // Already in Performance: one step; already in Custom: `custom` is written again, which
        // re-issues the firmware's Custom selection (needed when re-applying after events).
        f.put(paths::PLATFORM_PROFILE, "performance\n");
        enter_custom_profile(&f.sysfs).unwrap();
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "custom");
        enter_custom_profile(&f.sysfs).unwrap();
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "custom");
        assert_eq!(f.get(&fan_mode()), "0\n");
    }

    #[test]
    fn deferred_writes_are_read_back_until_they_land() {
        use std::time::Duration;
        // The backlight reads the old level until the LED workqueue runs (measured on 82RG).
        let mut reads = ["0", "0", "1"].into_iter();
        let got = read_back("1", 20, Duration::ZERO, || {
            Ok(reads.next().unwrap_or("1").to_owned())
        });
        assert_eq!(got.unwrap(), "1");
        // A value that never lands is still reported as the last read, after `tries` reads.
        let mut count = 0;
        let got = read_back("2", 5, Duration::ZERO, || {
            count += 1;
            Ok("1".to_owned())
        });
        assert_eq!((got.unwrap(), count), ("1".to_owned(), 5));
        // Too busy to answer: each read takes seconds, so it is left at that.
        let mut reads = 0;
        let got = read_back("1", 5, Duration::ZERO, || {
            reads += 1;
            Ok(CHARGE_TYPES_LATE.to_owned())
        });
        assert_eq!((got.unwrap().as_str(), reads), (CHARGE_TYPES_LATE, 1));
        // Everything else is read back exactly once.
        assert_eq!(Target::KeyboardBacklight.read_back_tries(), 20);
        assert_eq!(Target::FnLock.read_back_tries(), 1);
        assert_eq!(Target::PlatformProfile.read_back_tries(), 1);
    }

    #[test]
    fn custom_goes_through_the_gamezone_handler_file() {
        // The real legacy file refuses `custom` (EINVAL); only the handler's own file takes it.
        // Another handler registered first must not be picked.
        let f = Fixture::new();
        let class = paths::PLATFORM_PROFILE_CLASS;
        f.put(&format!("{class}/platform-profile-0/name"), "amd-pmf\n");
        f.put(&format!("{class}/platform-profile-0/profile"), "balanced\n");
        let gamezone = format!("{class}/platform-profile-1");
        f.put(&format!("{gamezone}/name"), "lenovo-wmi-gamezone\n");
        f.put(
            &format!("{gamezone}/choices"),
            "low-power balanced performance custom\n",
        );
        // A legacy write reaches the handler: one file, as in the fake laptops.
        let legacy = f.sysfs.platform_profile_path();
        let own = f.sysfs.path(&format!("{gamezone}/profile"));
        fs::write(&legacy, "low-power\n").unwrap();
        fs::hard_link(&legacy, &own).unwrap();
        written::take();
        enter_custom_profile(&f.sysfs).unwrap();
        // The detour (Balanced, Performance) uses the legacy file, `custom` the handler's.
        assert_eq!(
            written::take(),
            [
                (legacy.clone(), "balanced".to_owned()),
                (legacy, "performance".to_owned()),
                (own, "custom".to_owned()),
            ]
        );
        assert_eq!(
            f.get(&format!("{class}/platform-profile-0/profile")),
            "balanced\n"
        );
    }

    #[test]
    fn multi_step_requests_are_shape_checked() {
        assert!(Request::fan_curve(2, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 9]).is_ok());
        for levels in [&[1u8, 2, 3][..], &[1; 11][..], &[][..]] {
            let err = Request::fan_curve(2, levels).unwrap_err();
            assert!(matches!(err, ControlError::InvalidValue(_)), "{err:?}");
        }
        assert_eq!(
            Request::custom_limit("cpu-peak", 90),
            Ok(Request::CustomLimit("cpu-peak".into(), 90))
        );
        assert!(Request::custom_limit("CPU peak", 90).is_err());
        assert!(Request::gpu_mode(&"x".repeat(4096)).is_err());
        assert!(Request::gpu_mode("igpu-only").is_ok());
        // They are not single writes.
        let f = Fixture::new();
        let err = plan(&Request::PanelOverdrive(true), &f.caps(), &f.sysfs).unwrap_err();
        assert!(matches!(err, ControlError::NotSupported(_)), "{err:?}");
    }

    #[test]
    fn kernel_errnos_map_to_contract_errors() {
        let path = Path::new("/x");
        let errno = |e: Errno| io::Error::from_raw_os_error(e.raw_os_error());
        assert!(matches!(
            io_to_control("w", path, errno(Errno::INVAL)),
            ControlError::InvalidValue(_)
        ));
        assert!(matches!(
            io_to_control("w", path, errno(Errno::BUSY)),
            ControlError::NotSupported(_)
        ));
        assert!(matches!(
            io_to_control("w", path, errno(Errno::AGAIN)),
            ControlError::NotSupported(_)
        ));
        assert!(matches!(
            io_to_control("w", path, errno(Errno::IO)),
            ControlError::Io(_)
        ));
    }

    #[test]
    fn write_helpers_never_touch_platform_profile() {
        let f = Fixture::new();
        assert!(write_value(&f.sysfs, Target::PlatformProfile, "custom").is_err());
        assert!(write_checked(&f.sysfs, Target::PlatformProfile, "custom").is_err());
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "performance\n");
        assert!(read_value(&f.sysfs, Target::CustomPrepare).is_err());
    }

    #[test]
    fn quiet_to_performance_ends_in_performance() {
        let f = Fixture::new();
        f.put(paths::PLATFORM_PROFILE, "low-power\n");
        assert_eq!(
            f.set(Request::ThermalMode("performance".into())),
            Ok(Outcome::Written)
        );
        assert_eq!(f.get(paths::PLATFORM_PROFILE), "performance");
        assert_eq!(f.get(&fan_mode()), "0\n");
    }

    #[test]
    fn a_symlink_in_place_of_an_attribute_is_not_followed() {
        let f = Fixture::new();
        let victim = f._dir.path().join("victim");
        fs::write(&victim, "precious\n").unwrap();
        let attribute = f.sysfs.ideapad_path(paths::IDEAPAD_FN_LOCK);
        fs::remove_file(&attribute).unwrap();
        std::os::unix::fs::symlink(&victim, &attribute).unwrap();

        let write = Write {
            target: Target::FnLock,
            value: "1".into(),
        };
        let err = apply(&f.sysfs, &write).unwrap_err();
        assert!(matches!(err, ControlError::Io(_)), "{err:?}");
        assert_eq!(fs::read_to_string(&victim).unwrap(), "precious\n");
    }

    #[test]
    fn modes_missing_from_capabilities_are_not_supported() {
        let f = Fixture::new();
        f.put(paths::PLATFORM_PROFILE_CHOICES, "balanced performance\n");
        f.put(paths::BAT_CHARGE_TYPES, "[Standard] Long_Life\n");
        let err = f.set(Request::ThermalMode("quiet".into())).unwrap_err();
        assert!(matches!(err, ControlError::NotSupported(_)), "{err:?}");
        let err = f.set(Request::BatteryMode("rapid".into())).unwrap_err();
        assert!(matches!(err, ControlError::NotSupported(_)), "{err:?}");
    }

    #[test]
    fn battery_mode_round_trip() {
        let f = Fixture::new();
        assert_eq!(
            f.set(Request::BatteryMode("conservation".into())),
            Ok(Outcome::Written)
        );
        assert_eq!(f.get(paths::BAT_CHARGE_TYPES), "Long_Life");
        assert_eq!(
            f.sysfs.state().battery_mode,
            Some(BatteryMode::Conservation)
        );
    }

    #[test]
    fn booleans_and_backlight() {
        let f = Fixture::new();
        assert_eq!(f.set(Request::FnLock(true)), Ok(Outcome::Written));
        assert_eq!(f.get(&format!("{}/fn_lock", paths::IDEAPAD_DIR)), "1");
        assert_eq!(f.set(Request::UsbCharging(false)), Ok(Outcome::Written));
        assert_eq!(f.get(&format!("{}/usb_charging", paths::IDEAPAD_DIR)), "0");
        assert_eq!(f.set(Request::KeyboardBacklight(2)), Ok(Outcome::Written));
        assert_eq!(
            f.get(&format!("{}/brightness", paths::KBD_BACKLIGHT_DIR)),
            "2"
        );

        let err = f.set(Request::KeyboardBacklight(3)).unwrap_err();
        assert!(matches!(err, ControlError::InvalidValue(_)), "{err:?}");
        assert_eq!(f.get(&fan_mode()), "0\n");
    }

    #[test]
    fn missing_attributes_are_not_supported() {
        let f = Fixture::new();
        fs::remove_file(f.sysfs.ideapad_path(paths::IDEAPAD_FN_LOCK)).unwrap();
        let err = f.set(Request::FnLock(true)).unwrap_err();
        assert!(matches!(err, ControlError::NotSupported(_)), "{err:?}");
        assert!(
            !f.sysfs.ideapad_path(paths::IDEAPAD_FN_LOCK).exists(),
            "must not create files"
        );
    }

    #[test]
    fn attribute_removed_after_startup_is_an_io_error_and_not_recreated() {
        let f = Fixture::new();
        let caps = f.caps();
        let path = f.sysfs.ideapad_path(paths::IDEAPAD_USB_CHARGING);
        fs::remove_file(&path).unwrap();
        let write = plan(&Request::UsbCharging(false), &caps, &f.sysfs).unwrap();
        assert!(matches!(apply(&f.sysfs, &write), Err(ControlError::Io(_))));
        assert!(!path.exists());
    }

    #[test]
    fn equal_value_skips_the_write() {
        let f = Fixture::new();
        // A read-only attribute proves that no write is attempted (unless the tests run as root).
        let path = f.sysfs.platform_profile_path();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(
            f.set(Request::ThermalMode("performance".into())),
            Ok(Outcome::Unchanged)
        );
        assert_eq!(
            f.set(Request::BatteryMode("rapid".into())),
            Ok(Outcome::Unchanged)
        );
        assert_eq!(f.set(Request::UsbCharging(true)), Ok(Outcome::Unchanged));
    }

    #[test]
    fn value_that_does_not_stick_is_an_io_error() {
        // The attribute normalises "on" to "1", so the read-back differs from what was written,
        // just like firmware that silently refuses a setting.
        let f = Fixture::new();
        let write = Write {
            target: Target::FnLock,
            value: "on".into(),
        };
        let err = apply(&f.sysfs, &write).unwrap_err();
        assert!(matches!(err, ControlError::Io(_)), "{err:?}");
    }

    /// The unit's `ReadWritePaths=` cover every file the service writes, on the reference
    /// laptop, on laptops with another battery or a second profile handler, and on those whose
    /// Custom goes through lenovo-wmi-other (also as its second device number).
    #[test]
    fn the_unit_lets_the_service_write_every_target() {
        let unit = include_str!("../../../data/legion-controld.service");
        let allowed: Vec<&str> = unit
            .lines()
            .filter_map(|line| line.strip_prefix("ReadWritePaths=-"))
            .collect();
        let models = [
            "82rg",
            "loq-bat1",
            "two-handlers-6.18",
            "lll-0.0.20-6.18",
            "mainline-tested",
            "mainline-tested-6.17",
            "mainline-tested as -1",
        ];
        let mut mainline_files = 0;
        for model in models {
            let laptop = match model.split_once(" as ") {
                Some((base, _)) => {
                    let laptop = FakeLaptop::new(base);
                    let class = laptop.sysfs().path(paths::FIRMWARE_ATTRIBUTES_CLASS);
                    fs::rename(
                        class.join("lenovo-wmi-other-0"),
                        class.join("lenovo-wmi-other-1"),
                    )
                    .unwrap();
                    laptop
                }
                None => FakeLaptop::new(model),
            };
            let sysfs = laptop.sysfs();
            let targets = [
                Target::ChargeTypes,
                Target::FnLock,
                Target::UsbCharging,
                Target::KeyboardBacklight,
                Target::WinKeyLock,
                Target::TouchpadLock,
                Target::PanelOverdrive,
                Target::FanFullSpeed,
                Target::FanCurve,
                Target::CustomPrepare,
                Target::GpuMux,
            ]
            .into_iter()
            .chain(CustomLimit::ALL.map(Target::CustomLimit))
            .chain(CustomLimit::ALL.map(Target::MainlineLimit));
            let profiles = sysfs.profiles();
            let names = profiles.listed().to_vec();
            let files = targets
                .map(|target| target.path(sysfs))
                .chain(names.iter().filter_map(|name| profiles.write_path(name)));
            for file in files.filter(|file| file.exists()) {
                let inside = file.strip_prefix(laptop.root()).unwrap();
                let absolute = format!("/{}", inside.display());
                assert!(allowed.contains(&absolute.as_str()), "{model}: {absolute}");
                mainline_files +=
                    usize::from(absolute.starts_with(paths::FIRMWARE_ATTRIBUTES_CLASS));
            }
        }
        assert_eq!(mainline_files, 4 + 3 + 4);
    }

    /// Of lenovo-wmi-other the unit opens the four CPU limits' `current_value` of its devices 0
    /// and 1, and nothing else: exactly the files [`Target::MainlineLimit`] can name.
    #[test]
    fn the_unit_opens_only_four_current_values() {
        let unit = include_str!("../../../data/legion-controld.service");
        let opened: Vec<&str> = unit
            .lines()
            .filter_map(|line| line.strip_prefix("ReadWritePaths="))
            .map(|path| path.trim_start_matches('-'))
            .filter(|path| path.contains("firmware-attributes"))
            .collect();
        let mut expected = Vec::new();
        for n in paths::WMI_OTHER_INSTANCES {
            for limit in CustomLimit::ALL {
                if let Some(name) = limit.mainline_attribute() {
                    expected.push(format!(
                        "{}/{}{n}/{}/{name}/{}",
                        paths::FIRMWARE_ATTRIBUTES_CLASS,
                        paths::WMI_OTHER_DEVICE_PREFIX,
                        paths::FW_ATTRIBUTES,
                        paths::FW_CURRENT_VALUE
                    ));
                }
            }
        }
        assert_eq!(opened, expected);
        assert_eq!(opened.len(), 8);
    }

    /// The files [`Target::MainlineLimit`] names: a CPU limit's `current_value`, nothing for a GPU
    /// limit or where the device is missing, unknown or twice.
    #[test]
    fn mainline_target_paths() {
        let laptop = FakeLaptop::new("mainline-tested");
        let sysfs = laptop.sysfs();
        for limit in CustomLimit::ALL {
            let path = Target::MainlineLimit(limit).path(sysfs);
            match limit.mainline_attribute() {
                Some(name) => {
                    let end = format!("/lenovo-wmi-other-0/attributes/{name}/current_value");
                    assert!(path.to_string_lossy().ends_with(&end), "{}", path.display());
                    assert!(path.is_file());
                }
                None => assert_eq!(path, PathBuf::new(), "{limit:?}"),
            }
        }
        let peak = Target::MainlineLimit(CustomLimit::CpuPeak);
        let reference = FakeLaptop::new("82rg");
        assert_eq!(peak.path(reference.sysfs()), PathBuf::new());
        // A second device: none is used.
        let class = sysfs.path(paths::FIRMWARE_ATTRIBUTES_CLASS);
        fs::create_dir(class.join("lenovo-wmi-other-1")).unwrap();
        assert_eq!(peak.path(sysfs), PathBuf::new());
        // An empty path is no file: a write fails.
        let err = write_verified(sysfs, peak, "100").unwrap_err();
        assert!(matches!(err, ControlError::Io(_)), "{err:?}");
    }
}
