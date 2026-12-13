//! Custom mode through lenovo-wmi-other ([`super::mainline`]) on the fake laptop
//! `mainline-tested`: the entry, the limits, the re-apply rules on battery and after Fn+Q, and the
//! watchdog that leaves Custom. The fake tree is plain files, so tests play the firmware's part
//! (Fn+Q, the charger, the CPU's temperature) by writing them.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use legion_control_core::{
    ControlError, CustomLimit, LimitValue, State, ThermalMode, WatchdogAction, paths,
};
use tempfile::TempDir;

use super::Firmware;
use super::mainline::{MainlineAction, mainline_decision};
use super::settings::Settings;
use crate::hooks::{Cause, Change};
use crate::setter::testing::{fake_laptop, hw, put};
use crate::setter::{Hw, Outcome, written};
use crate::store::Store;

/// The CPU sensor of `mainline-tested` (coretemp, "Package id 0").
const CPU_INPUT: &str = "/sys/class/hwmon/hwmon6/temp1_input";
const CPU_LIMITS: [CustomLimit; 4] = [
    CustomLimit::CpuLongTerm,
    CustomLimit::CpuShortTerm,
    CustomLimit::CpuPeak,
    CustomLimit::CpuTempLimit,
];
/// The firmware's defaults of `mainline-tested`, in that order.
const DEFAULTS: [u32; 4] = [70, 85, 102, 100];

struct Rig {
    dir: TempDir,
    hw: Hw,
}

impl Rig {
    fn new() -> Self {
        Self::of("mainline-tested")
    }

    fn of(model: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let hw = hw(fake_laptop(model, &dir.path().join("sys")), dir.path());
        assert!(hw.caps.mainline_custom, "{model}");
        written::take();
        Self { dir, hw }
    }

    fn fw(&self) -> &Firmware {
        &self.hw.firmware
    }

    /// The service started again: the firmware module loaded from the same state store.
    fn restarted(&self) -> Hw {
        Hw {
            firmware: Arc::new(Firmware::load(Store::new(self.dir.path().join("state")))),
            ..self.hw.clone()
        }
    }

    fn put(&self, absolute: &str, contents: &str) {
        put(&self.hw.sysfs, absolute, contents);
    }

    /// A file of the setting of `limit`, as an absolute path of the tree.
    fn attribute(limit: CustomLimit, file: &str) -> String {
        format!(
            "{}/lenovo-wmi-other-0/{}/{}/{file}",
            paths::FIRMWARE_ATTRIBUTES_CLASS,
            paths::FW_ATTRIBUTES,
            limit.mainline_attribute().unwrap()
        )
    }

    fn path(&self, absolute: &str) -> PathBuf {
        self.hw.sysfs.path(absolute)
    }

