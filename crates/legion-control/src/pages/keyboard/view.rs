//! What the page shows, derived from the shared [`UiModel`] and the static hardware profile of
//! the machine. Pure functions, so the decisions (what is changeable, what is missing and why,
//! which sections exist on this model) are unit-tested without GTK.

use legion_control_core::{Capabilities, Feature, profile::HardwareProfile, read};

use super::{
    demo, strings,
    usb::{Controller, Found},
};
use crate::{data::UiModel, strings as app};

/// The hardware profile of the running machine (`legion_control_core::profile`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Profile {
    /// Live mode, the DMI machine type has not been read yet.
    Loading,
    Known(&'static HardwareProfile),
    /// A machine type without a profile: only what the kernel reports is shown.
    Unknown,
}

impl Profile {
    fn known(self) -> Option<&'static HardwareProfile> {
        match self {
            Self::Known(p) => Some(p),
            _ => None,
        }
    }
}

/// A switch backed by a daemon setter.
#[derive(Clone, Debug, PartialEq)]
pub struct Switch {
    pub value: Option<bool>,
    pub sensitive: bool,
    /// Why it cannot be used on this machine (the "Unavailable · …" caption).
    pub reason: Option<String>,
    /// Tooltip while the service is not running.
    pub tip: Option<&'static str>,
}

/// The white keyboard backlight.
#[derive(Clone, Debug, PartialEq)]
pub struct Backlight {
    /// Highest LED step (levels are 0..=max); `None` while neither the kernel nor the profile tell.
    pub max: Option<u32>,
    pub level: Option<u32>,
    pub sensitive: bool,
    pub reason: Option<String>,
    pub tip: Option<&'static str>,
}

/// What takes the place of an RGB lighting section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rgb {
    /// Profile or USB devices not read yet: nothing is shown.
    Pending,
    /// The model has a white backlight only (no RGB controller): its profile says so, or the USB
    /// devices have the keyboard's own controller alone and the kernel has a white backlight. The
    /// section is hidden, like every feature a model lacks; the System page's compatibility list
    /// gives the reason.
    NotOnThisModel,
    /// A known RGB controller, which this version does not control: the projects that list it.
    Found(Controller),
    /// The model has RGB, which this version does not control.
    Later,
    /// No profile for this machine type.
    UnknownModel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyboardView {
    pub subtitle: &'static str,
    pub fn_lock: Switch,
    pub backlight: Backlight,
    /// Firmware locks; `None` hides the row (the model's profile says it has no such lock).
    pub win_key_lock: Option<Switch>,
    pub touchpad_lock: Option<Switch>,
    pub rgb: Rgb,
}

/// Reason a daemon-backed control cannot be used, once capabilities are known: missing on this
/// machine (with the daemon's reason when it gave one), or present but unreadable.
fn reason(
    m: &UiModel,
    feature: Feature,
    caps_known: bool,
    available: bool,
    readable: bool,
) -> Option<String> {
    if !caps_known {
        return None;
    }
    if !available {
        return Some(
            m.unavailable(feature, None)
                .unwrap_or_else(|| app::unavailable_reason(read::CODE_NOT_ON_THIS_MODEL, "")),
        );
    }
    (!readable).then(|| app::VALUE_UNREADABLE().to_owned())
}

