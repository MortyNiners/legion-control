//! What the app says of the read-only sensors module ([`crate::data::sensors_module`]): its row in
//! the System page's list ([`state`]) and its section in the dialog "Test my laptop" ([`section`]).
//! Both exist only on a Lenovo laptop whose machine type is not one of our full kernel module's.
//!
//! The row is there while the module is loaded, or the user turned it on. The section also says
//! what the module could do here, from the firmware test: the command that turns it on only where
//! the test says that the module knows this firmware, that a report helps only where one can lead
//! to a new firmware in its list, and nothing where the kernel's own driver is the way to the fan
//! speeds.

use gtk::prelude::*;
use legion_control_core::{FanTestData, FirmwareFunction, FirmwareTest, KernelCode, Verdict};

use super::{
    flash,
    module::{NotLoaded, SENSORS},
    strings as s,
};
use crate::{
    data::{FirmwareTestRun, UiModel, firmware_fans},
    i18n::verbatim,
    style::tokens,
    widgets::{
        common::{Type, button, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
    },
};

const ENABLE: &str = verbatim!("sudo legion-control-sensors enable");
const DISABLE: &str = verbatim!("sudo legion-control-sensors disable");

/// The state of the module on this laptop, where there is something to say of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Loaded, and the app shows this many of its readings.
    Loaded(usize),
    /// Loaded, with nothing the app would show.
    NothingToShow,
    /// It asks the firmware nothing more until the next start.
    Stopped,
    /// Loaded, and not read: the LenovoLegionLinux module is in use.
    Lll,
    /// Not loaded, and not to be: the LenovoLegionLinux module is loaded, in use or not.
    LllLoaded,
    /// Turned on and not loaded; why, once looked up.
    NotLoaded(Option<NotLoaded>),
    /// It knows this firmware, and the running Linux is too old for it.
    NeedsLinux7,
    /// Turned on, and the running Linux is too old for it; whether it knows this firmware is not
    /// known, or it does not.
    OldLinux,
}

impl State {
    pub fn text(&self) -> String {
        match self {
            Self::Loaded(readings) => s::sensors_loaded(*readings),
            Self::NothingToShow => s::SENSORS_NOTHING_TO_SHOW().to_owned(),
            Self::Stopped => s::SENSORS_STOPPED().to_owned(),
            Self::Lll => s::SENSORS_LLL().to_owned(),
            Self::LllLoaded => s::SENSORS_LLL_LOADED().to_owned(),
            Self::NotLoaded(why) => s::module_not_loaded(why.as_ref(), &SENSORS),
            Self::NeedsLinux7 => s::SENSORS_NEEDS_LINUX_7().to_owned(),
            Self::OldLinux => s::SENSORS_OLD_LINUX().to_owned(),
        }
    }

    /// The command that enrolls the key Secure Boot asks for, where that is what is missing.
    fn key_command(&self) -> Option<&'static str> {
        match self {
            Self::NotLoaded(Some(NotLoaded::KeyNotEnrolled { command })) => Some(command),
            _ => None,
        }
    }
}

/// The firmware test says that the module knows this firmware and would show something.
fn predicted(test: &FirmwareTest) -> bool {
    test.kernel
        .as_ref()
        .is_some_and(|kernel| kernel.codes.iter().any(|c| c.code == KernelCode::Ok))
}

fn result(m: &UiModel) -> Option<&FirmwareTest> {
    match &m.firmware_test {
        FirmwareTestRun::Done(test) => Some(test),
        _ => None,
    }
}

/// While the module is loaded.
fn loaded(m: &UiModel) -> Option<State> {
    let module = m.sensors.module.as_ref()?;
    Some(if module.stopped {
        State::Stopped
    } else if m.sensors_yield_to_lll() {
        State::Lll
    } else {
        match m.sensors_used().map_or(0, |used| used.count()) {
            0 => State::NothingToShow,
            readings => State::Loaded(readings),
        }
    })
}

/// The user turned it on, and it is not loaded. First LenovoLegionLinux, next to which
/// `legion-control-sensors` does not load it: never the command that loads it by hand then. Then a
/// Linux that is too old, which is so without a firmware test too. One that crashed while it loaded
/// is "not loaded" without a reason: nothing the user could do before the next start.
fn turned_on(m: &UiModel) -> State {
    if m.sensors_kept_off_by_lll() {
        return State::LllLoaded;
    }
    if m.device.linux_before_7 {
        return if result(m).is_some_and(predicted) {
            State::NeedsLinux7
        } else {
            State::OldLinux
        };
    }
    let why = m.sensors_not_loaded.as_ref();
    State::NotLoaded(why.filter(|_| m.sensors.missing()).cloned())
}

