//! Setters, the Custom entry and its revert, the re-apply rules and the watchdog, against the
//! complete fake 82RG tree of `setter::testing`. The fake tree is plain files, so tests play
//! the firmware's part where it matters (e.g. GZ 45 reading 255 once Custom is entered).

use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use legion_control_core::{
    ControlError, CustomLimit, FanCurve, LimitValue, State, ThermalMode, paths,
};
use tempfile::TempDir;

use super::settings::Settings;
use super::{Firmware, Reapply, reapply_decision};
use crate::hooks::{Cause, Change};
use crate::setter::testing::{fake_82rg, fake_laptop, hw, put};
use crate::setter::{Hw, Outcome, written};
use crate::store::{FIRMWARE_FILE, Store};

struct Rig {
    dir: TempDir,
    hw: Hw,
}

impl Rig {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let hw = hw(fake_82rg(&dir.path().join("sys")), dir.path());
        Self { dir, hw }
    }

    fn fw(&self) -> &Firmware {
        &self.hw.firmware
    }

    /// A Firmware loaded again from the same state store (a daemon restart).
    fn reloaded(&self) -> Firmware {
        Firmware::load(Store::new(self.dir.path().join("state")))
    }

    fn get(&self, attr: &str) -> String {
        fs::read_to_string(self.hw.sysfs.lcw_path(attr))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn set(&self, attr: &str, value: &str) {
        put(
            &self.hw.sysfs,
            &format!("{}/{attr}", paths::LCW_WMI_DIR),
            &format!("{value}\n"),
        );
    }

    fn profile(&self) -> String {
        fs::read_to_string(self.hw.sysfs.platform_profile_path())
            .unwrap()
            .trim()
            .to_owned()
    }

    /// Plays the firmware: Custom selected and effective (GZ 45 = 255, GZ 55 = 3).
    fn firmware_in_custom(&self) {
        self.set(paths::THERMAL_MODE_SELECTED, "255");
        self.set(paths::THERMAL_MODE_EFFECTIVE, "3");
    }

    fn cpu_temp(&self, celsius: u32) {
        let hwmon = self.hw.sysfs.find_hwmon().unwrap();
        fs::write(hwmon.join("temp1_input"), format!("{}\n", celsius * 1000)).unwrap();
    }

    fn limit_values(&self) -> Vec<String> {
        CustomLimit::ALL
            .iter()
            .map(|l| self.get(l.attribute()))
            .collect()
    }

    fn stored(&self) -> Settings {
        Settings::load(&Store::new(self.dir.path().join("state")))
    }

    /// One refresh with the given cause and snapshots.
    fn refresh(&self, cause: Cause, before: &State, after: &State) -> bool {
        self.refresh_at(cause, before, after, Instant::now())
    }

    fn refresh_at(&self, cause: Cause, before: &State, after: &State, now: Instant) -> bool {
        let change = Change {
            cause,
            before,
            after,
        };
        self.fw().on_refresh_at(&self.hw, &change, now)
    }

    /// Enters Custom successfully (the firmware switches), so the slots count as initialised.
    fn enter(&self) {
        self.firmware_in_custom();
        assert_eq!(self.fw().enter_custom(&self.hw), Ok(Outcome::Written));
    }
}

const PROFILE_DEFAULTS: [&str; 7] = ["85", "90", "90", "100", "10", "15", "87"];

fn curve(levels: [u8; 10]) -> FanCurve {
    FanCurve { mode: 2, levels }
}

fn active(on: bool) -> State {
    State {
        thermal_mode: Some(if on {
            ThermalMode::Custom
        } else {
            ThermalMode::Performance
        }),
        effective_thermal_mode: Some(if on {
            ThermalMode::Custom
        } else {
            ThermalMode::Performance
        }),
        custom_active: Some(on),
        ac_online: Some(true),
        ac_full_power: Some(true),
        fan_full_speed: Some(false),
        panel_overdrive: Some(true),
        ..State::default()
    }
}

fn on_battery(state: &State) -> State {
    State {
        ac_online: Some(false),
        ac_full_power: Some(false),
        custom_active: Some(false),
        effective_thermal_mode: Some(ThermalMode::Balanced),
        ..state.clone()
    }
}

fn is_not_supported<T: std::fmt::Debug>(result: Result<T, ControlError>) -> bool {
    matches!(result, Err(ControlError::NotSupported(_)))
}

fn is_invalid<T: std::fmt::Debug>(result: Result<T, ControlError>) -> bool {
    matches!(result, Err(ControlError::InvalidValue(_)))
}

