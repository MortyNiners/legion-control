//! Custom mode through the standard drivers (docs/DESIGN.md §4.1.1), on a machine type of
//! `support::MAINLINE_TESTED` whose owner tested it (`Capabilities::mainline_custom`): Custom is
//! GameZone's `custom` profile, and its CPU limits are the `current_value` files of
//! lenovo-wmi-other ([`Target::MainlineLimit`]). There is no slot initialisation, no fan curve and
//! no full speed, so the rules differ from our kernel module's:
//!
//! - entry only while the laptop's own adapter input is online (`online` of the `Mains` supply;
//!   without our module the full-power adapter cannot be told from a weaker one on that input),
//!   then Performance, `custom`, every limit (the stored value, else the firmware's default) and
//!   a check of all of them and of the mode; any failure reverts to Balanced;
//! - on battery Custom is left for Balanced and the choice is forgotten;
//! - a mode that cannot be read counts as Custom for leaving it, never for writing its limits;
//! - the watchdog reads the CPU's package temperature alone and leaves Custom for Balanced when
//!   it stays at the CPU temperature limit in use plus 5 °C, or cannot be read, for 5 s;
//! - polls never read a `current_value` (a firmware call): only a limit change in Custom reads
//!   the mode once.

use std::time::Instant;

use legion_control_core::{
    ControlError, CustomLimit, LimitValue, State, ThermalMode, WatchdogAction,
};
use tracing::{info, warn};

use super::watchdog::{Event, Points};
use super::{Firmware, custom_mode_refused, custom_refused_now, validate_limit};
use crate::hooks::{Cause, Change};
use crate::setter::{self, Hw, Outcome, Target};

/// What a state read asks of a selected Custom mode through lenovo-wmi-other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MainlineAction {
    Nothing,
    /// Still Custom: write the limits again (the firmware may have put its own back).
    Rewrite,
    /// The whole entry again.
    Enter,
    /// On battery: Balanced, and the choice is forgotten.
    Leave,
    /// The firmware left Custom (Fn+Q, another tool, a reboot): stop re-applying it.
    Forget,
}

impl Firmware {
    /// SetThermalMode("custom") and every re-entry: the checks, then Performance, `custom` and the
    /// limits ([`Self::mainline_write_limits`]). A failure from the profile switch on reverts to
    /// Balanced and is reported as an I/O error.
    pub(super) fn mainline_enter(&self, hw: &Hw) -> Result<Outcome, ControlError> {
        if let Some(reason) = custom_mode_refused(hw) {
            return Err(ControlError::NotSupported(format!(
                "custom thermal mode: {reason}"
            )));
        }
        if self.inner().watchdog.is_tripped() {
            return Err(ControlError::NotSupported(
                "custom thermal mode while the temperature watchdog holds it (the CPU is too hot)"
                    .into(),
            ));
        }
        if hw.sysfs.ac_online() != Some(true) {
            return Err(ControlError::NotSupported(
                "custom thermal mode needs the full-power adapter".into(),
            ));
        }
        // Everything is there before anything is written.
        if hw.sysfs.cpu_package_celsius().is_none() {
            return Err(ControlError::Io(
                "custom thermal mode: the CPU's temperature cannot be read".into(),
            ));
        }
        if let Some(range) = hw
            .caps
            .custom_limits
            .iter()
            .find(|range| !Target::MainlineLimit(range.limit).path(&hw.sysfs).is_file())
        {
            return Err(ControlError::Io(format!(
                "custom thermal mode: lenovo-wmi-other no longer has the limit {}",
                range.limit.key()
            )));
        }
        let entered =
            setter::enter_custom_profile(&hw.sysfs).and_then(|()| self.mainline_write_limits(hw));
        let applied = match entered {
            Ok(applied) => applied,
            Err(err) => {
                let reverted = self.mainline_leave(hw);
                warn!("entering Custom failed: {err}; {reverted}");
                return Err(ControlError::Io(format!(
                    "entering Custom failed ({err}); {reverted}"
                )));
            }
        };
        let mut inner = self.inner();
        inner.slots_unknown = false;
        inner.applied = applied;
        if !inner.settings.custom_selected {
            inner.settings.custom_selected = true;
            inner.settings.save(&self.store);
        }
        info!(limits = ?inner.applied, "Custom mode entered");
        Ok(Outcome::Written)
    }

