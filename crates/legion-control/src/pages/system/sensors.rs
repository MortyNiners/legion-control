//! Every hwmon device the kernel registered, read like `sensors` does, on a worker thread.
//!
//! A device whose parent is runtime-suspended (a sleeping dGPU, a Wi-Fi card in D3) is not read:
//! some drivers wake the hardware to answer. Our own `legion_control` device goes through the
//! EC mutex and caches for at least a second, so reading it once per second (the shortest Sensor
//! refresh in Settings) is fine. Every reading of `lenovo_wmi_other` (Linux 7.0 and later) is a
//! firmware call, so each of its files is read at most every [`firmware_fans::EVERY`], through the
//! cache that the Dashboard's and the Performance page's fan speeds share
//! ([`firmware_fans::read_shared`]). So is the LenovoLegionLinux module's `legion_hwmon`, any of
//! whose readings may be a firmware call (on its WMI models): of it only the `_input` and `_label`
//! of `temp1` to `temp3` and `fan1` to `fan4` are read ([`lll::is_sensor_file`]; never
//! `fanN_max`, `fanN_target` or a file of its fan curve), and its GPU temperature only while the
//! GPU is awake. So is the read-only sensors module's `legion_control_sensors`, under the rules of
//! [`crate::data::sensors_module`]: only its `_input` and `_label` files, only where it knows the
//! firmware and did not stop, not while the LenovoLegionLinux module is bound, its fans only while
//! `lenovo_wmi_other` shows none, its GPU temperature only while the GPU is awake; otherwise the
//! device is left out. `yogafan` (Linux 7.1 and later) is left out on every Lenovo Legion and LOQ
//! ([`yogafan_left_out`]): its entry for the whole Legion family reads the 8-bit fan values of the
//! 82RG as plain RPM (100 times too small), and its entries for single models ("LOQ 15IAX9",
//! "Legion Pro 7 16AFR10H") match DMI by substring, so they may catch other models too.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use legion_control_core::{
    DgpuPower, ids, lll, paths,
    read::{self as core_read, GpuKind, PciGpu, Sysfs},
};

use super::strings as s;
use crate::{
    data::{
        firmware_fans::{self, parent_suspended},
        sensors_module::{self, SensorsModule},
    },
    i18n::verbatim,
    strings as app,
};