#[test]
fn panel_overdrive_is_stored_and_restored_only_after_resume() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    let state = active(false);

    // No choice yet: nothing is ever written, not even after resume.
    rig.set(paths::PANEL_OVERDRIVE, "0");
    assert!(!rig.refresh(
        Cause::Resume,
        &state,
        &State {
            panel_overdrive: Some(false),
            ..state.clone()
        }
    ));
    assert_eq!(rig.get(paths::PANEL_OVERDRIVE), "0");

    assert_eq!(fw.set_panel_overdrive(hw, true), Ok(Outcome::Written));
    assert_eq!(rig.get(paths::PANEL_OVERDRIVE), "1");
    assert_eq!(fw.set_panel_overdrive(hw, true), Ok(Outcome::Unchanged));
    assert_eq!(rig.stored().panel_overdrive, Some(true));

    // The panel lost it: start and polls leave it alone, a resume restores it.
    rig.set(paths::PANEL_OVERDRIVE, "0");
    let lost = State {
        panel_overdrive: Some(false),
        ..state.clone()
    };
    assert!(!rig.refresh(Cause::Start, &state, &lost));
    assert!(!rig.refresh(Cause::Poll, &state, &lost));
    assert_eq!(rig.get(paths::PANEL_OVERDRIVE), "0");
    assert!(rig.refresh(Cause::Resume, &state, &lost));
    assert_eq!(rig.get(paths::PANEL_OVERDRIVE), "1");
    // Already right after resume: nothing to write.
    assert!(!rig.refresh(Cause::Resume, &state, &state));

    // A daemon restart remembers the choice.
    assert_eq!(rig.reloaded().inner().settings.panel_overdrive, Some(true));
}

#[test]
fn features_missing_from_capabilities_are_not_supported() {
    let rig = Rig::new();
    let hw = Hw {
        caps: Arc::new(Default::default()),
        ..rig.hw.clone()
    };
    let fw = rig.fw();
    assert!(is_not_supported(fw.set_panel_overdrive(&hw, true)));
    assert!(is_not_supported(fw.set_fan_full_speed(&hw, true)));
    assert!(is_not_supported(
        fw.set_fan_curve(&hw, curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 9]))
    ));
    assert!(is_not_supported(fw.set_custom_limit(
        &hw,
        CustomLimit::CpuPeak,
        90
    )));
    assert_eq!(rig.get(paths::PANEL_OVERDRIVE), "1");
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "0");
    assert_eq!(rig.stored(), Settings::default());
}

#[test]
fn fan_full_speed_round_trip() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    assert_eq!(fw.set_fan_full_speed(hw, true), Ok(Outcome::Written));
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "1");
    assert_eq!(fw.set_fan_full_speed(hw, false), Ok(Outcome::Written));
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "0");
    assert_eq!(fw.inner().full_speed_choice, Some(false));
    // Memory only: not part of the stored settings.
    assert!(
        !fs::read_to_string(rig.dir.path().join("state").join(FIRMWARE_FILE))
            .unwrap_or_default()
            .contains("full")
    );
}

#[test]
fn fan_curve_validation() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    // The fake tree's minimum curve is 1 2 3 4 5 6 7 8 9 9 (DMFS 9).
    for bad in [
        FanCurve {
            mode: 0,
            levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9],
        },
        FanCurve {
            mode: 4,
            levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9],
        },
        curve([0, 2, 3, 4, 5, 6, 7, 8, 9, 9]),
        curve([1, 2, 3, 3, 5, 6, 7, 8, 9, 9]),
        curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 11]),
        curve([2, 2, 3, 4, 5, 6, 7, 8, 10, 9]),
    ] {
        assert!(is_invalid(fw.set_fan_curve(hw, bad)), "{bad:?}");
    }
    assert_eq!(rig.stored().fan_curve, None);
    assert_eq!(rig.get(paths::FAN_CURVE), "");
}

#[test]
fn fan_curve_is_stored_outside_custom_and_written_inside() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    let first = curve([2, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    assert_eq!(fw.set_fan_curve(hw, first), Ok(Outcome::Written));
    assert_eq!(fw.set_fan_curve(hw, first), Ok(Outcome::Unchanged));
    assert_eq!(rig.get(paths::FAN_CURVE), "", "not written outside Custom");
    assert_eq!(rig.stored().fan_curve, Some(first));
    let mut state = State::default();
    fw.fill_state(&rig.hw.caps, &mut state);
    assert_eq!(state.fan_curve, Some(first));

    rig.firmware_in_custom();
    let second = curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 9]);
    assert_eq!(fw.set_fan_curve(hw, second), Ok(Outcome::Written));
    assert_eq!(rig.get(paths::FAN_CURVE), "2 1 2 3 4 5 6 7 8 9 9");
    assert_eq!(rig.stored().fan_curve, Some(second));
    // Written again on request even when unchanged (the firmware's copy cannot be read).
    assert_eq!(fw.set_fan_curve(hw, second), Ok(Outcome::Written));
}

#[test]
fn a_curve_write_keeps_the_users_full_speed() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    rig.firmware_in_custom();
    fw.set_fan_full_speed(hw, true).unwrap();
    // The kernel switches full speed off before the curve; the fake tree plays that part.
    rig.set(paths::FAN_FULLSPEED, "0");
    fw.set_fan_curve(hw, curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 9]))
        .unwrap();
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "1");
}

