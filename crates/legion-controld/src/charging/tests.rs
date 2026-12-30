//! When the charging mode is set back (the table of [`decide`]), and what that does to fake
//! laptops: the reference laptop and a laptop of the support list's basic functions.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use legion_control_core::BatteryMode::{Conservation, Normal, Rapid};
use legion_control_core::paths;
use legion_control_core::read::BOOT_ID_ENV;
use legion_control_core::support::ModelStatus;
use tempfile::TempDir;

use super::Rapid as Told;
use super::simulated::{Battery, Charger, Firmware, Switches, Writes};
use super::*;
use crate::hooks::Cause;
use crate::setter::testing::{fake_laptop, hw, put};
use crate::setter::written;

const A: &str = "5d1c9e0a7b3f4e629a18c04f6b2d8e75";
const B: &str = "0f8e2d6c4b1a49e8a7c3d5b9e1f20a64";
const C: &str = "9b7a3e5d1c2f48a6b0e4d8c6f2a1b3e7";

/// Read in `boot` with the charger connected.
fn record(chosen: BatteryMode, seen: BatteryMode, boot: Option<&str>) -> Record {
    Record {
        version: VERSION,
        chosen,
        seen,
        exact: Some(true),
        rapid: true,
        boot: boot.map(str::to_owned),
        restore: None,
    }
}

/// What was stored, the mode now, this boot, the first look of the run, what is offered, whether
/// GNOME's "Preserve battery health" is on (UPower's file), the step. The laptop's own charger is
/// connected, and has been, and the mode is read for a while.
type Case<'a> = (
    &'a Record,
    BatteryMode,
    Option<&'a str>,
    bool,
    &'a [BatteryMode],
    bool,
    Step,
);

#[test]
fn the_decision_table() {
    use Step::{Adopt, Note, Nothing, Restore, Upower};
    let all = BatteryMode::ALL;
    let chosen = record(Conservation, Conservation, Some(A));
    // It could not be set back: Rapid stayed.
    let failed = record(Conservation, Rapid, Some(A));
    let never_told = record(Conservation, Conservation, None);
    let rapid = record(Rapid, Rapid, Some(A));
    let normal = record(Normal, Normal, Some(A));
    let no_rapid = [Normal, Conservation];
    let cases: &[Case<'_>] = &[
        // The same mode in the same boot: a look like any other.
        (&chosen, Conservation, Some(A), true, &all, false, Nothing),
        (&chosen, Conservation, Some(A), false, &all, false, Nothing),
        // The same mode in a new boot, or where the boot is unknown now: remembered.
        (&chosen, Conservation, Some(B), true, &all, false, Note),
        (&chosen, Conservation, None, true, &all, false, Note),
        // Changed while the service runs: whoever did it, it is the choice now.
        (&chosen, Rapid, Some(A), false, &all, false, Adopt),
        (&chosen, Rapid, Some(B), false, &all, false, Adopt),
        (&normal, Rapid, Some(A), false, &all, false, Adopt),
        (&rapid, Normal, Some(A), false, &all, false, Adopt),
        // Found by a restart within the same boot: changed while the system ran.
        (&chosen, Rapid, Some(A), true, &all, false, Adopt),
        (&normal, Rapid, Some(A), true, &all, false, Adopt),
        // Found at the start of a new boot: changed while Linux was off.
        (&chosen, Rapid, Some(B), true, &all, false, Restore),
        (&chosen, Normal, Some(B), true, &all, false, Restore),
        (&failed, Normal, Some(B), true, &all, false, Restore),
        (&normal, Rapid, Some(B), true, &all, false, Restore),
        (&rapid, Normal, Some(B), true, &all, false, Restore),
        // Where one boot cannot be told from another, it may have been somebody's.
        (&chosen, Rapid, None, true, &all, false, Adopt),
        (&never_told, Rapid, Some(B), true, &all, false, Adopt),
        // Back to the choice by itself: nothing to write.
        (&failed, Conservation, Some(B), true, &all, false, Note),
        (&failed, Conservation, Some(A), false, &all, false, Note),
        // It could not be set back, and is still the same: each boot is another try.
        (&failed, Rapid, Some(B), true, &all, false, Restore),
        (&failed, Rapid, Some(B), true, &[], false, Note),
        (&failed, Rapid, Some(A), true, &all, false, Nothing),
        (&failed, Rapid, Some(A), false, &all, false, Nothing),
        (&failed, Rapid, None, true, &all, false, Note),
        // The choice is no longer offered, or nothing is (support list, read-only file).
        (&chosen, Rapid, Some(B), true, &[Normal, Rapid], false, Note),
        (&chosen, Rapid, Some(B), true, &[], false, Note),
        // GNOME's "Preserve battery health" is on: UPower set Conservation at its start in this
        // boot, before the first look. Taken as the choice, never set back.
        (&rapid, Conservation, Some(B), true, &all, true, Upower),
        (&normal, Conservation, Some(B), true, &all, true, Upower),
        // Another mode was not UPower's doing (its write failed, an older UPower, a file left over).
        (&rapid, Normal, Some(B), true, &all, true, Restore),
        (&chosen, Rapid, Some(B), true, &all, true, Restore),
        // Its switch counts only at the start of a new boot.
        (&rapid, Conservation, Some(A), true, &all, true, Adopt),
        (&rapid, Conservation, Some(B), false, &all, true, Adopt),
        (&rapid, Conservation, None, true, &all, true, Adopt),
        // Conservation chosen and found, or a mode read before: nothing to tell apart.
        (&chosen, Conservation, Some(B), true, &all, true, Note),
        (&failed, Conservation, Some(B), true, &all, true, Note),
        (&rapid, Rapid, Some(B), true, &all, true, Note),
        // Rapid charge is not offered in this boot, which started without the charger: Normal stands
        // in for it, and Conservation instead of that is a change.
        (&rapid, Normal, Some(B), true, &no_rapid, false, Note),
        (
            &rapid,
            Conservation,
            Some(B),
            true,
            &no_rapid,
            false,
            Restore,
        ),
        (&rapid, Conservation, Some(B), true, &no_rapid, true, Upower),
        (
            &rapid,
            Conservation,
            Some(B),
            false,
            &no_rapid,
            false,
            Adopt,
        ),
    ];
    for (i, &(record, mode, boot, start, offered, upower, step)) in cases.iter().enumerate() {
        let now = Now {
            mode,
            rapid: Told::Off,
            open: start && boot != record.boot.as_deref(),
            lasting: true,
            boot,
            start,
            slept: false,
            offered,
            upower,
        };
        assert_eq!(decide(record, now), step, "case {i}: {record:?}, {now:?}");
    }
}

/// When a look happens in the table below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum When {
    /// While the service runs, long after the charger was connected.
    Later,
    /// The charger was connected a moment ago.
    Fresh,
    /// First after a start in another boot.
    Boot,
    /// First after a sleep.
    Slept,
}

/// Rapid charge may be hidden: `was`, whether the last read told about it (`None`: stored by a version
/// that did not ask), and what this one tells.
#[test]
fn the_decision_table_of_a_hidden_rapid_charge() {
    use Step::{Adopt, Again, Note, Restore, Wait};
    use Told::{Hidden, Off, Unclear};
    use When::{Boot, Fresh, Later, Slept};
    // Chosen, read last, `was`; the mode now, what it tells, when; the step.
    type Case = (
        BatteryMode,
        BatteryMode,
        Option<bool>,
        BatteryMode,
        Told,
        When,
        Step,
    );
    let (yes, no) = (Some(true), Some(false));
    let cases: &[Case] = &[
        // The charger was removed: Rapid charge reads as Normal, and stays the choice.
        (Rapid, Rapid, yes, Normal, Hidden, Fresh, Note),
        (Rapid, Rapid, yes, Normal, Hidden, Later, Note),
        (Rapid, Rapid, yes, Normal, Hidden, Boot, Note),
        (Rapid, Rapid, yes, Normal, Hidden, Slept, Note),
        // Connected again: it is told, as chosen.
        (Rapid, Normal, no, Rapid, Off, Fresh, Note),
        // Rapid charge picked, or turned off, without the charger: the firmware ignored it.
        (Rapid, Normal, no, Normal, Off, Fresh, Again),
        (Normal, Normal, no, Rapid, Off, Fresh, Again),
        // After a start or a sleep there is nothing to tell then: nobody changed it.
        (Rapid, Normal, no, Normal, Off, Boot, Again),
        (Normal, Normal, no, Rapid, Off, Boot, Again),
        (Normal, Normal, no, Rapid, Off, Slept, Again),
        // The firmware took a moment to recognise the charger: the first read was not right yet.
        (Normal, Normal, yes, Rapid, Off, Fresh, Again),
        // A charger that may be a weaker one: written again, and then it waits.
        (Rapid, Rapid, yes, Normal, Unclear, Fresh, Again),
        (Rapid, Rapid, yes, Normal, Unclear, Boot, Again),
        (Rapid, Rapid, yes, Normal, Unclear, Later, Note),
        // Told for longer: somebody's change.
        (Normal, Normal, yes, Rapid, Off, Later, Adopt),
        (Normal, Normal, no, Rapid, Unclear, Later, Adopt),
        (Normal, Normal, no, Rapid, Hidden, Later, Adopt),
        (Rapid, Rapid, yes, Normal, Off, Later, Adopt),
        // Told before a start or a sleep too: changed in between.
        (Normal, Normal, yes, Rapid, Off, Boot, Restore),
        (Normal, Normal, None, Rapid, Off, Boot, Restore),
        (Normal, Normal, yes, Rapid, Off, Slept, Restore),
        (Rapid, Rapid, yes, Normal, Off, Boot, Restore),
        // Conservation is told always: a change of it is somebody's, whatever the charger does...
        (Rapid, Normal, no, Conservation, Hidden, Later, Adopt),
        (Normal, Normal, no, Conservation, Off, Fresh, Adopt),
        (Conservation, Conservation, no, Normal, Hidden, Later, Adopt),
        (Conservation, Conservation, no, Rapid, Off, Fresh, Adopt),
        // ... or was made while Linux did not run.
        (
            Conservation,
            Conservation,
            no,
            Normal,
            Hidden,
            Boot,
            Restore,
        ),
        (Conservation, Conservation, no, Rapid, Off, Slept, Restore),
        // Conservation could not be set, and rapid charge is on: hidden, or told again, it is no
        // change.
        (Conservation, Rapid, yes, Normal, Hidden, Fresh, Note),
        (Conservation, Rapid, yes, Normal, Unclear, Later, Note),
        (Conservation, Normal, no, Rapid, Off, Fresh, Note),
        (Conservation, Rapid, yes, Normal, Off, Later, Adopt),
        (Conservation, Normal, yes, Rapid, Off, Later, Adopt),
        (Conservation, Rapid, yes, Normal, Hidden, Boot, Restore),
    ];
    for (i, &(chosen, seen, was, mode, rapid, when, step)) in cases.iter().enumerate() {
        let record = Record {
            exact: was,
            ..record(chosen, seen, Some(A))
        };
        let now = Now {
            mode,
            rapid,
            open: when != Later,
            lasting: true,
            boot: Some(if when == Boot { B } else { A }),
            start: when == Boot,
            slept: when == Slept,
            offered: &BatteryMode::ALL,
            upower: false,
        };
        assert_eq!(decide(&record, now), step, "case {i}: {record:?}, {now:?}");
        // Anything after a sleep, and rapid charge alone where the charger may be coming or going,
        // may be about to change by itself: it is believed only once it lasts.
        let early = Now {
            lasting: false,
            ..now
        };
        let alone = mode != Conservation && (chosen != Conservation || seen != Conservation);
        let waits = match step {
            Adopt | Restore => when == Slept || (alone && (mode == Normal || rapid != Off)),
            _ => false,
        };
        let expected = if waits { Wait } else { step };
        assert_eq!(decide(&record, early), expected, "case {i}, early");
    }
}

