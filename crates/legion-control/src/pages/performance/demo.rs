//! Sample values of the Performance page in `--demo` that the shared demo model does not carry,
//! or carries in a form this laptop can't report. The GPU temperature, the modes, the adapter
//! class, the limits and the curve come from `data::demo`.

use legion_control_core::profile::{HardwareProfile, PROFILE_82RG};

use super::sensors::EcReadings;

/// The demo machine is the reference laptop.
pub const PROFILE: &HardwareProfile = &PROFILE_82RG;

/// "CPU temperature 54 °C"; full speed is off in the demo.
pub const EC: EcReadings = EcReadings {
    cpu_temp_c: Some(54.0),
    full_speed: Some(false),
};
