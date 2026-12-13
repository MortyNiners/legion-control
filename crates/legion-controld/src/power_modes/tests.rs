//! When the automation acts (pure table), and what it does to the fake 82RG of `setter::testing`.
//! The fake tree is plain files, so tests play the firmware's part for Custom.

use std::cell::Cell;
use std::fs;

use legion_control_core::ThermalMode::{Balanced, Custom, Performance, Quiet};
use legion_control_core::follow::DEBOUNCE;
use legion_control_core::paths;
use tempfile::TempDir;

use super::*;
use crate::setter::testing::{fake_82rg, hw, put};
use crate::store::{CHARGING_FILE, SYSTEM_STATE_DIR};

/// The list of the fake 82RG's only platform-profile handler.
const GAMEZONE_CHOICES: &str = "/sys/class/platform-profile/platform-profile-0/choices";

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

/// The laptop and the service, with a clock that only moves in [`Rig::later`].
struct Rig {
    dir: TempDir,
    hw: Hw,
    now: Cell<Instant>,
}

impl Rig {
    /// Plugged in with the full-power adapter, in Performance, the automation off.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let hw = hw(fake_82rg(&dir.path().join("sys")), dir.path());
        Self {
            dir,
            hw,
            now: Cell::new(Instant::now()),
        }
    }

    fn on(plugged_in: ThermalMode, on_battery: ThermalMode) -> Self {
        let rig = Self::new();
        assert_eq!(rig.set(true, plugged_in, on_battery), Ok(Outcome::Written));
        rig
    }

    /// The service starts again, from what is on disk.
    fn restart(&mut self) {
        self.hw = hw(self.hw.sysfs.clone(), self.dir.path());
    }

    /// SetPowerSourceModes, from the D-Bus arguments on.
    fn set(
        &self,
        enabled: bool,
        plugged_in: ThermalMode,
        on_battery: ThermalMode,
    ) -> Result<Outcome, ControlError> {
        let request = Request::power_source_modes(enabled, plugged_in.code(), on_battery.code())?;
        setter::execute(&self.hw, &request)
    }

    /// SetThermalMode, as `Ctx::change` runs it.
    fn pick(&self, mode: ThermalMode) {
        let request = Request::ThermalMode(mode.code().into());
        setter::execute(&self.hw, &request).unwrap();
        self.hw.power_modes.mode_picked(&self.hw.sysfs);
    }

    /// Fn+Q, GNOME: past the service.
    fn pick_elsewhere(&self, mode: ThermalMode) {
        put(&self.hw.sysfs, paths::PLATFORM_PROFILE, mode.as_profile());
    }

    fn plug(&self, online: &str) {
        put(&self.hw.sysfs, paths::AC_ONLINE, online);
        self.firmware(paths::AC_FULL_POWER, online);
    }

    fn firmware(&self, attr: &str, value: &str) {
        put(
            &self.hw.sysfs,
            &format!("{}/{attr}", paths::LCW_WMI_DIR),
            value,
        );
    }

    fn look(&self) -> Look {
        self.hw.power_modes.look(&self.hw, self.now.get())
    }

    /// An event now, and the looks the loop makes until it is idle.
    fn later(&self) -> Look {
        self.now.set(self.now.get() + ms(600_000));
        let first = self.look();
        let Look::Wait(left) = first else {
            return first;
        };
        self.now.set(self.now.get() + left);
        self.look()
    }

    fn mode(&self) -> Option<ThermalMode> {
        self.hw.sysfs.thermal_mode()
    }

    fn modes(&self) -> PowerSourceModes {
        let mut state = self.hw.sysfs.state();
        self.hw.power_modes.fill_state(&mut state);
        state.power_source_modes.unwrap()
    }

    fn stored(&self, name: &str) -> Option<serde_json::Value> {
        let text = fs::read_to_string(self.dir.path().join("state").join(name)).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }

    fn acted_on(&self) -> serde_json::Value {
        self.stored(POWER_MODES_ON_FILE).unwrap()["acted_on"].clone()
    }
}

const DONE: Look = Look::Acted(true);

#[test]
fn off_by_default_and_then_nothing_happens() {
    let rig = Rig::new();
    assert_eq!(rig.modes(), PowerSourceModes::default());
    assert!(rig.hw.caps.power_source_modes && !rig.hw.power_modes.is_on());
    rig.plug("0");
    assert_eq!(rig.later(), Look::Idle);
    assert_eq!(rig.mode(), Some(Performance));
    assert_eq!(rig.stored(POWER_MODES_FILE), None);
    assert_eq!(rig.stored(POWER_MODES_ON_FILE), None);
}

