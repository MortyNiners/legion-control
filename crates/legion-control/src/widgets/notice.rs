//! Notices that float above the bottom of the page instead of pushing it around: the
//! "Waiting for authorization…" card while a setter waits for polkit, and toasts about the
//! outcome of an action, with the error behind "Details". After a risky change a toast offers
//! "Undo" for 10 seconds (`data::undo`); a later change of the same kind updates that toast, which
//! a screen reader announces again, and starts its time again instead of adding another; one left
//! with nothing to set back goes. As libadwaita's toasts do, a toast stays while it has the pointer
//! or the keyboard focus, and its time starts again when they leave (the offer to undo with it).
//! Ctrl+Z is "Undo" of the newest one (`window`).

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};

use adw::prelude::*;
use gtk::glib;

use super::{
    common::{Type, button, hbox, vbox, wrapping},
    icon::Icon,
    spinner::Spinner,
};
use crate::{
    data::{AuthNotice, Controller, Toast, ToastTone, UiModel, undo::UNDO_TIME},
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
        let (c, offers) = (ctrl.clone(), Offers::default());
        let shown = offers.clone();
        ctrl.set_toast_sink(move |toast| {
            if let Some(toasts) = weak.upgrade() {
                show_toast(&toasts, &toast, &c, &shown);
            }
        });
        // An offer with nothing left to set back: its toast goes.
        ctrl.set_withdraw_sink(move |id| {
            let revealer = offers.borrow_mut().remove(&id);
            if let Some(revealer) = revealer.and_then(|o| o.revealer.upgrade()) {
                revealer.set_reveal_child(false);
            }
        });
        Self { root }
    }
}

/// The toasts that offer "Undo", by the offer's ID.
type Offers = Rc<RefCell<HashMap<u64, UndoToast>>>;

/// What updates a toast with "Undo" in place.
struct UndoToast {
    revealer: glib::WeakRef<gtk::Revealer>,
    row: glib::WeakRef<gtk::Box>,
    title: glib::WeakRef<gtk::Label>,
    life: Rc<Life>,
}

/// When a toast goes: after its time, but not while it has the pointer or the keyboard focus.
#[derive(Default)]
struct Life {
    /// Counts its timers: only the newest one dismisses it.
    generation: Cell<u32>,
    pointer: Cell<bool>,
    focus: Cell<bool>,
}

impl Life {
    fn held(&self) -> bool {
        self.pointer.get() || self.focus.get()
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

fn show_toast(toasts: &gtk::Box, toast: &Toast, ctrl: &Controller, offers: &Offers) {
    offers
        .borrow_mut()
        .retain(|_, o| o.revealer.upgrade().is_some());
    if let Some(id) = toast.undo {
        let shown = offers.borrow().get(&id).and_then(|o| {
            let (revealer, row) = (o.revealer.upgrade()?, o.row.upgrade()?);
            Some((revealer, row, o.title.upgrade()?, o.life.clone()))
        });
        // The same offer changed: the same toast, with the new title (announced, since it is not a
        // new one) and its time from now.
        if let Some((revealer, row, title, life)) = shown
            && revealer.reveals_child()
        {
            title.set_text(&toast.title);
            title.set_tooltip_text(Some(&toast.title));
            row.announce(&toast.title, gtk::AccessibleAnnouncementPriority::Medium);
            dismiss_after(&revealer, &life, UNDO_TIME);
            return;
        }
    }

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

    let life = Rc::new(Life::default());
    if let Some(id) = toast.undo {
        let undo = button(strings::UNDO(), &["btn-q", "btn-s"]);
        let (c, dismiss) = (ctrl.clone(), dismiss.clone());
        undo.connect_clicked(move |_| {
            c.undo(id);
            dismiss();
        });
        row.append(&undo);
        offers.borrow_mut().insert(
            id,
            UndoToast {
                revealer: revealer.downgrade(),
                row: row.downgrade(),
                title: title.downgrade(),
                life: life.clone(),
            },
        );
    }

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
    let lifetime = match toast.undo {
        Some(_) => UNDO_TIME,
        None => TOAST_TIMEOUT,
    };
    hold_while_used(&row, &revealer, &life, lifetime, ctrl, toast.undo);
    dismiss_after(&revealer, &life, lifetime);
}

/// The toast stays while the pointer is on it or the keyboard focus in it, so that its buttons can
/// be reached; when both left, or it is no longer shown, its time starts again. An offer to undo
/// lasts as long ([`Controller::hold_undo`]).
fn hold_while_used(
    row: &gtk::Box,
    revealer: &gtk::Revealer,
    life: &Rc<Life>,
    lifetime: Duration,
    ctrl: &Controller,
    undo: Option<u64>,
) {
    // `pointer` or `focus` changed to `inside`.
    let changed = {
        let (life, weak, ctrl) = (life.clone(), revealer.downgrade(), ctrl.clone());
        move |cell: fn(&Life) -> &Cell<bool>, inside: bool| {
            let was = life.held();
            cell(&life).set(inside);
            if was == life.held() {
                return;
            }
            if let Some(id) = undo {
                ctrl.hold_undo(id, life.held());
            }
            if let Some(revealer) = weak.upgrade().filter(|_| !life.held()) {
                dismiss_after(&revealer, &life, lifetime);
            }
        }
    };
    let motion = gtk::EventControllerMotion::new();
    let enter = changed.clone();
    motion.connect_enter(move |_, _, _| enter(|l| &l.pointer, true));
    let leave = changed.clone();
    motion.connect_leave(move |_| leave(|l| &l.pointer, false));
    row.add_controller(motion);
    let focus = gtk::EventControllerFocus::new();
    let enter = changed.clone();
    focus.connect_enter(move |_| enter(|l| &l.focus, true));
    let leave = changed.clone();
    focus.connect_leave(move |_| leave(|l| &l.focus, false));
    row.add_controller(focus);
    // Taken off the screen (the window hidden, a fourth toast) without a leave: let go.
    revealer.connect_unmap(move |_| {
        changed(|l| &l.pointer, false);
        changed(|l| &l.focus, false);
    });
}

/// Slides the toast out after `lifetime`, unless a later call started its time again or it is held
/// (then letting go starts it again).
fn dismiss_after(revealer: &gtk::Revealer, life: &Rc<Life>, lifetime: Duration) {
    let generation = life.generation.get().wrapping_add(1);
    life.generation.set(generation);
    let (weak, life) = (revealer.downgrade(), life.clone());
    glib::timeout_add_local_once(lifetime, move || {
        let current = life.generation.get() == generation && !life.held();
        if let Some(r) = weak.upgrade().filter(|_| current) {
            r.set_reveal_child(false);
        }
    });
}