    fn limit(&self, limit: CustomLimit) -> String {
        fs::read_to_string(self.path(&Self::attribute(limit, paths::FW_CURRENT_VALUE)))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn profile(&self) -> String {
        fs::read_to_string(self.hw.sysfs.profiles().read_path())
            .unwrap()
            .trim()
            .to_owned()
    }

    /// Plays Fn+Q or another tool: the firmware runs this mode.
    fn runs(&self, name: &str) {
        fs::write(self.hw.sysfs.profiles().read_path(), format!("{name}\n")).unwrap();
    }

    fn plugged(&self, on: bool) {
        self.put(paths::AC_ONLINE, if on { "1\n" } else { "0\n" });
    }

    fn cpu(&self, celsius: u32) {
        self.put(CPU_INPUT, &format!("{}\n", celsius * 1000));
    }

    fn stored(&self) -> Settings {
        Settings::load(&Store::new(self.dir.path().join("state")))
    }

    /// The writes since the last call, as (absolute path of the tree, value).
    fn writes(&self) -> Vec<(String, String)> {
        written::take()
            .into_iter()
            .map(|(path, value)| {
                let inside = path.strip_prefix(self.hw.sysfs.root()).unwrap();
                (format!("/{}", inside.display()), value)
            })
            .collect()
    }

    fn enter(&self) {
        assert_eq!(self.fw().enter_custom(&self.hw), Ok(Outcome::Written));
        written::take();
    }

    fn refresh_at(
        &self,
        hw: &Hw,
        cause: Cause,
        before: &State,
        after: &State,
        now: Instant,
    ) -> bool {
        let change = Change {
            cause,
            before,
            after,
        };
        hw.firmware.on_refresh_at(hw, &change, now)
    }

    fn refresh(&self, cause: Cause, before: &State, after: &State) -> bool {
        self.refresh_at(&self.hw, cause, before, after, Instant::now())
    }

    fn state_of(&self, mode: ThermalMode) -> State {
        let mut state = state(mode, true);
        self.fw().fill_state(&self.hw.caps, &mut state);
        state
    }
}

/// A snapshot as the service reads it on a listed laptop: GameZone's mode and the adapter.
fn state(mode: ThermalMode, plugged: bool) -> State {
    State {
        thermal_mode: Some(mode),
        ac_online: Some(plugged),
        ..State::default()
    }
}

fn values(values: [u32; 4]) -> Vec<LimitValue> {
    CPU_LIMITS
        .into_iter()
        .zip(values)
        .map(|(limit, value)| LimitValue { limit, value })
        .collect()
}

fn limit_writes(values: &[u32]) -> Vec<(String, String)> {
    CPU_LIMITS
        .into_iter()
        .zip(values)
        .map(|(limit, value)| {
            (
                Rig::attribute(limit, paths::FW_CURRENT_VALUE),
                value.to_string(),
            )
        })
        .collect()
}

fn balanced() -> (String, String) {
    (paths::PLATFORM_PROFILE.to_owned(), "balanced".to_owned())
}

fn at(start: Instant, seconds: u64) -> Instant {
    start + Duration::from_secs(seconds)
}

#[test]
fn custom_is_entered_with_the_firmware_defaults() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    assert_eq!(rig.profile(), "low-power");
    assert_eq!(fw.enter_custom(hw), Ok(Outcome::Written));
    // Performance through Balanced, `custom` to GameZone's own file, then the four CPU limits in
    // their order; never a GPU setting, although the driver has them.
    let mut expected = vec![
        balanced(),
        (paths::PLATFORM_PROFILE.to_owned(), "performance".to_owned()),
        (
            "/sys/class/platform-profile/platform-profile-0/profile".to_owned(),
            "custom".to_owned(),
        ),
    ];
    expected.extend(limit_writes(&DEFAULTS));
    assert_eq!(rig.writes(), expected);
    assert_eq!(rig.profile(), "custom");
    for (limit, value) in CPU_LIMITS.into_iter().zip(DEFAULTS) {
        assert_eq!(rig.limit(limit), value.to_string(), "{limit:?}");
    }
    // Chosen, also for the next start; what runs is in the state.
    assert!(rig.stored().custom_selected);
    assert_eq!(
        rig.state_of(ThermalMode::Custom).custom_limits,
        values(DEFAULTS)
    );
    // Outside Custom the state has the stored ones: none yet.
    assert_eq!(rig.state_of(ThermalMode::Balanced).custom_limits, []);
}

#[test]
fn stored_limits_are_written_and_changed_only_in_custom() {
    let rig = Rig::new();
    let (fw, hw) = (rig.fw(), &rig.hw);
    // Outside Custom a limit is stored only.
    assert_eq!(
        fw.set_custom_limit(hw, CustomLimit::CpuLongTerm, 60),
        Ok(Outcome::Written)
    );
    assert_eq!(
        fw.set_custom_limit(hw, CustomLimit::CpuLongTerm, 60),
        Ok(Outcome::Unchanged)
    );
    assert_eq!(rig.writes(), []);
    assert_eq!(rig.limit(CustomLimit::CpuLongTerm), "70");
    // Outside the firmware's range: refused, nothing stored.
    let refused = fw.set_custom_limit(hw, CustomLimit::CpuLongTerm, 86);
    assert!(
        matches!(refused, Err(ControlError::InvalidValue(_))),
        "{refused:?}"
    );
    // No GPU limit here.
    let gpu = fw.set_custom_limit(hw, CustomLimit::GpuCtgp, 10);
    assert!(matches!(gpu, Err(ControlError::NotSupported(_))), "{gpu:?}");
    assert_eq!(rig.stored().limit(CustomLimit::CpuLongTerm), Some(60));

    // The stored value wins over the default.
    fw.enter_custom(hw).unwrap();
    let writes = rig.writes();
    assert_eq!(writes[3..], limit_writes(&[60, 85, 102, 100]));
    assert_eq!(
        rig.state_of(ThermalMode::Custom).custom_limits,
        values([60, 85, 102, 100])
    );

    // In Custom it is written at once, read back, and in the state.
    assert_eq!(
        fw.set_custom_limit(hw, CustomLimit::CpuPeak, 120),
        Ok(Outcome::Written)
    );
    assert_eq!(rig.writes(), limit_writes(&[60, 85, 120])[2..]);
    assert_eq!(rig.limit(CustomLimit::CpuPeak), "120");
    assert_eq!(
        rig.state_of(ThermalMode::Custom).custom_limits,
        values([60, 85, 120, 100])
    );

    // The driver's range is asked again: a lower maximum refuses, nothing written or stored.
    rig.put(
        &Rig::attribute(CustomLimit::CpuPeak, paths::FW_MAX_VALUE),
        "110\n",
    );
    let refused = fw.set_custom_limit(hw, CustomLimit::CpuPeak, 115);
    assert!(
        matches!(refused, Err(ControlError::InvalidValue(_))),
        "{refused:?}"
    );
    assert_eq!(rig.writes(), []);
    assert_eq!(rig.stored().limit(CustomLimit::CpuPeak), Some(120));
    // And a stored value outside it gives the default at the next entry.
    rig.runs("balanced");
    fw.after_thermal_mode(hw, ThermalMode::Balanced);
    fw.enter_custom(hw).unwrap();
    assert_eq!(rig.writes()[2..], limit_writes(&[60, 85, 102, 100]));
}

