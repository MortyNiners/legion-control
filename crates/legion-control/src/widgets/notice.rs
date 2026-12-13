//! Notices that float above the bottom of the page instead of pushing it around: the
//! "Waiting for authorization…" card while a setter waits for polkit, and toasts about the
//! outcome of an action, with the error behind "Details".

use std::time::Duration;

use adw::prelude::*;
use gtk::glib;

use super::{
    common::{Type, button, hbox, vbox, wrapping},
    icon::Icon,
    spinner::Spinner,
};
use crate::{
    data::{AuthNotice, Controller, Toast, ToastTone, UiModel},
    strings,
    style::tokens,
};

const TOAST_MAX_WIDTH: i32 = 380;
const CARD_MAX_WIDTH: i32 = 480;
const MAX_TOASTS: usize = 3;
const TOAST_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Notices {
    /// Bottom-centre column for a `gtk::Overlay`.
    pub root: gtk::Box,
}

impl Notices {
    /// Shows the controller's auth state and takes over its toast sink.
    pub fn new(ctrl: &Controller) -> Self {
        let root = vbox(10);
        root.set_halign(gtk::Align::Center);
        root.set_valign(gtk::Align::End);
        root.set_margin_bottom(tokens::SPACE_6);
        root.set_margin_start(tokens::SPACE_4);
        root.set_margin_end(tokens::SPACE_4);

        let auth = AuthCard::new(ctrl);
        root.append(&auth.clamp);
        let toasts = vbox(10);
        root.append(&toasts);

        ctrl.subscribe(move |m| auth.update(m));
        let weak = toasts.downgrade();
        ctrl.set_toast_sink(move |toast| {
            if let Some(toasts) = weak.upgrade() {
                show_toast(&toasts, &toast);
            }
        });
        Self { root }
    }
}

/// Clamps `child` to `max` px wide, centred.
fn clamped(child: &impl IsA<gtk::Widget>, max: i32) -> adw::Clamp {
    adw::Clamp::builder()
        .maximum_size(max)
        .tightening_threshold(max)
        .halign(gtk::Align::Center)
        .child(child)
        .build()
}

struct AuthCard {
    clamp: adw::Clamp,
    title: gtk::Label,
    body: gtk::Label,
}

impl AuthCard {
    fn new(ctrl: &Controller) -> Self {
        let card = hbox(tokens::SPACE_3);
        card.add_css_class("notice");
        card.add_css_class("shadow-pop");
        card.set_accessible_role(gtk::AccessibleRole::Status);
        let spinner = Spinner::new(20);
        spinner.add_css_class("muted");
        card.append(&spinner);
        let text = vbox(0);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        let title = wrapping(strings::WAITING_AUTH_TITLE(), Type::Label);
        text.append(&title);
        let body = wrapping(strings::WAITING_AUTH_BODY(), Type::Caption);
        text.append(&body);
        card.append(&text);
        // Stops waiting here; a system password dialog is answered or dismissed in the dialog.
        let cancel = button(strings::CANCEL(), &["btn-q"]);
        let c = ctrl.clone();
        cancel.connect_clicked(move |_| c.cancel_pending());
        card.append(&cancel);

        let clamp = clamped(&card, CARD_MAX_WIDTH);
        clamp.set_visible(false);
        Self { clamp, title, body }
    }

    fn update(&self, m: &UiModel) {
        self.clamp.set_visible(m.auth.is_some());
        let (title, body) = match m.auth {
            Some(AuthNotice::Slow) => (
                strings::WAITING_SERVICE_TITLE(),
                strings::WAITING_SERVICE_BODY(),
            ),
            _ => (strings::WAITING_AUTH_TITLE(), strings::WAITING_AUTH_BODY()),
        };
        self.title.set_text(title);
        self.body.set_text(body);
    }
}

fn show_toast(toasts: &gtk::Box, toast: &Toast) {
    // Oldest first; keep the column short.
    let mut count = 0;
    let mut child = toasts.first_child();
    while let Some(c) = child {
        count += 1;
        child = c.next_sibling();
    }
    if count >= MAX_TOASTS
        && let Some(oldest) = toasts.first_child()
    {
        toasts.remove(&oldest);
    }

    let row = hbox(tokens::SPACE_3);
    row.add_css_class("lc-toast");
    row.add_css_class("shadow-pop");
    let (role, tone, icon) = match toast.tone {
        ToastTone::Positive => (gtk::AccessibleRole::Status, "pos", "check"),
        ToastTone::Negative => (gtk::AccessibleRole::Alert, "neg", "x"),
    };
    row.set_accessible_role(role);
    let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    badge.add_css_class("toast-badge");
    badge.add_css_class(tone);
    badge.set_valign(gtk::Align::Center);
    let icon = Icon::new(icon, 16);
    icon.set_hexpand(true);
    badge.append(&icon);
    row.append(&badge);
    let title = wrapping(&toast.title, Type::Label);
    title.set_hexpand(true);
    title.set_lines(3);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.set_tooltip_text(Some(&toast.title));
    row.append(&title);

    let revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideUp)
        .child(&clamped(&row, TOAST_MAX_WIDTH))
        .build();
    let dismiss = {
        let weak = revealer.downgrade();
        move || {
            if let Some(r) = weak.upgrade() {
                r.set_reveal_child(false);
            }
        }
    };
    revealer.connect_child_revealed_notify(|r| {
        if !r.is_child_revealed()
            && let Some(parent) = r.parent().and_downcast::<gtk::Box>()
        {
            parent.remove(r);
        }
    });

    if let Some(detail) = toast.detail.clone() {
        let details = button(strings::TOAST_DETAILS(), &["btn-q", "btn-s"]);
        let heading = toast.title.clone();
        let dismiss = dismiss.clone();
        details.connect_clicked(move |b| {
            let dialog = adw::AlertDialog::new(Some(&heading), Some(&detail));
            dialog.add_response("close", strings::TOAST_CLOSE());
            dialog.present(Some(b));
            dismiss();
        });
        row.append(&details);
    }

    toasts.append(&revealer);
    revealer.set_reveal_child(true);
    glib::timeout_add_local_once(TOAST_TIMEOUT, dismiss);
}