const HOUR: Duration = Duration::from_secs(3600);

/// So much later.
fn pass(time: Duration) {
    TEST_CLOCK.set(TEST_CLOCK.get().map(|now| now + time));
}

/// The system sleeps for an hour.
fn sleep() {
    TEST_SLEPT.set(TEST_SLEPT.get() + HOUR);
}

/// A fake laptop and the service on it, started in boot [`A`].
struct Rig {
    dir: TempDir,
    hw: Hw,
    /// The driver's list of `charge_types` (a write leaves the value alone in a fake tree).
    types: Vec<String>,
}

impl Rig {
    fn new(model: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let sysfs = fake_laptop(model, &dir.path().join("sys"));
        put(&sysfs, paths::BOOT_ID, &format!("{A}\n"));
        let hw = hw(sysfs, dir.path());
        let text = fs::read_to_string(hw.sysfs.charge_types_path().unwrap()).unwrap();
        let types = legion_control_core::read::parse_charge_types(&text).available;
        written::take();
        TEST_CLOCK.set(Some(Instant::now()));
        Self { dir, hw, types }
    }

    fn file(&self) -> PathBuf {
        self.hw.sysfs.charge_types_path().unwrap()
    }

    /// The service starts again, from what is on disk.
    fn restart(&mut self) {
        self.hw = hw(self.hw.sysfs.clone(), self.dir.path());
    }

    /// The laptop starts again (in boot `id`), and so does the service.
    fn boot(&mut self, id: &str) {
        put(&self.hw.sysfs, paths::BOOT_ID, &format!("{id}\n"));
        self.restart();
    }

    /// The firmware, BIOS setup, GNOME through UPower, another tool: past the service. The list
    /// stays the driver's.
    fn set_elsewhere(&self, mode: BatteryMode) {
        let types = &self.types;
        assert!(types.iter().any(|t| t == mode.as_charge_type()), "{mode:?}");
        let list: Vec<String> = types
            .iter()
            .map(|t| match t == mode.as_charge_type() {
                true => format!("[{t}]"),
                false => t.clone(),
            })
            .collect();
        fs::write(self.file(), format!("{}\n", list.join(" "))).unwrap();
    }

    /// SetBatteryMode, as `Ctx::change` runs it.
    fn pick(&self, mode: BatteryMode) {
        self.hw.charging.pick(&self.hw, mode.code()).unwrap();
    }

    /// A read of the state and what the module does after it. True when it is to be read again.
    fn read(&self) -> bool {
        self.refresh(Cause::Poll).1
    }

    /// The same, with what clients are told then (`Ctx::refresh`).
    fn refresh(&self, cause: Cause) -> (State, bool) {
        let charging = &self.hw.charging;
        let read = || {
            let types = charging.before_read();
            let mut state = (self.hw.sysfs).state_with(self.hw.sysfs.mode_reading(), types);
            charging.fill_state(&self.hw.caps, &mut state);
            state
        };
        let mut state = read();
        let change = Change {
            cause,
            before: &state,
            after: &state,
        };
        let again = charging.on_refresh(&self.hw, &change);
        match again {
            true => state = read(),
            false => charging.fill_state(&self.hw.caps, &mut state),
        }
        (state, again)
    }

    /// Reads as often as the module asks for, until it waits for nothing, or only looks now and then
    /// at a battery that cannot be read. True when it wrote.
    fn look(&self) -> bool {
        let mut wrote = self.read();
        for _ in 0..20 {
            if self.hw.charging.poll_interval(&self.hw.caps) != Some(LOOK_AGAIN) {
                return wrote;
            }
            pass(LOOK_AGAIN);
            wrote |= self.read();
        }
        panic!("never settles");
    }

    /// The state as clients are told it.
    fn state(&self) -> State {
        let mut state = self.hw.sysfs.state();
        self.hw.charging.fill_state(&self.hw.caps, &mut state);
        state
    }

    /// The mode in the kernel's file.
    fn mode(&self) -> Option<BatteryMode> {
        self.hw.sysfs.state().battery_mode
    }

    /// GNOME's "Preserve battery health" as UPower stores it (`1` on, `0` off; no newline).
    fn gnome_health(&self, on: bool) {
        put(
            &self.hw.sysfs,
            paths::UPOWER_CHARGE_LIMIT,
            ["0", "1"][usize::from(on)],
        );
    }

    fn report(&self) -> Option<BatteryModeRestore> {
        self.state().battery_mode_restore
    }

    fn stored(&self) -> Option<serde_json::Value> {
        let path = self.dir.path().join("state").join(CHARGING_FILE);
        let text = fs::read_to_string(path).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }

    fn chosen(&self) -> Option<BatteryMode> {
        let stored = self.stored()?;
        BatteryMode::from_code(stored["chosen"].as_str()?)
    }

    fn writes(&self) -> Vec<String> {
        let file = self.file();
        written::take()
            .into_iter()
            .map(|(path, value)| {
                assert_eq!(path, file, "only the battery's charge_types");
                value
            })
            .collect()
    }
}

#[test]
fn never_chosen_through_the_service_nothing_is_set_back_or_stored() {
    let mut rig = Rig::new("82rg");
    assert!(rig.hw.caps.battery_mode_restore);
    assert_eq!(rig.mode(), Some(Rapid));
    assert!(!rig.look());
    rig.hw.charging.before_off(&rig.hw);
    rig.set_elsewhere(Conservation);
    rig.boot(B);
    assert!(!rig.look());
    assert_eq!(rig.mode(), Some(Conservation));
    assert_eq!((rig.stored(), rig.report()), (None, None));
    assert_eq!(rig.writes(), Vec::<String>::new());
}

/// Seen on the reference 82RG: Conservation until a restart with a stop in BIOS setup, Rapid
/// charge after it.
#[test]
fn a_change_while_the_laptop_was_off_is_set_back_once() {
    let mut rig = Rig::new("82rg");
    rig.look();
    rig.pick(Conservation);
    assert_eq!(rig.writes(), ["Long_Life"]);
    assert!(!rig.look());
    rig.hw.charging.before_off(&rig.hw);
    assert_eq!(rig.stored().unwrap()["boot"], A);

    // Off, BIOS setup, on.
    rig.set_elsewhere(Rapid);
    rig.boot(B);
    assert_eq!(rig.report(), None, "not yet");
    assert!(rig.look(), "the state is read again");
    assert_eq!(rig.mode(), Some(Conservation));
    assert_eq!(rig.writes(), ["Long_Life"]);
    let report = rig.report().unwrap();
    assert_eq!(
        (report.found, report.chosen, report.restored),
        (Rapid, Conservation, true)
    );
    assert!(report.at_unix_s > 1_700_000_000);
    let stored = rig.stored().unwrap();
    assert_eq!(
        (stored["seen"].as_str(), stored["boot"].as_str()),
        (Some("conservation"), Some(B))
    );
    assert_eq!(stored["restore"]["boot"], B);

    // Once: the next looks, a restart of the service in this boot and the stop write nothing,
    // and the report stays for the rest of the boot.
    assert!(!rig.look());
    rig.hw.charging.before_off(&rig.hw);
    rig.restart();
    assert!(!rig.look());
    assert_eq!(rig.report(), Some(report));
    // The next boot, with the mode as it was left: nothing to say.
    rig.boot(C);
    assert!(!rig.look());
    assert_eq!(rig.report(), None);
    assert_eq!(rig.writes(), Vec::<String>::new());
    // A change while off again: set back again.
    rig.set_elsewhere(Normal);
    rig.boot(A);
    assert!(rig.look());
    assert_eq!(rig.mode(), Some(Conservation));
    assert_eq!(rig.report().map(|r| r.found), Some(Normal));
}

#[test]
fn changes_while_the_system_runs_become_the_choice() {
    let mut rig = Rig::new("82rg");
    rig.look();
    rig.pick(Conservation);
    written::take();
    // GNOME's battery setting (through UPower), or another tool, while the service looks.
    rig.set_elsewhere(Normal);
    assert!(!rig.look());
    assert_eq!(rig.chosen(), Some(Normal));
    // Another one while nothing looks (no client): read when the service stops.
    rig.set_elsewhere(Rapid);
    rig.hw.charging.before_off(&rig.hw);
    assert_eq!(rig.chosen(), Some(Rapid));
    rig.boot(B);
    assert!(!rig.look());
    assert_eq!(rig.mode(), Some(Rapid));

    // The service restarts within the boot (an update, a crash) and finds another mode.
    rig.set_elsewhere(Conservation);
    rig.restart();
    assert!(!rig.look());
    assert_eq!(rig.chosen(), Some(Conservation));
    rig.boot(C);
    assert!(!rig.look());
    assert_eq!(rig.writes(), Vec::<String>::new());
    assert_eq!(rig.report(), None);
}

/// A write that fails is repeated for a while and then told as a failure, once. Each boot is another
/// try: the choice stays, whatever the driver refuses.
#[test]
fn a_choice_that_cannot_be_set_back_is_tried_again_in_each_boot() {
    for (chosen, found) in [
        (Conservation, Rapid),
        (Conservation, Normal),
        (Normal, Rapid),
        (Normal, Conservation),
        (Rapid, Normal),
        (Rapid, Conservation),
    ] {
        let case = format!("{chosen:?}, found {found:?}");
        let (mut rig, battery) = simulated(Charger::Full);
        rig.look();
        rig.pick(chosen);
        rig.look();
        rig.writes();
        let tries = vec![chosen.as_charge_type(); TRIES.len()];
        rig.hw.charging.before_off(&rig.hw);
        battery.change(|s| {
            s.writes = Writes::Refused;
            (s.rapid, s.conservation) = (found == Rapid, found == Conservation);
        });
        for boot in [B, C] {
            rig.boot(boot);
            assert_eq!(rig.report(), None, "{case}");
            assert!(rig.look(), "{case}");
            assert_eq!(rig.writes(), tries, "{case}");
            assert_eq!(
                rig.report().map(|r| (r.found, r.chosen, r.restored)),
                Some((found, chosen, false)),
                "{case}"
            );
            // Not again in this boot: later, after a restart of the service, after a sleep.
            let report = rig.report();
            pass(HOUR);
            assert!(!rig.look(), "{case}");
            rig.hw.charging.before_off(&rig.hw);
            rig.restart();
            assert!(!rig.look(), "{case}");
            rig.hw.charging.before_off(&rig.hw);
            sleep();
            assert!(!rig.look(), "{case}");
            assert_eq!(rig.writes(), Vec::<String>::new(), "{case}");
            assert_eq!((rig.report(), rig.mode()), (report, Some(found)), "{case}");
            assert_eq!(rig.chosen(), Some(chosen), "{case}: the choice stays");
        }
        // A mode picked meanwhile: the failure no longer holds.
        if chosen == Conservation {
            battery.change(|s| s.writes = Writes::Taken);
            rig.pick(Normal);
            assert_eq!(rig.report(), None);
            assert!(!rig.look());
            continue;
        }
        rig.hw.charging.before_off(&rig.hw);
        battery.change(|s| s.writes = Writes::Taken);
        rig.boot(A);
        assert!(rig.look(), "{case}");
        assert_eq!(rig.writes(), [chosen.as_charge_type()], "{case}");
        assert_eq!(rig.mode(), Some(chosen), "{case}");
        // Nothing changed it this time.
        assert_eq!(rig.report(), None, "{case}");
    }
}

