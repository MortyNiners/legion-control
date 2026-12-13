//! The texts of the Keyboard & lighting page. Shared words (backlight level names, "read-only"
//! tooltips, unavailable reasons) come from `crate::strings` so the page and the dashboard say the
//! same thing.
//!
//! Translators: Keyboard & lighting page

use crate::i18n::texts;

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