#[test]
fn custom_needs_the_adapter_and_the_cpu_sensor_before_anything_is_written() {
    // The laptop's own adapter input offline.
    let rig = Rig::new();
    rig.plugged(false);
    let result = rig.fw().enter_custom(&rig.hw);
    assert_eq!(
        result,
        Err(ControlError::NotSupported(
            "custom thermal mode needs the full-power adapter".into()
        ))
    );
    assert_eq!(rig.writes(), []);
    assert!(!rig.stored().custom_selected);
    // Without the CPU's temperature the watchdog could not watch.
    let rig = Rig::new();
    rig.put("/sys/class/hwmon/hwmon6/temp1_label", "Core 0\n");
    let result = rig.fw().enter_custom(&rig.hw);
    assert!(matches!(result, Err(ControlError::Io(_))), "{result:?}");
    assert_eq!(rig.writes(), []);
    assert_eq!(rig.profile(), "low-power");
    // A limit gone since the start.
    let rig = Rig::new();
    fs::remove_file(rig.path(&Rig::attribute(
        CustomLimit::CpuPeak,
        paths::FW_CURRENT_VALUE,
    )))
    .unwrap();
    let result = rig.fw().enter_custom(&rig.hw);
    assert!(matches!(result, Err(ControlError::Io(_))), "{result:?}");
    assert_eq!(rig.writes(), []);
    // On battery the limits are only stored.
    let rig = Rig::new();
    rig.enter();
    rig.plugged(false);
    assert_eq!(
        rig.fw()
            .set_custom_limit(&rig.hw, CustomLimit::CpuLongTerm, 50),
        Ok(Outcome::Written)
    );
    assert_eq!(rig.writes(), []);
}

#[test]
fn a_failed_entry_reverts_to_balanced() {
    // A write that fails after the switch: a link in place of a `current_value` (never followed).
    let rig = Rig::new();
    let peak = rig.path(&Rig::attribute(
        CustomLimit::CpuPeak,
        paths::FW_CURRENT_VALUE,
    ));
    let elsewhere = rig.dir.path().join("elsewhere");
    fs::write(&elsewhere, "102\n").unwrap();
    fs::remove_file(&peak).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &peak).unwrap();
    let Err(ControlError::Io(text)) = rig.fw().enter_custom(&rig.hw) else {
        panic!("must fail");
    };
    assert!(text.starts_with("entering Custom failed ("), "{text}");
    assert!(text.ends_with("); reverted to Balanced"), "{text}");
    let writes = rig.writes();
    assert_eq!(writes.last(), Some(&balanced()));
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);
    assert_eq!(rig.state_of(ThermalMode::Balanced).custom_limits, []);
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "102\n");

    // A value that does not stick: the last check reads every limit again. Here the short-term
    // limit's write lands in the long-term limit's file.
    let rig = Rig::new();
    let short = rig.path(&Rig::attribute(
        CustomLimit::CpuShortTerm,
        paths::FW_CURRENT_VALUE,
    ));
    fs::remove_file(&short).unwrap();
    fs::hard_link(
        rig.path(&Rig::attribute(
            CustomLimit::CpuLongTerm,
            paths::FW_CURRENT_VALUE,
        )),
        &short,
    )
    .unwrap();
    let result = rig.fw().enter_custom(&rig.hw);
    assert!(matches!(result, Err(ControlError::Io(_))), "{result:?}");
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);

    // A limit change whose value does not stick leaves Custom too.
    let rig = Rig::new();
    rig.enter();
    let temp = rig.path(&Rig::attribute(
        CustomLimit::CpuTempLimit,
        paths::FW_CURRENT_VALUE,
    ));
    fs::remove_file(&temp).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &temp).unwrap();
    let result = rig
        .fw()
        .set_custom_limit(&rig.hw, CustomLimit::CpuTempLimit, 95);
    let Err(ControlError::Io(text)) = result else {
        panic!("{result:?}");
    };
    assert!(text.ends_with("; reverted to Balanced"), "{text}");
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);
}