/// The firmware is busy at first, or the driver's second call into it fails: the next try works.
#[test]
fn a_choice_is_set_back_when_the_first_write_fails() {
    for (chosen, found) in [
        (Conservation, Rapid),
        (Normal, Rapid),
        (Rapid, Conservation),
    ] {
        for trouble in [Writes::Refused, Writes::HalfDone] {
            let case = format!("{chosen:?}, found {found:?}, {trouble:?}");
            let (mut rig, battery) = simulated(Charger::Full);
            rig.look();
            rig.pick(chosen);
            rig.look();
            rig.writes();
            rig.hw.charging.before_off(&rig.hw);
            battery.change(|s| {
                s.writes = trouble;
                (s.rapid, s.conservation) = (found == Rapid, found == Conservation);
            });
            rig.boot(B);
            assert!(rig.read(), "{case}");
            // To turn rapid charge off is the first half of it.
            let done = (chosen, trouble) == (Normal, Writes::HalfDone);
            assert_eq!(rig.report().is_some(), done, "{case}");
            battery.change(|s| s.writes = Writes::Taken);
            pass(LOOK_AGAIN);
            assert_eq!(rig.look(), !done, "{case}");
            assert_eq!(rig.mode(), Some(chosen), "{case}");
            assert_eq!(rig.chosen(), Some(chosen), "{case}");
            // Told is what was found, not what the first half left.
            assert_eq!(
                rig.report().map(|r| (r.found, r.chosen, r.restored)),
                Some((found, chosen, true)),
                "{case}"
            );
            assert!(!rig.look(), "{case}");
        }
    }
}

/// The same with every try: told is the mode that the first half left, which is on now.
#[test]
fn a_failure_tells_the_mode_that_is_on() {
    let (mut rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Conservation);
    rig.look();
    rig.hw.charging.before_off(&rig.hw);
    battery.change(|s| {
        s.writes = Writes::HalfDone;
        (s.rapid, s.conservation) = (true, false);
    });
    rig.boot(B);
    assert!(rig.look());
    assert_eq!(rig.mode(), Some(Normal), "the first half");
    assert_eq!(
        rig.report().map(|r| (r.found, r.chosen, r.restored)),
        Some((Normal, Conservation, false))
    );
}

