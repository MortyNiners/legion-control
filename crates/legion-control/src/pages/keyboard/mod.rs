//! Keyboard & lighting, adapted to the hardware profile (`legion_control_core::profile`). On
//! 82RG (white backlight only):
//!
//! * Keyboard panel: Fn Lock, the white backlight (Off / Level 1 / Level 2) and the firmware
//!   touchpad and Super-key locks, all through the daemon's setters. The daemon refuses to lock
//!   the touchpad while no other mouse is connected, and unlocks both when it starts.
//! * The RGB lighting section (profiles, preview, effects, colour, lid/rear lights, per-key) is
//!   hidden on the 82RG, which has no RGB controller, and the System page's
//!   compatibility list says so. Where the USB devices have a known RGB controller ([`usb`],
//!   `idVendor` and `idProduct` only, nothing opened), its place says what kind it is and which
//!   projects list it (OpenRGB, L5P-Keyboard-RGB), as a neutral hint; the keyboard's own controller
//!   with a white backlight hides it, as on the 82RG. Otherwise models whose profile has RGB get a
//!   "comes in a later version" panel in its place; models without a profile get a "not supported
//!   yet" one.
//! * While the system service is not running, the error banner with
//!   "Start service" sits above the header, as on the Dashboard.
//!
//! Live values come from the shared [`UiModel`]; the profile is chosen from the DMI machine type
//! and the USB devices are looked at, once, on the GIO blocking pool so the main loop never touches
//! sysfs. `--demo` uses the reference machine's profile and USB devices and the demo's values (see
//! [`demo`]).

mod demo;
mod rows;
mod strings;
mod usb;
mod view;

use std::{cell::Cell, rc::Rc};

use gtk::{gio, glib, prelude::*};
use legion_control_core::read::Sysfs;

use crate::widgets::service_banner::ServiceBanner;

use self::{
    rows::{LevelRow, SwitchRow},
    usb::Found,
    view::{KeyboardView, Profile, Rgb, Switch},
};
use super::{Navigate, PageId, page_box, scroller};
use crate::{
    data::{Command, Controller, UiModel},
    strings as app,
    style::tokens,
    widgets::{
        common::{Type, card, hbox, label, vbox, wrapping},
        flex::{CrossAlign, FlexWrap, Justify},
        icon::Icon,
    },
};

pub fn build(ctrl: &Controller, _navigate: Navigate) -> (gtk::ScrolledWindow, gtk::Box) {
    let page = page_box();
    page.add_css_class("kb-page");

    let banner = ServiceBanner::new(ctrl);
    page.append(&banner.root);

    let (header, subtitle) = header();
    page.append(&header);

    let keyboard = KeyboardPanel::new(ctrl);
    page.append(&keyboard.root);
    let rgb = RgbPanel::new();
    page.append(&rgb.root);

    let demo = ctrl.with_model(|m| m.demo);
    let view = Rc::new(Page {
        banner,
        subtitle,
        keyboard,
        rgb,
        profile: Cell::new(if demo {
            Profile::Known(demo::PROFILE)
        } else {
            Profile::Loading
        }),
        usb: Cell::new(demo.then_some(demo::USB)),
    });
    if !demo {
        load_profile(ctrl, &view);
    }
    let v = view.clone();
    ctrl.subscribe(move |m| v.update(m));

    (scroller(&page), page)
}

/// Page title block (`.display` over a caption, gap 4, like `pages::title_block`). Built here so
/// the page owns its caption, which changes with the hardware profile.
fn header() -> (gtk::Box, gtk::Label) {
    let b = vbox(4);
    let title = wrapping(PageId::Keyboard.title(), Type::Display);
    title.set_accessible_role(gtk::AccessibleRole::Heading);
    b.append(&title);
    let subtitle = wrapping(PageId::Keyboard.subtitle(), Type::Caption);
    b.append(&subtitle);
    (b, subtitle)
}

/// Reads the DMI machine type and the USB devices' ids on the GIO blocking pool and picks the
/// hardware profile. The view is repainted through the controller, so the screenshot mode's frozen
/// view stays untouched.
fn load_profile(ctrl: &Controller, page: &Rc<Page>) {
    let weak = Rc::downgrade(page);
    let ctrl = ctrl.clone();
    glib::spawn_future_local(async move {
        let read = gio::spawn_blocking(|| {
            let sysfs = Sysfs::from_env();
            (sysfs.support().profile, usb::scan(&sysfs))
        })
        .await;
        let Some(page) = weak.upgrade() else {
            return;
        };
        let (profile, usb) = match read {
            Ok((profile, usb)) => (profile, usb),
            Err(_) => (None, Found::Nothing),
        };
        page.profile
            .set(profile.map_or(Profile::Unknown, Profile::Known));
        page.usb.set(Some(usb));
        drop(page);
        ctrl.notify();
    });
}

struct Page {
    banner: ServiceBanner,
    subtitle: gtk::Label,
    keyboard: KeyboardPanel,
    rgb: RgbPanel,
    profile: Cell<Profile>,
    /// What the USB devices tell about the keyboard's light; `None` until read.
    usb: Cell<Option<Found>>,
}

impl Page {
    fn update(&self, m: &UiModel) {
        let v = view::derive(m, self.profile.get(), self.usb.get());
        self.banner.update(m);
        self.subtitle.set_text(v.subtitle);
        self.keyboard.update(&v);
        self.rgb.update(v.rgb);
    }
}

fn panel_title(text: &str) -> gtk::Label {
    let t = wrapping(text, Type::Title);
    t.set_accessible_role(gtk::AccessibleRole::Heading);
    t
}

// ---------------------------------------------------------------------------------------------
// Keyboard panel