    /// Writes every limit of the capabilities in [`CustomLimit::ALL`] order: the stored value
    /// where the start-up range and the driver's range now both take it, else the firmware's own
    /// default. Then reads every one again and the mode once: the firmware may clamp a value or
    /// leave Custom. Returns what was written.
    fn mainline_write_limits(&self, hw: &Hw) -> Result<Vec<LimitValue>, ControlError> {
        let settings = self.inner().settings.clone();
        let mut applied = Vec::new();
        for limit in CustomLimit::ALL {
            let Some(range) = hw.caps.custom_limits.iter().find(|r| r.limit == limit) else {
                continue;
            };
            let live = hw.sysfs.mainline_limit_range(limit).ok_or_else(|| {
                ControlError::Io(format!(
                    "custom limit {}: lenovo-wmi-other no longer reports its range",
                    limit.key()
                ))
            })?;
            let stored = settings.limit(limit).filter(|&value| {
                let fits =
                    validate_limit(range, value).is_ok() && validate_limit(&live, value).is_ok();
                if !fits {
                    warn!(
                        limit = limit.key(),
                        value,
                        "stored custom limit is outside the firmware range; using the default"
                    );
                }
                fits
            });
            let value = match stored.or(live.default) {
                Some(value) => value,
                None => {
                    return Err(ControlError::Io(format!(
                        "custom limit {}: no default",
                        limit.key()
                    )));
                }
            };
            setter::write_verified(&hw.sysfs, Target::MainlineLimit(limit), &value.to_string())?;
            applied.push(LimitValue { limit, value });
        }
        for written in &applied {
            let back = setter::read_value(&hw.sysfs, Target::MainlineLimit(written.limit))?;
            if back != written.value.to_string() {
                return Err(ControlError::Io(format!(
                    "custom limit {} reads {back:?} after writing {}",
                    written.limit.key(),
                    written.value
                )));
            }
        }
        if hw.sysfs.mode_reading().mode != Some(ThermalMode::Custom) {
            return Err(ControlError::Io(
                "GameZone no longer reports Custom after the limits were written".into(),
            ));
        }
        Ok(applied)
    }

    /// SetCustomLimit: validated against the start-up range and the driver's range now, written
    /// only while Custom runs (one read of the mode) on the adapter and the watchdog does not hold
    /// it, then stored. A write the kernel refuses is reported and not stored; one that does not
    /// stick leaves Custom for Balanced.
    pub(super) fn mainline_set_limit(
        &self,
        hw: &Hw,
        limit: CustomLimit,
        value: u32,
    ) -> Result<Outcome, ControlError> {
        let range = hw
            .caps
            .custom_limits
            .iter()
            .find(|r| r.limit == limit)
            .ok_or_else(|| {
                ControlError::NotSupported(format!("custom limit {} on this machine", limit.key()))
            })?;
        if let Some(reason) = custom_refused_now(hw) {
            return Err(ControlError::NotSupported(format!(
                "custom limit {}: {reason}",
                limit.key()
            )));
        }
        validate_limit(range, value)?;
        let live = hw.sysfs.mainline_limit_range(limit).ok_or_else(|| {
            ControlError::Io(format!(
                "custom limit {}: lenovo-wmi-other no longer reports its range",
                limit.key()
            ))
        })?;
        validate_limit(&live, value)?;
        let mut outcome = Outcome::Unchanged;
        let tripped = self.inner().watchdog.is_tripped();
        if !tripped
            && hw.sysfs.ac_online() == Some(true)
            && hw.sysfs.mode_reading().mode == Some(ThermalMode::Custom)
        {
            match setter::write_verified(
                &hw.sysfs,
                Target::MainlineLimit(limit),
                &value.to_string(),
            ) {
                Ok(()) => {
                    let mut inner = self.inner();
                    inner.applied.retain(|v| v.limit != limit);
                    inner.applied.push(LimitValue { limit, value });
                    inner.applied.sort_by_key(|v| v.limit);
                    outcome = Outcome::Written;
                }
                Err(err @ (ControlError::InvalidValue(_) | ControlError::NotSupported(_))) => {
                    return Err(err);
                }
                Err(err) => {
                    let reverted = self.mainline_leave(hw);
                    warn!(
                        limit = limit.key(),
                        "cannot write a custom limit: {err}; {reverted}"
                    );
                    return Err(ControlError::Io(format!(
                        "custom limit {}: {err}; {reverted}",
                        limit.key()
                    )));
                }
            }
        }
        if self.update_settings(|s| s.set_limit(limit, value)) {
            outcome = Outcome::Written;
        }
        Ok(outcome)
    }

