//! Firmware features: panel overdrive, fans at full
//! speed, the fan curve, Custom mode with its CPU/GPU limits, re-applying Custom after
//! thermal-mode events, AC changes and resume, and the temperature watchdog ([`watchdog`]).
//! On a machine type whose owner tested Custom through lenovo-wmi-other
//! (`Capabilities::mainline_custom`), Custom, its CPU limits and the watchdog go through
//! [`mainline`] instead.
//! The user's choices persist in [`crate::store::FIRMWARE_FILE`] ([`settings`]).
//!
//! The hardware is written only through the setter helpers: [`setter::write_value`] (the
//! write-only `custom_prepare`, and `fan_curve`, which is read back here),
//! [`setter::write_checked`], [`setter::write_verified`] (the Custom limits, always written),
//! [`setter::enter_custom_profile`], and `plan` + `apply` for the revert to Balanced. Every value
//! is validated here first; the kernel module validates again against the firmware's own ranges
//! and reads the firmware back.

mod mainline;
#[cfg(test)]
mod mainline_tests;
mod settings;
#[cfg(test)]
mod tests;
mod watchdog;

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use legion_control_core::profile::HardwareProfile;
use legion_control_core::read::{self, Sysfs};
use legion_control_core::{
    Capabilities, ControlError, CustomLimit, FanCurve, FanCurveLimits, LimitRange, LimitValue,
    State, ThermalMode,
};
use tracing::{error, info, warn};

use crate::hooks::{Cause, Change};
use crate::setter::{self, Hw, Outcome, Request, Target};
use crate::store::Store;
pub(crate) use settings::Settings;
use watchdog::{Event, Watchdog};

/// How often the monitor reads the state while the watchdog is armed or tripped.
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(1);

/// After the switch to `custom`, how many times (and how far apart) the entry checks that the
/// firmware reports Custom as active.
const ACTIVE_CHECKS: u32 = 3;
const ACTIVE_CHECK_DELAY: Duration = Duration::from_millis(100);

/// Owns the firmware settings. Shared through `Arc`; every method is called with the daemon's
/// hardware lock held (setters and hooks never overlap), so the `Mutex` is never contended.
pub struct Firmware {
    store: Store,
    inner: Mutex<Inner>,
}

struct Inner {
    settings: Settings,
    /// The user's last full-speed choice since the daemon started (memory only): what the
    /// watchdog restores, and kept on after a curve write (the kernel switches it off first).
    full_speed_choice: Option<bool>,
    /// Full speed as read when the watchdog tripped, restored if the user made no choice.
    full_speed_before_trip: Option<bool>,
    watchdog: Watchdog,
    /// `custom_active` of the last snapshot (another tool may have entered Custom).
    custom_active_seen: bool,
    /// The firmware's Custom slots may be empty: the daemon just started (after a reboot the
    /// EC RAM holds zeros, a 0 °C GPU target among them) or the system resumed (hibernation).
    /// The next re-apply then runs the whole entry, `custom_prepare` included, not a rewrite.
    slots_unknown: bool,
    /// Custom through lenovo-wmi-other: the limits the last entry or rewrite wrote and read back,
    /// cleared whenever Custom is left.
    applied: Vec<LimitValue>,
    /// Custom through lenovo-wmi-other: the last snapshot's thermal mode was Custom.
    mainline_custom_seen: bool,
}

/// What a state read asks of a selected Custom mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reapply {
    Nothing,
    /// Still active: write the limits and the curve again.
    Rewrite,
    /// Not active, on the full-power adapter: run the whole entry again.
    Enter,
    /// The firmware left Custom (Fn+Q, a reboot, another tool): stop re-applying it.
    Forget,
}

impl Firmware {
    /// Loads [`crate::store::FIRMWARE_FILE`] from the state store.
    pub fn load(store: Store) -> Self {
        let settings = Settings::load(&store);
        Self {
            store,
            inner: Mutex::new(Inner {
                settings,
                full_speed_choice: None,
                full_speed_before_trip: None,
                watchdog: Watchdog::default(),
                custom_active_seen: false,
                slots_unknown: true,
                applied: Vec::new(),
                mainline_custom_seen: false,
            }),
        }
    }

    /// Adjusts the sysfs-derived capabilities once at start-up. Nothing to adjust: every
    /// firmware feature is decided by the kernel module's attributes, or by lenovo-wmi-other's
    /// (`Sysfs::capabilities`).
    pub fn extend_capabilities(&self, _sysfs: &Sysfs, _caps: &mut Capabilities) {}

