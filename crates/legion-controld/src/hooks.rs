//! What the change monitor tells the feature modules after every hardware read.
//!
//! [`crate::service::Ctx`] reads a [`State`] snapshot (sysfs plus the daemon's own knowledge),
//! then hands the previous and the new snapshot to `Firmware::on_refresh` and `Gpu::on_refresh`
//! on the blocking pool, with the hardware lock held. A module that writes anything, or finds that
//! what was read is wrong, returns true and the state is read again before it is announced.

use legion_control_core::{DgpuPower, State};

/// Why the state was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// First read after the daemon claimed its bus name.
    Start,
    /// Poll tick, a `platform_profile` notification, or a GetState that needed a fresh read.
    Poll,
    /// First read at least [`crate::monitor::RESUME_SETTLE`] after logind reported a resume.
    Resume,
    /// Right after one of the daemon's own setters (the modules already know what they did).
    OwnWrite,
}

/// The previous and the new snapshot.
#[derive(Clone, Copy, Debug)]
pub struct Change<'a> {
    pub cause: Cause,
    pub before: &'a State,
    pub after: &'a State,
}

impl Change<'_> {
    /// The selected or the effective thermal mode changed (own write, Fn+Q, charger, firmware).
    pub fn thermal_mode_changed(&self) -> bool {
        self.before.thermal_mode != self.after.thermal_mode
            || self.before.effective_thermal_mode != self.after.effective_thermal_mode
            || self.before.custom_active != self.after.custom_active
    }

    /// The charger was plugged in or out, or the adapter class changed.
    pub fn ac_changed(&self) -> bool {
        self.before.ac_online != self.after.ac_online
            || self.before.ac_full_power != self.after.ac_full_power
    }

    /// Hybrid-Auto released the GPU (or its service ended).
    pub fn gpu_unlocked(&self) -> bool {
        gpu_locked(self.before) && !gpu_locked(self.after)
    }

    /// The dGPU came back to D0 (from D3cold, or from being off the bus).
    pub fn dgpu_woke(&self) -> bool {
        self.before.dgpu != DgpuPower::Active && self.after.dgpu == DgpuPower::Active
    }
}

/// New programs cannot open the NVIDIA GPU (Hybrid-Auto on battery).
pub fn gpu_locked(state: &State) -> bool {
    state.gpu_auto.as_ref().is_some_and(|s| s.state.is_locked())
}

#[cfg(test)]
mod tests {
    use super::*;
    use legion_control_core::{GpuAutoState, GpuAutoStatus, ThermalMode};

    #[test]
    fn change_predicates() {
        let before = State {
            thermal_mode: Some(ThermalMode::Performance),
            ac_online: Some(true),
            dgpu: DgpuPower::Off,
            ..State::default()
        };
        let same = Change {
            cause: Cause::Poll,
            before: &before,
            after: &before,
        };
        assert!(!same.thermal_mode_changed() && !same.ac_changed() && !same.dgpu_woke());

        let after = State {
            ac_online: Some(false),
            effective_thermal_mode: Some(ThermalMode::Balanced),
            dgpu: DgpuPower::Active,
            ..before.clone()
        };
        let change = Change {
            cause: Cause::Poll,
            before: &before,
            after: &after,
        };
        assert!(change.thermal_mode_changed() && change.ac_changed());
        assert!(change.dgpu_woke());
    }

    #[test]
    fn the_end_of_a_lock_is_a_change() {
        let state = |state: Option<GpuAutoState>| State {
            gpu_auto: state.map(|state| GpuAutoStatus {
                version: GpuAutoStatus::VERSION,
                state,
                reason: None,
                holders: Vec::new(),
                awake_ms: 0,
            }),
            ..State::default()
        };
        let all = || GpuAutoState::ALL.into_iter().map(Some).chain([None]);
        for (before, after) in all().flat_map(|b| all().map(move |a| (b, a))) {
            let locked = |s: Option<GpuAutoState>| s.is_some_and(GpuAutoState::is_locked);
            let change = Change {
                cause: Cause::Poll,
                before: &state(before),
                after: &state(after),
            };
            assert_eq!(
                change.gpu_unlocked(),
                locked(before) && !locked(after),
                "{before:?} -> {after:?}"
            );
        }
    }
}