const HWMON: &str = "/sys/class/hwmon";
/// Chips each reading of which is, or may be, a firmware call.
const FIRMWARE_CHIPS: [&str; 3] = [firmware_fans::CHIP, lll::HWMON_NAME, ids::SENSORS_MODULE];
/// The fan driver of Lenovo laptops whose entry for every Legion does not fit the 82RG.
const YOGAFAN: &str = "yogafan";
/// DMI machine types (`product_name`, e.g. `"83GS"`) of Legion and LOQ laptops on which `yogafan`
/// is shown after all: one goes here only once a report shows its fan speeds right on that machine
/// type (the same RPM as the firmware's, not off by a factor). None yet.
const YOGAFAN_CHECKED: [&str; 0] = [];
/// Channel prefixes in display order, with the divisor that turns the raw value into the unit.
const KINDS: [(Kind, &str, f64); 6] = [
    (Kind::Temp, "temp", 1000.0),
    (Kind::Fan, "fan", 1.0),
    (Kind::Power, "power", 1_000_000.0),
    (Kind::Volt, "in", 1000.0),
    (Kind::Current, "curr", 1000.0),
    (Kind::Freq, "freq", 1_000_000.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Temp,
    Fan,
    Power,
    Volt,
    Current,
    Freq,
}

impl Kind {
    /// Shown in the table; the export has all kinds.
    pub fn in_table(self) -> bool {
        matches!(self, Kind::Temp | Kind::Fan)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reading {
    Value(f64),
    /// The attribute exists but has nothing to report (e.g. ENODATA from the EC GPU sensor while
    /// the dGPU sleeps).
    NoData,
    /// Not read because the device sleeps.
    Sleeping,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub kind: Kind,
    pub index: u32,
    /// The driver's name for it, in English.
    pub label: Option<String>,
    pub reading: Reading,
    pub max: Option<f64>,
    pub crit: Option<f64>,
}

impl Channel {
    pub fn label(&self) -> String {
        let label = self.label.clone();
        label.unwrap_or_else(|| s::channel(self.kind, self.index))
    }
}

/// What is known about a device besides its driver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    Nothing,
    IntegratedGpu,
    DiscreteGpu,
    /// The memory slot it is in, from 1.
    Slot(u32),
    Model(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chip {
    /// hwmon `name` (the driver's name for the device).
    pub name: String,
    /// "hwmon4".
    pub node: String,
    pub what: What,
    pub sleeping: bool,
    pub channels: Vec<Channel>,
}

impl Chip {
    /// In words, e.g. "Processor (AMD)".
    pub fn description(&self) -> Option<String> {
        s::chip_description(&self.name, &self.what)
    }

    pub fn table_channels(&self) -> impl Iterator<Item = &Channel> {
        self.channels.iter().filter(|c| c.kind.in_table())
    }

    /// How often it is read, if less often than the other devices: a chip of the firmware.
    pub fn read_every(&self) -> Option<Duration> {
        FIRMWARE_CHIPS
            .contains(&self.name.as_str())
            .then_some(firmware_fans::EVERY)
    }

    /// The line under its name, where it is read less often than the other devices: how often,
    /// and why. Each reading of `lenovo_wmi_other` asks the firmware; one of `legion_hwmon` may
    /// (LenovoLegionLinux reads in the EC on some models, through WMI methods on others).
    pub fn read_every_note(&self) -> Option<String> {
        let every = self.read_every()?;
        Some(if self.name == lll::HWMON_NAME {
            app::firmware_may_read_every(every)
        } else {
            app::firmware_read_every(every)
        })
    }

    /// Stable identity for reusing widgets between refreshes.
    pub fn key(&self) -> String {
        format!("{}/{}", self.node, self.name)
    }
}

/// A chip of the kernel's firmware driver shows fan speeds (Linux 7.0 and later, where the firmware
/// describes its fans).
pub fn firmware_fans(chips: &[Chip]) -> bool {
    chips.iter().any(|chip| {
        chip.name == firmware_fans::CHIP && chip.channels.iter().any(|c| c.kind == Kind::Fan)
    })
}

/// The LenovoLegionLinux module's `legion_hwmon` shows fan speeds: what the Compatibility list's
/// line of its sensors follows, so it goes once the module is no longer in use.
pub fn lll_fans(chips: &[Chip]) -> bool {
    chips.iter().any(|chip| {
        chip.name == lll::HWMON_NAME && chip.channels.iter().any(|c| c.kind == Kind::Fan)
    })
}

/// Reads every hwmon device. Blocks on sysfs; call from a worker thread.
pub fn read_all() -> Vec<Chip> {
    let sysfs = Sysfs::from_env();
    read_all_at(&sysfs, &mut firmware_fans::read_shared)
}

/// Reads every hwmon device, the files of the [`FIRMWARE_CHIPS`] through `firmware`.
pub(super) fn read_all_at(
    sysfs: &Sysfs,
    firmware: &mut impl FnMut(&Path) -> Option<String>,
) -> Vec<Chip> {
    let Ok(entries) = fs::read_dir(sysfs.path(HWMON)) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort_by_key(|d| hwmon_index(d));
    let no_yogafan = yogafan_left_out(sysfs);
    // Our kernel module's device only where it was tested: elsewhere (bound with force=1) each
    // reading would be a firmware call on firmware nobody checked.
    let module = sysfs.module_in_use();
    let gpus = sysfs.gpus();
    // Read right before; the LenovoLegionLinux module's GPU temperature only while it is awake.
    let gpu_awake = sysfs.dgpu_power() == DgpuPower::Active;
    let sensors = sensors_module(sysfs);
    let mut chips: Vec<Chip> = dirs
        .iter()
        .filter_map(|dir| {
            let name = core_read::read_trimmed(&dir.join("name"))?;
            if (no_yogafan && name == YOGAFAN) || (!module && name == ids::HWMON_NAME) {
                return None;
            }
            let mut access = Access::Any;
            if name == lll::HWMON_NAME {
                access = Access::Lll;
            } else if name == ids::SENSORS_MODULE {
                let (ours, _) = sensors.as_ref().filter(|(_, place)| place == dir)?;
                sensors_module::begin_reading(ours.instance, dir);
                let fans = !sensors_module::mainline_fans(sysfs);
                access = Access::Sensors { fans };
            }
            read_chip(dir, &gpus, gpu_awake, access, &mut *firmware)
        })
        .collect();
    // Loaded again meanwhile: nothing of either load.
    if let Some((ours, _)) = &sensors
        && sensors_module::instance(sysfs) != Some(ours.instance)
    {
        chips.retain(|chip| chip.name != ids::SENSORS_MODULE);
    }
    chips.sort_by_key(|c| priority(&c.name));
    chips
}

/// The sensors module and the folder of its hwmon device, where its files may be read at all: on a
/// laptop it is for, while the LenovoLegionLinux module is not bound, and while it knows the
/// firmware and did not stop. On any other laptop nothing of it is looked at.
fn sensors_module(sysfs: &Sysfs) -> Option<(SensorsModule, PathBuf)> {
    if !sensors_module::may_be_here(sysfs) || lll::Lll::detect(sysfs).bound() {
        return None;
    }
    let (module, dir) = sensors_module::look(sysfs)?;
    Some((module, dir?)).filter(|(module, _)| module.readable())
}

/// `yogafan` is not shown: a Lenovo Legion or LOQ (DMI family or name), whatever entry of the driver
/// matched it, unless its machine type is one of [`YOGAFAN_CHECKED`]. Other laptops keep it.
fn yogafan_left_out(sysfs: &Sysfs) -> bool {
    let dmi = |path: &str| core_read::read_trimmed(&sysfs.path(path)).unwrap_or_default();
    // The family or the name, as the laptops write them: "Legion 5 Pro 16ARH7H", "LOQ 15IAX9".
    let lines = [verbatim!("Legion"), verbatim!("LOQ")];
    let gaming = dmi(paths::DMI_SYS_VENDOR) == "LENOVO"
        && [paths::DMI_PRODUCT_FAMILY, paths::DMI_PRODUCT_VERSION]
            .iter()
            .any(|path| {
                let name = dmi(path);
                lines.iter().any(|line| name.contains(line))
            });
    let checked = sysfs
        .machine_type()
        .is_some_and(|mt| YOGAFAN_CHECKED.contains(&mt.as_str()));
    gaming && !checked
}

fn hwmon_index(dir: &Path) -> u32 {
    dir.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("hwmon"))
        .and_then(|n| n.parse().ok())
        .unwrap_or(u32::MAX)
}

fn priority(name: &str) -> u8 {
    match name {
        n if n == ids::HWMON_NAME || n == ids::SENSORS_MODULE => 0,
        "k10temp" | "coretemp" => 1,
        "amdgpu" | "nouveau" => 2,
        "nvme" | "drivetemp" => 3,
        "acpitz" => 4,
        _ => 5,
    }
}

/// Which files of a device may be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Any,
    /// The LenovoLegionLinux module: its sensor files alone ([`lll::is_sensor_file`]).
    Lll,
    /// The sensors module: `_input` and `_label` of its temperatures, and of its fans where
    /// `lenovo_wmi_other` shows none.
    Sensors {
        fans: bool,
    },
}

impl Access {
    /// The channel may be read at all.
    fn allows(self, kind: Kind, prefix: &str, index: u32) -> bool {
        match self {
            Self::Any => true,
            Self::Lll => lll::is_sensor_file(&format!("{prefix}{index}_input")),
            Self::Sensors { fans } => kind == Kind::Temp || (kind == Kind::Fan && fans),
        }
    }

    /// The channel is the GPU's temperature, read only while the GPU is awake.
    fn is_gpu_temp(self, kind: Kind, index: u32) -> bool {
        let gpu = match self {
            Self::Any => return false,
            Self::Lll => lll::GPU_TEMP_CHANNEL,
            Self::Sensors { .. } => sensors_module::GPU_TEMP_CHANNEL,
        };
        kind == Kind::Temp && index == gpu
    }

    /// Its limits are read too.
    fn limits(self) -> bool {
        self == Self::Any
    }
}

/// `firmware` reads the files of a channel of the [`FIRMWARE_CHIPS`]. `gpu_awake`: the discrete
/// GPU's runtime status is `active`.
fn read_chip(
    dir: &Path,
    gpus: &[PciGpu],
    gpu_awake: bool,
    access: Access,
    firmware: &mut impl FnMut(&Path) -> Option<String>,
) -> Option<Chip> {
    let name = core_read::read_trimmed(&dir.join("name"))?;
    let node = dir.file_name()?.to_string_lossy().into_owned();
    let device = fs::canonicalize(dir).ok();
    let sleeping = device.as_deref().is_some_and(parent_suspended);
    let of_firmware = FIRMWARE_CHIPS.contains(&name.as_str());
    let mut read = |path: &Path| {
        if of_firmware {
            firmware(path)
        } else {
            core_read::read_trimmed(path)
        }
    };
    let mut channels = Vec::new();
    for (kind, prefix, divisor) in KINDS {
        for index in channel_indices(dir, prefix) {
            if !access.allows(kind, prefix, index) {
                continue;
            }
            let attr = |suffix: &str| dir.join(format!("{prefix}{index}_{suffix}"));
            let value = |read: Option<String>| {
                read.and_then(|v| v.parse::<f64>().ok())
                    .map(|v| v / divisor)
            };
            let gpu_asleep = access.is_gpu_temp(kind, index) && !gpu_awake;
            let reading = if sleeping || gpu_asleep {
                Reading::Sleeping
            } else {
                value(read(&attr("input"))).map_or(Reading::NoData, Reading::Value)
            };
            // Thresholds far above any real reading are "not set" (nvme reports 65261 °C).
            let sane = |v: Option<f64>| v.filter(|&x| kind != Kind::Temp || (x > 0.0 && x < 200.0));
            channels.push(Channel {
                kind,
                index,
                // "Fan 1" (our own module) says no more than its number.
                label: read(&attr("label"))
                    .filter(|l| !l.is_empty() && *l != format!(verbatim!("Fan {}"), index)),
                reading,
                // Not the LenovoLegionLinux module's: its `fanN_max` is a firmware call on its
                // WMI models.
                max: if sleeping || !access.limits() {
                    None
                } else {
                    sane(value(read(&attr("max"))))
                },
                crit: if sleeping || !access.limits() {
                    None
                } else {
                    sane(value(read(&attr("crit"))))
                },
            });
        }
    }
    Some(Chip {
        what: what(&name, dir, gpus).unwrap_or(What::Nothing),
        name,
        node,
        sleeping,
        channels,
    })
}

fn channel_indices(dir: &Path, prefix: &str) -> Vec<u32> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut indices: Vec<u32> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.strip_prefix(prefix)?
                .strip_suffix("_input")?
                .parse()
                .ok()
        })
        .collect();
    indices.sort_unstable();
    indices.dedup();
    indices
}