#[test]
fn nothing_is_set_back_where_it_cannot_be_told_or_done() {
    // Started in a new boot with Rapid after another mode was chosen in boot A.
    let after = |chosen| {
        let rig = Rig::new("82rg");
        rig.look();
        rig.pick(chosen);
        rig.set_elsewhere(Rapid);
        put(&rig.hw.sysfs, paths::BOOT_ID, &format!("{B}\n"));
        written::take();
        rig
    };
    let prepared = || after(Conservation);

    // The kernel shows the file read-only: no charging modes are offered. Nothing is told either, and
    // once they are offered again, the choice is set.
    for chosen in [Conservation, Normal] {
        let mut rig = after(chosen);
        let file = rig.file();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        rig.restart();
        assert!(rig.hw.caps.battery_modes.is_empty() && !rig.hw.caps.battery_mode_restore);
        for _ in 0..15 {
            assert!(!rig.look());
            rig.hw.charging.charger_moved();
            pass(LOOK_AGAIN);
        }
        assert_eq!((rig.mode(), rig.report()), (Some(Rapid), None));
        assert_eq!(rig.chosen(), Some(chosen));
        assert!(written::take().is_empty());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        rig.boot(C);
        assert!(rig.look());
        assert_eq!(rig.mode(), Some(chosen));
        assert_eq!(rig.writes(), [chosen.as_charge_type()]);
    }

    // The choice is no longer offered.
    let mut rig = prepared();
    fs::write(rig.file(), "[Fast] Standard\n").unwrap();
    rig.restart();
    assert!(!rig.look());
    assert_eq!(
        (rig.mode(), rig.chosen()),
        (Some(Rapid), Some(Conservation))
    );

    // A mode this version does not know, or a file that cannot be read.
    for (now, mode) in [("Fast Standard [Adaptive]\n", None), ("", None)] {
        let mut rig = prepared();
        match now.is_empty() {
            true => {
                let file = rig.file();
                fs::remove_file(&file).unwrap();
                fs::create_dir(&file).unwrap();
            }
            false => fs::write(rig.file(), now).unwrap(),
        }
        rig.restart();
        assert!(!rig.look());
        assert_eq!((rig.mode(), rig.report()), (mode, None));
        assert_eq!(rig.chosen(), Some(Conservation));
    }

    // One boot cannot be told from another.
    let mut rig = prepared();
    fs::remove_file(rig.hw.sysfs.path(paths::BOOT_ID)).unwrap();
    rig.restart();
    assert!(!rig.hw.caps.battery_mode_restore);
    assert!(!rig.look());
    assert_eq!((rig.mode(), rig.report()), (Some(Rapid), None));
    assert_eq!(rig.chosen(), Some(Rapid), "it may have been somebody's");

    // What was stored cannot be read, is of another version or names an unknown mode.
    for stored in [
        "{".to_owned(),
        format!(r#"{{"version":2,"chosen":"conservation","seen":"conservation","boot":"{A}"}}"#),
        format!(r#"{{"version":1,"chosen":"adaptive","seen":"conservation","boot":"{A}"}}"#),
        format!(r#"{{"version":1,"chosen":"conservation","seen":"adaptive","boot":"{A}"}}"#),
    ] {
        let mut rig = prepared();
        fs::write(rig.dir.path().join("state").join(CHARGING_FILE), &stored).unwrap();
        rig.restart();
        assert!(!rig.look(), "{stored}");
        assert_eq!(rig.mode(), Some(Rapid), "{stored}");
    }
    assert!(written::take().is_empty());
}

/// GNOME's "Preserve battery health" (Settings › Power › Battery Charging) is on, and later a mode
/// was picked in the app. UPower puts its switch back at each of its starts (`Long_Life`, before the
/// service's first look): a change in this boot, never fought and never reported.
#[test]
fn gnomes_battery_health_put_back_by_upower_at_its_start_is_not_fought() {
    let mut rig = Rig::new("82rg");
    // Turned on in GNOME: UPower wrote Long_Life and stores its switch.
    rig.gnome_health(true);
    rig.set_elsewhere(Conservation);
    rig.look();
    rig.pick(Rapid);
    assert_eq!(rig.writes(), ["Fast"]);
    rig.hw.charging.before_off(&rig.hw);

    // The next boot: UPower sets Conservation at its start, then the service looks.
    for boot in [B, C] {
        rig.set_elsewhere(Conservation);
        rig.boot(boot);
        assert!(!rig.look(), "nothing written in boot {boot}");
        assert_eq!(rig.mode(), Some(Conservation));
        assert_eq!(rig.report(), None, "nothing to tell");
        assert_eq!(rig.chosen(), Some(Conservation), "the choice now");
        assert_eq!(rig.stored().unwrap()["boot"], boot);
    }
    assert_eq!(rig.writes(), Vec::<String>::new());

    // The switch turned off in GNOME while the service runs, and with it another mode: the choice.
    rig.gnome_health(false);
    rig.set_elsewhere(Normal);
    assert!(!rig.look());
    assert_eq!(rig.chosen(), Some(Normal));
    // Without the switch, a change while the laptop was off is set back as before.
    rig.set_elsewhere(Rapid);
    rig.boot(A);
    assert!(rig.look());
    assert_eq!(rig.mode(), Some(Normal));
    assert_eq!(rig.writes(), ["Standard"]);
    assert_eq!(
        rig.report().map(|r| (r.found, r.chosen)),
        Some((Rapid, Normal))
    );
}

/// The app is closed (nothing looks), GNOME's battery setting changes the mode, the laptop sleeps
/// and does not come back (the battery ran empty, or a hibernation image is not resumed). The read
/// before the sleep keeps the next start from taking that change for one made while it was off.
#[test]
fn a_change_read_before_a_sleep_without_a_resume_is_kept() {
    let mut rig = Rig::new("82rg");
    rig.look();
    assert!(
        !rig.hw.charging.looks_before_sleep(&rig.hw.caps),
        "no choice yet"
    );
    let mut first = std::pin::pin!(rig.hw.charging.chosen().listen());
    rig.pick(Conservation);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        first.as_mut().poll(&mut cx).is_ready(),
        "the first choice is told"
    );
    assert!(rig.hw.charging.looks_before_sleep(&rig.hw.caps));
    let mut again = std::pin::pin!(rig.hw.charging.chosen().listen());
    rig.pick(Rapid);
    assert!(again.as_mut().poll(&mut cx).is_pending(), "only the first");
    rig.pick(Conservation);
    written::take();

    rig.set_elsewhere(Normal);
    rig.hw.charging.before_off(&rig.hw);
    assert_eq!(rig.chosen(), Some(Normal), "read before the sleep");
    // No stop: the next start is a new boot.
    rig.boot(B);
    assert!(!rig.look());
    assert_eq!((rig.mode(), rig.report()), (Some(Normal), None));
    assert_eq!(rig.writes(), Vec::<String>::new());

    // Without a boot that can be told, or without charging modes, no lock for sleep is needed.
    fs::remove_file(rig.hw.sysfs.path(paths::BOOT_ID)).unwrap();
    rig.restart();
    assert!(!rig.hw.charging.looks_before_sleep(&rig.hw.caps));
}

/// A laptop of the basic functions has the mainline drivers' charging
/// modes, so the choice is kept there too. This one's battery is BAT1.
#[test]
fn a_basic_laptop_gets_its_choice_back_too() {
    let mut rig = Rig::new("loq-bat1");
    assert_eq!(rig.hw.sysfs.support().status, ModelStatus::Basic);
    assert!(rig.file().ends_with("BAT1/charge_types"));
    assert!(rig.hw.caps.battery_mode_restore);
    rig.look();
    rig.pick(Rapid);
    assert_eq!(rig.writes(), ["Fast"]);
    rig.hw.charging.before_off(&rig.hw);
    rig.set_elsewhere(Normal);
    // GNOME's "Preserve battery health" on does not matter: Normal was not UPower's doing.
    rig.gnome_health(true);
    rig.boot(B);
    assert!(rig.look());
    assert_eq!(rig.mode(), Some(Rapid));
    assert_eq!(rig.writes(), ["Fast"]);
    // Nothing is told: without our kernel module, Normal may have been a hidden Rapid charge.
    assert_eq!(rig.report(), None);
    // Normal instead of Conservation is a change on any laptop.
    rig.pick(Conservation);
    rig.hw.charging.before_off(&rig.hw);
    rig.gnome_health(false);
    rig.set_elsewhere(Normal);
    rig.boot(C);
    assert!(rig.look());
    assert_eq!(rig.writes(), ["Long_Life", "Long_Life"]);
    assert_eq!(
        rig.report().map(|r| (r.found, r.chosen, r.restored)),
        Some((Normal, Conservation, true))
    );
    rig.pick(Rapid);
    rig.hw.charging.before_off(&rig.hw);
    rig.writes();
    rig.gnome_health(true);
    // Conservation, as UPower puts it back at its start, is the choice there too.
    rig.set_elsewhere(Conservation);
    rig.boot(A);
    assert!(!rig.look());
    assert_eq!(
        (rig.mode(), rig.chosen()),
        (Some(Conservation), Some(Conservation))
    );
    assert_eq!(rig.writes(), Vec::<String>::new());
    // Without a boot ID in its tree (as the model file has it), it is not offered.
    fs::remove_file(rig.hw.sysfs.path(paths::BOOT_ID)).unwrap();
    rig.restart();
    assert!(!rig.hw.caps.battery_mode_restore);
}

/// Linux 7.2's lenovo-wmi-other on a Legion whose ideapad device has no battery methods: Normal and
/// Conservation alone, through the same `charge_types` of BAT0, and the choice kept as anywhere
/// else. Rapid charge is refused without a write, and `charge_behaviour` is never touched.
#[test]
fn the_charging_modes_of_lenovo_wmi_other_are_kept_too() {
    let mut rig = Rig::new("wmi-other-battery-7.2");
    assert_eq!(rig.hw.caps.battery_modes, [Normal, Conservation]);
    assert!(rig.hw.caps.battery_mode_restore);
    assert!(rig.file().ends_with("BAT0/charge_types"));
    let behaviour = rig.file().with_file_name("charge_behaviour");
    let behaviour_before = fs::read_to_string(&behaviour).unwrap();
    rig.look();
    let rapid = Request::battery_mode(Rapid.code()).unwrap();
    assert!(setter::execute(&rig.hw, &rapid).is_err());
    assert_eq!(rig.writes(), Vec::<String>::new());
    assert_eq!(rig.mode(), Some(Normal));

    rig.pick(Conservation);
    assert_eq!(rig.writes(), ["Long_Life"]);
    rig.hw.charging.before_off(&rig.hw);
    // Changed while the laptop was off: set back once at the next start.
    rig.set_elsewhere(Normal);
    rig.boot(B);
    assert!(rig.look());
    assert_eq!(rig.mode(), Some(Conservation));
    assert_eq!(rig.writes(), ["Long_Life"]);
    assert_eq!(
        rig.report().map(|r| (r.found, r.chosen, r.restored)),
        Some((Normal, Conservation, true))
    );
    // GNOME's "Preserve battery health" put back by UPower at its start: the choice.
    rig.pick(Normal);
    assert_eq!(rig.writes(), ["Standard"]);
    rig.hw.charging.before_off(&rig.hw);
    rig.gnome_health(true);
    rig.set_elsewhere(Conservation);
    rig.boot(C);
    assert!(!rig.look());
    assert_eq!(rig.chosen(), Some(Conservation));
    assert_eq!(rig.writes(), Vec::<String>::new());
    assert_eq!(fs::read_to_string(&behaviour).unwrap(), behaviour_before);
}

/// The reference 82RG on its simulated battery: rapid charge on, as its firmware starts with.
fn simulated(charger: Charger) -> (Rig, Battery) {
    let mut rig = Rig::new("82rg");
    let battery = Battery::install(&rig.hw.sysfs, Switches::new(Firmware::Hides, charger));
    rig.restart();
    (rig, battery)
}

/// The laptop starts again with this charger.
fn start(rig: &mut Rig, battery: &Battery, boot: &str, charger: Charger) {
    rig.hw.charging.before_off(&rig.hw);
    battery.change(|s| {
        s.charger = charger;
        s.load_driver();
    });
    rig.boot(boot);
}

/// What happened on the reference 82RG: a start on battery, where the kernel finds no rapid charge
/// and so does not turn it off, Conservation picked, and a start with the charger. Both modes were on
/// then, no mode could be read, and none could be picked for the whole boot.
#[test]
fn conservation_picked_after_a_start_on_battery_stays_alone() {
    let (mut rig, battery) = simulated(Charger::None);
    assert_eq!(rig.hw.caps.battery_modes, [Normal, Conservation]);
    let later = &rig.hw.caps.unavailable;
    assert_eq!(later.len(), 1, "{later:?}");
    assert_eq!(later[0].value.as_deref(), Some("rapid"));
    assert_eq!(later[0].code, CODE_RAPID_AFTER_RESTART);
    rig.look();
    rig.pick(Conservation);
    rig.look();
    assert_eq!(rig.writes(), ["Long_Life"]);
    let after = battery.switches();
    assert!(
        after.rapid && after.conservation,
        "the kernel does not know"
    );

    start(&mut rig, &battery, B, Charger::Full);
    assert!(battery.switches().both_on());
    assert_eq!(rig.hw.caps.battery_modes, BatteryMode::ALL, "all offered");
    assert!(rig.hw.caps.unavailable.is_empty());
    // Shown as chosen from the first read on; the first look ends it.
    assert_eq!(rig.state().battery_mode, Some(Conservation));
    assert!(rig.read());
    assert_eq!(rig.writes(), ["Long_Life"]);
    let after = battery.switches();
    assert!(!after.rapid && after.conservation);
    assert!(!rig.look(), "once");
    assert_eq!(rig.state().battery_mode, Some(Conservation));
    assert_eq!((rig.chosen(), rig.report()), (Some(Conservation), None));
}

/// The other two ways into it, while the system runs: the firmware ignored that rapid charge was
/// turned off without the charger, or turned it on by itself during a hibernation.
#[test]
fn both_modes_on_while_the_system_runs_end_at_once() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    battery.change(|s| s.charger = Charger::None);
    rig.look();
    rig.pick(Conservation);
    rig.look();
    assert_eq!(rig.writes(), ["Long_Life"]);
    assert!(battery.switches().rapid, "ignored");
    battery.change(|s| s.charger = Charger::Full);
    assert!(battery.switches().both_on());
    rig.hw.charging.charger_moved();
    assert!(rig.read());
    assert_eq!(rig.writes(), ["Long_Life"]);
    assert!(!battery.switches().rapid);
    rig.look();

    pass(HOUR);
    rig.look();
    rig.hw.charging.before_off(&rig.hw);
    battery.change(|s| s.rapid = true);
    sleep();
    assert!(battery.switches().both_on());
    assert!(rig.look());
    assert_eq!(rig.writes(), ["Long_Life"]);
    let after = battery.switches();
    assert!(!after.rapid && after.conservation);
    assert_eq!((rig.chosen(), rig.report()), (Some(Conservation), None));
}

/// Never chosen through the service: Conservation is on already, so only rapid charge is turned off,
/// and nothing is stored.
#[test]
fn both_modes_on_end_without_a_choice_too() {
    let (rig, battery) = simulated(Charger::Full);
    battery.change(|s| s.conservation = true);
    assert!(rig.look());
    assert_eq!(rig.writes(), ["Long_Life"]);
    let after = battery.switches();
    assert!(!after.rapid && after.conservation);
    assert!(!rig.look());
    assert_eq!((rig.stored(), rig.report()), (None, None));
}

/// Each mode can be picked while both are on: the kernel takes a write, though it answers no read.
#[test]
fn any_mode_can_be_picked_while_both_are_on() {
    for mode in BatteryMode::ALL {
        let (rig, battery) = simulated(Charger::Full);
        battery.change(|s| s.conservation = true);
        rig.pick(mode);
        assert_eq!(rig.writes(), [mode.as_charge_type()]);
        assert!(!rig.look());
        assert_eq!((rig.mode(), rig.chosen()), (Some(mode), Some(mode)));
        assert!(!battery.switches().both_on());
    }
}

/// Both on reads as Conservation, but that is no proof that the kernel took it.
#[test]
fn a_refused_pick_fails_while_both_are_on_too() {
    let (rig, battery) = simulated(Charger::Full);
    battery.change(|s| (s.conservation, s.writes) = (true, Writes::Refused));
    assert_eq!(rig.mode(), Some(Conservation));
    assert!(rig.hw.charging.pick(&rig.hw, "conservation").is_err());
    assert_eq!(rig.writes(), ["Long_Life"]);
    assert_eq!(rig.chosen(), None);
    // Nor where the firmware was too busy to tell what was on before.
    let late = rig.file().with_file_name(legion_control_core::fake::LATE);
    fs::write(late, "3").unwrap();
    assert!(rig.hw.charging.pick(&rig.hw, "conservation").is_err());
    assert_eq!(rig.writes(), ["Long_Life"]);
    assert_eq!(rig.chosen(), None);
}

/// A single wrong read, as the driver gives on some IdeaPads, is no reason to write. The state is read
/// again, so that clients are not told of it, and what the look was for is not lost.
#[test]
fn both_modes_on_in_a_single_read_is_not_believed() {
    let (rig, battery) = simulated(Charger::Full);
    rig.pick(Normal);
    rig.look();
    rig.writes();
    let wrong = |state| State {
        battery_mode: Some(Conservation),
        battery_both_on: true,
        ..state
    };
    let state = wrong(rig.state());
    assert!(rig.hw.charging.look(&rig.hw, &state), "read again: Normal");
    assert!(!rig.look());
    assert_eq!(rig.writes(), Vec::<String>::new());
    assert_eq!(rig.chosen(), Some(Normal));
    assert_eq!(battery.switches().mode(), Normal);

    // The one look after the charger was connected: rapid charge, hidden until now, is turned off.
    battery.change(|s| (s.charger, s.rapid) = (Charger::None, true));
    rig.hw.charging.charger_moved();
    rig.look();
    battery.change(|s| s.charger = Charger::Full);
    rig.hw.charging.charger_moved();
    let state = wrong(rig.state());
    assert!(rig.hw.charging.look(&rig.hw, &state));
    assert_eq!(rig.writes(), ["Standard"]);
    assert_eq!((rig.mode(), rig.chosen()), (Some(Normal), Some(Normal)));
}

/// The firmware of some laptops answers late and wrong while it is busy: both modes on, Conservation or
/// Normal. Should that last, it is shown, and nothing else: nothing is written, whether a mode was chosen
/// or not, and the choice stays, also when it was the last answer before a sleep or a start.
#[test]
fn an_answer_that_comes_late_decides_nothing() {
    let picks = [None, Some(Normal), Some(Conservation), Some(Rapid)];
    for (chosen, all, charger) in picks.into_iter().flat_map(|chosen| {
        [true, false].into_iter().flat_map(move |all| {
            // On battery the driver finds no rapid charge.
            [Charger::Full, Charger::None].map(|charger| (chosen, all, charger))
        })
    }) {
        let case = format!("{chosen:?}, {all}, {charger:?}");
        let (mut rig, battery) = simulated(charger);
        rig.look();
        if let Some(mode) = chosen.filter(|mode| rig.hw.caps.battery_modes.contains(mode)) {
            rig.pick(mode);
        }
        rig.look();
        pass(HOUR);
        rig.look();
        rig.writes();
        let (before, right) = (rig.stored(), rig.mode());
        let late = |on: bool| battery.change(|s| s.late = on.then_some(all));

        late(true);
        rig.hw.charging.charger_moved();
        for _ in 0..20 {
            pass(LOOK_AGAIN);
            let (state, again) = rig.refresh(Cause::Poll);
            let wrong = [Normal, Conservation][usize::from(all)];
            assert_eq!((state.battery_mode, again), (Some(wrong), true), "{case}");
        }
        // A single one is not even shown: the state is read again at once.
        late(false);
        let once = rig.file().with_file_name(legion_control_core::fake::LATE);
        fs::write(&once, "1").unwrap();
        let (state, again) = rig.refresh(Cause::Poll);
        assert_eq!((state.battery_mode, again), (right, true), "{case}");
        fs::remove_file(once).unwrap();
        assert!(!rig.look(), "{case}");
        for off in [false, true] {
            late(true);
            rig.hw.charging.before_off(&rig.hw);
            late(false);
            match off {
                true => rig.boot(B),
                false => sleep(),
            }
            assert!(!rig.look(), "{case}, {off}");
            assert_eq!(rig.writes(), Vec::<String>::new(), "{case}, {off}");
            assert_eq!((rig.mode(), rig.report()), (right, None), "{case}, {off}");
        }
        let choice = |stored: Option<serde_json::Value>| Some(stored?["chosen"].clone());
        assert_eq!(choice(rig.stored()), choice(before), "{case}");
    }
}

/// A late answer is not proof that the battery is in the picked mode already, or that it took it.
#[test]
fn a_mode_is_written_whatever_a_late_answer_says() {
    let (rig, battery) = simulated(Charger::None);
    rig.look();
    battery.change(|s| s.late = Some(true));
    assert_eq!(rig.mode(), Some(Conservation), "wrong");
    // Busy to the end: the kernel took it, and nobody can tell.
    assert!(rig.hw.charging.pick(&rig.hw, "conservation").is_err());
    assert_eq!(rig.writes(), ["Long_Life"]);
    assert_eq!(rig.chosen(), None);
}

/// While the firmware is busy, a right answer comes late too: on the 82RG, for a second after the charger
/// was connected or unplugged. It is asked for again, and everything goes as it does with answers in time.
/// `busy`: so many late answers, from before the pick on or only once the mode was written.
#[test]
fn a_busy_firmware_changes_nothing_about_a_pick() {
    for (chosen, picked, charger, busy, from_the_write) in [
        (Normal, Conservation, Charger::Full, 2, false),
        (Normal, Conservation, Charger::Full, 2, true),
        // Until the pick itself looks once more what became of it.
        (Normal, Conservation, Charger::Full, 6, true),
        (Rapid, Normal, Charger::Full, 8, true),
        // Ignored for now, on battery.
        (Normal, Rapid, Charger::None, 2, false),
        (Normal, Rapid, Charger::None, 5, true),
    ] {
        let case = format!("{chosen:?}, {picked:?}, {busy}, {from_the_write}");
        let (rig, battery) = simulated(Charger::Full);
        rig.look();
        rig.pick(chosen);
        rig.look();
        battery.change(|s| s.charger = charger);
        rig.hw.charging.charger_moved();
        rig.look();
        pass(HOUR);
        rig.look();
        rig.writes();
        let late = rig.file().with_file_name(legion_control_core::fake::LATE);
        let is_busy = move || fs::write(&late, busy.to_string()).unwrap();
        if from_the_write {
            let (file, driver) = (rig.file(), battery.clone());
            written::answer(move |path, value| {
                (path == file).then(|| {
                    is_busy();
                    driver.write(value)
                })
            });
        } else {
            is_busy();
        }
        rig.pick(picked);
        assert_eq!(rig.writes(), [picked.as_charge_type()], "{case}");
        assert_eq!(rig.chosen(), Some(picked), "{case}");
        rig.look();
        assert_eq!((rig.chosen(), rig.report()), (Some(picked), None), "{case}");
        let conserves = picked == Conservation;
        assert_eq!(battery.switches().conservation, conserves, "{case}");
    }
}

/// Should it be busy for longer than anybody asks, the pick is told as failed, but not undone: what is on
/// becomes the choice once it can be read.
#[test]
fn a_firmware_that_is_busy_for_long_undoes_no_pick() {
    for busy in [9, 10, 12, 14] {
        let (rig, battery) = simulated(Charger::Full);
        rig.look();
        rig.pick(Normal);
        rig.look();
        pass(HOUR);
        rig.look();
        rig.writes();
        let (file, driver) = (rig.file(), battery.clone());
        let late = rig.file().with_file_name(legion_control_core::fake::LATE);
        written::answer(move |path, value| {
            (path == file).then(|| {
                fs::write(&late, busy.to_string()).unwrap();
                driver.write(value)
            })
        });
        assert!(
            rig.hw.charging.pick(&rig.hw, "conservation").is_err(),
            "{busy}"
        );
        assert_eq!(rig.writes(), ["Long_Life"], "{busy}: once");
        for _ in 0..5 {
            pass(LOOK_AGAIN);
            rig.read();
        }
        assert_eq!(
            (rig.mode(), rig.chosen(), rig.report()),
            (Some(Conservation), Some(Conservation), None),
            "{busy}"
        );
    }
}

/// The same with a pick that fails halfway: the battery goes back to the mode it was in.
#[test]
fn a_busy_firmware_loses_no_choice_with_a_failed_pick() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Conservation);
    rig.look();
    pass(HOUR);
    rig.look();
    battery.change(|s| s.writes = Writes::HalfDone);
    let (file, driver) = (rig.file(), battery.clone());
    let late = rig.file().with_file_name(legion_control_core::fake::LATE);
    fs::write(&late, "2").unwrap();
    written::answer(move |path, value| {
        (path == file).then(|| {
            let written = driver.write(value);
            driver.change(|s| s.writes = Writes::Taken);
            fs::write(&late, "2").unwrap();
            written
        })
    });
    assert!(rig.hw.charging.pick(&rig.hw, "rapid").is_err());
    assert_eq!(rig.mode(), Some(Conservation), "taken back");
    rig.look();
    assert_eq!((rig.chosen(), rig.report()), (Some(Conservation), None));
}

