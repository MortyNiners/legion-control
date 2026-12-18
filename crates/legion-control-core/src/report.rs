//! "Send my model's data": what the kernel shows about this laptop, for a report on GitHub
//! The user reads it, copies or saves it and posts it
//! themselves; nothing is sent.
//!
//! It needs no root, reads only what the kernel already holds and calls no firmware: no
//! `current_value`, no `fanN_input`, no `profile`, no `charge_types`, no file of our kernel
//! module, no file of the LenovoLegionLinux module (only whether fixed names exist, and the driver
//! of GameZone's WMI device), no PCI config space, no NVML, so a sleeping GPU stays asleep.
//! [`Sysfs`] gives the root, so the tests run it on the fake laptops.
//!
//! Privacy:
//! * A fixed list of fields, each with the format it may have; anything else is
//!   [`OMITTED`]. Folders of device names are never listed as they are: only fixed names
//!   and prefixes (LED names hold network cards, battery names game controllers' addresses).
//! * Never read: serial numbers, UUIDs, asset tags, MAC addresses, the machine id, EDID, the
//!   kernel command line, the content of ACPI tables.
//! * The three free texts (model name, CPU name, distribution) are also omitted when they hold
//!   the user's or the computer's name as a whole word ([`Context::personal_names`]).
//! * No identifier and no time, not even a hash.

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::{
    lll::{self, Lll},
    model::Unavailable,
    paths,
    read::{GpuKind, Sysfs, parse_kernel_version, read_trimmed},
    support::{self, ModelStatus},
};

/// The first key of every report.
pub const FORMAT: &str = "legion-control-model-report/1";
/// In place of a value that does not have the format its field allows.
pub const OMITTED: &str = "omitted";

/// The modules whose presence the report gives.
pub const MODULES: [&str; 19] = [
    "legion_control_wmi",
    "legion_laptop",
    "ideapad_laptop",
    "lenovo_wmi_gamezone",
    "lenovo_wmi_other",
    "lenovo_wmi_capdata",
    "lenovo_wmi_capdata01",
    "lenovo_wmi_events",
    "lenovo_wmi_helpers",
    "lenovo_wmi_hotkey_utilities",
    "lenovo_wmi_camera",
    "amd_pmf",
    "yogafan",
    "nvidia",
    "nouveau",
    "amdgpu",
    "i915",
    "xe",
    "acpi_call",
];

/// The names of the platform profile the kernel knows. Any other word is [`OMITTED`].
const PROFILE_NAMES: [&str; 8] = [
    "low-power",
    "cool",
    "quiet",
    "balanced",
    "balanced-performance",
    "performance",
    "max-power",
    "custom",
];

/// The ideapad files the report names, when present.
const IDEAPAD_FILES: [&str; 6] = [
    "camera_power",
    "conservation_mode",
    "fan_mode",
    "fn_lock",
    "usb_charging",
    "touchpad",
];

/// The battery files the report names, when present. Their content is not read.
const BATTERY_FILES: [&str; 9] = [
    "charge_types",
    "charge_behaviour",
    "charge_control_start_threshold",
    "charge_control_end_threshold",
    "cycle_count",
    "energy_full",
    "energy_full_design",
    "charge_full",
    "charge_full_design",
];

/// The hwmon chips whose fan files the report names.
const FAN_CHIPS: [&str; 4] = [
    "legion_control",
    "lenovo_wmi_other",
    "legion_hwmon",
    "yogafan",
];

/// Files of the LenovoLegionLinux module whose existence the report gives, never their content:
/// where they are and their names. Together they tell its release apart, since it has no version
/// to read (`kernel_module/legion-laptop.c`, https://github.com/johnfanv2/LenovoLegionLinux):
/// `battery_conservation` came with 0.0.27, `fancurve_speed_unit` with 0.0.32,
/// `cpu_longterm_powerlimit_defaults` with 0.0.35, `allow_unvalidated_fancurve` with 0.1.2,
/// `graphics_mode` and `allow_rlcn20_mux_write` with 0.1.8, `fan1_level_rpm_table` shows the unit
/// `level`, and `pwm1_mode` of its hwmon device went with 0.0.21.
const LLL_FILES: [(LllPlace, &str); 8] = [
    (LllPlace::Device, "battery_conservation"),
    (LllPlace::Device, lll::SPEED_UNIT_FILE),
    (LllPlace::Device, "cpu_longterm_powerlimit_defaults"),
    (LllPlace::Device, "graphics_mode"),
    (LllPlace::Device, "fan1_level_rpm_table"),
    (LllPlace::Parameters, "allow_unvalidated_fancurve"),
    (LllPlace::Parameters, "allow_rlcn20_mux_write"),
    (LllPlace::Hwmon, "pwm1_mode"),
];

/// Where a file of [`LLL_FILES`] is.
#[derive(Clone, Copy)]
enum LllPlace {
    /// The folder of the device its platform driver is bound to.
    Device,
    /// Its parameters.
    Parameters,
    /// Its hwmon device.
    Hwmon,
}

/// The LED names the report gives start with this.
const LED_PREFIX: &str = "platform::";

/// The firmware-attributes devices of `lenovo-wmi-other` start with this.
const WMI_OTHER_PREFIX: &str = "lenovo-wmi-other-";

/// The USB vendor of the keyboard's lighting controller (ITE).
const ITE_VENDOR: &str = "048d";