    /// The limits in effect while Custom runs (what was written), else the stored ones; the
    /// watchdog's warning. Reads nothing.
    pub(super) fn mainline_fill_state(&self, state: &mut State) {
        let inner = self.inner();
        let custom = state.thermal_mode == Some(ThermalMode::Custom);
        state.custom_limits = if custom && !inner.applied.is_empty() {
            inner.applied.clone()
        } else {
            inner.settings.custom_limits.clone()
        };
        state.thermal_warning = inner.watchdog.warning().cloned();
    }

    /// The watchdog, then the re-apply rules, after every read. Returns true if it wrote.
    pub(super) fn mainline_on_refresh(&self, hw: &Hw, change: &Change<'_>, now: Instant) -> bool {
        {
            let mut inner = self.inner();
            if change.cause == Cause::Resume {
                inner.slots_unknown = true;
            }
            inner.mainline_custom_seen = change.after.thermal_mode == Some(ThermalMode::Custom);
        }
        let mut wrote = self.mainline_watch(hw, change, now);
        wrote |= self.mainline_reapply(hw, change);
        wrote
    }

    /// One watchdog sample of the CPU's package temperature, read only while Custom is selected
    /// or runs, or while it is tripped. A trip leaves Custom for Balanced; while it holds, Custom
    /// chosen again (by another tool) is left again.
    fn mainline_watch(&self, hw: &Hw, change: &Change<'_>, now: Instant) -> bool {
        let custom = change.after.thermal_mode == Some(ThermalMode::Custom);
        let armed = {
            let mut inner = self.inner();
            let limit = inner
                .applied
                .iter()
                .find(|v| v.limit == CustomLimit::CpuTempLimit)
                .map(|v| v.value);
            inner
                .watchdog
                .configure(Points::mainline(limit), WatchdogAction::LeftCustom);
            let armed = inner.settings.custom_selected || custom;
            if !armed && !inner.watchdog.is_tripped() {
                inner.watchdog.sample(now, false, None, None);
                return false;
            }
            armed
        };
        let cpu = hw.sysfs.cpu_package_celsius();
        let event = self.inner().watchdog.sample(now, armed, cpu, None);
        match event {
            Some(Event::Trip(warning)) => {
                warn!(
                    sensor = %warning.sensor,
                    celsius = warning.celsius,
                    "temperature watchdog tripped: Custom mode is left for Balanced"
                );
                // Also when the mode was not read: Custom may still run.
                if custom || mode_unknown(change.after) {
                    let reverted = self.mainline_leave(hw);
                    warn!("{reverted}");
                    true
                } else {
                    // Another mode runs: nothing to leave, the choice is forgotten.
                    self.mainline_forget();
                    false
                }
            }
            Some(Event::Release) => {
                info!(
                    "temperature watchdog released: the CPU is below {} °C",
                    super::watchdog::RELEASE_C
                );
                false
            }
            None if custom && self.inner().watchdog.is_tripped() => {
                let reverted = self.mainline_leave(hw);
                warn!("Custom mode while the temperature watchdog holds it: {reverted}");
                true
            }
            None => false,
        }
    }