/// And with what is read before a sleep: another tool's mode, which nothing had read yet, is not undone
/// after it, and nobody is told that it was set while the laptop slept.
#[test]
fn a_busy_firmware_loses_no_change_made_before_a_sleep() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Normal);
    rig.look();
    pass(HOUR);
    rig.look();
    battery.change(|s| s.write("Long_Life").unwrap());
    let late = rig.file().with_file_name(legion_control_core::fake::LATE);
    fs::write(late, "2").unwrap();
    rig.hw.charging.before_off(&rig.hw);
    sleep();
    rig.look();
    assert_eq!(rig.mode(), Some(Conservation));
    assert_eq!((rig.chosen(), rig.report()), (Some(Conservation), None));
}

/// A mode that was set back is told as set back, also when that could only be read after a while.
#[test]
fn a_busy_firmware_hides_no_success() {
    let (mut rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Conservation);
    rig.look();
    rig.hw.charging.before_off(&rig.hw);
    battery.change(|s| (s.rapid, s.conservation) = (true, false));
    rig.boot(B);
    let (file, driver) = (rig.file(), battery.clone());
    let late = rig.file().with_file_name(legion_control_core::fake::LATE);
    written::answer(move |path, value| {
        (path == file).then(|| {
            fs::write(&late, "6").unwrap();
            driver.write(value)
        })
    });
    assert!(rig.read());
    assert_eq!(rig.mode(), Some(Conservation));
    assert_eq!(
        rig.report().map(|r| (r.found, r.chosen, r.restored)),
        Some((Rapid, Conservation, true))
    );
}

/// Rapid charge that was chosen stays chosen on battery, through a restart too, and one picked there
/// starts with the charger, also when the firmware takes 14 seconds to recognise it.
#[test]
fn rapid_charge_waits_for_the_charger() {
    let (mut rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Rapid);
    assert_eq!(rig.state().battery_mode_waiting, None);
    let unplug = |rig: &Rig| {
        battery.change(|s| s.charger = Charger::None);
        rig.hw.charging.charger_moved();
        assert!(!rig.look());
    };
    unplug(&rig);
    let waits = (Some(Normal), Some(Rapid));
    let shown = |rig: &Rig| {
        let state = rig.state();
        (state.battery_mode, state.battery_mode_waiting)
    };
    assert_eq!((shown(&rig), rig.chosen()), (waits, Some(Rapid)));
    start(&mut rig, &battery, B, Charger::Full);
    assert!(!rig.look());
    assert_eq!((shown(&rig), rig.report()), ((Some(Rapid), None), None));

    // Turned off, and picked again on battery.
    rig.pick(Normal);
    rig.look();
    unplug(&rig);
    rig.pick(Rapid);
    rig.look();
    assert_eq!((shown(&rig), battery.switches().rapid), (waits, false));
    rig.writes();
    battery.change(|s| {
        s.charger = Charger::Full;
        s.recognised_in = 7;
    });
    rig.hw.charging.charger_moved();
    for _ in 0..7 {
        rig.read();
        assert_eq!(shown(&rig), waits);
        pass(LOOK_AGAIN);
        battery.change(|s| s.recognised_in -= 1);
    }
    assert!(rig.look());
    assert_eq!(shown(&rig), (Some(Rapid), None));
    assert_eq!(rig.writes(), ["Fast", "Fast", "Fast", "Fast"]);
    assert_eq!((rig.chosen(), rig.report()), (Some(Rapid), None));
}

