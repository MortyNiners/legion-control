//! Kernel interfaces used on the reference laptop (Legion 5 Pro 16ARH7H, 82RG), the firmware
//! attributes of lenovo-wmi-other on machine types whose owner tested Custom mode through them, and
//! what the app looks at of the LenovoLegionLinux module (read only, [`crate::lll`]).
//! Readers live in the implementation modules; this file is the single list of paths.
//! The daemon may WRITE only the paths marked `writable` below.

pub const DMI_SYS_VENDOR: &str = "/sys/class/dmi/id/sys_vendor";
pub const DMI_PRODUCT_NAME: &str = "/sys/class/dmi/id/product_name";
pub const DMI_PRODUCT_VERSION: &str = "/sys/class/dmi/id/product_version";
pub const DMI_PRODUCT_FAMILY: &str = "/sys/class/dmi/id/product_family";
pub const DMI_BIOS_VERSION: &str = "/sys/class/dmi/id/bios_version";
/// The kernel's release, read only in a fake tree: on the live system it comes from `uname()`,
/// since the service's unit hides `/proc/sys` (`ProcSubset=pid`).
pub const KERNEL_RELEASE: &str = "/proc/sys/kernel/osrelease";
/// This boot's ID (random, a new one at every start of the kernel). The service's unit hides it
/// too and hands it over in [`crate::read::BOOT_ID_ENV`] ([`crate::read::Sysfs::boot_id`]).
pub const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// writable: one of `platform_profile_choices`, never Extreme's name ([`crate::profiles`]).
pub const PLATFORM_PROFILE: &str = "/sys/firmware/acpi/platform_profile";
pub const PLATFORM_PROFILE_CHOICES: &str = "/sys/firmware/acpi/platform_profile_choices";
/// Per-handler platform-profile devices (`platform-profile-N`, each with `name`, `choices` and
/// `profile`). The legacy [`PLATFORM_PROFILE`] file lists `custom` but refuses to be written
/// with it (EINVAL, measured on 82RG / kernel 7.0), so Custom is selected through the profile
/// file of the [`GAMEZONE_PROFILE_HANDLER`] device. writable: its `profile`, with `custom` and
/// with the names the legacy list lacks or must not get ([`crate::profiles::Profiles::write_path`]).
pub const PLATFORM_PROFILE_CLASS: &str = "/sys/class/platform-profile";
pub const GAMEZONE_PROFILE_HANDLER: &str = "lenovo-wmi-gamezone";

/// Every battery and charger input (`type`, `online`, `scope`; documented kernel ABI,
/// sysfs-class-power). The laptop's battery and adapter are found by type
/// ([`crate::read::Sysfs::battery_dir`], [`crate::read::Sysfs::adapter_dir`]).
pub const POWER_SUPPLIES: &str = "/sys/class/power_supply";
/// writable: `charge_types` of the battery, one of the bracket-listed values
/// ("[Fast] Standard Long_Life"), only of a battery with one of these names (the unit lists both).
pub const CHARGE_TYPES: &str = "charge_types";
pub const BATTERY_NAMES: [&str; 2] = ["BAT0", "BAT1"];
/// The link of the driver that adds files to a battery, below its directory: here ideapad-laptop,
/// whose `charge_types` it is then. Only whether it is there matters.
pub const IDEAPAD_EXTENSION: &str = "extensions/ideapad_laptop";
/// The battery and the adapter of the reference laptop, for the tests. Code finds them by type.
pub const BAT_DIR: &str = "/sys/class/power_supply/BAT0";
pub const BAT_CHARGE_TYPES: &str = "/sys/class/power_supply/BAT0/charge_types";
pub const AC_ONLINE: &str = "/sys/class/power_supply/ADP0/online";

/// ideapad-laptop attributes (writable: "0"/"1"). `fan_mode` is deliberately NOT used:
/// it goes through an unanalysed EC command and may fight the thermal mode.
pub const IDEAPAD_DIR: &str = "/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00";
pub const IDEAPAD_FN_LOCK: &str = "fn_lock";
pub const IDEAPAD_USB_CHARGING: &str = "usb_charging";

