//! The thermal mode per power source (docs/DESIGN.md 4.4): switches the mode when the charger
//! is connected or removed. Off by default.
//!
//! It acts on a *change* of power source only, once it has lasted [`DEBOUNCE`]: the source it last
//! acted on is kept on disk, so a change across a reboot, a suspend or a restart of the service
//! counts too, and nothing else does. What the user picks meanwhile (app, Fn+Q, GNOME) stays until
//! the next change. An unknown power source is no change. The mode goes through
//! [`setter::execute`], exactly like a user's request; only Quiet on a low battery is left as it is.
//!
//! [`PowerModes::look`] is one look at the power source; `crate::monitor` calls it when the kernel
//! reports a change of a power supply, after a resume and while a change is being waited out.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use legion_control_core::follow::{Follower, Step};
use legion_control_core::read::Sysfs;
use legion_control_core::{
    Capabilities, ControlError, PowerSource, PowerSourceModes, State, ThermalMode,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use zruntime::Event;

use crate::setter::{self, Hw, Outcome, Request};
use crate::store::{POWER_MODES_FILE, POWER_MODES_ON_FILE, Store};

const VERSION: u32 = 1;
/// UPower's default for a low battery. GNOME switches to its power saver there, once, and what is
/// written afterwards stays until the battery is empty or charged.
const LOW_BATTERY_PERCENT: u32 = 20;

/// [`POWER_MODES_FILE`]: `{"version":1,"plugged_in":"performance","on_battery":"quiet"}`, kept
/// while the automation is off.
#[derive(Serialize, Deserialize, Debug)]
struct Choice {
    version: u32,
    plugged_in: ThermalMode,
    on_battery: ThermalMode,
}

impl Default for Choice {
    fn default() -> Self {
        Self::from(&PowerSourceModes::default())
    }
}

impl From<&PowerSourceModes> for Choice {
    fn from(modes: &PowerSourceModes) -> Self {
        Self {
            version: VERSION,
            plugged_in: modes.plugged_in,
            on_battery: modes.on_battery,
        }
    }
}

/// [`POWER_MODES_ON_FILE`]: `{"version":1,"acted_on":null|"plugged-in"|"battery"}`. Its existence
/// means on, whatever it holds (the starter unit's condition can check no more).
#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
struct Progress {
    version: u32,
    acted_on: Option<PowerSource>,
}

/// The result of [`PowerModes::look`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// Nothing to do before the next event.
    Idle,
    /// Look again after this long.
    Wait(Duration),
    /// A mode was applied, or tried; true if the hardware was written.
    Acted(bool),
}

/// Owns the setting. Shared through `Arc`; every method that writes is called with the daemon's
/// hardware lock held.
pub struct PowerModes {
    store: Store,
    /// Wakes the loop that calls [`PowerModes::look`].
    wake: Arc<Event>,
    inner: Mutex<Inner>,
}

struct Inner {
    modes: PowerSourceModes,
    follower: Follower,
}

impl PowerModes {
    /// `store`: the state store. Missing or unreadable modes are the defaults.
    pub fn load(store: Store) -> Self {
        let mut choice: Choice = store.load(POWER_MODES_FILE);
        if choice.version != VERSION || !PowerSource::Battery.allows(choice.on_battery) {
            warn!(?choice, "ignoring stored modes per power source");
            choice = Choice::default();
        }
        let enabled = store.exists(POWER_MODES_ON_FILE);
        let progress = if enabled {
            store.load(POWER_MODES_ON_FILE)
        } else {
            Progress::default()
        };
        Self {
            store,
            wake: Arc::new(Event::new()),
            inner: Mutex::new(Inner {
                modes: PowerSourceModes {
                    enabled,
                    plugged_in: choice.plugged_in,
                    on_battery: choice.on_battery,
                },
                follower: Follower {
                    acted_on: progress.acted_on.filter(|_| progress.version == VERSION),
                    changed: None,
                },
            }),
        }
    }

    /// Offered wherever there is a thermal mode to switch to.
    pub fn extend_capabilities(&self, caps: &mut Capabilities) {
        caps.power_source_modes = caps
            .thermal_modes
            .iter()
            .any(|&mode| mode != ThermalMode::Custom);
    }

    pub fn fill_state(&self, state: &mut State) {
        state.power_source_modes = Some(self.inner().modes);
    }

    pub fn is_on(&self) -> bool {
        self.inner().modes.enabled
    }

    pub fn wake(&self) -> &Arc<Event> {
        &self.wake
    }

