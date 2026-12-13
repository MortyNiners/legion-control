//! GPU clock offsets: the stored choice, when it applies, and what to do after each event
//! (docs/DESIGN.md 4.2).
//!
//! Policy: the offsets are on in Balanced, Performance and Custom on the full-power adapter when
//! the user enabled them, and 0 otherwise. They live in the NVIDIA driver and are volatile, so
//! they are written again after resume, when the dGPU wakes up, when the full-power adapter comes
//! back and after a thermal-mode change. Automatic re-applies never wake a sleeping dGPU (they
//! wait for it to wake); only the user's own SetGpuOverclock may. Resetting to 0 also waits for
//! an awake dGPU, and only undoes offsets this daemon may have left behind: a user who never
//! enabled the offsets never causes an NVML call.
//!
//! While Hybrid-Auto has the GPU locked ([`super::auto`]) there is no NVML call at all, not even for
//! the user's own change: it would be refused. The choice is stored and applied after the lock.

use legion_control_core::read::{self, Sysfs};
use legion_control_core::{
    ControlError, DgpuPower, GpuOcLimits, GpuOverclock, State, ThermalMode, paths,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::nvml::{Nvml, Offsets};
use crate::hooks::{self, Cause, Change};
use crate::store::{GPU_FILE, Store};

const VERSION: u32 = 1;

/// [`GPU_FILE`] in the state store:
/// `{"version":1,"overclock":{"enabled":false,"core_mhz":100,"memory_mhz":200}}`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    version: u32,
    /// `None` until the first SetGpuOverclock.
    pub overclock: Option<GpuOverclock>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            overclock: None,
        }
    }
}

impl Settings {
    pub fn load(store: &Store) -> Self {
        let settings: Self = store.load(GPU_FILE);
        if settings.version != VERSION {
            warn!(
                version = settings.version,
                "ignoring stored GPU settings of an unknown version"
            );
            return Self::default();
        }
        settings
    }

    pub fn save(&self, store: &Store) -> Result<(), ControlError> {
        store
            .save(GPU_FILE, self)
            .map_err(|err| ControlError::Io(format!("cannot store the GPU settings: {err}")))
    }

    /// A copy holding `oc`.
    pub fn with(&self, oc: GpuOverclock) -> Self {
        Self {
            overclock: Some(oc),
            ..self.clone()
        }
    }

    /// The user's choice, or the firmware presets (switched off) before the first one.
    pub fn overclock_or_presets(&self, limits: &GpuOcLimits) -> GpuOverclock {
        self.overclock.unwrap_or(GpuOverclock {
            enabled: false,
            core_mhz: limits.core_preset_mhz,
            memory_mhz: limits.memory_preset_mhz,
        })
    }

    pub fn enabled(&self) -> bool {
        self.overclock.is_some_and(|oc| oc.enabled)
    }
}

/// Offsets outside the firmware's OC table are refused, never clamped.
pub fn validate(oc: &GpuOverclock, limits: &GpuOcLimits) -> Result<(), ControlError> {
    for (what, value, max) in [
        ("core", oc.core_mhz, limits.core_max_mhz),
        ("memory", oc.memory_mhz, limits.memory_max_mhz),
    ] {
        if value > max {
            return Err(ControlError::InvalidValue(format!(
                "GPU {what} clock offset {value} MHz (allowed 0..={max})"
            )));
        }
    }
    Ok(())
}

/// The user's offsets as NVML takes them. The memory offset is passed as is, although the memory
/// clock moves by half of it (measured on the 82RG: +200 → 7101, +300 → 7151, base 7001 MHz): the
/// firmware's range is in the same unit.
pub fn requested(oc: &GpuOverclock) -> Offsets {
    let mhz = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
    Offsets {
        core_mhz: mhz(oc.core_mhz),
        memory_mhz: mhz(oc.memory_mhz),
    }
}

/// How far the driver may round an offset: it keeps even memory offsets only (+223 reads back as
/// +222 on the 82RG).
const ROUNDING_MHZ: u32 = 2;

/// Whether `read`, reported by the driver after writing `target`, is `target` up to the driver's
/// rounding, and still inside the firmware's ranges. An offset of 0 must read back as 0.
fn accepted(target: Offsets, read: Offsets, limits: &GpuOcLimits) -> bool {
    let close = |target: i32, read: i32, max: u32| {
        read == target
            || (target != 0
                && (0..=i64::from(max)).contains(&i64::from(read))
                && target.abs_diff(read) <= ROUNDING_MHZ)
    };
    close(target.core_mhz, read.core_mhz, limits.core_max_mhz)
        && close(target.memory_mhz, read.memory_mhz, limits.memory_max_mhz)
}