/// Seen on the reference 82RG: after the charger was unplugged, its firmware went on telling about
/// rapid charge, for how long nobody knows. While it does, every mode can be set on battery, and once
/// it stops, that is no change of anything.
#[test]
fn rapid_charge_that_is_told_on_battery_for_a_while() {
    for chosen in BatteryMode::ALL {
        let (rig, battery) = simulated(Charger::Full);
        battery.change(|s| s.firmware = Firmware::Keeps);
        rig.look();
        rig.pick(chosen);
        rig.look();
        let unplug = || {
            battery.change(|s| s.charger = Charger::None);
            rig.hw.charging.charger_moved();
        };
        let shown = || {
            let state = rig.state();
            (state.battery_mode, state.battery_mode_waiting)
        };
        unplug();
        rig.look();
        pass(HOUR);
        rig.look();
        assert_eq!((shown(), rig.mode()), ((Some(chosen), None), Some(chosen)));
        rig.writes();
        battery.change(|s| s.kept = false);
        rig.look();
        let hidden = match chosen {
            Rapid => (Some(Normal), Some(Rapid)),
            _ => (Some(chosen), None),
        };
        assert_eq!(shown(), hidden);
        battery.change(|s| s.charger = Charger::Full);
        rig.hw.charging.charger_moved();
        rig.look();
        assert_eq!(shown(), (Some(chosen), None));
        assert_eq!((rig.chosen(), rig.writes()), (Some(chosen), vec![]));

        // Picked on battery, while it is still told: taken at once.
        unplug();
        rig.look();
        for mode in [Rapid, Conservation, Normal, chosen] {
            rig.pick(mode);
            rig.look();
            let now = battery.switches();
            assert_eq!(now.rapid, mode == Rapid, "{mode:?}");
            assert_eq!(now.conservation, mode == Conservation, "{mode:?}");
        }
    }
}

/// The full-power adapter is connected and the firmware does not take the choice at all: told once,
/// like a mode that cannot be set back. Then nothing is written before the charger changes.
#[test]
fn a_choice_that_is_never_taken_is_told() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Normal);
    rig.look();
    rig.writes();
    // Refuses rapid charge from now on, and says that it is off.
    let file = rig.file();
    written::answer(move |path, _| (path == file).then_some(Ok(())));
    let picked = rig.hw.charging.pick(&rig.hw, Rapid.code());
    picked.expect("it may be taken later");
    assert_eq!(rig.state().battery_mode_waiting, Some(Rapid));
    assert!(rig.look());
    assert_eq!(rig.writes().len(), TRIES.len());
    let report = rig.report().unwrap();
    assert_eq!(
        (report.found, report.chosen, report.restored),
        (Normal, Rapid, false)
    );
    assert_eq!(rig.state().battery_mode_waiting, None, "shown as it is");
    pass(HOUR);
    assert!(!rig.look());
    assert_eq!(rig.report(), Some(report), "once");
    // The next charger is another try.
    battery.change(|s| s.charger = Charger::None);
    rig.hw.charging.charger_moved();
    assert!(!rig.look());
    battery.change(|s| s.charger = Charger::Full);
    rig.hw.charging.charger_moved();
    assert!(rig.look());
}

/// Both modes on that no write ends: three tries, and then the file is read once a minute at most, and
/// only for a client, since the kernel logs every such read as an error. The charger, a sleep and a
/// pick are reasons to try again.
#[test]
fn both_modes_on_that_cannot_be_ended_are_not_read_all_the_time() {
    let (rig, battery) = simulated(Charger::Full);
    rig.pick(Conservation);
    rig.look();
    rig.writes();
    battery.change(|s| {
        s.writes = Writes::Refused;
        s.rapid = true;
    });
    assert!(battery.switches().both_on());
    let tries = BOTH_ON_TRIES as usize;
    let charging = &rig.hw.charging;
    let tries_again = |why: &str| {
        assert_eq!(charging.before_read(), None, "{why}");
        assert!(rig.look(), "{why}");
        assert_eq!(rig.writes(), vec!["Long_Life"; tries], "{why}");
        assert_eq!(charging.poll_interval(&rig.hw.caps), None, "{why}");
        // Two minutes with a client.
        let mut read = 0;
        for _ in 0..60 {
            pass(LOOK_AGAIN);
            read += usize::from(charging.before_read().is_none());
            assert!(!rig.read(), "{why}");
        }
        assert_eq!((read, rig.writes().len()), (2, 0), "{why}");
        assert_eq!(rig.state().battery_mode, Some(Conservation), "{why}");
    };
    tries_again("first");
    charging.charger_moved();
    tries_again("the charger");
    charging.before_off(&rig.hw);
    sleep();
    tries_again("a sleep");
    charging.picked(Conservation.code());
    tries_again("a pick");

    // Another tool ends it: noticed within a minute, and its mode is the choice.
    battery.change(|s| {
        s.writes = Writes::Taken;
        s.write("Standard").unwrap();
    });
    for _ in 0..=30 {
        pass(LOOK_AGAIN);
        rig.read();
    }
    assert_eq!(
        (rig.state().battery_mode, rig.chosen()),
        (Some(Normal), Some(Normal))
    );
}

/// Where the service may not write the modes it cannot end both on either: that is read, and logged by
/// the kernel, once in a while.
#[test]
fn both_modes_on_without_a_way_to_end_it_is_read_once_in_a_while() {
    let (mut rig, battery) = simulated(Charger::Full);
    battery.change(|s| s.conservation = true);
    let mut caps = Capabilities::clone(&rig.hw.caps);
    caps.battery_modes.clear();
    rig.hw.caps = std::sync::Arc::new(caps);
    let mut reads = 0;
    for _ in 0..90 {
        reads += usize::from(rig.hw.charging.before_read().is_none());
        assert!(!rig.read());
        pass(LOOK_AGAIN);
    }
    assert_eq!(reads, 3, "in three minutes");
    assert_eq!(rig.writes(), Vec::<String>::new());
}

/// The same with another mode chosen: "Conservation", which stands in for the reads that are left out,
/// is nobody's choice. Another tool's mode is, once it is read.
#[test]
fn nothing_is_decided_by_what_was_not_read() {
    let (mut rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Rapid);
    rig.look();
    rig.hw.charging.before_off(&rig.hw);
    battery.change(|s| {
        s.writes = Writes::Refused;
        s.conservation = true;
    });
    rig.boot(B);
    assert!(rig.look());
    assert_eq!(
        rig.report().map(|r| (r.found, r.chosen, r.restored)),
        Some((Conservation, Rapid, false))
    );
    battery.change(|s| {
        s.writes = Writes::Taken;
        s.write("Standard").unwrap();
    });
    let mut chosen = Vec::new();
    for _ in 0..40 {
        pass(LOOK_AGAIN);
        rig.read();
        chosen.extend(rig.chosen());
    }
    chosen.dedup();
    assert_eq!(chosen, [Rapid, Normal]);
}

/// Without a client the service looks only while it waits for something. A failed write, a failed read
/// or a battery that is gone does not keep it waiting for ever.
#[test]
fn nothing_is_waited_for_without_an_end() {
    // Both modes on, one failed try, and then conservation is on alone.
    let (rig, battery) = simulated(Charger::Full);
    rig.pick(Conservation);
    rig.look();
    battery.change(|s| (s.writes, s.rapid) = (Writes::Refused, true));
    assert!(rig.read());
    battery.change(|s| s.rapid = false);
    assert!(!rig.look());

    // Nothing can be read any more: right after the charger was connected, while a change made
    // elsewhere is still too new, and after a failed try to end both modes.
    let silent = |rig: &Rig, battery: &Battery| {
        battery.change(|s| s.silent = true);
        assert_eq!(rig.mode(), None);
        assert!(!rig.look());
    };
    let (rig, battery) = simulated(Charger::Full);
    rig.pick(Rapid);
    rig.look();
    rig.hw.charging.charger_moved();
    silent(&rig, &battery);

    battery.change(|s| s.silent = false);
    rig.look();
    battery.change(|s| s.write("Standard").unwrap());
    rig.read();
    assert!(rig.hw.charging.poll_interval(&rig.hw.caps).is_some());
    silent(&rig, &battery);

    battery.change(|s| s.silent = false);
    rig.pick(Conservation);
    rig.look();
    battery.change(|s| (s.writes, s.rapid) = (Writes::Refused, true));
    rig.read();
    silent(&rig, &battery);
}

/// The first read after the charger was connected fails, and nothing else would look again: rapid
/// charge that was on unseen is turned off all the same.
#[test]
fn a_failed_read_does_not_lose_the_charger() {
    let (rig, battery) = simulated(Charger::None);
    rig.pick(Normal);
    rig.look();
    rig.writes();
    let (mut rig, battery) = (rig, battery);
    // The kernel knows of rapid charge, and it is on underneath.
    battery.change(|s| s.driver_knows_rapid = true);
    rig.restart();
    rig.look();
    battery.change(|s| (s.charger, s.silent) = (Charger::Full, true));
    rig.hw.charging.charger_moved();
    assert!(!rig.read());
    battery.change(|s| s.silent = false);
    assert_eq!(rig.mode(), Some(Rapid));
    assert!(rig.look());
    assert_eq!(rig.writes(), ["Standard"]);
    assert_eq!((rig.mode(), rig.chosen()), (Some(Normal), Some(Normal)));
}

/// A hibernation during which another system set the clock chip back: the kernel counts no sleep, and
/// logind's word has to do. Nothing is decided before it, nor by a sleep that never comes.
#[test]
fn a_sleep_that_the_clocks_miss_is_told_by_logind() {
    for chosen in [Conservation, Normal] {
        let (rig, battery) = simulated(Charger::Full);
        rig.look();
        rig.pick(chosen);
        rig.look();
        pass(HOUR);
        rig.look();
        rig.writes();
        rig.hw.charging.before_off(&rig.hw);
        rig.hw.charging.going_to_sleep();
        assert!(!rig.read(), "still awake");
        battery.change(|s| (s.rapid, s.conservation) = (true, false));
        for _ in 0..3 {
            assert!(!rig.read(), "awake again, and nobody told of it yet");
            pass(LOOK_AGAIN);
        }
        assert_eq!((rig.chosen(), rig.writes()), (Some(chosen), vec![]));
        rig.refresh(Cause::Resume);
        rig.look();
        assert_eq!(rig.writes(), [chosen.as_charge_type()]);
        assert_eq!((rig.mode(), rig.chosen()), (Some(chosen), Some(chosen)));
        assert_eq!(
            rig.report().map(|r| (r.found, r.chosen, r.restored)),
            Some((Rapid, chosen, true))
        );

        // logind's second word never comes: the service looks again after two minutes.
        rig.hw.charging.going_to_sleep();
        pass(SLEEP_BEGINS);
        rig.look();
        rig.set_elsewhere(Rapid);
        battery.change(|s| (s.rapid, s.conservation) = (true, false));
        pass(HOUR);
        rig.look();
        assert_eq!(rig.chosen(), Some(Rapid));
    }
}

/// The system goes to sleep in the middle of a read: whether the mode is from before the sleep or from
/// after it, nobody knows, so nothing is decided by it, and the service looks again by itself.
#[test]
fn a_read_with_a_sleep_in_the_middle_decides_nothing() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Conservation);
    rig.look();
    rig.writes();
    let charging = &rig.hw.charging;
    assert_eq!(charging.before_read(), None);
    battery.change(|s| (s.rapid, s.conservation) = (true, false));
    sleep();
    let state = rig.hw.sysfs.state();
    assert_eq!(state.battery_mode, Some(Rapid));
    let change = Change {
        cause: Cause::Poll,
        before: &state,
        after: &state,
    };
    assert!(charging.on_refresh(&rig.hw, &change), "read again");
    assert_eq!((rig.chosen(), rig.writes()), (Some(Conservation), vec![]));
    assert!(charging.poll_interval(&rig.hw.caps).is_some());
    rig.look();
    assert_eq!(rig.writes(), ["Long_Life"]);
    assert_eq!(
        (rig.mode(), rig.chosen()),
        (Some(Conservation), Some(Conservation))
    );
}