#[test]
fn the_reapply_decisions() {
    use MainlineAction::{Enter, Forget, Leave, Nothing, Rewrite};
    use ThermalMode::{Balanced, Custom, Performance};
    let decide = |cause, before: State, after: State, selected| {
        let change = Change {
            cause,
            before: &before,
            after: &after,
        };
        mainline_decision(&change, selected)
    };
    let unknown = |mode| State {
        ac_online: None,
        ..state(mode, true)
    };
    // The mode not read (a failed read): Custom may still run.
    let unread = |plugged| State {
        thermal_mode: None,
        ..state(Balanced, plugged)
    };
    let extreme = State {
        thermal_mode: None,
        extreme_active: true,
        ..state(Balanced, true)
    };
    let cases = [
        // (cause, before, after, decision)
        (
            Cause::OwnWrite,
            state(Balanced, true),
            state(Custom, true),
            Nothing,
        ),
        (
            Cause::Start,
            state(Custom, true),
            state(Custom, true),
            Enter,
        ),
        (
            Cause::Start,
            state(Custom, false),
            state(Custom, false),
            Leave,
        ),
        (Cause::Start, unknown(Custom), unknown(Custom), Leave),
        (
            Cause::Start,
            state(Balanced, true),
            state(Balanced, true),
            Forget,
        ),
        (
            Cause::Start,
            state(Balanced, false),
            state(Balanced, false),
            Forget,
        ),
        (
            Cause::Resume,
            state(Custom, true),
            state(Custom, true),
            Enter,
        ),
        (
            Cause::Resume,
            state(Custom, true),
            state(Custom, false),
            Leave,
        ),
        (
            Cause::Resume,
            state(Custom, true),
            state(Balanced, true),
            Enter,
        ),
        (
            Cause::Resume,
            state(Custom, true),
            state(Balanced, false),
            Forget,
        ),
        // Unplugged.
        (
            Cause::Poll,
            state(Custom, true),
            state(Custom, false),
            Leave,
        ),
        (Cause::Poll, state(Custom, true), unknown(Custom), Leave),
        (
            Cause::Poll,
            state(Custom, true),
            state(Balanced, false),
            Forget,
        ),
        // Plugged in, or Custom again: the limits again.
        (
            Cause::Poll,
            state(Custom, false),
            state(Custom, true),
            Rewrite,
        ),
        (
            Cause::Poll,
            state(Performance, true),
            state(Custom, true),
            Rewrite,
        ),
        // Fn+Q.
        (
            Cause::Poll,
            state(Custom, true),
            state(Performance, true),
            Forget,
        ),
        (
            Cause::Poll,
            state(Custom, true),
            state(Custom, true),
            Nothing,
        ),
        // What the read after an own write saw first: the charger gone, Fn+Q. A poll goes by what
        // runs, not only by what changed.
        (
            Cause::OwnWrite,
            state(Custom, true),
            state(Custom, false),
            Nothing,
        ),
        (
            Cause::Poll,
            state(Custom, false),
            state(Custom, false),
            Leave,
        ),
        (Cause::Poll, unknown(Custom), unknown(Custom), Leave),
        (
            Cause::Poll,
            state(Balanced, false),
            state(Balanced, false),
            Forget,
        ),
        (
            Cause::Poll,
            state(Balanced, true),
            state(Balanced, true),
            Forget,
        ),
        // Custom again on battery: left, never written.
        (
            Cause::Poll,
            state(Performance, false),
            state(Custom, false),
            Leave,
        ),
        // The mode cannot be read: left on battery, else kept until a read of the mode decides.
        (Cause::Start, unread(true), unread(true), Nothing),
        (Cause::Start, unread(false), unread(false), Leave),
        (Cause::Resume, state(Custom, true), unread(true), Nothing),
        (Cause::Resume, state(Custom, true), unread(false), Leave),
        (Cause::Poll, state(Custom, true), unread(true), Nothing),
        (Cause::Poll, unread(true), unread(true), Nothing),
        (Cause::Poll, state(Custom, true), unread(false), Leave),
        (Cause::Poll, unread(true), state(Custom, true), Rewrite),
        (Cause::Poll, unread(true), state(Balanced, true), Forget),
        (Cause::OwnWrite, state(Custom, true), unread(false), Nothing),
        // Extreme is read, and it is not Custom.
        (Cause::Poll, state(Custom, true), extreme, Forget),
    ];
    for (cause, before, after, decision) in cases {
        let case = format!("{cause:?} {before:?} -> {after:?}");
        assert_eq!(
            decide(cause, before.clone(), after.clone(), true),
            decision,
            "{case}"
        );
        assert_eq!(decide(cause, before, after, false), Nothing, "{case}");
    }
}

#[test]
fn fn_q_forgets_custom_without_a_write() {
    let rig = Rig::new();
    rig.enter();
    rig.runs("performance");
    let wrote = rig.refresh(
        Cause::Poll,
        &state(ThermalMode::Custom, true),
        &state(ThermalMode::Performance, true),
    );
    assert!(!wrote);
    assert_eq!(rig.writes(), []);
    assert!(!rig.stored().custom_selected);
    assert_eq!(rig.profile(), "performance");
    // The state has the stored limits again, not those that ran.
    assert_eq!(rig.state_of(ThermalMode::Performance).custom_limits, []);
}