/// What the report needs besides the files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Context {
    /// This app's version.
    pub app_version: String,
    /// The system service's version, while it runs.
    pub service_version: Option<String>,
    /// The user's and the computer's names: a free text that holds one as a whole word is
    /// omitted ([`personal_names`]).
    pub personal_names: Vec<String>,
    /// What the app holds about unavailable features (its capabilities), so making the report
    /// reads no limit range or charging mode.
    pub unavailable: Vec<Unavailable>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Report {
    pub format: &'static str,
    pub machine: Machine,
    pub cpu: Option<String>,
    pub gpus: Vec<Gpu>,
    /// USB ids of the keyboard's lighting controller.
    pub keyboard: Vec<String>,
    pub system: System,
    pub wmi: Vec<Wmi>,
    /// Sizes in bytes of DSDT and the SSDTs, never their content.
    pub acpi_tables: BTreeMap<String, u64>,
    pub interfaces: Interfaces,
    pub support: SupportPart,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Machine {
    pub vendor: Option<String>,
    /// The first four characters of the machine type.
    #[serde(rename = "type")]
    pub machine_type: Option<String>,
    pub name: Option<String>,
    pub bios: Option<String>,
    pub ec: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Gpu {
    /// PCI address without the domain: `01:00.0`.
    pub address: String,
    /// `vendor:device`, as `lspci -n` writes it.
    pub id: String,
    pub subsystem: Option<String>,
    pub kind: &'static str,
    pub driver: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct System {
    /// `ID` of os-release.
    pub distribution: Option<String>,
    /// `VERSION_ID` of os-release.
    pub version: Option<String>,
    /// `7.0.0`.
    pub kernel: Option<String>,
    /// A known kind of kernel build (`generic`, `arch`, …), else `other`.
    pub flavour: Option<String>,
    /// Which of [`MODULES`] are loaded.
    pub modules: Vec<&'static str>,
    pub app: String,
    pub service: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Wmi {
    pub guid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_id: Option<String>,
    pub instances: Option<Number>,
    pub driver: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Interfaces {
    /// The legacy list of profile names.
    pub platform_profile: Option<Vec<String>>,
    /// Each handler of the platform-profile class with its own list.
    pub profile_handlers: Vec<Handler>,
    /// Which of [`IDEAPAD_FILES`] ideapad-laptop has.
    pub ideapad: Vec<&'static str>,
    pub battery: Option<Battery>,
    /// LEDs whose name starts with `platform::`, with their highest brightness.
    pub leds: BTreeMap<String, Option<Number>>,
    /// The fan files of the chips of [`FAN_CHIPS`].
    pub fans: Vec<Chip>,
    /// `lenovo-wmi-other-N`: the ranges of its settings, from the driver's table.
    pub firmware_attributes: BTreeMap<String, BTreeMap<String, Range>>,
    /// The LenovoLegionLinux module, while it is loaded; left out of the report otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lenovo_legion_linux: Option<LllPart>,
}

/// What the LenovoLegionLinux module shows, by fixed names only; none of its files is read.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct LllPart {
    /// The device its platform driver is bound to: `legion`, `PNP0C09:00`, `other`, or `null`.
    pub device: Option<&'static str>,
    /// Its WMI driver `legion_wmi` holds a WMI device.
    pub wmi_bound: bool,
    /// The driver of GameZone's WMI device (`lenovo_wmi_gamezone`, `legion_wmi`), if one holds it.
    pub gamezone_driver: Option<String>,
    /// Which of [`LLL_FILES`] exist.
    pub files: Vec<&'static str>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Handler {
    pub name: Option<String>,
    pub choices: Option<Vec<String>>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Battery {
    /// BAT0 or BAT1, else `other`.
    pub name: String,
    /// Which of [`BATTERY_FILES`] it has.
    pub files: Vec<&'static str>,
    /// `charge_types` has the owner's write bit: the kernel lets the service change it.
    pub charge_types_writable: Option<bool>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Chip {
    pub chip: &'static str,
    pub files: Vec<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Range {
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub default: Option<Number>,
    pub step: Option<Number>,
}

/// A whole number from the kernel, or [`OMITTED`] when the file holds something else.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(untagged)]
pub enum Number {
    Value(i64),
    Omitted(&'static str),
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SupportPart {
    /// `verified`, `user-tested` or `basic`.
    pub status: &'static str,
    /// [`support::Case::code`].
    pub case: &'static str,
    pub unavailable: Vec<Entry>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub feature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub code: String,
}

/// Makes the report. Blocks on the filesystem: call it from a worker thread.
pub fn collect(sysfs: &Sysfs, ctx: &Context) -> Report {
    let names = &ctx.personal_names;
    let dmi = |path: &str| read_trimmed(&sysfs.path(path)).filter(|s| !s.is_empty());
    let support = support::of(sysfs);
    let (distribution, version) = os_release(sysfs);
    let release = sysfs.kernel_release();
    Report {
        format: FORMAT,
        machine: Machine {
            vendor: dmi(paths::DMI_SYS_VENDOR).map(|v| allowed(&v, is_vendor)),
            machine_type: dmi(paths::DMI_PRODUCT_NAME).map(|t| {
                let first: String = t.chars().take(4).collect();
                allowed(&first, is_machine_type)
            }),
            name: dmi(paths::DMI_PRODUCT_VERSION).map(|n| free_text(&n, 60, names)),
            bios: dmi(paths::DMI_BIOS_VERSION).map(|b| allowed(&b, is_bios)),
            ec: dmi(DMI_EC_RELEASE).map(|e| allowed(&e, is_ec_version)),
        },
        cpu: cpu_name(sysfs).map(|n| free_text(&n, 64, names)),
        gpus: gpus(sysfs),
        keyboard: keyboard(sysfs),
        system: System {
            distribution: distribution.map(|d| {
                let checked = allowed(&d, |s| is_word(s, 32, |c| c == '.' || c == '_' || c == '-'));
                personal(checked, names)
            }),
            version: version.map(|v| {
                allowed(&v, |s| {
                    is_word(s, 32, |c| c == '.' || c == '_' || c == '-')
                        && s.contains(char::is_numeric)
                })
            }),
            kernel: release.as_deref().map(|r| match kernel_version(r) {
                Some(v) => v.to_owned(),
                None => OMITTED.to_owned(),
            }),
            flavour: release.as_deref().map(|r| flavour(r).to_owned()),
            modules: MODULES
                .into_iter()
                .filter(|m| exists(&sysfs.path(paths::SYS_MODULE).join(m)))
                .collect(),
            app: allowed(&ctx.app_version, is_version),
            service: ctx
                .service_version
                .as_deref()
                .map(|v| allowed(v, is_version)),
        },
        wmi: wmi(sysfs),
        acpi_tables: acpi_tables(sysfs),
        interfaces: Interfaces {
            platform_profile: read_trimmed(&sysfs.path(paths::PLATFORM_PROFILE_CHOICES))
                .map(|c| profile_names(&c)),
            profile_handlers: handlers(sysfs),
            ideapad: IDEAPAD_FILES
                .into_iter()
                .filter(|f| exists(&sysfs.ideapad_path(f)))
                .collect(),
            battery: battery(sysfs),
            leds: leds(sysfs),
            fans: fans(sysfs),
            firmware_attributes: firmware_attributes(sysfs),
            lenovo_legion_linux: lenovo_legion_linux(sysfs),
        },
        support: SupportPart {
            status: match support.status {
                ModelStatus::Verified => "verified",
                ModelStatus::UserTested => "user-tested",
                ModelStatus::Basic => "basic",
            },
            case: support.case().code(),
            unavailable: ctx
                .unavailable
                .iter()
                .map(|u| Entry {
                    feature: serde_json::to_value(u.feature)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_else(|| OMITTED.to_owned()),
                    value: u
                        .value
                        .as_deref()
                        .map(|v| allowed(v, |s| is_word(s, 24, |c| c == '-'))),
                    code: allowed(&u.code, |s| is_word(s, 40, |c| c == '-')),
                })
                .collect(),
        },
    }
}

impl Report {
    /// The text the user sees, copies and saves: indented JSON, ending with a newline.
    pub fn text(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }

    /// The machine type and the BIOS, where both have their format.
    pub(crate) fn type_and_bios(&self) -> Vec<&str> {
        [&self.machine.machine_type, &self.machine.bios]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .filter(|v| *v != OMITTED)
            .collect()
    }

    /// `legion-control-82WM-LPCN59WW.json`.
    pub fn file_name(&self) -> String {
        let mut parts = vec!["legion-control"];
        parts.extend(self.type_and_bios());
        if parts.len() == 1 {
            parts.push("model");
        }
        format!("{}.json", parts.join("-"))
    }

    /// The title of the issue: `82WM LPCN59WW`.
    pub fn issue_title(&self) -> String {
        self.type_and_bios().join(" ")
    }
}

/// The user's and the computer's names, from the environment and the kernel: the user name, the
/// home folder's name and the host name.
pub fn personal_names() -> Vec<String> {
    let mut names: Vec<String> = ["USER", "LOGNAME"]
        .into_iter()
        .filter_map(|var| std::env::var(var).ok())
        .collect();
    if let Some(home) = std::env::var_os("HOME")
        && let Some(name) = Path::new(&home).file_name().and_then(|n| n.to_str())
    {
        names.push(name.to_owned());
    }
    let uname = rustix::system::uname();
    if let Ok(host) = uname.nodename().to_str() {
        names.push(host.to_owned());
    }
    names.retain(|n| !n.trim().is_empty());
    names.sort();
    names.dedup();
    names
}

/// DMI: the version of the embedded controller's firmware.
const DMI_EC_RELEASE: &str = "/sys/class/dmi/id/ec_firmware_release";
const OS_RELEASE: [&str; 2] = ["/etc/os-release", "/usr/lib/os-release"];
const CPUINFO: &str = "/proc/cpuinfo";
const USB_DEVICES: &str = "/sys/bus/usb/devices";
const WMI_DEVICES: &str = "/sys/bus/wmi/devices";
const ACPI_TABLES: &str = "/sys/firmware/acpi/tables";
const LEDS: &str = "/sys/class/leds";
const FIRMWARE_ATTRIBUTES: &str = "/sys/class/firmware-attributes";

/// `value` when it has the format, else [`OMITTED`].
pub(crate) fn allowed(value: &str, format: impl Fn(&str) -> bool) -> String {
    if format(value) {
        value.to_owned()
    } else {
        OMITTED.to_owned()
    }
}

/// A free text: letters, digits, spaces and a few signs, at most `max` characters, and none of
/// the personal names as a whole word.
fn free_text(text: &str, max: usize, names: &[String]) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let checked = allowed(&text, |s| {
        !s.is_empty()
            && s.chars().count() <= max
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || " .,()/+-_@".contains(c))
    });
    personal(checked, names)
}

pub(crate) fn personal(text: String, names: &[String]) -> String {
    if mentions(&text, names) {
        OMITTED.to_owned()
    } else {
        text
    }
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// `text` holds one of `names` as a whole word, or as whole words in a row (a host name such as
/// `jdoe-laptop`).
fn mentions(text: &str, names: &[String]) -> bool {
    let text = words(text);
    names.iter().any(|name| {
        let name = words(name);
        !name.is_empty() && text.windows(name.len()).any(|w| w == name.as_slice())
    })
}

/// Lowercase ASCII letters and digits, and the extra signs, `1..=max` long.
fn is_word(s: &str, max: usize, extra: impl Fn(char) -> bool) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || extra(c))
}

fn is_vendor(s: &str) -> bool {
    !s.is_empty() && s.len() <= 24 && s.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
}

fn is_machine_type(s: &str) -> bool {
    s.len() == 4
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Lenovo's BIOS versions: four letters or digits, two digits, `WW` (`JUCN68WW`).
fn is_bios(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 8
        && b[..4]
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && b[4..6].iter().all(u8::is_ascii_digit)
        && &b[6..] == b"WW"
}

/// `1.66`.
fn is_ec_version(s: &str) -> bool {
    match s.split_once('.') {
        Some((a, b)) => [a, b]
            .iter()
            .all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_digit())),
        None => false,
    }
}

/// A program's version: `0.2.0-beta.1`.
fn is_version(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".+-".contains(c))
}

/// `0x10de` → `10de`.
fn hex_id(text: Option<String>) -> Option<String> {
    let text = text?;
    let hex = text.strip_prefix("0x")?;
    (hex.len() == 4 && hex.bytes().all(|c| c.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
}

/// The basename of a device's `driver` link.
fn driver(dev: &Path) -> Option<String> {
    let target = fs::read_link(dev.join("driver")).ok()?;
    let name = target.file_name()?.to_str()?;
    Some(allowed(name, |s| is_word(s, 32, |c| c == '_' || c == '-')))
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// The entries of a folder, sorted, without reading them.
fn entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = read
        .filter_map(Result::ok)
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .collect();
    out.sort();
    out
}

fn os_release(sysfs: &Sysfs) -> (Option<String>, Option<String>) {
    let Some(text) = OS_RELEASE
        .iter()
        .find_map(|p| fs::read_to_string(sysfs.path(p)).ok())
    else {
        return (None, None);
    };
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim().trim_matches(|c| c == '"' || c == '\'').to_owned())
            .filter(|v| !v.is_empty())
    };
    (field("ID"), field("VERSION_ID"))
}

fn cpu_name(sysfs: &Sysfs) -> Option<String> {
    let info = fs::read_to_string(sysfs.path(CPUINFO)).ok()?;
    info.lines()
        .find_map(|l| {
            let (key, value) = l.split_once(':')?;
            (key.trim() == "model name").then(|| value.trim().to_owned())
        })
        .filter(|n| !n.is_empty())
}

/// `7.0.0-48-generic` → `7.0.0`.
fn kernel_version(release: &str) -> Option<&str> {
    parse_kernel_version(release)?;
    let end = release
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(release.len());
    let version = release[..end].trim_end_matches('.');
    (version.split('.').count() <= 3).then_some(version)
}

/// The kind of kernel build, from the end of its release: `generic`, `arch`, `fc` (Fedora), …
fn flavour(release: &str) -> &'static str {
    const KNOWN: [&str; 15] = [
        "generic",
        "lowlatency",
        "oem",
        "amd64",
        "default",
        "lts",
        "zen",
        "hardened",
        "cachyos",
        "xanmod",
        "liquorix",
        "rt",
        "arch",
        "fc",
        "manjaro",
    ];
    let rest = &release[kernel_version(release).map_or(0, str::len)..];
    rest.split(['-', '.', '_', '+'])
        .map(str::to_lowercase)
        .find_map(|t| {
            let bare = t.trim_end_matches(|c: char| c.is_ascii_digit());
            KNOWN.into_iter().find(|k| *k == t || *k == bare)
        })
        .unwrap_or("other")
}

fn gpus(sysfs: &Sysfs) -> Vec<Gpu> {
    sysfs
        .gpus()
        .into_iter()
        .map(|gpu| {
            let id = |vendor: &str, device: &str| {
                let read = |attr: &str| read_trimmed(&gpu.dir.join(attr));
                match (hex_id(read(vendor)), hex_id(read(device))) {
                    (Some(v), Some(d)) => Some(format!("{v}:{d}")),
                    _ => None,
                }
            };
            let address = gpu
                .dir
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("0000:"))
                .filter(|a| is_pci_address(a))
                .unwrap_or(OMITTED)
                .to_owned();
            Gpu {
                address,
                id: id("vendor", "device").unwrap_or_else(|| OMITTED.to_owned()),
                subsystem: id("subsystem_vendor", "subsystem_device"),
                kind: match gpu.kind {
                    GpuKind::Integrated => "integrated",
                    GpuKind::Discrete => "discrete",
                },
                driver: driver(&gpu.dir),
            }
        })
        .collect()
}

/// `01:00.0`.
fn is_pci_address(a: &str) -> bool {
    let b = a.as_bytes();
    b.len() == 7
        && b[2] == b':'
        && b[5] == b'.'
        && [0, 1, 3, 4].iter().all(|&i| b[i].is_ascii_hexdigit())
        && (b'0'..=b'7').contains(&b[6])
}

/// The USB ids of the ITE controllers that drive the keyboard's light. Reads `idVendor` and
/// `idProduct` only, which the USB core keeps.
fn keyboard(sysfs: &Sysfs) -> Vec<String> {
    let mut out: Vec<String> = entries(&sysfs.path(USB_DEVICES))
        .into_iter()
        .filter(|(_, dir)| read_trimmed(&dir.join("idVendor")).as_deref() == Some(ITE_VENDOR))
        .map(|(_, dir)| {
            let product = read_trimmed(&dir.join("idProduct"))
                .filter(|p| p.len() == 4 && p.bytes().all(|c| c.is_ascii_hexdigit()));
            match product {
                Some(p) => format!("{ITE_VENDOR}:{}", p.to_ascii_lowercase()),
                None => OMITTED.to_owned(),
            }
        })
        .collect();
    out.dedup();
    out
}

/// A WMI GUID as the kernel names its device, with the number it adds to a second one.
fn is_wmi_guid(name: &str) -> bool {
    let (guid, number) = match name.get(36..) {
        Some("") => (name, None),
        Some(rest) => (&name[..36], rest.strip_prefix('-')),
        None => return false,
    };
    let groups: Vec<&str> = guid.split('-').collect();
    let lengths = [8, 4, 4, 4, 12];
    groups.len() == 5
        && groups.iter().zip(lengths).all(|(g, len)| {
            g.len() == len
                && g.bytes()
                    .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
        })
        && number
            .is_none_or(|n| (1..=2).contains(&n.len()) && n.bytes().all(|c| c.is_ascii_digit()))
}

fn wmi(sysfs: &Sysfs) -> Vec<Wmi> {
    entries(&sysfs.path(WMI_DEVICES))
        .into_iter()
        .filter(|(name, _)| is_wmi_guid(name))
        .map(|(guid, dir)| {
            let two = |attr: &str| {
                read_trimmed(&dir.join(attr)).map(|v| {
                    allowed(&v, |s| {
                        s.len() == 2
                            && s.chars()
                                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                    })
                })
            };
            Wmi {
                guid,
                object_id: two("object_id"),
                notify_id: two("notify_id"),
                instances: read_trimmed(&dir.join("instance_count")).map(|v| number(&v)),
                driver: driver(&dir),
            }
        })
        .collect()
}

/// A whole number, as the kernel writes it.
fn number(text: &str) -> Number {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let plain = (1..=10).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit());
    match text.parse() {
        Ok(n) if plain => Number::Value(n),
        _ => Number::Omitted(OMITTED),
    }
}

fn acpi_tables(sysfs: &Sysfs) -> BTreeMap<String, u64> {
    entries(&sysfs.path(ACPI_TABLES))
        .into_iter()
        .filter(|(name, _)| {
            name == "DSDT"
                || name
                    .strip_prefix("SSDT")
                    .is_some_and(|n| n.len() <= 3 && n.bytes().all(|c| c.is_ascii_digit()))
        })
        .filter_map(|(name, path)| Some((name, fs::symlink_metadata(path).ok()?.len())))
        .collect()
}

/// A list of profile names: each one the kernel knows, else [`OMITTED`].
fn profile_names(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            if PROFILE_NAMES.contains(&w) {
                w.to_owned()
            } else {
                OMITTED.to_owned()
            }
        })
        .collect()
}

