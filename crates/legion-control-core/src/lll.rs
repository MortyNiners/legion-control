//! The kernel module of LenovoLegionLinux, `legion_laptop` (another project,
//! https://github.com/johnfanv2/LenovoLegionLinux): whether it is loaded, whether it is bound to
//! this laptop, and whether it holds GameZone's WMI device.
//!
//! Nothing here reads a value of the module. [`Lll::detect`] looks only at which devices its two
//! drivers hold (directory entries and links), whether one fixed file name exists, and the name of
//! the driver that holds GameZone's WMI device. Each read of most of its files is a firmware
//! call, and some of those calls are hazardous on the 82RG, so the app never reads
//! them: only the sensor files of [`is_sensor_file`], and only where the support list allows it
//! (`support::LLL_CONFIRMED`). The one other file read is its `force` parameter ([`force`]), by the
//! service alone (mode 0440), for that same decision. Nothing of it is ever written.
//!
//! Facts used, from its `kernel_module/legion-laptop.c` at the tags v0.0.20 and v0.1.11
//! (https://github.com/johnfanv2/LenovoLegionLinux/blob/v0.1.11/kernel_module/legion-laptop.c):
//! - Its platform driver is called `legion` (v0.1.11 L12804-L12816). From Linux 7.0 on, releases
//!   0.0.21 and newer register a platform device of their own, also called `legion`, when the
//!   module loads, and bind it when the laptop passes their checks (L12821-L12842); before 7.0 they
//!   bind the EC's ACPI device `PNP0C09:00`.
//! - Release 0.0.20 matches only the ACPI id `PNP0C09` (v0.0.20 L6351-L6355), which Linux 7.0's
//!   `acpi-ec` driver holds itself (its issue #422): on 7.0 it loads and binds nothing. That is the
//!   version of Ubuntu 26.04's `lenovolegionlinux-dkms`.
//! - Its WMI driver `legion_wmi` is registered only when the platform driver binds (v0.1.11
//!   L12665, v0.0.20 L6242), and its table lists GameZone's GUID (v0.1.11 L10856-L10866). Models
//!   whose configuration sets `leave_gamezone_wmi_unbound` leave that one device to the kernel's
//!   `lenovo-wmi-gamezone`; the configuration of the 82RG's BIOS family (`model_v0`, JUCN) does not
//!   (L760-L783). Only one driver can hold the device: where `legion_wmi` holds it, the kernel has
//!   no GameZone handler in that boot (its issue #625).
//! - Its hwmon device is called `legion_hwmon` (L132, L12041), with the sensors `temp1` (CPU),
//!   `temp2` (GPU), `temp3` (IC) and `fan1` to `fan4` as `_input` and `_label` (L11240-L11253).
//! - `fancurve_speed_unit` first appears in 0.0.32 (shown where the model has a fan curve,
//!   L10578-L10580); `pwm1_mode` of the hwmon device was removed in 0.0.21.

use std::fs;
use std::path::{Path, PathBuf};

use crate::paths;
use crate::read::{Sysfs, parse_kernel_version, read_trimmed};

/// The module's name, its folder below `/sys/module`.
pub const MODULE: &str = "legion_laptop";
/// The name of its WMI driver.
pub const WMI_DRIVER: &str = "legion_wmi";
/// The name of the kernel's GameZone driver (`drivers/platform/x86/lenovo/wmi-gamezone.c`).
pub const MAINLINE_GAMEZONE_DRIVER: &str = "lenovo_wmi_gamezone";
/// The `name` of its hwmon device.
pub const HWMON_NAME: &str = "legion_hwmon";
/// A file of its device that exists in 0.0.32 and newer ([`Lll::speed_unit`]). Never read.
pub const SPEED_UNIT_FILE: &str = "fancurve_speed_unit";
/// Its parameter that skips its checks of the laptop ([`force`]).
pub const FORCE_PARAMETER: &str = "force";
/// Its GPU temperature channel (`temp2`, L11242): read only while the GPU is awake.
pub const GPU_TEMP_CHANNEL: u32 = 2;

/// The device the module's platform driver `legion` is bound to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Device {
    /// None.
    #[default]
    Unbound,
    /// Its own platform device `legion` (Linux 7.0 and newer).
    Virtual,
    /// The EC's ACPI device `PNP0C09:00` (before Linux 7.0).
    Ec,
    /// Another one, or more than one.
    Other,
}

