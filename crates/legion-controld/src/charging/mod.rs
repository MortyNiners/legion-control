//! The charging mode after a start (docs/ARCHITECTURE.md, rule 15; docs/DESIGN.md 4.5).
//!
//! The mode lives in the EC, so the firmware, BIOS setup or another system can change it while
//! Linux is not running: on the 82RG it was Conservation before a restart and Rapid charge right
//! after it, with a stop in BIOS setup in between. The service keeps the mode the user chose through
//! it and the last mode it read, with the boot it read it in ([`CHARGING_FILE`]). At the first look
//! of a run in another boot ([`Charging::look`]), a mode other than the one read last was changed
//! while Linux was off: the choice is written back once, through the path of SetBatteryMode, logged
//! and reported in `State::battery_mode_restore` for the rest of that boot. A failure is reported
//! the same way and not tried again. Every other change is the user's (the app, GNOME's battery
//! setting through UPower, another tool, the firmware while the system runs, or one that a restart
//! of the service finds in the same boot, or GNOME's "Preserve battery health" put back by UPower at
//! its start): it becomes the choice and is never undone. When the service stops (at shutdown) and
//! before the system sleeps, it reads the mode once more ([`Charging::before_off`]), so that a change
//! late in a boot is not taken for one made while the laptop was off.
//!
//! Nothing is written while no mode was chosen through the service, without charging modes on this
//! machine (`Capabilities::battery_modes`: the kernel, the battery's name, the write permission, the
//! support list), when the mode is unknown or cannot be read, for a choice that is no longer offered,
//! or where one boot cannot be told from another ([`Sysfs::boot_id`]).
//!
//! [`Sysfs::boot_id`]: legion_control_core::read::Sysfs::boot_id

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use legion_control_core::{BatteryMode, BatteryModeRestore, Capabilities, State};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};
use zruntime::Event;

use crate::hooks::Change;
use crate::setter::{self, Hw, Request};
use crate::store::{CHARGING_FILE, Store};

const VERSION: u32 = 1;

/// [`CHARGING_FILE`], from the first choice on: `{"version":1,"chosen":"conservation",
/// "seen":"conservation","boot":null|"<32 hex digits>","restore":null|{"boot":"…","found":"rapid",
/// "chosen":"conservation","restored":true,"at_unix_s":…}}`. Its existence is also a condition of
/// `legion-control-power-modes.service`, which starts the service at boot.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Record {
    version: u32,
    /// The user's mode: chosen through the service, or found changed while the system ran.
    chosen: BatteryMode,
    /// The mode the service read last.
    seen: BatteryMode,
    /// The boot it read `seen` in; `None` when that could not be told.
    boot: Option<String>,
    /// The last time the choice was set back, or could not be.
    #[serde(default)]
    restore: Option<Restore>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Restore {
    /// The boot it happened in: reported during that boot only.
    boot: String,
    #[serde(flatten)]
    report: BatteryModeRestore,
}

/// What one look does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The mode and the boot are those read last.
    Nothing,
    /// Remember the mode read now, and this boot; the choice stays.
    Note,
    /// Changed while the system ran: the mode read now is the user's choice.
    Adopt,
    /// Conservation at the start of a new boot while GNOME's "Preserve battery health" is on:
    /// UPower set it at its own start, in this boot, so it was changed while the system ran. As
    /// [`Step::Adopt`], with its own log line.
    Upower,
    /// Changed while Linux was off: write the choice back.
    Restore,
}

/// What a look at `current` does. `boot`: this boot; `start`: the first look of this run of the
/// service; `offered`: the charging modes it may write; `upower`: GNOME's "Preserve battery
/// health" is on ([`Sysfs::upower_charge_limit_on`]), read for the first look.
///
/// [`Sysfs::upower_charge_limit_on`]: legion_control_core::read::Sysfs::upower_charge_limit_on
fn decide(
    record: &Record,
    current: BatteryMode,
    boot: Option<&str>,
    start: bool,
    offered: &[BatteryMode],
    upower: bool,
) -> Step {
    if current == record.seen {
        return match record.boot.as_deref() == boot {
            true => Step::Nothing,
            false => Step::Note,
        };
    }
    // Where that cannot be told, the change may have been somebody's while the system ran.
    let new_boot = matches!((boot, record.boot.as_deref()), (Some(now), Some(then)) if now != then);
    if !start || !new_boot {
        return Step::Adopt;
    }
    if current == record.chosen || !offered.contains(&record.chosen) {
        return Step::Note;
    }
    // UPower puts GNOME's switch back at each of its starts, before the service's first look
    // (`After=upower.service`): never fought. Another mode was not UPower's doing.
    if upower && current == BatteryMode::Conservation {
        return Step::Upower;
    }
    Step::Restore
}