    /// SetPowerSourceModes. Turning it on applies the mode for the current power source first; if
    /// that fails it stays off. Other modes while it is on wait for the next change.
    pub fn set(&self, hw: &Hw, wanted: PowerSourceModes) -> Result<Outcome, ControlError> {
        if !hw.caps.power_source_modes {
            return Err(ControlError::NotSupported(
                "a thermal mode per power source on this machine".into(),
            ));
        }
        let before = self.inner().modes;
        for source in PowerSource::ALL {
            let mode = wanted.mode_for(source);
            if !source.allows(mode) {
                return Err(ControlError::InvalidValue(
                    "custom thermal mode on battery (it needs the full-power adapter)".into(),
                ));
            }
            // A stored mode may be missing for now (Custom without the kernel module). That must not
            // be in the way of the switch or of the other mode.
            if mode != before.mode_for(source) && !hw.caps.thermal_modes.contains(&mode) {
                return Err(ControlError::NotSupported(format!(
                    "thermal mode {:?} on this machine",
                    mode.code()
                )));
            }
        }
        if wanted == before {
            return Ok(Outcome::Unchanged);
        }
        if PowerSource::ALL.map(|s| wanted.mode_for(s))
            != PowerSource::ALL.map(|s| before.mode_for(s))
        {
            self.store
                .save(POWER_MODES_FILE, &Choice::from(&wanted))
                .map_err(not_stored)?;
            self.inner().modes = PowerSourceModes {
                enabled: before.enabled,
                ..wanted
            };
        }
        match (before.enabled, wanted.enabled) {
            (false, true) => self.turn_on(hw, &wanted)?,
            (true, false) => {
                self.store.remove(POWER_MODES_ON_FILE).map_err(not_stored)?;
                let mut inner = self.inner();
                inner.modes.enabled = false;
                inner.follower = Follower::default();
            }
            _ => {}
        }
        Ok(Outcome::Written)
    }

    fn turn_on(&self, hw: &Hw, modes: &PowerSourceModes) -> Result<(), ControlError> {
        let source = hw.sysfs.power_source();
        match source {
            Some(source) => {
                apply(hw, modes, source)?;
            }
            None => info!("the power source is not known; waiting for it"),
        }
        self.save_progress(source).map_err(not_stored)?;
        let mut inner = self.inner();
        inner.modes.enabled = true;
        inner.follower = Follower {
            acted_on: source,
            changed: None,
        };
        self.wake.notify(usize::MAX);
        Ok(())
    }

    /// The user picked a thermal mode through the daemon. It stays until the next change of power
    /// source, also when the last one is still being waited out.
    pub fn mode_picked(&self, sysfs: &Sysfs) {
        if !self.is_on() {
            return;
        }
        if let Some(source) = sysfs.power_source() {
            self.settle(source);
        }
    }

    /// One look at the power source; applies the mode for a new one that has lasted. Tried once per
    /// change: a failure is logged and waits for the next one like a success, so nothing is ever
    /// repeated against the user or the firmware.
    pub fn look(&self, hw: &Hw, now: Instant) -> Look {
        let (step, modes) = {
            let mut inner = self.inner();
            if !inner.modes.enabled || !hw.caps.power_source_modes {
                return Look::Idle;
            }
            let step = inner.follower.look(now, hw.sysfs.power_source());
            (step, inner.modes)
        };
        match step {
            Step::Nothing => Look::Idle,
            Step::Wait(left) => Look::Wait(left),
            Step::Act(source) => {
                let result = if saves_power(hw, source) {
                    info!("the battery is low and the mode is Quiet already; it stays");
                    Ok(Outcome::Unchanged)
                } else {
                    apply(hw, &modes, source)
                };
                if let Err(err) = &result {
                    warn!(?source, "cannot switch the thermal mode: {err}");
                }
                self.settle(source);
                Look::Acted(result == Ok(Outcome::Written))
            }
        }
    }

    fn settle(&self, source: PowerSource) {
        if !self.inner().follower.settle(source) {
            return;
        }
        if let Err(err) = self.save_progress(Some(source)) {
            // At worst the mode is applied once more when the service starts again.
            warn!("cannot store the power source last acted on: {err}");
        }
    }

    fn save_progress(&self, acted_on: Option<PowerSource>) -> io::Result<()> {
        let progress = Progress {
            version: VERSION,
            acted_on,
        };
        self.store.save(POWER_MODES_ON_FILE, &progress)
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// On a low battery in Quiet, most likely the desktop's power saver: not to be undone.
fn saves_power(hw: &Hw, source: PowerSource) -> bool {
    let low = |percent| percent <= LOW_BATTERY_PERCENT;
    source == PowerSource::Battery
        && hw.sysfs.battery().percent.is_some_and(low)
        && hw.sysfs.thermal_mode() == Some(ThermalMode::Quiet)
}

/// Switches to the mode for `source` the way SetThermalMode does. Custom has its own safe entry,
/// which needs the full-power adapter; when it is refused or fails, Performance it is.
fn apply(hw: &Hw, modes: &PowerSourceModes, source: PowerSource) -> Result<Outcome, ControlError> {
    let switch_to = |mode: ThermalMode| {
        let outcome = setter::execute(hw, &Request::ThermalMode(mode.code().to_owned()))?;
        info!(
            ?source,
            ?mode,
            ?outcome,
            "thermal mode for this power source"
        );
        Ok(outcome)
    };
    match modes.mode_for(source) {
        ThermalMode::Custom => switch_to(ThermalMode::Custom).or_else(|err: ControlError| {
            warn!("Custom cannot be entered: {err}; Performance instead");
            switch_to(ThermalMode::Performance)
        }),
        mode => switch_to(mode),
    }
}

fn not_stored(err: io::Error) -> ControlError {
    ControlError::Io(format!("cannot store the modes per power source: {err}"))
}

#[cfg(test)]
mod tests;
