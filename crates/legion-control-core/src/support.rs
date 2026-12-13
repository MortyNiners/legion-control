//! Which configurations the project tested, and what each of them may use (docs/ARCHITECTURE.md,
//! safety rule 6). The one list for the service, its GPU start-up helper and the app:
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
//!
//! "Tested by users" changes the words only; an entry of `MAINLINE_TESTED` adds what its owner
//! tested. While the LenovoLegionLinux module is loaded, Custom and the fan curve stay off
//! everywhere: both modules change the same settings. So do the GPU modes of an entry of
//! `MAINLINE_TESTED`: that module can move the MUX while the system runs.
//!
//! [`of`] reads only DMI, the PCI ids the kernel caches and the list of loaded modules: it calls no
//! firmware, never wakes the NVIDIA GPU and works before udev. An unreadable or unknown value
//! always means less.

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
/// kernel module of ours (docs/ARCHITECTURE.md, rule 6). Every function is off unless its field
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

/// DMI `sys_vendor` of every machine type above (the kernel module matches it too).
const VENDOR: &str = "LENOVO";

/// The kernel module of LenovoLegionLinux. It drives the same firmware settings: with it loaded,
/// Custom mode and the fan curve would be changed by two programs.
pub const LENOVO_LEGION_LINUX_MODULE: &str = "legion_laptop";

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
    /// The LenovoLegionLinux module is loaded.
    conflict: bool,
    /// The entry of `MAINLINE_TESTED`, never on a machine type of `TESTED`.
    mainline: Option<&'static MainlineModel>,
}

/// What this laptop may use. Reads DMI, the cached PCI ids and `/sys/module` only.
pub fn of(sysfs: &Sysfs) -> Support {
    let dmi = |path: &str| read_trimmed(&sysfs.path(path)).filter(|s| !s.is_empty());
    let lenovo = dmi(paths::DMI_SYS_VENDOR).as_deref() == Some(VENDOR);
    let machine_type = sysfs.machine_type().filter(|_| lenovo);
    let conflict = std::fs::symlink_metadata(
        sysfs
            .path(paths::SYS_MODULE)
            .join(LENOVO_LEGION_LINUX_MODULE),
    )
    .is_ok();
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
            mainline,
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
        mainline: None,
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
        mainline: None,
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
    /// The LenovoLegionLinux module is loaded.
    pub fn conflicting_module(&self) -> bool {
        self.conflict
    }

    /// Its owner tested this machine type with the mainline drivers alone: an entry of
    /// `MAINLINE_TESTED`.
    pub fn mainline_tested(&self) -> bool {
        self.mainline.is_some()
    }

    /// The app may show the fan speeds of lenovo-wmi-other's hwmon device on the Dashboard and the
    /// Performance page: its owner tested them.
    pub fn firmware_fans(&self) -> bool {
        self.mainline.is_some_and(|m| m.fan_speeds)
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
    /// LenovoLegionLinux module is not loaded (it changes the same settings), the GPU and the BIOS
    /// are the tested ones. The order of [`Self::custom_refusal`].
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

    /// Why the GPU modes stay off, when they do: as [`Self::gpu_refusal`], but on a machine type
    /// of `MAINLINE_TESTED` whose owner tested them without our module (Hybrid, Hybrid-Auto and
    /// iGPU only, [`GpuControl::WithoutMux`]) only while the LenovoLegionLinux module is loaded
    /// (it can move the MUX while the system runs) or the GPU is not the tested one.
    pub fn gpu_modes_refusal(&self) -> Option<Refusal> {
        match self.mainline {
            Some(model) if model.gpu_modes => {
                if self.conflict {
                    Some(conflict_refusal())
                } else {
                    self.dgpu_refusal()
                }
            }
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
        let Some(refusal) = self.gpu_refusal() else {
            return;
        };
        caps.gpu_overclock = None;
        refuse(caps, Feature::GpuOverclock, None, &refusal);
        match self.gpu_control {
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

/// Why something that the LenovoLegionLinux module changes too stays off while it is loaded.
fn conflict_refusal() -> Refusal {
    Refusal::new(
        format!(
            "the LenovoLegionLinux kernel module ({LENOVO_LEGION_LINUX_MODULE}) is loaded and \
             changes the same settings"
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

    /// Every fake laptop: its status, the kernel module's features, Custom and the GPU.
    const TREES: [(&str, ModelStatus, bool, bool, GpuControl); 15] = [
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
            let profiled = matches!(name, "82rg" | "82rg-other-bios");
            assert_eq!(support.profile.is_some(), profiled, "{name}");
            assert_eq!(
                support.tested_bios,
                (name == "82rg-other-bios").then_some("JUCN68WW"),
                "{name}"
            );
            // Only the fake laptops of the test-only entry are on the mainline list.
            let listed = name.starts_with("mainline-tested");
            assert_eq!(support.mainline_tested(), listed, "{name}");
            assert_eq!(support.firmware_fans(), listed, "{name}");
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

    #[test]
    fn the_lenovo_legion_linux_module_turns_custom_and_the_curve_off() {
        let laptop = FakeLaptop::new("82rg");
        laptop.put("/sys/module/legion_laptop/refcnt", "0");
        let support = of(laptop.sysfs());
        assert!(support.conflicting_module() && !support.custom);
        assert_eq!(support.gpu_control, GpuControl::Full);
        let caps = laptop.sysfs().capabilities();
        assert!(!caps.thermal_modes.contains(&ThermalMode::Custom));
        assert!(caps.fan_curve.is_none() && caps.custom_limits.is_empty());
        for (feature, value) in [
            (Feature::ThermalMode, Some("custom")),
            (Feature::FanCurve, None),
            (Feature::CustomLimits, None),
        ] {
            let entry = caps
                .unavailable
                .iter()
                .find(|u| u.feature == feature && u.value.as_deref() == value)
                .unwrap();
            assert_eq!(entry.code, CODE_CONFLICTING_MODULE, "{feature:?}");
            assert!(entry.reason.contains("LenovoLegionLinux"));
        }
        // The rest stays.
        assert!(caps.fan_sensors && caps.panel_overdrive && caps.fan_full_speed);
        assert!(caps.gpu_overclock.is_some() && !caps.gpu_modes.is_empty());
        // On the tree where it is loaded next to the mainline driver, the model is not tested
        // in the first place.
        let lll = of(FakeLaptop::new("lll-0.0.20-6.18").sysfs());
        assert!(lll.conflicting_module());
        assert_eq!(lll.custom_refusal().unwrap().code, CODE_NOT_TESTED);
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
                "82rg" => Case::Verified,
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
                |l, _| l.put("/sys/module/legion_laptop/refcnt", "0"),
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

        // Everywhere else the GPU modes have the reasons they had.
        for name in Model::names() {
            let support = of(FakeLaptop::new(&name).sysfs());
            if !name.starts_with("mainline-tested") {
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
                |l, _| l.put("/sys/module/legion_laptop/refcnt", "0"),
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

    #[test]
    fn tested_machine_types_have_a_known_gpu_address() {
        assert!(dgpu_known("82RG"));
        assert!(!dgpu_known("83F5") && !dgpu_known(""));
    }
}