#[test]
fn custom_limit_validation_and_storage() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    // gpu-ctgp is 0..10 in steps of 5; cpu-long-term 15..90 in steps of 1.
    for (limit, value) in [
        (CustomLimit::GpuCtgp, 7),
        (CustomLimit::GpuCtgp, 15),
        (CustomLimit::CpuLongTerm, 14),
        (CustomLimit::CpuLongTerm, 91),
    ] {
        assert!(
            is_invalid(fw.set_custom_limit(hw, limit, value)),
            "{limit:?} {value}"
        );
    }
    assert_eq!(rig.stored().custom_limits, []);

    assert_eq!(
        fw.set_custom_limit(hw, CustomLimit::GpuCtgp, 5),
        Ok(Outcome::Written)
    );
    assert_eq!(
        fw.set_custom_limit(hw, CustomLimit::GpuCtgp, 5),
        Ok(Outcome::Unchanged)
    );
    assert_eq!(rig.get(paths::GPU_CTGP), "10", "not written outside Custom");
    let mut state = State {
        custom_active: Some(false),
        ..State::default()
    };
    fw.fill_state(&rig.hw.caps, &mut state);
    let ctgp = LimitValue {
        limit: CustomLimit::GpuCtgp,
        value: 5,
    };
    assert_eq!(state.custom_limits, [ctgp]);
    // Inside Custom the snapshot keeps the firmware's values.
    let firmware_values = vec![LimitValue {
        limit: CustomLimit::GpuCtgp,
        value: 10,
    }];
    let mut state = State {
        custom_active: Some(true),
        custom_limits: firmware_values.clone(),
        ..State::default()
    };
    fw.fill_state(&rig.hw.caps, &mut state);
    assert_eq!(state.custom_limits, firmware_values);

    rig.firmware_in_custom();
    assert_eq!(
        fw.set_custom_limit(hw, CustomLimit::CpuLongTerm, 70),
        Ok(Outcome::Written)
    );
    assert_eq!(rig.get(paths::PPT_PL1_SPL), "70");
    assert_eq!(rig.stored().limit(CustomLimit::CpuLongTerm), Some(70));
}

#[test]
fn entering_custom_runs_the_whole_sequence() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    fw.set_custom_limit(hw, CustomLimit::CpuLongTerm, 70)
        .unwrap();
    fw.set_custom_limit(hw, CustomLimit::GpuTempLimit, 80)
        .unwrap();
    let stored_curve = curve([2, 3, 3, 4, 5, 6, 7, 8, 9, 10]);
    fw.set_fan_curve(hw, stored_curve).unwrap();
    put(&hw.sysfs, paths::PLATFORM_PROFILE, "low-power\n");

    rig.enter();
    assert_eq!(rig.get(paths::CUSTOM_PREPARE), "1");
    assert_eq!(rig.profile(), "custom");
    // Stored values where the user chose one, the profile's Custom defaults elsewhere.
    assert_eq!(
        rig.limit_values(),
        ["70", "90", "90", "100", "10", "15", "80"]
    );
    assert_eq!(rig.get(paths::FAN_CURVE), "2 2 3 3 4 5 6 7 8 9 10");
    assert!(rig.stored().custom_selected);
    assert!(!fw.inner().slots_unknown);
    assert_eq!(fw.poll_interval(), Some(Duration::from_secs(1)));

    // A stock mode afterwards: no longer selected.
    fw.after_thermal_mode(hw, ThermalMode::Balanced);
    assert!(!rig.stored().custom_selected);
}

#[test]
fn custom_needs_the_full_power_adapter() {
    let rig = Rig::new();
    rig.set(paths::AC_FULL_POWER, "0");
    rig.firmware_in_custom();
    assert!(is_not_supported(rig.fw().enter_custom(&rig.hw)));
    assert_eq!(rig.get(paths::CUSTOM_PREPARE), "", "nothing written");
    assert_eq!(rig.profile(), "performance");
    assert!(!rig.stored().custom_selected);
}

#[test]
fn a_firmware_that_does_not_switch_is_reverted_to_balanced() {
    let rig = Rig::new();
    // GZ 45 keeps reading 3: the firmware did not enter Custom.
    let err = rig.fw().enter_custom(&rig.hw).unwrap_err();
    let ControlError::Io(message) = &err else {
        panic!("{err:?}")
    };
    assert!(message.contains("reverted to Balanced"), "{message}");
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);
    assert_eq!(rig.get(paths::PPT_PL1_SPL), "50", "no limit written");
}

#[test]
fn a_failed_limit_write_reverts_to_balanced() {
    let rig = Rig::new();
    rig.fw()
        .set_custom_limit(&rig.hw, CustomLimit::GpuCtgp, 5)
        .unwrap();
    rig.firmware_in_custom();
    fs::remove_file(rig.hw.sysfs.lcw_path(paths::CPU_TEMP)).unwrap();
    let err = rig.fw().enter_custom(&rig.hw).unwrap_err();
    assert!(matches!(err, ControlError::Io(_)), "{err:?}");
    assert_eq!(rig.profile(), "balanced");
    // The limits before the failing one were written, the ones after it were not.
    assert_eq!(rig.get(paths::PPT_PL3_FPPT), "90");
    assert_eq!(rig.get(paths::GPU_CTGP), "10");
    assert!(!rig.stored().custom_selected);
    assert_eq!(rig.fw().poll_interval(), None);
}