/// Owns the choice. Every method that writes is called with the daemon's hardware lock held.
pub struct Charging {
    store: Store,
    /// This boot ([`Sysfs::boot_id`]); `None`: nothing is set back.
    ///
    /// [`Sysfs::boot_id`]: legion_control_core::read::Sysfs::boot_id
    boot: Option<String>,
    inner: Mutex<Inner>,
    /// Notified when the first choice is stored: from then on the mode is read before a sleep.
    chosen: Event,
}

struct Inner {
    /// `None` until a mode is chosen through the service.
    record: Option<Record>,
    /// This run of the service has looked once: what changes now changes while it runs.
    looked: bool,
}

impl Charging {
    /// `store`: the state store; `boot`: this boot's ID.
    pub fn load(store: Store, boot: Option<String>) -> Self {
        let record = store
            .load::<Option<Record>>(CHARGING_FILE)
            .filter(|record| {
                let known = record.version == VERSION;
                if !known {
                    warn!(
                        version = record.version,
                        "ignoring the stored charging mode of an unknown version"
                    );
                }
                known
            });
        Self {
            store,
            boot,
            inner: Mutex::new(Inner {
                record,
                looked: false,
            }),
            chosen: Event::new(),
        }
    }

    /// The mode is to be read before the system sleeps ([`Charging::before_off`]): a choice is
    /// stored and could be set back (`caps`: the service's).
    pub fn looks_before_sleep(&self, caps: &Capabilities) -> bool {
        caps.battery_mode_restore && self.inner().record.is_some()
    }

    /// Notified when the first choice is stored ([`Charging::looks_before_sleep`] may change).
    pub fn chosen(&self) -> &Event {
        &self.chosen
    }

    /// Offered with the charging modes, where boots can be told apart.
    pub fn extend_capabilities(&self, caps: &mut Capabilities) {
        caps.battery_mode_restore = !caps.battery_modes.is_empty() && self.boot.is_some();
    }

    /// What was done at this boot's start, for the whole boot.
    pub fn fill_state(&self, state: &mut State) {
        let inner = self.inner();
        let restore = inner.record.as_ref().and_then(|r| r.restore.as_ref());
        state.battery_mode_restore = restore
            .filter(|restore| Some(restore.boot.as_str()) == self.boot.as_deref())
            .map(|restore| restore.report);
    }

    /// SetBatteryMode succeeded: `name` is the user's choice, as the mode now.
    pub fn picked(&self, name: &str) {
        let Some(mode) = BatteryMode::from_code(name) else {
            return;
        };
        let mut inner = self.inner();
        inner.looked = true;
        let before = inner.record.clone();
        let record = Record {
            version: VERSION,
            chosen: mode,
            seen: mode,
            boot: self.boot.clone(),
            // A failure to set the mode back no longer holds.
            restore: before
                .as_ref()
                .and_then(|r| r.restore.clone())
                .filter(|r| r.report.restored),
        };
        if before.as_ref() != Some(&record) {
            self.save(&record);
            inner.record = Some(record);
        }
        drop(inner);
        if before.is_none() {
            self.chosen.notify(usize::MAX);
        }
    }

    /// After every read of the state (`crate::hooks`). True when the hardware was written.
    pub fn on_refresh(&self, hw: &Hw, change: &Change<'_>) -> bool {
        self.look(hw, change.after.battery_mode)
    }