/// The handlers of the platform-profile class: their names and lists, never `profile`.
fn handlers(sysfs: &Sysfs) -> Vec<Handler> {
    entries(&sysfs.path(paths::PLATFORM_PROFILE_CLASS))
        .into_iter()
        .map(|(_, dir)| Handler {
            name: read_trimmed(&dir.join("name"))
                .map(|n| allowed(&n, |s| is_word(s, 32, |c| c == '-' || c == '_'))),
            choices: read_trimmed(&dir.join("choices")).map(|c| profile_names(&c)),
        })
        .collect()
}

/// The laptop's battery as the service finds it: which files it has, and whether the kernel
/// lets the service change its charging mode. Reads no value.
fn battery(sysfs: &Sysfs) -> Option<Battery> {
    let dir = sysfs.battery_dir()?;
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let charge_types = dir.join(paths::CHARGE_TYPES);
    Some(Battery {
        name: if paths::BATTERY_NAMES.contains(&name) {
            name.to_owned()
        } else {
            "other".to_owned()
        },
        files: BATTERY_FILES
            .into_iter()
            .filter(|f| exists(&dir.join(f)))
            .collect(),
        charge_types_writable: fs::symlink_metadata(charge_types)
            .ok()
            .map(|m| m.permissions().mode() & 0o200 != 0),
    })
}