/// A laptop without rapid charge (in this boot): nothing depends on the charger, and without a client
/// one failed read after a start or a wake is repeated all the same.
#[test]
fn a_failed_first_read_is_repeated_without_a_client() {
    for sleeps in [false, true] {
        let (mut rig, battery) = simulated(Charger::None);
        assert_eq!(rig.hw.caps.battery_modes, [Normal, Conservation]);
        rig.look();
        rig.pick(Conservation);
        rig.look();
        rig.writes();
        rig.hw.charging.before_off(&rig.hw);
        battery.change(|s| s.conservation = false);
        match sleeps {
            true => sleep(),
            false => rig.boot(B),
        }
        battery.change(|s| s.silent = true);
        assert!(!rig.read());
        let interval = || rig.hw.charging.poll_interval(&rig.hw.caps);
        assert_eq!(interval(), Some(LOOK_AGAIN));
        // For longer than that, it is looked at now and then.
        if sleeps {
            rig.look();
            assert_eq!(interval(), Some(LOOK_LATER));
            pass(LOOK_LATER);
        }
        battery.change(|s| s.silent = false);
        assert!(rig.look());
        assert_eq!(interval(), None);
        assert_eq!(rig.writes(), ["Long_Life"]);
        assert_eq!(rig.mode(), Some(Conservation));
    }
}

/// The driver turns rapid charge off, and then conservation on or off. An error of the second call is
/// none where the battery is in the picked mode by then.
#[test]
fn a_write_that_fails_halfway_counts_by_what_is_on() {
    let set = |mode: BatteryMode, rapid, conservation| {
        let (rig, battery) = simulated(Charger::Full);
        battery.change(|s| {
            s.writes = Writes::HalfDone;
            (s.rapid, s.conservation) = (rapid, conservation);
        });
        let request = Request::battery_mode(mode.code()).unwrap();
        let result = setter::execute(&rig.hw, &request);
        (result.is_ok(), rig.mode())
    };
    assert_eq!(set(Normal, true, false), (true, Some(Normal)));
    assert_eq!(set(Conservation, true, true), (true, Some(Conservation)));
    assert_eq!(set(Conservation, true, false), (false, Some(Normal)));
    assert_eq!(set(Rapid, false, true), (false, Some(Normal)));
}

/// A pick that fails leaves everything as it was, also when the first half of it worked. The user is
/// told of the failure, and the mode is no change made by somebody else, now or after a sleep.
#[test]
fn a_pick_that_fails_changes_nothing() {
    for (chosen, picked) in [
        (Rapid, Conservation),
        (Conservation, Rapid),
        (Conservation, Normal),
        (Normal, Conservation),
    ] {
        for (first, then) in [
            (Writes::Refused, Writes::Refused),
            (Writes::HalfDone, Writes::Taken),
            (Writes::HalfDone, Writes::HalfDone),
        ] {
            let case = format!("{chosen:?}, {picked:?} {first:?}, {then:?}");
            let (rig, battery) = simulated(Charger::Full);
            rig.look();
            rig.pick(chosen);
            rig.look();
            pass(HOUR);
            rig.look();
            battery.change(|s| s.writes = first);
            // The write that takes it back comes second.
            let (file, later) = (rig.file(), battery.clone());
            let writes = std::cell::Cell::new(0);
            written::answer(move |path, value| {
                (path == file).then(|| {
                    if writes.replace(writes.get() + 1) == 1 {
                        later.change(|s| s.writes = then);
                    }
                    later.write(value)
                })
            });
            assert!(
                rig.hw.charging.pick(&rig.hw, picked.code()).is_err(),
                "{case}"
            );
            let taken_back = then == Writes::Taken || first == Writes::Refused;
            if taken_back {
                assert_eq!(rig.mode(), Some(chosen), "{case}");
            }
            rig.look();
            assert_eq!(rig.chosen(), Some(chosen), "{case}");
            rig.hw.charging.before_off(&rig.hw);
            sleep();
            rig.look();
            assert_eq!((rig.chosen(), rig.report()), (Some(chosen), None), "{case}");
        }
    }
}

/// The same for longer than the service looks by itself. The first read that works tells of the rapid
/// charge that the firmware hid until then: nobody's change.
#[test]
fn a_battery_that_cannot_be_read_for_a_while_loses_no_choice() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    battery.change(|s| (s.charger, s.recognised_in) = (Charger::Full, 3));
    rig.hw.charging.charger_moved();
    rig.pick(Normal);
    rig.read();
    assert!(battery.switches().rapid, "ignored");
    battery.change(|s| (s.silent, s.recognised_in) = (true, 0));
    rig.look();
    pass(HOUR);
    battery.change(|s| s.silent = false);
    assert_eq!(rig.mode(), Some(Rapid));
    assert!(rig.look());
    assert_eq!((rig.mode(), rig.chosen()), (Some(Normal), Some(Normal)));
}

/// logind announces a sleep up to seconds before it, and the service goes on reading; a sleep may also
/// come in two parts (suspend-then-hibernate) or without a word. What it changed is set back.
#[test]
fn a_change_during_a_sleep_is_set_back_whatever_was_read_before_it() {
    for (chosen, announced, in_two_parts) in [
        (Conservation, true, false),
        (Conservation, true, true),
        (Conservation, false, false),
        (Normal, true, false),
        (Normal, true, true),
        (Normal, false, false),
    ] {
        let case = format!("{chosen:?}, {announced}, {in_two_parts}");
        let (rig, battery) = simulated(Charger::Full);
        rig.look();
        rig.pick(chosen);
        rig.look();
        rig.writes();
        if announced {
            rig.hw.charging.before_off(&rig.hw);
        }
        assert!(!rig.read(), "{case}: still awake");
        pass(LOOK_AGAIN);
        assert!(!rig.read(), "{case}");
        if in_two_parts {
            sleep();
            assert!(!rig.read(), "{case}");
        }
        battery.change(|s| (s.rapid, s.conservation) = (true, false));
        sleep();
        assert!(rig.look(), "{case}");
        assert_eq!(rig.writes(), [chosen.as_charge_type()], "{case}");
        assert_eq!(rig.mode(), Some(chosen), "{case}");
        assert_eq!(rig.chosen(), Some(chosen), "{case}");
        // The one read in between was too early to tell that rapid charge was off.
        let told = chosen == Conservation || !in_two_parts;
        assert_eq!(
            rig.report().map(|r| (r.found, r.chosen, r.restored)),
            told.then_some((Rapid, chosen, true)),
            "{case}"
        );
        // The same without a sleep is somebody's change.
        battery.change(|s| (s.rapid, s.conservation) = (true, false));
        pass(HOUR);
        assert!(!rig.look(), "{case}");
        assert_eq!(rig.chosen(), Some(Rapid), "{case}");
    }
}

/// A mode picked right after a wake, before anything was read, is newer than the sleep: what a tool sets
/// after it is a change like any other.
#[test]
fn a_mode_picked_right_after_a_sleep_ends_it() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Normal);
    rig.look();
    rig.hw.charging.before_off(&rig.hw);
    sleep();
    rig.pick(Conservation);
    rig.writes();
    battery.change(|s| s.write("Standard").unwrap());
    assert!(!rig.look());
    assert_eq!(rig.writes(), Vec::<String>::new());
    assert_eq!((rig.chosen(), rig.report()), (Some(Normal), None));
}

/// Another tool turns rapid charge off while nothing looks, and then the laptop is shut down or goes
/// to sleep: that change was made while the system ran, and stays. Unplugged at that very moment, the
/// charger only looks like it.
#[test]
fn rapid_charge_turned_off_elsewhere_just_before_the_end_stays_off() {
    let ready = || {
        let (rig, battery) = simulated(Charger::Full);
        rig.look();
        rig.pick(Rapid);
        rig.look();
        pass(HOUR);
        rig.look();
        rig.writes();
        (rig, battery)
    };
    for sleeps in [true, false] {
        let (mut rig, battery) = ready();
        battery.change(|s| s.write("Standard").unwrap());
        let before = clock();
        rig.hw.charging.before_off(&rig.hw);
        assert_eq!(clock() - before, LASTING, "once it lasts");
        assert_eq!(rig.chosen(), Some(Normal));
        match sleeps {
            true => sleep(),
            false => rig.boot(B),
        }
        assert!(!rig.look());
        assert_eq!(rig.writes(), Vec::<String>::new());
        assert_eq!(
            (rig.mode(), rig.chosen(), rig.report()),
            (Some(Normal), Some(Normal), None)
        );
    }

    let (rig, battery) = ready();
    battery.change(|s| s.recognised_in = u8::MAX);
    let gone = battery.clone();
    TEST_MEANWHILE.set(Some(Box::new(move || {
        gone.change(|s| s.charger = Charger::None);
    })));
    rig.hw.charging.before_off(&rig.hw);
    assert_eq!(rig.chosen(), Some(Rapid));

    // Nothing is waited for otherwise.
    let (rig, _battery) = ready();
    let before = clock();
    rig.hw.charging.before_off(&rig.hw);
    rig.set_elsewhere(Conservation);
    rig.hw.charging.before_off(&rig.hw);
    assert_eq!((clock(), rig.chosen()), (before, Some(Conservation)));
}

/// "Set back" is told only once the battery is in the chosen mode, and only of a change.
#[test]
fn a_choice_that_waits_is_not_told_as_set_back() {
    // Another system turned conservation on, and Linux starts on battery: the kernel has no rapid
    // charge in this boot.
    let (mut rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Rapid);
    rig.look();
    rig.writes();
    rig.hw.charging.before_off(&rig.hw);
    battery.change(|s| {
        (s.rapid, s.conservation) = (false, true);
        s.charger = Charger::None;
        s.load_driver();
    });
    rig.boot(B);
    rig.look();
    assert_eq!(rig.writes(), ["Standard"]);
    let state = rig.state();
    assert_eq!(
        (state.battery_mode, state.battery_mode_waiting),
        (Some(Normal), Some(Rapid))
    );
    assert_eq!(state.battery_mode_restore, None);
    start(&mut rig, &battery, C, Charger::Full);
    assert!(rig.look());
    assert_eq!((rig.mode(), rig.report()), (Some(Rapid), None));

    // Unplugged and plugged in again while the system slept, and recognised only a while after the
    // wake: nothing was changed.
    rig.hw.charging.before_off(&rig.hw);
    sleep();
    battery.change(|s| s.recognised_in = 4);
    for _ in 0..4 {
        rig.read();
        assert_eq!(rig.state().battery_mode_waiting, Some(Rapid));
        pass(LOOK_AGAIN);
        battery.change(|s| s.recognised_in -= 1);
    }
    rig.look();
    assert_eq!((rig.mode(), rig.chosen()), (Some(Rapid), Some(Rapid)));
    assert_eq!(rig.report(), None);
}