    /// Adds the daemon's own knowledge to a fresh snapshot: the stored `fan_curve`, the stored
    /// `custom_limits` outside Custom (inside it sysfs reports the firmware's; through
    /// lenovo-wmi-other the ones written, which are never read back by a poll), and
    /// `thermal_warning`. Does not touch the hardware.
    pub fn fill_state(&self, caps: &Capabilities, state: &mut State) {
        if caps.mainline_custom {
            return self.mainline_fill_state(state);
        }
        let inner = self.inner();
        if let Some(curve) = inner.settings.fan_curve {
            state.fan_curve = Some(curve);
        }
        if state.custom_active != Some(true) {
            state.custom_limits = inner.settings.custom_limits.clone();
        }
        state.thermal_warning = inner.watchdog.warning().cloned();
    }

    /// `Some(1 s)` while the watchdog is armed (Custom selected or active) or tripped, `None`
    /// otherwise. Selecting Custom arms the watchdog, so its 1 s
    /// also serves the re-apply on an AC change.
    pub fn poll_interval(&self) -> Option<Duration> {
        let inner = self.inner();
        let custom = inner.custom_active_seen || inner.mainline_custom_seen;
        let watching = inner.armed(custom) || inner.watchdog.is_tripped();
        watching.then_some(WATCHDOG_INTERVAL)
    }

    /// The watchdog, the Custom re-apply and the overdrive re-apply after resume, after every
    /// read (see [`crate::hooks`]). Returns true if it wrote anything. Runs on the blocking pool.
    pub fn on_refresh(&self, hw: &Hw, change: &Change<'_>) -> bool {
        self.on_refresh_at(hw, change, Instant::now())
    }

    fn on_refresh_at(&self, hw: &Hw, change: &Change<'_>, now: Instant) -> bool {
        if hw.caps.mainline_custom {
            return self.mainline_on_refresh(hw, change, now);
        }
        if change.cause == Cause::Resume {
            self.inner().slots_unknown = true;
        }
        // The watchdog first: a curve re-applied below keeps full speed on while it is tripped.
        let mut wrote = self.watch(hw, change, now);
        wrote |= self.reapply_custom(hw, change);
        wrote |= self.reapply_overdrive(hw, change);
        wrote
    }

    /// SetThermalMode("custom"): the
    /// full-power adapter, `custom_prepare` (slot initialisation), `platform_profile`
    /// Performance then `custom`, a check that the firmware runs Custom, every limit in
    /// [`CustomLimit::ALL`] order, then the stored fan curve. Any failure after the profile
    /// switch reverts to Balanced and is reported as an I/O error.
    pub fn enter_custom(&self, hw: &Hw) -> Result<Outcome, ControlError> {
        if hw.caps.mainline_custom {
            return self.mainline_enter(hw);
        }
        // Also for a re-entry: whether this laptop may use Custom at all, and still may.
        if let Some(reason) = custom_mode_refused(hw) {
            return Err(ControlError::NotSupported(format!(
                "custom thermal mode: {reason}"
            )));
        }
        if hw.sysfs.ac_full_power() != Some(true) {
            return Err(ControlError::NotSupported(
                "custom thermal mode needs the full-power adapter".into(),
            ));
        }
        setter::write_value(&hw.sysfs, Target::CustomPrepare, "1")?;
        if let Err(err) = self.switch_to_custom(hw) {
            let reverted = self.leave_custom(hw);
            warn!("entering Custom failed: {err}; {reverted}");
            return Err(ControlError::Io(format!(
                "entering Custom failed ({err}); {reverted}"
            )));
        }
        let mut inner = self.inner();
        inner.slots_unknown = false;
        if !inner.settings.custom_selected {
            inner.settings.custom_selected = true;
            inner.settings.save(&self.store);
        }
        info!("Custom mode entered");
        Ok(Outcome::Written)
    }

    /// After a successful write of a stock mode (Quiet / Balanced / Performance): Custom is no
    /// longer selected.
    pub fn after_thermal_mode(&self, _hw: &Hw, mode: ThermalMode) {
        self.inner().applied.clear();
        if self.set_custom_selected(false) {
            info!(?mode, "Custom mode left");
        }
    }

