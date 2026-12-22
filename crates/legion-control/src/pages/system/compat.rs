//! The compatibility table: what the app can do on this laptop and why some things are missing.
//!
//! Two sources, kept apart on screen: features **detected** right now
//! (the daemon's [`Capabilities`], or the same sysfs checks while it is not running) and features
//! **known for the model** from the static [`HardwareProfile`], which only a configuration the
//! project tested has (`legion_control_core::support`). Nothing is hard-coded per model here.

use legion_control_core::{
    BatteryMode, Capabilities, Feature, GpuMode, ThermalMode, Unavailable,
    profile::HardwareProfile, support,
};

use super::strings as s;
use crate::{data::SensorsUsed, strings as shared};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    Supported,
    /// The model does not have it.
    NotOnModel,
    /// Should exist but the kernel interface is missing right now (driver not loaded, …).
    Unavailable,
    /// Not tested on this model.
    Unknown,
    /// A firmware setting the BIOS reports as on; shown read-only (CPU overclock on 82RG).
    EnabledInBios,
    /// Shown read-only because the user turned it on, after the firmware test or the sensors module
    /// recognised its code: not tested with this app on this model. Neutral, as "Not tested".
    Experimental,
}

impl Support {
    pub fn status(self) -> &'static str {
        match self {
            Support::Supported => s::ST_SUPPORTED(),
            Support::NotOnModel => s::ST_NOT_ON_MODEL(),
            Support::Unavailable => s::ST_UNAVAILABLE(),
            Support::Unknown => s::ST_UNKNOWN(),
            Support::EnabledInBios => s::ST_BIOS_ON(),
            Support::Experimental => s::ST_EXPERIMENTAL(),
        }
    }
}

/// The boost override the firmware adds with its CPU overclock on (`GZ 60`: CCF1 = CMSP + 200).
const BIOS_OC_BOOST_OVERRIDE_MHZ: u32 = 200;

/// Maximum boost the firmware reports with the BIOS's CPU overclock on, when the model has it.
pub fn bios_oc_boost_mhz(p: &HardwareProfile) -> Option<u32> {
    p.bios_reports_cpu_oc
        .then(|| p.cpu_max_boost_mhz + BIOS_OC_BOOST_OVERRIDE_MHZ)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub feature: &'static str,
    pub support: Support,
    pub reason: String,
}

fn row(feature: &'static str, support: Support, reason: impl Into<String>) -> Row {
    Row {
        feature,
        support,
        reason: reason.into(),
    }
}

/// Not tested on this model (or with this BIOS or graphics card) is no fault: "Not tested", in
/// neutral colours.
fn missing(caps: &Capabilities, feature: Feature) -> Support {
    let not_tested = caps
        .unavailable
        .iter()
        .any(|u| u.feature == feature && u.value.is_none() && untested(&u.code));
    if not_tested {
        Support::Unknown
    } else {
        Support::Unavailable
    }
}

/// The support list keeps it off because nobody tested it so: no fault.
fn untested(code: &str) -> bool {
    matches!(
        code,
        support::CODE_NOT_TESTED | support::CODE_OTHER_BIOS | support::CODE_OTHER_GPU
    )
}

/// The first of the service's entries for `feature` with one of `values`.
fn entry<'a>(
    caps: &'a Capabilities,
    feature: Feature,
    values: &[Option<&str>],
) -> Option<&'a Unavailable> {
    values.iter().find_map(|&value| {
        caps.unavailable
            .iter()
            .find(|u| u.feature == feature && u.value.as_deref() == value)
    })
}

/// What to say of a firmware feature that the service does not offer, without a reason of the
/// support list: `fallback`, unless the service's reason is one the app knows (`known`).
#[derive(Clone, Copy)]
struct Otherwise<'a> {
    fallback: (Support, &'a str),
    known: bool,
}

/// The app has words of its own for this code.
fn known_code(code: &str) -> bool {
    !shared::unavailable_reason(code, "").is_empty()
}

/// A firmware feature that the service offers (`what` it does) or not: then why, from the support
/// list's entry, else as `otherwise` says. Not tested is neutral and says that it stays off until
/// then.
fn offered_row(
    caps: &Capabilities,
    name: &'static str,
    offered: bool,
    what: &str,
    (feature, values): (Feature, &[Option<&str>]),
    otherwise: Otherwise<'_>,
) -> Row {
    if offered {
        return row(name, Support::Supported, what);
    }
    let usable = |u: &&Unavailable| {
        support::is_gate_code(&u.code) || (otherwise.known && known_code(&u.code))
    };
    let fallback = otherwise.fallback;
    match entry(caps, feature, values).filter(usable) {
        Some(u) if u.code == support::CODE_NOT_TESTED => {
            row(name, Support::Unknown, s::R_OFF_UNTIL_TESTED())
        }
        Some(u) => row(
            name,
            if untested(&u.code) {
                Support::Unknown
            } else {
                Support::Unavailable
            },
            capitalise(&shared::unavailable_reason(&u.code, &u.reason)),
        ),
        None => row(name, fallback.0, fallback.1),
    }
}