/// `usb`: what the USB devices tell about the keyboard's light, `None` until they were read.
pub fn derive(m: &UiModel, profile: Profile, usb: Option<Found>) -> KeyboardView {
    let editable = m.can_change();
    let tip = (!editable).then_some(app::SETTINGS_READ_ONLY());
    // Capabilities come from the daemon, or from the local sysfs reader while it does not run,
    // shortly after start-up. Until then nothing is reported as missing.
    let caps_known = m.demo || m.caps != Capabilities::default();
    let known = profile.known();

    // Fn Lock (ideapad `fn_lock` through the daemon).
    let (fn_available, fn_value) = if m.demo {
        (true, m.fn_lock().or(Some(demo::FN_LOCK)))
    } else {
        (m.caps.fn_lock, m.fn_lock())
    };
    let fn_reason = reason(
        m,
        Feature::FnLock,
        caps_known,
        fn_available,
        fn_value.is_some(),
    );
    let fn_lock = Switch {
        value: fn_value,
        sensitive: editable && caps_known && fn_available && fn_reason.is_none(),
        reason: fn_reason,
        tip,
    };

    // White backlight. The LED's step count from the kernel is what the daemon validates
    // against, so it wins; the profile's level count fills in while it is unknown.
    let profile_max = known
        .map(|p| u32::from(p.keyboard_backlight_levels.saturating_sub(1)))
        .filter(|&max| max > 0);
    let (bl_available, max, level) = if m.demo {
        let max = profile_max;
        let level = m.keyboard_backlight().or(max.map(demo::backlight_level));
        (max.is_some(), max, level)
    } else {
        let max = m.caps.keyboard_backlight_max.or(profile_max);
        (
            m.caps.keyboard_backlight_max.is_some(),
            max,
            m.keyboard_backlight(),
        )
    };
    let bl_reason = reason(
        m,
        Feature::KeyboardBacklight,
        caps_known,
        bl_available,
        level.is_some(),
    );
    let backlight = Backlight {
        max,
        level,
        sensitive: editable && caps_known && bl_available && bl_reason.is_none(),
        reason: bl_reason,
        tip,
    };

    // Firmware Win-key and touchpad locks (our kernel module through the daemon). Rows exist
    // where the profile has the lock, or where the daemon reports it on an unknown model.
    let lock = |feature: Feature, has: bool, cap: bool, value: Option<bool>| {
        let (available, value) = if m.demo {
            (true, value.or(Some(false)))
        } else {
            (cap, value)
        };
        let show = known.map_or(cap || m.demo, |_| has);
        show.then(|| {
            let why = reason(m, feature, caps_known, available, value.is_some());
            Switch {
                value,
                sensitive: editable && caps_known && available && why.is_none(),
                reason: why,
                tip,
            }
        })
    };
    let win_key_lock = lock(
        Feature::WinKeyLock,
        known.is_some_and(|p| p.has_win_key_lock),
        m.caps.win_key_lock,
        m.win_key_lock(),
    );
    let touchpad_lock = lock(
        Feature::TouchpadLock,
        known.is_some_and(|p| p.has_touchpad_lock),
        m.caps.touchpad_lock,
        m.touchpad_lock(),
    );

    // A controller found by its ids comes first, also against a profile (a model can come with
    // and without colours). The keyboard's own controller tells "white only" only together with
    // the kernel's white backlight.
    let white = bl_available;
    let rgb = match (profile, usb) {
        (Profile::Loading, _) | (_, None) => Rgb::Pending,
        (_, Some(Found::Rgb(controller))) => Rgb::Found(controller),
        // Until the kernel's LEDs are known.
        (_, Some(Found::KeyboardOnly)) if !caps_known => Rgb::Pending,
        (_, Some(Found::KeyboardOnly)) if white => Rgb::NotOnThisModel,
        (Profile::Known(p), _) if !p.has_rgb_keyboard => Rgb::NotOnThisModel,
        (Profile::Known(_), _) => Rgb::Later,
        (Profile::Unknown, _) => Rgb::UnknownModel,
    };

    KeyboardView {
        subtitle: match rgb {
            Rgb::NotOnThisModel => strings::SUBTITLE_NO_RGB(),
            _ => app::SUB_KEYBOARD(),
        },
        fn_lock,
        backlight,
        win_key_lock,
        touchpad_lock,
        rgb,
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::{Unavailable, profile::PROFILE_82RG};

    use legion_control_core::fake::FakeLaptop;

    use super::*;
    use crate::{
        data::{Command, Controller, ServiceStatus},
        pages::keyboard::usb::{self, Layout, Tools},
    };

    /// The 82RG's USB devices: the keyboard's own controller.
    const KEYBOARD_ONLY: Option<Found> = Some(Found::KeyboardOnly);
    const NOTHING: Option<Found> = Some(Found::Nothing);

    fn demo_model() -> UiModel {
        Controller::demo(false).with_model(Clone::clone)
    }

    /// A live model right after start-up: nothing heard from the daemon or sysfs yet.
    fn live_model() -> UiModel {
        let mut m = demo_model();
        m.demo = false;
        m.caps = Capabilities::default();
        m.settings = Default::default();
        m.service = ServiceStatus::Connecting;
        m
    }

    fn running(mut m: UiModel) -> UiModel {
        m.service = ServiceStatus::Running { version: None };
        m
    }

    #[test]
    fn demo_on_82rg() {
        let v = derive(&demo_model(), Profile::Known(&PROFILE_82RG), KEYBOARD_ONLY);
        assert_eq!(v.fn_lock.value, Some(true));
        assert!(v.fn_lock.sensitive && v.fn_lock.reason.is_none());
        // 82RG: three levels including Off, the demo's "Level 2" is the top one.
        assert_eq!((v.backlight.max, v.backlight.level), (Some(2), Some(2)));
        assert!(v.backlight.sensitive);
        let (win, tp) = (v.win_key_lock.unwrap(), v.touchpad_lock.unwrap());
        assert_eq!((win.value, tp.value), (Some(false), Some(false)));
        assert!(win.sensitive && tp.sensitive);
        assert_eq!(v.rgb, Rgb::NotOnThisModel);
        assert_eq!(v.subtitle, strings::SUBTITLE_NO_RGB());
    }

    #[test]
    fn demo_clicks_override_the_fixture() {
        let mut m = demo_model();
        m.pending.push(Command::SetKeyboardBacklight(0));
        m.settings.fn_lock = Some(false);
        let v = derive(&m, Profile::Known(&PROFILE_82RG), KEYBOARD_ONLY);
        assert_eq!(v.fn_lock.value, Some(false));
        assert_eq!(v.backlight.level, Some(0));
    }

    #[test]
    fn nothing_is_missing_before_capabilities_arrive() {
        let v = derive(&live_model(), Profile::Loading, None);
        assert_eq!(v.fn_lock.reason, None);
        assert_eq!(v.backlight.reason, None);
        assert!(!v.fn_lock.sensitive && !v.backlight.sensitive);
        assert_eq!(v.rgb, Rgb::Pending);
        assert!(v.win_key_lock.is_none() && v.touchpad_lock.is_none());
    }

    #[test]
    fn live_values_come_from_the_daemon() {
        let mut m = running(live_model());
        m.caps.model = "Legion 5 Pro 16ARH7H (82RG)".into();
        m.caps.fn_lock = true;
        m.caps.keyboard_backlight_max = Some(2);
        m.settings.fn_lock = Some(false);
        m.settings.keyboard_backlight = Some(0);
        let v = derive(&m, Profile::Known(&PROFILE_82RG), KEYBOARD_ONLY);
        assert_eq!(v.fn_lock.value, Some(false));
        assert!(v.fn_lock.sensitive && v.fn_lock.tip.is_none());
        assert_eq!((v.backlight.max, v.backlight.level), (Some(2), Some(0)));
        assert!(v.backlight.sensitive);

        // Firmware locks: shown on 82RG, live from the daemon.
        m.caps.win_key_lock = true;
        m.caps.touchpad_lock = true;
        m.settings.win_key_lock = Some(true);
        m.settings.touchpad_lock = Some(false);
        let v = derive(&m, Profile::Known(&PROFILE_82RG), KEYBOARD_ONLY);
        let (win, tp) = (v.win_key_lock.unwrap(), v.touchpad_lock.unwrap());
        assert_eq!((win.value, tp.value), (Some(true), Some(false)));
        assert!(win.sensitive && tp.sensitive && win.reason.is_none());
        // Pending click wins until the daemon answers.
        m.pending.push(Command::SetTouchpadLock(true));
        assert_eq!(
            derive(&m, Profile::Known(&PROFILE_82RG), KEYBOARD_ONLY)
                .touchpad_lock
                .unwrap()
                .value,
            Some(true)
        );
        m.pending.clear();

        // The kernel's LED step count wins over the profile.
        m.caps.keyboard_backlight_max = Some(3);
        assert_eq!(
            derive(&m, Profile::Known(&PROFILE_82RG), KEYBOARD_ONLY)
                .backlight
                .max,
            Some(3)
        );
    }

    #[test]
    fn missing_features_say_why() {
        let mut m = running(live_model());
        m.caps.model = "Some laptop".into();
        m.caps.unavailable.push(Unavailable {
            feature: Feature::KeyboardBacklight,
            value: None,
            reason: "no LED".into(),
            code: read::CODE_NO_KERNEL_INTERFACE.into(),
        });
        let v = derive(&m, Profile::Unknown, NOTHING);
        assert_eq!(
            v.fn_lock.reason.as_deref(),
            Some(app::unavailable_reason(read::CODE_NOT_ON_THIS_MODEL, "").as_str())
        );
        assert_eq!(
            v.backlight.reason.as_deref(),
            Some(app::unavailable_reason(read::CODE_NO_KERNEL_INTERFACE, "").as_str())
        );
        assert_eq!(v.backlight.max, None);
        assert!(!v.fn_lock.sensitive && !v.backlight.sensitive);
        assert_eq!(v.rgb, Rgb::UnknownModel);
        assert!(v.win_key_lock.is_none() && v.touchpad_lock.is_none());

        // Present but unreadable.
        m.caps.fn_lock = true;
        let v = derive(&m, Profile::Unknown, NOTHING);
        assert_eq!(v.fn_lock.reason.as_deref(), Some(app::VALUE_UNREADABLE()));
    }

    #[test]
    fn rgb_section_only_where_rgb_may_exist() {
        let m = demo_model();
        // 82RG: no RGB controller, the section is hidden.
        assert_eq!(
            derive(&m, Profile::Known(&PROFILE_82RG), KEYBOARD_ONLY).rgb,
            Rgb::NotOnThisModel
        );
        // A profiled model with RGB: "comes in a later version".
        let rgb: &'static HardwareProfile = Box::leak(Box::new(HardwareProfile {
            has_rgb_keyboard: true,
            ..PROFILE_82RG
        }));
        let v = derive(&m, Profile::Known(rgb), NOTHING);
        assert_eq!(v.rgb, Rgb::Later);
        assert_eq!(v.subtitle, app::SUB_KEYBOARD());
        // No profile: "not supported yet".
        assert_eq!(derive(&m, Profile::Unknown, NOTHING).rgb, Rgb::UnknownModel);
    }

    /// A known RGB controller, found by its USB ids, names the projects that list it, on any
    /// model; the keyboard's own controller hides the section only with a white backlight.
    #[test]
    fn the_rgb_controller_is_found_by_its_usb_ids() {
        let four_zone = usb::known(0xc975).unwrap();
        assert_eq!(
            (four_zone.layout, four_zone.tools),
            (Layout::FourZone, Tools::Both)
        );
        let m = demo_model();
        for profile in [
            Profile::Known(&PROFILE_82RG),
            Profile::Unknown,
            Profile::Known(Box::leak(Box::new(HardwareProfile {
                has_rgb_keyboard: true,
                ..PROFILE_82RG
            }))),
        ] {
            let v = derive(&m, profile, Some(Found::Rgb(four_zone)));
            assert_eq!(v.rgb, Rgb::Found(four_zone), "{profile:?}");
            assert_eq!(v.subtitle, app::SUB_KEYBOARD());
        }
        // Nothing before both are read.
        let v = derive(&m, Profile::Known(&PROFILE_82RG), None);
        assert_eq!(v.rgb, Rgb::Pending);
        let v = derive(&m, Profile::Loading, Some(Found::Rgb(four_zone)));
        assert_eq!(v.rgb, Rgb::Pending);

        // The tested laptop, as the app reads it: the keyboard's own controller and a white
        // backlight. No hint.
        let laptop = FakeLaptop::new("82rg");
        let mut tested = running(UiModel::of_sysfs(laptop.sysfs()));
        tested.demo = false;
        let found = usb::scan(laptop.sysfs());
        assert_eq!(found, Found::KeyboardOnly);
        let v = derive(&tested, Profile::Known(&PROFILE_82RG), Some(found));
        assert_eq!(v.rgb, Rgb::NotOnThisModel);
        assert_eq!(v.subtitle, strings::SUBTITLE_NO_RGB());
        // A model without a profile, the same devices: white only as well.
        assert_eq!(
            derive(&tested, Profile::Unknown, Some(found)).rgb,
            Rgb::NotOnThisModel
        );
        // The keyboard's controller without a white backlight tells nothing: as before.
        let mut no_led = tested.clone();
        no_led.caps.keyboard_backlight_max = None;
        assert_eq!(
            derive(&no_led, Profile::Unknown, Some(found)).rgb,
            Rgb::UnknownModel
        );
        assert_eq!(
            derive(&no_led, Profile::Known(&PROFILE_82RG), Some(found)).rgb,
            Rgb::NotOnThisModel,
            "its profile says so"
        );
        // Until the kernel's LEDs are known, nothing.
        assert_eq!(
            derive(&live_model(), Profile::Unknown, Some(found)).rgb,
            Rgb::Pending
        );
        // An RGB laptop of an untested model.
        laptop.put("/sys/bus/usb/devices/1-3/idVendor", "048d");
        laptop.put("/sys/bus/usb/devices/1-3/idProduct", "c965");
        let found = usb::scan(laptop.sysfs());
        assert_eq!(
            derive(&tested, Profile::Unknown, Some(found)).rgb,
            Rgb::Found(usb::known(0xc965).unwrap())
        );
    }

    #[test]
    fn read_only_while_the_service_is_down() {
        let mut m = demo_model();
        m.service = ServiceStatus::NotRunning {
            reason: "demo".into(),
        };
        let v = derive(&m, Profile::Known(&PROFILE_82RG), KEYBOARD_ONLY);
        assert!(!v.fn_lock.sensitive && !v.backlight.sensitive);
        assert_eq!(v.fn_lock.tip, Some(app::SETTINGS_READ_ONLY()));
        assert_eq!(
            v.fn_lock.reason, None,
            "the service being down is not a hardware reason"
        );
    }
}