/// The row of the System page's list; `None` where the module is neither loaded nor turned on.
pub fn state(m: &UiModel) -> Option<State> {
    if !m.sensors_here() {
        return None;
    }
    loaded(m).or_else(|| m.sensors.opted_in.then(|| turned_on(m)))
}

/// What the section of the dialog shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Section {
    /// The module as it is; `off`: with the command that turns it off.
    Is { state: State, off: bool },
    /// It would show something here: the command that turns it on.
    TurnOn,
    /// It does not know this firmware, and the result of this test may lead to that. `off`: turned
    /// on all the same (before a BIOS update, say), so with the command that turns it off.
    Unknown { off: bool },
}

/// The section of the dialog; `None`: there is none.
pub fn section(m: &UiModel) -> Option<Section> {
    if !m.sensors_here() {
        return None;
    }
    let on = m.sensors.opted_in;
    if let Some(state) = loaded(m) {
        return Some(Section::Is { state, off: true });
    }
    // Not loaded: only what the test found says whether it could be of use.
    let test = result(m)?;
    let kernel = test.kernel.as_ref()?;
    let fans_elsewhere = m.sensors.mainline_fans
        || m.device
            .support
            .as_ref()
            .is_some_and(|support| support.firmware_fans());
    if fans_elsewhere {
        return None;
    }
    if predicted(test) {
        let state = if on {
            turned_on(m)
        } else if m.sensors_kept_off_by_lll() {
            State::LllLoaded
        } else if m.device.linux_before_7 {
            State::NeedsLinux7
        } else {
            return Some(Section::TurnOn);
        };
        return Some(Section::Is { state, off: on });
    }
    // The kernel's own driver is the way there where the firmware lists its fans for it; one that
    // lists them as a package it does not read.
    let package = kernel
        .handlers
        .iter()
        .any(|handler| handler.fan_test_data == Some(FanTestData::Package));
    if firmware_fans::driver_could_show(test) && !package {
        return None;
    }
    let verdict = test.function(FirmwareFunction::FanRpm)?.verdict;
    matches!(
        verdict,
        Verdict::Recognised | Verdict::Similar | Verdict::Different
    )
    .then_some(Section::Unknown { off: on })
}

/// The section "Sensors module" of the dialog.
pub struct SectionView {
    pub root: gtk::Box,
    body: gtk::Box,
    shown: std::cell::RefCell<Option<Section>>,
}

impl SectionView {
    pub fn new() -> Self {
        let root = vbox(tokens::SPACE_2);
        root.add_css_class("sys-compat-group");
        let title = wrapping(s::SENSORS_MODULE(), Type::Heading);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        root.append(&title);
        let body = vbox(tokens::SPACE_2);
        root.append(&body);
        root.set_visible(false);
        Self {
            root,
            body,
            shown: std::cell::RefCell::default(),
        }
    }

    /// Shows the section as `m` has it; whether there is one.
    pub fn show(&self, m: &UiModel) -> bool {
        let section = section(m);
        let there = section.is_some();
        self.root.set_visible(there);
        if *self.shown.borrow() == section {
            return there;
        }
        super::clear(&self.body);
        match &section {
            Some(Section::TurnOn) => {
                self.text(s::SENSORS_TURN_ON());
                self.body.append(&command(ENABLE));
                self.text(s::SENSORS_SECURE_BOOT());
            }
            Some(Section::Unknown { .. }) => self.text(s::SENSORS_UNKNOWN()),
            Some(Section::Is { state, .. }) => {
                self.text(&state.text());
                if let Some(key) = state.key_command() {
                    self.body.append(&command(key));
                }
            }
            None => {}
        }
        if let Some(Section::Is { off: true, .. } | Section::Unknown { off: true }) = section {
            self.text(s::SENSORS_TURN_OFF());
            self.body.append(&command(DISABLE));
        }
        self.shown.replace(section);
        there
    }

    fn text(&self, text: &str) {
        self.body.append(&wrapping(text, Type::Caption));
    }
}