#[test]
fn turning_it_on_applies_the_mode_once_and_every_change_the_next() {
    let rig = Rig::on(Balanced, Quiet);
    assert_eq!(
        rig.mode(),
        Some(Balanced),
        "at once, for the current source"
    );
    assert_eq!(rig.acted_on(), "plugged-in");
    assert_eq!(rig.later(), Look::Idle);

    rig.plug("0");
    assert_eq!(rig.look(), Look::Wait(DEBOUNCE));
    assert_eq!(rig.mode(), Some(Balanced), "not yet");
    assert_eq!(rig.later(), DONE);
    assert_eq!(
        (rig.mode(), rig.acted_on()),
        (Some(Quiet), "battery".into())
    );
    assert_eq!(rig.later(), Look::Idle);

    rig.plug("1");
    assert_eq!(rig.later(), DONE);
    assert_eq!(
        (rig.mode(), rig.acted_on()),
        (Some(Balanced), "plugged-in".into())
    );

    // The mode is there already: done, without a write.
    rig.pick_elsewhere(Quiet);
    rig.plug("0");
    assert_eq!(rig.later(), Look::Acted(false));
    assert_eq!(rig.acted_on(), "battery");
}

#[test]
fn a_mode_picked_by_hand_stays_until_the_next_change() {
    let rig = Rig::on(Performance, Quiet);
    rig.pick(Balanced);
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Balanced)));
    rig.pick_elsewhere(Quiet);
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Quiet)));
    rig.plug("0");
    assert_eq!((rig.later(), rig.mode()), (Look::Acted(false), Some(Quiet)));
    rig.pick(Performance);
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Performance)));
    rig.plug("1");
    rig.later();
    rig.plug("0");
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Quiet)));
}

#[test]
fn a_mode_picked_in_the_app_while_a_change_is_waited_out_stays() {
    let mut rig = Rig::on(Performance, Quiet);
    rig.plug("0");
    assert_eq!(rig.look(), Look::Wait(DEBOUNCE));
    rig.pick(Balanced);
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Balanced)));
    // Also for the next start of the service.
    assert_eq!(rig.acted_on(), "battery");
    rig.restart();
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Balanced)));
}

#[test]
fn a_start_or_a_resume_acts_only_on_another_source() {
    let mut rig = Rig::on(Performance, Quiet);
    // Shut down, or suspended, plugged in, and back on battery.
    rig.plug("0");
    rig.restart();
    assert!(rig.modes().enabled);
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Quiet)));
    // Started again on the same source: the user's mode stays.
    rig.pick_elsewhere(Balanced);
    rig.restart();
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Balanced)));
    // Charged meanwhile, but on battery again: no change.
    rig.plug("1");
    rig.plug("0");
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Balanced)));
}

#[test]
fn an_unknown_power_source_does_nothing() {
    let rig = Rig::on(Performance, Quiet);
    for unknown in ["", "unknown"] {
        rig.plug(unknown);
        assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Performance)));
        rig.pick(Balanced);
        assert_eq!(rig.acted_on(), "plugged-in");
        rig.pick(Performance);
    }

    // Turned on without knowing: it waits for the first known source, and acts on that.
    let rig = Rig::new();
    rig.plug("unknown");
    assert_eq!(rig.set(true, Balanced, Quiet), Ok(Outcome::Written));
    assert_eq!(rig.mode(), Some(Performance));
    assert_eq!(rig.acted_on(), serde_json::Value::Null);
    assert_eq!(rig.later(), Look::Idle);
    rig.plug("1");
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Balanced)));
}

#[test]
fn any_charger_counts_as_plugged_in() {
    let rig = Rig::on(Performance, Quiet);
    let usb = format!("{}/ucsi-source-psy-1", paths::POWER_SUPPLIES);
    put(&rig.hw.sysfs, &format!("{usb}/type"), "USB");
    put(&rig.hw.sysfs, &format!("{usb}/online"), "1");
    rig.plug("0");
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Performance)));
    put(&rig.hw.sysfs, &format!("{usb}/online"), "0");
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Quiet)));
}