/// What decides whether the offsets apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conditions {
    pub ac_full_power: Option<bool>,
    /// The selected thermal mode.
    pub mode: Option<ThermalMode>,
    /// The mode the firmware runs, if known.
    pub effective: Option<ThermalMode>,
    pub dgpu: DgpuPower,
    /// Hybrid-Auto refuses every new open of the GPU, also this daemon's.
    pub locked: bool,
}

impl Conditions {
    pub fn of_state(state: &State) -> Self {
        Self {
            ac_full_power: state.ac_full_power,
            mode: state.thermal_mode,
            effective: state.effective_thermal_mode,
            dgpu: state.dgpu,
            locked: hooks::gpu_locked(state),
        }
    }

    /// Read afresh; `mode` when the caller just wrote it.
    pub fn read(sysfs: &Sysfs, mode: Option<ThermalMode>) -> Self {
        Self {
            ac_full_power: read::read_bool(&sysfs.lcw_path(paths::AC_FULL_POWER)),
            mode: mode.or_else(|| sysfs.thermal_mode()),
            effective: read::read_u32(&sysfs.lcw_path(paths::THERMAL_MODE_EFFECTIVE))
                .and_then(read::stock_mode),
            dgpu: sysfs.dgpu_power(),
            locked: sysfs.gpu_auto_status().is_some_and(|s| s.state.is_locked()),
        }
    }

    /// Balanced, Performance or Custom on the full-power adapter (an unknown mode or adapter
    /// counts as "no").
    pub fn allow(&self) -> bool {
        self.ac_full_power == Some(true)
            && matches!(
                self.mode,
                Some(ThermalMode::Balanced | ThermalMode::Performance | ThermalMode::Custom)
            )
            && self.effective != Some(ThermalMode::Quiet)
    }
}

/// What the driver should hold now.
pub fn wanted(oc: &GpuOverclock, conditions: &Conditions) -> Offsets {
    if oc.enabled && conditions.allow() {
        requested(oc)
    } else {
        Offsets::ZERO
    }
}

/// Why the offsets are looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trigger {
    /// Write even if the last write already set them: the driver may have lost them (resume,
    /// dGPU wake, adapter or mode change, the end of a lock) or the user asked again.
    pub force: bool,
    /// The user's own change: a sleeping dGPU may be woken to apply (never to reset).
    pub may_wake: bool,
}

impl Trigger {
    pub const USER: Self = Self {
        force: true,
        may_wake: true,
    };
    pub const THERMAL_MODE: Self = Self {
        force: true,
        may_wake: false,
    };

    pub fn of_change(change: &Change<'_>) -> Self {
        let force = match change.cause {
            Cause::Resume => true,
            // The setter already handled its own change; only a difference is acted upon.
            Cause::OwnWrite => false,
            Cause::Start | Cause::Poll => {
                change.dgpu_woke()
                    || change.gpu_unlocked()
                    || change.thermal_mode_changed()
                    || (change.ac_changed() && change.after.ac_full_power == Some(true))
            }
        };
        Self {
            force,
            may_wake: false,
        }
    }
}

/// What this daemon run did to the driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Runtime {
    /// The offsets of the last successful write, as requested (the driver may hold them rounded).
    applied: Option<Offsets>,
    /// Non-zero offsets may be in the driver without `applied` saying so: a previous daemon run
    /// enabled them, or a revert failed.
    stale: bool,
    /// The offsets of the last failed attempt; not retried before the next forced trigger.
    failed: Option<Offsets>,
}

impl Runtime {
    pub fn after_start(settings: &Settings) -> Self {
        Self {
            stale: settings.enabled(),
            ..Self::default()
        }
    }

    /// True while offsets this daemon set (or may have set) could still be in the driver.
    pub fn may_hold_ours(&self) -> bool {
        self.stale || self.applied.is_some_and(|a| !a.is_zero())
    }

    /// The dGPU left the bus: whatever the driver held is gone.
    pub fn forget(&mut self) {
        *self = Self::default();
    }

    pub fn clear_failure(&mut self) {
        self.failed = None;
    }

    /// The user's offsets are in the driver and the conditions for them still hold.
    pub fn is_applied(&self, oc: &GpuOverclock, conditions: &Conditions) -> bool {
        let want = wanted(oc, conditions);
        !want.is_zero() && conditions.dgpu != DgpuPower::Off && self.applied == Some(want)
    }