/// The NVMe model, which GPU it is (core decides for the whole app: NVIDIA discrete, Intel
/// integrated, the boot display only between two AMD GPUs), the memory slot.
fn what(name: &str, dir: &Path, gpus: &[PciGpu]) -> Option<What> {
    let device = dir.join("device");
    Some(match name {
        "nvme" => {
            let model = core_read::read_trimmed(&device.join("model"));
            What::Model(model.filter(|m| !m.is_empty())?)
        }
        "amdgpu" | "i915" | "xe" | "nouveau" => {
            let pci = fs::canonicalize(&device).ok()?;
            let gpu = gpus
                .iter()
                .find(|gpu| fs::canonicalize(&gpu.dir).is_ok_and(|dir| dir == pci))?;
            match gpu.kind {
                GpuKind::Integrated => What::IntegratedGpu,
                GpuKind::Discrete => What::DiscreteGpu,
            }
        }
        "spd5118" | "jc42" => {
            // i2c client "1-0050": SPD addresses 0x50.. are the slots in order.
            let client = fs::canonicalize(&device).ok()?;
            let addr = client.file_name()?.to_str()?.rsplit('-').next()?.to_owned();
            What::Slot(u32::from_str_radix(&addr, 16).ok()?.checked_sub(0x50)? + 1)
        }
        _ => return None,
    })
}