#[test]
fn turning_it_off_keeps_the_modes_and_forgets_the_source() {
    let mut rig = Rig::on(Balanced, Performance);
    assert_eq!(rig.set(false, Balanced, Performance), Ok(Outcome::Written));
    assert_eq!(rig.stored(POWER_MODES_ON_FILE), None, "no start at boot");
    rig.plug("0");
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Balanced)));
    rig.restart();
    let off = PowerSourceModes {
        enabled: false,
        plugged_in: Balanced,
        on_battery: Performance,
    };
    assert_eq!(rig.modes(), off);
    // On again: at once for the source of now.
    assert_eq!(rig.set(true, Balanced, Performance), Ok(Outcome::Written));
    assert_eq!(
        (rig.mode(), rig.acted_on()),
        (Some(Performance), "battery".into())
    );
}

#[test]
fn other_modes_wait_for_the_next_change() {
    let rig = Rig::on(Performance, Quiet);
    assert_eq!(rig.set(true, Balanced, Quiet), Ok(Outcome::Written));
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Performance)));
    assert_eq!(rig.set(true, Balanced, Quiet), Ok(Outcome::Unchanged));
    rig.plug("0");
    rig.later();
    rig.plug("1");
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Balanced)));
}

#[test]
fn the_power_saver_on_a_low_battery_stays() {
    // The charge, GNOME's reaction to the removed charger, and the mode 3 s later.
    for (percent, gnome, expected) in [
        ("20", Some(Quiet), Quiet),
        ("3", Some(Quiet), Quiet),
        ("21", Some(Quiet), Balanced),
        ("15", None, Balanced),
        ("", Some(Quiet), Balanced),
    ] {
        let rig = Rig::on(Performance, Balanced);
        let capacity = format!("{}/capacity", paths::BAT_DIR);
        put(&rig.hw.sysfs, &capacity, percent);
        rig.plug("0");
        assert_eq!(rig.look(), Look::Wait(DEBOUNCE));
        if let Some(mode) = gnome {
            rig.pick_elsewhere(mode);
        }
        assert_eq!(rig.later(), Look::Acted(expected == Balanced), "{percent}");
        assert_eq!(rig.mode(), Some(expected), "{percent}");
        // Done either way, and the charger ends it.
        assert_eq!(rig.acted_on(), "battery");
        assert_eq!(rig.later(), Look::Idle);
        rig.plug("1");
        assert_eq!((rig.later(), rig.mode()), (DONE, Some(Performance)));
        // Turning it on is a request: the mode is applied whatever the charge.
        rig.set(false, Performance, Balanced).unwrap();
        rig.plug("0");
        rig.pick_elsewhere(Quiet);
        rig.set(true, Performance, Balanced).unwrap();
        assert_eq!(rig.mode(), Some(Balanced));
    }
}

#[test]
fn custom_is_entered_with_the_full_power_adapter_only() {
    let rig = Rig::new();
    rig.plug("0");
    assert_eq!(rig.set(true, Custom, Quiet), Ok(Outcome::Written));
    assert_eq!(rig.mode(), Some(Quiet));

    // The full-power adapter: the whole entry.
    rig.plug("1");
    rig.firmware(paths::THERMAL_MODE_SELECTED, "255");
    rig.firmware(paths::THERMAL_MODE_EFFECTIVE, "3");
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Custom)));
    let prepared = fs::read_to_string(rig.hw.sysfs.lcw_path(paths::CUSTOM_PREPARE)).unwrap();
    assert_eq!(prepared, "1", "through the safe entry");
    assert!(
        rig.hw.firmware.poll_interval().is_some(),
        "the watchdog is armed"
    );

    // Unplugged: Custom is left, and not entered again behind the user's back.
    rig.plug("0");
    rig.firmware(paths::THERMAL_MODE_SELECTED, "1");
    rig.firmware(paths::THERMAL_MODE_EFFECTIVE, "1");
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Quiet)));
    let mut state = rig.hw.sysfs.state();
    rig.hw.firmware.fill_state(&rig.hw.caps, &mut state);
    let unplugged = crate::hooks::Change {
        cause: crate::hooks::Cause::Poll,
        before: &state,
        after: &state,
    };
    rig.hw.firmware.on_refresh(&rig.hw, &unplugged);
    assert_eq!(rig.hw.firmware.poll_interval(), None, "no longer selected");

    // A weaker charger: Performance instead.
    put(&rig.hw.sysfs, paths::AC_ONLINE, "1");
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Performance)));
    assert_eq!(rig.acted_on(), "plugged-in");
    assert_eq!(rig.modes().plugged_in, Custom, "the choice stays");
}