/// writable: 0..=max_brightness (1 on keyboards that are only on or off). ideapad-laptop's name;
/// other LEDs called `*::kbd_backlight` may belong to an external keyboard.
pub const KBD_BACKLIGHT_DIR: &str = "/sys/class/leds/platform::kbd_backlight";

/// The discrete GPU of the tested machine types (RTX 3070 Ti Laptop on 82RG). Elsewhere it is
/// found by vendor ([`crate::read::Sysfs::dgpu_device`]). runtime_status: active/suspended.
pub const DGPU_PCI: &str = "/sys/bus/pci/devices/0000:01:00.0";
/// Every PCI device by address. `vendor`, `class`, `boot_vga` and `power_state` are cached by the
/// PCI core, so reading them never wakes a device (config-space reads would).
pub const PCI_DEVICES: &str = "/sys/bus/pci/devices";
/// One directory per loaded kernel module (`nvidia`, `nouveau`, ...).
pub const SYS_MODULE: &str = "/sys/module";

/// The decision of `legion-control-gpu-boot.service` for the running boot (JSON, world-readable,
/// written once per boot before udev starts). Missing when the start-up
/// helper did not run. Read by the daemon, and by the app while the daemon does not run.
pub const GPU_BOOT_STATUS: &str = "/run/legion-control-gpu-boot/status.json";
/// The modprobe file through which the start-up helper blocks the NVIDIA driver for the running
/// boot. Written just before [`GPU_BOOT_STATUS`], so it also tells an iGPU-only boot whose status
/// could not be written.
pub const GPU_BOOT_MODPROBE: &str = "/run/modprobe.d/legion-control-igpu-only.conf";
/// What Hybrid-Auto's lock service (`legion-control-gpu-auto.service`) is doing (JSON,
/// world-readable, replaced atomically). systemd removes it when the
/// service stops. Read by the daemon, and by the app while the daemon does not run.
pub const GPU_AUTO_STATUS: &str = "/run/legion-control-gpu-auto/status.json";
/// Ubuntu's nvidia-prime profile: `off` means `prime-select intel` blocks the NVIDIA driver.
/// Read only.
pub const PRIME_DISCRETE: &str = "/etc/prime-discrete";
/// UPower's switch for GNOME's "Preserve battery health" (Settings › Power › Battery Charging):
/// exactly `1` while it is on. UPower writes it with the switch and puts the limit back at each of
/// its own starts while it reads `1`; on a battery whose only limit is `charge_types` (UPower 1.91
/// and newer) that is a write of `Long_Life`, i.e. Conservation. Mode
/// 0640, owned by root: only the service reads it. Read only.
pub const UPOWER_CHARGE_LIMIT: &str = "/var/lib/upower/charging-threshold-status";

pub const HWMON_ROOT: &str = "/sys/class/hwmon";

/// The platform device of the sensors module ([`crate::ids::SENSORS_MODULE`]), there while it is
/// loaded: `status` says which firmware it knows is this one (no firmware call), `hwmon/hwmonN` is
/// its hwmon device where it has a reading. World-readable, read only, by the app alone.
pub const SENSORS_DEVICE: &str = "/sys/devices/platform/legion_control_sensors";
/// The file that has the sensors module loaded at each start: the user turned it on with
/// `legion-control-sensors enable`. Only whether it is there matters.
pub const SENSORS_OPT_IN: &str = "/etc/modules-load.d/legion-control-sensors.conf";

/// The energy counters of powercap's RAPL zones (`intel_rapl_msr`, also on AMD Zen; on the 82RG
/// with Linux 7.0 too): one directory per zone, `intel-rapl:<N>` for a package and
/// `intel-rapl:<N>:<M>` for a part of it. `name` and `max_energy_range_uj` are world-readable,
/// `energy_uj` is root's alone (mode 0400 since CVE-2020-8694), so only the service reads it, and
/// it hands out nothing but a coarse mean. No firmware call. Read only.
pub const POWERCAP_CLASS: &str = "/sys/class/powercap";
/// The start of the name of a zone of `intel_rapl_msr` (not `intel-rapl-mmio:`, the same package
/// once more on some Intel processors).
pub const RAPL_ZONE_PREFIX: &str = "intel-rapl:";
/// The `name` of the zone of the whole first processor package.
pub const RAPL_PACKAGE_NAME: &str = "package-0";
/// Microjoules since an arbitrary start; it starts again from 0 after `max_energy_range_uj`.
pub const RAPL_ENERGY: &str = "energy_uj";
pub const RAPL_MAX_ENERGY: &str = "max_energy_range_uj";

