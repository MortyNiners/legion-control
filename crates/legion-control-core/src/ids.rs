//! Every externally visible identifier lives here so a rename touches one file.

/// Application ID (desktop file, GSettings, icons). The project lives at
/// github.com/MortyNiners/legion-control; the ID keeps its first name, which only the app uses.
pub const APP_ID: &str = "io.github.legioncontrol.LegionControl";
/// Well-known name of the daemon on the system bus.
pub const BUS_NAME: &str = "io.github.legioncontrol.Daemon";
pub const OBJECT_PATH: &str = "/io/github/legioncontrol/Daemon";
pub const INTERFACE: &str = "io.github.legioncontrol.Daemon1";
/// polkit action required for every setter.
pub const POLKIT_ACTION_CHANGE: &str = "io.github.legioncontrol.change-settings";
/// Name of the hwmon device exported by our kernel module (`kernel/legion_control_wmi.c`).
pub const HWMON_NAME: &str = "legion_control";
/// The read-only sensors module (`kernel/sensors`), for models the kernel module above is not for:
/// its name, that of its platform device and of its hwmon device.
pub const SENSORS_MODULE: &str = "legion_control_sensors";

// The WMI GUIDs of the firmware test's catalogue ([`crate::fwtest::catalogue`]), as the kernel
// names the devices in `/sys/bus/wmi/devices`. Lenovo's firmware declares them in `_WDG`.

/// GameZone: thermal modes, the adapter, the MUX, keyboard and touchpad locks, on G0 the fans.
pub const WMI_GAMEZONE: &str = "887B54E3-DDDC-4B2C-8B88-68A26A8835D0";
/// The fan methods (G1: speeds, temperatures, full speed, the fan table).
pub const WMI_FAN: &str = "92549549-4BDE-4F06-AC04-CE8BF898DBAA";
/// "Other" (G2: feature values by a 32-bit id, method 17 to read one).
pub const WMI_OTHER: &str = "DC2A8805-3A8C-41BA-A6F7-092E0089CD3B";
/// The CPU power limits.
pub const WMI_CPU: &str = "14AFD777-106F-4C9B-B334-D388DC7809BE";
/// The GPU power limits.
pub const WMI_GPU: &str = "DA7547F1-824D-405F-BE79-D9903E29CED7";
/// A data block: the fan table.
pub const WMI_FAN_TABLE: &str = "87FB2A6D-D802-48E7-9208-4576C5F5C8D8";
/// A data block: what each "Other" feature supports (G2).
pub const WMI_CD00: &str = "362A3AFE-3D96-4665-8530-96DAD5BB300E";
/// A data block: the limits of each "Other" feature (G2).
pub const WMI_CD01: &str = "7A8F5407-CB67-4D6E-B547-39B3BE018154";
/// A data block: the fans the firmware has (G2).
pub const WMI_FAN_TEST_DATA: &str = "B642801B-3D21-45DE-90AE-6E86F164FB21";