#[test]
fn on_battery_custom_is_left_for_balanced() {
    let rig = Rig::new();
    rig.enter();
    rig.plugged(false);
    let wrote = rig.refresh(
        Cause::Poll,
        &state(ThermalMode::Custom, true),
        &state(ThermalMode::Custom, false),
    );
    assert!(wrote);
    assert_eq!(rig.writes(), [balanced()]);
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);
    // Plugged in again: nothing, the choice is gone.
    rig.plugged(true);
    let wrote = rig.refresh(
        Cause::Poll,
        &state(ThermalMode::Balanced, false),
        &state(ThermalMode::Balanced, true),
    );
    assert!(!wrote);
    assert_eq!(rig.writes(), []);
    // Custom cannot be entered on battery at all.
    rig.plugged(false);
    let result = rig.fw().enter_custom(&rig.hw);
    assert!(
        matches!(result, Err(ControlError::NotSupported(_))),
        "{result:?}"
    );
    assert_eq!(rig.writes(), []);
}

/// The read right after one of our own writes (here a limit stored on battery) may see the charger
/// go first, and acts on nothing: the next poll leaves Custom all the same, and Custom chosen
/// again on battery is never given our limits.
#[test]
fn an_unplug_first_seen_after_an_own_write_still_leaves_custom() {
    let rig = Rig::new();
    rig.enter();
    rig.plugged(false);
    assert_eq!(
        rig.fw()
            .set_custom_limit(&rig.hw, CustomLimit::CpuLongTerm, 50),
        Ok(Outcome::Written)
    );
    let plugged = state(ThermalMode::Custom, true);
    let unplugged = state(ThermalMode::Custom, false);
    assert!(!rig.refresh(Cause::OwnWrite, &plugged, &unplugged));
    assert_eq!(rig.writes(), []);
    // Nothing changed since that read, and the poll leaves.
    assert!(rig.refresh(Cause::Poll, &unplugged, &unplugged));
    assert_eq!(rig.writes(), [balanced()]);
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);
    assert_eq!(rig.stored().limit(CustomLimit::CpuLongTerm), Some(50));
    let on_battery = state(ThermalMode::Balanced, false);
    for _ in 0..10 {
        assert!(!rig.refresh(Cause::Poll, &on_battery, &on_battery));
    }
    // Fn+Q or another tool chooses Custom on battery: none of our limits is written.
    rig.runs("custom");
    let performance = state(ThermalMode::Performance, false);
    assert!(!rig.refresh(Cause::Poll, &performance, &unplugged));
    assert_eq!(rig.writes(), []);
    assert_eq!(rig.limit(CustomLimit::CpuLongTerm), "70");
}

/// Fn+Q first seen by the read after an own write: forgotten at the next poll without a write, so
/// a resume later does not bring Custom back.
#[test]
fn fn_q_first_seen_after_an_own_write_is_forgotten_too() {
    let rig = Rig::new();
    rig.enter();
    rig.runs("performance");
    let custom = state(ThermalMode::Custom, true);
    let performance = state(ThermalMode::Performance, true);
    assert!(!rig.refresh(Cause::OwnWrite, &custom, &performance));
    assert!(rig.stored().custom_selected);
    assert!(!rig.refresh(Cause::Poll, &performance, &performance));
    assert!(!rig.stored().custom_selected);
    assert!(!rig.refresh(Cause::Resume, &performance, &performance));
    assert_eq!(rig.writes(), []);
    assert_eq!(rig.profile(), "performance");
}

#[test]
fn a_restart_in_custom_enters_it_again_or_leaves_it_on_battery() {
    // Plugged in: the whole entry again (the profile is Custom already).
    let rig = Rig::new();
    rig.fw()
        .set_custom_limit(&rig.hw, CustomLimit::CpuShortTerm, 90)
        .unwrap();
    rig.enter();
    let hw = rig.restarted();
    let custom = state(ThermalMode::Custom, true);
    assert!(rig.refresh_at(&hw, Cause::Start, &custom, &custom, Instant::now()));
    let mut expected = vec![(
        "/sys/class/platform-profile/platform-profile-0/profile".to_owned(),
        "custom".to_owned(),
    )];
    expected.extend(limit_writes(&[70, 90, 102, 100]));
    assert_eq!(rig.writes(), expected);
    assert!(rig.stored().custom_selected);

    // On battery: Balanced, and forgotten.
    let rig = Rig::new();
    rig.enter();
    rig.plugged(false);
    let hw = rig.restarted();
    let custom = state(ThermalMode::Custom, false);
    assert!(rig.refresh_at(&hw, Cause::Start, &custom, &custom, Instant::now()));
    assert_eq!(rig.writes(), [balanced()]);
    assert!(!rig.stored().custom_selected);

    // The entry fails (the CPU's temperature gone since the start) while the firmware still runs
    // Custom: Balanced, and forgotten.
    let rig = Rig::new();
    rig.enter();
    rig.put("/sys/class/hwmon/hwmon6/temp1_label", "Core 0\n");
    let hw = rig.restarted();
    let custom = state(ThermalMode::Custom, true);
    assert!(rig.refresh_at(&hw, Cause::Start, &custom, &custom, Instant::now()));
    assert_eq!(rig.writes(), [balanced()]);
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);

    // A reboot left Custom: forgotten, nothing written.
    let rig = Rig::new();
    rig.enter();
    rig.runs("balanced");
    let hw = rig.restarted();
    let balanced_state = state(ThermalMode::Balanced, true);
    assert!(!rig.refresh_at(
        &hw,
        Cause::Start,
        &balanced_state,
        &balanced_state,
        Instant::now()
    ));
    assert_eq!(rig.writes(), []);
    assert!(!rig.stored().custom_selected);
}

