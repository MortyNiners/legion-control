//! "More options": always-on USB charging (daemon, `ideapad usb_charging`), where BIOS setup has the
//! option to power on with the lid (a hint: the app neither reads nor changes it, so no on/off
//! position is drawn), and the link to Performance & cooling, with whether the system power profile
//! and the thermal mode there are in sync.

use gtk::prelude::*;
use legion_control_core::Feature;

use super::{Navigate, PageId, data::Details, page_link, strings as s};
use crate::{
    data::{Command, Controller, UiModel},
    strings as app,
    style::tokens,
    widgets::{
        common::{Type, hbox, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
        icon::Icon,
        toggle::Toggle,
    },
};

/// Width the title column of the power profile row keeps before its link wraps below the caption
/// (narrow windows).
const TEXT_BASIS: i32 = 220;

/// Title and caption column of a row. The caption can turn into "Unavailable · <reason>" with
/// the circle-x icon.
struct RowText {
    col: gtk::Box,
    title: gtk::Label,
    caption: gtk::Label,
    reason_icon: Icon,
}

impl RowText {
    fn new(title: &str, caption: &str) -> Self {
        let col = vbox(0);
        col.set_hexpand(true);
        let t = wrapping(title, Type::Label);
        col.append(&t);
        let line = hbox(6);
        let reason_icon = Icon::new("circle-x", 14);
        reason_icon.add_css_class("reason-icon");
        reason_icon.set_valign(gtk::Align::Start);
        reason_icon.set_margin_top(1);
        reason_icon.set_visible(false);
        line.append(&reason_icon);
        let c = wrapping(caption, Type::Caption);
        c.set_hexpand(true);
        line.append(&c);
        col.append(&line);
        Self {
            col,
            title: t,
            caption: c,
            reason_icon,
        }
    }

    fn set_reason(&self, row: &impl IsA<gtk::Widget>, caption: &str, reason: Option<&str>) {
        match reason {
            Some(r) => {
                row.add_css_class("unavailable");
                self.caption.set_text(&app::unavailable(r));
            }
            None => {
                row.remove_css_class("unavailable");
                self.caption.set_text(caption);
            }
        }
        self.reason_icon.set_visible(reason.is_some());
    }
}

struct ToggleRow {
    root: gtk::Box,
    text: RowText,
    toggle: Toggle,
}

fn toggle_row(title: &str, caption: &str) -> ToggleRow {
    let root = hbox(tokens::SPACE_4);
    root.add_css_class("bat-row");
    let text = RowText::new(title, caption);
    root.append(&text.col);
    let toggle = Toggle::default();
    toggle.update_relation(&[gtk::accessible::Relation::LabelledBy(&[text
        .title
        .upcast_ref()])]);
    toggle.update_relation(&[gtk::accessible::Relation::DescribedBy(&[text
        .caption
        .upcast_ref()])]);
    root.append(&toggle);
    ToggleRow { root, text, toggle }
}

pub struct OptionsPanel {
    pub root: gtk::Box,
    usb: ToggleRow,
    lid: gtk::Box,
    profile_row: FlexWrap,
    profile_text: RowText,
}

impl OptionsPanel {
    pub fn new(ctrl: &Controller, navigate: Navigate) -> Self {
        let root = vbox(0);
        root.add_css_class("panel");
        let title = wrapping(s::MORE_OPTIONS(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        title.set_margin_bottom(tokens::SPACE_2);
        root.append(&title);

        let usb = toggle_row(s::USB_ALWAYS_ON(), s::USB_ALWAYS_ON_SUB());
        let c = ctrl.clone();
        usb.toggle
            .connect_user_toggled(move |_, on| c.send(Command::SetUsbCharging(on)));
        root.append(&usb.root);

        let lid = RowText::new(s::LID_POWER_ON(), s::LID_POWER_ON_SUB()).col;
        lid.add_css_class("bat-row");
        root.append(&lid);

        // System power profile → Performance & cooling. The link wraps below the caption in
        // narrow windows.
        let row = FlexWrap::new(tokens::SPACE_2).align(CrossAlign::Center);
        row.add_css_class("bat-row");
        let profile_text = RowText::new(s::POWER_PROFILE(), "");
        row.push_flex(&profile_text.col, Some(TEXT_BASIS), 1.0);
        row.push(&page_link(PageId::Performance, navigate));
        root.append(&row);

        Self {
            root,
            usb,
            lid,
            profile_row: row,
            profile_text,
        }
    }

    pub fn update(&self, m: &UiModel, details: Option<&Details>) {
        let editable = m.can_change();
        let feature_reason = m.unavailable(Feature::UsbCharging, None);
        // The shared demo model leaves USB charging out; the Battery page's demo shows it switched
        // on.
        let value = if m.demo {
            Some(m.usb_charging().unwrap_or(true))
        } else {
            m.usb_charging()
        };
        let supported = m.demo || m.caps.usb_charging;
        let shown = supported || feature_reason.is_some();
        let reason = feature_reason.or_else(|| {
            (supported && value.is_none() && m.service_known())
                .then(|| app::VALUE_UNREADABLE().to_owned())
        });
        self.usb.root.set_visible(shown);
        self.usb
            .text
            .set_reason(&self.usb.root, s::USB_ALWAYS_ON_SUB(), reason.as_deref());
        self.usb.toggle.set_active(value.unwrap_or(false));
        self.usb
            .toggle
            .set_sensitive(editable && supported && reason.is_none());
        self.usb
            .toggle
            .set_tooltip_text((!editable).then_some(app::SETTINGS_READ_ONLY()));

        // The BIOS option is documented only for machines with a hardware profile.
        let known = m.demo || details.is_some_and(|d| d.known_model);
        self.lid.set_visible(known);

        let sync = app::profile_sync(m.profile_sync, m.device.desktop_performance_is_extreme);
        self.profile_text
            .set_reason(&self.profile_row, sync.unwrap_or_default(), sync.err());

        // Rows are separated by a top border, except the first visible one. Decided from the flags
        // above, not by asking the widgets: before the window is shown, every row reads as invisible.
        let mut first = true;
        for (row, visible) in [
            (self.usb.root.upcast_ref::<gtk::Widget>(), shown),
            (self.lid.upcast_ref(), known),
            (self.profile_row.upcast_ref(), true),
        ] {
            if !visible {
                continue;
            }
            if std::mem::take(&mut first) {
                row.add_css_class("first");
            } else {
                row.remove_css_class("first");
            }
        }
    }
}