    /// The offsets to write now, if any.
    pub fn plan(&self, want: Offsets, dgpu: DgpuPower, trigger: Trigger) -> Option<Offsets> {
        let target = if want.is_zero() {
            // Undo only what may be ours, and only on an awake dGPU (D3cold drops the offsets).
            if !self.may_hold_ours() || dgpu != DgpuPower::Active {
                return None;
            }
            Offsets::ZERO
        } else {
            let reachable =
                dgpu == DgpuPower::Active || (trigger.may_wake && dgpu == DgpuPower::Suspended);
            if !reachable {
                return None;
            }
            if !trigger.force && self.applied == Some(want) {
                return None;
            }
            want
        };
        if !trigger.force && self.failed == Some(target) {
            return None;
        }
        Some(target)
    }

    /// Writes `target` and checks the read-back ([`accepted`]). A failure or another read-back
    /// resets the offsets to 0 (best effort), so nothing half-applied stays behind.
    pub fn write(
        &mut self,
        nvml: &dyn Nvml,
        bus_id: &str,
        target: Offsets,
        limits: &GpuOcLimits,
    ) -> Result<(), ControlError> {
        let error = match nvml.set_offsets(bus_id, target) {
            Ok(read) if accepted(target, read, limits) => {
                info!(bus_id, %target, %read, "GPU clock offsets set and read back");
                self.applied = Some(target);
                self.failed = None;
                if target.is_zero() {
                    self.stale = false;
                }
                return Ok(());
            }
            Ok(read) => format!("the driver reports {read} after writing {target}"),
            Err(err) => err,
        };
        warn!(bus_id, %target, "cannot set the GPU clock offsets: {error}");
        self.failed = Some(target);
        self.applied = None;
        self.stale = true;
        if !target.is_zero() {
            match nvml.set_offsets(bus_id, Offsets::ZERO) {
                Ok(read) if read.is_zero() => {
                    info!(bus_id, "GPU clock offsets reverted to 0");
                    self.applied = Some(Offsets::ZERO);
                    self.stale = false;
                }
                Ok(read) => warn!(bus_id, "revert to 0 failed: the driver reports {read}"),
                Err(err) => warn!(bus_id, "revert to 0 failed: {err}"),
            }
        }
        Err(ControlError::Io(format!("GPU clock offsets: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: GpuOcLimits = GpuOcLimits {
        core_max_mhz: 150,
        core_preset_mhz: 100,
        memory_max_mhz: 300,
        memory_preset_mhz: 200,
    };

    fn oc(enabled: bool, core: u32, memory: u32) -> GpuOverclock {
        GpuOverclock {
            enabled,
            core_mhz: core,
            memory_mhz: memory,
        }
    }

    fn offsets(core: i32, memory: i32) -> Offsets {
        Offsets {
            core_mhz: core,
            memory_mhz: memory,
        }
    }

    fn on_ac(mode: ThermalMode, dgpu: DgpuPower) -> Conditions {
        Conditions {
            ac_full_power: Some(true),
            mode: Some(mode),
            effective: None,
            dgpu,
            locked: false,
        }
    }

    const HOOK: Trigger = Trigger {
        force: false,
        may_wake: false,
    };

    #[test]
    fn offsets_are_validated_against_the_firmware_table() {
        assert!(validate(&oc(true, 150, 300), &LIMITS).is_ok());
        assert!(validate(&oc(false, 0, 0), &LIMITS).is_ok());
        for bad in [oc(true, 151, 0), oc(false, 0, 301), oc(true, u32::MAX, 0)] {
            let err = validate(&bad, &LIMITS).unwrap_err();
            assert!(matches!(err, ControlError::InvalidValue(_)), "{err:?}");
        }
    }

    #[test]
    fn only_the_drivers_rounding_is_accepted() {
        let ok = |target, read| accepted(target, read, &LIMITS);
        // What the 82RG's driver does, and the same one step further.
        assert!(ok(offsets(100, 223), offsets(100, 222)));
        assert!(ok(offsets(100, 223), offsets(100, 224)));
        assert!(ok(offsets(100, 223), offsets(98, 225)));
        assert!(ok(offsets(0, 299), offsets(0, 300)));
        assert!(ok(offsets(0, 1), Offsets::ZERO));
        for (target, read) in [
            // More than rounding, also half or twice the value.
            (offsets(100, 223), offsets(100, 220)),
            (offsets(100, 223), offsets(97, 223)),
            (offsets(100, 200), offsets(100, 100)),
            (offsets(100, 200), offsets(100, 400)),
            (offsets(100, 200), Offsets::ZERO),
            // Outside the firmware's ranges.
            (offsets(150, 200), offsets(151, 200)),
            (offsets(100, 300), offsets(100, 302)),
            (offsets(1, 200), offsets(-1, 200)),
            // 0 needs no rounding: a reset must be one.
            (Offsets::ZERO, offsets(0, 2)),
            (offsets(0, 200), offsets(1, 200)),
            (offsets(100, 200), offsets(i32::MIN, i32::MAX)),
        ] {
            assert!(!ok(target, read), "{target} read back as {read}");
        }
    }

    #[test]
    fn offsets_apply_only_off_quiet_on_the_full_power_adapter() {
        let user = oc(true, 100, 200);
        for mode in [
            ThermalMode::Balanced,
            ThermalMode::Performance,
            ThermalMode::Custom,
        ] {
            let c = on_ac(mode, DgpuPower::Active);
            assert_eq!(wanted(&user, &c), offsets(100, 200), "{mode:?}");
        }
        let quiet = on_ac(ThermalMode::Quiet, DgpuPower::Active);
        assert!(wanted(&user, &quiet).is_zero());
        let held_quiet = Conditions {
            effective: Some(ThermalMode::Quiet),
            ..on_ac(ThermalMode::Balanced, DgpuPower::Active)
        };
        assert!(wanted(&user, &held_quiet).is_zero());
        for ac in [Some(false), None] {
            let c = Conditions {
                ac_full_power: ac,
                ..on_ac(ThermalMode::Performance, DgpuPower::Active)
            };
            assert!(wanted(&user, &c).is_zero(), "{ac:?}");
        }
        let unknown_mode = Conditions {
            mode: None,
            ..on_ac(ThermalMode::Performance, DgpuPower::Active)
        };
        assert!(wanted(&user, &unknown_mode).is_zero());
        assert!(
            wanted(
                &oc(false, 100, 200),
                &on_ac(ThermalMode::Performance, DgpuPower::Active)
            )
            .is_zero()
        );
    }

    #[test]
    fn plan_never_wakes_the_dgpu_from_a_hook() {
        let rt = Runtime::default();
        let want = offsets(100, 200);
        assert_eq!(rt.plan(want, DgpuPower::Active, HOOK), Some(want));
        assert_eq!(rt.plan(want, DgpuPower::Suspended, HOOK), None);
        assert_eq!(
            rt.plan(want, DgpuPower::Suspended, Trigger::THERMAL_MODE),
            None
        );
        assert_eq!(
            rt.plan(want, DgpuPower::Suspended, Trigger::USER),
            Some(want)
        );
        for dgpu in [DgpuPower::Off, DgpuPower::Unknown] {
            assert_eq!(rt.plan(want, dgpu, Trigger::USER), None, "{dgpu:?}");
        }
    }

    #[test]
    fn plan_rewrites_only_when_forced_or_different() {
        let want = offsets(100, 200);
        let rt = Runtime {
            applied: Some(want),
            ..Runtime::default()
        };
        assert_eq!(rt.plan(want, DgpuPower::Active, HOOK), None);
        assert_eq!(
            rt.plan(want, DgpuPower::Active, Trigger::THERMAL_MODE),
            Some(want)
        );
        assert_eq!(
            rt.plan(offsets(120, 200), DgpuPower::Active, HOOK),
            Some(offsets(120, 200))
        );
        // A failed attempt waits for the next forced trigger.
        let failed = Runtime {
            failed: Some(want),
            ..Runtime::default()
        };
        assert_eq!(failed.plan(want, DgpuPower::Active, HOOK), None);
        assert_eq!(
            failed.plan(want, DgpuPower::Active, Trigger::THERMAL_MODE),
            Some(want)
        );
    }

    #[test]
    fn plan_resets_only_our_offsets_and_only_on_an_awake_dgpu() {
        let zero = Offsets::ZERO;
        // Never enabled: no NVML call at all.
        assert_eq!(
            Runtime::default().plan(zero, DgpuPower::Active, Trigger::USER),
            None
        );
        let ours = Runtime {
            applied: Some(offsets(100, 200)),
            ..Runtime::default()
        };
        assert_eq!(ours.plan(zero, DgpuPower::Active, HOOK), Some(zero));
        for dgpu in [DgpuPower::Suspended, DgpuPower::Off, DgpuPower::Unknown] {
            assert_eq!(ours.plan(zero, dgpu, Trigger::USER), None, "{dgpu:?}");
        }
        // Enabled by an earlier daemon run.
        let started = Runtime::after_start(&Settings::default().with(oc(true, 100, 200)));
        assert!(started.may_hold_ours());
        assert_eq!(started.plan(zero, DgpuPower::Active, HOOK), Some(zero));
        let reset = Runtime {
            applied: Some(zero),
            ..Runtime::default()
        };
        assert_eq!(reset.plan(zero, DgpuPower::Active, Trigger::USER), None);
    }
}