/// A read of the mode that fails keeps the choice and the watchdog, and the next read decides. A
/// trip leaves Custom all the same, and so does the charger gone.
#[test]
fn a_mode_that_cannot_be_read_keeps_the_watchdog() {
    let rig = Rig::new();
    rig.enter();
    let custom = state(ThermalMode::Custom, true);
    let unread = State {
        thermal_mode: None,
        ..custom.clone()
    };
    let t0 = Instant::now();
    for s in 0..10 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &unread, at(t0, s)));
    }
    assert_eq!(rig.writes(), []);
    assert!(rig.stored().custom_selected);
    assert_eq!(rig.fw().poll_interval(), Some(Duration::from_secs(1)));
    // Read as Custom again: its limits again.
    assert!(rig.refresh_at(&rig.hw, Cause::Poll, &unread, &custom, at(t0, 10)));
    assert_eq!(rig.writes(), limit_writes(&DEFAULTS));
    // Too hot while the mode cannot be read: left for Balanced.
    rig.cpu(105);
    for s in 11..16 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &unread, &unread, at(t0, s)));
    }
    assert!(rig.refresh_at(&rig.hw, Cause::Poll, &unread, &unread, at(t0, 16)));
    assert_eq!(rig.writes(), [balanced()]);
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);

    // The charger gone and the mode not read: left at once.
    let rig = Rig::new();
    rig.enter();
    rig.plugged(false);
    let unplugged = State {
        ac_online: Some(false),
        ..unread
    };
    assert!(rig.refresh(Cause::Poll, &custom, &unplugged));
    assert_eq!(rig.writes(), [balanced()]);
    assert!(!rig.stored().custom_selected);
}

/// After a resume the firmware may have lost the limits: the first rewrite is the whole entry,
/// the next ones the limits alone.
#[test]
fn after_a_resume_the_first_rewrite_is_the_whole_entry() {
    let rig = Rig::new();
    rig.enter();
    let custom = state(ThermalMode::Custom, true);
    let unread = State {
        thermal_mode: None,
        ..custom.clone()
    };
    // The mode cannot be read at the resume: nothing yet.
    assert!(!rig.refresh(Cause::Resume, &custom, &unread));
    assert_eq!(rig.writes(), []);
    assert!(rig.stored().custom_selected);
    assert!(rig.refresh(Cause::Poll, &unread, &custom));
    let mut expected = vec![(
        "/sys/class/platform-profile/platform-profile-0/profile".to_owned(),
        "custom".to_owned(),
    )];
    expected.extend(limit_writes(&DEFAULTS));
    assert_eq!(rig.writes(), expected);
    let unplugged = state(ThermalMode::Custom, false);
    assert!(rig.refresh(Cause::Poll, &unplugged, &custom));
    assert_eq!(rig.writes(), limit_writes(&DEFAULTS));
}

#[test]
fn a_rewrite_that_fails_leaves_custom() {
    let rig = Rig::new();
    rig.enter();
    let file = rig.path(&Rig::attribute(
        CustomLimit::CpuLongTerm,
        paths::FW_CURRENT_VALUE,
    ));
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    // Plugged in again: the limits again, and the first is gone.
    let unplugged = state(ThermalMode::Custom, false);
    let custom = state(ThermalMode::Custom, true);
    assert!(rig.refresh(Cause::Poll, &unplugged, &custom));
    assert_eq!(rig.writes(), [balanced()]);
    assert_eq!(rig.profile(), "balanced");
    assert!(!rig.stored().custom_selected);
    assert_eq!(rig.state_of(ThermalMode::Balanced).custom_limits, []);
}

