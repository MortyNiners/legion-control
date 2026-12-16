//! Sample values of the Keyboard page in `--demo`. The shared demo model
//! (`data/demo.rs`) leaves the keyboard settings empty, so the page fills them in here instead of
//! changing the model the dashboard renders. Once the user clicks, the controller's demo setters
//! store the new value in the model and it takes precedence over these defaults.

use legion_control_core::profile::{HardwareProfile, PROFILE_82RG};

use super::usb::Found;

/// The demo laptop is the reference machine (Legion 5 Pro 16ARH7H).
pub const PROFILE: &HardwareProfile = &PROFILE_82RG;

/// Its USB devices: the keyboard's own controller, no RGB one.
pub const USB: Found = Found::KeyboardOnly;

/// Fn Lock switch of the demo: on.
pub const FN_LOCK: bool = true;

/// The demo selects "Level 2", the top step of the 82RG backlight (Off / Low / High).
pub fn backlight_level(max: u32) -> u32 {
    max
}
