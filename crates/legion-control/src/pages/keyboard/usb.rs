//! The keyboard's RGB controller, found by its USB ids: `idVendor` and `idProduct` of the devices in
//! `/sys/bus/usb/devices`, which the USB core keeps and every user may read. No device is opened and
//! nothing is written to one; the app does not set these colours. Where a known controller is found,
//! the page names the projects that list it, so the colours can be set with one of them for now.
//!
//! The ids are facts from those projects, both free software that sets these controllers' colours:
//!
//! * L5P-Keyboard-RGB (GPL-3.0) lists the 4-zone controllers ITE `048d:c955`, `c963`, `c965`,
//!   `c973`, `c975`, `c983`, `c984`, `c985`, `c993`, `c994` and `c995` (HID usage page `0xFF89`, usage
//!   `0xCC`).
//! * OpenRGB (GPL-2.0-or-later) lists the same 4-zone controllers without `c983`, `c993`, `c994` and
//!   `c995` (it names `c984` after an IdeaPad of 2023), and the per-key ones (usage page `0xFF89`,
//!   usage `0x07`): the older `c935`, `c956`, `c957`, `c968` and `c967`, and those of the later
//!   generations, `c977`, `c978`, `c987`, `c988`, `c997`, `c998`, `c197` and `c195`. It writes to
//!   the last two with a packet header of their own; here only the product id counts.
//! * `048d:c102` and `c106` are the keyboard itself, not a lighting controller: the 82RG's only ITE
//!   device is `c102` (bus position 1-4), next to a white backlight (`platform::kbd_backlight`, levels
//!   0 to 2). Such a keyboard counts as white only together with that LED, never by the id alone.
//!
//! The sources do not agree on which laptop has which id (OpenRGB names `c984` after an IdeaPad,
//! others after a Legion), so only the kind of controller is named, never a model.

use std::fs;

use legion_control_core::read::{Sysfs, read_trimmed};

/// Where the USB core lists its devices.
const USB_DEVICES: &str = "/sys/bus/usb/devices";
/// ITE Tech., the maker of these controllers.
const ITE: u16 = 0x048d;

/// 4-zone controllers that both projects list.
const FOUR_ZONE: [u16; 7] = [0xc955, 0xc963, 0xc965, 0xc973, 0xc975, 0xc984, 0xc985];
/// 4-zone controllers that only L5P-Keyboard-RGB lists.
const FOUR_ZONE_L5P: [u16; 4] = [0xc983, 0xc993, 0xc994, 0xc995];
/// Per-key controllers, all of them listed by OpenRGB: the older ones, then the later generations.
const PER_KEY_OPENRGB: [u16; 13] = [
    0xc935, 0xc956, 0xc957, 0xc968, 0xc967, // older
    0xc977, 0xc978, 0xc987, 0xc988, 0xc997, 0xc998, 0xc197, 0xc195, // later
];
/// The keyboard's own controller: no colours.
const KEYBOARD: [u16; 2] = [0xc102, 0xc106];

/// How the keys light up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Four zones across the keyboard, one colour each.
    FourZone,
    /// A colour for each key.
    PerKey,
}

/// Which of the two projects lists the controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tools {
    Both,
    OpenRgb,
    L5pKeyboardRgb,
    /// Neither of them. Every known controller is in a list now; kept, with its hint, for one that a
    /// later version knows before either project lists it.
    #[expect(
        dead_code,
        reason = "OpenRGB lists every known per-key controller, so no id maps here for now"
    )]
    Neither,
}

/// A known RGB controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controller {
    /// The USB product id; the vendor is ITE.
    pub product: u16,
    pub layout: Layout,
    pub tools: Tools,
}

impl Controller {
    /// "048d:c975", as `lsusb` writes it.
    pub fn usb_id(&self) -> String {
        format!("{ITE:04x}:{:04x}", self.product)
    }
}

/// What the USB devices tell about the keyboard's light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// A known RGB controller.
    Rgb(Controller),
    /// Only the keyboard's own controller (`c102` or `c106`), which has no colours.
    KeyboardOnly,
    /// Neither: no ITE device, or one this app does not know.
    Nothing,
}

/// The controller of an ITE product id, if it is a known RGB one.
pub fn known(product: u16) -> Option<Controller> {
    let (layout, tools) = if FOUR_ZONE.contains(&product) {
        (Layout::FourZone, Tools::Both)
    } else if FOUR_ZONE_L5P.contains(&product) {
        (Layout::FourZone, Tools::L5pKeyboardRgb)
    } else if PER_KEY_OPENRGB.contains(&product) {
        (Layout::PerKey, Tools::OpenRgb)
    } else {
        return None;
    };
    Some(Controller {
        product,
        layout,
        tools,
    })
}