fn leds(sysfs: &Sysfs) -> BTreeMap<String, Option<Number>> {
    entries(&sysfs.path(LEDS))
        .into_iter()
        .filter(|(name, _)| {
            name.strip_prefix(LED_PREFIX)
                .is_some_and(|rest| is_word(rest, 24, |c| c == '_' || c == '-'))
        })
        .map(|(name, dir)| {
            let max = read_trimmed(&dir.join("max_brightness")).map(|v| number(&v));
            (name, max)
        })
        .collect()
}

fn is_fan_file(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("fan")
        .or_else(|| name.strip_prefix("pwm"))
    else {
        return false;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let suffix = &rest[digits..];
    (1..=2).contains(&digits)
        && (suffix.is_empty()
            || suffix
                .strip_prefix('_')
                .is_some_and(|s| is_word(s, 16, |c| c == '_')))
}

fn fans(sysfs: &Sysfs) -> Vec<Chip> {
    entries(&sysfs.path(paths::HWMON_ROOT))
        .into_iter()
        .filter_map(|(_, dir)| {
            let name = read_trimmed(&dir.join("name"))?;
            let chip = FAN_CHIPS.into_iter().find(|c| *c == name)?;
            let files = entries(&dir)
                .into_iter()
                .map(|(f, _)| f)
                .filter(|f| is_fan_file(f))
                .collect();
            Some(Chip { chip, files })
        })
        .collect()
}

/// The LenovoLegionLinux module while it is loaded: which device its drivers hold, who holds
/// GameZone's WMI device and which of [`LLL_FILES`] exist. Links and names only.
fn lenovo_legion_linux(sysfs: &Sysfs) -> Option<LllPart> {
    let found = Lll::detect(sysfs);
    if !found.loaded {
        return None;
    }
    let device_dir = found
        .device
        .name()
        .map(|name| sysfs.path(paths::LLL_PLATFORM_DRIVER).join(name));
    let hwmon = lll::hwmon(sysfs);
    let files = LLL_FILES
        .into_iter()
        .filter(|(place, name)| {
            let dir = match place {
                LllPlace::Device => device_dir.clone(),
                LllPlace::Parameters => Some(sysfs.path(paths::LLL_PARAMETERS)),
                LllPlace::Hwmon => hwmon.clone(),
            };
            dir.is_some_and(|dir| exists(&dir.join(name)))
        })
        .map(|(_, name)| name)
        .collect();
    Some(LllPart {
        device: match found.device {
            lll::Device::Unbound => None,
            lll::Device::Other => Some("other"),
            device => device.name(),
        },
        wmi_bound: found.wmi_bound,
        gamezone_driver: driver(&sysfs.path(paths::GAMEZONE_WMI_DEVICE)),
        files,
    })
}

/// Min, max, default and step of each setting of `lenovo-wmi-other`, which its driver keeps
/// from the firmware's table. `current_value` is a firmware call and is never read.
fn firmware_attributes(sysfs: &Sysfs) -> BTreeMap<String, BTreeMap<String, Range>> {
    entries(&sysfs.path(FIRMWARE_ATTRIBUTES))
        .into_iter()
        .filter(|(name, _)| {
            name.strip_prefix(WMI_OTHER_PREFIX).is_some_and(|n| {
                (1..=2).contains(&n.len()) && n.bytes().all(|c| c.is_ascii_digit())
            })
        })
        .map(|(device, dir)| {
            let settings = entries(&dir.join("attributes"))
                .into_iter()
                .filter(|(name, _)| is_word(name, 32, |c| c == '_'))
                .map(|(name, attr)| {
                    let value = |file: &str| read_trimmed(&attr.join(file)).map(|v| number(&v));
                    let range = Range {
                        min: value("min_value"),
                        max: value("max_value"),
                        default: value("default_value"),
                        step: value("scalar_increment"),
                    };
                    (name, range)
                })
                .collect();
            (device, settings)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::fake::{FakeLaptop, Model};
    use crate::model::Feature;

    const USER: &str = "jdoe";
    const HOST: &str = "jdoe-gaming";
    const SERIAL: &str = "PF3XQ9K7";
    const MAC: &str = "a4:5e:60:c1:22:9b";
    const MAC_NAME: &str = "enxa45e60c1229b";
    const UUID: &str = "4c4c4544-0042-3510-8051-b4c04f4e5a32";

    fn context() -> Context {
        Context {
            app_version: "0.2.0-beta.1".into(),
            service_version: Some("0.2.0-beta.1".into()),
            personal_names: vec![USER.into(), HOST.into()],
            unavailable: Vec::new(),
        }
    }

    fn report(laptop: &FakeLaptop) -> Report {
        collect(laptop.sysfs(), &context())
    }

    /// Every file below `dir`, not following links.
    fn files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                files(&entry.path(), out);
            } else if kind.is_file() {
                out.push(entry.path());
            }
        }
    }

    #[test]
    fn the_reference_laptop() {
        let laptop = FakeLaptop::new("82rg");
        laptop.put(DMI_EC_RELEASE, "1.66");
        laptop.put(
            CPUINFO,
            "processor\t: 0\nmodel name\t: AMD Ryzen 9 6900HX with Radeon Graphics\n",
        );
        laptop.put(
            OS_RELEASE[0],
            "NAME=\"Ubuntu\"\nID=ubuntu\nVERSION_ID=\"26.04\"\nPRETTY_NAME=\"Ubuntu 26.04\"\n",
        );
        laptop.put("/sys/module/legion_control_wmi/refcnt", "0");
        laptop.put("/sys/module/lenovo_wmi_gamezone/refcnt", "0");
        laptop.put("/sys/firmware/acpi/tables/DSDT", "x");
        laptop.put("/sys/firmware/acpi/tables/SSDT12", "yy");
        laptop.put("/sys/firmware/acpi/tables/SLIC", "never named");
        let guid = "/sys/bus/wmi/devices/92549549-4BDE-4F06-AC04-CE8BF898DBAA";
        laptop.put(&format!("{guid}/object_id"), "A1");
        laptop.put(&format!("{guid}/instance_count"), "1");
        laptop.put("/sys/bus/usb/devices/1-3/idVendor", "048d");
        laptop.put("/sys/bus/usb/devices/1-3/idProduct", "C0DE");
        laptop.put("/sys/bus/usb/devices/1-3/serial", SERIAL);
        let mut ctx = context();
        ctx.unavailable = vec![Unavailable {
            feature: Feature::GpuOverclock,
            value: None,
            reason: "anything".into(),
            code: "not-tested".into(),
        }];
        let r = collect(laptop.sysfs(), &ctx);
        let m = &r.machine;
        assert_eq!(m.vendor.as_deref(), Some("LENOVO"));
        assert_eq!(m.machine_type.as_deref(), Some("82RG"));
        assert_eq!(m.name.as_deref(), Some("Legion 5 Pro 16ARH7H"));
        assert_eq!(m.bios.as_deref(), Some("JUCN68WW"));
        assert_eq!(m.ec.as_deref(), Some("1.66"));
        assert_eq!(
            r.cpu.as_deref(),
            Some("AMD Ryzen 9 6900HX with Radeon Graphics")
        );
        assert_eq!(r.gpus.len(), 2);
        assert_eq!(
            (r.gpus[0].address.as_str(), r.gpus[0].id.as_str()),
            ("01:00.0", "10de:24e0")
        );
        assert_eq!(r.gpus[0].kind, "discrete");
        assert_eq!(r.gpus[1].kind, "integrated");
        // The 82RG's own keyboard controller (1-4) after the one planted here.
        assert_eq!(r.keyboard, ["048d:c0de", "048d:c102"]);
        let s = &r.system;
        assert_eq!(s.distribution.as_deref(), Some("ubuntu"));
        assert_eq!(s.version.as_deref(), Some("26.04"));
        assert_eq!(s.kernel.as_deref(), Some("7.0.0"));
        assert_eq!(s.flavour.as_deref(), Some("generic"));
        assert_eq!(s.modules, ["legion_control_wmi", "lenovo_wmi_gamezone"]);
        assert_eq!(r.wmi.len(), 1);
        assert_eq!(r.wmi[0].object_id.as_deref(), Some("A1"));
        assert_eq!(r.acpi_tables.keys().collect::<Vec<_>>(), ["DSDT", "SSDT12"]);
        assert_eq!(r.acpi_tables["SSDT12"], 2);
        let i = &r.interfaces;
        let choices = ["low-power", "balanced", "performance", "custom"];
        assert_eq!(
            i.platform_profile.as_deref(),
            Some(&choices.map(String::from)[..])
        );
        assert_eq!(i.profile_handlers.len(), 1);
        assert_eq!(
            i.profile_handlers[0].name.as_deref(),
            Some("lenovo-wmi-gamezone")
        );
        assert_eq!(i.ideapad, ["fan_mode", "fn_lock", "usb_charging"]);
        let battery = i.battery.as_ref().unwrap();
        assert_eq!(battery.name, "BAT0");
        assert!(battery.files.contains(&"charge_types"));
        assert_eq!(battery.charge_types_writable, Some(true));
        assert_eq!(
            i.leds.get("platform::kbd_backlight"),
            Some(&Some(Number::Value(2)))
        );
        assert_eq!(i.fans.len(), 1);
        assert_eq!(i.fans[0].chip, "legion_control");
        assert_eq!(
            i.fans[0].files,
            ["fan1_input", "fan1_label", "fan2_input", "fan2_label"]
        );
        assert!(i.firmware_attributes.is_empty());
        assert_eq!(r.support.status, "verified");
        assert_eq!(r.support.case, "verified");
        assert_eq!(r.support.unavailable[0].feature, "gpu-overclock");
        assert_eq!(r.support.unavailable[0].code, "not-tested");
        assert_eq!(r.file_name(), "legion-control-82RG-JUCN68WW.json");
        assert_eq!(r.issue_title(), "82RG JUCN68WW");

        let text = r.text();
        assert!(text.starts_with("{\n  \"format\": \"legion-control-model-report/1\""));
        assert!(!text.contains(SERIAL) && !text.contains("SLIC"));
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["machine"]["type"], "82RG");
    }

    #[test]
    fn the_82wm_ranges_come_from_the_table() {
        let laptop = FakeLaptop::new("82wm-linux-7.3");
        let r = report(&laptop);
        assert_eq!(r.file_name(), "legion-control-82WM-LPCN59WW.json");
        assert_eq!(r.support.case, "not-tested");
        let attrs = &r.interfaces.firmware_attributes["lenovo-wmi-other-0"];
        assert_eq!(attrs.len(), 7);
        let pl1 = &attrs["ppt_pl1_spl"];
        assert_eq!(
            [pl1.min, pl1.max, pl1.default, pl1.step],
            [40, 85, 70, 1].map(|n| Some(Number::Value(n)))
        );
        assert!(r.text().contains("\"min\": 40,"));
        let choices = r.interfaces.profile_handlers[0].choices.as_ref().unwrap();
        assert!(choices.contains(&"max-power".to_owned()));
        assert!(!r.text().contains("current"));
    }

    /// The files whose reading calls the firmware (or would wake a GPU), and the energy counters
    /// that only root may read, are never read: the report is the same while they cannot be read.
    #[test]
    fn files_that_call_the_firmware_are_not_read() {
        let mut changed = 0;
        for name in Model::names() {
            let laptop = FakeLaptop::new(&name);
            let before = report(&laptop).text();
            let mut targets: Vec<PathBuf> = Vec::new();
            files(laptop.root(), &mut targets);
            targets.retain(|p| {
                let file = p.file_name().unwrap().to_str().unwrap();
                [
                    "current_value",
                    "fan1_input",
                    "fan2_input",
                    "profile",
                    "charge_types",
                    "energy_uj",
                ]
                .contains(&file)
                    || p.ends_with("sys/firmware/acpi/platform_profile")
                    || p.to_str()
                        .unwrap()
                        .contains("92549549-4BDE-4F06-AC04-CE8BF898DBAA")
                    // Every file of the LenovoLegionLinux module but its hwmon device's name.
                    || (p.to_str().unwrap().contains("sys/devices/platform/legion/")
                        && file != "name")
                    || p.to_str().unwrap().contains("module/legion_laptop/parameters")
            });
            changed += targets.len();
            for path in targets {
                let mode = fs::symlink_metadata(&path).unwrap().permissions().mode();
                let absolute = format!("/{}", path.strip_prefix(laptop.root()).unwrap().display());
                laptop.unreadable(&absolute);
                // The same mode bits, so only the reading differs.
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            }
            assert_eq!(report(&laptop).text(), before, "{name}");
        }
        assert!(changed > 50, "{changed}");
    }

    /// The LenovoLegionLinux module by fixed names: which device it is bound to, who holds
    /// GameZone's WMI device and which of the files of [`LLL_FILES`] exist; none of its values,
    /// and nothing while it is not loaded.
    #[test]
    fn the_lenovo_legion_linux_module_by_fixed_names() {
        let part = |name: &str| {
            report(&FakeLaptop::new(name))
                .interfaces
                .lenovo_legion_linux
        };
        assert_eq!(part("82rg"), None);
        assert!(
            !report(&FakeLaptop::new("82rg"))
                .text()
                .contains("lenovo_legion_linux")
        );
        let idle = LllPart {
            device: None,
            wmi_bound: false,
            gamezone_driver: None,
            files: Vec::new(),
        };
        assert_eq!(part("lll-0.0.20-7.0-unbound"), Some(idle));
        let params = ["allow_unvalidated_fancurve", "allow_rlcn20_mux_write"];
        assert_eq!(
            part("lll-0.1.11-7.0"),
            Some(LllPart {
                device: Some("legion"),
                wmi_bound: true,
                gamezone_driver: Some("legion_wmi".into()),
                files: [&[lll::SPEED_UNIT_FILE][..], &params].concat(),
            })
        );
        assert_eq!(
            part("lll-0.1.11-7.3-83n2"),
            Some(LllPart {
                device: Some("legion"),
                wmi_bound: true,
                gamezone_driver: Some("lenovo_wmi_gamezone".into()),
                files: [&[lll::SPEED_UNIT_FILE, "fan1_level_rpm_table"][..], &params].concat(),
            })
        );
        let old = part("lll-0.0.20-6.18").unwrap();
        assert_eq!((old.device, old.files.len()), (Some("PNP0C09:00"), 0));
        // Its release before 0.0.21, whose hwmon device has `pwm1_mode`.
        let laptop = FakeLaptop::new("lll-0.0.20-6.18");
        laptop.put("/sys/class/hwmon/hwmon5/name", "legion_hwmon");
        laptop.put("/sys/class/hwmon/hwmon5/pwm1_mode", "70201");
        let r = report(&laptop);
        assert_eq!(
            r.interfaces.lenovo_legion_linux.unwrap().files,
            ["pwm1_mode"]
        );
        // None of the values of its files.
        for name in ["lll-0.1.11-7.0", "lll-0.1.11-7.3-83n2"] {
            let text = report(&FakeLaptop::new(name)).text();
            for planted in (70001..=70014).chain(70101..=70110).chain(80001..=80007) {
                assert!(!text.contains(&planted.to_string()), "{name}: {planted}");
            }
            assert!(
                !text.contains("rpm\"") && !text.contains("level\""),
                "{name}"
            );
            assert!(text.contains("\"lenovo_legion_linux\""), "{name}");
        }
    }

    /// A serial number, a MAC address, the user's and the computer's names planted in every
    /// file of every fake laptop, and in the names of devices: none of them comes out.
    #[test]
    fn nothing_personal_comes_out() {
        let planted = [USER, HOST, SERIAL, MAC, MAC_NAME, UUID];
        for name in Model::names() {
            let laptop = FakeLaptop::new(&name);
            for (path, text) in [
                (DMI_EC_RELEASE, "1.66"),
                (
                    CPUINFO,
                    "model name\t: AMD Ryzen 7 7840HS w/ Radeon 780M Graphics\n",
                ),
                (OS_RELEASE[0], "ID=fedora\nVERSION_ID=43\n"),
                ("/sys/class/dmi/id/product_serial", SERIAL),
                ("/sys/class/dmi/id/board_serial", SERIAL),
                ("/sys/class/dmi/id/product_uuid", UUID),
                ("/sys/class/dmi/id/chassis_asset_tag", USER),
                ("/etc/hostname", HOST),
                ("/etc/machine-id", "0123456789abcdef0123456789abcdef"),
                ("/proc/cmdline", "root=/dev/nvme0n1p2 user=jdoe"),
                ("/sys/bus/usb/devices/3-1/idVendor", "048d"),
                ("/sys/bus/usb/devices/3-1/idProduct", "c993"),
                ("/sys/bus/usb/devices/3-1/serial", SERIAL),
                ("/sys/bus/usb/devices/3-1/product", USER),
            ] {
                laptop.put(path, text);
            }
            // Device names that hold them: a USB network card's LED, a game controller's
            // battery, a chip, a profile handler and a WMI device of somebody's making.
            for (path, text) in [
                (
                    format!("/sys/class/leds/{MAC_NAME}::lan/max_brightness"),
                    "1",
                ),
                (
                    format!("/sys/class/power_supply/ps-controller-battery-{MAC}/type"),
                    "Battery",
                ),
                (
                    format!("/sys/class/power_supply/ps-controller-battery-{MAC}/scope"),
                    "Device",
                ),
                ("/sys/class/hwmon/hwmon90/name".into(), USER),
                ("/sys/class/hwmon/hwmon90/fan1_input".into(), "1"),
                (
                    "/sys/class/platform-profile/platform-profile-9/name".into(),
                    USER,
                ),
                (
                    "/sys/class/platform-profile/platform-profile-9/choices".into(),
                    "balanced jdoe",
                ),
                (format!("/sys/bus/wmi/devices/{USER}/object_id"), "AA"),
                (format!("/sys/bus/wmi/devices/{UUID}/object_id"), "AA"),
                (
                    format!("/sys/class/firmware-attributes/{USER}/attributes/x/min_value"),
                    "1",
                ),
                (
                    format!("/sys/firmware/acpi/tables/{USER}"),
                    "a table with a name of its own",
                ),
            ] {
                laptop.put(&path, text);
            }
            // And after the content of every file.
            let mut all = Vec::new();
            files(laptop.root(), &mut all);
            for path in all {
                let mut text = fs::read_to_string(&path).unwrap_or_default();
                text = format!("{} {}\n", text.trim_end(), planted.join(" "));
                // What is root's alone in the kernel (an energy counter) is read-only in the tree.
                let mode = fs::metadata(&path).unwrap().permissions().mode();
                fs::set_permissions(&path, fs::Permissions::from_mode(mode | 0o600)).unwrap();
                fs::write(&path, text).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            }
            let text = report(&laptop).text().to_lowercase();
            for word in planted {
                assert!(
                    !text.contains(&word.to_lowercase()),
                    "{name}: {word} in\n{text}"
                );
            }
            let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(parsed["format"], FORMAT);
        }
    }

    /// The three free texts are omitted when they hold a personal name as a whole word, and kept
    /// when it is only a part of a word, or a short name in an id.
    #[test]
    fn free_texts_with_a_personal_name() {
        let laptop = FakeLaptop::new("loq-bat1");
        laptop.put(paths::DMI_PRODUCT_VERSION, "LOQ 15IRX9 jdoe");
        laptop.put(
            CPUINFO,
            "model name\t: Intel(R) Core(TM) i5-12450H JDOE-GAMING\n",
        );
        laptop.put(OS_RELEASE[0], "ID=jdoe\nVERSION_ID=1\n");
        let r = report(&laptop);
        assert_eq!(r.machine.name.as_deref(), Some(OMITTED));
        assert_eq!(r.cpu.as_deref(), Some(OMITTED));
        assert_eq!(r.system.distribution.as_deref(), Some(OMITTED));

        let mut ctx = context();
        ctx.personal_names = vec!["a".into(), "do".into(), "8".into()];
        laptop.put(paths::DMI_PRODUCT_VERSION, "LOQ 15IRX9 jdoes");
        laptop.put(CPUINFO, "model name\t: Intel(R) Core(TM) i5-12450H\n");
        laptop.put(OS_RELEASE[0], "ID=arch\n");
        let r = collect(laptop.sysfs(), &ctx);
        assert_eq!(r.machine.name.as_deref(), Some("LOQ 15IRX9 jdoes"));
        assert_eq!(r.cpu.as_deref(), Some("Intel(R) Core(TM) i5-12450H"));
        assert_eq!(r.system.distribution.as_deref(), Some("arch"));
        assert_eq!(r.system.version, None);
        assert_eq!(r.machine.machine_type.as_deref(), Some("83DV"));
        assert_eq!(r.interfaces.battery.as_ref().unwrap().name, "BAT1");
    }

    #[test]
    fn formats() {
        assert_eq!(kernel_version("7.0.0-48-generic"), Some("7.0.0"));
        assert_eq!(kernel_version("6.19.3"), Some("6.19.3"));
        assert_eq!(kernel_version("6.12"), Some("6.12"));
        assert_eq!(kernel_version("jdoe"), None);
        for (release, kind) in [
            ("7.0.0-48-generic", "generic"),
            ("6.17.9-arch1-1", "arch"),
            ("6.17.9-zen1-1-zen", "zen"),
            ("6.17.7-300.fc43.x86_64", "fc"),
            ("6.12.48+deb13-amd64", "amd64"),
            ("6.12.1-1-default", "default"),
            ("6.19.3", "other"),
            ("6.19.3-jdoe", "other"),
        ] {
            assert_eq!(flavour(release), kind, "{release}");
        }
        assert!(is_bios("JUCN68WW") && is_bios("LPCN59WW"));
        assert!(!is_bios("JDOE") && !is_bios("JUCN68WW jdoe"));
        assert!(is_wmi_guid("92549549-4BDE-4F06-AC04-CE8BF898DBAA"));
        assert!(is_wmi_guid("05901221-D566-11D1-B2F0-00A0C9062910-12"));
        assert!(!is_wmi_guid("4c4c4544-0042-3510-8051-b4c04f4e5a32"));
        assert!(!is_wmi_guid("jdoe"));
        assert!(is_fan_file("fan1_input") && is_fan_file("pwm1") && is_fan_file("fan12_target"));
        assert!(!is_fan_file("fan") && !is_fan_file("temp1_input") && !is_fan_file("fan1 x"));
        assert!(mentions("Legion jdoe-gaming 5", &[HOST.into()]));
        assert!(!mentions("Legion jdoe-gamingx", &[HOST.into()]));
        assert!(!mentions("Legion", &["".into(), " ".into()]));
    }
}