#[test]
fn an_out_of_range_stored_limit_falls_back_to_the_default() {
    let rig = Rig::new();
    let store = Store::new(rig.dir.path().join("state"));
    let mut settings = Settings::default();
    settings.set_limit(CustomLimit::GpuCtgp, 7);
    settings.save(&store);
    let fw = rig.reloaded();
    rig.set(paths::GPU_CTGP, "0");
    rig.firmware_in_custom();
    assert_eq!(fw.enter_custom(&rig.hw), Ok(Outcome::Written));
    assert_eq!(rig.get(paths::GPU_CTGP), "10");
}

#[test]
fn reapply_rules() {
    use Reapply::*;
    let on = active(true);
    let off = active(false);
    let battery = on_battery(&on);
    let decide = |cause, before: &State, after: &State, selected: Option<bool>| {
        let change = Change {
            cause,
            before,
            after,
        };
        reapply_decision(&change, || selected)
    };
    let fnq = State {
        thermal_mode: Some(ThermalMode::Balanced),
        effective_thermal_mode: Some(ThermalMode::Balanced),
        custom_active: Some(false),
        ..on.clone()
    };

    // Start: still in Custom, armed on battery, armed on full AC, or left.
    assert_eq!(decide(Cause::Start, &on, &on, Some(true)), Rewrite);
    assert_eq!(
        decide(Cause::Start, &battery, &battery, Some(true)),
        Nothing
    );
    assert_eq!(decide(Cause::Start, &off, &off, Some(true)), Enter);
    assert_eq!(decide(Cause::Start, &off, &off, Some(false)), Forget);
    assert_eq!(decide(Cause::Start, &off, &off, None), Forget);
    // Polls: nothing moved; a mode event inside Custom; Fn+Q out of it.
    assert_eq!(decide(Cause::Poll, &on, &on, Some(true)), Nothing);
    let e7 = State {
        effective_thermal_mode: Some(ThermalMode::Performance),
        ..on.clone()
    };
    assert_eq!(decide(Cause::Poll, &e7, &on, Some(true)), Rewrite);
    assert_eq!(decide(Cause::Poll, &on, &fnq, Some(false)), Forget);
    // AC: unplugged (armed: nothing), back with Custom active, back without it.
    assert_eq!(decide(Cause::Poll, &on, &battery, Some(true)), Nothing);
    assert_eq!(decide(Cause::Poll, &battery, &on, Some(true)), Rewrite);
    let back = State {
        custom_active: Some(false),
        effective_thermal_mode: Some(ThermalMode::Balanced),
        ..on.clone()
    };
    assert_eq!(decide(Cause::Poll, &battery, &back, Some(true)), Enter);
    // A limited adapter: nothing.
    let weak = State {
        ac_online: Some(true),
        ..battery.clone()
    };
    assert_eq!(decide(Cause::Poll, &battery, &weak, Some(true)), Nothing);
    // Resume.
    assert_eq!(decide(Cause::Resume, &on, &on, Some(true)), Rewrite);
    assert_eq!(decide(Cause::Resume, &on, &off, Some(true)), Enter);
    assert_eq!(decide(Cause::Resume, &on, &battery, Some(true)), Nothing);
    // The daemon's own writes never trigger a re-apply.
    assert_eq!(decide(Cause::OwnWrite, &off, &on, Some(true)), Nothing);
}

#[test]
fn a_thermal_mode_event_rewrites_limits_and_curve() {
    let rig = Rig::new();
    rig.fw()
        .set_fan_curve(&rig.hw, curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]))
        .unwrap();
    rig.enter();
    // The firmware's mode table overwrote the slots.
    for limit in CustomLimit::ALL {
        rig.set(limit.attribute(), "0");
    }
    rig.set(paths::FAN_CURVE, "");
    rig.set(paths::CUSTOM_PREPARE, "");
    let on = active(true);
    let e7 = State {
        effective_thermal_mode: Some(ThermalMode::Performance),
        ..on.clone()
    };
    assert!(rig.refresh(Cause::Poll, &e7, &on));
    assert_eq!(rig.limit_values(), PROFILE_DEFAULTS);
    assert_eq!(rig.get(paths::FAN_CURVE), "2 1 2 3 4 5 6 7 8 9 10");
    assert_eq!(
        rig.get(paths::CUSTOM_PREPARE),
        "",
        "a rewrite, not a new entry"
    );

    // Our own writes and quiet polls do nothing.
    rig.set(paths::PPT_PL1_SPL, "0");
    assert!(!rig.refresh(Cause::OwnWrite, &e7, &on));
    assert!(!rig.refresh(Cause::Poll, &on, &on));
    assert_eq!(rig.get(paths::PPT_PL1_SPL), "0");
}

