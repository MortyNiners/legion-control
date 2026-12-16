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

use super::*;
use crate::hooks::Cause;
use crate::setter::testing::{fake_laptop, hw, put};
use crate::setter::written;

const A: &str = "5d1c9e0a7b3f4e629a18c04f6b2d8e75";
const B: &str = "0f8e2d6c4b1a49e8a7c3d5b9e1f20a64";
const C: &str = "9b7a3e5d1c2f48a6b0e4d8c6f2a1b3e7";

fn record(chosen: BatteryMode, seen: BatteryMode, boot: Option<&str>) -> Record {
    Record {
        version: VERSION,
        chosen,
        seen,
        boot: boot.map(str::to_owned),
        restore: None,
    }
}

/// What was stored, the mode now, this boot, the first look of the run, what is offered, whether
/// GNOME's "Preserve battery health" is on (UPower's file), the step.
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
    // After a restore that failed: Rapid stayed.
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
        // Found by a restart within the same boot: changed while the system ran.
        (&chosen, Rapid, Some(A), true, &all, false, Adopt),
        // Found at the start of a new boot: changed while Linux was off.
        (&chosen, Rapid, Some(B), true, &all, false, Restore),
        (&chosen, Normal, Some(B), true, &all, false, Restore),
        (&failed, Normal, Some(B), true, &all, false, Restore),
        // Where one boot cannot be told from another, it may have been somebody's.
        (&chosen, Rapid, None, true, &all, false, Adopt),
        (&never_told, Rapid, Some(B), true, &all, false, Adopt),
        // Back to the choice by itself: nothing to write.
        (&failed, Conservation, Some(B), true, &all, false, Note),
        // After a failed restore, the same mode again: not tried again.
        (&failed, Rapid, Some(B), true, &all, false, Note),
        (&failed, Rapid, Some(A), true, &all, false, Nothing),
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
        // A choice that is no longer offered stays, as without the switch.
        (&rapid, Conservation, Some(B), true, &no_rapid, true, Note),
    ];
    for (i, &(record, current, boot, start, offered, upower, step)) in cases.iter().enumerate() {
        assert_eq!(
            decide(record, current, boot, start, offered, upower),
            step,
            "case {i}: {record:?} now {current:?} in {boot:?}, start {start}, offered {offered:?}, \
             UPower {upower}"
        );
    }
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
        let request = Request::battery_mode(mode.code()).unwrap();
        setter::execute(&self.hw, &request).unwrap();
        self.hw.charging.picked(mode.code());
    }

    /// A read of the state and what the module does after it (`service::after_read`).
    fn look(&self) -> bool {
        let state = self.hw.sysfs.state();
        let change = Change {
            cause: Cause::Poll,
            before: &state,
            after: &state,
        };
        self.hw.charging.on_refresh(&self.hw, &change)
    }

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
        let mut state = State::default();
        self.hw.charging.fill_state(&mut state);
        state.battery_mode_restore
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

#[test]
fn a_failed_restore_is_reported_and_not_repeated() {
    let mut rig = Rig::new("82rg");
    rig.look();
    rig.pick(Conservation);
    rig.set_elsewhere(Rapid);
    rig.boot(B);
    // The file takes no write (refused for root too: O_NOFOLLOW), but reads as before.
    let file = rig.file();
    let real = file.with_file_name("charge_types.real");
    fs::rename(&file, &real).unwrap();
    std::os::unix::fs::symlink(&real, &file).unwrap();
    written::take();
    assert!(rig.look());
    assert_eq!(rig.mode(), Some(Rapid));
    let report = rig.report().unwrap();
    assert_eq!(
        (report.found, report.chosen, report.restored),
        (Rapid, Conservation, false)
    );
    assert_eq!(written::take().len(), 1, "one try");
    // Not again: in this run, after a restart in this boot, or in the next boot.
    assert!(!rig.look());
    rig.restart();
    assert!(!rig.look());
    assert_eq!(rig.report(), Some(report));
    rig.boot(C);
    assert!(!rig.look());
    assert!(written::take().is_empty());
    assert_eq!(rig.chosen(), Some(Conservation), "the choice stays");

    // Back in boot B (the report's), the user picks a mode: the failure no longer holds.
    fs::remove_file(&file).unwrap();
    fs::rename(&real, &file).unwrap();
    rig.boot(B);
    assert!(rig.report().is_some_and(|r| !r.restored));
    rig.pick(Normal);
    assert_eq!(rig.report(), None);
}

#[test]
fn nothing_is_set_back_where_it_cannot_be_told_or_done() {
    // Started in a new boot with Rapid after Conservation was chosen in boot A.
    let prepared = || {
        let rig = Rig::new("82rg");
        rig.look();
        rig.pick(Conservation);
        rig.set_elsewhere(Rapid);
        put(&rig.hw.sysfs, paths::BOOT_ID, &format!("{B}\n"));
        written::take();
        rig
    };

    // The kernel shows the file read-only: no charging modes are offered.
    let mut rig = prepared();
    let file = rig.file();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
    rig.restart();
    assert!(rig.hw.caps.battery_modes.is_empty() && !rig.hw.caps.battery_mode_restore);
    assert!(!rig.look());
    assert_eq!((rig.mode(), rig.report()), (Some(Rapid), None));
    assert_eq!(rig.chosen(), Some(Conservation));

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

    // The switch turned off in GNOME (UPower writes Standard) while the service runs: the choice.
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
    let report = rig.report().unwrap();
    assert_eq!(
        (report.found, report.chosen, report.restored),
        (Normal, Rapid, true)
    );
    // Conservation, as UPower puts it back at its start, is the choice there too.
    rig.set_elsewhere(Conservation);
    rig.boot(C);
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

#[test]
fn the_unit_hands_the_boot_over() {
    let unit = include_str!("../../../../data/legion-controld.service");
    let line = format!("Environment={BOOT_ID_ENV}=%b");
    assert!(unit.lines().any(|l| l.trim() == line), "{line}");
    // It hides the kernel's file, which is why.
    assert!(unit.lines().any(|l| l.trim() == "ProcSubset=pid"));
}