    /// What a selected Custom needs after a read ([`mainline_decision`]).
    fn mainline_reapply(&self, hw: &Hw, change: &Change<'_>) -> bool {
        let (selected, slots_unknown) = {
            let inner = self.inner();
            (inner.settings.custom_selected, inner.slots_unknown)
        };
        if selected && let Some(reason) = custom_mode_refused(hw) {
            self.inner().applied.clear();
            return self.forget_custom(hw, change, &reason);
        }
        let action = match mainline_decision(change, selected) {
            MainlineAction::Rewrite if slots_unknown => MainlineAction::Enter,
            action => action,
        };
        match action {
            MainlineAction::Nothing => false,
            MainlineAction::Forget => {
                info!(cause = ?change.cause, "the firmware left Custom mode; no longer re-applied");
                self.mainline_forget();
                false
            }
            MainlineAction::Leave => {
                let reverted = self.mainline_leave(hw);
                info!(cause = ?change.cause, "Custom left on battery: {reverted}");
                true
            }
            MainlineAction::Rewrite => {
                match self.mainline_write_limits(hw) {
                    Ok(applied) => {
                        info!(cause = ?change.cause, limits = ?applied, "Custom limits written again");
                        self.inner().applied = applied;
                    }
                    Err(err) => {
                        let reverted = self.mainline_leave(hw);
                        warn!(cause = ?change.cause, "cannot write the Custom limits again: {err}; {reverted}");
                    }
                }
                true
            }
            MainlineAction::Enter => {
                match self.mainline_enter(hw) {
                    Ok(_) => info!(cause = ?change.cause, "Custom mode entered again"),
                    Err(err) => {
                        warn!(cause = ?change.cause, "cannot enter Custom again: {err}");
                        // A failure before the first write leaves the firmware as it was.
                        self.mainline_forget();
                        if hw.sysfs.mode_reading().mode == Some(ThermalMode::Custom) {
                            let reverted = self.mainline_leave(hw);
                            warn!("{reverted}");
                        }
                    }
                }
                true
            }
        }
    }

    /// Balanced, and the choice and the limits in effect forgotten.
    fn mainline_leave(&self, hw: &Hw) -> String {
        self.inner().applied.clear();
        self.leave_custom(hw)
    }

    /// The choice and the limits in effect forgotten, nothing written.
    fn mainline_forget(&self) {
        self.inner().applied.clear();
        self.set_custom_selected(false);
    }
}

/// GameZone's mode was not read (the read failed, or a name we do not know) and Extreme does not
/// run: Custom may still run.
fn mode_unknown(state: &State) -> bool {
    state.thermal_mode.is_none() && !state.extreme_active
}

/// The re-apply rules of Custom through lenovo-wmi-other (docs/DESIGN.md §4.1.1). Custom is the
/// mode GameZone reports; plugged in is the laptop's own adapter input online.
pub(super) fn mainline_decision(change: &Change<'_>, selected: bool) -> MainlineAction {
    let custom = change.after.thermal_mode == Some(ThermalMode::Custom);
    let plugged = change.after.ac_online == Some(true);
    if !selected {
        return MainlineAction::Nothing;
    }
    match change.cause {
        // The setters did what was needed. What this read saw is the next poll's to act on.
        Cause::OwnWrite => MainlineAction::Nothing,
        // Custom may still run: on battery it is left as if it did. Plugged in, the choice and
        // the watchdog stay, and the next read of the mode decides.
        _ if mode_unknown(change.after) => {
            if plugged {
                MainlineAction::Nothing
            } else {
                MainlineAction::Leave
            }
        }
        Cause::Start | Cause::Resume => match (custom, plugged) {
            // The limits may be the firmware's again after a restart of the service or a resume.
            (true, true) => MainlineAction::Enter,
            (true, false) => MainlineAction::Leave,
            // Back from a sleep that cost the firmware its mode.
            (false, true) if change.cause == Cause::Resume => MainlineAction::Enter,
            // A reboot, or another tool: the choice is no longer the firmware's.
            (false, _) => MainlineAction::Forget,
        },
        // What runs decides, not only what changed since the last read: the read after one of
        // our own writes (a limit stored on battery, the keyboard light) may have seen the
        // charger go or Fn+Q first.
        Cause::Poll => match (custom, plugged) {
            // On battery Custom does not stay.
            (true, false) => MainlineAction::Leave,
            // Fn+Q (or another tool) chose a stock mode, or the charger went while one ran.
            (false, _) => MainlineAction::Forget,
            // Plugged in again or Custom again: the firmware may have put its own limits back.
            (true, true) if change.thermal_mode_changed() || change.ac_changed() => {
                MainlineAction::Rewrite
            }
            (true, true) => MainlineAction::Nothing,
        },
    }
}