#[test]
fn fn_q_out_of_custom_forgets_it() {
    let rig = Rig::new();
    rig.enter();
    rig.set(paths::THERMAL_MODE_SELECTED, "2");
    rig.set(paths::THERMAL_MODE_EFFECTIVE, "2");
    let on = active(true);
    let fnq = State {
        thermal_mode: Some(ThermalMode::Balanced),
        effective_thermal_mode: Some(ThermalMode::Balanced),
        custom_active: Some(false),
        ..on.clone()
    };
    assert!(!rig.refresh(Cause::Poll, &on, &fnq));
    assert!(!rig.stored().custom_selected);
    assert_eq!(rig.fw().poll_interval(), None);
}

#[test]
fn back_on_the_adapter_enters_custom_again() {
    let rig = Rig::new();
    rig.enter();
    let on = active(true);
    let battery = on_battery(&on);
    // Unplugged: the firmware arms Custom; nothing to write.
    rig.set(paths::THERMAL_MODE_EFFECTIVE, "2");
    rig.set(paths::AC_FULL_POWER, "0");
    rig.set(paths::CUSTOM_PREPARE, "");
    assert!(!rig.refresh(Cause::Poll, &on, &battery));
    assert!(rig.stored().custom_selected);
    // Plugged in, but the firmware did not activate Custom by itself: the whole entry runs.
    rig.set(paths::AC_FULL_POWER, "1");
    rig.firmware_in_custom();
    put(&rig.hw.sysfs, paths::PLATFORM_PROFILE, "balanced\n");
    let back = State {
        custom_active: Some(false),
        effective_thermal_mode: Some(ThermalMode::Balanced),
        ..on.clone()
    };
    assert!(rig.refresh(Cause::Poll, &battery, &back));
    assert_eq!(rig.get(paths::CUSTOM_PREPARE), "1");
    assert_eq!(rig.profile(), "custom");
    assert!(rig.stored().custom_selected);
}

#[test]
fn start_and_resume_run_the_whole_entry() {
    let rig = Rig::new();
    rig.enter();
    // A daemon restart (or a reboot) with the firmware still in Custom: the slots may be
    // empty, so custom_prepare runs again before the limits.
    let fw = rig.reloaded();
    rig.set(paths::CUSTOM_PREPARE, "");
    for limit in CustomLimit::ALL {
        rig.set(limit.attribute(), "0");
    }
    let on = active(true);
    let change = Change {
        cause: Cause::Start,
        before: &on,
        after: &on,
    };
    assert!(fw.on_refresh(&rig.hw, &change));
    assert_eq!(rig.get(paths::CUSTOM_PREPARE), "1");
    assert_eq!(rig.limit_values(), PROFILE_DEFAULTS);

    // Resume: the same, through the full entry again.
    rig.set(paths::CUSTOM_PREPARE, "");
    rig.set(paths::GPU_TEMP_LIMIT, "0");
    let change = Change {
        cause: Cause::Resume,
        before: &on,
        after: &on,
    };
    assert!(fw.on_refresh(&rig.hw, &change));
    assert_eq!(rig.get(paths::CUSTOM_PREPARE), "1");
    assert_eq!(rig.get(paths::GPU_TEMP_LIMIT), "87");
}

#[test]
fn start_outside_custom_forgets_the_selection() {
    let rig = Rig::new();
    rig.enter();
    rig.set(paths::THERMAL_MODE_SELECTED, "3");
    let fw = rig.reloaded();
    assert_eq!(fw.poll_interval(), Some(Duration::from_secs(1)));
    let off = active(false);
    let change = Change {
        cause: Cause::Start,
        before: &off,
        after: &off,
    };
    rig.set(paths::CUSTOM_PREPARE, "");
    assert!(!fw.on_refresh(&rig.hw, &change));
    assert_eq!(rig.get(paths::CUSTOM_PREPARE), "", "nothing written");
    assert!(!rig.stored().custom_selected);
    assert_eq!(fw.poll_interval(), None);
}

#[test]
fn a_failed_reentry_reverts_to_balanced() {
    let rig = Rig::new();
    rig.enter();
    let fw = rig.reloaded();
    // The slot initialisation fails (an I/O error, not the adapter).
    fs::remove_file(rig.hw.sysfs.lcw_path(paths::CUSTOM_PREPARE)).unwrap();
    let on = active(true);
    let change = Change {
        cause: Cause::Start,
        before: &on,
        after: &on,
    };
    assert!(fw.on_refresh(&rig.hw, &change));
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);
}