    /// Panel overdrive (GZ 51, read back through GZ 50). The explicit choice is stored and
    /// written again after a resume if the panel lost it; never at start.
    pub fn set_panel_overdrive(&self, hw: &Hw, on: bool) -> Result<Outcome, ControlError> {
        if !hw.caps.panel_overdrive {
            return Err(ControlError::NotSupported(
                "panel overdrive on this machine".into(),
            ));
        }
        let outcome = setter::write_checked(&hw.sysfs, Target::PanelOverdrive, flag(on))?;
        self.update_settings(|s| s.panel_overdrive = Some(on));
        Ok(outcome)
    }

    /// Fans at full speed (FAN 2, read back through FAN 1). Switching off is refused while the
    /// temperature watchdog holds them.
    pub fn set_fan_full_speed(&self, hw: &Hw, on: bool) -> Result<Outcome, ControlError> {
        if !hw.caps.fan_full_speed {
            return Err(ControlError::NotSupported(
                "fans at full speed on this machine".into(),
            ));
        }
        if !on && self.inner().watchdog.is_tripped() {
            return Err(ControlError::NotSupported(
                "switching full speed off while the temperature watchdog holds it \
                 (an EC temperature is too high)"
                    .into(),
            ));
        }
        let outcome = setter::write_checked(&hw.sysfs, Target::FanFullSpeed, flag(on))?;
        self.inner().full_speed_choice = Some(on);
        Ok(outcome)
    }

    /// Validates and stores the curve; writes it only while Custom is active (it is written
    /// again whenever Custom is entered or re-applied). Refused while the watchdog is tripped.
    pub fn set_fan_curve(&self, hw: &Hw, curve: FanCurve) -> Result<Outcome, ControlError> {
        let limits = hw
            .caps
            .fan_curve
            .ok_or_else(|| ControlError::NotSupported("fan curve on this machine".into()))?;
        if let Some(reason) = custom_refused_now(hw) {
            return Err(ControlError::NotSupported(format!("fan curve: {reason}")));
        }
        if self.inner().watchdog.is_tripped() {
            return Err(ControlError::NotSupported(
                "changing the fan curve while the temperature watchdog holds the fans".into(),
            ));
        }
        validate_curve(&curve, &limits)?;
        // Stored only once the firmware took it, so the reported curve is the applied one.
        let written = hw.sysfs.custom_active() == Some(true);
        if written {
            self.write_curve(hw, &curve)?;
        }
        let stored = self.update_settings(|s| s.fan_curve = Some(curve));
        Ok(if written || stored {
            Outcome::Written
        } else {
            Outcome::Unchanged
        })
    }