/// A trip on the read that first sees another mode (Fn+Q at that moment): nothing to leave. The
/// choice is forgotten, and the warning holds Custom off.
#[test]
fn a_trip_while_another_mode_runs_writes_nothing() {
    let rig = Rig::new();
    rig.enter();
    let custom = state(ThermalMode::Custom, true);
    let performance = state(ThermalMode::Performance, true);
    let t0 = Instant::now();
    rig.cpu(110);
    for s in 0..5 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, s)));
    }
    rig.runs("performance");
    assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &performance, at(t0, 5)));
    assert_eq!(rig.writes(), []);
    assert_eq!(rig.profile(), "performance");
    assert!(!rig.stored().custom_selected);
    let warning = rig
        .state_of(ThermalMode::Performance)
        .thermal_warning
        .unwrap();
    assert_eq!(
        (warning.sensor.as_str(), warning.action),
        ("cpu", WatchdogAction::LeftCustom)
    );
    let result = rig.fw().enter_custom(&rig.hw);
    assert!(
        matches!(result, Err(ControlError::NotSupported(_))),
        "{result:?}"
    );
    assert_eq!(rig.writes(), []);
}

#[test]
fn the_watchdog_leaves_custom_when_the_cpu_stays_too_hot() {
    let rig = Rig::new();
    rig.enter();
    let custom = state(ThermalMode::Custom, true);
    let t0 = Instant::now();
    // The limit in use is 100 °C: 104 °C is not too hot, 105 °C for 5 s is.
    rig.cpu(104);
    for s in 0..10 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, s)));
    }
    rig.cpu(105);
    for s in 10..15 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, s)));
    }
    assert_eq!(rig.writes(), []);
    assert!(rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, 15)));
    assert_eq!(rig.writes(), [balanced()]);
    assert!(!rig.stored().custom_selected);
    let warning = rig.state_of(ThermalMode::Balanced).thermal_warning.unwrap();
    assert_eq!(
        (warning.sensor.as_str(), warning.celsius, warning.action),
        ("cpu", 105.0, WatchdogAction::LeftCustom)
    );
    // Held: Custom cannot be chosen, and Custom chosen by another tool is left again.
    let result = rig.fw().enter_custom(&rig.hw);
    assert!(
        matches!(result, Err(ControlError::NotSupported(_))),
        "{result:?}"
    );
    assert_eq!(rig.writes(), []);
    rig.runs("custom");
    let balanced_state = state(ThermalMode::Balanced, true);
    assert!(rig.refresh_at(&rig.hw, Cause::Poll, &balanced_state, &custom, at(t0, 16)));
    assert_eq!(rig.writes(), [balanced()]);
    // Released below 85 °C, without a write.
    rig.cpu(84);
    assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &balanced_state, at(t0, 17)));
    assert_eq!(rig.writes(), []);
    assert_eq!(rig.state_of(ThermalMode::Balanced).thermal_warning, None);
    assert_eq!(rig.fw().enter_custom(&rig.hw), Ok(Outcome::Written));
}

#[test]
fn the_watchdog_follows_the_cpu_limit_and_trips_without_a_reading() {
    // A stored CPU temperature limit of 90 °C: it trips at 95 °C, not at 94 °C.
    let rig = Rig::new();
    rig.fw()
        .set_custom_limit(&rig.hw, CustomLimit::CpuTempLimit, 90)
        .unwrap();
    rig.enter();
    let custom = state(ThermalMode::Custom, true);
    let t0 = Instant::now();
    rig.cpu(94);
    for s in 0..10 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, s)));
    }
    rig.cpu(95);
    for s in 10..15 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, s)));
    }
    assert!(rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, 15)));
    assert_eq!(rig.writes(), [balanced()]);

    // No reading for 5 s.
    let rig = Rig::new();
    rig.enter();
    fs::remove_file(rig.path(CPU_INPUT)).unwrap();
    for s in 0..5 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, s)));
    }
    assert!(rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, 5)));
    assert_eq!(rig.writes(), [balanced()]);
    let warning = rig.state_of(ThermalMode::Balanced).thermal_warning.unwrap();
    assert_eq!(
        (warning.sensor.as_str(), warning.action),
        ("unknown", WatchdogAction::LeftCustom)
    );
    // Not chosen and not running: nothing is read or armed.
    let rig = Rig::new();
    let quiet = state(ThermalMode::Quiet, true);
    fs::remove_file(rig.path(CPU_INPUT)).unwrap();
    for s in 0..10 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &quiet, &quiet, at(t0, s)));
    }
    assert_eq!(rig.fw().poll_interval(), None);
    assert_eq!(rig.state_of(ThermalMode::Quiet).thermal_warning, None);
}

#[test]
fn the_lenovo_legion_linux_module_loaded_later_leaves_custom() {
    let rig = Rig::new();
    rig.enter();
    rig.put("/sys/module/legion_laptop/refcnt", "0\n");
    let result = rig
        .fw()
        .set_custom_limit(&rig.hw, CustomLimit::CpuPeak, 110);
    assert!(
        matches!(result, Err(ControlError::NotSupported(_))),
        "{result:?}"
    );
    let custom = state(ThermalMode::Custom, true);
    assert!(rig.refresh(Cause::Poll, &custom, &custom));
    assert_eq!(rig.writes(), [balanced()]);
    assert!(!rig.stored().custom_selected);
    let result = rig.fw().enter_custom(&rig.hw);
    assert!(
        matches!(result, Err(ControlError::NotSupported(_))),
        "{result:?}"
    );
    assert_eq!(rig.writes(), []);
}