#[test]
fn watchdog_trips_after_five_seconds_and_restores_the_users_choice() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    fw.set_fan_curve(hw, curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]))
        .unwrap();
    rig.enter();
    let on = active(true);
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);

    rig.cpu_temp(96);
    for s in 0..5 {
        assert!(!rig.refresh_at(Cause::Poll, &on, &on, at(s)));
    }
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "0");
    assert!(rig.refresh_at(Cause::Poll, &on, &on, at(5)));
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "1");
    let mut state = State::default();
    fw.fill_state(&rig.hw.caps, &mut state);
    let warning = state.thermal_warning.expect("warning raised");
    assert_eq!((warning.sensor.as_str(), warning.celsius), ("cpu", 96.0));

    // Held: the user cannot switch it off, nor change the curve.
    assert!(is_not_supported(fw.set_fan_full_speed(hw, false)));
    assert!(is_not_supported(
        fw.set_fan_curve(hw, curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 9]))
    ));
    assert_eq!(fw.set_fan_full_speed(hw, true), Ok(Outcome::Unchanged));
    // Something switched it off: on again at the next sample.
    rig.set(paths::FAN_FULLSPEED, "0");
    let off_again = State {
        fan_full_speed: Some(false),
        ..on.clone()
    };
    assert!(rig.refresh_at(Cause::Poll, &on, &off_again, at(6)));
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "1");
    // A re-apply while tripped leaves the curve alone (the module switches full speed off
    // before a curve), and the limits are still written.
    rig.set(paths::FAN_CURVE, "");
    rig.set(paths::PPT_PL1_SPL, "50");
    let e7 = State {
        effective_thermal_mode: Some(ThermalMode::Performance),
        ..on.clone()
    };
    let hot_on = State {
        fan_full_speed: Some(true),
        ..on.clone()
    };
    rig.refresh_at(Cause::Poll, &e7, &hot_on, at(7));
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "1");
    assert_eq!(
        rig.get(paths::FAN_CURVE),
        "",
        "no curve write while tripped"
    );
    assert_eq!(rig.get(paths::PPT_PL1_SPL), "85", "limits re-applied");

    // Cooler but not below 85 °C: still held. Below: released to the user's choice (on).
    rig.cpu_temp(86);
    rig.refresh_at(Cause::Poll, &on, &hot_on, at(8));
    assert!(fw.inner().watchdog.is_tripped());
    rig.cpu_temp(80);
    rig.refresh_at(Cause::Poll, &on, &hot_on, at(9));
    assert!(!fw.inner().watchdog.is_tripped());
    assert_eq!(
        rig.get(paths::FAN_FULLSPEED),
        "1",
        "the user asked for full speed"
    );
    let mut state = State::default();
    fw.fill_state(&rig.hw.caps, &mut state);
    assert_eq!(state.thermal_warning, None);
}

#[test]
fn watchdog_release_restores_the_state_before_the_trip() {
    let rig = Rig::new();
    rig.enter();
    let on = active(true);
    let t0 = Instant::now();
    rig.cpu_temp(97);
    for s in 0..=5 {
        rig.refresh_at(Cause::Poll, &on, &on, t0 + Duration::from_secs(s));
    }
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "1");
    let held = State {
        fan_full_speed: Some(true),
        ..on.clone()
    };
    rig.cpu_temp(70);
    assert!(rig.refresh_at(Cause::Poll, &held, &held, t0 + Duration::from_secs(6)));
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "0");
}

#[test]
fn watchdog_trips_on_a_missing_cpu_reading_and_only_while_armed() {
    let rig = Rig::new();
    let hwmon = rig.hw.sysfs.find_hwmon().unwrap();
    fs::remove_file(hwmon.join("temp1_input")).unwrap();
    let off = active(false);
    let t0 = Instant::now();
    // Not armed: never trips, whatever the readings.
    for s in 0..10 {
        assert!(!rig.refresh_at(Cause::Poll, &off, &off, t0 + Duration::from_secs(s)));
    }
    assert_eq!(rig.fw().poll_interval(), None);
    // Another tool entered Custom: armed.
    let on = active(true);
    for s in 10..15 {
        rig.refresh_at(Cause::Poll, &on, &on, t0 + Duration::from_secs(s));
    }
    assert_eq!(rig.fw().poll_interval(), Some(Duration::from_secs(1)));
    assert!(rig.refresh_at(Cause::Poll, &on, &on, t0 + Duration::from_secs(15)));
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "1");
    let mut state = State::default();
    rig.fw().fill_state(&rig.hw.caps, &mut state);
    assert_eq!(state.thermal_warning.unwrap().sensor, "unknown");
}

#[test]
fn settings_survive_a_restart() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    fw.set_panel_overdrive(hw, false).unwrap();
    fw.set_custom_limit(hw, CustomLimit::CpuPeak, 80).unwrap();
    fw.set_fan_curve(hw, curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 9]))
        .unwrap();
    rig.enter();
    let reloaded = rig.reloaded();
    assert_eq!(reloaded.inner().settings, fw.inner().settings);
    assert!(reloaded.inner().settings.custom_selected);
    assert!(reloaded.inner().slots_unknown);
}