/// Looks at the USB devices of `sysfs` (blocking: call it on a worker thread). Reads `idVendor` and
/// `idProduct` only; the first known RGB controller by bus position wins.
pub fn scan(sysfs: &Sysfs) -> Found {
    let mut devices: Vec<_> = fs::read_dir(sysfs.path(USB_DEVICES))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    devices.sort();
    let hex = |text: String| u16::from_str_radix(&text, 16).ok();
    let products: Vec<u16> = devices
        .iter()
        .filter(|dir| read_trimmed(&dir.join("idVendor")).and_then(hex) == Some(ITE))
        .filter_map(|dir| read_trimmed(&dir.join("idProduct")).and_then(hex))
        .collect();
    if let Some(controller) = products.iter().find_map(|&p| known(p)) {
        Found::Rgb(controller)
    } else if products.iter().any(|p| KEYBOARD.contains(p)) {
        Found::KeyboardOnly
    } else {
        Found::Nothing
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::fake::FakeLaptop;

    use super::*;

    #[test]
    fn the_lists_are_taken_over_exactly() {
        let all: Vec<u16> = [&FOUR_ZONE[..], &FOUR_ZONE_L5P, &PER_KEY_OPENRGB]
            .concat()
            .into_iter()
            .chain(KEYBOARD)
            .collect();
        let mut unique = all.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), all.len(), "an id in two lists");
        // L5P-Keyboard-RGB's list, whole.
        let l5p = [
            0xc955, 0xc963, 0xc965, 0xc973, 0xc975, 0xc983, 0xc984, 0xc985, 0xc993, 0xc994, 0xc995,
        ];
        for product in l5p {
            let c = known(product).unwrap();
            assert_eq!(c.layout, Layout::FourZone);
            assert!(matches!(c.tools, Tools::Both | Tools::L5pKeyboardRgb));
        }
        // OpenRGB's 4-zone ones are that list without four.
        let openrgb: Vec<u16> = l5p
            .into_iter()
            .filter(|p| ![0xc983, 0xc993, 0xc994, 0xc995].contains(p))
            .collect();
        assert_eq!(openrgb, FOUR_ZONE);
        // OpenRGB's per-key list, whole: the older ones and the later generations.
        let per_key = [
            0xc935, 0xc956, 0xc957, 0xc968, 0xc967, 0xc977, 0xc978, 0xc987, 0xc988, 0xc997, 0xc998,
            0xc197, 0xc195,
        ];
        for product in per_key {
            let c = known(product).unwrap();
            assert_eq!(c.layout, Layout::PerKey, "{product:04x}");
            assert_eq!(c.tools, Tools::OpenRgb, "{product:04x}");
        }
        assert_eq!(per_key, PER_KEY_OPENRGB);
        for product in KEYBOARD.into_iter().chain([0x1234, 0xc0de]) {
            assert_eq!(known(product), None, "{product:04x}");
        }
        assert_eq!(known(0xc975).unwrap().usb_id(), "048d:c975");
    }

    #[test]
    fn the_82rg_has_the_keyboard_alone() {
        let laptop = FakeLaptop::new("82rg");
        assert_eq!(scan(laptop.sysfs()), Found::KeyboardOnly);
        // Another ITE device that is not known changes nothing.
        laptop.put("/sys/bus/usb/devices/1-3/idVendor", "048d");
        laptop.put("/sys/bus/usb/devices/1-3/idProduct", "c0de");
        assert_eq!(scan(laptop.sysfs()), Found::KeyboardOnly);
        // A product id of another maker is not ITE's.
        laptop.put("/sys/bus/usb/devices/3-2/idVendor", "1d6b");
        laptop.put("/sys/bus/usb/devices/3-2/idProduct", "c975");
        assert_eq!(scan(laptop.sysfs()), Found::KeyboardOnly);
    }

    #[test]
    fn an_rgb_controller_is_found_by_its_ids() {
        let laptop = FakeLaptop::new("83f5");
        assert_eq!(scan(laptop.sysfs()), Found::Nothing, "no USB devices");
        laptop.put("/sys/bus/usb/devices/1-4/idVendor", "048d");
        laptop.put("/sys/bus/usb/devices/1-4/idProduct", "c106");
        assert_eq!(scan(laptop.sysfs()), Found::KeyboardOnly);
        // Upper case, as a tool might write it: the same id.
        laptop.put("/sys/bus/usb/devices/1-3/idVendor", "048D");
        laptop.put("/sys/bus/usb/devices/1-3/idProduct", "C993");
        assert_eq!(
            scan(laptop.sysfs()),
            Found::Rgb(Controller {
                product: 0xc993,
                layout: Layout::FourZone,
                tools: Tools::L5pKeyboardRgb,
            })
        );
        // Two of them: the first by bus position.
        laptop.put("/sys/bus/usb/devices/1-2/idVendor", "048d");
        laptop.put("/sys/bus/usb/devices/1-2/idProduct", "c977");
        assert_eq!(
            scan(laptop.sysfs()),
            Found::Rgb(Controller {
                product: 0xc977,
                layout: Layout::PerKey,
                tools: Tools::OpenRgb,
            })
        );
        // Interfaces and hubs have no ids of their own; unreadable files count for nothing.
        laptop.put("/sys/bus/usb/devices/1-2:1.0/bInterfaceClass", "03");
        laptop.unreadable("/sys/bus/usb/devices/1-2/idProduct");
        assert_eq!(scan(laptop.sysfs()), Found::Rgb(known(0xc993).unwrap()));
    }
}