impl Device {
    /// The name of its link in the driver's folder, for the fixed names.
    pub fn name(self) -> Option<&'static str> {
        match self {
            Self::Virtual => Some(paths::LLL_DEVICE_VIRTUAL),
            Self::Ec => Some(paths::LLL_DEVICE_EC),
            Self::Unbound | Self::Other => None,
        }
    }

    /// The device the module binds on this kernel: its own from Linux 7.0 on, else the EC's.
    pub fn of_kernel(version: (u32, u32)) -> Self {
        if version >= (7, 0) {
            Self::Virtual
        } else {
            Self::Ec
        }
    }
}

/// Which driver holds GameZone's WMI device ([`paths::GAMEZONE_WMI_DEVICE`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GameZone {
    /// No driver, or no such device.
    #[default]
    Unbound,
    /// The kernel's `lenovo_wmi_gamezone`.
    Mainline,
    /// LenovoLegionLinux's `legion_wmi`: the kernel's GameZone driver is missing in this boot.
    Lll,
    Other,
}

/// What the system shows of the LenovoLegionLinux module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lll {
    /// `/sys/module/legion_laptop` exists.
    pub loaded: bool,
    /// What its platform driver is bound to; only a driver `legion` whose `module` link names
    /// `legion_laptop` counts.
    pub device: Device,
    /// Its WMI driver `legion_wmi` holds at least one WMI device.
    pub wmi_bound: bool,
    pub gamezone: GameZone,
    /// [`SPEED_UNIT_FILE`] exists in the folder of the device it is bound to (0.0.32 and newer).
    pub speed_unit: bool,
}

impl Lll {
    /// Looks at the drivers' folders and links; reads no file of the module.
    pub fn detect(sysfs: &Sysfs) -> Self {
        let driver = sysfs.path(paths::LLL_PLATFORM_DRIVER);
        let ours = link_name(&driver.join("module")).as_deref() == Some(MODULE);
        let devices = if ours {
            device_links(&driver)
        } else {
            Vec::new()
        };
        let device = match devices.as_slice() {
            [] => Device::Unbound,
            [one] if one == paths::LLL_DEVICE_VIRTUAL => Device::Virtual,
            [one] if one == paths::LLL_DEVICE_EC => Device::Ec,
            _ => Device::Other,
        };
        let speed_unit = device
            .name()
            .is_some_and(|name| exists(&driver.join(name).join(SPEED_UNIT_FILE)));
        let gamezone = match link_name(&sysfs.path(paths::GAMEZONE_WMI_DEVICE).join("driver")) {
            None => GameZone::Unbound,
            Some(name) if name == WMI_DRIVER => GameZone::Lll,
            Some(name) if name == MAINLINE_GAMEZONE_DRIVER => GameZone::Mainline,
            Some(_) => GameZone::Other,
        };
        Self {
            loaded: exists(&sysfs.path(paths::SYS_MODULE).join(MODULE)),
            device,
            wmi_bound: !device_links(&sysfs.path(paths::LLL_WMI_DRIVER)).is_empty(),
            gamezone,
            speed_unit,
        }
    }

    /// It is bound to this laptop: it can change the same settings as this app. Loaded alone, it
    /// does nothing (Ubuntu's 0.0.20 on Linux 7.0).
    pub fn bound(&self) -> bool {
        self.device != Device::Unbound || self.wmi_bound
    }

    /// Loaded but bound to nothing.
    pub fn idle(&self) -> bool {
        self.loaded && !self.bound()
    }

    /// Its `legion_wmi` holds GameZone's WMI device: no thermal modes in this boot.
    pub fn holds_gamezone(&self) -> bool {
        self.gamezone == GameZone::Lll
    }

    /// What the module must show before its sensors are read: bound to the device of this kernel
    /// (`version`), with the file of 0.0.32 and newer.
    fn sensors_ready(&self, version: Option<(u32, u32)>) -> bool {
        version.is_some_and(|v| self.device == Device::of_kernel(v)) && self.speed_unit
    }
}