#[test]
fn custom_that_fails_or_is_missing_becomes_performance() {
    // The firmware never reports Custom as active: the entry reverts to Balanced by itself.
    let rig = Rig::new();
    rig.plug("0");
    rig.set(true, Custom, Quiet).unwrap();
    rig.plug("1");
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Performance)));

    // The kernel module is gone since: the choice is still there and can be kept or turned off.
    let mut rig = Rig::on(Custom, Quiet);
    rig.plug("0");
    fs::remove_dir_all(rig.hw.sysfs.path(paths::HWMON_ROOT)).unwrap();
    rig.restart();
    assert!(!rig.hw.caps.thermal_modes.contains(&Custom));
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Quiet)));
    rig.plug("1");
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Performance)));
    assert_eq!(rig.set(true, Custom, Balanced), Ok(Outcome::Written));
    assert_eq!(rig.set(false, Custom, Balanced), Ok(Outcome::Written));
    assert_eq!(rig.set(false, Balanced, Balanced), Ok(Outcome::Written));
    // Once given up, it needs the module again.
    let again = rig.set(false, Custom, Balanced);
    assert!(
        matches!(again, Err(ControlError::NotSupported(_))),
        "{again:?}"
    );
}

#[test]
fn what_cannot_be_chosen() {
    let rig = Rig::new();
    let custom = rig.set(true, Performance, Custom);
    assert!(
        matches!(custom, Err(ControlError::InvalidValue(_))),
        "{custom:?}"
    );
    for (plugged_in, on_battery) in [("turbo", "quiet"), ("quiet", "low-power"), ("", "quiet")] {
        let request = Request::power_source_modes(true, plugged_in, on_battery).unwrap();
        let result = setter::execute(&rig.hw, &request);
        assert!(
            matches!(result, Err(ControlError::InvalidValue(_))),
            "{result:?}"
        );
    }
    // Refused before polkit, without repeating it.
    for bad in ["Quiet", "a\nb", &"x".repeat(33)] {
        for (a, b) in [(bad, "quiet"), ("quiet", bad)] {
            let err = Request::power_source_modes(true, a, b).unwrap_err();
            assert!(!err.to_string().contains(bad), "{err}");
        }
    }
    assert_eq!(rig.modes(), PowerSourceModes::default());
    assert_eq!(rig.mode(), Some(Performance));

    // No platform_profile: not offered, and a stored switch does nothing.
    let mut rig = Rig::on(Performance, Quiet);
    fs::remove_file(rig.hw.sysfs.path(paths::PLATFORM_PROFILE_CHOICES)).unwrap();
    fs::remove_dir_all(rig.hw.sysfs.path(paths::PLATFORM_PROFILE_CLASS)).unwrap();
    rig.restart();
    assert!(!rig.hw.caps.power_source_modes);
    let refused = rig.set(true, Performance, Balanced);
    assert!(
        matches!(refused, Err(ControlError::NotSupported(_))),
        "{refused:?}"
    );
    rig.plug("0");
    assert_eq!((rig.later(), rig.mode()), (Look::Idle, Some(Performance)));
    assert_eq!(
        rig.acted_on(),
        "plugged-in",
        "still to be done once it can be"
    );
}

#[test]
fn a_failure_is_not_repeated_and_never_turns_it_on() {
    let rig = Rig::new();
    // The kernel no longer offers the mode found at start-up.
    let no_quiet = || {
        for list in [paths::PLATFORM_PROFILE_CHOICES, GAMEZONE_CHOICES] {
            put(&rig.hw.sysfs, list, "balanced performance");
        }
    };
    no_quiet();
    rig.plug("0");
    let failed = rig.set(true, Balanced, Quiet);
    assert!(matches!(failed, Err(ControlError::Io(_))), "{failed:?}");
    assert!(!rig.hw.power_modes.is_on());
    assert_eq!(rig.stored(POWER_MODES_ON_FILE), None);
    assert_eq!(
        rig.modes().plugged_in,
        Balanced,
        "the lists keep what was picked"
    );

    rig.plug("1");
    rig.set(true, Balanced, Quiet).unwrap();
    rig.plug("0");
    assert_eq!(
        (rig.later(), rig.mode()),
        (Look::Acted(false), Some(Balanced))
    );
    assert_eq!(rig.later(), Look::Idle, "tried once");
    rig.plug("1");
    rig.pick_elsewhere(Performance);
    assert_eq!((rig.later(), rig.mode()), (DONE, Some(Balanced)));
}