/// The WMI device our kernel module binds (fan method GUID). Every firmware attribute of the
/// module lives here (fixed path, unlike the hwmon number). "rw" attributes are written only by
/// the daemon; the module validates, writes and reads back.
pub const LCW_WMI_DIR: &str = "/sys/bus/wmi/devices/92549549-4BDE-4F06-AC04-CE8BF898DBAA";
/// rw "0"/"1".
pub const WIN_KEY_LOCK: &str = "win_key_lock";
/// rw "0"/"1".
pub const TOUCHPAD_LOCK: &str = "touchpad_lock";

/// ro: GZ 45, the selected mode: "1" quiet, "2" balanced, "3" performance, "255" custom.
pub const THERMAL_MODE_SELECTED: &str = "thermal_mode_selected";
/// ro: GZ 55, the effective mode: "1".."3" (custom reads 3).
pub const THERMAL_MODE_EFFECTIVE: &str = "thermal_mode_effective";
/// ro: "1" when GZ 47 == 1 (full-power adapter), else "0".
pub const AC_FULL_POWER: &str = "ac_full_power";
/// rw "0"/"1": GZ 51 / GZ 50. Only present when GZ 49 == 1.
pub const PANEL_OVERDRIVE: &str = "panel_overdrive";
/// rw "0"/"1": FAN 2 / FAN 1.
pub const FAN_FULLSPEED: &str = "fan_fullspeed";
/// rw "M L1 .. L10" (custom mode only): FAN 6. Reads the last curve the module wrote.
pub const FAN_CURVE: &str = "fan_curve";
/// ro "m1 .. m10": lowest level per point.
pub const FAN_CURVE_MIN: &str = "fan_curve_min";
/// wo "1": slot initialisation before entering Custom (full-power adapter only).
pub const CUSTOM_PREPARE: &str = "custom_prepare";
/// rw W / °C (custom mode only for writes); `<name>_range` ro "min max step".
pub const PPT_PL1_SPL: &str = "ppt_pl1_spl";
pub const PPT_PL2_SPPT: &str = "ppt_pl2_sppt";
pub const PPT_PL3_FPPT: &str = "ppt_pl3_fppt";
pub const CPU_TEMP: &str = "cpu_temp";
pub const GPU_CTGP: &str = "gpu_ctgp";
pub const GPU_PPAB: &str = "gpu_ppab";
pub const GPU_TEMP_LIMIT: &str = "gpu_temp_limit";
/// Suffix of the range attribute of every limit above.
pub const RANGE_SUFFIX: &str = "_range";
/// rw "0" hybrid / "1" dGPU only: GZ 42 / GZ 41. Reads the mode of the running boot; a write
/// takes effect at the next boot.
pub const GPU_MUX: &str = "gpu_mux";
/// rw "0" hybrid / "1" iGPU only / "2" auto: GZ 65. Exported by the kernel module but never
/// written by the daemon: iGPU only is a driver block applied at start-up instead, and the
/// firmware's runtime eject is not safe with the NVIDIA driver.
pub const IGPU_MODE: &str = "igpu_mode";
/// wo "0"/"1": GZ 66. Never written by the daemon (see [`IGPU_MODE`]).
pub const DGPU_NOTIFY: &str = "dgpu_notify";
/// ro "1" when GZ 4 == 5 (firmware allows GPU overclocking), else "0".
pub const GPU_OC_SUPPORTED: &str = "gpu_oc_supported";