/// A command to type in a terminal, to select or copy.
pub fn command(command: &'static str) -> FlexWrap {
    let row = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
    let text = wrapping(command, Type::Code);
    text.add_css_class("ink");
    text.set_selectable(true);
    row.push_flex(&text, Some(240), 1.0);
    let copy = button(s::COPY(), &[]);
    copy.connect_clicked(move |b| {
        b.clipboard().set_text(command);
        flash(b, s::COPIED(), s::COPY());
    });
    row.push(&copy);
    row
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use legion_control_core::{
        FunctionResult, Generation, InterfaceFacts, KernelFacts, KernelHandler, ManifestCode,
        fake::{FakeLaptop, Model},
        ids, paths,
    };

    use super::*;
    use crate::data::{
        demo,
        sensors_module::testing::{G0, G1, G2, MODEL, laptop},
    };

    /// A firmware test as the service gives it: the verdict of the fan speeds, whether the firmware
    /// lists its fans for the kernel's own driver, and as what, and the code of the module.
    fn test(verdict: Verdict, listed: Option<FanTestData>, code: KernelCode) -> FirmwareTest {
        FirmwareTest {
            functions: vec![FunctionResult {
                function: FirmwareFunction::FanRpm,
                verdict,
                generation: Some(Generation::G2),
                implementation: None,
            }],
            interfaces: listed
                .map(|_| InterfaceFacts {
                    guid: ids::WMI_FAN_TEST_DATA.to_owned(),
                    ..InterfaceFacts::default()
                })
                .into_iter()
                .collect(),
            kernel: Some(KernelFacts {
                codes: vec![
                    ManifestCode {
                        id: "g0-sensors-a".to_owned(),
                        code: KernelCode::NoGuid,
                    },
                    ManifestCode {
                        id: "g2-fan-g".to_owned(),
                        code,
                    },
                ],
                handlers: listed
                    .map(|data| KernelHandler {
                        fan_test_data: Some(data),
                        ..KernelHandler::default()
                    })
                    .into_iter()
                    .collect(),
                ..KernelFacts::default()
            }),
            ..FirmwareTest::default()
        }
    }

    fn with(laptop: &FakeLaptop, test: FirmwareTest) -> UiModel {
        let mut m = UiModel::of_sysfs(laptop.sysfs());
        m.firmware_test = FirmwareTestRun::Done(Arc::new(test));
        m
    }

    const UNKNOWN: Section = Section::Unknown { off: false };

    fn is(state: State, off: bool) -> Option<Section> {
        Some(Section::Is { state, off })
    }

    /// Without the module, only the firmware test says anything: the command that turns it on only
    /// with a predicted `OK`, a report asked for only where it can lead to something, and nothing
    /// where the kernel's own driver is the way or no report would help.
    #[test]
    fn the_command_is_offered_only_where_the_module_would_show_something() {
        use KernelCode as C;
        use Verdict as V;
        let laptop = FakeLaptop::new(MODEL);
        assert_eq!(section(&UiModel::of_sysfs(laptop.sysfs())), None, "no test");
        let of = |t: FirmwareTest| section(&with(&laptop, t));
        assert_eq!(
            of(test(V::Recognised, None, C::Ok)),
            Some(Section::TurnOn),
            "an 83DH"
        );
        // Every other code: never the command.
        for code in C::ALL.into_iter().chain([C::Unknown]) {
            if code != C::Ok {
                assert_eq!(
                    of(test(V::Recognised, None, code)),
                    Some(UNKNOWN),
                    "{code:?}"
                );
            }
        }
        // The kernel's own driver shows the fans of an 83LT or an 83KY; an 83Q6 with other code
        // lists them in a way that driver does not read.
        let buffer = Some(FanTestData::Buffer);
        assert_eq!(of(test(V::Recognised, buffer, C::FansMainline)), None);
        assert_eq!(of(test(V::KnownAvoid, buffer, C::Digest)), None);
        let package = Some(FanTestData::Package);
        assert_eq!(of(test(V::Recognised, package, C::Digest)), Some(UNKNOWN));
        assert_eq!(
            of(test(V::Recognised, package, C::Ok)),
            Some(Section::TurnOn)
        );
        for (verdict, asks) in [
            (V::Similar, true),
            (V::Different, true),
            (V::KnownAvoid, false),
            (V::Missing, false),
            (V::Unparsed, false),
            (V::Unreadable, false),
        ] {
            let found = of(test(verdict, None, C::Digest));
            assert_eq!(found, asks.then_some(UNKNOWN), "{verdict:?}");
        }
        // An older service says nothing of the module, nor of the fans.
        let older = FirmwareTest {
            kernel: None,
            ..test(V::Recognised, None, C::Ok)
        };
        assert_eq!(of(older), None);
        let silent = FirmwareTest {
            functions: Vec::new(),
            ..test(V::Recognised, None, C::Digest)
        };
        assert_eq!(of(silent), None);
        // The fan speeds come from the kernel's own driver, or the support list takes them there.
        let mut mainline = with(&laptop, test(V::Recognised, None, C::Ok));
        mainline.sensors.mainline_fans = true;
        assert_eq!(section(&mainline), None);
        let confirmed = FakeLaptop::new("83nn-linux-7.2");
        assert_eq!(
            section(&with(&confirmed, test(V::Recognised, None, C::Ok))),
            None
        );
    }

    /// Linux before 7.0: said where a newer one would help, and wherever the user turned the module
    /// on, also before the firmware test ran; and nothing is offered while LenovoLegionLinux is
    /// loaded.
    #[test]
    fn what_is_in_the_way_is_said_instead_of_the_command() {
        let ok = || test(Verdict::Recognised, None, KernelCode::Ok);
        let other = || test(Verdict::Recognised, None, KernelCode::Digest);
        let old = FakeLaptop::new(MODEL);
        old.put(paths::KERNEL_RELEASE, "6.17.0-5-generic\n");
        assert_eq!(section(&with(&old, ok())), is(State::NeedsLinux7, false));
        assert_eq!(section(&with(&old, other())), Some(UNKNOWN));
        assert_eq!(state(&with(&old, ok())), None, "no row: not turned on");
        // Turned on under a newer Linux, started with an older one.
        old.put(paths::SENSORS_OPT_IN, "legion_control_sensors\n");
        let m = with(&old, ok());
        assert_eq!(section(&m), is(State::NeedsLinux7, true));
        assert_eq!(state(&m), Some(State::NeedsLinux7));
        let m = UiModel::of_sysfs(old.sysfs());
        assert_eq!(state(&m), Some(State::OldLinux), "no test yet");
        assert!(!m.sensors_reason_wanted());
        let m = with(&old, other());
        assert_eq!(state(&m), Some(State::OldLinux), "another firmware");
        assert_eq!(section(&m), Some(Section::Unknown { off: true }));
        assert!(!State::OldLinux.text().contains("Knows"));
        let lll = FakeLaptop::new(MODEL);
        lll.bind_lll();
        assert_eq!(section(&with(&lll, ok())), is(State::LllLoaded, false));
        assert_eq!(state(&with(&lll, ok())), None);
        // Loaded and bound to nothing: the command would refuse all the same.
        lll.release_lll();
        assert_eq!(section(&with(&lll, ok())), is(State::LllLoaded, false));
        lll.unload_lll();
        assert_eq!(section(&with(&lll, ok())), Some(Section::TurnOn));
    }

    /// Turned on, built and not loaded because LenovoLegionLinux is: that, never the command that
    /// loads it by hand, which `legion-control-sensors` refuses to do then; nor is anything looked
    /// up for it. A loaded module is read next to one that is bound to nothing.
    #[test]
    fn turned_on_next_to_lll_does_not_say_to_load_it() {
        let ok = || test(Verdict::Recognised, None, KernelCode::Ok);
        let laptop = FakeLaptop::new(MODEL);
        laptop.put(paths::SENSORS_OPT_IN, "legion_control_sensors\n");
        let seen = |test: Option<FirmwareTest>| {
            let mut m = UiModel::of_sysfs(laptop.sysfs());
            if let Some(test) = test {
                m.firmware_test = FirmwareTestRun::Done(Arc::new(test));
            }
            m.sensors_not_loaded = Some(NotLoaded::Installed);
            (state(&m), section(&m), m.sensors_reason_wanted())
        };
        let by_hand = State::NotLoaded(Some(NotLoaded::Installed));
        laptop.bind_lll();
        assert_eq!(seen(None), (Some(State::LllLoaded), None, false));
        let blocked = (Some(State::LllLoaded), is(State::LllLoaded, true), false);
        assert_eq!(seen(Some(ok())), blocked);
        laptop.release_lll();
        assert_eq!(seen(Some(ok())), blocked);
        laptop.unload_lll();
        assert_eq!(
            seen(Some(ok())),
            (Some(by_hand.clone()), is(by_hand, true), true)
        );
        laptop.bind_lll();
        laptop.release_lll();
        laptop.bind_sensors_module(&G1);
        assert_eq!(seen(None).0, Some(State::Loaded(4)));
    }

    /// LenovoLegionLinux was there when the app started and is unloaded while it runs: the readings
    /// and the command come back with the next look, without a restart.
    #[test]
    fn lll_may_go_while_the_app_runs() {
        use crate::data::sensors_module::Watch;
        let laptop = laptop(&G1);
        laptop.bind_lll();
        let mut m = with(&laptop, test(Verdict::Recognised, None, KernelCode::Ok));
        assert!(m.device.support.as_ref().unwrap().lll().bound());
        assert_eq!(state(&m), Some(State::Lll));
        assert_eq!((m.sensors_used(), m.sensors_load()), (None, None));
        laptop.unload_lll();
        let look = |m: &mut UiModel| {
            let mut watch = Watch::new(laptop.sysfs()).unwrap();
            let state = watch.look(laptop.sysfs(), std::time::Instant::now());
            m.apply_sensors(state.unwrap());
        };
        look(&mut m);
        assert_eq!(state(&m), Some(State::Loaded(4)));
        assert_eq!(section(&m), is(State::Loaded(4), true));
        assert!(m.sensors_load().is_some());
        laptop.unload_sensors_module();
        look(&mut m);
        assert_eq!(section(&m), Some(Section::TurnOn));
    }

    /// Turned on and not loaded: why, in the row and in the dialog, with the command that enrolls
    /// the key Secure Boot asks for; a module that crashed while it loaded is no reason to load it
    /// by hand.
    #[test]
    fn turned_on_and_not_loaded_says_why() {
        let laptop = FakeLaptop::new(MODEL);
        laptop.put(paths::SENSORS_OPT_IN, "legion_control_sensors\n");
        let mut m = with(&laptop, test(Verdict::Recognised, None, KernelCode::Ok));
        assert_eq!(state(&m), Some(State::NotLoaded(None)), "not looked up yet");
        let enroll = "sudo update-secureboot-policy --enroll-key";
        for (why, key) in [
            (NotLoaded::KeyNotEnrolled { command: enroll }, Some(enroll)),
            (NotLoaded::KeyPending, None),
            (NotLoaded::Installed, None),
        ] {
            m.sensors_not_loaded = Some(why.clone());
            let found = State::NotLoaded(Some(why.clone()));
            assert_eq!(found.key_command(), key);
            assert_eq!(found.text(), s::module_not_loaded(Some(&why), &SENSORS));
            // Nothing asked for a password when the app was installed on these models.
            assert!(!found.text().contains("installing"));
            assert_eq!(state(&m), Some(found.clone()));
            assert_eq!(section(&m), is(found, true));
        }
        assert!(
            State::NotLoaded(m.sensors_not_loaded.clone())
                .text()
                .contains("sudo modprobe legion_control_sensors")
        );
        // Its folder is there without a status: it crashed while it loaded (or loads right now).
        laptop.begin_sensors_module();
        let mut crashed = UiModel::of_sysfs(laptop.sysfs());
        crashed.sensors_not_loaded = Some(NotLoaded::Installed);
        assert_eq!(state(&crashed), Some(State::NotLoaded(None)));
        assert_eq!(state(&crashed).unwrap().text(), s::MODULE_NOT_LOADED());
        // Turned on, but this firmware is another one: said, with the command that turns it off.
        laptop.unload_sensors_module();
        let other = with(&laptop, test(Verdict::Different, None, KernelCode::Digest));
        assert_eq!(section(&other), Some(Section::Unknown { off: true }));
    }

    /// Loaded, whatever the test said or before it ran: how many readings the app shows, or why
    /// none; the first of these that holds.
    #[test]
    fn a_loaded_module_says_what_it_shows() {
        for (channels, readings) in [(&G1[..], 4), (&G0[..], 3), (&G2[..], 2)] {
            let m = UiModel::of_sysfs(laptop(channels).sysfs());
            assert_eq!(state(&m), Some(State::Loaded(readings)));
            assert_eq!(section(&m), is(State::Loaded(readings), true));
        }
        assert_eq!(State::Loaded(1).text(), "Loaded · 1 reading");
        assert_eq!(State::Loaded(4).text(), "Loaded · 4 readings");
        let laptop = laptop(&G2);
        let mut m = UiModel::of_sysfs(laptop.sysfs());
        // The kernel's own driver has the fans now: nothing is left to show.
        m.sensors.mainline_fans = true;
        assert_eq!(state(&m), Some(State::NothingToShow));
        m.sensors.lll_bound = true;
        assert_eq!(state(&m), Some(State::Lll));
        m.sensors.module.as_mut().unwrap().stopped = true;
        assert_eq!(state(&m), Some(State::Stopped));
        assert_eq!(section(&m), is(State::Stopped, true));
        // A firmware it does not know.
        laptop.bind_sensors_module(&[]);
        let m = with(&laptop, test(Verdict::Different, None, KernelCode::Digest));
        assert_eq!(section(&m), is(State::NothingToShow, true));
    }

    /// Nothing of it on the 82RG, whatever is there and whatever a service said, nor on another
    /// maker's laptop; on every other fake laptop nothing until it is loaded or turned on.
    #[test]
    fn nothing_is_said_where_the_module_is_not_for() {
        let ok = || test(Verdict::Recognised, None, KernelCode::Ok);
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let m = UiModel::of_sysfs(laptop.sysfs());
            assert_eq!((state(&m), section(&m)), (None, None), "{model}");
            laptop.bind_sensors_module(&G1);
            laptop.put(paths::SENSORS_OPT_IN, "legion_control_sensors\n");
            let m = with(&laptop, ok());
            let tested = m.device.support.as_ref().unwrap().module;
            assert_eq!(state(&m).is_none(), tested, "{model}");
            assert_eq!(section(&m).is_none(), tested, "{model}");
        }
        let other = laptop(&G1);
        other.put(paths::DMI_SYS_VENDOR, "Some Vendor\n");
        let m = with(&other, ok());
        assert_eq!((state(&m), section(&m)), (None, None));
    }

    /// The states the demo can show are the ones the dialog has.
    #[test]
    fn the_demo_shows_every_state() {
        let shown = |word: &str| {
            let mut m = demo::model(false);
            assert!(demo::sensors_module(&mut m, word), "{word}");
            m.firmware_test =
                FirmwareTestRun::Done(Arc::new(super::super::demo::firmware_test(&m)));
            section(&m)
        };
        let enroll = NotLoaded::KeyNotEnrolled {
            command: "sudo update-secureboot-policy --enroll-key",
        };
        let expected = [
            ("offered", Some(Section::TurnOn)),
            ("unknown", Some(UNKNOWN)),
            ("needs-linux-7", is(State::NeedsLinux7, false)),
            ("key", is(State::NotLoaded(Some(enroll)), true)),
            (
                "key-waits",
                is(State::NotLoaded(Some(NotLoaded::KeyPending)), true),
            ),
            ("on", is(State::Loaded(4), true)),
            ("nothing", is(State::NothingToShow, true)),
            ("stopped", is(State::Stopped, true)),
            ("lll", is(State::Lll, true)),
            ("lll-loaded", is(State::LllLoaded, false)),
        ];
        assert_eq!(expected.each_ref().map(|e| e.0), demo::SENSORS_STATES);
        for (word, section) in expected {
            assert_eq!(shown(word), section, "{word}");
        }
        assert!(!demo::sensors_module(&mut demo::model(false), "nope"));
        // The reference laptop has none of it.
        let mut m = demo::model(false);
        let test = super::super::demo::firmware_test(&m);
        assert_eq!(test.kernel, None);
        m.firmware_test = FirmwareTestRun::Done(Arc::new(test));
        assert_eq!((state(&m), section(&m)), (None, None));
    }

    /// The commands are those of `legion-control-sensors`, which the package and `install.sh` put
    /// in place.
    #[test]
    fn the_commands_are_the_ones_the_package_has() {
        let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let command =
            std::fs::read_to_string(format!("{repo}/packaging/deb/legion-control-sensors"))
                .unwrap();
        for ours in [ENABLE, DISABLE] {
            let action = ours
                .strip_prefix("sudo legion-control-sensors ")
                .expect("the command");
            assert!(command.contains(&format!("\n  {action})\n")), "{action}");
            assert!(command.contains(&format!("#   {ours}")), "{ours}");
        }
    }
}