/// A read in the middle of plugging in or unplugging: the firmware may tell about rapid charge, or
/// hide it, a moment before the charger's input says that it is there, or gone.
#[test]
fn a_read_in_the_middle_of_plugging_decides_nothing() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Rapid);
    rig.look();
    battery.change(|s| s.recognised_in = u8::MAX);
    rig.read();
    pass(LOOK_AGAIN);
    battery.change(|s| (s.charger, s.recognised_in) = (Charger::None, 0));
    rig.hw.charging.charger_moved();
    rig.look();
    assert_eq!(rig.chosen(), Some(Rapid));

    // Normal picked on battery, where the firmware ignores that rapid charge is turned off.
    rig.pick(Normal);
    rig.look();
    rig.writes();
    battery.change(|s| s.recognised_early = true);
    assert_eq!(rig.mode(), Some(Rapid));
    assert!(!rig.read());
    battery.change(|s| (s.charger, s.recognised_early) = (Charger::Full, false));
    rig.hw.charging.charger_moved();
    assert!(rig.look());
    assert_eq!(rig.writes(), ["Standard"]);
    assert_eq!((rig.mode(), rig.chosen()), (Some(Normal), Some(Normal)));
}

/// The kernel's events cannot be received: the next read finds another charger by itself.
#[test]
fn a_charger_without_an_event_is_noticed() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    battery.change(|s| s.charger = Charger::None);
    rig.look();
    rig.pick(Normal);
    rig.look();
    rig.writes();
    assert!(battery.switches().rapid, "ignored");
    pass(HOUR);
    battery.change(|s| s.charger = Charger::Full);
    assert!(rig.look());
    assert_eq!(rig.writes(), ["Standard"]);
    assert_eq!((rig.mode(), rig.chosen()), (Some(Normal), Some(Normal)));
}

/// Rapid charge cannot be turned off for a chosen Normal. That stays told while the charger is unplugged,
/// where rapid charge reads as Normal, and is not told again with every charger.
#[test]
fn a_failure_is_told_once_whatever_the_charger_does() {
    let (mut rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Normal);
    rig.look();
    rig.hw.charging.before_off(&rig.hw);
    battery.change(|s| (s.rapid, s.writes) = (true, Writes::Refused));
    rig.boot(B);
    rig.look();
    let failure = rig.report().unwrap();
    assert_eq!(
        (failure.found, failure.chosen, failure.restored),
        (Rapid, Normal, false)
    );
    // Told an hour ago.
    let earlier = BatteryModeRestore {
        at_unix_s: failure.at_unix_s - 3600,
        ..failure
    };
    let mut record = rig.hw.charging.inner().record.clone().unwrap();
    record.restore.as_mut().unwrap().report = earlier;
    rig.hw.charging.inner().record = Some(record);
    for _ in 0..2 {
        battery.change(|s| s.charger = Charger::None);
        rig.hw.charging.charger_moved();
        rig.look();
        assert_eq!((rig.mode(), rig.report()), (Some(Normal), Some(earlier)));
        battery.change(|s| s.charger = Charger::Full);
        rig.hw.charging.charger_moved();
        rig.look();
        assert_eq!((rig.mode(), rig.report()), (Some(Rapid), Some(earlier)));
    }
    battery.change(|s| s.writes = Writes::Taken);
    rig.hw.charging.charger_moved();
    rig.look();
    assert_eq!((rig.mode(), rig.report()), (Some(Normal), None));
}

/// Conservation cannot be set back after a sleep on battery, the charger is connected, and the service
/// may restart before the firmware has recognised it. Rapid charge that is hidden then, and told a
/// moment later, was on all along: the choice stays Conservation, and the next start is another try.
#[test]
fn a_choice_that_could_not_be_set_outlives_the_charger() {
    for (firmware, restarts) in [
        (Firmware::Hides, true),
        (Firmware::Hides, false),
        (Firmware::Keeps, true),
        (Firmware::Keeps, false),
    ] {
        let case = format!("{firmware:?}, {restarts}");
        let (mut rig, battery) = simulated(Charger::Full);
        battery.change(|s| s.firmware = firmware);
        rig.look();
        rig.pick(Conservation);
        rig.look();
        rig.hw.charging.before_off(&rig.hw);
        battery.change(|s| {
            (s.charger, s.writes) = (Charger::None, Writes::Refused);
            (s.rapid, s.conservation) = (true, false);
        });
        sleep();
        rig.look();
        let told = firmware == Firmware::Keeps;
        assert_eq!(
            rig.mode(),
            Some(if told { Rapid } else { Normal }),
            "{case}"
        );
        assert_eq!(rig.chosen(), Some(Conservation), "{case}");
        battery.change(|s| (s.charger, s.recognised_in) = (Charger::Full, 3));
        rig.hw.charging.charger_moved();
        for _ in 0..3 {
            rig.read();
            assert_eq!(rig.mode(), Some(Normal), "{case}");
            pass(LOOK_AGAIN);
        }
        if restarts {
            rig.hw.charging.before_off(&rig.hw);
            rig.restart();
            rig.read();
        }
        battery.change(|s| s.recognised_in = 0);
        pass(LOOK_AGAIN);
        rig.look();
        assert_eq!(rig.mode(), Some(Rapid), "{case}");
        assert_eq!(rig.chosen(), Some(Conservation), "{case}");
        rig.hw.charging.before_off(&rig.hw);
        battery.change(|s| s.writes = Writes::Taken);
        rig.boot(B);
        rig.look();
        assert_eq!(rig.mode(), Some(Conservation), "{case}");
        assert_eq!(rig.chosen(), Some(Conservation), "{case}");
    }
}

/// A read of the charger's input that fails is no other charger: nothing is waited for or written again.
#[test]
fn a_charger_that_cannot_be_read_is_the_same_one() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Normal);
    rig.look();
    let online = rig.hw.sysfs.path(paths::AC_ONLINE);
    let full = (rig.hw.sysfs).path(&format!("{}/{}", paths::LCW_WMI_DIR, paths::AC_FULL_POWER));
    for file in [online, full] {
        fs::write(&file, "").unwrap();
        rig.read();
        assert_eq!(rig.hw.charging.poll_interval(&rig.hw.caps), None);
        fs::write(&file, "1").unwrap();
        rig.read();
        assert_eq!(rig.hw.charging.poll_interval(&rig.hw.caps), None);
    }
    // Another tool's Rapid charge right after it is its own, and so is its Normal while the charger
    // cannot be read.
    battery.change(|s| s.write("Fast").unwrap());
    rig.look();
    assert_eq!((rig.mode(), rig.chosen()), (Some(Rapid), Some(Rapid)));
    battery.change(|s| s.write("Standard").unwrap());
    fs::write(rig.hw.sysfs.path(paths::AC_ONLINE), "").unwrap();
    rig.look();
    assert_eq!((rig.mode(), rig.chosen()), (Some(Normal), Some(Normal)));
}

/// The first look after a start finds Normal instead of Rapid charge and waits for a moment. A tool
/// that sets Conservation meanwhile, as at every start, does so while the system runs.
#[test]
fn a_tool_right_after_the_start_is_not_undone() {
    let (mut rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Rapid);
    rig.look();
    rig.writes();
    rig.hw.charging.before_off(&rig.hw);
    battery.change(|s| s.rapid = false);
    rig.boot(B);
    assert!(!rig.read());
    battery.change(|s| s.write("Long_Life").unwrap());
    pass(LOOK_AGAIN);
    assert!(!rig.look());
    assert_eq!(rig.writes(), Vec::<String>::new());
    assert_eq!((rig.chosen(), rig.report()), (Some(Conservation), None));
}

/// The disk is full for a moment while a mode is picked. It is stored at the next look or, when
/// nothing looks, when the service stops: the next start would set the older choice back.
#[test]
fn a_choice_that_could_not_be_stored_is_stored_later() {
    for looks in [true, false] {
        let rig = Rig::new("82rg");
        rig.look();
        rig.pick(Conservation);
        rig.look();
        let state = rig.dir.path().join("state");
        let in_the_way = state.join(format!(".{CHARGING_FILE}.tmp"));
        fs::create_dir(&in_the_way).unwrap();
        rig.pick(Normal);
        rig.look();
        assert_eq!(rig.chosen(), Some(Conservation), "still the old one");
        fs::remove_dir(&in_the_way).unwrap();
        match looks {
            true => assert!(!rig.read()),
            false => rig.hw.charging.before_off(&rig.hw),
        }
        assert_eq!(rig.chosen(), Some(Normal));
    }
}

/// What clients are told after another tool turned rapid charge off: one change, not back and forth.
#[test]
fn a_change_made_elsewhere_is_shown_once() {
    let (rig, battery) = simulated(Charger::Full);
    rig.look();
    rig.pick(Rapid);
    rig.look();
    battery.change(|s| s.write("Standard").unwrap());
    let mut shown = Vec::new();
    for _ in 0..6 {
        let (state, _) = rig.refresh(Cause::Poll);
        shown.push((state.battery_mode, state.battery_mode_waiting));
        // Decided at this read: told with it, not with the next one.
        let decided = rig.chosen() == Some(Normal);
        assert_eq!(state.battery_mode_waiting.is_none(), decided);
        pass(LOOK_AGAIN);
    }
    shown.dedup();
    assert_eq!(shown, [(Some(Normal), Some(Rapid)), (Some(Normal), None)]);
}

/// The stored file between versions: 0.2.0-beta.5 reads what this one writes, and this one what that
/// one wrote, without losing the choice.
#[test]
fn the_stored_file_goes_both_ways() {
    #[derive(Deserialize)]
    struct Beta5 {
        version: u32,
        chosen: BatteryMode,
        seen: BatteryMode,
        boot: Option<String>,
    }
    let (mut rig, battery) = simulated(Charger::Full);
    rig.pick(Rapid);
    rig.look();
    let old: Beta5 = serde_json::from_value(rig.stored().unwrap()).unwrap();
    assert_eq!((old.version, old.chosen, old.seen), (1, Rapid, Rapid));
    assert_eq!(old.boot.as_deref(), Some(A));

    let written = format!(
        r#"{{"version":1,"chosen":"conservation","seen":"conservation","boot":"{A}","restore":null}}"#
    );
    fs::write(rig.dir.path().join("state").join(CHARGING_FILE), written).unwrap();
    battery.change(|s| (s.rapid, s.conservation) = (true, true));
    rig.boot(B);
    assert!(rig.look());
    assert_eq!(
        (rig.mode(), rig.chosen()),
        (Some(Conservation), Some(Conservation))
    );
    assert_eq!(rig.stored().unwrap()["rapid"], true);
}

#[test]
fn the_unit_hands_the_boot_over() {
    let unit = include_str!("../../../../data/legion-controld.service");
    let line = format!("Environment={BOOT_ID_ENV}=%b");
    assert!(unit.lines().any(|l| l.trim() == line), "{line}");
    // It hides the kernel's file, which is why.
    assert!(unit.lines().any(|l| l.trim() == "ProcSubset=pid"));
}
