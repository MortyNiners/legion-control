//! Which configurations the project tested, and what each of them may use.
//! The one list for the service, its GPU start-up helper and the app:
//! [`Sysfs::capabilities`] ends by removing what [`Support`] does not allow, each with a reason, so
//! the service and the app cannot differ.
//!
//! | Laptop | Mainline functions | Kernel module: sensors, key locks, overdrive, full speed | GPU modes, overclock | Custom, limits, fan curve |
//! |---|---|---|---|---|
//! | Verified (machine type, GPU and BIOS tested) | yes | yes | yes | yes |
//! | The same, another BIOS | yes | yes | yes | no |
//! | A tested machine type with another GPU (Basic) | yes | yes | no | no |
//! | A tested machine type, NVIDIA GPU not on the bus | yes | yes | only Hybrid | no |
//! | Tested by users, Basic | yes | no | no | no |
//! | Tested by its owner with the standard drivers (`MAINLINE_TESTED`, also Tested by users) | yes | no; lenovo-wmi-other's fan speeds per entry (app only) | per entry: Hybrid, Hybrid-Auto and iGPU only with its tested GPU, without the LenovoLegionLinux module; no dGPU only, no overclock | per entry: Custom and its CPU limits through lenovo-wmi-other with its tested GPU and BIOS, without the LenovoLegionLinux module; no GPU limits, no fan curve |
//! | Basic, fan readings confirmed by another project or person (`FAN_READINGS_CONFIRMED`) | yes | no; lenovo-wmi-other's fan speeds (app only, read only) | no | no |
//! | Basic, sensors confirmed by LenovoLegionLinux (`LLL_CONFIRMED`) | yes | no; that module's sensors (app only, read only, while it is bound and ours is not) | no | no |
//! | Basic, the sensors module turned on by its user (not in this list: `legion-control-sensors enable`; the module itself compares the firmware with those it knows, and refuses the tested machine types) | yes | no; that module's fan speeds, where lenovo-wmi-other shows none, and temperatures (app only, read only, experimental, while the LenovoLegionLinux module is not bound) | no | no |
//! | Basic, no fan speeds from a row above, the experimental fan speeds turned on in the app (not in this list: the user's choice per machine type, kept while the app's firmware test recognises the code of every fan call, with the BIOS and code it was turned on for, and while the LenovoLegionLinux module is not bound) | yes | no; lenovo-wmi-other's fan speeds (app only, read only, experimental) | no | no |
//!
//! "Tested by users" changes the words only; an entry of `MAINLINE_TESTED` adds what its owner
//! tested. A public confirmation of the fan readings by another project or person
//! ([`FAN_READINGS_CONFIRMED`]), or of the sensors of the LenovoLegionLinux module by that project
//! ([`LLL_CONFIRMED`]), shows those readings and changes nothing else, not the badge either.
//! While the LenovoLegionLinux module is bound to the laptop (not merely loaded,
//! [`crate::lll::Lll::bound`]), Custom and the fan curve stay off everywhere: both modules change
//! the same settings. So do the GPU modes, of the tested machine types and of an entry of
//! `MAINLINE_TESTED`: that module can move the MUX while the system runs.
//!
//! The files of the sensors module (`legion_control_sensors`) are read by the app alone, and only
//! where all of this holds: the laptop is a Lenovo whose machine type is not a tested one (there
//! its files are not even looked for); the LenovoLegionLinux module is not bound; the module's
//! `status` says `OK` for a firmware and not `stopped`; and the module is still the load whose
//! `status` was read (the inode of its folder below `/sys/module`). A fan is read only while
//! lenovo-wmi-other shows none, and the GPU's temperature only while the GPU is awake. Like the
//! experimental fan speeds, it changes nothing in this list.
//!
//! [`of`] reads only DMI, the PCI ids the kernel caches, the list of loaded modules and which
//! devices the LenovoLegionLinux module's drivers hold (links, [`crate::lll`]): it calls no
//! firmware, never wakes the NVIDIA GPU and works before udev. An unreadable or unknown value
//! always means less.

use std::time::Duration;

use crate::lll::{self, Lll};
use crate::model::{Capabilities, CustomLimit, Feature, GpuMode, ThermalMode, Unavailable};
use crate::paths;
use crate::profile::{HardwareProfile, PROFILE_82RG};
use crate::read::{self, Sysfs, read_trimmed};

/// How far the project and its users tested this laptop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelStatus {
    /// The project tested this machine type with this graphics card.
    Verified,
    /// Enough users reported that thermal and charging modes work. "Tested by users" changes the
    /// words only; an entry of `MAINLINE_TESTED` adds what its owner tested.
    UserTested,
    Basic,
}

/// Which line of the status table a laptop is on: what the app says about it (the System page's
/// "Machine type" row, the Dashboard's notice, the model report).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    /// Machine type, graphics card and BIOS tested by the project.
    Verified,
    /// A tested machine type and graphics card with another BIOS: Custom stays off. Holds the
    /// BIOS it was tested with.
    OtherBios(&'static str),
    /// A tested machine type with another graphics card: Basic.
    OtherGpu,
    /// A tested machine type whose NVIDIA graphics card is not on the PCI bus right now.
    GpuNotFound,
    /// Enough users reported that thermal and charging modes work. "Tested by users" changes the
    /// words only; an entry of `MAINLINE_TESTED` adds what its owner tested.
    UserTested,
    /// Not tested: only the standard Linux drivers are used.
    NotTested,
}

impl Case {
    /// The stable word of the model report.
    pub fn code(self) -> &'static str {
        match self {
            Case::Verified => "verified",
            Case::OtherBios(_) => "other-bios",
            Case::OtherGpu => "other-gpu",
            Case::GpuNotFound => "gpu-not-found",
            Case::UserTested => "user-tested",
            Case::NotTested => "not-tested",
        }
    }
}

/// What may be done with the GPU modes and clock offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuControl {
    None,
    /// Hybrid only, so a stored Hybrid-Auto or a pending dGPU-only change can still be taken back.
    OnlyHybrid,
    /// Every mode, and the clock offsets.
    Full,
    /// Hybrid, Hybrid-Auto and iGPU only, which need no firmware call: no dGPU only (there is no
    /// MUX without our kernel module), no clock offsets. Only on a machine type of
    /// `MAINLINE_TESTED` whose owner tested them, with its tested GPU.
    WithoutMux,
}

/// A configuration the project tested itself.
struct TestedModel {
    /// DMI `product_name`.
    machine_type: &'static str,
    /// PCI vendor and device id of its discrete GPU.
    dgpu: (u16, u16),
    /// The BIOS versions Custom mode was tested with.
    bios: &'static [&'static str],
    profile: &'static HardwareProfile,
}

/// The tested configurations. The kernel module's DMI allowlist (`kernel/legion_control_wmi.c`),
/// `scripts/install.sh` and the Debian package's postinst list the same machine types; a test
/// keeps them equal.
const TESTED: &[TestedModel] = &[TestedModel {
    machine_type: "82RG",
    // RTX 3070 Ti Laptop GPU.
    dgpu: (0x10de, 0x24e0),
    bios: &["JUCN68WW"],
    profile: &PROFILE_82RG,
}];

/// Machine types with enough user reports: at least two GitHub accounts each for thermal and
/// charging modes. Empty in the first beta; it changes only with a new version of the app.
const USER_TESTED: &[&str] = &[];

/// A machine type whose owner tested functions through the mainline drivers alone, without a
/// kernel module of ours. Every function is off unless its field
/// turns it on.
#[derive(Debug, PartialEq, Eq)]
pub struct MainlineModel {
    /// DMI `product_name`; never one of `TESTED`.
    pub(crate) machine_type: &'static str,
    /// The fan speeds of lenovo-wmi-other's hwmon device may be shown on the Dashboard and the
    /// Performance page. Only the app reads them; the service offers nothing new for them.
    pub(crate) fan_speeds: bool,
    /// PCI vendor and device id of the discrete GPU its owner tested with.
    pub(crate) dgpu: (u16, u16),
    /// Hybrid, Hybrid-Auto and iGPU only without our module's MUX ([`GpuControl::WithoutMux`]),
    /// with that GPU; NVIDIA only.
    pub(crate) gpu_modes: bool,
    /// Custom mode and these CPU limits through lenovo-wmi-other, with that GPU; `None`: off.
    pub(crate) custom: Option<MainlineCustom>,
}

/// What the owner of a machine type of `MAINLINE_TESTED` tested of Custom mode.
#[derive(Debug, PartialEq, Eq)]
pub struct MainlineCustom {
    /// The BIOS versions Custom was tested with (not empty).
    pub(crate) bios: &'static [&'static str],
    /// The limits whose setting, unit and effect the owner confirmed: CPU limits only
    /// ([`CustomLimit::mainline_attribute`]).
    pub(crate) limits: &'static [CustomLimit],
}

/// Machine types whose owner tested functions through the mainline drivers. Empty until a real
/// owner tested a model. Each entry names its owner's report (an issue link) in a comment, and is
/// in [`USER_TESTED`] too (tests).
const MAINLINE_TESTED: &[MainlineModel] = &[];

/// The entry of a Lenovo machine type in [`MAINLINE_TESTED`]. Only in a build with the fake
/// laptops, and only on a fake tree, the fake laptops' entries count as well
/// (`fake::MAINLINE_TESTED`): a shipped program never has them, and a live system never sees them.
fn mainline_model(sysfs: &Sysfs, machine_type: &str) -> Option<&'static MainlineModel> {
    let find =
        |list: &'static [MainlineModel]| list.iter().find(|m| m.machine_type == machine_type);
    if let Some(model) = find(MAINLINE_TESTED) {
        return Some(model);
    }
    #[cfg(any(test, feature = "fake-laptops"))]
    if !sysfs.is_live() {
        return find(crate::fake::MAINLINE_TESTED);
    }
    // The tree is needed only to tell a fake one.
    let _ = sysfs;
    None
}

/// A machine type whose fan readings through lenovo-wmi-other's hwmon device (Linux 7.0 and
/// newer) another project or person confirmed in public: they follow what the fans do. The app
/// shows them on the Dashboard and the Performance page too, read only
/// ([`Support::firmware_fans`]). Nothing else changes: the status and the badge stay those of an
/// untested model (a confirmation elsewhere is not "Tested by users"), the service offers nothing
/// new, and `fanN_target` is never written.
#[derive(Debug, PartialEq, Eq)]
pub struct FanReadings {
    /// DMI `product_name`; never one of `TESTED` or `MAINLINE_TESTED`.
    pub(crate) machine_type: &'static str,
    /// Who confirmed them: a project or a person, by the name they publish under.
    pub by: &'static str,
    /// Where, in a few characters that need no translation; the entry's comment has the link.
    pub source: &'static str,
}

/// Machine types whose fan readings of lenovo-wmi-other another project or person confirmed in
/// public, credited as facts. Each entry's comment has the link, the BIOS and the kernel of the
/// confirmation. A confirmation of `fanN_target` would count for nothing here: it is never written.
const FAN_READINGS_CONFIRMED: &[FanReadings] = &[
    // Legion Y7000P IRX10. Its owner ran a game for about 10 minutes: fan1 and fan2 of
    // lenovo_wmi_other went from 1700/1700 RPM at idle to 2300/2500 RPM under load (min 1700,
    // max 5300, div 100 in the attached `sensors` output), while LenovoLegionLinux's own EC
    // readings stayed where they were (AXFOX in LenovoLegionLinux issue #506,
    // https://github.com/johnfanv2/LenovoLegionLinux/issues/506#issuecomment-5871509977; the idle
    // readings and the dmesg with 83NN and the BIOS in #issuecomment-5870963484). LenovoLegionLinux
    // records it in its docs/FEATURES_AND_TESTING.md, "Legion Y7000P IRX10 (83NN, S9CN)".
    // BIOS S9CN19WW. Kernel not stated; 7.0 or newer, which has this hwmon device (another 83NN
    // owner in the same issue ran 7.1.8 and 7.2.2). fanN_target was not tested.
    FanReadings {
        machine_type: "83NN",
        by: "LenovoLegionLinux",
        source: "GitHub #506",
    },
    // Legion 7 16IAX10. Kurt Borja wrote 3550 to fan1_target and fan2_target of the series that
    // added this hwmon device (v9) on his 83KY; fan1_input and fan2_input then read 3500/3500 and
    // the fans reached about the speed he asked for, https://lkml.iu.edu/2601.1/09306.html. His
    // Tested-by on v10 7/7, https://lkml.iu.edu/hypermail/linux/kernel/2601.2/02701.html, went
    // with v11 into the mainline commit 51ed34282f63, first in Linux 7.0,
    // https://github.com/torvalds/linux/commit/51ed34282f63fab5b3996477cc56135eb4de5284. Fans 1
    // and 2 only on that SKU, with a fan test range of 1700 to 5700 RPM,
    // https://lkml.iu.edu/hypermail/linux/kernel/2601.2/06566.html. BIOS not stated; kernel: the
    // series' v9 and v10 on a base not stated (v11 is the one merged in 7.0). fanN_target failed
    // on v9 (-EIO, read back 0), which v10 fixed,
    // https://lkml.iu.edu/hypermail/linux/kernel/2601.2/06138.html; going back to automatic (0)
    // was not tested on the 83KY.
    FanReadings {
        machine_type: "83KY",
        by: "Kurt Borja",
        source: "LKML",
    },
];

/// The confirmation of the fan readings of a Lenovo machine type, if there is one.
fn confirmed_fan_readings(machine_type: &str) -> Option<&'static FanReadings> {
    FAN_READINGS_CONFIRMED
        .iter()
        .find(|m| m.machine_type == machine_type)
}

/// How the LenovoLegionLinux module reads a machine type's sensors, by the configuration its BIOS
/// selects there (`access_method_temperature` and `access_method_fanspeed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LllAccess {
    /// From the embedded controller's memory: no firmware call.
    Ec,
    /// Through WMI methods: each reading is a firmware call.
    Wmi,
}

impl LllAccess {
    /// How often the app reads each of the module's sensor files at most.
    pub fn every(self) -> Duration {
        match self {
            Self::Ec => Duration::from_secs(1),
            Self::Wmi => Duration::from_secs(5),
        }
    }
}

/// A machine type whose sensors through the LenovoLegionLinux module (its hwmon device
/// `legion_hwmon`) that project confirmed in its documentation or its issues. The app reads them
/// there, read only, and shows them on the Dashboard and the Performance page as "Sensors through
/// LenovoLegionLinux" ([`Support::lll_sensors`]): only while that
/// module is bound and ours is not, without `force`, and only its temperatures and fan speeds
/// ([`crate::lll::is_sensor_file`]). Nothing else changes: the status and the badge stay those of
/// an untested model, the service offers nothing new, and nothing of that module is written.
#[derive(Debug, PartialEq, Eq)]
pub struct LllSensors {
    /// DMI `product_name`; never one of `TESTED`, `MAINLINE_TESTED` or `FAN_READINGS_CONFIRMED`.
    pub(crate) machine_type: &'static str,
    /// The first four characters of the BIOS versions by which the module picks the configuration
    /// that was confirmed: with another BIOS family it may read elsewhere.
    pub(crate) bios_prefix: &'static str,
    pub access: LllAccess,
    /// How many of its fans the Dashboard and the Performance page show, the first ones by number:
    /// 1 or 2. Fewer than two where the source says that the second one reads another fan's speed.
    pub fans: usize,
    pub source: LllSource,
}