fn reason_for(caps: &Capabilities, feature: Feature, value: Option<&str>) -> String {
    caps.unavailable
        .iter()
        .find(|u| u.feature == feature && u.value.as_deref() == value)
        .map(|u| capitalise(&shared::unavailable_reason(&u.code, &u.reason)))
        .unwrap_or_else(|| capitalise(shared::NOT_SUPPORTED_HERE()))
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Features detected on the running system. `firmware_fans`: the kernel's firmware driver shows the
/// fan speeds (the Sensors card has them). `confirmed`: those readings are known to be right on
/// this machine type, so the Dashboard and the Performance page show them too
/// ([`support::Support::fan_readings_confirmed`]); the row says so, and that they were not tested
/// with this app. `lll`: the sensors of the LenovoLegionLinux module are read here
/// (`UiModel::lll_sensors`); the row says so, and that they were not tested with this app.
/// `experimental`: the user turned on the experimental fan speeds. `module`: what the read-only
/// sensors module gives (`UiModel::sensors_used`), as experimental too.
pub fn detected(
    caps: &Capabilities,
    firmware_fans: bool,
    confirmed: Option<&support::FanReadings>,
    lll: Option<&support::LllSensors>,
    experimental: bool,
    module: SensorsUsed,
) -> Vec<Row> {
    let mut rows = Vec::new();
    let module_temps = module.cpu_temp || module.gpu_temp;

    let modes: Vec<&str> = [
        ThermalMode::Quiet,
        ThermalMode::Balanced,
        ThermalMode::Performance,
    ]
    .into_iter()
    .filter(|m| caps.thermal_modes.contains(m))
    .map(shared::mode_name)
    .collect();
    rows.push(if modes.is_empty() {
        row(
            s::F_THERMAL(),
            missing(caps, Feature::ThermalMode),
            reason_for(caps, Feature::ThermalMode, None),
        )
    } else {
        row(s::F_THERMAL(), Support::Supported, s::r_thermal(&modes))
    });

    let battery: Vec<&str> = [
        BatteryMode::Normal,
        BatteryMode::Conservation,
        BatteryMode::Rapid,
    ]
    .into_iter()
    .filter(|m| caps.battery_modes.contains(m))
    .map(shared::battery_mode_name)
    .collect();
    rows.push(if battery.is_empty() {
        row(
            s::F_BATTERY(),
            missing(caps, Feature::BatteryMode),
            reason_for(caps, Feature::BatteryMode, None),
        )
    } else {
        row(s::F_BATTERY(), Support::Supported, s::r_battery(&battery))
    });

    rows.push(if caps.usb_charging {
        row(shared::USB_CHARGING(), Support::Supported, s::R_IDEAPAD())
    } else {
        row(
            shared::USB_CHARGING(),
            missing(caps, Feature::UsbCharging),
            reason_for(caps, Feature::UsbCharging, None),
        )
    });
    rows.push(if caps.fn_lock {
        row(shared::FN_LOCK(), Support::Supported, s::R_IDEAPAD())
    } else {
        row(
            shared::FN_LOCK(),
            missing(caps, Feature::FnLock),
            reason_for(caps, Feature::FnLock, None),
        )
    });
    rows.push(match caps.keyboard_backlight_max {
        Some(max) => row(
            shared::KBD_BACKLIGHT(),
            Support::Supported,
            s::r_backlight(max),
        ),
        None => row(
            shared::KBD_BACKLIGHT(),
            missing(caps, Feature::KeyboardBacklight),
            reason_for(caps, Feature::KeyboardBacklight, None),
        ),
    });
    if caps.fan_sensors {
        rows.push(row(s::F_SENSORS(), Support::Supported, s::R_SENSORS()));
    } else if lll.is_some() {
        // Read only, through another project's module; not tested with this app.
        rows.push(row(
            shared::lll_sensors(),
            Support::Supported,
            s::R_SENSORS_LLL(),
        ));
    } else if firmware_fans || module.count() > 0 {
        // Read only: our kernel module's EC sensors stay off. Where the readings are known to be
        // right, they are shown on the Dashboard and the Performance page too; not tested here.
        // Where the user turned them on as experimental, the same, and the row says so. The
        // sensors module gives fan speeds where that driver has none, and temperatures.
        let off = |name| {
            row(
                name,
                missing(caps, Feature::FanSensors),
                reason_for(caps, Feature::FanSensors, None),
            )
        };
        let through_module = |name| row(name, Support::Experimental, s::R_SENSORS_MODULE());
        let fans = |support, reason| row(s::F_FAN_SPEEDS(), support, reason);
        rows.push(if !module.fans.is_empty() {
            through_module(s::F_FAN_SPEEDS())
        } else if !firmware_fans {
            off(s::F_FAN_SPEEDS())
        } else if confirmed.is_some() {
            fans(Support::Supported, s::R_FAN_SPEEDS_UNTESTED())
        } else if experimental {
            fans(Support::Experimental, s::R_FAN_SPEEDS_EXPERIMENTAL())
        } else {
            fans(Support::Supported, s::R_FAN_SPEEDS_FIRMWARE())
        });
        rows.push(if module_temps {
            through_module(s::F_EC_TEMPS())
        } else {
            off(s::F_EC_TEMPS())
        });
    } else {
        rows.push(row(
            s::F_SENSORS(),
            missing(caps, Feature::FanSensors),
            reason_for(caps, Feature::FanSensors, None),
        ));
    }
    rows
}

/// The service's entries for the GPU modes: the mode's own, else the one for all of them.
const DGPU_ONLY: &[Option<&str>] = &[Some("dgpu"), None];
const HYBRID_AUTO: &[Option<&str>] = &[Some("auto"), None];
const IGPU_ONLY: &[Option<&str>] = &[Some("igpu-only"), None];
/// Custom mode's own entry, else the one of its limits.
const CUSTOM: [(Feature, &[Option<&str>]); 2] = [
    (Feature::ThermalMode, &[Some("custom")]),
    (Feature::CustomLimits, &[None]),
];
const ALL: &[Option<&str>] = &[None];

/// What Custom mode does: through lenovo-wmi-other only CPU limits, without a fan curve.
fn custom_what(caps: &Capabilities) -> &'static str {
    if caps.mainline_custom {
        s::R_CUSTOM_MAINLINE()
    } else {
        s::R_CUSTOM()
    }
}