/// The firmware attributes of lenovo-wmi-other (Linux 6.17 and newer): one
/// device `lenovo-wmi-other-<N>` with a directory per setting below [`FW_ATTRIBUTES`]. Used only on
/// a machine type of `support::MAINLINE_TESTED` whose owner tested Custom mode through them. Every
/// file but [`FW_CURRENT_VALUE`] comes from the driver's table; reading `current_value` is a
/// firmware call.
pub const FIRMWARE_ATTRIBUTES_CLASS: &str = "/sys/class/firmware-attributes";
pub const WMI_OTHER_DEVICE_PREFIX: &str = "lenovo-wmi-other-";
/// The numbers `<N>` that are used; the service's unit opens the files of both.
pub const WMI_OTHER_INSTANCES: [u32; 2] = [0, 1];
pub const FW_ATTRIBUTES: &str = "attributes";
/// writable: only for the four names of `CustomLimit::mainline_attribute`, on laptops of
/// `support::MAINLINE_TESTED`, and only in Custom mode (the driver refuses it otherwise).
pub const FW_CURRENT_VALUE: &str = "current_value";
pub const FW_MIN_VALUE: &str = "min_value";
pub const FW_MAX_VALUE: &str = "max_value";
pub const FW_DEFAULT_VALUE: &str = "default_value";
pub const FW_SCALAR_INCREMENT: &str = "scalar_increment";
pub const FW_TYPE: &str = "type";
pub const FW_TYPE_INTEGER: &str = "integer";

/// The CPU's package temperature: hwmon `name` and the `tempN_label` of the channel (AMD, Intel).
/// What the watchdog of Custom mode through lenovo-wmi-other reads; no firmware call.
pub const CPU_PACKAGE_SENSORS: [(&str, &str); 2] =
    [("k10temp", "Tctl"), ("coretemp", "Package id 0")];

/// The firmware's ACPI tables, mode 0400 (root only): only the service's firmware test reads
/// them, and of them only `DSDT` and `SSDTn` ([`crate::fwtest::sources`]).
pub const ACPI_TABLES: &str = "/sys/firmware/acpi/tables";
/// The SSDTs the firmware loaded at run time (`SSDTn`, also 0400).
pub const ACPI_TABLES_DYNAMIC: &str = "/sys/firmware/acpi/tables/dynamic";
/// One link per WMI device (`<GUID>`, `<GUID>-N` when a GUID is declared more than once), to its
/// device below its PNP0C14 ACPI device. World-readable: `guid`, `object_id`, `notify_id`,
/// `instance_count`, and `firmware_node/path` of the PNP0C14 device ([`crate::fwtest::wmi_map`]).
pub const WMI_DEVICES: &str = "/sys/bus/wmi/devices";

/// Input class devices, for the touchpad-lock guard (is another mouse connected?).
pub const INPUT_CLASS: &str = "/sys/class/input";

/// The kernel module of LenovoLegionLinux (`legion_laptop`, another project,
/// https://github.com/johnfanv2/LenovoLegionLinux): never written, and of it only what
/// [`crate::lll`] lists is looked at. Its platform driver, named `legion`, with a link for each
/// device it is bound to (and `module`, the link to the module that registered it).
pub const LLL_PLATFORM_DRIVER: &str = "/sys/bus/platform/drivers/legion";
/// The device that driver binds from Linux 7.0 on: its own platform device (LenovoLegionLinux
/// 0.0.21 and newer).
pub const LLL_DEVICE_VIRTUAL: &str = "legion";
/// The device it binds before Linux 7.0: the EC's ACPI device.
pub const LLL_DEVICE_EC: &str = "PNP0C09:00";
/// Its WMI driver, with a link for each WMI device it holds.
pub const LLL_WMI_DRIVER: &str = "/sys/bus/wmi/drivers/legion_wmi";
/// GameZone's WMI device: its `driver` link names the driver that holds it (the kernel's
/// `lenovo_wmi_gamezone`, or LenovoLegionLinux's `legion_wmi`). Only the link is read.
pub const GAMEZONE_WMI_DEVICE: &str = "/sys/bus/wmi/devices/887B54E3-DDDC-4B2C-8B88-68A26A8835D0";
/// The module's parameters, mode 0440: only root can read them.
pub const LLL_PARAMETERS: &str = "/sys/module/legion_laptop/parameters";