#[test]
fn limits_are_written_even_when_the_getter_already_reports_them() {
    // After a mode switch the SMU runs a stock row while the getters still report the slots,
    // so an equal reading must not skip the write. A read-only attribute makes the attempt
    // visible: the entry fails (and reverts) instead of skipping.
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new();
    rig.set(paths::PPT_PL1_SPL, "85");
    let path = rig.hw.sysfs.lcw_path(paths::PPT_PL1_SPL);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    rig.firmware_in_custom();
    let err = rig.fw().enter_custom(&rig.hw).unwrap_err();
    assert!(matches!(err, ControlError::Io(_)), "{err:?}");
    assert_eq!(rig.profile(), "balanced");
}

#[test]
fn leaving_custom_disarms_the_watchdog_even_after_a_curve() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    rig.enter();
    fw.set_fan_curve(hw, curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]))
        .unwrap();
    fw.after_thermal_mode(hw, ThermalMode::Balanced);
    assert!(!rig.stored().custom_selected);
    // The EC returns to its own curve within ~20 s of a stock mode (measured on the 82RG):
    // nothing left to watch, and a hot stock mode is the firmware's business.
    assert_eq!(fw.poll_interval(), None);
    let off = active(false);
    let t0 = Instant::now();
    rig.cpu_temp(97);
    for s in 0..8 {
        assert!(!rig.refresh_at(Cause::Poll, &off, &off, t0 + Duration::from_secs(s)));
    }
    assert_ne!(rig.get(paths::FAN_FULLSPEED), "1");
}

#[test]
fn entering_custom_without_a_curve_sends_and_stores_the_balanced_preset() {
    let rig = Rig::new();
    let hw = &rig.hw;
    assert_eq!(rig.stored().fan_curve, None);
    rig.enter();
    let limits = hw.caps.fan_curve.expect("the rig has a fan curve");
    let balanced = limits.default_curve();
    // Never the EC's own Custom table (fans stopped at idle, ~3800 rpm at 100 °C on 82RG).
    assert_eq!(
        rig.get(paths::FAN_CURVE),
        legion_control_core::read::format_fan_curve(&balanced)
    );
    assert_eq!(rig.stored().fan_curve, Some(balanced));
    // 82RG minimums 1..9 9 plus one level, kept below the top level (the app's Balanced).
    assert_eq!(balanced.levels, [2, 3, 4, 5, 6, 7, 8, 9, 9, 9]);
}

#[test]
fn a_curve_deferred_while_tripped_is_sent_on_release() {
    let rig = Rig::new();
    let on = active(true);
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    rig.enter();
    rig.cpu_temp(97);
    for s in 0..=5 {
        rig.refresh_at(Cause::Poll, &on, &on, at(s));
    }
    assert!(rig.fw().inner().watchdog.is_tripped());
    // Custom entered again while hot (another switch, an AC change): no curve while tripped.
    rig.set(paths::FAN_CURVE, "");
    assert_eq!(rig.fw().enter_custom(&rig.hw), Ok(Outcome::Written));
    assert_eq!(rig.get(paths::FAN_CURVE), "", "deferred while tripped");
    let held = State {
        fan_full_speed: Some(true),
        ..on.clone()
    };
    rig.cpu_temp(70);
    assert!(rig.refresh_at(Cause::Poll, &held, &held, at(6)));
    let balanced = rig.hw.caps.fan_curve.unwrap().default_curve();
    assert_eq!(
        rig.get(paths::FAN_CURVE),
        legion_control_core::read::format_fan_curve(&balanced),
        "sent on release, never the EC's own Custom table"
    );
    assert_eq!(
        rig.get(paths::FAN_FULLSPEED),
        "0",
        "back to the state before the trip"
    );
}

#[test]
fn a_stored_curve_the_firmware_no_longer_accepts_is_replaced_by_the_preset() {
    let rig = Rig::new();
    // Stored by an earlier run under other limits (e.g. before a BIOS update): level 0 at
    // point 1 is below every minimum.
    let mut settings = rig.stored();
    settings.fan_curve = Some(curve([0, 2, 3, 4, 5, 6, 7, 8, 9, 9]));
    settings.save(&Store::new(rig.dir.path().join("state")));
    let rig_fw = rig.reloaded();
    rig.firmware_in_custom();
    assert_eq!(rig_fw.enter_custom(&rig.hw), Ok(Outcome::Written));
    let balanced = rig.hw.caps.fan_curve.unwrap().default_curve();
    assert_eq!(
        rig.get(paths::FAN_CURVE),
        legion_control_core::read::format_fan_curve(&balanced)
    );
    assert_eq!(rig.stored().fan_curve, Some(balanced));
}

#[test]
fn entering_custom_keeps_a_chosen_curve() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    let chosen = curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 9]);
    fw.set_fan_curve(hw, chosen).unwrap();
    rig.enter();
    assert_eq!(
        rig.get(paths::FAN_CURVE),
        legion_control_core::read::format_fan_curve(&chosen)
    );
    assert_eq!(rig.stored().fan_curve, Some(chosen));
}