    /// Validates against the firmware range and step and stores the value; writes it only
    /// while Custom is active.
    pub fn set_custom_limit(
        &self,
        hw: &Hw,
        limit: CustomLimit,
        value: u32,
    ) -> Result<Outcome, ControlError> {
        if hw.caps.mainline_custom {
            return self.mainline_set_limit(hw, limit, value);
        }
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
        let mut outcome = Outcome::Unchanged;
        if hw.sysfs.custom_active() == Some(true) {
            // Always written (see apply_custom): an equal getter value proves nothing.
            setter::write_verified(&hw.sysfs, Target::CustomLimit(limit), &value.to_string())?;
            outcome = Outcome::Written;
        }
        if self.update_settings(|s| s.set_limit(limit, value)) {
            outcome = Outcome::Written;
        }
        Ok(outcome)
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the settings and stores them if anything changed. Returns whether it did.
    fn update_settings(&self, change: impl FnOnce(&mut Settings)) -> bool {
        let mut inner = self.inner();
        let before = inner.settings.clone();
        change(&mut inner.settings);
        let changed = inner.settings != before;
        if changed {
            inner.settings.save(&self.store);
        }
        changed
    }

    fn set_custom_selected(&self, selected: bool) -> bool {
        self.update_settings(|s| s.custom_selected = selected)
    }

    /// The part of the entry after the slot initialisation.
    fn switch_to_custom(&self, hw: &Hw) -> Result<(), ControlError> {
        setter::enter_custom_profile(&hw.sysfs)?;
        if !wait_custom_active(&hw.sysfs) {
            return Err(ControlError::Io(
                "the firmware does not report Custom as active after the switch".into(),
            ));
        }
        self.apply_custom(hw)
    }

    /// Writes every limit (stored value, else the profile's Custom default) and the stored
    /// curve, else the Balanced preset. Custom must be active (the kernel refuses otherwise).
    fn apply_custom(&self, hw: &Hw) -> Result<(), ControlError> {
        if let Some(reason) = custom_refused_now(hw) {
            return Err(ControlError::NotSupported(format!(
                "custom thermal mode: {reason}"
            )));
        }
        let settings = self.inner().settings.clone();
        let profile = hw.sysfs.support().profile;
        for limit in CustomLimit::ALL {
            let Some(range) = hw.caps.custom_limits.iter().find(|r| r.limit == limit) else {
                continue;
            };
            match limit_value(&settings, range, profile) {
                // Always written: the getter reports the slot, not what the SMU runs now.
                Some(value) => {
                    setter::write_verified(
                        &hw.sysfs,
                        Target::CustomLimit(limit),
                        &value.to_string(),
                    )?;
                }
                None => warn!(
                    limit = limit.key(),
                    "no stored value and no default inside the firmware range; \
                     the firmware keeps its own"
                ),
            }
        }
        self.apply_curve(hw)
    }

    /// The curve part of the Custom sequence. Never leaves Custom on the EC's own Custom table:
    /// it stopped the fans at idle and held ~3800 rpm at 100 °C under load (measured on the 82RG).
    /// Sends the stored curve, else (none stored, or one this firmware no longer accepts) the
    /// Balanced preset, which is then stored so the state reports the curve in use. Deferred
    /// while the watchdog holds the fans (the module switches full speed off before a curve);
    /// the release sends it.
    fn apply_curve(&self, hw: &Hw) -> Result<(), ControlError> {
        let Some(limits) = hw.caps.fan_curve else {
            return Ok(());
        };
        if let Some(reason) = custom_refused_now(hw) {
            return Err(ControlError::NotSupported(format!("fan curve: {reason}")));
        }
        if self.inner().watchdog.is_tripped() {
            warn!("fan curve deferred: the temperature watchdog holds the fans");
            return Ok(());
        }
        let stored = self.inner().settings.fan_curve;
        let curve = match stored {
            Some(curve) => match validate_curve(&curve, &limits) {
                Ok(()) => curve,
                Err(err) => {
                    warn!("the stored fan curve no longer fits this firmware: {err}");
                    limits.default_curve()
                }
            },
            None => limits.default_curve(),
        };
        // The preset always fits limits the kernel reports (DMFS 8..10); fail closed if not.
        validate_curve(&curve, &limits)?;
        self.write_curve(hw, &curve)?;
        if stored != Some(curve) {
            info!(levels = ?curve.levels, "no usable fan curve stored: Balanced preset sent and stored");
            self.update_settings(|s| s.fan_curve = Some(curve));
        }
        Ok(())
    }

    /// Writes a validated curve and checks the module took it. The module switches full speed
    /// off before the curve (as the firmware expects); it is switched on again if the user or
    /// the watchdog wants it.
    fn write_curve(&self, hw: &Hw, curve: &FanCurve) -> Result<(), ControlError> {
        let text = read::format_fan_curve(curve);
        // Without a choice this run (the daemon restarted), keep what the fans were doing.
        let was_full_speed = hw.caps.fan_full_speed
            && setter::read_value(&hw.sysfs, Target::FanFullSpeed).is_ok_and(|v| v == "1");
        let written = setter::write_value(&hw.sysfs, Target::FanCurve, &text).and_then(|()| {
            let back = setter::read_value(&hw.sysfs, Target::FanCurve)?;
            if back == text {
                Ok(())
            } else {
                Err(ControlError::Io(format!(
                    "fan_curve reads {back:?} after writing {text:?}"
                )))
            }
        });
        // The module may have switched full speed off before a failed table write too.
        let keep_full_speed = {
            let inner = self.inner();
            inner.watchdog.is_tripped() || inner.full_speed_choice.unwrap_or(was_full_speed)
        };
        let restored = if keep_full_speed && hw.caps.fan_full_speed {
            setter::write_checked(&hw.sysfs, Target::FanFullSpeed, "1").map(|_| ())
        } else {
            Ok(())
        };
        written.and(restored)
    }

    /// Balanced (the only way out of Custom) and forget the selection. Returns what happened,
    /// for the log and the error message.
    fn leave_custom(&self, hw: &Hw) -> String {
        self.set_custom_selected(false);
        let balanced = Request::ThermalMode(ThermalMode::Balanced.as_profile().to_owned());
        let result = setter::plan(&balanced, &hw.caps, &hw.sysfs)
            .and_then(|write| setter::apply(&hw.sysfs, &write));
        match result {
            Ok(_) => "reverted to Balanced".to_owned(),
            Err(err) => {
                error!("cannot revert to Balanced after a failed Custom entry: {err}");
                format!("reverting to Balanced failed too: {err}")
            }
        }
    }

    /// One watchdog sample. Reads the EC temperatures only while armed or tripped.
    fn watch(&self, hw: &Hw, change: &Change<'_>, now: Instant) -> bool {
        let custom_active = change.after.custom_active == Some(true);
        let armed = {
            let mut inner = self.inner();
            inner.custom_active_seen = custom_active;
            let armed = inner.armed(custom_active);
            if !armed && !inner.watchdog.is_tripped() {
                inner.watchdog.sample(now, false, None, None);
                return false;
            }
            armed
        };
        let (cpu, gpu) = hw.sysfs.ec_temperatures();
        let event = self.inner().watchdog.sample(now, armed, cpu, gpu);
        match event {
            Some(Event::Trip(warning)) => {
                warn!(
                    sensor = %warning.sensor,
                    celsius = warning.celsius,
                    "temperature watchdog tripped: fans forced to full speed"
                );
                self.inner().full_speed_before_trip = change.after.fan_full_speed;
                self.force_full_speed(hw)
            }
            Some(Event::Release) => {
                let restore = {
                    let inner = self.inner();
                    inner
                        .full_speed_choice
                        .or(inner.full_speed_before_trip)
                        .unwrap_or(false)
                };
                info!(
                    full_speed = restore,
                    "temperature watchdog released: both EC temperatures below {} °C",
                    watchdog::RELEASE_C
                );
                // A curve deferred while tripped (Custom entered or re-applied hot): send it
                // now, before full speed goes back to the user's choice.
                let mut wrote = false;
                if custom_active && hw.caps.fan_curve.is_some() {
                    if let Err(err) = self.apply_curve(hw) {
                        warn!("cannot send the fan curve after the release: {err}");
                    }
                    wrote = true;
                }
                if !hw.caps.fan_full_speed {
                    return wrote;
                }
                match setter::write_checked(&hw.sysfs, Target::FanFullSpeed, flag(restore)) {
                    Ok(outcome) => wrote || outcome == Outcome::Written,
                    Err(err) => {
                        warn!("cannot restore the full-speed setting: {err}");
                        true
                    }
                }
            }
            // Something switched full speed off while tripped: on again.
            None if self.inner().watchdog.is_tripped()
                && change.after.fan_full_speed == Some(false) =>
            {
                self.force_full_speed(hw)
            }
            None => false,
        }
    }

    fn force_full_speed(&self, hw: &Hw) -> bool {
        if !hw.caps.fan_full_speed {
            error!("temperature watchdog: the kernel module cannot switch the fans to full speed");
            return false;
        }
        match setter::write_checked(&hw.sysfs, Target::FanFullSpeed, "1") {
            Ok(outcome) => outcome == Outcome::Written,
            Err(err) => {
                error!("temperature watchdog cannot force the fans to full speed: {err}");
                true
            }
        }
    }

    fn reapply_custom(&self, hw: &Hw, change: &Change<'_>) -> bool {
        let (selected, slots_unknown) = {
            let inner = self.inner();
            (inner.settings.custom_selected, inner.slots_unknown)
        };
        if !selected {
            return false;
        }
        if let Some(reason) = custom_mode_refused(hw) {
            return self.forget_custom(hw, change, &reason);
        }
        let action = match reapply_decision(change, || hw.sysfs.custom_selected()) {
            Reapply::Rewrite if slots_unknown => Reapply::Enter,
            action => action,
        };
        match action {
            Reapply::Nothing => false,
            Reapply::Forget => {
                info!(cause = ?change.cause, "the firmware left Custom mode; no longer re-applied");
                self.set_custom_selected(false);
                false
            }
            Reapply::Rewrite => {
                match self.apply_custom(hw) {
                    Ok(()) => {
                        info!(cause = ?change.cause, "Custom limits and fan curve re-applied")
                    }
                    Err(err) => warn!(cause = ?change.cause, "cannot re-apply Custom: {err}"),
                }
                true
            }
            Reapply::Enter => {
                self.reenter(hw, change.cause);
                true
            }
        }
    }

    /// A Custom choice stored where Custom may not be used (another BIOS after an update, a
    /// conflicting module, also one bound since the start, the GPU gone): forgotten. Balanced
    /// only while the firmware still runs Custom, since its limits may be empty or untested; any
    /// other mode is left alone.
    fn forget_custom(&self, hw: &Hw, change: &Change<'_>, reason: &str) -> bool {
        self.set_custom_selected(false);
        let still_custom = hw.sysfs.custom_selected() == Some(true)
            || change.after.thermal_mode == Some(ThermalMode::Custom);
        info!(
            cause = ?change.cause,
            still_custom,
            "Custom mode is not offered on this laptop ({reason}); the stored choice is forgotten",
        );
        if !still_custom {
            return false;
        }
        let reverted = self.leave_custom(hw);
        warn!("the firmware still ran Custom: {reverted}");
        true
    }

    /// The whole entry again. A failure after the profile switch has already reverted to
    /// Balanced; one before it (slot initialisation) may leave the firmware in Custom with
    /// unknown slots, so that is reverted here.
    fn reenter(&self, hw: &Hw, cause: Cause) {
        match self.enter_custom(hw) {
            Ok(_) => info!(?cause, "Custom mode entered again"),
            Err(err) if hw.sysfs.ac_full_power() != Some(true) => {
                info!(?cause, "Custom waits for the full-power adapter: {err}");
            }
            Err(err) => {
                warn!(?cause, "cannot enter Custom again: {err}");
                if hw.sysfs.custom_selected() == Some(true) {
                    let reverted = self.leave_custom(hw);
                    warn!("{reverted}");
                }
            }
        }
    }

    /// After a resume, the stored overdrive choice if the panel lost it.
    fn reapply_overdrive(&self, hw: &Hw, change: &Change<'_>) -> bool {
        if change.cause != Cause::Resume || !hw.caps.panel_overdrive {
            return false;
        }
        let Some(wanted) = self.inner().settings.panel_overdrive else {
            return false;
        };
        if change.after.panel_overdrive != Some(!wanted) {
            return false;
        }
        match setter::write_checked(&hw.sysfs, Target::PanelOverdrive, flag(wanted)) {
            Ok(outcome) => {
                info!(on = wanted, "panel overdrive restored after resume");
                outcome == Outcome::Written
            }
            Err(err) => {
                warn!("cannot restore panel overdrive after resume: {err}");
                true
            }
        }
    }
}

impl Inner {
    /// The watchdog watches while Custom limits or a user fan curve may be in effect.
    fn armed(&self, custom_active: bool) -> bool {
        // Not armed by a curve once Custom is left: the EC returns to its own curve within
        // ~20 s of any stock mode (measured on the 82RG). A tripped watchdog
        // still holds the fans until both readings are below the release point.
        self.settings.custom_selected || custom_active
    }
}

/// Why Custom, its limits and the fan curve may not be used now, in English: the support list
/// read again, since the LenovoLegionLinux module may have been bound or the NVIDIA GPU may have
/// left the PCI bus after the start-up capabilities were made.
/// Reads what `support::of` reads: DMI, the cached PCI ids, `/sys/module`, the links of that
/// module's two drivers and the `driver` link of GameZone's WMI device (and, on a machine type of
/// `LLL_CONFIRMED`, which never gets here, the kernel release and the `name` of each hwmon
/// device). No firmware call.
fn custom_refused_now(hw: &Hw) -> Option<String> {
    hw.sysfs
        .support()
        .custom_mode_refusal()
        .map(|refusal| refusal.reason)
}

/// [`custom_refused_now`], after what the start-up capabilities say of Custom mode itself.
fn custom_mode_refused(hw: &Hw) -> Option<String> {
    if !hw.caps.thermal_modes.contains(&ThermalMode::Custom) {
        return Some(custom_refusal(hw));
    }
    custom_refused_now(hw)
}

/// Why the capabilities have no Custom mode, in English.
fn custom_refusal(hw: &Hw) -> String {
    hw.caps
        .unavailable
        .iter()
        .find(|u| {
            u.feature == legion_control_core::Feature::ThermalMode
                && u.value.as_deref() == Some(ThermalMode::Custom.code())
        })
        .map_or_else(
            || "not offered on this machine".to_owned(),
            |u| u.reason.clone(),
        )
}

/// The re-apply rules for a selected Custom mode.
/// `firmware_selected` reads GZ 45 == 255 (Custom selected in the firmware, active or armed on
/// battery); it is called only when the decision needs it.
fn reapply_decision(change: &Change<'_>, firmware_selected: impl Fn() -> Option<bool>) -> Reapply {
    let active = change.after.custom_active == Some(true);
    let full_ac = change.after.ac_full_power == Some(true);
    match change.cause {
        // The setters did what was needed.
        Cause::OwnWrite => Reapply::Nothing,
        // Still Custom: re-apply. Armed on battery (selected, not active): enter once the
        // full-power adapter is there. Otherwise a reboot or another tool left Custom.
        Cause::Start if active => Reapply::Rewrite,
        Cause::Start if firmware_selected() == Some(true) => {
            if full_ac {
                Reapply::Enter
            } else {
                Reapply::Nothing
            }
        }
        Cause::Start => Reapply::Forget,
        Cause::Resume if active => Reapply::Rewrite,
        Cause::Resume if full_ac => Reapply::Enter,
        Cause::Resume => Reapply::Nothing,
        Cause::Poll => {
            let mode_changed = change.thermal_mode_changed();
            let ac_changed = change.ac_changed();
            if !mode_changed && !ac_changed {
                Reapply::Nothing
            } else if active {
                Reapply::Rewrite
            } else if mode_changed && firmware_selected() != Some(true) {
                // Fn+Q (or another tool) chose a stock mode.
                Reapply::Forget
            } else if ac_changed && full_ac {
                Reapply::Enter
            } else {
                // On battery the firmware keeps Custom armed.
                Reapply::Nothing
            }
        }
    }
}

/// The value entering Custom writes for `range`: the stored one, else the profile's Custom
/// default; `None` (the firmware keeps its value) when neither lies inside the firmware range.
fn limit_value(
    settings: &Settings,
    range: &LimitRange,
    profile: Option<&HardwareProfile>,
) -> Option<u32> {
    if let Some(value) = settings.limit(range.limit) {
        if validate_limit(range, value).is_ok() {
            return Some(value);
        }
        warn!(
            limit = range.limit.key(),
            value, "stored custom limit is outside the firmware range; using the default"
        );
    }
    let slider = profile?
        .custom_sliders
        .iter()
        .find(|s| s.key == range.limit.key())?;
    u32::try_from(slider.custom_default)
        .ok()
        .filter(|&v| validate_limit(range, v).is_ok())
}

fn validate_limit(range: &LimitRange, value: u32) -> Result<(), ControlError> {
    if value < range.min || value > range.max || !(value - range.min).is_multiple_of(range.step) {
        return Err(ControlError::InvalidValue(format!(
            "custom limit {} = {value} (allowed {}..={} in steps of {})",
            range.limit.key(),
            range.min,
            range.max,
            range.step
        )));
    }
    Ok(())
}

/// Mode 1..=3; every level between its minimum (at least 1) and the maximum; non-decreasing.
fn validate_curve(curve: &FanCurve, limits: &FanCurveLimits) -> Result<(), ControlError> {
    if !(1..=3).contains(&curve.mode) {
        return Err(ControlError::InvalidValue(format!(
            "fan curve mode {} (expected 1, 2 or 3)",
            curve.mode
        )));
    }
    for (i, (&level, &min)) in curve.levels.iter().zip(&limits.min_levels).enumerate() {
        let min = min.max(1);
        if level < min || level > limits.max_level {
            return Err(ControlError::InvalidValue(format!(
                "fan curve point {}: level {level} (allowed {min}..={})",
                i + 1,
                limits.max_level
            )));
        }
    }
    if curve.levels.windows(2).any(|pair| pair[1] < pair[0]) {
        return Err(ControlError::InvalidValue(
            "fan curve levels must not decrease".into(),
        ));
    }
    Ok(())
}

/// True once the firmware reports Custom active, checked a few times.
fn wait_custom_active(sysfs: &Sysfs) -> bool {
    (0..ACTIVE_CHECKS).any(|attempt| {
        if attempt > 0 {
            thread::sleep(ACTIVE_CHECK_DELAY);
        }
        sysfs.custom_active() == Some(true)
    })
}

fn flag(on: bool) -> &'static str {
    if on { "1" } else { "0" }
}
