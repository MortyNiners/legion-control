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