#[test]
fn a_failed_curve_write_still_restores_full_speed() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    rig.enter();
    assert_eq!(fw.set_fan_full_speed(hw, true), Ok(Outcome::Written));
    // The module switched full speed off, then the table write failed.
    rig.set(paths::FAN_FULLSPEED, "0");
    let path = hw.sysfs.lcw_path(paths::FAN_CURVE);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    assert!(
        fw.set_fan_curve(hw, curve([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]))
            .is_err()
    );
    assert_eq!(rig.get(paths::FAN_FULLSPEED), "1");
}

/// A Custom choice stored where Custom is no longer offered (a BIOS update, another graphics card,
/// the GPU gone, the LenovoLegionLinux module): forgotten at start, and Balanced only while the
/// firmware still runs Custom.
#[test]
fn a_stored_custom_choice_is_forgotten_where_custom_is_not_offered() {
    for model in [
        "82rg-other-bios",
        "82rg-rtx3060",
        "82rg-gpu-missing",
        "82rg+lll",
    ] {
        for still_custom in [true, false] {
            let case = format!("{model} still in Custom: {still_custom}");
            let dir = TempDir::new().unwrap();
            Settings {
                custom_selected: true,
                ..Settings::default()
            }
            .save(&Store::new(dir.path().join("state")));
            let sys = dir.path().join("sys");
            let sysfs = match model.strip_suffix("+lll") {
                Some(model) => {
                    let sysfs = fake_laptop(model, &sys);
                    put(&sysfs, "/sys/module/legion_laptop/refcnt", "0\n");
                    sysfs
                }
                None => fake_laptop(model, &sys),
            };
            let rig = Rig {
                hw: hw(sysfs, dir.path()),
                dir,
            };
            assert!(
                !rig.hw.caps.thermal_modes.contains(&ThermalMode::Custom),
                "{case}"
            );
            let profiles = rig.hw.sysfs.profiles();
            if still_custom {
                rig.firmware_in_custom();
                fs::write(profiles.read_path(), "custom\n").unwrap();
            }
            let state = rig.hw.sysfs.state();
            written::take();
            let wrote = rig.refresh(Cause::Start, &state, &state);
            assert!(!rig.stored().custom_selected, "{case}");
            let writes = written::take();
            if still_custom {
                assert!(wrote, "{case}");
                assert_eq!(
                    writes,
                    [(rig.hw.sysfs.platform_profile_path(), "balanced".to_owned())],
                    "{case}"
                );
                assert_eq!(rig.profile(), "balanced", "{case}");
            } else {
                assert!(!wrote, "{case}");
                assert_eq!(writes, [], "{case}");
                assert_eq!(rig.profile(), "performance", "{case}");
            }
            // The entry refuses too, also when called past the setter (a re-entry).
            rig.firmware_in_custom();
            let refused = rig.fw().enter_custom(&rig.hw);
            assert!(
                matches!(refused, Err(ControlError::NotSupported(_))),
                "{case}: {refused:?}"
            );
            assert_eq!(written::take(), [], "{case}");
        }
    }
}

/// The support list changes after the start-up capabilities were made: the LenovoLegionLinux
/// module is loaded, or the NVIDIA GPU leaves the PCI bus. Custom, its limits and the curve are
/// refused from then on, and a selected Custom is left for Balanced at the next read.
#[test]
fn custom_is_refused_once_the_support_list_changes_after_the_start() {
    for change in ["lll loaded", "gpu gone"] {
        let rig = Rig::new();
        assert!(rig.hw.caps.thermal_modes.contains(&ThermalMode::Custom));
        rig.enter();
        assert!(rig.stored().custom_selected, "{change}");
        match change {
            "lll loaded" => put(&rig.hw.sysfs, "/sys/module/legion_laptop/refcnt", "0\n"),
            _ => fs::remove_dir_all(rig.hw.sysfs.path(paths::DGPU_PCI)).unwrap(),
        }
        written::take();
        let refused = |result: Result<Outcome, ControlError>| {
            assert!(
                matches!(result, Err(ControlError::NotSupported(_))),
                "{change}: {result:?}"
            );
        };
        refused(rig.fw().enter_custom(&rig.hw));
        refused(
            rig.fw()
                .set_fan_curve(&rig.hw, curve([2, 3, 4, 5, 6, 7, 8, 9, 9, 9])),
        );
        refused(
            rig.fw()
                .set_custom_limit(&rig.hw, CustomLimit::CpuLongTerm, 60),
        );
        assert_eq!(written::take(), [], "{change}");

        // The next read forgets the choice and leaves Custom, which the firmware still runs.
        fs::write(rig.hw.sysfs.profiles().read_path(), "custom\n").unwrap();
        let state = rig.hw.sysfs.state();
        assert!(rig.refresh(Cause::Poll, &state, &state), "{change}");
        assert!(!rig.stored().custom_selected, "{change}");
        assert_eq!(
            written::take(),
            [(rig.hw.sysfs.platform_profile_path(), "balanced".to_owned())],
            "{change}"
        );
    }
}