#[test]
fn the_files_round_trip_and_broken_ones_are_harmless() {
    let mut rig = Rig::on(Balanced, Performance);
    assert_eq!(
        rig.stored(POWER_MODES_FILE).unwrap(),
        serde_json::json!({"version": 1, "plugged_in": "balanced", "on_battery": "performance"})
    );
    assert_eq!(
        rig.stored(POWER_MODES_ON_FILE).unwrap(),
        serde_json::json!({"version": 1, "acted_on": "plugged-in"})
    );
    let before = rig.modes();
    rig.restart();
    assert_eq!(rig.modes(), before);

    let state = rig.dir.path().join("state");
    let defaults = PowerSourceModes {
        enabled: true,
        ..PowerSourceModes::default()
    };
    for broken in [
        "{",
        r#"{"version":2,"plugged_in":"balanced","on_battery":"balanced"}"#,
        r#"{"version":1,"plugged_in":"turbo","on_battery":"balanced"}"#,
        r#"{"version":1,"plugged_in":"balanced","on_battery":"custom"}"#,
        r#"{"version":1}"#,
    ] {
        fs::write(state.join(POWER_MODES_FILE), broken).unwrap();
        rig.restart();
        assert_eq!(rig.modes(), defaults, "{broken}");
    }
    // Whatever the second file holds it means on; without a known source it acts once.
    for broken in [
        "",
        "{",
        r#"{"version":7,"acted_on":"plugged-in"}"#,
        r#"{"acted_on":"sun"}"#,
    ] {
        fs::write(state.join(POWER_MODES_ON_FILE), broken).unwrap();
        rig.restart();
        assert!(rig.hw.power_modes.is_on(), "{broken:?}");
        rig.pick_elsewhere(Quiet);
        assert_eq!(
            (rig.later(), rig.mode()),
            (DONE, Some(Performance)),
            "{broken:?}"
        );
        assert_eq!(rig.later(), Look::Idle);
    }
}

fn unit_settings(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

#[test]
fn the_units_start_the_service_at_boot_only_while_it_is_on() {
    let starter = unit_settings(include_str!(
        "../../../../data/legion-control-power-modes.service"
    ));
    // Triggering conditions ("|"): either file starts it (the other one is crate::charging's).
    let condition = format!("ConditionPathExists=|{SYSTEM_STATE_DIR}/{POWER_MODES_ON_FILE}");
    let charging = format!("ConditionPathExists=|{SYSTEM_STATE_DIR}/{CHARGING_FILE}");
    let conditions: Vec<&&str> = starter
        .iter()
        .filter(|s| s.starts_with("Condition") || s.starts_with("Assert"))
        .collect();
    assert_eq!(conditions, [&condition.as_str(), &charging.as_str()]);
    for needed in [
        condition.as_str(),
        "Type=oneshot",
        "ExecStart=/usr/bin/systemctl --no-block start legion-controld.service",
        "WantedBy=graphical.target",
    ] {
        assert!(starter.contains(&needed), "{needed}");
    }
    // After power-profiles-daemon, which restores its own profile at its start, and after UPower,
    // which puts GNOME's "Preserve battery health" back at its start (crate::charging).
    let after = starter
        .iter()
        .find_map(|s| s.strip_prefix("After="))
        .unwrap_or_default();
    for unit in ["power-profiles-daemon.service", "upower.service"] {
        assert!(after.split_whitespace().any(|u| u == unit), "After= {unit}");
    }
    // A condition does not keep a unit's dependencies from starting.
    for dependency in ["Wants=", "Requires=", "BindsTo=", "Upholds="] {
        assert!(
            !starter.iter().any(|s| s.starts_with(dependency)),
            "{dependency}"
        );
    }

    let service = unit_settings(include_str!("../../../../data/legion-controld.service"));
    // The kernel's events; and D-Bus activation must never be skipped.
    assert!(service.contains(&"RestrictAddressFamilies=AF_UNIX AF_NETLINK"));
    assert!(
        !service
            .iter()
            .any(|s| s.starts_with("Condition") || s.starts_with("Assert"))
    );
}