#[test]
fn polls_read_no_current_value() {
    let rig = Rig::new();
    rig.enter();
    assert_eq!(rig.fw().poll_interval(), Some(Duration::from_secs(1)));
    // A read of one would fail from now on, and so would every rewrite.
    for limit in CPU_LIMITS {
        let file = rig.path(&Rig::attribute(limit, paths::FW_CURRENT_VALUE));
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
    }
    let custom = state(ThermalMode::Custom, true);
    let t0 = Instant::now();
    for s in 0..10 {
        assert!(!rig.refresh_at(&rig.hw, Cause::Poll, &custom, &custom, at(t0, s)));
    }
    assert_eq!(rig.writes(), []);
    assert_eq!(rig.profile(), "custom");
    assert!(rig.stored().custom_selected);
    assert_eq!(
        rig.state_of(ThermalMode::Custom).custom_limits,
        values(DEFAULTS)
    );
}

#[test]
fn linux_6_17_has_three_limits() {
    let rig = Rig::of("mainline-tested-6.17");
    let limits: Vec<CustomLimit> = rig.hw.caps.custom_limits.iter().map(|r| r.limit).collect();
    assert_eq!(limits, CPU_LIMITS[..3]);
    rig.enter();
    // Performance is balanced-performance there.
    assert_eq!(rig.profile(), "custom");
    assert_eq!(
        rig.state_of(ThermalMode::Custom).custom_limits,
        values(DEFAULTS)[..3]
    );
}

/// Entry, a limit, a trip, a release and `legion_laptop` loaded later, as the service would see
/// them one after another. Returns what each step answered and wrote.
fn custom_round(rig: &Rig) -> Vec<String> {
    let (fw, hw) = (rig.fw(), &rig.hw);
    let custom = state(ThermalMode::Custom, true);
    let balanced_state = state(ThermalMode::Balanced, true);
    let t0 = Instant::now();
    let poll = |state: &State, s| {
        let wrote = rig.refresh_at(hw, Cause::Poll, state, state, at(t0, s));
        wrote.to_string()
    };
    let mut steps = Vec::new();
    let mut step = |answer: String| steps.push(format!("{answer} {:?}", rig.writes()));
    step(format!("{:?}", fw.enter_custom(hw)));
    let peak = fw.set_custom_limit(hw, CustomLimit::CpuPeak, 110);
    step(format!("{peak:?}"));
    rig.cpu(110);
    for s in 0..=5 {
        step(poll(&custom, s));
    }
    rig.cpu(80);
    step(poll(&balanced_state, 6));
    step(format!("{:?}", fw.enter_custom(hw)));
    rig.put("/sys/module/legion_laptop/refcnt", "0\n");
    step(poll(&custom, 7));
    step(format!("{:?}", fw.enter_custom(hw)));
    steps
}

/// Our kernel module bound with `force=1` on a listed model, every file of its WMI device
/// impossible to read or write (a directory in its place): Custom through lenovo-wmi-other does
/// the same, and nothing of the module is written.
#[test]
fn custom_reads_nothing_of_our_module_bound_by_force() {
    let plain = Rig::new();
    let dir = TempDir::new().unwrap();
    let sysfs = fake_laptop("mainline-tested", &dir.path().join("sys"));
    let reference = TempDir::new().unwrap();
    let from = fake_laptop("82rg", reference.path()).path(paths::LCW_WMI_DIR);
    let to = sysfs.path(paths::LCW_WMI_DIR);
    let mut planted = Vec::new();
    for entry in fs::read_dir(from).unwrap().flatten() {
        if entry.file_type().unwrap().is_file() {
            let path = to.join(entry.file_name());
            fs::create_dir_all(&path).unwrap();
            planted.push(path);
        }
    }
    assert!(planted.len() > 10, "{planted:?}");
    let bound = Rig {
        hw: hw(sysfs, dir.path()),
        dir,
    };
    written::take();
    assert!(!bound.hw.sysfs.module_in_use());
    assert_eq!(bound.hw.caps, plain.hw.caps);

    let expected = custom_round(&plain);
    assert!(
        expected.iter().any(|s| s.contains("\"balanced\"")),
        "{expected:?}"
    );
    assert_eq!(custom_round(&bound), expected);
    assert!(
        !expected.iter().any(|s| s.contains(paths::LCW_WMI_DIR)),
        "{expected:?}"
    );
    assert!(planted.iter().all(|path| path.is_dir()));
}