/// The module's `force` parameter: `Some(false)` for `N`. `None` where it cannot be read, which is
/// everywhere but in a program running as root (mode 0440), or where the module is not loaded.
/// No firmware call.
pub fn force(sysfs: &Sysfs) -> Option<bool> {
    let path = sysfs.path(paths::LLL_PARAMETERS).join(FORCE_PARAMETER);
    match read_trimmed(&path)?.as_str() {
        "Y" | "1" => Some(true),
        "N" | "0" => Some(false),
        _ => None,
    }
}

/// Which load of the module this is: the inode of its folder below `/sys/module`, `None` while it is
/// not loaded. sysfs gives each new folder a new inode (kernfs allocates its ids cyclically), so
/// after `rmmod` and `modprobe`, perhaps with other parameters (`force`), it differs. A `stat`,
/// no firmware call.
pub fn instance(sysfs: &Sysfs) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(sysfs.path(paths::SYS_MODULE).join(MODULE))
        .ok()
        .map(|meta| meta.ino())
}

/// The load of the module whose `force` reads `N` ([`force`]): its [`instance`], looked at before
/// and after that read, so that a load that came in between is not taken for the one read. `None`
/// where `force` cannot be read (everywhere but as root), reads `Y`, or the load changed. Two
/// `stat`s and one read of the parameter, no firmware call.
pub fn unforced_instance(sysfs: &Sysfs) -> Option<u64> {
    unforced_instance_with(sysfs, force)
}

/// [`unforced_instance`], with `force` read through `read_force`.
fn unforced_instance_with(
    sysfs: &Sysfs,
    read_force: impl FnOnce(&Sysfs) -> Option<bool>,
) -> Option<u64> {
    let before = instance(sysfs)?;
    let unforced = read_force(sysfs) == Some(false);
    (unforced && instance(sysfs) == Some(before)).then_some(before)
}

/// The folder of the module's hwmon device where its sensors may be read: the module is bound to
/// the device of the running kernel and has [`SPEED_UNIT_FILE`], our own kernel module shows no sign
/// of being bound, and there is exactly one hwmon device named [`HWMON_NAME`]. Reads the `name` of
/// each hwmon device, nothing of the module. Whether the support list allows it on this machine
/// type, and the `force` parameter, are asked elsewhere (`Support::lll_sensors`,
/// `Sysfs::capabilities`).
pub fn sensors_dir(sysfs: &Sysfs) -> Option<PathBuf> {
    let version = sysfs
        .kernel_release()
        .and_then(|release| parse_kernel_version(&release));
    if !Lll::detect(sysfs).sensors_ready(version) || sysfs.our_module_present() {
        return None;
    }
    hwmon(sysfs)
}

/// The one hwmon device named [`HWMON_NAME`]; `None` when there is none or more than one.
pub fn hwmon(sysfs: &Sysfs) -> Option<PathBuf> {
    let entries = fs::read_dir(sysfs.path(paths::HWMON_ROOT)).ok()?;
    let mut found = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| read_trimmed(&dir.join("name")).as_deref() == Some(HWMON_NAME));
    let one = found.next()?;
    found.next().is_none().then_some(one)
}

/// A file of the module's hwmon device that may be read: `temp1` to `temp3` and `fan1` to `fan4`,
/// `_input` or `_label`. Never `fanN_target` (on the 82RG's BIOS family two EC bytes that
/// LenovoLegionLinux itself calls power-limit setpoints), never `fanN_max` (a firmware call on its
/// WMI models), never a file of its fan curve.
pub fn is_sensor_file(name: &str) -> bool {
    let channel = |prefix: &str, last: u8| {
        name.strip_prefix(prefix)
            .and_then(|rest| rest.split_once('_'))
            .is_some_and(|(number, suffix)| {
                matches!(number.as_bytes(), [n] if (b'1'..=last).contains(n))
                    && matches!(suffix, "input" | "label")
            })
    };
    channel("temp", b'3') || channel("fan", b'4')
}

/// The links in a driver's folder, but `module`: the devices it holds, by name.
fn device_links(driver: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(driver) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != "module")
        .collect();
    names.sort();
    names
}

