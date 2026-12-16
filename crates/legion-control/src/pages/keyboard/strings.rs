//! The texts of the Keyboard & lighting page. Shared words (backlight level names, "read-only"
//! tooltips, unavailable reasons) come from `crate::strings` so the page and the dashboard say the
//! same thing.
//!
//! Translators: Keyboard & lighting page

use super::usb::{Controller, Layout, Tools};
use crate::i18n::{texts, tr};

// The subtitle names no RGB profiles: this version has no RGB editor.
texts! {
    /// Under the page's title, when the light of the keys has no colours.
    pub const SUBTITLE_NO_RGB: &str = "Key behaviour and the keyboard backlight";
}

// ---- Keyboard ----
texts! {
    /// Heading.
    pub const KEYBOARD: &str = "Keyboard";
    pub const FN_LOCK_SUB: &str =
        "F1–F12 act as function keys. Off: they control media, volume and brightness.";

    pub const TOUCHPAD_LOCK: &str = "Touchpad lock";
    pub const TOUCHPAD_LOCK_SUB: &str =
        "Turns off the built-in touchpad. Needs another mouse connected.";

    /// The light of the keys.
    pub const BACKLIGHT: &str = "Keyboard backlight";
    /// Fn+Space: keys.
    pub const BACKLIGHT_SUB: &str = "Fn+Space also switches the level";

    /// The key with the Windows logo, which Linux calls Super.
    pub const WIN_KEY_LOCK: &str = "Block the Super key";
    /// “Activities” is the overview of the GNOME desktop: use its name in your language.
    pub const WIN_KEY_LOCK_SUB: &str =
        "Turns off the Windows key so the Activities overview can’t open by accident";
}

// ---- RGB lighting ----
// Not on models without RGB, such as the 82RG.
texts! {
    /// Heading: coloured light of the keys.
    pub const RGB_LIGHTING: &str = "RGB lighting";
    /// Right of that heading.
    // In place of a keyboard type such as "4-zone RGB keyboard".
    pub const RGB_NOT_SUPPORTED_YET: &str = "Not supported yet";

    // The profile says the laptop has RGB lighting, but this version has no RGB support.
    pub const RGB_LATER_TITLE: &str = "RGB lighting comes in a later version";
    pub const RGB_LATER_BODY: &str = "This version controls the keyboard backlight and the key \
         settings above. Profiles, effects and colours for RGB keyboards are not supported yet.";

    // No hardware profile for this machine type: the app does not know what lighting it has.
    pub const RGB_UNKNOWN_TITLE: &str = "RGB lighting isn’t supported on this laptop yet";
    pub const RGB_UNKNOWN_BODY: &str = "This laptop model was not tested with the app yet, so only \
         the backlight and key settings the kernel reports are shown above.";
}

/// Right of the heading “RGB lighting”, where the keyboard's lighting controller was found by its USB
/// ids: the kind of keyboard. At most about 24 letters.
pub fn layout(layout: Layout) -> &'static str {
    match layout {
        // Translators: Four parts of the keyboard light up, each in one colour.
        Layout::FourZone => tr!("4-zone RGB keyboard"),
        // Translators: Every key lights up in a colour of its own.
        Layout::PerKey => tr!("Per-key RGB keyboard"),
    }
}

/// Under “RGB lighting comes in a later version”, where the keyboard's lighting controller was found
/// by its USB ids: other free apps that set its colours. {id} is the controller's USB vendor and
/// product number, such as 048d:c975. OpenRGB and L5P-Keyboard-RGB are names of apps: they stay.
// Which project lists which id: `usb`. A neutral hint, no recommendation.
pub fn rgb_found(controller: &Controller) -> String {
    let id = controller.usb_id();
    match controller.tools {
        Tools::Both => tr!(
            "OpenRGB and L5P-Keyboard-RGB list this controller (USB ID {id}) and can set its \
             colours.",
            id
        ),
        Tools::OpenRgb => tr!(
            "OpenRGB lists this controller (USB ID {id}) and can set its colours.",
            id
        ),
        Tools::L5pKeyboardRgb => tr!(
            "L5P-Keyboard-RGB lists this controller (USB ID {id}) and can set its colours.",
            id
        ),
        Tools::Neither => tr!(
            "Apps such as OpenRGB support many Lenovo keyboards: look for this controller (USB ID \
             {id}) in their lists.",
            id
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::keyboard::usb;

    #[test]
    fn the_hint_names_the_projects_that_list_the_controller() {
        let found = |product| rgb_found(&usb::known(product).unwrap());
        assert_eq!(
            found(0xc975),
            "OpenRGB and L5P-Keyboard-RGB list this controller (USB ID 048d:c975) and can set its \
             colours."
        );
        assert_eq!(
            found(0xc995),
            "L5P-Keyboard-RGB lists this controller (USB ID 048d:c995) and can set its colours."
        );
        assert_eq!(
            found(0xc956),
            "OpenRGB lists this controller (USB ID 048d:c956) and can set its colours."
        );
        assert!(found(0xc197).contains("(USB ID 048d:c197)"));
        assert_eq!(layout(Layout::FourZone), "4-zone RGB keyboard");
    }
}