/// Where a confirmation of [`LLL_CONFIRMED`] is, in a few characters that need no translation; the
/// entry's comment has the link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LllSource {
    /// That project confirms them: in its documentation, or in an issue its documentation names.
    Project(&'static str),
    /// An owner of the laptop reported them in an issue of that project, whose own documentation
    /// does not confirm them yet: the System page credits the owner, not the project.
    Owner(&'static str),
}

impl LllSource {
    /// Where, as the System page names it.
    pub fn place(self) -> &'static str {
        match self {
            Self::Project(place) | Self::Owner(place) => place,
        }
    }
}

/// Where the documentation of LenovoLegionLinux v0.1.11 lists the sensors of the model.
const LLL_MODELS_DOC: &str = "compatible-models.md";
/// Where its notes of the tests, v0.1.11, tell how they were checked.
const LLL_TESTING_DOC: &str = "FEATURES_AND_TESTING.md";

/// Machine types whose sensors through the LenovoLegionLinux module that project confirmed, credited
/// as facts. Each entry's comment has the link, what was shown and where the module reads them
/// there, from its `kernel_module/legion-laptop.c` at v0.1.11 (`C` below,
/// https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/kernel_module/legion-laptop.c): the
/// embedded controller's memory (EC, cached 1 s) or WMI methods (each reading a firmware call,
/// cached 5 s, the GPU temperature only while the GPU is awake). Every entry was looked for a
/// report that contradicts it before it was kept; "weak" marks one whose evidence is thin, and says
/// why.
const LLL_CONFIRMED: &[LllSensors] = &[
    // Legion Slim 5 16AHP9, BIOS NRCN (tested with NRCN20WW). Both fans went from 3500 to about
    // 5000 RPM in a full-speed test, read with `sensors` (temperatures not named); LenovoLegionLinux
    // 0.0.34 with a fix, Debian's kernel 6.12.111,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L25-L27;
    // compatible-models.md L6 lists the sensors. WMI: `model_nrcn`, C L2518-L2519 (which way the
    // build of the test read them is not said).
    LllSensors {
        machine_type: "83DH",
        bios_prefix: "NRCN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion 5 Pro 16ACH6H, BIOS GKCN (GKCN58WW). Listed with sensors, fan curve and power profile,
    // confirmed on two laptops, kernel not said,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/compatible-models.md?plain=1#L9.
    // Weak: that line, no issue. EC: GKCN selects `model_v0` (C L3770), C L770-L771.
    LllSensors {
        machine_type: "82JQ",
        bios_prefix: "GKCN",
        access: LllAccess::Ec,
        fans: 2,
        source: LllSource::Project(LLL_MODELS_DOC),
    },
    // Legion 5 15ACH6H, BIOS GKCN (GKCN65WW). `legion_hwmon` checked: CPU, GPU and IC
    // temperatures and both fans, with the GKCN configuration; kernel 7.2.9-1-cachyos, the module
    // built from its main branch,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L1632-L1640.
    // EC: `model_v0`, C L770-L771.
    LllSensors {
        machine_type: "82JU",
        bios_prefix: "GKCN",
        access: LllAccess::Ec,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion 5 15ITH6H, BIOS H1CN (H1CN49WW, H1CN58WW). Listed with sensors, fan curve and power
    // profile, kernel not said,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/compatible-models.md?plain=1#L13.
    // Weak: that line only. EC: `model_h1cn_8227`, chosen for the 82JH by name (C L3840), C
    // L804-L805.
    LllSensors {
        machine_type: "82JH",
        bios_prefix: "H1CN",
        access: LllAccess::Ec,
        fans: 2,
        source: LllSource::Project(LLL_MODELS_DOC),
    },
    // Legion Y7000 2021, BIOS H1CN (H1CN49WW). With the module's fix, on Linux 7.3.4,
    // `legion_hwmon` shows fan and temperature readings; the GPU temperature reads 0 while the GPU
    // sleeps and follows nvidia-smi once it is awake,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L717-L727
    // (on 6.18.63 the same file records only that the probe succeeds); compatible-models.md L14
    // lists the sensors. EC: `model_h1cn_8227` (C L3852), C L804-L805.
    LllSensors {
        machine_type: "82JK",
        bios_prefix: "H1CN",
        access: LllAccess::Ec,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion 7 16ARHA7, BIOS K9CN (K9CN38WW, K9CN46WW). Sensors listed as confirmed, kernel not
    // said, https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/compatible-models.md?plain=1#L18;
    // its known-issues.md L13 says that the fan-curve failure of K9CN46WW leaves the sensors alone.
    // Weak: no reading was posted. EC: `model_k9cn`, C L1703-L1704.
    LllSensors {
        machine_type: "82UH",
        bios_prefix: "K9CN",
        access: LllAccess::Ec,
        fans: 2,
        source: LllSource::Project(LLL_MODELS_DOC),
    },
    // Legion Pro 5 16ARX8, BIOS LPCN (LPCN59WW). Checked through the module: in its Custom mode the
    // fans settled at 1900 and 1800 RPM at 51 °C, as the table of level 2 says; kernel 7.2.9, module
    // at dfb9d06,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L1835-L1843;
    // compatible-models.md L25 lists the sensors. WMI: `model_lpcn`, C L1592-L1593.
    LllSensors {
        machine_type: "82WM",
        bios_prefix: "LPCN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion 7 16IAX7, BIOS K1CN (K1CN48WW). Listed with sensors, fan curve and power profile,
    // kernel not said,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/compatible-models.md?plain=1#L28.
    // Weak: that line only. WMI: `model_k1cn`, C L1395-L1396.
    LllSensors {
        machine_type: "82TD",
        bios_prefix: "K1CN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_MODELS_DOC),
    },
    // Legion Pro 5 16IRX8, BIOS KWCN (KWCN54WW). Measured on Linux through the module's hwmon
    // device: 4400 and 4600 RPM at level 9, 5400 and 5400 RPM at level 10; kernel not said,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L83-L87;
    // compatible-models.md L30 lists the sensors. WMI: `model_kwcn`, C L1049-L1050. The Pro 7
    // 16IRX8H shares the BIOS family; its machine type is not said, so it is not listed.
    LllSensors {
        machine_type: "82WK",
        bios_prefix: "KWCN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion Pro 7 16IAX10H, BIOS Q7CN (Q7CN78WW). Its documentation lists the sensors, the third
    // fan included,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/compatible-models.md?plain=1#L31;
    // its notes of the tests have Verify steps, marked verified on Q7CN78WW with Linux 7.2.7, that
    // include `sensors` showing the temperatures and fan speeds of `legion_hwmon`,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L259-L264,
    // and fans 1 to 3 settle on the levels of their tables and stop at 0 RPM when idle (L189-L194).
    // WMI: `model_q7cn`, C L3251-L3252.
    LllSensors {
        machine_type: "83F5",
        bios_prefix: "Q7CN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion 5 16IAX10, BIOS Q6CN (Q6CN32WW, Q6CN79WW). CPU and GPU temperatures and fan speeds
    // read through WMI agree with the ACPI path, checked again after reloads and a BIOS update
    // (L408-L415); the EC's own bytes are no use on this laptop; Ubuntu 26.04, kernel 7.0.0-30 and
    // -31,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L371-L376.
    // WMI: `model_q6cn`, chosen for the 83NX by name (C L4365), C L2708-L2709.
    LllSensors {
        machine_type: "83NX",
        bios_prefix: "Q6CN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion 5 15AHP10, BIOS RGCN (tested with RGCN34WW). Its documentation says that the runtime
    // validation is in progress (compatible-models.md L36), so the credit is the owner's: in the
    // issue, an owner with the RGCN configuration posted 53 °C for CPU and GPU and 2300 RPM for
    // both fans from `legion_hwmon` and called the check a success, without comparing them with
    // another tool; kernel not said,
    // https://github.com/johnfanv2/LenovoLegionLinux/issues/373#issuecomment-5800719419. WMI:
    // `model_rgcn`, C L3437-L3438.
    LllSensors {
        machine_type: "83M0",
        bios_prefix: "RGCN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Owner("GitHub #373"),
    },
    // Legion Pro 5 16IAX10, BIOS Q6CN (Q6CN79WW). Its documentation says that the runtime
    // validation is in progress (compatible-models.md L37), so the credit is the owner's: in the
    // issue, an owner with the final 83F3 configuration found the temperatures of `legion_hwmon`
    // within about 1 °C of coretemp under load and the fans in agreement with lenovo_wmi_other and
    // the module's WMI readings; `fan1_max` reads 10000; Fedora 44 live, kernel 7.2.5-200.fc44, the
    // module built from main at f71f088,
    // https://github.com/johnfanv2/LenovoLegionLinux/issues/471#issuecomment-5764791435. WMI:
    // `model_q6cn_f3`, C L2873-L2874.
    LllSensors {
        machine_type: "83F3",
        bios_prefix: "Q6CN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Owner("GitHub #471"),
    },
    // Legion 5 15IAX10, BIOS S2CN (S2CN26WW). Checked on an 83N2 with Linux 7.3.5 (CachyOS): CPU
    // temperature and fan speeds through WMI; `temp2_input` has a value only for about 20 s after
    // something asked the GPU; the fans went from 2300 to 3000 RPM in a test of the curve,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L541-L564.
    // WMI: `model_s2cn`, C L2951-L2952; that configuration is not tied to the 83N2's name (the 83F0
    // shares it), so only the 83N2 is listed.
    LllSensors {
        machine_type: "83N2",
        bios_prefix: "S2CN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // LOQ 15ARP10E, BIOS SUCN (SUCN15WW). Fan speeds and temperatures through WMI read on the laptop
    // (its issue #666); the fans went from 1100 to 4300 RPM in a test that wrote levels; kernel not
    // said,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L1390-L1395.
    // The firmware gives fan 1's speed for fan 2 as well (L1371-L1372, compatible-models.md L41),
    // so only fan 1 is shown. WMI: `model_sucn`, C L2246-L2247.
    LllSensors {
        machine_type: "83S0",
        bios_prefix: "SUCN",
        access: LllAccess::Wmi,
        fans: 1,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion 5 15IRX10, BIOS QNCN (QNCN38WW). Checked on the laptop: the fans read 4600 and 1800
    // RPM at the two ends of their table, and under a stepped CPU load the settled fan level never
    // fell below the level that the table gives for the CPU temperature; the tool that read the
    // speeds and the temperature is not named; kernel not said,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L963-L986.
    // WMI: `model_qncn`, C L1546-L1547.
    LllSensors {
        machine_type: "83LY",
        bios_prefix: "QNCN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion Pro 5 16IRX9, BIOS N0CN (N0CN32WW, N0CN35WW). Fan speeds and CPU and GPU temperatures
    // through WMI confirmed on the laptop with both BIOS versions (its issue #497); kernel not said,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/FEATURES_AND_TESTING.md?plain=1#L1229-L1231.
    // WMI: `model_n0cn`, C L1153-L1154.
    LllSensors {
        machine_type: "83DF",
        bios_prefix: "N0CN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_TESTING_DOC),
    },
    // Legion 5 16IRX9 (Y7000P IRX9), BIOS NMCN (NMCN32WW). Sensors listed,
    // https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/compatible-models.md?plain=1#L50;
    // in its issue #676 (Arch, kernel 7.3.5-zen) the owner's debugfs fancurve output shows the GPU
    // at 36 °C and the fans at 4500 and 4800 RPM while idle, which the owner takes as real (loud
    // fans) without comparing them (the CPU's 98 °C there the owner later traced to the energy
    // setting of the performance profile), https://github.com/johnfanv2/LenovoLegionLinux/issues/676.
    // Weak: no `legion_hwmon` output and no line of the configuration were posted. WMI:
    // `model_nmcn`, C L1231-L1232.
    LllSensors {
        machine_type: "83DG",
        bios_prefix: "NMCN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_MODELS_DOC),
    },
    // LOQ 15IAX9, BIOS NECN (NECN50WW). Sensors listed as confirmed, no issue named, kernel not
    // said, https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/docs/compatible-models.md?plain=1#L52.
    // Weak: that line only. WMI: `model_necn_83gs`, chosen for the 83GS by name (C L4198), C
    // L2063-L2064.
    LllSensors {
        machine_type: "83GS",
        bios_prefix: "NECN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project(LLL_MODELS_DOC),
    },
    // Legion 5 15AHP11, BIOS T2CN (T2CN33WW). Its notes of the tests name the owner's readings in
    // the issue (FEATURES_AND_TESTING.md L1270-L1271): with the T2CN configuration `legion_hwmon`
    // showed 1300 and 1600 RPM, CPU 44 °C and GPU 35 °C, and a collaborator of the project called
    // them right (#issuecomment-5522312972); kernel not said,
    // https://github.com/johnfanv2/LenovoLegionLinux/issues/504#issuecomment-5522070200. Weak: not
    // in compatible-models.md, and a day later the fans read 0 with no change of their sound noticed
    // (#issuecomment-5534346352), which nobody explained. WMI: `model_t2cn`, C L2299-L2300.
    LllSensors {
        machine_type: "83Q7",
        bios_prefix: "T2CN",
        access: LllAccess::Wmi,
        fans: 2,
        source: LllSource::Project("GitHub #504"),
    },
];

/// The entry of a machine type in [`LLL_CONFIRMED`], when the BIOS is of the family it names.
fn lll_entry(machine_type: &str, bios: Option<&str>) -> Option<&'static LllSensors> {
    LLL_CONFIRMED.iter().find(|entry| {
        entry.machine_type == machine_type && bios.is_some_and(|b| b.starts_with(entry.bios_prefix))
    })
}

/// DMI `sys_vendor` of every machine type above (the kernel module matches it too).
const VENDOR: &str = "LENOVO";

/// The kernel module of LenovoLegionLinux. It drives the same firmware settings: with it bound to
/// the laptop, Custom mode and the fan curve would be changed by two programs.
pub const LENOVO_LEGION_LINUX_MODULE: &str = lll::MODULE;

/// Stable [`Unavailable::code`] values of the gate.
pub const CODE_NOT_TESTED: &str = "not-tested";
pub const CODE_OTHER_BIOS: &str = "tested-with-other-bios";
pub const CODE_OTHER_GPU: &str = "tested-with-other-gpu";
pub const CODE_GPU_NOT_FOUND: &str = "gpu-not-found";
pub const CODE_CONFLICTING_MODULE: &str = "conflicting-module";

/// A code of the gate: the support list, not a missing driver, keeps the feature off.
pub fn is_gate_code(code: &str) -> bool {
    matches!(
        code,
        CODE_NOT_TESTED
            | CODE_OTHER_BIOS
            | CODE_OTHER_GPU
            | CODE_GPU_NOT_FOUND
            | CODE_CONFLICTING_MODULE
    )
}

/// The features that need our kernel module.
const MODULE_FEATURES: [Feature; 9] = [
    Feature::FanSensors,
    Feature::WinKeyLock,
    Feature::TouchpadLock,
    Feature::PanelOverdrive,
    Feature::FanFullSpeed,
    Feature::FanCurve,
    Feature::CustomLimits,
    Feature::GpuMode,
    Feature::GpuOverclock,
];

/// The discrete GPU of a tested machine type, or of one of `MAINLINE_TESTED`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dgpu {
    /// Neither a tested nor a listed machine type: nothing to compare.
    NotCompared,
    Tested,
    /// Another one, or one whose ids cannot be read.
    Other,
    /// No discrete GPU on the PCI bus: the firmware or another tool removed it.
    Missing,
}

/// Why something stays off: the English reason and the stable code of an [`Unavailable`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub reason: String,
    pub code: &'static str,
}

impl Refusal {
    fn new(reason: impl Into<String>, code: &'static str) -> Self {
        Self {
            reason: reason.into(),
            code,
        }
    }

    pub fn unavailable(&self, feature: Feature, value: Option<&str>) -> Unavailable {
        Unavailable {
            feature,
            value: value.map(str::to_owned),
            reason: self.reason.clone(),
            code: self.code.to_owned(),
        }
    }
}

/// What this laptop may use ([`of`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Support {
    pub status: ModelStatus,
    /// Our kernel module knows this machine type: its sensors, key locks, overdrive and full
    /// fan speed may be used.
    pub module: bool,
    /// Custom mode, its limits and the fan curve through our kernel module. Never on a machine type
    /// of `MAINLINE_TESTED`, whose Custom goes through lenovo-wmi-other
    /// ([`Support::custom_mode_refusal`]).
    pub custom: bool,
    pub gpu_control: GpuControl,
    /// Only for the tested machine type with the tested graphics card.
    pub profile: Option<&'static HardwareProfile>,
    /// The BIOS Custom was tested with, when the running BIOS is another one (also on a machine
    /// type of `MAINLINE_TESTED` whose entry has Custom).
    pub tested_bios: Option<&'static str>,
    dgpu: Dgpu,
    /// The LenovoLegionLinux module is bound to the laptop ([`Lll::bound`]).
    conflict: bool,
    /// What the system shows of that module.
    lll: Lll,
    /// The entry of `MAINLINE_TESTED`, never on a machine type of `TESTED`.
    mainline: Option<&'static MainlineModel>,
    /// The confirmation of the fan readings by another project or person
    /// (`FAN_READINGS_CONFIRMED`), only where neither `TESTED` nor `MAINLINE_TESTED` names the
    /// machine type.
    fan_readings: Option<&'static FanReadings>,
    /// The confirmation of the sensors by LenovoLegionLinux (`LLL_CONFIRMED`), for this BIOS
    /// family, only where none of the lists above names the machine type.
    lll_confirmed: Option<&'static LllSensors>,
    /// Its module may be read for them now ([`lll::sensors_dir`]).
    lll_ready: bool,
}

/// What this laptop may use. Reads DMI, the cached PCI ids, `/sys/module`, the links of the
/// LenovoLegionLinux module's two drivers and the `driver` link of GameZone's WMI device
/// ([`Lll::detect`]), and, on a machine type of `LLL_CONFIRMED` alone, the kernel release, whether
/// our module shows a sign of being there and the `name` of each hwmon device
/// ([`lll::sensors_dir`]). No firmware call, nothing that wakes the GPU.
pub fn of(sysfs: &Sysfs) -> Support {
    let dmi = |path: &str| read_trimmed(&sysfs.path(path)).filter(|s| !s.is_empty());
    let lenovo = dmi(paths::DMI_SYS_VENDOR).as_deref() == Some(VENDOR);
    let machine_type = sysfs.machine_type().filter(|_| lenovo);
    let lll = Lll::detect(sysfs);
    // Loaded alone it does nothing: Ubuntu 26.04's 0.0.20 on Linux 7.0 never binds.
    let conflict = lll.bound();
    let tested = machine_type
        .as_deref()
        .and_then(|mt| TESTED.iter().find(|m| m.machine_type == mt));
    let Some(model) = tested else {
        let mainline = machine_type
            .as_deref()
            .and_then(|mt| mainline_model(sysfs, mt));
        let users = machine_type
            .as_deref()
            .is_some_and(|mt| USER_TESTED.contains(&mt))
            || mainline.is_some();
        // The PCI bus is looked at only for a listed machine type.
        let dgpu = mainline.map_or(Dgpu::NotCompared, |m| compare_dgpu(sysfs, m.dgpu));
        let gpu_control =
            if mainline.is_some_and(|m| m.gpu_modes) && !conflict && dgpu == Dgpu::Tested {
                GpuControl::WithoutMux
            } else {
                GpuControl::None
            };
        // Fan readings that another project confirmed, where no entry of ours says more: the
        // status stays as it is.
        let fan_readings = machine_type
            .as_deref()
            .filter(|_| mainline.is_none())
            .and_then(confirmed_fan_readings);
        // Sensors that LenovoLegionLinux confirmed, where no list of ours says more. Its module
        // picks its configuration by the BIOS family, so that one counts too.
        let lll_confirmed = machine_type
            .as_deref()
            .filter(|_| mainline.is_none() && fan_readings.is_none())
            .filter(|mt| LLL_CONFIRMED.iter().any(|e| e.machine_type == *mt))
            .and_then(|mt| lll_entry(mt, dmi(paths::DMI_BIOS_VERSION).as_deref()));
        let lll_ready = lll_confirmed.is_some() && lll::sensors_dir(sysfs).is_some();
        // Read only for an entry with Custom; the badge stays "Tested by users" ([`Support::case`]).
        let tested_bios = mainline.and_then(|m| m.custom.as_ref()).and_then(|custom| {
            let bios = dmi(paths::DMI_BIOS_VERSION);
            let tested = bios.as_deref().is_some_and(|b| custom.bios.contains(&b));
            if tested {
                None
            } else {
                custom.bios.first().copied()
            }
        });
        return Support {
            status: if users {
                ModelStatus::UserTested
            } else {
                ModelStatus::Basic
            },
            module: false,
            custom: false,
            gpu_control,
            profile: None,
            tested_bios,
            dgpu,
            conflict,
            lll,
            mainline,
            fan_readings,
            lll_confirmed,
            lll_ready,
        };
    };
    let dgpu = compare_dgpu(sysfs, model.dgpu);
    let bios = dmi(paths::DMI_BIOS_VERSION);
    let bios_tested = bios.as_deref().is_some_and(|b| model.bios.contains(&b));
    let mut support = Support {
        status: match dgpu {
            Dgpu::Other => ModelStatus::Basic,
            _ => ModelStatus::Verified,
        },
        module: true,
        custom: false,
        gpu_control: match dgpu {
            Dgpu::Tested => GpuControl::Full,
            Dgpu::Missing => GpuControl::OnlyHybrid,
            Dgpu::Other | Dgpu::NotCompared => GpuControl::None,
        },
        profile: (dgpu == Dgpu::Tested).then_some(model.profile),
        tested_bios: if bios_tested {
            None
        } else {
            model.bios.first().copied()
        },
        dgpu,
        conflict,
        lll,
        mainline: None,
        fan_readings: None,
        lll_confirmed: None,
        lll_ready: false,
    };
    support.custom = support.custom_refusal().is_none();
    support
}

/// The discrete GPU that [`Sysfs::dgpu_device`] finds, against the PCI ids a configuration was
/// tested with.
fn compare_dgpu(sysfs: &Sysfs, ids: (u16, u16)) -> Dgpu {
    match sysfs.dgpu_device() {
        None => Dgpu::Missing,
        Some(dev) if pci_ids(&dev) == Some(ids) => Dgpu::Tested,
        Some(_) => Dgpu::Other,
    }
}

/// Our kernel module may be used here: a Lenovo of a tested machine type ([`Support::module`]).
/// Reads DMI only. Elsewhere none of the module's files is read or written, also when it was bound
/// with `force=1`: each read is a firmware call on firmware nobody checked. Never true for a
/// machine type of `MAINLINE_TESTED`.
pub fn module_known(sysfs: &Sysfs) -> bool {
    let vendor = read_trimmed(&sysfs.path(paths::DMI_SYS_VENDOR));
    vendor.as_deref() == Some(VENDOR)
        && sysfs
            .machine_type()
            .is_some_and(|mt| TESTED.iter().any(|m| m.machine_type == mt))
}

/// The reference laptop as tested (demo data, screenshots).
pub fn reference() -> Support {
    let model = &TESTED[0];
    Support {
        status: ModelStatus::Verified,
        module: true,
        custom: true,
        gpu_control: GpuControl::Full,
        profile: Some(model.profile),
        tested_bios: None,
        dgpu: Dgpu::Tested,
        conflict: false,
        lll: Lll::default(),
        mainline: None,
        fan_readings: None,
        lll_confirmed: None,
        lll_ready: false,
    }
}

/// The machine types our kernel module binds on: its DMI allowlist.
pub fn module_machine_types() -> Vec<&'static str> {
    TESTED.iter().map(|m| m.machine_type).collect()
}

/// The machine types the GPU start-up helper and Hybrid-Auto's lock service are enabled on: the
/// tested ones, and those of `MAINLINE_TESTED` whose owner tested the GPU modes (never the fake
/// laptops'). `scripts/install.sh` and the Debian package's postinst list the same; a test keeps
/// them equal.
pub fn gpu_unit_machine_types() -> Vec<&'static str> {
    let mainline = MAINLINE_TESTED.iter().filter(|m| m.gpu_modes);
    TESTED
        .iter()
        .map(|m| m.machine_type)
        .chain(mainline.map(|m| m.machine_type))
        .collect()
}

/// A tested machine type, whose discrete GPU is known to sit at [`paths::DGPU_PCI`]: there a
/// missing one is off, not elsewhere.
pub fn dgpu_known(machine_type: &str) -> bool {
    TESTED.iter().any(|m| m.machine_type == machine_type)
}

impl Support {
    /// The LenovoLegionLinux module is bound to the laptop: it changes the same settings. Loaded
    /// but bound to nothing, it is not ([`Self::lll`]).
    pub fn conflicting_module(&self) -> bool {
        self.conflict
    }

    /// What the system showed of the LenovoLegionLinux module when the list was asked.
    pub fn lll(&self) -> Lll {
        self.lll
    }

    /// Why what the LenovoLegionLinux module changes too stays off, while it is bound.
    pub fn lll_refusal(&self) -> Option<Refusal> {
        self.conflict.then(conflict_refusal)
    }

    /// The confirmation of the sensors by LenovoLegionLinux for this machine type and BIOS family
    /// (`LLL_CONFIRMED`), whether or not they may be read now: for the System page, which names
    /// it, and the app's pages, which read them as it says.
    pub fn lll_confirmed(&self) -> Option<&'static LllSensors> {
        self.lll_confirmed
    }

    /// The sensors of the LenovoLegionLinux module may be read here:
    /// the machine type and BIOS family have a confirmation, the module is bound to the device
    /// of the running kernel and is 0.0.32 or newer, our kernel module shows no sign of being bound,
    /// and there is exactly one `legion_hwmon` ([`lll::sensors_dir`]). Its `force` parameter, which
    /// only root can read, [`Sysfs::capabilities`] asks as well (`Capabilities::lll_sensors`).
    pub fn lll_sensors(&self) -> Option<&'static LllSensors> {
        self.lll_confirmed.filter(|_| self.lll_ready)
    }

    /// Its owner tested this machine type with the mainline drivers alone: an entry of
    /// `MAINLINE_TESTED`.
    pub fn mainline_tested(&self) -> bool {
        self.mainline.is_some()
    }

    /// The app may show the fan speeds of lenovo-wmi-other's hwmon device on the Dashboard and the
    /// Performance page: its owner tested them, or another project or person confirmed them in
    /// public ([`Self::fan_readings_confirmed`]).
    pub fn firmware_fans(&self) -> bool {
        self.mainline.is_some_and(|m| m.fan_speeds) || self.fan_readings.is_some()
    }

    /// Who confirmed the fan readings of lenovo-wmi-other on this machine type, and where, when
    /// that is why [`Self::firmware_fans`] holds: for the System page, which names them.
    pub fn fan_readings_confirmed(&self) -> Option<&'static FanReadings> {
        self.fan_readings
    }

    /// Which line of the status table this laptop is on. A missing graphics card goes before
    /// another BIOS: it is what keeps more off.
    pub fn case(&self) -> Case {
        match (self.status, self.dgpu) {
            (ModelStatus::UserTested, _) => Case::UserTested,
            (_, Dgpu::NotCompared) => Case::NotTested,
            (_, Dgpu::Other) => Case::OtherGpu,
            (_, Dgpu::Missing) => Case::GpuNotFound,
            (_, Dgpu::Tested) => match self.tested_bios {
                Some(bios) => Case::OtherBios(bios),
                None => Case::Verified,
            },
        }
    }

    /// Why the kernel module's features stay off, when they do.
    pub fn module_refusal(&self) -> Option<Refusal> {
        (!self.module).then(not_tested)
    }

    /// Why Custom mode, its limits and the fan curve stay off, when they do.
    pub fn custom_refusal(&self) -> Option<Refusal> {
        if let Some(refusal) = self.module_refusal() {
            return Some(refusal);
        }
        if self.conflict {
            return Some(conflict_refusal());
        }
        if let Some(refusal) = self.gpu_refusal() {
            return Some(refusal);
        }
        self.bios_refusal()
    }

    /// Why Custom mode and its limits stay off, when they do, whichever way they would go: as
    /// [`Self::custom_refusal`] (our kernel module), but on a machine type of `MAINLINE_TESTED`
    /// as its entry says (lenovo-wmi-other).
    pub fn custom_mode_refusal(&self) -> Option<Refusal> {
        match self.mainline {
            Some(model) => self.mainline_custom_refusal(model),
            None => self.custom_refusal(),
        }
    }

    /// The CPU limits of Custom mode through lenovo-wmi-other that its owner tested, while this
    /// laptop may use them ([`Self::custom_mode_refusal`]); `None` everywhere else.
    pub fn mainline_custom_limits(&self) -> Option<&'static [CustomLimit]> {
        let custom = self.mainline?.custom.as_ref()?;
        self.custom_mode_refusal()
            .is_none()
            .then_some(custom.limits)
    }

    /// Custom through lenovo-wmi-other on a listed machine type: its entry has it, the
    /// LenovoLegionLinux module is not bound to the laptop ([`Lll::bound`]; it changes the same
    /// settings), the GPU and the BIOS are the tested ones. The order of [`Self::custom_refusal`].
    fn mainline_custom_refusal(&self, model: &MainlineModel) -> Option<Refusal> {
        if model.custom.is_none() {
            return Some(not_tested());
        }
        if self.conflict {
            return Some(conflict_refusal());
        }
        if let Some(refusal) = self.dgpu_refusal() {
            return Some(refusal);
        }
        self.bios_refusal()
    }

    /// Why Custom stays off with this BIOS, when it does.
    fn bios_refusal(&self) -> Option<Refusal> {
        self.tested_bios
            .map(|bios| Refusal::new(format!("tested with BIOS {bios} only"), CODE_OTHER_BIOS))
    }

    /// Why the GPU modes (all but Hybrid while the GPU is missing) and the clock offsets stay
    /// off, when they do.
    pub fn gpu_refusal(&self) -> Option<Refusal> {
        self.module_refusal().or_else(|| self.dgpu_refusal())
    }

    /// Why the GPU modes stay off, when they do: as [`Self::gpu_refusal`], and on a machine type
    /// of our kernel module also while the LenovoLegionLinux module is bound (its `gsync` and
    /// `igpumode` can move the MUX or eject the GPU while the system runs); on a machine type of
    /// `MAINLINE_TESTED` whose owner tested them without our module (Hybrid, Hybrid-Auto and iGPU
    /// only, [`GpuControl::WithoutMux`]) only while that module is bound or the GPU is not the
    /// tested one.
    pub fn gpu_modes_refusal(&self) -> Option<Refusal> {
        match self.mainline {
            Some(model) if model.gpu_modes => {
                if self.conflict {
                    Some(conflict_refusal())
                } else {
                    self.dgpu_refusal()
                }
            }
            _ if self.module && self.conflict => Some(conflict_refusal()),
            _ => self.gpu_refusal(),
        }
    }

    /// Why the discrete GPU is not the one the configuration was tested with, when it is not.
    fn dgpu_refusal(&self) -> Option<Refusal> {
        match self.dgpu {
            Dgpu::Tested => None,
            Dgpu::Missing => Some(Refusal::new(
                "the NVIDIA graphics card is not on the PCI bus",
                CODE_GPU_NOT_FOUND,
            )),
            Dgpu::Other | Dgpu::NotCompared => Some(Refusal::new(
                "tested with another graphics card only",
                CODE_OTHER_GPU,
            )),
        }
    }

    /// Removes from `caps` what this laptop may not use, each with its reason. The last step of
    /// [`Sysfs::capabilities`].
    pub fn restrict(&self, caps: &mut Capabilities) {
        if self.mainline.is_some() {
            return self.restrict_mainline(caps);
        }
        if let Some(refusal) = self.module_refusal() {
            caps.fan_sensors = false;
            caps.win_key_lock = false;
            caps.touchpad_lock = false;
            caps.panel_overdrive = false;
            caps.fan_full_speed = false;
            for feature in MODULE_FEATURES {
                refuse(caps, feature, None, &refusal);
            }
        }
        if let Some(refusal) = self.custom_refusal() {
            let custom = ThermalMode::Custom;
            let listed = caps.thermal_modes.contains(&custom)
                || caps.unavailable.iter().any(|u| {
                    u.feature == Feature::ThermalMode && u.value.as_deref() == Some(custom.code())
                });
            caps.thermal_modes.retain(|&mode| mode != custom);
            if listed {
                refuse(caps, Feature::ThermalMode, Some(custom.code()), &refusal);
            }
            caps.fan_curve = None;
            caps.custom_limits.clear();
            refuse(caps, Feature::FanCurve, None, &refusal);
            refuse(caps, Feature::CustomLimits, None, &refusal);
        }
        if let Some(refusal) = self.gpu_refusal() {
            caps.gpu_overclock = None;
            refuse(caps, Feature::GpuOverclock, None, &refusal);
        }
        let Some(refusal) = self.gpu_modes_refusal() else {
            return;
        };
        match self.gpu_control {
            // The LenovoLegionLinux module bound to a tested machine type: no mode at all, as it
            // can move the MUX too.
            _ if refusal.code == CODE_CONFLICTING_MODULE => {
                caps.gpu_modes.clear();
                refuse(caps, Feature::GpuMode, None, &refusal);
            }
            GpuControl::Full => {}
            GpuControl::OnlyHybrid => {
                let had_mux = caps.gpu_modes.contains(&GpuMode::Hybrid);
                caps.gpu_modes.retain(|&mode| mode == GpuMode::Hybrid);
                if had_mux {
                    refuse(caps, Feature::GpuMode, Some("dgpu"), &refusal);
                }
            }
            // `WithoutMux` is only on a listed machine type ([`Self::restrict_mainline`]).
            GpuControl::None | GpuControl::WithoutMux => {
                caps.gpu_modes.clear();
                refuse(caps, Feature::GpuMode, None, &refusal);
            }
        }
    }

    /// [`Self::restrict`] on a machine type of `MAINLINE_TESTED`: what needs our kernel module stays
    /// off as on any other untested model, the fan curve too; Custom mode and its CPU limits stay
    /// as far as [`Self::custom_mode_refusal`] allows (through lenovo-wmi-other, which
    /// [`Sysfs::capabilities`] found); the GPU modes as far as [`Self::gpu_modes_refusal`] allows,
    /// without dGPU only and the clock offsets.
    fn restrict_mainline(&self, caps: &mut Capabilities) {
        let not_tested = not_tested();
        caps.fan_sensors = false;
        caps.win_key_lock = false;
        caps.touchpad_lock = false;
        caps.panel_overdrive = false;
        caps.fan_full_speed = false;
        caps.fan_curve = None;
        caps.gpu_overclock = None;
        for feature in [
            Feature::FanSensors,
            Feature::WinKeyLock,
            Feature::TouchpadLock,
            Feature::PanelOverdrive,
            Feature::FanFullSpeed,
            Feature::FanCurve,
            Feature::GpuOverclock,
        ] {
            refuse(caps, feature, None, &not_tested);
        }
        if let Some(refusal) = self.custom_mode_refusal() {
            let custom = ThermalMode::Custom;
            let listed = caps.thermal_modes.contains(&custom)
                || caps.unavailable.iter().any(|u| {
                    u.feature == Feature::ThermalMode && u.value.as_deref() == Some(custom.code())
                });
            caps.thermal_modes.retain(|&mode| mode != custom);
            if listed {
                refuse(caps, Feature::ThermalMode, Some(custom.code()), &refusal);
            }
            caps.custom_limits.clear();
            caps.mainline_custom = false;
            refuse(caps, Feature::CustomLimits, None, &refusal);
        }
        // Only the limits its owner tested, whatever else a driver offers.
        if let Some(tested) = self.mainline_custom_limits() {
            caps.custom_limits
                .retain(|range| tested.contains(&range.limit));
        }
        match self.gpu_modes_refusal() {
            // Hybrid from `Sysfs::capabilities`; the service adds Hybrid-Auto and iGPU only.
            None => {
                caps.gpu_modes.retain(|&mode| mode == GpuMode::Hybrid);
                refuse(caps, Feature::GpuMode, Some("dgpu"), &not_tested);
            }
            Some(refusal) => {
                caps.gpu_modes.clear();
                refuse(caps, Feature::GpuMode, None, &refusal);
            }
        }
    }
}