/// Custom mode: offered, else the reason of its own entry or of its limits.
fn custom_row(caps: &Capabilities, what: &str, otherwise: Otherwise<'_>) -> Row {
    let offered = caps.thermal_modes.contains(&ThermalMode::Custom);
    let [own, limits] = CUSTOM;
    let key = if entry(caps, own.0, own.1).is_some() {
        own
    } else {
        limits
    };
    offered_row(caps, s::F_CUSTOM(), offered, what, key, otherwise)
}

/// Features known for the model from its hardware profile; without one (a configuration the
/// project did not test), the firmware features as the service offers or refuses them.
/// `has_dgpu`: the laptop has a discrete GPU, without which the GPU's rows mean nothing.
pub fn model(caps: &Capabilities, profile: Option<&HardwareProfile>, has_dgpu: bool) -> Vec<Row> {
    // This app has no RGB support, whatever the keyboard.
    let rgb = row(s::F_RGB(), Support::Unavailable, s::R_RGB());
    let Some(p) = profile else {
        // A driver that is missing right now has its own words too.
        let untested = Otherwise {
            fallback: (Support::Unknown, s::R_OFF_UNTIL_TESTED()),
            known: true,
        };
        let firmware =
            |name, offered, what, key| offered_row(caps, name, offered, what, key, untested);
        let mut rows = vec![
            custom_row(caps, custom_what(caps), untested),
            firmware(
                shared::FAN_CURVE(),
                caps.fan_curve.is_some(),
                s::R_FAN_CURVE(),
                (Feature::FanCurve, ALL),
            ),
            firmware(
                s::F_FULL_SPEED(),
                caps.fan_full_speed,
                s::R_FULL_SPEED(),
                (Feature::FanFullSpeed, ALL),
            ),
            firmware(
                s::F_WIN_LOCK(),
                caps.win_key_lock,
                "",
                (Feature::WinKeyLock, ALL),
            ),
            firmware(
                shared::TOUCHPAD_LOCK(),
                caps.touchpad_lock,
                "",
                (Feature::TouchpadLock, ALL),
            ),
            firmware(
                shared::DISPLAY_OVERDRIVE(),
                caps.panel_overdrive,
                s::R_OVERDRIVE(),
                (Feature::PanelOverdrive, ALL),
            ),
        ];
        if has_dgpu {
            rows.push(firmware(
                s::F_MUX(),
                caps.gpu_modes.contains(&GpuMode::Dgpu),
                s::R_MUX(),
                (Feature::GpuMode, DGPU_ONLY),
            ));
            let oc = caps.gpu_overclock.map(|oc| {
                // The service applies the offsets only on the full-power adapter.
                s::r_gpu_oc(oc.core_max_mhz, oc.memory_max_mhz, true)
            });
            rows.push(firmware(
                shared::GPU_OVERCLOCK(),
                oc.is_some(),
                oc.as_deref().unwrap_or_default(),
                (Feature::GpuOverclock, ALL),
            ));
        }
        rows.push(rgb);
        return rows;
    };
    let present = |has: bool, reason: &str, missing: &str| {
        if has {
            (Support::Unknown, reason.to_owned())
        } else {
            (Support::NotOnModel, missing.to_owned())
        }
    };
    // Firmware features: the model has them; whether they work right now depends on the kernel
    // module and the service (the capabilities), and the support list (this BIOS, a conflicting
    // module), whose reason the service gives. All were tested on the 82RG.
    // A driver that is missing right now: "not detected"; the support list's reasons
    // say what this laptop may not use.
    let not_detected = Otherwise {
        fallback: (Support::Unavailable, s::R_NOT_DETECTED()),
        known: false,
    };
    let firmware = |name: &'static str, has: bool, offered: bool, what: &str, key| {
        if has {
            offered_row(caps, name, offered, what, key, not_detected)
        } else {
            row(name, Support::NotOnModel, shared::NOT_SUPPORTED_HERE())
        }
    };
    let mut rows = Vec::new();

    if !p.custom_sliders.is_empty() {
        rows.push(custom_row(caps, custom_what(caps), not_detected));
    }
    if p.fan_curve.levels > 0 {
        rows.push(firmware(
            shared::FAN_CURVE(),
            true,
            caps.fan_curve.is_some(),
            s::R_FAN_CURVE(),
            (Feature::FanCurve, ALL),
        ));
        rows.push(firmware(
            s::F_FULL_SPEED(),
            true,
            caps.fan_full_speed,
            s::R_FULL_SPEED(),
            (Feature::FanFullSpeed, ALL),
        ));
    }
    // Firmware key locks: validated on the 82RG and set through the daemon, when it offers them.
    for (name, has, offered, feature) in [
        (
            s::F_WIN_LOCK(),
            p.has_win_key_lock,
            caps.win_key_lock,
            Feature::WinKeyLock,
        ),
        (
            shared::TOUCHPAD_LOCK(),
            p.has_touchpad_lock,
            caps.touchpad_lock,
            Feature::TouchpadLock,
        ),
    ] {
        rows.push(firmware(name, has, offered, "", (feature, ALL)));
    }
    let gpu = |mode| caps.gpu_modes.contains(&mode);
    rows.push(firmware(
        shared::DISPLAY_OVERDRIVE(),
        p.has_overdrive,
        caps.panel_overdrive,
        s::R_OVERDRIVE(),
        (Feature::PanelOverdrive, ALL),
    ));
    rows.push(firmware(
        s::F_MUX(),
        p.has_mux,
        gpu(GpuMode::Dgpu),
        s::R_MUX(),
        (Feature::GpuMode, DGPU_ONLY),
    ));
    rows.push(firmware(
        s::F_AUTO(),
        p.has_mux,
        // An older service may offer something else by that name.
        caps.gpu_auto_lock && gpu(GpuMode::Auto),
        s::R_AUTO(),
        (Feature::GpuMode, HYBRID_AUTO),
    ));
    rows.push(firmware(
        s::F_IGPU(),
        p.has_igpu_modes,
        gpu(GpuMode::IgpuOnly),
        s::R_IGPU(),
        (Feature::GpuMode, IGPU_ONLY),
    ));
    rows.push(match p.gpu_oc {
        Some(oc) => firmware(
            shared::GPU_OVERCLOCK(),
            true,
            caps.gpu_overclock.is_some(),
            &s::r_gpu_oc(oc.core_max_mhz, oc.memory_max_mhz, oc.needs_full_adapter),
            (Feature::GpuOverclock, ALL),
        ),
        None => row(
            shared::GPU_OVERCLOCK(),
            Support::NotOnModel,
            shared::NOT_SUPPORTED_HERE(),
        ),
    });
    rows.push(if p.bios_reports_cpu_oc {
        row(s::F_CPU_OC(), Support::EnabledInBios, s::R_CPU_OC())
    } else {
        row(s::F_CPU_OC(), Support::Unknown, s::R_UNKNOWN_MODEL())
    });
    rows.push(rgb);
    for (feature, has, missing) in [
        (s::F_EXTREME(), p.has_extreme_mode, s::R_EXTREME()),
        (s::F_DUST(), p.has_dust_cleaning, s::R_DUST()),
        (
            s::F_PANEL_MODES(),
            p.has_panel_esport_modes,
            s::R_PANEL_MODES(),
        ),
    ] {
        let (support, reason) = present(has, s::R_UNKNOWN_MODEL(), missing);
        rows.push(row(feature, support, reason));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use legion_control_core::profile::PROFILE_82RG;

    /// Nothing through the sensors module.
    const NONE: SensorsUsed = SensorsUsed {
        fans: crate::data::firmware_fans::FanSet::NONE,
        cpu_temp: false,
        gpu_temp: false,
    };

    #[test]
    fn builds_82rg_table() {
        let caps = super::super::demo::capabilities(&crate::data::demo::model(false));
        let detected = detected(&caps, false, None, None, false, NONE);
        assert!(detected.iter().all(|r| r.support == Support::Supported));
        assert_eq!(
            detected[0].reason,
            "Quiet, Balanced and Performance through platform_profile"
        );
        let model = model(&caps, Some(&PROFILE_82RG), true);
        let find = |f: &str| model.iter().find(|r| r.feature == f).unwrap().support;
        assert_eq!(find(s::F_RGB()), Support::Unavailable);
        assert_eq!(find(s::F_WIN_LOCK()), Support::Supported);
        assert_eq!(find(s::F_EXTREME()), Support::NotOnModel);
        for f in [
            shared::FAN_CURVE(),
            s::F_CUSTOM(),
            s::F_MUX(),
            s::F_AUTO(),
            shared::GPU_OVERCLOCK(),
        ] {
            assert_eq!(find(f), Support::Supported, "{f}");
        }
        let older = super::model(
            &Capabilities {
                gpu_auto_lock: false,
                ..caps.clone()
            },
            Some(&PROFILE_82RG),
            true,
        );
        let auto = older.iter().find(|r| r.feature == s::F_AUTO()).unwrap();
        assert_eq!(auto.support, Support::Unavailable);
        let none = super::model(&Capabilities::default(), Some(&PROFILE_82RG), true);
        let custom = none.iter().find(|r| r.feature == s::F_CUSTOM()).unwrap();
        assert_eq!(custom.support, Support::Unavailable);
        // The key locks too: from what the service offers, not from the profile.
        let lock = none.iter().find(|r| r.feature == s::F_WIN_LOCK()).unwrap();
        assert_eq!(lock.support, Support::Unavailable);
        assert_eq!(find(s::F_CPU_OC()), Support::EnabledInBios);
        assert_eq!(Support::EnabledInBios.status(), "Enabled in BIOS");
        assert_eq!(bios_oc_boost_mhz(&PROFILE_82RG), Some(5125));
        assert!(model.iter().any(|r| r.reason.contains("+150 MHz")));
    }

    #[test]
    fn reports_missing_driver() {
        let caps = Capabilities {
            unavailable: vec![legion_control_core::Unavailable {
                feature: Feature::FanSensors,
                value: None,
                reason: "x".into(),
                code: "driver-not-loaded".into(),
            }],
            ..Capabilities::default()
        };
        let rows = detected(&caps, false, None, None, false, NONE);
        let fans = rows.iter().find(|r| r.feature == s::F_SENSORS()).unwrap();
        assert_eq!(fans.support, Support::Unavailable);
        assert_eq!(fans.reason, "Kernel driver not loaded");
        // Not tested here: no fault.
        let mut untested = caps.clone();
        untested.unavailable[0].code = support::CODE_NOT_TESTED.into();
        let rows = detected(&untested, false, None, None, false, NONE);
        let fans = rows.iter().find(|r| r.feature == s::F_SENSORS()).unwrap();
        assert_eq!(fans.support, Support::Unknown);
        assert_eq!(fans.reason, "Not tested on this model");
        let untested = model(&caps, None, true);
        let rgb = untested.iter().filter(|r| r.feature == s::F_RGB());
        assert!(rgb.map(|r| r.support).eq([Support::Unavailable]));
        assert!(
            untested
                .iter()
                .filter(|r| r.feature != s::F_RGB())
                .all(|r| r.support == Support::Unknown && r.reason == s::R_OFF_UNTIL_TESTED())
        );
        assert_eq!(Support::Unknown.status(), "Not tested");
    }

    /// The rows of a fake laptop as the System page builds them, without the service.
    fn rows_of(laptop: &legion_control_core::fake::FakeLaptop) -> (Vec<Row>, Vec<Row>) {
        let sysfs = laptop.sysfs();
        let caps = sysfs.capabilities();
        let has_dgpu = crate::data::metrics::device_info(sysfs).has_dgpu;
        (
            detected(&caps, false, None, None, false, NONE),
            model(&caps, sysfs.support().profile, has_dgpu),
        )
    }

    fn find(rows: &[Row], feature: &str) -> Option<(Support, String)> {
        rows.iter()
            .find(|r| r.feature == feature)
            .map(|r| (r.support, r.reason.clone()))
    }

    /// What the service offers is supported and what the support list keeps off says why, in its
    /// own words: not "not detected", and not "stays off until it is tested" on the tested model.
    #[test]
    fn the_rows_follow_what_the_service_offers_and_why() {
        use legion_control_core::fake::FakeLaptop;
        let supported = |rows: &[Row], f: &str| {
            assert_eq!(find(rows, f).map(|r| r.0), Some(Support::Supported), "{f}");
        };
        let why = |rows: &[Row], f: &str, support: Support, reason: &str| {
            assert_eq!(find(rows, f), Some((support, reason.to_owned())), "{f}");
        };

        // Another graphics card: the module's switches work, the rest is not tested so.
        let (_, rows) = rows_of(&FakeLaptop::new("82rg-rtx3060"));
        for f in [
            shared::DISPLAY_OVERDRIVE(),
            s::F_WIN_LOCK(),
            shared::TOUCHPAD_LOCK(),
            s::F_FULL_SPEED(),
        ] {
            supported(&rows, f);
        }
        let other_gpu = "Tested with another graphics card only";
        for f in [
            s::F_CUSTOM(),
            shared::FAN_CURVE(),
            s::F_MUX(),
            shared::GPU_OVERCLOCK(),
        ] {
            why(&rows, f, Support::Unknown, other_gpu);
        }

        // Another BIOS: Custom and the curve say so, the GPU modes work.
        let (_, rows) = rows_of(&FakeLaptop::new("82rg-other-bios"));
        let other_bios = "Tested with another BIOS only";
        why(&rows, s::F_CUSTOM(), Support::Unknown, other_bios);
        why(&rows, shared::FAN_CURVE(), Support::Unknown, other_bios);
        supported(&rows, s::F_MUX());
        supported(&rows, s::F_FULL_SPEED());

        // The GPU gone from the bus: the switches work, dGPU only says why not.
        let (_, rows) = rows_of(&FakeLaptop::new("82rg-gpu-missing"));
        supported(&rows, shared::DISPLAY_OVERDRIVE());
        why(
            &rows,
            s::F_MUX(),
            Support::Unavailable,
            "The graphics card can’t be found",
        );

        // LenovoLegionLinux loaded on the tested laptop: nothing changes until it is bound.
        let laptop = FakeLaptop::new("82rg");
        laptop.put("/sys/module/legion_laptop/refcnt", "0\n");
        assert_eq!(rows_of(&laptop), rows_of(&FakeLaptop::new("82rg")));
        laptop.bind_lll();
        let (_, rows) = rows_of(&laptop);
        let conflict = "The LenovoLegionLinux module is in use";
        why(&rows, s::F_CUSTOM(), Support::Unavailable, conflict);
        why(&rows, shared::FAN_CURVE(), Support::Unavailable, conflict);
        why(&rows, s::F_MUX(), Support::Unavailable, conflict);
        // And where it holds GameZone's WMI device, no thermal mode, with that reason.
        let (detected, _) = rows_of(&FakeLaptop::new("lll-0.1.11-7.0"));
        why(
            &detected,
            s::F_THERMAL(),
            Support::Unavailable,
            "LenovoLegionLinux holds the GameZone interface in this start",
        );
        // Bound while the kernel has no GameZone handler for another reason: none either.
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.remove("/sys/class/platform-profile/platform-profile-0");
        laptop.remove("/sys/bus/wmi/devices/887B54E3-DDDC-4B2C-8B88-68A26A8835D0/driver");
        let (detected, _) = rows_of(&laptop);
        why(
            &detected,
            s::F_THERMAL(),
            Support::Unavailable,
            "Linux’s GameZone driver is missing while LenovoLegionLinux is in use",
        );

        // A reason the app has no words for (the service's own, in English) keeps the page's.
        let laptop = FakeLaptop::new("82rg");
        let mut caps = laptop.sysfs().capabilities();
        caps.gpu_modes.retain(|&m| m != GpuMode::IgpuOnly);
        caps.unavailable.push(Unavailable {
            feature: Feature::GpuMode,
            value: Some("igpu-only".into()),
            reason: "available after a restart".into(),
            code: legion_control_core::read::CODE_GPU_BOOT_AFTER_RESTART.into(),
        });
        let rows = model(&caps, laptop.sysfs().support().profile, true);
        why(
            &rows,
            s::F_IGPU(),
            Support::Unavailable,
            s::R_NOT_DETECTED(),
        );

        // An untested model: every firmware feature stays off until tested, neutrally.
        let (detected, rows) = rows_of(&FakeLaptop::new("82wm-linux-7.3"));
        for r in rows.iter().filter(|r| r.feature != s::F_RGB()) {
            assert_eq!(
                (r.support, r.reason.as_str()),
                (Support::Unknown, s::R_OFF_UNTIL_TESTED()),
                "{}",
                r.feature
            );
        }
        assert!(find(&rows, s::F_MUX()).is_some());
        assert_eq!(
            find(&detected, s::F_SENSORS()).map(|r| r.0),
            Some(Support::Unknown)
        );

        // Without a discrete GPU there is nothing to switch or overclock.
        let (_, rows) = rows_of(&FakeLaptop::new("no-dgpu"));
        assert_eq!(find(&rows, s::F_MUX()), None);
        assert_eq!(find(&rows, shared::GPU_OVERCLOCK()), None);
        assert!(find(&rows, shared::DISPLAY_OVERDRIVE()).is_some());

        // Custom through lenovo-wmi-other: CPU limits only, without a fan curve; the rest of our
        // module stays off until tested.
        let (_, rows) = rows_of(&FakeLaptop::new("mainline-tested"));
        why(
            &rows,
            s::F_CUSTOM(),
            Support::Supported,
            s::R_CUSTOM_MAINLINE(),
        );
        for f in [shared::FAN_CURVE(), s::F_FULL_SPEED()] {
            why(&rows, f, Support::Unknown, s::R_OFF_UNTIL_TESTED());
        }
        // With another BIOS it says so.
        let laptop = FakeLaptop::new("mainline-tested");
        laptop.put(legion_control_core::paths::DMI_BIOS_VERSION, "Q7CN99WW\n");
        let (_, rows) = rows_of(&laptop);
        why(&rows, s::F_CUSTOM(), Support::Unknown, other_bios);
    }

    /// Fan speeds of the kernel's firmware driver (Linux 7.0 and later) are shown on the Sensors
    /// card: the row says so, and keeps "Not tested" for the EC temperatures.
    #[test]
    fn firmware_fans_are_not_called_untested() {
        let laptop = legion_control_core::fake::FakeLaptop::new("82wm-linux-7.3");
        let caps = laptop.sysfs().capabilities();
        let rows = detected(&caps, true, None, None, false, NONE);
        assert_eq!(find(&rows, s::F_SENSORS()), None);
        assert_eq!(
            find(&rows, s::F_FAN_SPEEDS()),
            Some((Support::Supported, s::R_FAN_SPEEDS_FIRMWARE().to_owned()))
        );
        assert_eq!(
            find(&rows, s::F_EC_TEMPS()),
            Some((Support::Unknown, "Not tested on this model".to_owned()))
        );
        // Our module's sensors go first.
        let rows = detected(
            &super::super::demo::capabilities(&crate::data::demo::model(false)),
            true,
            None,
            None,
            false,
            NONE,
        );
        assert_eq!(
            find(&rows, s::F_SENSORS()).map(|r| r.0),
            Some(Support::Supported)
        );
        assert_eq!(find(&rows, s::F_FAN_SPEEDS()), None);
    }

    /// The row of the sensors through LenovoLegionLinux.
    const LLL_UNTESTED: &str = "Read-only: fan speeds and the GPU temperature on the Dashboard and \
         the Performance & cooling page, all of that module’s sensors under Sensors · not tested \
         with Legion Control on this model";
    /// The row of the fan speeds where their readings are known to be right.
    const FANS_UNTESTED: &str = "Read-only, through the kernel’s lenovo-wmi-other driver: see \
         Sensors, the Dashboard and the Performance & cooling page · not tested with Legion \
         Control on this model";

    /// Where the sensors through LenovoLegionLinux are read, one row says so, read-only and not
    /// tested with this app, in place of our module's (not tested there); our module's sensors,
    /// where it is used, go first.
    #[test]
    fn the_sensors_through_lenovo_legion_linux_are_read_only_and_untested() {
        use legion_control_core::fake::FakeLaptop;
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let caps = laptop.sysfs().capabilities();
        let support = laptop.sysfs().support();
        let lll = support.lll_sensors();
        assert!(lll.is_some());
        let rows = detected(&caps, false, None, lll, false, NONE);
        assert_eq!(
            find(&rows, shared::lll_sensors()),
            Some((Support::Supported, LLL_UNTESTED.to_owned()))
        );
        assert_eq!(find(&rows, s::F_SENSORS()), None);
        // Without them: our module's sensors, not tested here.
        let rows = detected(&caps, false, None, None, false, NONE);
        assert_eq!(find(&rows, shared::lll_sensors()), None);
        assert_eq!(
            find(&rows, s::F_SENSORS()),
            Some((Support::Unknown, "Not tested on this model".to_owned()))
        );
        let demo = super::super::demo::capabilities(&crate::data::demo::model(false));
        let rows = detected(&demo, false, None, lll, false, NONE);
        assert_eq!(find(&rows, shared::lll_sensors()), None);
        // Whatever the source of the data, the same text.
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.put(legion_control_core::paths::DMI_PRODUCT_NAME, "83Q7\n");
        laptop.put(legion_control_core::paths::DMI_BIOS_VERSION, "T2CN33WW\n");
        let support = laptop.sysfs().support();
        let rows = detected(&caps, false, None, support.lll_sensors(), false, NONE);
        let (_, reason) = find(&rows, shared::lll_sensors()).unwrap();
        assert_eq!(reason, LLL_UNTESTED);
        for (machine_type, bios) in [("83M0", "RGCN34WW"), ("83F3", "Q6CN79WW")] {
            let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
            laptop.put(legion_control_core::paths::DMI_PRODUCT_NAME, machine_type);
            laptop.put(legion_control_core::paths::DMI_BIOS_VERSION, bios);
            let support = laptop.sysfs().support();
            let rows = detected(&caps, false, None, support.lll_sensors(), false, NONE);
            let (_, reason) = find(&rows, shared::lll_sensors()).unwrap();
            assert_eq!(reason, LLL_UNTESTED);
        }
    }

    /// Where the fan readings of the machine type are known to be right, the row of the fan speeds
    /// says they are read-only and not tested with this app; everything else is as on the untested
    /// twin.
    #[test]
    fn confirmed_fan_readings_are_read_only_and_untested() {
        use legion_control_core::{fake::FakeLaptop, paths};
        let laptop = FakeLaptop::new("83nn-linux-7.2");
        let caps = laptop.sysfs().capabilities();
        let support = laptop.sysfs().support();
        let confirmed = support.fan_readings_confirmed();
        assert!(confirmed.is_some());
        let rows = detected(&caps, true, confirmed, None, false, NONE);
        assert_eq!(
            find(&rows, s::F_FAN_SPEEDS()),
            Some((Support::Supported, FANS_UNTESTED.to_owned()))
        );
        // The EC temperatures stay untested.
        assert_eq!(
            find(&rows, s::F_EC_TEMPS()),
            Some((Support::Unknown, "Not tested on this model".to_owned()))
        );
        // The 83KY's.
        let ky = FakeLaptop::new("83nn-linux-7.2");
        ky.put(paths::DMI_PRODUCT_NAME, "83KY");
        let support_ky = ky.sysfs().support();
        let rows_ky = detected(
            &caps,
            true,
            support_ky.fan_readings_confirmed(),
            None,
            false,
            NONE,
        );
        assert_eq!(
            find(&rows_ky, s::F_FAN_SPEEDS()),
            Some((Support::Supported, FANS_UNTESTED.to_owned()))
        );
        // Before the Sensors card has found the kernel's fans, and without them: as elsewhere.
        assert_eq!(
            detected(&caps, false, confirmed, None, false, NONE),
            detected(&caps, false, None, None, false, NONE)
        );
        // Every other row as on the untested twin, the model's rows too.
        let twin = FakeLaptop::new("83f5-linux-7.2");
        let twin_caps = twin.sysfs().capabilities();
        let others = |rows: Vec<Row>| -> Vec<Row> {
            rows.into_iter()
                .filter(|r| r.feature != s::F_FAN_SPEEDS())
                .collect()
        };
        assert_eq!(
            others(rows),
            others(detected(&twin_caps, true, None, None, false, NONE))
        );
        assert_eq!(
            model(&caps, support.profile, true),
            model(&twin_caps, twin.sysfs().support().profile, true)
        );
    }

    /// What the sensors module gives is experimental, read-only, and named as its own; what it does
    /// not give keeps its words, and so does every other row.
    #[test]
    fn the_sensors_module_has_its_own_words() {
        use crate::data::firmware_fans::FanSet;
        let laptop = legion_control_core::fake::FakeLaptop::new("83lu-linux-7.3");
        let caps = laptop.sysfs().capabilities();
        let fans = FanSet::NONE.with(1).with(2);
        let through = Some((
            Support::Experimental,
            "Read-only · experimental · through Legion Control’s sensors module".to_owned(),
        ));
        let untested = Some((Support::Unknown, "Not tested on this model".to_owned()));
        let rows = |firmware_fans, module| {
            let rows = detected(&caps, firmware_fans, None, None, false, module);
            assert_eq!(find(&rows, s::F_SENSORS()), None);
            (
                find(&rows, s::F_FAN_SPEEDS()),
                find(&rows, s::F_EC_TEMPS()),
                rows.len(),
            )
        };
        let all = SensorsUsed {
            fans,
            cpu_temp: true,
            gpu_temp: true,
        };
        let without = detected(&caps, false, None, None, false, NONE);
        assert_eq!(
            rows(false, all),
            (through.clone(), through.clone(), without.len() + 1)
        );
        let (speeds, temps, _) = rows(false, SensorsUsed { fans, ..NONE });
        assert_eq!((speeds, temps), (through.clone(), untested));
        // The fans from the kernel's own driver, the temperatures from the module.
        let temps_only = SensorsUsed {
            cpu_temp: true,
            ..NONE
        };
        let (speeds, temps, _) = rows(true, temps_only);
        let firmware = (Support::Supported, s::R_FAN_SPEEDS_FIRMWARE().to_owned());
        assert_eq!((speeds, temps), (Some(firmware), through));
        // Our full kernel module's sensors go first.
        let demo = super::super::demo::capabilities(&crate::data::demo::model(false));
        assert_eq!(
            detected(&demo, false, None, None, false, all),
            detected(&demo, false, None, None, false, NONE)
        );
    }

    /// Where the user turned on the experimental fan speeds, the row of the fan speeds says
    /// "Experimental", read-only; where the readings are confirmed, the row keeps its words; every
    /// other row is as without them.
    #[test]
    fn experimental_fan_speeds_have_their_own_words() {
        use legion_control_core::fake::FakeLaptop;
        let laptop = FakeLaptop::new("83f5-linux-7.2");
        let caps = laptop.sysfs().capabilities();
        let on = detected(&caps, true, None, None, true, NONE);
        let off = detected(&caps, true, None, None, false, NONE);
        assert_eq!(
            find(&on, s::F_FAN_SPEEDS()),
            Some((
                Support::Experimental,
                s::R_FAN_SPEEDS_EXPERIMENTAL().to_owned()
            ))
        );
        assert_eq!(Support::Experimental.status(), s::ST_EXPERIMENTAL());
        let others = |rows: Vec<Row>| -> Vec<Row> {
            rows.into_iter()
                .filter(|r| r.feature != s::F_FAN_SPEEDS())
                .collect()
        };
        assert_eq!(others(on), others(off));
        // Before the Sensors card has found the kernel's fans: as without.
        assert_eq!(
            detected(&caps, false, None, None, true, NONE),
            detected(&caps, false, None, None, false, NONE)
        );
        // Confirmed readings keep their words.
        let nn = FakeLaptop::new("83nn-linux-7.2");
        let caps = nn.sysfs().capabilities();
        let confirmed = nn.sysfs().support().fan_readings_confirmed();
        assert!(confirmed.is_some());
        let rows = detected(&caps, true, confirmed, None, true, NONE);
        assert_eq!(rows, detected(&caps, true, confirmed, None, false, NONE));
        assert_eq!(
            find(&rows, s::F_FAN_SPEEDS()),
            Some((Support::Supported, FANS_UNTESTED.to_owned()))
        );
    }
}
