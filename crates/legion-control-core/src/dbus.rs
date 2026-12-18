//! D-Bus contract. The daemon implements it with `#[zbus::interface]`, the GUI uses [`DaemonProxy`].
//!
//! Interface `io.github.legioncontrol.Daemon1` at `/io/github/legioncontrol/Daemon` on the SYSTEM bus.
//! Complex values are JSON strings of the types in [`crate::model`] (keeps the GUI/daemon in lockstep).
//! Every setter: checks polkit action `io.github.legioncontrol.change-settings`, validates the value
//! against `Capabilities`, writes the kernel interface, re-reads it, emits `StateChanged`, and returns
//! Setters are sent with ALLOW_INTERACTIVE_AUTH so polkit may prompt the user.
//! an error named `io.github.legioncontrol.Error.<NotSupported|InvalidValue|NotAuthorized|Io>` on failure.

use zbus::proxy;

#[proxy(
    interface = "io.github.legioncontrol.Daemon1",
    default_service = "io.github.legioncontrol.Daemon",
    default_path = "/io/github/legioncontrol/Daemon"
)]
pub trait Daemon {
    /// JSON of [`crate::model::Capabilities`].
    fn get_capabilities(&self) -> zbus::Result<String>;
    /// JSON of [`crate::model::State`].
    fn get_state(&self) -> zbus::Result<String>;
    /// JSON of [`crate::model::FirmwareTest`]: the firmware test ([`crate::fwtest`]), which reads
    /// the root-only DSDT and SSDTs and calls no firmware function. No polkit: only facts derived
    /// from the firmware's code leave the service. It runs on the first call in the service's
    /// lifetime (that call may take a while); every later call gets the same answer.
    /// A service older than this method answers `org.freedesktop.DBus.Error.UnknownMethod`.
    fn get_firmware_test(&self) -> zbus::Result<String>;

    /// kebab-case [`crate::model::ThermalMode`]: "quiet" | "balanced" | "performance" | "custom".
    #[zbus(allow_interactive_auth)]
    fn set_thermal_mode(&self, mode: &str) -> zbus::Result<()>;
    /// kebab-case [`crate::model::BatteryMode`]: "normal" | "conservation" | "rapid".
    #[zbus(allow_interactive_auth)]
    fn set_battery_mode(&self, mode: &str) -> zbus::Result<()>;
    #[zbus(allow_interactive_auth)]
    fn set_fn_lock(&self, enabled: bool) -> zbus::Result<()>;
    #[zbus(allow_interactive_auth)]
    fn set_usb_charging(&self, enabled: bool) -> zbus::Result<()>;
    #[zbus(allow_interactive_auth)]
    fn set_keyboard_backlight(&self, level: u32) -> zbus::Result<()>;
    #[zbus(allow_interactive_auth)]
    fn set_win_key_lock(&self, enabled: bool) -> zbus::Result<()>;
    /// Refused (NotSupported) when locking while no other mouse is connected.
    #[zbus(allow_interactive_auth)]
    fn set_touchpad_lock(&self, enabled: bool) -> zbus::Result<()>;

    // Firmware features and GPU modes. SetThermalMode("custom") is accepted
    // once the kernel module offers the Custom initialisation; it needs the full-power adapter.

    /// Panel overdrive. The daemon remembers an explicit choice and re-applies it after resume.
    #[zbus(allow_interactive_auth)]
    fn set_panel_overdrive(&self, enabled: bool) -> zbus::Result<()>;
    /// Both fans at full speed. Switching off is refused while the temperature watchdog holds it.
    #[zbus(allow_interactive_auth)]
    fn set_fan_full_speed(&self, enabled: bool) -> zbus::Result<()>;
    /// The fan curve: `mode` 1..=3 and exactly 10 `levels` (non-decreasing, each between the
    /// capability's minimum for its point and its max_level). Written at once while Custom is
    /// active, otherwise stored and written when Custom is entered.
    #[zbus(allow_interactive_auth)]
    fn set_fan_curve(&self, mode: u8, levels: &[u8]) -> zbus::Result<()>;
    /// One custom limit: kebab-case [`crate::model::CustomLimit`] ("cpu-long-term", …) and its
    /// value within the capability's range and step. Written at once while Custom is active,
    /// otherwise stored for the next time Custom is entered.
    #[zbus(allow_interactive_auth)]
    fn set_custom_limit(&self, limit: &str, value: u32) -> zbus::Result<()>;
    /// kebab-case [`crate::model::GpuMode`]: "hybrid" | "igpu-only" | "auto" | "dgpu". "auto" is
    /// Hybrid-Auto only in a service with [`crate::model::Capabilities::gpu_auto_lock`]; never
    /// send it to another one. A change between "hybrid" and "auto" applies at once in a boot that
    /// runs either (the lock service is started or stopped; Io if it cannot be started, and the
    /// mode is then "hybrid"). Every other change is pending until the next boot (the MUX, or iGPU
    /// only applied by the start-up helper), from any mode to any other; asking for the running
    /// boot's mode cancels a pending change. Without the kernel module no mode is offered, but
    /// "hybrid" is still taken to leave "auto". The daemon never reboots.
    #[zbus(allow_interactive_auth)]
    fn set_gpu_mode(&self, mode: &str) -> zbus::Result<()>;
    /// GPU clock offsets in MHz within the capability's ranges; `enabled` false resets them to 0.
    #[zbus(allow_interactive_auth)]
    fn set_gpu_overclock(&self, enabled: bool, core_mhz: u32, memory_mhz: u32) -> zbus::Result<()>;
    /// The thermal mode to switch to when the charger is connected (`plugged_in`) or removed
    /// (`on_battery`, never "custom"): kebab-case [`crate::model::ThermalMode`]. Call it only on a
    /// service with [`crate::model::Capabilities::power_source_modes`]. Turning it on applies the
    /// mode for the current power source before the reply; if that fails (Io) it stays off. Other
    /// modes given while it is on are only stored, for the next change of power source.
    #[zbus(allow_interactive_auth)]
    fn set_power_source_modes(
        &self,
        enabled: bool,
        plugged_in: &str,
        on_battery: &str,
    ) -> zbus::Result<()>;

    /// Emitted after any change (own setter, Fn+Q, charger plug, other tools). Payload: JSON State.
    #[zbus(signal)]
    fn state_changed(&self, state_json: String) -> zbus::Result<()>;

    #[zbus(property)]
    fn version(&self) -> zbus::Result<String>;
}