    /// The laptop may be off next: the service stops (at shutdown, or for an update), or the system
    /// is about to sleep, from which it may not come back (an empty battery, a hibernation image that
    /// is not resumed). The mode read now is the one this boot ends with, so a change made in it is
    /// not taken for one made while the laptop was off. Reads the battery only while a choice is
    /// stored, and never writes it.
    pub fn before_off(&self, hw: &Hw) {
        {
            let inner = self.inner();
            if inner.record.is_none() || !inner.looked {
                return;
            }
        }
        self.look(hw, read_mode(hw));
    }

    /// One look at `current`, the mode just read ([`decide`]). True when the hardware was written.
    pub fn look(&self, hw: &Hw, current: Option<BatteryMode>) -> bool {
        let (record, current, start) = {
            let mut inner = self.inner();
            let start = !std::mem::replace(&mut inner.looked, true);
            match (inner.record.clone(), current) {
                (Some(record), Some(current)) => (record, current, start),
                // Never chosen, unknown or unreadable: nothing to compare.
                _ => return false,
            }
        };
        let boot = self.boot.as_deref();
        // Only the first look of a run can set the mode back.
        let upower = start && hw.sysfs.upower_charge_limit_on();
        let offered = &hw.caps.battery_modes;
        let step = decide(&record, current, boot, start, offered, upower);
        let mut next = Record {
            seen: current,
            boot: self.boot.clone(),
            ..record.clone()
        };
        let wrote = match step {
            Step::Nothing => return false,
            Step::Note => {
                if current != record.chosen && current != record.seen {
                    info!(
                        found = ?current,
                        chosen = ?record.chosen,
                        "the charging mode was changed while the laptop was off, but the choice \
                         is not offered now; it is left as it is"
                    );
                } else {
                    debug!(mode = ?current, "charging mode noted for this boot");
                }
                false
            }
            Step::Adopt => {
                let when = match start {
                    false => "while the service ran",
                    true if boot.is_none() || record.boot.is_none() => {
                        "at a time that cannot be told (boots cannot be told apart)"
                    }
                    true => "in this boot, before the service started again",
                };
                info!(
                    from = ?record.chosen,
                    to = ?current,
                    "the charging mode was changed {when}; it is the choice now"
                );
                next.chosen = current;
                // A failure to set the mode back no longer holds.
                next.restore = next.restore.filter(|r| r.report.restored);
                false
            }
            Step::Upower => {
                info!(
                    from = ?record.chosen,
                    to = ?current,
                    "GNOME's \"Preserve battery health\" is on: UPower set the charging mode at its \
                     start in this boot; it is the choice now, not set back"
                );
                next.chosen = current;
                next.restore = next.restore.filter(|r| r.report.restored);
                false
            }
            Step::Restore => {
                self.restore(hw, &mut next, current);
                true
            }
        };
        self.save(&next);
        self.inner().record = Some(next);
        wrote
    }

    /// Writes the choice back, once, the way SetBatteryMode does (validated and read back).
    fn restore(&self, hw: &Hw, record: &mut Record, found: BatteryMode) {
        let chosen = record.chosen;
        let result = setter::execute(hw, &Request::BatteryMode(chosen.code().to_owned()));
        let restored = match result {
            Ok(outcome) => {
                info!(
                    ?found,
                    ?chosen,
                    ?outcome,
                    "the charging mode was changed while the laptop was off; set back to the choice"
                );
                true
            }
            Err(err) => {
                warn!(
                    ?found,
                    ?chosen,
                    "the charging mode was changed while the laptop was off and cannot be set \
                     back: {err}; not tried again"
                );
                false
            }
        };
        record.seen = match restored {
            true => chosen,
            // Whatever the failed write left.
            false => read_mode(hw).unwrap_or(found),
        };
        record.restore = Some(Restore {
            boot: self.boot.clone().unwrap_or_default(),
            report: BatteryModeRestore {
                found,
                chosen,
                restored,
                at_unix_s: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs()),
            },
        });
    }

    fn save(&self, record: &Record) {
        if let Err(err) = self.store.save(CHARGING_FILE, record) {
            // At worst the next start compares with an older reading.
            warn!("cannot store the charging mode: {err}");
        }
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The mode the battery charges in now.
fn read_mode(hw: &Hw) -> Option<BatteryMode> {
    let active = hw.sysfs.charge_types()?.active?;
    BatteryMode::from_charge_type(&active)
}

#[cfg(test)]
mod tests;