/// Why our kernel module's features stay off on a machine type it was not tested on.
fn not_tested() -> Refusal {
    Refusal::new(
        "not tested on this laptop model: only the standard Linux drivers are used",
        CODE_NOT_TESTED,
    )
}

/// Why something that the LenovoLegionLinux module changes too stays off while it is bound.
fn conflict_refusal() -> Refusal {
    Refusal::new(
        format!(
            "the LenovoLegionLinux kernel module ({LENOVO_LEGION_LINUX_MODULE}) is in use on this \
             laptop and changes the same settings"
        ),
        CODE_CONFLICTING_MODULE,
    )
}

/// Replaces any entry of `feature` (and `value`) by the refusal.
fn refuse(caps: &mut Capabilities, feature: Feature, value: Option<&str>, refusal: &Refusal) {
    caps.unavailable
        .retain(|u| !(u.feature == feature && u.value.as_deref() == value));
    caps.unavailable.push(refusal.unavailable(feature, value));
}

/// The vendor and device id of a PCI device, which the PCI core caches.
fn pci_ids(dev: &std::path::Path) -> Option<(u16, u16)> {
    let id = |attr: &str| {
        let text = read::read_trimmed(&dev.join(attr))?;
        u16::from_str_radix(text.strip_prefix("0x")?, 16).ok()
    };
    Some((id("vendor")?, id("device")?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeLaptop, Model};
    use crate::read;

    /// Every fake laptop: its status, the kernel module's features, Custom and the GPU.
    const TREES: [(&str, ModelStatus, bool, bool, GpuControl); 22] = [
        ("82rg", ModelStatus::Verified, true, true, GpuControl::Full),
        (
            "82rg-gpu-missing",
            ModelStatus::Verified,
            true,
            false,
            GpuControl::OnlyHybrid,
        ),
        (
            "82rg-other-bios",
            ModelStatus::Verified,
            true,
            false,
            GpuControl::Full,
        ),
        (
            "82rg-rtx3060",
            ModelStatus::Basic,
            true,
            false,
            GpuControl::None,
        ),
        (
            "82wm-linux-7.3",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "82wq-linux-7.0",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        ("83f5", ModelStatus::Basic, false, false, GpuControl::None),
        (
            "83f5-linux-7.2",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "83ky-linux-6.17",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "83lu-linux-7.3",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "83nn-linux-7.2",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "linux-6.12",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "lll-0.0.20-6.18",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        // Loaded, bound to nothing: as without it.
        (
            "lll-0.0.20-7.0-unbound",
            ModelStatus::Verified,
            true,
            true,
            GpuControl::Full,
        ),
        // Bound: Custom off (and the GPU modes, `Support::restrict`).
        (
            "lll-0.1.11-7.0",
            ModelStatus::Verified,
            true,
            false,
            GpuControl::Full,
        ),
        (
            "lll-0.1.11-7.3-83n2",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "loq-bat1",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "mainline-tested",
            ModelStatus::UserTested,
            false,
            false,
            GpuControl::WithoutMux,
        ),
        (
            "mainline-tested-6.17",
            ModelStatus::UserTested,
            false,
            false,
            GpuControl::WithoutMux,
        ),
        (
            "no-dgpu",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "two-handlers-6.18",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
        (
            "wmi-other-battery-7.2",
            ModelStatus::Basic,
            false,
            false,
            GpuControl::None,
        ),
    ];

    #[test]
    fn every_fake_laptop_has_its_level() {
        let names: Vec<&str> = TREES.iter().map(|t| t.0).collect();
        assert_eq!(names, Model::names(), "a row for every model");
        for (name, status, module, custom, gpu) in TREES {
            let laptop = FakeLaptop::new(name);
            let support = of(laptop.sysfs());
            assert_eq!(support.status, status, "{name}");
            assert_eq!(support.module, module, "{name}");
            assert_eq!(support.custom, custom, "{name}");
            assert_eq!(support.gpu_control, gpu, "{name}");
            assert_eq!(support.custom, support.custom_refusal().is_none(), "{name}");
            // The profile only where the machine type and the graphics card were tested.
            let profiled = matches!(
                name,
                "82rg" | "82rg-other-bios" | "lll-0.0.20-7.0-unbound" | "lll-0.1.11-7.0"
            );
            assert_eq!(support.profile.is_some(), profiled, "{name}");
            assert_eq!(
                support.tested_bios,
                (name == "82rg-other-bios").then_some("JUCN68WW"),
                "{name}"
            );
            // Only the fake laptops of the test-only entry are on the mainline list.
            let listed = name.starts_with("mainline-tested");
            assert_eq!(support.mainline_tested(), listed, "{name}");
            // The fan readings that others confirmed: the 83NN and the 83KY (two-handlers-6.18 is
            // one too), whatever the kernel.
            let confirmed = matches!(
                name,
                "83nn-linux-7.2" | "83ky-linux-6.17" | "two-handlers-6.18"
            );
            assert_eq!(
                support.fan_readings_confirmed().is_some(),
                confirmed,
                "{name}"
            );
            assert_eq!(support.firmware_fans(), listed || confirmed, "{name}");
            // The sensors that LenovoLegionLinux confirmed: the 82WM, the 83F5 and the 83N2 with
            // their BIOS families, read only on the 83N2, where that module is bound.
            let lll = name == "lll-0.1.11-7.3-83n2";
            let lll_listed = lll
                || matches!(
                    name,
                    "82wm-linux-7.3" | "83f5" | "83f5-linux-7.2" | "wmi-other-battery-7.2"
                );
            assert_eq!(support.lll_confirmed().is_some(), lll_listed, "{name}");
            assert_eq!(support.lll_sensors().is_some(), lll, "{name}");
            assert_eq!(support.mainline_custom_limits().is_some(), listed, "{name}");
            if !listed {
                assert_eq!(
                    support.custom_mode_refusal(),
                    support.custom_refusal(),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn an_unreadable_or_unknown_value_means_less() {
        // The GPU's id cannot be read: another GPU, so Basic.
        let laptop = FakeLaptop::new("82rg");
        laptop.unreadable("/sys/bus/pci/devices/0000:01:00.0/device");
        let support = of(laptop.sysfs());
        assert_eq!(
            (support.status, support.custom, support.gpu_control),
            (ModelStatus::Basic, false, GpuControl::None)
        );
        assert_eq!(support.profile, None);
        // No BIOS version: not the tested one.
        let laptop = FakeLaptop::new("82rg");
        laptop.remove(paths::DMI_BIOS_VERSION);
        let support = of(laptop.sysfs());
        assert!(!support.custom && support.gpu_control == GpuControl::Full);
        assert_eq!(support.custom_refusal().unwrap().code, CODE_OTHER_BIOS);
        // Another vendor, or none: nothing of the kernel module.
        for vendor in [Some("Lenovo Group"), None] {
            let laptop = FakeLaptop::new("82rg");
            match vendor {
                Some(vendor) => laptop.put(paths::DMI_SYS_VENDOR, vendor),
                None => laptop.remove(paths::DMI_SYS_VENDOR),
            }
            let support = of(laptop.sysfs());
            assert_eq!(support.status, ModelStatus::Basic, "{vendor:?}");
            assert!(!support.module, "{vendor:?}");
        }
    }

    /// The code of the entry of `feature` (and `value`).
    fn code_of(caps: &Capabilities, feature: Feature, value: Option<&str>) -> Option<String> {
        caps.unavailable
            .iter()
            .find(|u| u.feature == feature && u.value.as_deref() == value)
            .map(|u| u.code.clone())
    }

    /// Loaded but bound to nothing (Ubuntu 26.04's 0.0.20 on Linux 7.0), the LenovoLegionLinux
    /// module keeps nothing off: the 82RG offers what it offers without it.
    #[test]
    fn the_lenovo_legion_linux_module_loaded_alone_changes_nothing() {
        let idle = FakeLaptop::new("lll-0.0.20-7.0-unbound");
        let support = of(idle.sysfs());
        assert!(!support.conflicting_module() && support.lll().idle());
        assert_eq!(support.lll_refusal(), None);
        assert!(support.custom && support.gpu_control == GpuControl::Full);
        let reference = FakeLaptop::new("82rg");
        assert_eq!(
            idle.sysfs().capabilities(),
            reference.sysfs().capabilities()
        );
        assert_eq!(idle.sysfs().state(), reference.sysfs().state());
        // Its support differs only by what it saw of that module.
        let mut without = support.clone();
        without.lll = Lll::default();
        assert_eq!(without, of(reference.sysfs()));
    }

    /// Bound to the laptop, the LenovoLegionLinux module turns Custom, its limits, the fan curve
    /// and on the 82RG the GPU modes off (its `gsync` and `igpumode` can move the MUX); the rest
    /// stays.
    #[test]
    fn the_lenovo_legion_linux_module_bound_turns_off_what_it_changes_too() {
        let laptop = FakeLaptop::new("82rg");
        laptop.bind_lll();
        let support = of(laptop.sysfs());
        assert!(support.conflicting_module() && !support.custom);
        assert!(support.lll().bound() && !support.lll().holds_gamezone());
        assert_eq!(support.gpu_control, GpuControl::Full);
        assert_eq!(support.gpu_refusal(), None, "the overclock stays");
        assert_eq!(
            support.gpu_modes_refusal().unwrap().code,
            CODE_CONFLICTING_MODULE
        );
        let caps = laptop.sysfs().capabilities();
        assert!(!caps.thermal_modes.contains(&ThermalMode::Custom));
        assert!(caps.fan_curve.is_none() && caps.custom_limits.is_empty());
        assert!(caps.gpu_modes.is_empty());
        for (feature, value) in [
            (Feature::ThermalMode, Some("custom")),
            (Feature::FanCurve, None),
            (Feature::CustomLimits, None),
            (Feature::GpuMode, None),
        ] {
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == feature && u.value.as_deref() == value)
                .unwrap();
            assert_eq!(entry.code, CODE_CONFLICTING_MODULE, "{feature:?}");
            assert!(entry.reason.contains("LenovoLegionLinux"));
            assert!(entry.reason.contains("in use"), "{}", entry.reason);
        }
        // The rest stays: the sensors, the firmware settings, the overclock, the stock modes.
        assert!(caps.fan_sensors && caps.panel_overdrive && caps.fan_full_speed);
        assert!(caps.gpu_overclock.is_some());
        assert_eq!(
            caps.thermal_modes,
            [
                ThermalMode::Quiet,
                ThermalMode::Balanced,
                ThermalMode::Performance
            ]
        );
        // Its WMI driver bound alone counts too.
        let laptop = FakeLaptop::new("lll-0.1.11-7.0");
        laptop.remove("/sys/bus/platform/drivers/legion/legion");
        let support = of(laptop.sysfs());
        assert_eq!(support.lll().device, lll::Device::Unbound);
        assert!(support.conflicting_module() && !support.custom);
        // The GPU gone from the bus too: no mode at all, not even Hybrid.
        let laptop = FakeLaptop::new("82rg-gpu-missing");
        laptop.bind_lll();
        let caps = laptop.sysfs().capabilities();
        assert!(caps.gpu_modes.is_empty());
        assert_eq!(
            code_of(&caps, Feature::GpuMode, None).as_deref(),
            Some(CODE_CONFLICTING_MODULE)
        );
        assert_eq!(code_of(&caps, Feature::GpuMode, Some("dgpu")), None);
        // On the tree where it is bound next to the mainline driver, the model is not tested
        // in the first place.
        let lll = of(FakeLaptop::new("lll-0.0.20-6.18").sysfs());
        assert!(lll.conflicting_module());
        assert_eq!(lll.custom_refusal().unwrap().code, CODE_NOT_TESTED);
        assert_eq!(lll.gpu_modes_refusal().unwrap().code, CODE_NOT_TESTED);
    }

    /// Where its `legion_wmi` holds GameZone's WMI device, the kernel has no GameZone handler in
    /// that boot: no thermal mode is offered or read, with that reason, also on the 82RG.
    #[test]
    fn the_lenovo_legion_linux_module_holding_gamezone_leaves_no_thermal_mode() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.0");
        let support = of(laptop.sysfs());
        assert!(support.lll().holds_gamezone() && support.conflicting_module());
        let caps = laptop.sysfs().capabilities();
        assert!(caps.thermal_modes.is_empty());
        let entry = caps
            .unavailable
            .iter()
            .find(|u| u.feature == Feature::ThermalMode && u.value.is_none())
            .unwrap();
        assert_eq!(entry.code, read::CODE_GAMEZONE_HELD);
        assert!(entry.reason.contains("legion_wmi") && entry.reason.contains("GameZone"));
        // No entry of Custom of its own: the reason for every mode says it.
        assert_eq!(code_of(&caps, Feature::ThermalMode, Some("custom")), None);
        assert_eq!(laptop.sysfs().state().thermal_mode, None);
        // The rest as with the module only bound.
        assert!(caps.fan_sensors && caps.gpu_modes.is_empty() && caps.fan_curve.is_none());
        // Let go, but the kernel's driver did not take it: only the module's handler is left, so
        // still none (`lll-handler-only`).
        let device = "/sys/bus/wmi/devices/887B54E3-DDDC-4B2C-8B88-68A26A8835D0";
        laptop.remove(&format!("{device}/driver"));
        let caps = laptop.sysfs().capabilities();
        assert!(caps.thermal_modes.is_empty());
        assert_eq!(
            code_of(&caps, Feature::ThermalMode, None).as_deref(),
            Some(read::CODE_LLL_HANDLER_ONLY)
        );
        // Given back to the kernel's driver, with its handler (another start): the modes are there
        // again.
        let gamezone = "/sys/class/platform-profile/platform-profile-1";
        laptop.put(&format!("{gamezone}/name"), "lenovo-wmi-gamezone\n");
        laptop.put(
            &format!("{gamezone}/choices"),
            "low-power balanced performance max-power custom\n",
        );
        laptop.put(&format!("{gamezone}/profile"), "balanced\n");
        std::os::unix::fs::symlink(
            "../../drivers/lenovo_wmi_gamezone",
            laptop.sysfs().path(&format!("{device}/driver")),
        )
        .unwrap();
        let caps = laptop.sysfs().capabilities();
        assert_eq!(
            caps.thermal_modes,
            [
                ThermalMode::Quiet,
                ThermalMode::Balanced,
                ThermalMode::Performance
            ]
        );
    }

    /// Bound while the kernel has no GameZone handler for another reason (its driver not loaded,
    /// GameZone's WMI device without a driver or with another one): only the module's own handler
    /// would get a mode, an untested firmware call, so none is offered or read either, with a
    /// reason of its own. Loaded alone, or next to GameZone's handler, it keeps them as before.
    #[test]
    fn the_lenovo_legion_linux_handler_alone_gets_no_thermal_mode() {
        use crate::profiles::ModeReading;
        let device = "/sys/bus/wmi/devices/887B54E3-DDDC-4B2C-8B88-68A26A8835D0";
        // The 83N2's configuration leaves GameZone's device to the kernel; lenovo_wmi_gamezone
        // left out (blacklisted, or not built), only the module's handler `lenovo-legion` is left.
        let without_gamezone = || {
            let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
            laptop.remove("/sys/class/platform-profile/platform-profile-0");
            laptop.remove("/sys/bus/wmi/drivers/lenovo_wmi_gamezone");
            laptop.remove(&format!("{device}/driver"));
            laptop
        };
        let quiet_balanced_performance = [
            ThermalMode::Quiet,
            ThermalMode::Balanced,
            ThermalMode::Performance,
        ];
        let laptop = without_gamezone();
        let refused = |laptop: &FakeLaptop, gamezone: lll::GameZone| {
            let support = of(laptop.sysfs());
            assert!(support.lll().bound() && !support.lll().holds_gamezone());
            assert_eq!(support.lll().gamezone, gamezone);
            let caps = laptop.sysfs().capabilities();
            assert!(caps.thermal_modes.is_empty(), "{gamezone:?}");
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == Feature::ThermalMode && u.value.is_none())
                .unwrap();
            assert_eq!(entry.code, read::CODE_LLL_HANDLER_ONLY);
            assert_eq!(entry.reason, read::LLL_HANDLER_ONLY_REASON);
            assert_eq!(code_of(&caps, Feature::ThermalMode, Some("custom")), None);
            // Not read either: the legacy file would ask the module's handler.
            for name in ["low-power", "performance"] {
                laptop.put(paths::PLATFORM_PROFILE, name);
                assert_eq!(laptop.sysfs().mode_reading(), ModeReading::default());
                assert_eq!(laptop.sysfs().state().thermal_mode, None);
            }
        };
        refused(&laptop, lll::GameZone::Unbound);
        // Another driver holds GameZone's device: the same.
        std::os::unix::fs::symlink(
            "../../drivers/other_wmi",
            laptop.sysfs().path(&format!("{device}/driver")),
        )
        .unwrap();
        refused(&laptop, lll::GameZone::Other);
        // The sensors stay as the support list says: this changes the thermal modes alone.
        assert!(of(laptop.sysfs()).lll_sensors().is_some());
        // No longer bound (loaded alone): the legacy list, as before.
        let laptop = without_gamezone();
        laptop.remove("/sys/bus/platform/drivers/legion/legion");
        laptop.remove("/sys/bus/wmi/drivers/legion_wmi/D320289E-8FEA-41E0-86F9-611D83151B5F");
        assert!(of(laptop.sysfs()).lll().idle());
        let caps = laptop.sysfs().capabilities();
        assert_eq!(caps.thermal_modes, quiet_balanced_performance);
        laptop.put(paths::PLATFORM_PROFILE, "low-power");
        assert_eq!(laptop.sysfs().mode_reading().mode, Some(ThermalMode::Quiet));
        // Bound next to GameZone's handler, as the tree has it: offered (both handlers get a legacy
        // write; that is for a later decision).
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let caps = laptop.sysfs().capabilities();
        assert_eq!(caps.thermal_modes, quiet_balanced_performance);
        // No handler at all (its own turned off too): nothing to answer, the usual reason.
        let laptop = without_gamezone();
        laptop.remove("/sys/class/platform-profile");
        laptop.remove(paths::PLATFORM_PROFILE);
        laptop.remove(paths::PLATFORM_PROFILE_CHOICES);
        let caps = laptop.sysfs().capabilities();
        assert_ne!(
            code_of(&caps, Feature::ThermalMode, None).as_deref(),
            Some(read::CODE_LLL_HANDLER_ONLY)
        );
    }

    #[test]
    fn what_each_level_offers() {
        for (name, ..) in TREES {
            let laptop = FakeLaptop::new(name);
            let support = of(laptop.sysfs());
            let caps = laptop.sysfs().capabilities();
            let custom = caps.thermal_modes.contains(&ThermalMode::Custom);
            // Custom through our module, or through lenovo-wmi-other on the mainline list, where
            // there is no fan curve.
            assert_eq!(custom, support.custom || caps.mainline_custom, "{name}");
            assert_eq!(caps.fan_curve.is_some(), support.custom, "{name}");
            assert_eq!(
                !caps.custom_limits.is_empty(),
                support.custom || caps.mainline_custom,
                "{name}"
            );
            assert_eq!(
                caps.mainline_custom,
                name.starts_with("mainline-tested"),
                "{name}"
            );
            if caps.mainline_custom {
                assert!(!support.custom, "{name}");
                for range in &caps.custom_limits {
                    assert!(range.limit.mainline_attribute().is_some(), "{name}");
                    assert!(range.default.is_some(), "{name}");
                }
            } else {
                assert!(caps.custom_limits.iter().all(|r| r.default.is_none()));
            }
            for flag in [
                caps.fan_sensors,
                caps.win_key_lock,
                caps.touchpad_lock,
                caps.panel_overdrive,
                caps.fan_full_speed,
            ] {
                assert_eq!(flag, support.module, "{name}");
            }
            let modes: &[GpuMode] = match support.gpu_control {
                // The LenovoLegionLinux module bound: none.
                _ if support.module && support.conflicting_module() => &[],
                GpuControl::Full => &[GpuMode::Hybrid, GpuMode::Dgpu],
                GpuControl::OnlyHybrid | GpuControl::WithoutMux => &[GpuMode::Hybrid],
                GpuControl::None => &[],
            };
            assert_eq!(caps.gpu_modes, modes, "{name}");
            assert_eq!(
                caps.gpu_overclock.is_some(),
                support.gpu_control == GpuControl::Full,
                "{name}"
            );
            // One reason per feature and value, and one for everything that is off.
            let mut seen = Vec::new();
            for entry in &caps.unavailable {
                let key = (entry.feature, entry.value.clone());
                assert!(!seen.contains(&key), "{name}: twice {key:?}");
                seen.push(key);
            }
            for feature in MODULE_FEATURES {
                let off = match feature {
                    Feature::FanSensors => !caps.fan_sensors,
                    Feature::WinKeyLock => !caps.win_key_lock,
                    Feature::TouchpadLock => !caps.touchpad_lock,
                    Feature::PanelOverdrive => !caps.panel_overdrive,
                    Feature::FanFullSpeed => !caps.fan_full_speed,
                    Feature::FanCurve => caps.fan_curve.is_none(),
                    Feature::CustomLimits => caps.custom_limits.is_empty(),
                    Feature::GpuMode => caps.gpu_modes.is_empty(),
                    _ => caps.gpu_overclock.is_none(),
                };
                let said = seen.iter().any(|(f, v)| *f == feature && v.is_none());
                assert_eq!(off, said, "{name}: {feature:?}");
            }
            if !support.module {
                let entry = caps
                    .unavailable
                    .iter()
                    .find(|u| u.feature == Feature::FanSensors)
                    .unwrap();
                assert_eq!(entry.code, CODE_NOT_TESTED, "{name}");
            }
        }
    }

    #[test]
    fn force_on_another_model_gives_nothing_more() {
        // Our module bound with force=1 on a model it does not know: its files are there.
        let laptop = FakeLaptop::new("82rg");
        laptop.put(paths::DMI_PRODUCT_NAME, "82WM");
        let caps = laptop.sysfs().capabilities();
        assert!(!caps.fan_sensors && !caps.win_key_lock && !caps.panel_overdrive);
        assert!(!caps.fan_full_speed && caps.fan_curve.is_none());
        assert!(caps.custom_limits.is_empty() && caps.gpu_modes.is_empty());
        assert!(caps.gpu_overclock.is_none());
        assert!(!caps.thermal_modes.contains(&ThermalMode::Custom));
        assert!(caps.thermal_modes.contains(&ThermalMode::Performance));
    }

    /// The read-only sensors module is for other machine types: it refuses these, and so do the
    /// command that turns it on and what its Arch Linux package says.
    #[test]
    fn the_sensors_module_refuses_the_tested_machine_types() {
        let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let module =
            std::fs::read_to_string(format!("{repo}/kernel/sensors/legion_control_sensors.c"))
                .unwrap();
        let start = module.find("lcs_refused[] = {").unwrap();
        let end = start + module[start..].find("};").unwrap();
        let mut refused: Vec<&str> = module[start..end].split('"').skip(1).step_by(2).collect();
        refused.sort_unstable();
        let mut ours = module_machine_types();
        ours.sort_unstable();
        assert_eq!(refused, ours, "kernel/sensors/legion_control_sensors.c");
        for (file, name) in [
            ("scripts/sensors-module.sh", "SENSORS_REFUSED_TYPES"),
            (
                "packaging/arch/legion-control-sensors-dkms.install",
                "_refused_machine_types",
            ),
        ] {
            let text = std::fs::read_to_string(format!("{repo}/{file}")).unwrap();
            let mut listed: Vec<&str> = text
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix("=\""))
                .and_then(|l| l.strip_suffix('"'))
                .unwrap_or_else(|| panic!("{name} in {file}"))
                .split_whitespace()
                .collect();
            listed.sort_unstable();
            assert_eq!(listed, ours, "{file}");
        }
    }

    /// The command that turns the sensors module on names the module as DKMS and the kernel do,
    /// and every way of installing it brings all of the module's source.
    #[test]
    fn the_sensors_module_is_packaged_as_its_command_expects() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| std::fs::read_to_string(repo.join(path)).unwrap();
        let command = read("scripts/sensors-module.sh");
        let value = |name: &str| -> String {
            command
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
                .unwrap_or_else(|| panic!("{name}"))
                .to_owned()
        };
        let dkms = read("kernel/sensors/dkms.conf");
        let name = value("SENSORS_DKMS");
        let module = value("SENSORS_MODULE");
        assert!(dkms.contains(&format!("\nPACKAGE_NAME=\"{name}\"\n")));
        assert!(dkms.contains(&format!("\nBUILT_MODULE_NAME[0]=\"{module}\"\n")));
        assert_eq!(module, crate::ids::SENSORS_MODULE);
        assert_eq!(
            value("SENSORS_STATUS"),
            format!("{}/status", paths::SENSORS_DEVICE)
        );
        assert_eq!(value("SENSORS_OPT_IN"), paths::SENSORS_OPT_IN);

        let mut sources: Vec<String> = std::fs::read_dir(repo.join("kernel/sensors"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_type().unwrap().is_file())
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        sources.sort_unstable();
        for (file, start) in [
            (
                "packaging/deb/build.sh",
                "for file in legion_control_sensors.c",
            ),
            (
                "packaging/arch/PKGBUILD",
                "for file in legion_control_sensors.c",
            ),
            (
                "scripts/install.sh",
                "SENSORS_FILES=(legion_control_sensors.c",
            ),
        ] {
            let text = read(file);
            let line = text
                .lines()
                .find(|l| l.trim_start().starts_with(start))
                .unwrap_or_else(|| panic!("{start} in {file}"));
            let mut installed: Vec<&str> = line
                .split([' ', '(', ')', ';'])
                .filter(|word| word.contains('.') || *word == "Makefile")
                .collect();
            installed.sort_unstable();
            assert_eq!(installed, sources, "{file}");
            assert!(text.contains("/usr/share/legion-control/sensors-module.sh"));
        }
        assert!(
            read("packaging/deb/legion-control-sensors")
                .contains("\nsource /usr/share/legion-control/sensors-module.sh\n")
        );

        // What the command writes is what the package's scripts look for.
        let opt_in = value("SENSORS_OPT_IN");
        for file in [
            "packaging/deb/postinst",
            "packaging/deb/postrm",
            "packaging/arch/legion-control-sensors-dkms.install",
        ] {
            assert!(read(file).contains(&opt_in), "{file}");
        }
        let postrm = read("packaging/deb/postrm");
        let mark = postrm
            .lines()
            .find_map(|l| l.strip_prefix("SENSORS_MARK='")?.strip_suffix('\''))
            .unwrap();
        let written = value("SENSORS_MARK").replace("\\\"", "\"");
        assert!(written.trim_matches('"').starts_with(mark), "{written}");
    }

    /// The kernel module's DMI allowlist and the install script's list are this one.
    #[test]
    fn the_kernel_module_and_the_install_script_know_the_same_machine_types() {
        let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let module =
            std::fs::read_to_string(format!("{repo}/kernel/legion_control_wmi.c")).unwrap();
        let start = module.find("lcw_allowlist[] = {").unwrap();
        let end = start + module[start..].find("};").unwrap();
        let mut listed: Vec<&str> = module[start..end]
            .split("DMI_EXACT_MATCH(DMI_PRODUCT_NAME, \"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .collect();
        listed.sort_unstable();
        let mut ours = module_machine_types();
        ours.sort_unstable();
        assert_eq!(listed, ours, "kernel/legion_control_wmi.c");
        assert_eq!(
            module[start..end]
                .matches("DMI_MATCH(DMI_SYS_VENDOR, \"LENOVO\")")
                .count(),
            ours.len(),
            "every entry matches the vendor too"
        );

        let script = std::fs::read_to_string(format!("{repo}/scripts/install.sh")).unwrap();
        let line = script
            .lines()
            .find_map(|l| l.strip_prefix("MODULE_MACHINE_TYPES=("))
            .and_then(|l| l.strip_suffix(')'))
            .unwrap();
        let mut script_list: Vec<&str> = line.split_whitespace().collect();
        script_list.sort_unstable();
        assert_eq!(script_list, ours, "scripts/install.sh");

        // The Debian package builds the module and enables the GPU services on the same ones.
        let postinst = std::fs::read_to_string(format!("{repo}/packaging/deb/postinst")).unwrap();
        let line = postinst
            .lines()
            .find_map(|l| l.strip_prefix("MODULE_MACHINE_TYPES=\""))
            .and_then(|l| l.strip_suffix('"'))
            .unwrap();
        let mut package_list: Vec<&str> = line.split_whitespace().collect();
        package_list.sort_unstable();
        assert_eq!(package_list, ours, "packaging/deb/postinst");

        // Both enable the GPU services on the machine types of the GPU modes.
        let mut gpu = gpu_unit_machine_types();
        gpu.sort_unstable();
        let line = script
            .lines()
            .find_map(|l| l.strip_prefix("GPU_MACHINE_TYPES=("))
            .and_then(|l| l.strip_suffix(')'))
            .unwrap();
        let mut script_list: Vec<&str> = line.split_whitespace().collect();
        script_list.sort_unstable();
        assert_eq!(script_list, gpu, "scripts/install.sh");
        let line = postinst
            .lines()
            .find_map(|l| l.strip_prefix("GPU_MACHINE_TYPES=\""))
            .and_then(|l| l.strip_suffix('"'))
            .unwrap();
        let mut package_list: Vec<&str> = line.split_whitespace().collect();
        package_list.sort_unstable();
        assert_eq!(package_list, gpu, "packaging/deb/postinst");

        // So do the Arch Linux package's scriptlets (packaging/arch).
        let arch_list = |file: &str, name: &str| -> Vec<String> {
            let text = std::fs::read_to_string(format!("{repo}/packaging/arch/{file}")).unwrap();
            let line = text
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{name}=\"")))
                .and_then(|l| l.strip_suffix('"'))
                .unwrap_or_else(|| panic!("{name} in packaging/arch/{file}"));
            let mut list: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            list.sort_unstable();
            list
        };
        assert_eq!(
            arch_list("legion-control-dkms.install", "_module_machine_types"),
            ours,
            "packaging/arch/legion-control-dkms.install"
        );
        assert_eq!(
            arch_list("legion-control.install", "_gpu_machine_types"),
            gpu,
            "packaging/arch/legion-control.install"
        );
        // The fake laptops' entries never reach them.
        for model in crate::fake::MAINLINE_TESTED {
            assert!(!gpu.contains(&model.machine_type), "{}", model.machine_type);
        }
    }

    #[test]
    fn the_reference_is_the_82rg_as_tested() {
        assert_eq!(reference(), of(FakeLaptop::new("82rg").sysfs()));
        assert_eq!(reference().case(), Case::Verified);
    }

    #[test]
    fn every_fake_laptop_has_its_case() {
        for name in Model::names() {
            let support = of(FakeLaptop::new(&name).sysfs());
            let case = match name.as_str() {
                "82rg" | "lll-0.0.20-7.0-unbound" | "lll-0.1.11-7.0" => Case::Verified,
                "82rg-other-bios" => Case::OtherBios("JUCN68WW"),
                "82rg-rtx3060" => Case::OtherGpu,
                "82rg-gpu-missing" => Case::GpuNotFound,
                "mainline-tested" | "mainline-tested-6.17" => Case::UserTested,
                _ => Case::NotTested,
            };
            assert_eq!(support.case(), case, "{name}");
        }
        // The GPU missing and another BIOS: the missing GPU keeps more off.
        let laptop = FakeLaptop::new("82rg-gpu-missing");
        laptop.put(paths::DMI_BIOS_VERSION, "JUCN99WW");
        assert_eq!(of(laptop.sysfs()).case(), Case::GpuNotFound);
        // Tested by users changes the words only: an empty list today. So is the list of models
        // their owner tested with the mainline drivers.
        assert!(USER_TESTED.is_empty());
        assert!(MAINLINE_TESTED.is_empty());
    }

    /// The machine types of the mainline list: each once, never a tested one, each with a
    /// function, a shipped one as Lenovo writes them and tested by users too, a test-only one
    /// under a name no Lenovo has.
    #[test]
    fn the_mainline_list_keeps_its_rules() {
        let shipped = MAINLINE_TESTED.iter().map(|m| (m, true));
        let fakes = crate::fake::MAINLINE_TESTED.iter().map(|m| (m, false));
        let mut seen = Vec::new();
        for (model, is_shipped) in shipped.chain(fakes) {
            let mt = model.machine_type;
            assert!(!seen.contains(&mt), "{mt}: twice");
            seen.push(mt);
            assert!(!TESTED.iter().any(|m| m.machine_type == mt), "{mt}");
            assert!(
                model.fan_speeds || model.gpu_modes || model.custom.is_some(),
                "{mt}: no function turned on"
            );
            // The start-up helper and the lock of Hybrid-Auto know NVIDIA GPUs only.
            if model.gpu_modes {
                assert_eq!(model.dgpu.0, 0x10de, "{mt}");
            }
            // Custom: the BIOS versions it was tested with, and only CPU limits, each once.
            if let Some(custom) = &model.custom {
                assert!(!custom.bios.is_empty(), "{mt}: no BIOS");
                for bios in custom.bios {
                    let lenovo = bios.len() == 8
                        && bios.ends_with("WW")
                        && bios
                            .chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
                    assert!(!is_shipped || lenovo, "{mt}: BIOS {bios}");
                }
                assert!(!custom.limits.is_empty(), "{mt}: no limit");
                for (i, limit) in custom.limits.iter().enumerate() {
                    assert!(limit.mainline_attribute().is_some(), "{mt}: {limit:?}");
                    assert!(!custom.limits[..i].contains(limit), "{mt}: {limit:?} twice");
                }
            }
            if is_shipped {
                let lenovo = mt.len() == 4
                    && mt
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
                assert!(lenovo, "{mt}: not a machine type");
                assert!(USER_TESTED.contains(&mt), "{mt}: not tested by users");
            } else {
                assert!(mt.starts_with("fake-"), "{mt}");
                assert!(mt.chars().any(|c| c.is_ascii_lowercase()), "{mt}");
                assert!(!USER_TESTED.contains(&mt), "{mt}");
                assert!(
                    !MAINLINE_TESTED.iter().any(|m| m.machine_type == mt),
                    "{mt}"
                );
            }
        }
        assert!(seen.contains(&crate::fake::MAINLINE_MACHINE_TYPE));
    }

    /// The test-only entries count on a fake tree only, never on the live system.
    #[test]
    fn fake_entries_never_reach_a_live_system() {
        let fake = crate::fake::MAINLINE_MACHINE_TYPE;
        assert_eq!(mainline_model(&Sysfs::new("/"), fake), None);
        let laptop = FakeLaptop::new("mainline-tested");
        assert_eq!(laptop.sysfs().machine_type().as_deref(), Some(fake));
        assert!(mainline_model(laptop.sysfs(), fake).is_some());
    }

    /// The list needs DMI's vendor exactly LENOVO and the machine type of its entry.
    #[test]
    fn a_listed_model_needs_lenovo_and_its_machine_type() {
        for vendor in [Some("Lenovo Group"), None] {
            let laptop = FakeLaptop::new("mainline-tested");
            match vendor {
                Some(vendor) => laptop.put(paths::DMI_SYS_VENDOR, vendor),
                None => laptop.remove(paths::DMI_SYS_VENDOR),
            }
            let support = of(laptop.sysfs());
            assert_eq!(support.status, ModelStatus::Basic, "{vendor:?}");
            assert!(!support.mainline_tested() && !support.firmware_fans());
        }
        let laptop = FakeLaptop::new("mainline-tested");
        laptop.put(paths::DMI_PRODUCT_NAME, "83F5");
        let support = of(laptop.sysfs());
        assert_eq!(support.status, ModelStatus::Basic);
        assert!(!support.mainline_tested() && !support.firmware_fans());
    }

    /// Our module bound with `force=1` on a listed model: none of its files is read, and the
    /// capabilities are those of any other model it was bound on.
    #[test]
    fn force_on_a_listed_model_reads_nothing_of_our_module() {
        let listed = crate::fake::MAINLINE_MACHINE_TYPE;
        // The reference laptop's tree under another machine type, with or without our module's
        // files: its WMI device and its hwmon device.
        let answers = |machine_type: &str, module: bool| {
            let laptop = FakeLaptop::new("82rg");
            laptop.put(paths::DMI_PRODUCT_NAME, machine_type);
            let sysfs = laptop.sysfs();
            if !module {
                laptop.remove(paths::LCW_WMI_DIR);
                let hwmon = std::fs::read_dir(sysfs.path(paths::HWMON_ROOT)).unwrap();
                for dir in hwmon.flatten().map(|entry| entry.path()) {
                    if read_trimmed(&dir.join("name")).as_deref() == Some(crate::ids::HWMON_NAME) {
                        std::fs::remove_dir_all(dir).unwrap();
                    }
                }
            }
            let support = of(sysfs);
            assert!(!support.module && !module_known(sysfs), "{machine_type}");
            assert!(!sysfs.module_in_use() && sysfs.find_hwmon().is_none());
            (support, sysfs.capabilities(), sysfs.state())
        };
        for listed in [listed, crate::fake::MAINLINE_FANS_MACHINE_TYPE] {
            let (support, caps, state) = answers(listed, true);
            assert!(support.mainline_tested() && support.firmware_fans());
            assert_eq!(support.status, ModelStatus::UserTested);
            // Not the GPU of the entry: no GPU modes.
            assert_eq!(support.gpu_control, GpuControl::None);
            assert!(caps.gpu_modes.is_empty());
            // Without the module's files the answers are the same: they do not depend on them.
            let (_, without_caps, without_state) = answers(listed, false);
            assert_eq!((&caps, &state), (&without_caps, &without_state));
        }
        // As on a model that is not listed, the reason for the GPU modes aside: the 82RG's
        // graphics card is not the entry's.
        let (_, caps, _) = answers(listed, true);
        let (other, untested, _) = answers("82WM", true);
        assert!(!other.mainline_tested());
        let gpu_modes = |caps: &Capabilities| {
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == Feature::GpuMode && u.value.is_none());
            entry.map(|u| u.code.clone())
        };
        assert_eq!(gpu_modes(&caps).as_deref(), Some(CODE_OTHER_GPU));
        assert_eq!(gpu_modes(&untested).as_deref(), Some(CODE_NOT_TESTED));
        // So is Custom mode's.
        let custom = |caps: &Capabilities| {
            let codes: Vec<&str> = caps
                .unavailable
                .iter()
                .filter(|u| {
                    (u.feature == Feature::ThermalMode && u.value.as_deref() == Some("custom"))
                        || (u.feature == Feature::CustomLimits && u.value.is_none())
                })
                .map(|u| u.code.as_str())
                .collect();
            codes.join(" ")
        };
        assert_eq!(custom(&caps), format!("{CODE_OTHER_GPU} {CODE_OTHER_GPU}"));
        assert_eq!(
            custom(&untested),
            format!("{CODE_NOT_TESTED} {CODE_NOT_TESTED}")
        );
        let without_gpu_modes = |caps: &Capabilities| {
            let mut caps = caps.clone();
            caps.unavailable.retain(|u| {
                !(u.feature == Feature::GpuMode && u.value.is_none()
                    || u.feature == Feature::ThermalMode && u.value.as_deref() == Some("custom")
                    || u.feature == Feature::CustomLimits && u.value.is_none())
            });
            caps
        };
        assert_same_answers(&without_gpu_modes(&caps), &without_gpu_modes(&untested));
        // An entry with the fan speeds alone: no difference at all.
        let (_, fans, _) = answers(crate::fake::MAINLINE_FANS_MACHINE_TYPE, true);
        assert_same_answers(&fans, &untested);
    }

    /// The capabilities of two laptops are the same apart from `model`, their reasons in any order.
    fn assert_same_answers(caps: &Capabilities, other: &Capabilities) {
        let in_order = |caps: &Capabilities| {
            let mut caps = caps.clone();
            caps.model.clear();
            caps.unavailable
                .sort_by_key(|u| format!("{:?} {:?}", u.feature, u.value));
            caps
        };
        assert_ne!(caps.model, other.model);
        assert_eq!(in_order(caps), in_order(other));
    }

    /// An entry without GPU modes changes the words, not what the service offers or reads: the
    /// same tree under an untested machine type gives the same capabilities and the same state.
    #[test]
    fn the_list_changes_no_answer_of_the_service() {
        let listed = FakeLaptop::new("mainline-tested");
        listed.put(
            paths::DMI_PRODUCT_NAME,
            crate::fake::MAINLINE_FANS_MACHINE_TYPE,
        );
        let untested = FakeLaptop::new("mainline-tested");
        untested.put(paths::DMI_PRODUCT_NAME, "83F5");
        assert!(listed.sysfs().support().mainline_tested());
        assert!(!untested.sysfs().support().mainline_tested());
        let caps = listed.sysfs().capabilities();
        let other = untested.sysfs().capabilities();
        assert!(caps.model.contains(crate::fake::MAINLINE_FANS_MACHINE_TYPE));
        assert_same_answers(&caps, &other);
        assert_eq!(listed.sysfs().state(), untested.sysfs().state());
    }

    /// Hybrid, Hybrid-Auto and iGPU only without our module: only for a Lenovo of a listed machine
    /// type whose entry has them, with the entry's GPU, and while the LenovoLegionLinux module is
    /// not loaded.
    #[test]
    fn gpu_modes_without_the_module_need_the_listed_type_and_gpu() {
        let laptop = FakeLaptop::new("mainline-tested");
        let support = of(laptop.sysfs());
        assert_eq!(support.gpu_control, GpuControl::WithoutMux);
        assert_eq!(support.gpu_modes_refusal(), None);
        // Our module's features stay off all the same; Custom goes through lenovo-wmi-other.
        assert_eq!(support.gpu_refusal().unwrap().code, CODE_NOT_TESTED);
        assert_eq!(support.custom_refusal().unwrap().code, CODE_NOT_TESTED);
        assert_eq!(support.custom_mode_refusal(), None);
        let caps = laptop.sysfs().capabilities();
        assert_eq!(caps.gpu_modes, [GpuMode::Hybrid]);

        let dgpu = "/sys/bus/pci/devices/0000:02:00.0";
        type Change = fn(&FakeLaptop, &str);
        let cases: [(&str, Change, ModelStatus, &str); 7] = [
            (
                "an untested machine type",
                |l, _| l.put(paths::DMI_PRODUCT_NAME, "83F5"),
                ModelStatus::Basic,
                CODE_NOT_TESTED,
            ),
            (
                "an entry without GPU modes",
                |l, _| {
                    l.put(
                        paths::DMI_PRODUCT_NAME,
                        crate::fake::MAINLINE_FANS_MACHINE_TYPE,
                    )
                },
                ModelStatus::UserTested,
                CODE_NOT_TESTED,
            ),
            (
                "another vendor",
                |l, _| l.put(paths::DMI_SYS_VENDOR, "Lenovo Group"),
                ModelStatus::Basic,
                CODE_NOT_TESTED,
            ),
            (
                "another graphics card",
                |l, d| l.put(&format!("{d}/device"), "0x2c18"),
                ModelStatus::UserTested,
                CODE_OTHER_GPU,
            ),
            (
                "a graphics card whose id cannot be read",
                |l, d| l.unreadable(&format!("{d}/device")),
                ModelStatus::UserTested,
                CODE_OTHER_GPU,
            ),
            (
                "no graphics card on the bus",
                |l, d| l.remove(d),
                ModelStatus::UserTested,
                CODE_GPU_NOT_FOUND,
            ),
            (
                "the LenovoLegionLinux module",
                |l, _| l.bind_lll(),
                ModelStatus::UserTested,
                CODE_CONFLICTING_MODULE,
            ),
        ];
        for (case, change, status, code) in cases {
            let laptop = FakeLaptop::new("mainline-tested");
            change(&laptop, dgpu);
            let support = of(laptop.sysfs());
            assert_eq!(support.status, status, "{case}");
            assert_eq!(support.gpu_control, GpuControl::None, "{case}");
            assert_eq!(support.gpu_modes_refusal().unwrap().code, code, "{case}");
            let caps = laptop.sysfs().capabilities();
            assert!(caps.gpu_modes.is_empty(), "{case}");
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == Feature::GpuMode && u.value.is_none());
            assert_eq!(entry.unwrap().code, code, "{case}");
        }
        // The GPU elsewhere on the bus is found all the same.
        let laptop = FakeLaptop::new("mainline-tested");
        let moved = laptop.sysfs().path("/sys/bus/pci/devices/0000:03:00.0");
        std::fs::rename(laptop.sysfs().path(dgpu), moved).unwrap();
        assert_eq!(of(laptop.sysfs()).gpu_control, GpuControl::WithoutMux);

        // Everywhere else the GPU modes have the reasons they had, but where the
        // LenovoLegionLinux module is bound to a machine type of our module.
        for name in Model::names() {
            let support = of(FakeLaptop::new(&name).sysfs());
            if support.module && support.conflicting_module() {
                assert_eq!(support.gpu_modes_refusal(), support.lll_refusal(), "{name}");
            } else if !name.starts_with("mainline-tested") {
                assert_eq!(support.gpu_modes_refusal(), support.gpu_refusal(), "{name}");
            }
        }
    }

    /// What the list leaves of capabilities that offer everything: Hybrid, with dGPU only refused,
    /// Custom with the entry's CPU limits, and nothing of our module.
    #[test]
    fn restrict_on_a_listed_model() {
        use CustomLimit::{CpuLongTerm, CpuPeak, CpuShortTerm, CpuTempLimit};
        // The reference laptop offers everything.
        let everything = FakeLaptop::new("82rg").sysfs().capabilities();
        assert!(everything.fan_sensors && everything.win_key_lock && everything.touchpad_lock);
        assert!(everything.panel_overdrive && everything.fan_full_speed);
        assert!(everything.fan_curve.is_some() && everything.gpu_overclock.is_some());
        assert!(everything.thermal_modes.contains(&ThermalMode::Custom));
        assert_eq!(everything.custom_limits.len(), CustomLimit::ALL.len());
        assert_eq!(everything.gpu_modes, [GpuMode::Hybrid, GpuMode::Dgpu]);
        let mut caps = everything.clone();
        let support = of(FakeLaptop::new("mainline-tested").sysfs());
        support.restrict(&mut caps);
        assert!(!caps.fan_sensors && !caps.win_key_lock && !caps.touchpad_lock);
        assert!(!caps.panel_overdrive && !caps.fan_full_speed);
        assert!(caps.fan_curve.is_none() && caps.gpu_overclock.is_none());
        assert_eq!(caps.gpu_modes, [GpuMode::Hybrid]);
        // Custom as far as the entry allows it: its four CPU limits, no GPU limit.
        assert!(caps.thermal_modes.contains(&ThermalMode::Custom));
        let limits: Vec<CustomLimit> = caps.custom_limits.iter().map(|r| r.limit).collect();
        assert_eq!(limits, [CpuLongTerm, CpuShortTerm, CpuPeak, CpuTempLimit]);
        let entry = |caps: &Capabilities, feature: Feature, value: Option<&str>| {
            caps.unavailable
                .iter()
                .find(|u| u.feature == feature && u.value.as_deref() == value)
                .map(|u| u.code.clone())
        };
        let not_tested = Some(CODE_NOT_TESTED.to_owned());
        assert_eq!(entry(&caps, Feature::GpuMode, Some("dgpu")), not_tested);
        assert_eq!(entry(&caps, Feature::GpuMode, None), None);
        assert_eq!(entry(&caps, Feature::CustomLimits, None), None);
        assert_eq!(entry(&caps, Feature::ThermalMode, Some("custom")), None);
        for feature in [
            Feature::FanSensors,
            Feature::WinKeyLock,
            Feature::TouchpadLock,
            Feature::PanelOverdrive,
            Feature::FanFullSpeed,
            Feature::FanCurve,
            Feature::GpuOverclock,
        ] {
            assert_eq!(entry(&caps, feature, None), not_tested, "{feature:?}");
        }
        // One entry for each feature and value.
        let mut seen = Vec::new();
        for u in &caps.unavailable {
            let key = (u.feature, u.value.clone());
            assert!(!seen.contains(&key), "twice {key:?}");
            seen.push(key);
        }

        // An entry without Custom: off, as on any untested model.
        let laptop = FakeLaptop::new("mainline-tested");
        laptop.put(
            paths::DMI_PRODUCT_NAME,
            crate::fake::MAINLINE_FANS_MACHINE_TYPE,
        );
        let mut caps = everything.clone();
        of(laptop.sysfs()).restrict(&mut caps);
        assert!(!caps.thermal_modes.contains(&ThermalMode::Custom));
        assert!(caps.custom_limits.is_empty() && !caps.mainline_custom);
        for (feature, value) in [
            (Feature::CustomLimits, None),
            (Feature::ThermalMode, Some("custom")),
        ] {
            assert_eq!(entry(&caps, feature, value), not_tested, "{feature:?}");
        }
    }

    /// Custom through lenovo-wmi-other: only with the entry's graphics card and BIOS, and while the
    /// LenovoLegionLinux module is not loaded. The GPU modes do not depend on the BIOS.
    #[test]
    fn a_listed_model_needs_its_graphics_card_and_bios() {
        let dgpu = "/sys/bus/pci/devices/0000:02:00.0";
        type Change = fn(&FakeLaptop, &str);
        let cases: [(&str, Change, &str, bool); 7] = [
            (
                "another BIOS",
                |l, _| l.put(paths::DMI_BIOS_VERSION, "Q7CN99WW"),
                CODE_OTHER_BIOS,
                true,
            ),
            (
                "no BIOS version",
                |l, _| l.remove(paths::DMI_BIOS_VERSION),
                CODE_OTHER_BIOS,
                true,
            ),
            (
                "another graphics card",
                |l, d| l.put(&format!("{d}/device"), "0x2c18"),
                CODE_OTHER_GPU,
                false,
            ),
            (
                "no graphics card on the bus",
                |l, d| l.remove(d),
                CODE_GPU_NOT_FOUND,
                false,
            ),
            (
                "the LenovoLegionLinux module",
                |l, _| l.bind_lll(),
                CODE_CONFLICTING_MODULE,
                false,
            ),
            (
                "an entry without Custom",
                |l, _| {
                    l.put(
                        paths::DMI_PRODUCT_NAME,
                        crate::fake::MAINLINE_FANS_MACHINE_TYPE,
                    )
                },
                CODE_NOT_TESTED,
                false,
            ),
            (
                "an untested machine type",
                |l, _| l.put(paths::DMI_PRODUCT_NAME, "83F5"),
                CODE_NOT_TESTED,
                false,
            ),
        ];
        for (case, change, code, gpu_modes) in cases {
            let laptop = FakeLaptop::new("mainline-tested");
            change(&laptop, dgpu);
            let support = of(laptop.sysfs());
            assert_eq!(support.custom_mode_refusal().unwrap().code, code, "{case}");
            assert_eq!(support.mainline_custom_limits(), None, "{case}");
            assert!(!support.custom, "{case}");
            let caps = laptop.sysfs().capabilities();
            assert!(!caps.thermal_modes.contains(&ThermalMode::Custom), "{case}");
            assert!(
                caps.custom_limits.is_empty() && !caps.mainline_custom,
                "{case}"
            );
            for (feature, value) in [
                (Feature::ThermalMode, Some("custom")),
                (Feature::CustomLimits, None),
            ] {
                let entry = caps
                    .unavailable
                    .iter()
                    .find(|u| u.feature == feature && u.value.as_deref() == value)
                    .unwrap();
                assert_eq!(entry.code, code, "{case}: {feature:?}");
            }
            assert_eq!(caps.gpu_modes == [GpuMode::Hybrid], gpu_modes, "{case}");
            if code == CODE_OTHER_BIOS {
                let reason = support.custom_mode_refusal().unwrap().reason;
                assert_eq!(reason, "tested with BIOS Q7CN30WW only");
                // The badge stays.
                assert_eq!(support.case(), Case::UserTested);
                assert_eq!(support.tested_bios, Some("Q7CN30WW"));
            }
        }
        // Everywhere else Custom has the reasons it had.
        for name in Model::names() {
            if !name.starts_with("mainline-tested") {
                let support = of(FakeLaptop::new(&name).sysfs());
                assert_eq!(
                    support.custom_mode_refusal(),
                    support.custom_refusal(),
                    "{name}"
                );
            }
        }
    }

    /// The machine types of the confirmed fan readings: exactly the two whose sources were checked,
    /// each once, as Lenovo writes them, never one with an entry of its own (tested by the project
    /// or by its owner), each with a short credit and no link.
    #[test]
    fn the_confirmed_fan_readings_keep_their_rules() {
        let mut seen = Vec::new();
        for entry in FAN_READINGS_CONFIRMED {
            let mt = entry.machine_type;
            assert!(!seen.contains(&mt), "{mt}: twice");
            seen.push(mt);
            let lenovo = mt.len() == 4
                && mt
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
            assert!(lenovo, "{mt}: not a machine type");
            assert!(!TESTED.iter().any(|m| m.machine_type == mt), "{mt}");
            let mut mainline = MAINLINE_TESTED.iter().chain(crate::fake::MAINLINE_TESTED);
            assert!(!mainline.any(|m| m.machine_type == mt), "{mt}");
            for text in [entry.by, entry.source] {
                assert!(
                    !text.trim().is_empty() && text.len() <= 24,
                    "{mt}: {text:?}"
                );
                assert!(!text.contains("://") && !text.contains(['{', '}']), "{mt}");
            }
            assert_eq!(confirmed_fan_readings(mt), Some(entry));
        }
        assert_eq!(seen, ["83NN", "83KY"]);
        assert_eq!(confirmed_fan_readings("83nn"), None, "as Lenovo writes it");
        assert_eq!(confirmed_fan_readings("82RG"), None);
    }

    /// A confirmation of the fan readings turns on those readings in the app and nothing else: the
    /// support, the capabilities and the state are those of the same laptop under an untested
    /// machine type, the badge included.
    #[test]
    fn confirmed_fan_readings_change_nothing_but_the_fans() {
        let untested = FakeLaptop::new("83nn-linux-7.2");
        untested.put(paths::DMI_PRODUCT_NAME, "83F5");
        let basic = of(untested.sysfs());
        assert!(!basic.firmware_fans() && basic.fan_readings_confirmed().is_none());
        assert_eq!(basic.case(), Case::NotTested);
        for machine_type in ["83NN", "83KY"] {
            let laptop = FakeLaptop::new("83nn-linux-7.2");
            laptop.put(paths::DMI_PRODUCT_NAME, machine_type);
            let support = of(laptop.sysfs());
            assert!(support.firmware_fans(), "{machine_type}");
            let confirmed = support.fan_readings_confirmed().unwrap();
            assert_eq!(confirmed.machine_type, machine_type);
            assert_eq!(support.status, ModelStatus::Basic, "{machine_type}");
            assert_eq!(support.case(), Case::NotTested, "{machine_type}");
            assert!(!support.mainline_tested() && !support.module && !support.custom);
            assert!(!module_known(laptop.sysfs()), "{machine_type}");
            let mut without = support.clone();
            without.fan_readings = None;
            assert_eq!(without, basic, "{machine_type}");
            assert_same_answers(
                &laptop.sysfs().capabilities(),
                &untested.sysfs().capabilities(),
            );
            assert_eq!(laptop.sysfs().state(), untested.sysfs().state());
        }
        // The service offers the same as on the untested twin.
        let laptop = FakeLaptop::new("83nn-linux-7.2");
        let twin = FakeLaptop::new("83f5-linux-7.2");
        assert!(of(laptop.sysfs()).firmware_fans() && !of(twin.sysfs()).firmware_fans());
        let without_bios = |caps: Capabilities| Capabilities {
            bios_version: String::new(),
            ..caps
        };
        assert_same_answers(
            &without_bios(laptop.sysfs().capabilities()),
            &without_bios(twin.sysfs().capabilities()),
        );
    }

    /// The confirmation counts only for a Lenovo of that machine type; it reads the same with the
    /// LenovoLegionLinux module loaded, as reading the fans changes nothing.
    #[test]
    fn confirmed_fan_readings_need_lenovo_and_the_machine_type() {
        for vendor in [Some("Lenovo Group"), None] {
            let laptop = FakeLaptop::new("83nn-linux-7.2");
            match vendor {
                Some(vendor) => laptop.put(paths::DMI_SYS_VENDOR, vendor),
                None => laptop.remove(paths::DMI_SYS_VENDOR),
            }
            let support = of(laptop.sysfs());
            assert!(!support.firmware_fans(), "{vendor:?}");
            assert!(support.fan_readings_confirmed().is_none(), "{vendor:?}");
        }
        for machine_type in ["83nn", "83NNX", ""] {
            let laptop = FakeLaptop::new("83nn-linux-7.2");
            laptop.put(paths::DMI_PRODUCT_NAME, machine_type);
            assert!(!of(laptop.sysfs()).firmware_fans(), "{machine_type:?}");
        }
        let laptop = FakeLaptop::new("83nn-linux-7.2");
        laptop.bind_lll();
        let support = of(laptop.sysfs());
        assert!(support.conflicting_module() && support.firmware_fans());
        // The tested laptop keeps what it had, and so does a listed model: their own entries.
        assert_eq!(reference().fan_readings_confirmed(), None);
        let listed = of(FakeLaptop::new("mainline-tested").sysfs());
        assert!(listed.firmware_fans() && listed.fan_readings_confirmed().is_none());
    }

    /// The machine types whose sensors LenovoLegionLinux confirmed: exactly the twenty whose sources
    /// were checked, each once, as Lenovo writes them, with the BIOS family as Lenovo writes it,
    /// never one with an entry of its own, each with a short credit and no link.
    #[test]
    fn the_lll_confirmed_list_keeps_its_rules() {
        let mut seen = Vec::new();
        for entry in LLL_CONFIRMED {
            let mt = entry.machine_type;
            assert!(!seen.contains(&mt), "{mt}: twice");
            seen.push(mt);
            let lenovo = |s: &str| {
                s.len() == 4
                    && s.chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            };
            assert!(lenovo(mt), "{mt}: not a machine type");
            assert!(lenovo(entry.bios_prefix), "{mt}: {}", entry.bios_prefix);
            assert!(entry.bios_prefix.ends_with("CN"), "{mt}");
            assert!(!TESTED.iter().any(|m| m.machine_type == mt), "{mt}");
            let mut mainline = MAINLINE_TESTED.iter().chain(crate::fake::MAINLINE_TESTED);
            assert!(!mainline.any(|m| m.machine_type == mt), "{mt}");
            assert!(confirmed_fan_readings(mt).is_none(), "{mt}");
            let source = entry.source.place();
            assert!(!source.trim().is_empty() && source.len() <= 24, "{mt}");
            assert!((1..=2).contains(&entry.fans), "{mt}");
            assert!(
                !source.contains("://") && !source.contains(['{', '}']),
                "{mt}"
            );
            let bios = format!("{}26WW", entry.bios_prefix);
            assert_eq!(lll_entry(mt, Some(&bios)), Some(entry));
            assert_eq!(lll_entry(mt, Some("XXCN26WW")), None, "{mt}");
            assert_eq!(lll_entry(mt, None), None, "{mt}");
        }
        assert_eq!(
            seen,
            [
                "83DH", "82JQ", "82JU", "82JH", "82JK", "82UH", "82WM", "82TD", "82WK", "83F5",
                "83NX", "83M0", "83F3", "83N2", "83S0", "83LY", "83DF", "83DG", "83GS", "83Q7"
            ]
        );
        // Where the module reads in the EC, and where through WMI.
        let ec: Vec<&str> = LLL_CONFIRMED
            .iter()
            .filter(|e| e.access == LllAccess::Ec)
            .map(|e| e.machine_type)
            .collect();
        assert_eq!(ec, ["82JQ", "82JU", "82JH", "82JK", "82UH"]);
        // Fan 2 of the 83S0 reads fan 1's speed; the 83M0 and 83F3 only their owners confirmed, in
        // that project's issues; the 83Q7's issue its notes of the tests name.
        let only = |keep: fn(&LllSensors) -> bool| -> Vec<&str> {
            let entries = LLL_CONFIRMED.iter().filter(|e| keep(e));
            entries.map(|e| e.machine_type).collect()
        };
        assert_eq!(only(|e| e.fans != 2), ["83S0"]);
        assert_eq!(
            only(|e| matches!(e.source, LllSource::Owner(_))),
            ["83M0", "83F3"]
        );
        assert_eq!(
            lll_entry("83Q7", Some("T2CN33WW")).unwrap().source,
            LllSource::Project("GitHub #504")
        );
        assert_eq!(LllAccess::Ec.every(), Duration::from_secs(1));
        assert_eq!(LllAccess::Wmi.every(), Duration::from_secs(5));
        assert_eq!(
            lll_entry("83n2", Some("S2CN26WW")),
            None,
            "as Lenovo writes it"
        );
        assert_eq!(lll_entry("82RG", Some("JUCN68WW")), None);
    }

    /// The sensors through LenovoLegionLinux need every precondition:
    /// the machine type with its BIOS family, that module bound to the device of the running
    /// kernel and 0.0.32 or newer, ours not bound, one legion_hwmon, and for the service `force=N`.
    #[test]
    fn the_sensors_through_lll_need_every_precondition() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let support = of(laptop.sysfs());
        let entry = support.lll_sensors().unwrap();
        assert_eq!(entry.machine_type, "83N2");
        assert_eq!(entry.access, LllAccess::Wmi);
        assert_eq!(entry.source, LllSource::Project("FEATURES_AND_TESTING.md"));
        assert_eq!(entry.fans, 2);
        let caps = laptop.sysfs().capabilities();
        assert!(caps.lll_sensors);
        // For the load whose `force` was read.
        assert!(caps.lll_instance.is_some());
        assert_eq!(caps.lll_instance, lll::instance(laptop.sysfs()));
        type Change = fn(&FakeLaptop);
        let cases: [(&str, Change); 10] = [
            ("another BIOS family", |l| {
                l.put(paths::DMI_BIOS_VERSION, "S9CN26WW\n")
            }),
            ("no BIOS version", |l| l.remove(paths::DMI_BIOS_VERSION)),
            ("another vendor", |l| {
                l.put(paths::DMI_SYS_VENDOR, "Lenovo Group\n")
            }),
            ("an unlisted machine type of that BIOS family", |l| {
                l.put(paths::DMI_PRODUCT_NAME, "83F0\n")
            }),
            ("a machine type of the mainline list", |l| {
                let listed = crate::fake::MAINLINE_FANS_MACHINE_TYPE;
                l.put(paths::DMI_PRODUCT_NAME, &format!("{listed}\n"))
            }),
            ("our module bound too", FakeLaptop::bind_our_module),
            ("that module not bound", |l| {
                l.remove("/sys/bus/platform/drivers/legion/legion")
            }),
            ("a kernel before 7.0", |l| {
                l.put(paths::KERNEL_RELEASE, "6.18.2\n")
            }),
            ("a release before 0.0.32", |l| {
                l.remove("/sys/devices/platform/legion/fancurve_speed_unit")
            }),
            ("two devices called legion_hwmon", |l| {
                l.put("/sys/class/hwmon/hwmon30/name", "legion_hwmon\n")
            }),
        ];
        for (case, change) in cases {
            let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
            change(&laptop);
            assert_eq!(of(laptop.sysfs()).lll_sensors(), None, "{case}");
            let caps = laptop.sysfs().capabilities();
            assert!(!caps.lll_sensors && caps.lll_instance.is_none(), "{case}");
        }
        // `force` alone the support list cannot see (root's alone); the capabilities ask it.
        let set_force = |laptop: &FakeLaptop, value: Option<&str>| {
            let file = "/sys/module/legion_laptop/parameters/force";
            laptop.remove(file);
            match value {
                Some(value) => laptop.put(file, value),
                None => laptop.unreadable(file),
            }
        };
        for force in [Some("Y\n"), None] {
            let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
            set_force(&laptop, force);
            assert!(of(laptop.sysfs()).lll_sensors().is_some(), "{force:?}");
            let caps = laptop.sysfs().capabilities();
            assert!(
                !caps.lll_sensors && caps.lll_instance.is_none(),
                "{force:?}"
            );
        }
        // The 82RG is a tested machine type: never, also with the module bound and ours not.
        let laptop = FakeLaptop::new("lll-0.1.11-7.0");
        laptop.remove(paths::LCW_WMI_DIR);
        laptop.remove("/sys/class/hwmon/hwmon11");
        assert!(lll::sensors_dir(laptop.sysfs()).is_some());
        assert_eq!(of(laptop.sysfs()).lll_sensors(), None);
        assert_eq!(of(laptop.sysfs()).lll_confirmed(), None);
    }

    /// A confirmation of the sensors by LenovoLegionLinux turns on their reading in the app and
    /// nothing else: the support, the capabilities and the state are those of the same laptop
    /// under a machine type of the same BIOS family that is not listed, the badge included.
    #[test]
    fn the_sensors_through_lll_change_nothing_but_the_sensors() {
        let listed = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let twin = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        twin.put(paths::DMI_PRODUCT_NAME, "83F0\n");
        let support = of(listed.sysfs());
        let basic = of(twin.sysfs());
        assert!(support.lll_sensors().is_some() && basic.lll_sensors().is_none());
        assert_eq!(support.case(), Case::NotTested);
        assert_eq!(support.status, ModelStatus::Basic);
        assert!(!support.firmware_fans() && !support.module && !support.custom);
        let mut without = support.clone();
        without.lll_confirmed = None;
        without.lll_ready = false;
        assert_eq!(without, basic);
        let caps = listed.sysfs().capabilities();
        assert!(caps.lll_sensors);
        let others = Capabilities {
            lll_sensors: false,
            lll_instance: None,
            ..caps
        };
        assert_same_answers(&others, &twin.sysfs().capabilities());
        assert_eq!(listed.sysfs().state(), twin.sysfs().state());
    }

    #[test]
    fn tested_machine_types_have_a_known_gpu_address() {
        assert!(dgpu_known("82RG"));
        assert!(!dgpu_known("83F5") && !dgpu_known(""));
    }
}