/// The plain-text export: a header, then one block per device with every channel. Always in English.
pub fn export_text(header: &[String], chips: &[Chip]) -> String {
    let mut out = String::new();
    for line in header {
        out.push_str(line);
        out.push('\n');
    }
    for chip in chips {
        out.push('\n');
        out.push_str(&format!("{} ({})", chip.name, chip.node));
        if let Some(d) = chip.description() {
            out.push_str(&format!(" · {d}"));
        }
        out.push('\n');
        if chip.channels.is_empty() {
            out.push_str(&format!("  {}\n", s::NO_READINGS));
        }
        let labels: Vec<String> = chip.channels.iter().map(Channel::label).collect();
        let width = labels.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        for (c, label) in chip.channels.iter().zip(&labels) {
            let value = match &c.reading {
                Reading::Value(v) => s::value(c.kind, *v),
                Reading::NoData => s::NO_DATA.to_owned(),
                Reading::Sleeping => s::NOT_READ.to_owned(),
            };
            let mut limits = Vec::new();
            if let Some(m) = c.max {
                limits.push(format!(verbatim!("max {}"), s::value(c.kind, m)));
            }
            if let Some(m) = c.crit {
                limits.push(format!(verbatim!("crit {}"), s::value(c.kind, m)));
            }
            let pad = width.saturating_sub(label.chars().count());
            out.push_str(&format!("  {label}{}  {value}", " ".repeat(pad)));
            if !limits.is_empty() {
                out.push_str(&format!("  ({})", limits.join(", ")));
            }
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_text() {
        let chips = vec![Chip {
            name: "legion_control".into(),
            node: "hwmon10".into(),
            what: What::Nothing,
            sleeping: false,
            channels: vec![
                Channel {
                    kind: Kind::Temp,
                    index: 1,
                    label: Some("EC CPU".into()),
                    reading: Reading::Value(44.0),
                    max: None,
                    crit: None,
                },
                Channel {
                    kind: Kind::Temp,
                    index: 2,
                    label: Some("EC GPU".into()),
                    reading: Reading::NoData,
                    max: None,
                    crit: None,
                },
                Channel {
                    kind: Kind::Fan,
                    index: 1,
                    label: None,
                    reading: Reading::Value(2000.0),
                    max: None,
                    crit: Some(4800.0),
                },
            ],
        }];
        let text = export_text(&["head".into()], &chips);
        assert!(text.starts_with("head\n\nlegion_control (hwmon10) · Embedded controller"));
        assert!(text.contains("  EC CPU  44.0 °C\n"));
        assert!(text.contains("  EC GPU  no data\n"));
        assert!(text.contains("  Fan 1   2 000 RPM  (crit 4 800 RPM)\n"));
    }

    #[test]
    fn orders_devices() {
        assert!(priority("legion_control") < priority("k10temp"));
        assert!(priority("k10temp") < priority("nvme"));
        assert_eq!(hwmon_index(Path::new("/sys/class/hwmon/hwmon10")), 10);
    }

    use std::{cell::RefCell, time::Instant};

    use legion_control_core::fake::FakeLaptop;

    use crate::data::firmware_fans::Throttle;

    fn chip<'a>(chips: &'a [Chip], name: &str) -> Option<&'a Chip> {
        chips.iter().find(|c| c.name == name)
    }

    /// Every device, each file read now.
    fn read_now(sysfs: &Sysfs) -> Vec<Chip> {
        read_all_at(sysfs, &mut core_read::read_trimmed)
    }

    /// A hwmon device of the tree; `device` links to a PCI device of the tree.
    fn hwmon(laptop: &FakeLaptop, node: &str, name: &str, device: Option<&str>) -> String {
        let dir = format!("{HWMON}/{node}");
        laptop.put(&format!("{dir}/name"), name);
        laptop.put(&format!("{dir}/temp1_input"), "50000");
        if let Some(device) = device {
            let target = laptop
                .sysfs()
                .path(&format!("/sys/bus/pci/devices/{device}"));
            std::os::unix::fs::symlink(target, laptop.sysfs().path(&format!("{dir}/device")))
                .unwrap();
        }
        dir
    }

    #[test]
    fn yogafan_is_left_out_on_a_legion() {
        let laptop = FakeLaptop::new("82rg");
        let dir = hwmon(&laptop, "hwmon20", "yogafan", None);
        laptop.put(&format!("{dir}/fan1_input"), "42");
        let (family, version) = (paths::DMI_PRODUCT_FAMILY, paths::DMI_PRODUCT_VERSION);
        let read = || read_now(laptop.sysfs());
        // The model's DMI names it in `product_version` alone.
        assert!(chip(&read(), "yogafan").is_none());
        assert!(chip(&read(), "legion_control").is_some());
        laptop.put(family, "Legion 5 Pro 16ARH7H");
        assert!(chip(&read(), "yogafan").is_none());
        // Other Lenovo laptops: their own entries.
        laptop.put(family, "IdeaPad Slim 5 14IMH9");
        laptop.put(version, "IdeaPad Slim 5 14IMH9");
        assert!(chip(&read(), "yogafan").is_some());
        // Not a Lenovo: whatever its DMI says, as before.
        laptop.put(family, "Legion 5 Pro 16ARH7H");
        laptop.put(version, "Legion 5 Pro 16ARH7H");
        laptop.put(paths::DMI_SYS_VENDOR, "Some Vendor");
        assert!(chip(&read(), "yogafan").is_some());
    }

    /// Its entry "LOQ 15IAX9" matches by substring, so it may catch any LOQ: left out on each.
    #[test]
    fn yogafan_is_left_out_on_a_loq() {
        let laptop = FakeLaptop::new("loq-bat1");
        hwmon(&laptop, "hwmon21", "yogafan", None);
        let read = || read_now(laptop.sysfs());
        // `product_version` alone ("LOQ 15IRX9"), then the family too.
        assert!(chip(&read(), "yogafan").is_none());
        for name in ["LOQ 15IAX9", "LOQ 15IAX9E"] {
            laptop.put(paths::DMI_PRODUCT_FAMILY, name);
            laptop.put(paths::DMI_PRODUCT_VERSION, name);
            assert!(chip(&read(), "yogafan").is_none(), "{name}");
        }
        // The same tree on another vendor: the chip is there, so the checks above are not empty.
        laptop.put(paths::DMI_SYS_VENDOR, "Some Vendor");
        assert!(chip(&read(), "yogafan").is_some());
    }

    /// Our kernel module bound with force=1 on a model it was not tested on: its sensors are not
    /// read (each reading is a firmware call); on the 82RG they are.
    #[test]
    fn our_module_is_read_only_where_it_was_tested() {
        for (name, read) in [("82rg-rtx3060", true), ("82wm-linux-7.3", false)] {
            let laptop = FakeLaptop::new(name);
            laptop.bind_our_module();
            let chips = read_now(laptop.sysfs());
            assert_eq!(chip(&chips, ids::HWMON_NAME).is_some(), read, "{name}");
        }
    }

    #[test]
    fn a_chip_of_the_firmware_is_read_every_five_seconds() {
        let laptop = FakeLaptop::new("82wm-linux-7.3");
        let dir = hwmon(&laptop, "hwmon9", "lenovo_wmi_other", None);
        let fan = format!("{dir}/fan1_input");
        laptop.put(&fan, "2000");
        let mut throttle = Throttle::default();
        let start = Instant::now();
        let read_at = |throttle: &mut Throttle, at: Duration| {
            let mut read = |path: &Path| throttle.read(path, start + at, core_read::read_trimmed);
            read_all_at(laptop.sysfs(), &mut read)
        };
        let rpm = |throttle: &mut Throttle, at: Duration| {
            let chips = read_at(throttle, at);
            let fan = chip(&chips, "lenovo_wmi_other")
                .unwrap()
                .channels
                .iter()
                .find(|c| c.kind == Kind::Fan)
                .cloned();
            fan.unwrap().reading
        };
        assert_eq!(rpm(&mut throttle, Duration::ZERO), Reading::Value(2000.0));
        laptop.put(&fan, "3000");
        assert_eq!(
            rpm(&mut throttle, Duration::from_secs(4)),
            Reading::Value(2000.0)
        );
        assert_eq!(
            rpm(&mut throttle, firmware_fans::EVERY),
            Reading::Value(3000.0)
        );
        // Every other chip at every reading.
        let k10temp = format!("{HWMON}/hwmon3/temp1_input");
        laptop.put(&k10temp, "61000");
        let chips = read_at(&mut throttle, firmware_fans::EVERY);
        let temp = &chip(&chips, "k10temp").unwrap().channels[0].reading;
        assert_eq!(*temp, Reading::Value(61.0));
    }

    /// Linux 7.0's `lenovo-wmi-other` (where the firmware describes its fans): no labels, the
    /// limits from the driver's table, `fanN_input` a firmware call.
    #[test]
    fn fans_of_the_mainline_driver() {
        let laptop = FakeLaptop::new("82wm-linux-7.3");
        let dir = hwmon(&laptop, "hwmon9", "lenovo_wmi_other", None);
        laptop.remove(&format!("{dir}/temp1_input"));
        for (fan, rpm) in [(1, "2200"), (2, "2400")] {
            laptop.put(&format!("{dir}/fan{fan}_input"), rpm);
            laptop.put(&format!("{dir}/fan{fan}_max"), "5000");
            laptop.put(&format!("{dir}/fan{fan}_min"), "0");
            laptop.put(&format!("{dir}/fan{fan}_div"), "100");
            laptop.put(&format!("{dir}/fan{fan}_target"), "0");
        }
        let chips = read_now(laptop.sysfs());
        let fans = chip(&chips, "lenovo_wmi_other").unwrap();
        assert_eq!(fans.description().as_deref(), Some("Fans (firmware)"));
        assert_eq!(fans.read_every(), Some(firmware_fans::EVERY));
        let shown: Vec<_> = fans
            .table_channels()
            .map(|c| (c.label(), c.reading.clone(), c.max))
            .collect();
        assert_eq!(
            shown,
            [
                ("Fan 1".to_owned(), Reading::Value(2200.0), Some(5000.0)),
                ("Fan 2".to_owned(), Reading::Value(2400.0), Some(5000.0)),
            ]
        );
        assert_eq!(
            fans.read_every_note().as_deref(),
            Some("Updates every 5 seconds: each reading asks the firmware")
        );
        // Every other chip at the page's own pace.
        assert_eq!(chip(&chips, "k10temp").unwrap().read_every(), None);
    }

    /// The LenovoLegionLinux module's `legion_hwmon`, on every model where it is (the 82RG too):
    /// every 5 s, only the `_input` and `_label` of its temperatures and fans, the GPU's
    /// temperature only while the GPU is awake; never `fanN_target`, `fanN_max` or a file of its
    /// fan curve.
    #[test]
    fn the_lenovo_legion_linux_sensors_read_only_what_may_be_read() {
        for (model, hwmon, gpu) in [
            ("lll-0.1.11-7.0", "hwmon23", "0000:01:00.0"),
            ("lll-0.1.11-7.3-83n2", "hwmon7", "0000:01:00.0"),
        ] {
            let laptop = FakeLaptop::new(model);
            let dir = laptop.sysfs().path(&format!("{HWMON}/{hwmon}"));
            let read = |laptop: &FakeLaptop| {
                let mut asked = Vec::new();
                let chips = read_all_at(laptop.sysfs(), &mut |path: &Path| {
                    asked.push(path.to_owned());
                    core_read::read_trimmed(path)
                });
                let files: Vec<String> = asked
                    .iter()
                    .filter_map(|p| p.strip_prefix(&dir).ok())
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                (chips, files)
            };
            let (chips, files) = read(&laptop);
            for file in &files {
                assert!(lll::is_sensor_file(file), "{model}: {file}");
            }
            assert!(
                !files.contains(&"temp2_input".to_owned()),
                "{model}: asleep"
            );
            assert!(files.contains(&"fan1_input".to_owned()), "{model}");
            let chip = chip(&chips, lll::HWMON_NAME).unwrap();
            assert_eq!(chip.read_every(), Some(firmware_fans::EVERY), "{model}");
            // Not every reading of it asks the firmware: on some models it reads in the EC.
            assert_eq!(
                chip.read_every_note().as_deref(),
                Some("Updates every 5 seconds: a reading may ask the firmware"),
                "{model}"
            );
            assert_eq!(
                chip.description().as_deref(),
                Some("Sensors through LenovoLegionLinux")
            );
            let gpu_temp = chip
                .channels
                .iter()
                .find(|c| c.kind == Kind::Temp && c.index == lll::GPU_TEMP_CHANNEL)
                .unwrap();
            assert_eq!(gpu_temp.reading, Reading::Sleeping, "{model}");
            for c in &chip.channels {
                assert_eq!((c.max, c.crit), (None, None), "{model}");
                assert!(matches!(c.kind, Kind::Temp | Kind::Fan), "{model}");
            }
            // None of the values of the files that are never read.
            let text = export_text(&[], &chips);
            for planted in (70101..=70110).chain(80101..=80106) {
                for form in [planted.to_string(), thousands_like(planted)] {
                    assert!(!text.contains(&form), "{model}: {planted}");
                }
            }
            // The GPU awake: its temperature too.
            laptop.put(
                &format!("/sys/bus/pci/devices/{gpu}/power/runtime_status"),
                "active\n",
            );
            let (_, files) = read(&laptop);
            assert!(files.contains(&"temp2_input".to_owned()), "{model}: awake");
        }
        // The lenovo-wmi-other row of the Compatibility list is not about this chip; its own row
        // follows it, and goes with it.
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        assert!(!firmware_fans(&read_now(laptop.sysfs())));
        assert!(lll_fans(&read_now(laptop.sysfs())));
        laptop.remove("/sys/class/hwmon/hwmon7");
        assert!(!lll_fans(&read_now(laptop.sysfs())));
        assert!(!lll_fans(&read_now(FakeLaptop::new("82rg").sysfs())));
    }

    /// This page reads `legion_hwmon` of whatever load of the module is there, also one loaded
    /// again after the service started (here with `force=1`), whose sensors the Dashboard and the
    /// Performance page no longer read: so their tooltip then names only those two pages.
    #[test]
    fn the_lenovo_legion_linux_sensors_are_read_here_after_a_reload() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let first = lll::instance(laptop.sysfs());
        assert!(first.is_some());
        // Loaded again: a new folder while the old one is still there, so its inode is another.
        let module = laptop.sysfs().path("/sys/module/legion_laptop");
        laptop.put("/sys/module/legion_laptop.new/parameters/force", "Y\n");
        fs::rename(
            &module,
            laptop.sysfs().path("/sys/module/legion_laptop.old"),
        )
        .unwrap();
        fs::rename(
            laptop.sysfs().path("/sys/module/legion_laptop.new"),
            &module,
        )
        .unwrap();
        let reloaded = lll::instance(laptop.sysfs());
        assert!(reloaded.is_some() && reloaded != first);
        let chips = read_now(laptop.sysfs());
        assert!(lll_fans(&chips));
        let chip = chip(&chips, lll::HWMON_NAME).unwrap();
        assert!(
            chip.channels
                .iter()
                .any(|c| c.kind == Kind::Fan && matches!(c.reading, Reading::Value(_))),
            "{:?}",
            chip.channels
        );
    }

    /// A planted value as the export would write it, with a space between the thousands.
    fn thousands_like(n: u32) -> String {
        let text = n.to_string();
        format!("{} {}", &text[..text.len() - 3], &text[text.len() - 3..])
    }

    /// The read-only sensors module's device: with the module's labels, every 5 s, and only the
    /// `_input` and `_label` of what it may show: the GPU's temperature while the GPU is awake, the
    /// fans while `lenovo-wmi-other` shows none, so no fan is there twice. Left out altogether where
    /// it does not know the firmware or stopped, while LenovoLegionLinux is in use, and on the 82RG.
    #[test]
    fn the_sensors_module_is_read_only_as_it_may_be() {
        use crate::data::sensors_module::testing::{G1, GPU, add_mainline_fans, laptop};
        let read = |laptop: &FakeLaptop| {
            let mut files = Vec::new();
            let chips = read_all_at(laptop.sysfs(), &mut |path: &Path| {
                if path.starts_with(laptop.sysfs().path("/sys/class/hwmon/hwmon91")) {
                    files.push(path.file_name().unwrap().to_string_lossy().into_owned());
                }
                core_read::read_trimmed(path)
            });
            (chip(&chips, ids::SENSORS_MODULE).cloned(), files)
        };
        let laptop = laptop(&G1);
        let (chip, files) = read(&laptop);
        let chip = chip.unwrap();
        assert_eq!(chip.description().as_deref(), Some(s::SENSORS_MODULE()));
        assert_eq!(chip.read_every(), Some(firmware_fans::EVERY));
        assert_eq!(
            chip.read_every_note().as_deref(),
            Some("Updates every 5 seconds: each reading asks the firmware")
        );
        let shown: Vec<_> = chip
            .channels
            .iter()
            .map(|c| (c.label(), c.reading.clone(), c.max, c.crit))
            .collect();
        let row = |label: &str, reading| (label.to_owned(), reading, None, None);
        assert_eq!(
            shown,
            [
                row("EC CPU", Reading::Value(52.0)),
                row("EC GPU", Reading::Sleeping),
                row("Fan 1", Reading::Value(2200.0)),
                row("Fan 2", Reading::Value(2400.0)),
            ]
        );
        for file in &files {
            assert!(
                file.ends_with("_input") || file.ends_with("_label"),
                "{file}"
            );
        }
        assert!(!files.contains(&"temp2_input".to_owned()), "asleep");
        laptop.put(GPU, "active\n");
        assert!(read(&laptop).1.contains(&"temp2_input".to_owned()));
        // The kernel's own driver shows its fans: ours are not read, the temperatures are.
        add_mainline_fans(&laptop);
        let (chip, files) = read(&laptop);
        assert!(chip.unwrap().channels.iter().all(|c| c.kind == Kind::Temp));
        assert!(
            files.iter().all(|file| file.starts_with("temp")),
            "{files:?}"
        );
        let chips = read_now(laptop.sysfs());
        let fans = chips.iter().flat_map(|c| &c.channels);
        assert_eq!(fans.filter(|c| c.kind == Kind::Fan).count(), 2);
        let nothing = (None, Vec::<String>::new());
        laptop.sensors_status("g1-sensors-a OK\nstopped\n");
        assert_eq!(read(&laptop), nothing);
        laptop.sensors_status("g1-sensors-a DIGEST\n");
        assert_eq!(read(&laptop), nothing);
        laptop.sensors_status("g1-sensors-a OK\n");
        assert!(read(&laptop).0.is_some());
        laptop.bind_lll();
        assert_eq!(read(&laptop), nothing);
        let tested = FakeLaptop::new("82rg");
        let before = read_now(tested.sysfs());
        tested.bind_sensors_module(&G1);
        assert_eq!(read(&tested), nothing);
        assert_eq!(read_now(tested.sysfs()), before);
    }

    /// The module loaded again while this page reads it: nothing of either load is shown, though
    /// every file gave a value.
    #[test]
    fn a_reload_during_the_reading_shows_nothing_of_the_sensors_module() {
        use crate::data::sensors_module::testing::{G1, laptop};
        let laptop = laptop(&G1);
        let mut given = 0;
        let mut read = |reload: bool| {
            let mut reload = reload;
            let chips = read_all_at(laptop.sysfs(), &mut |path: &Path| {
                if path.starts_with(laptop.sysfs().path("/sys/class/hwmon/hwmon91")) {
                    if std::mem::take(&mut reload) {
                        laptop.bind_sensors_module(&G1);
                    }
                    given += usize::from(core_read::read_trimmed(path).is_some());
                }
                core_read::read_trimmed(path)
            });
            chip(&chips, ids::SENSORS_MODULE).is_some()
        };
        assert!(!read(true), "loaded again at its first file");
        assert!(read(false));
        assert!(given > 10, "every file of both loads was there: {given}");
    }

    /// This page and the fans of the Dashboard and the Performance page go through one cache: each
    /// file of the firmware's chip is read once, and never one that sets the fans.
    #[test]
    fn one_cache_for_every_reader() {
        let laptop = FakeLaptop::new("83f5-linux-7.2");
        let dir = laptop.sysfs().path("/sys/class/hwmon/hwmon7");
        let throttle = RefCell::new(Throttle::default());
        let read = RefCell::new(Vec::new());
        let now = Instant::now();
        let shared = |path: &Path| {
            throttle.borrow_mut().read(path, now, |path| {
                read.borrow_mut().push(path.to_owned());
                core_read::read_trimmed(path)
            })
        };
        let chips = read_all_at(laptop.sysfs(), &mut &shared);
        let shown = chip(&chips, firmware_fans::CHIP).unwrap().table_channels();
        assert_eq!(shown.count(), 2);
        let by_this_page = read.borrow().len();
        let fans = firmware_fans::read_fans(&dir, &shared);
        assert_eq!(fans[1].rpm, Some(2600));
        assert_eq!(read.borrow().len(), by_this_page, "nothing new to read");
        let mut files: Vec<String> = read
            .borrow()
            .iter()
            .map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().into_owned())
            .collect();
        files.sort();
        let all = files.len();
        files.dedup();
        assert_eq!(files.len(), all, "each file once: {files:?}");
        assert!(files.contains(&"fan2_max".to_owned()), "{files:?}");
        for file in &files {
            let sets = ["_target", "_div", "_min"]
                .iter()
                .any(|s| file.ends_with(s));
            assert!(!sets, "{file}");
        }
    }

    #[test]
    fn which_gpu_a_chip_belongs_to() {
        let what = |model: &str, chips: &[(&str, &str, &str)]| {
            let laptop = FakeLaptop::new(model);
            for (node, name, device) in chips {
                hwmon(&laptop, node, name, Some(device));
            }
            let read = read_now(laptop.sysfs());
            chips
                .iter()
                .map(|(_, name, _)| {
                    let found = chip(&read, name).unwrap();
                    (found.what.clone(), found.description())
                })
                .collect::<Vec<_>>()
        };
        // The AMD processor's GPU next to the NVIDIA one, whatever the boot display.
        assert_eq!(
            what(
                "82rg",
                &[
                    ("hwmon9", "amdgpu", "0000:34:00.0"),
                    ("hwmon12", "nouveau", "0000:01:00.0")
                ]
            ),
            [
                (
                    What::IntegratedGpu,
                    Some("Integrated graphics (AMD)".to_owned())
                ),
                (What::DiscreteGpu, Some("NVIDIA graphics".to_owned())),
            ]
        );
        // Intel is the processor's.
        assert_eq!(
            what("83f5", &[("hwmon7", "i915", "0000:00:02.0")]),
            [(
                What::IntegratedGpu,
                Some("Integrated graphics (Intel)".to_owned())
            )]
        );
        // An AMD processor alone.
        assert_eq!(
            what("no-dgpu", &[("hwmon5", "amdgpu", "0000:c2:00.0")]),
            [(
                What::IntegratedGpu,
                Some("Integrated graphics (AMD)".to_owned())
            )]
        );
    }
}