/// The last part of the target of a link.
fn link_name(link: &Path) -> Option<String> {
    let target = fs::read_link(link).ok()?;
    Some(target.file_name()?.to_str()?.to_owned())
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeLaptop;

    #[test]
    fn each_fake_laptop_shows_what_its_module_does() {
        let detect = |name: &str| Lll::detect(FakeLaptop::new(name).sysfs());
        // Not there at all.
        assert_eq!(detect("82rg"), Lll::default());
        // Ubuntu 26.04's 0.0.20 on Linux 7.0: loaded, bound to nothing.
        let idle = detect("lll-0.0.20-7.0-unbound");
        assert!(idle.loaded && idle.idle() && !idle.bound());
        assert_eq!(idle.device, Device::Unbound);
        assert!(!idle.wmi_bound && !idle.holds_gamezone() && !idle.speed_unit);
        // 0.1.11 on the 82RG and Linux 7.0: its own device, and GameZone's WMI device.
        let bound = detect("lll-0.1.11-7.0");
        assert!(bound.loaded && bound.bound() && !bound.idle());
        assert_eq!(bound.device, Device::Virtual);
        assert!(bound.wmi_bound && bound.holds_gamezone() && bound.speed_unit);
        // 0.0.20 before 7.0: the EC's device, GameZone left to the kernel.
        let old = detect("lll-0.0.20-6.18");
        assert_eq!(old.device, Device::Ec);
        assert!(old.bound() && !old.holds_gamezone() && !old.speed_unit);
        // A model whose configuration leaves GameZone to the kernel.
        let sensors = detect("lll-0.1.11-7.3-83n2");
        assert_eq!(sensors.device, Device::Virtual);
        assert_eq!(sensors.gamezone, GameZone::Mainline);
        assert!(sensors.wmi_bound && sensors.speed_unit);
    }

    #[test]
    fn only_its_own_driver_counts() {
        // A driver `legion` of another module, with a device: not this module.
        let laptop = FakeLaptop::new("lll-0.1.11-7.0");
        let driver = laptop.sysfs().path(paths::LLL_PLATFORM_DRIVER);
        fs::remove_file(driver.join("module")).unwrap();
        std::os::unix::fs::symlink("../../../../module/other", driver.join("module")).unwrap();
        assert_eq!(Lll::detect(laptop.sysfs()).device, Device::Unbound);
        // Its WMI driver holding anything counts as bound, whatever the platform driver does.
        assert!(Lll::detect(laptop.sysfs()).bound());
        // Two devices, or one of another name: bound, but not as a known device.
        let laptop = FakeLaptop::new("lll-0.1.11-7.0");
        let driver = laptop.sysfs().path(paths::LLL_PLATFORM_DRIVER);
        std::os::unix::fs::symlink(
            "../../../../devices/platform/legion",
            driver.join("VPC2004:00"),
        )
        .unwrap();
        let lll = Lll::detect(laptop.sysfs());
        assert_eq!(lll.device, Device::Other);
        assert!(lll.bound() && !lll.speed_unit);
    }

    #[test]
    fn the_sensors_need_the_device_of_the_kernel() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        assert!(sensors_dir(laptop.sysfs()).is_some());
        // Before 7.0 the module binds the EC's device.
        laptop.put(paths::KERNEL_RELEASE, "6.18.2\n");
        assert_eq!(sensors_dir(laptop.sysfs()), None);
        // A kernel whose version cannot be told.
        laptop.put(paths::KERNEL_RELEASE, "unknown\n");
        assert_eq!(sensors_dir(laptop.sysfs()), None);
        // Older than 0.0.32.
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.remove(&format!("/sys/devices/platform/legion/{SPEED_UNIT_FILE}"));
        assert_eq!(sensors_dir(laptop.sysfs()), None);
        // Our own module bound too (with force=1), or only loaded.
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.bind_our_module();
        assert_eq!(sensors_dir(laptop.sysfs()), None);
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.put("/sys/module/legion_control_wmi/refcnt", "0\n");
        assert_eq!(sensors_dir(laptop.sysfs()), None);
        // Two devices called legion_hwmon, or none.
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.put("/sys/class/hwmon/hwmon30/name", "legion_hwmon\n");
        assert_eq!(sensors_dir(laptop.sysfs()), None);
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.remove("/sys/class/hwmon/hwmon7");
        assert_eq!(sensors_dir(laptop.sysfs()), None);
        // Loaded but not bound.
        assert_eq!(
            sensors_dir(FakeLaptop::new("lll-0.0.20-7.0-unbound").sysfs()),
            None
        );
    }

    #[test]
    fn force_is_read_only_where_it_can_be() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        assert_eq!(force(laptop.sysfs()), Some(false));
        // Mode 0440: written again as a new file.
        let set = |text: &str| {
            laptop.remove("/sys/module/legion_laptop/parameters/force");
            laptop.put("/sys/module/legion_laptop/parameters/force", text);
        };
        set("Y\n");
        assert_eq!(force(laptop.sysfs()), Some(true));
        set("maybe\n");
        assert_eq!(force(laptop.sysfs()), None);
        // As a user sees it: root's alone.
        laptop.unreadable("/sys/module/legion_laptop/parameters/force");
        assert_eq!(force(laptop.sysfs()), None);
        assert_eq!(force(FakeLaptop::new("82rg").sysfs()), None);
    }

    #[test]
    fn each_load_of_the_module_is_another_instance() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let first = instance(laptop.sysfs());
        assert!(first.is_some());
        assert_eq!(instance(laptop.sysfs()), first, "the same load");
        // Loaded again: a new folder while the old one is still there, so it cannot get its inode.
        let module = laptop.sysfs().path("/sys/module/legion_laptop");
        let old = laptop.sysfs().path("/sys/module/legion_laptop.old");
        laptop.put("/sys/module/legion_laptop.new/refcnt", "0\n");
        fs::rename(&module, &old).unwrap();
        fs::rename(
            laptop.sysfs().path("/sys/module/legion_laptop.new"),
            &module,
        )
        .unwrap();
        let second = instance(laptop.sysfs());
        assert!(second.is_some() && second != first);
        // Not loaded.
        fs::remove_dir_all(&module).unwrap();
        assert_eq!(instance(laptop.sysfs()), None);
        assert_eq!(instance(FakeLaptop::new("82rg").sysfs()), None);
    }

    /// The load whose `force` reads `N` is the one before and after that read; a load that came
    /// in between, one with `force=Y` or one whose `force` cannot be read is none.
    #[test]
    fn the_unforced_load_is_the_one_whose_force_was_read() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let load = unforced_instance(laptop.sysfs());
        assert!(load.is_some());
        assert_eq!(load, instance(laptop.sysfs()));
        // Loaded again while `force` was read: not that load.
        let reload = |sysfs: &Sysfs| {
            let module = sysfs.path("/sys/module/legion_laptop");
            let new = sysfs.path("/sys/module/legion_laptop.new");
            fs::create_dir_all(new.join("parameters")).unwrap();
            fs::write(new.join("parameters/force"), "N\n").unwrap();
            fs::rename(&module, sysfs.path("/sys/module/legion_laptop.old")).unwrap();
            fs::rename(&new, &module).unwrap();
            force(sysfs)
        };
        assert_eq!(unforced_instance_with(laptop.sysfs(), reload), None);
        assert!(instance(laptop.sysfs()).is_some_and(|now| Some(now) != load));
        // With `force=Y`, or where it cannot be read (as a user), or not loaded: none.
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.remove("/sys/module/legion_laptop/parameters/force");
        laptop.put("/sys/module/legion_laptop/parameters/force", "Y\n");
        assert_eq!(unforced_instance(laptop.sysfs()), None);
        laptop.unreadable("/sys/module/legion_laptop/parameters/force");
        assert_eq!(unforced_instance(laptop.sysfs()), None);
        assert_eq!(unforced_instance(FakeLaptop::new("82rg").sysfs()), None);
    }

    #[test]
    fn only_the_sensor_files_may_be_read() {
        for name in [
            "temp1_input",
            "temp1_label",
            "temp3_input",
            "fan1_input",
            "fan4_label",
        ] {
            assert!(is_sensor_file(name), "{name}");
        }
        for name in [
            "temp4_input",
            "temp0_input",
            "temp1_max",
            "temp12_input",
            "fan1_target",
            "fan2_max",
            "fan5_input",
            "fan1_min",
            "pwm1_auto_point1_pwm",
            "pwm1_auto_point1_temp",
            "pwm1_mode",
            "auto_points_size",
            "minifancurve",
            "name",
            "fan_input",
            "fan1_input_x",
        ] {
            assert!(!is_sensor_file(name), "{name}");
        }
    }
}