struct KeyboardPanel {
    root: gtk::Box,
    fn_lock: SwitchRow,
    backlight: LevelRow,
    win_key: SwitchRow,
    touchpad: SwitchRow,
}

impl KeyboardPanel {
    fn new(ctrl: &Controller) -> Self {
        let root = vbox(0);
        root.add_css_class("panel");
        let title = panel_title(strings::KEYBOARD());
        title.set_margin_bottom(tokens::SPACE_2);
        root.append(&title);

        // Rows in their fixed order. The first visible one has no top border (CSS).
        let list = vbox(0);
        list.add_css_class("kb-list");

        let fn_lock = SwitchRow::new(app::FN_LOCK(), strings::FN_LOCK_SUB());
        let c = ctrl.clone();
        fn_lock
            .toggle
            .connect_user_toggled(move |_, on| c.send(Command::SetFnLock(on)));
        list.append(&fn_lock.root);

        let touchpad = SwitchRow::new(strings::TOUCHPAD_LOCK(), strings::TOUCHPAD_LOCK_SUB());
        let c = ctrl.clone();
        touchpad
            .toggle
            .connect_user_toggled(move |_, on| c.send(Command::SetTouchpadLock(on)));
        touchpad.root.set_visible(false);
        list.append(&touchpad.root);

        let backlight = LevelRow::new(ctrl, strings::BACKLIGHT(), strings::BACKLIGHT_SUB());
        list.append(&backlight.root);

        let win_key = SwitchRow::new(strings::WIN_KEY_LOCK(), strings::WIN_KEY_LOCK_SUB());
        let c = ctrl.clone();
        win_key
            .toggle
            .connect_user_toggled(move |_, on| c.send(Command::SetWinKeyLock(on)));
        win_key.root.set_visible(false);
        list.append(&win_key.root);

        root.append(&list);
        Self {
            root,
            fn_lock,
            backlight,
            win_key,
            touchpad,
        }
    }

    fn update(&self, v: &KeyboardView) {
        show_switch(&self.fn_lock, strings::FN_LOCK_SUB(), Some(&v.fn_lock));
        show_switch(
            &self.touchpad,
            strings::TOUCHPAD_LOCK_SUB(),
            v.touchpad_lock.as_ref(),
        );
        show_switch(
            &self.win_key,
            strings::WIN_KEY_LOCK_SUB(),
            v.win_key_lock.as_ref(),
        );

        let b = &v.backlight;
        self.backlight.text.set(
            &self.backlight.root,
            strings::BACKLIGHT_SUB(),
            b.reason.as_deref(),
        );
        self.backlight.update(b.max, b.level, b.sensitive, b.tip);
    }
}

/// Shows a daemon-backed switch row, or hides it (`None`).
fn show_switch(row: &SwitchRow, sub: &str, s: Option<&Switch>) {
    row.root.set_visible(s.is_some());
    let Some(s) = s else { return };
    row.text.set(&row.root, sub, s.reason.as_deref());
    row.toggle.set_active(s.value.unwrap_or(false));
    row.toggle.set_sensitive(s.sensitive);
    row.toggle.set_tooltip_text(s.tip);
}

// ---------------------------------------------------------------------------------------------
// RGB panel

/// Takes the place of an RGB lighting section on models that may have RGB lighting (a known RGB
/// controller, a profile that says so, or no profile): the panel title with a note on the right
/// (the keyboard's type, such as "4-zone RGB keyboard", where its controller is known), and one card
/// that says why there is nothing to edit and, for a known controller, which projects list it. No
/// RGB editor is built. Hidden on models without RGB, such as the 82RG.
struct RgbPanel {
    root: gtk::Box,
    note: gtk::Label,
    title: gtk::Label,
    body: gtk::Label,
}

impl RgbPanel {
    fn new() -> Self {
        let root = vbox(tokens::SPACE_4);
        root.add_css_class("panel");
        root.set_visible(false);

        let head = FlexWrap::new(tokens::SPACE_3)
            .justify(Justify::SpaceBetween)
            .align(CrossAlign::Center);
        head.push(&panel_title(strings::RGB_LIGHTING()));
        let note = label("", Type::Caption);
        head.push(&note);
        root.append(&head);

        let state = card(0);
        state.add_css_class("kb-state");
        let row = hbox(tokens::SPACE_4);
        let tile = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tile.add_css_class("empty-tile");
        tile.set_valign(gtk::Align::Start);
        let icon = Icon::new("keyboard", 20);
        icon.set_hexpand(true);
        tile.append(&icon);
        row.append(&tile);
        let text = vbox(tokens::SPACE_1);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        let title = wrapping("", Type::Heading);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        text.append(&title);
        let body = wrapping("", Type::Caption);
        text.append(&body);
        row.append(&text);
        state.append(&row);
        root.append(&state);

        Self {
            root,
            note,
            title,
            body,
        }
    }

    fn update(&self, rgb: Rgb) {
        let (note, title, body) = match rgb {
            Rgb::Pending | Rgb::NotOnThisModel => {
                self.root.set_visible(false);
                return;
            }
            Rgb::Found(controller) => (
                strings::layout(controller.layout),
                strings::RGB_LATER_TITLE(),
                strings::rgb_found(&controller),
            ),
            Rgb::Later => (
                strings::RGB_NOT_SUPPORTED_YET(),
                strings::RGB_LATER_TITLE(),
                strings::RGB_LATER_BODY().to_owned(),
            ),
            Rgb::UnknownModel => (
                strings::RGB_NOT_SUPPORTED_YET(),
                strings::RGB_UNKNOWN_TITLE(),
                strings::RGB_UNKNOWN_BODY().to_owned(),
            ),
        };
        self.root.set_visible(true);
        self.note.set_text(note);
        self.title.set_text(title);
        self.body.set_text(&body);
    }
}
