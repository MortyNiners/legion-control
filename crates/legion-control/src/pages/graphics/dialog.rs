//! The GPU mode dialog: "The change applies after a restart", the Now →
//! After restart card and Later / Restart now, plus the way back if the restart goes wrong: for
//! the MUX the 82RG's BIOS setup (GPU working mode → Hybrid if the screen stays black), for
//! iGPU only one start in Hybrid from the boot menu (masking the start-up helper). The text
//! follows the pair of modes: any mode can be chosen from any other.
//!
//! * **Later** asks the service for the change (`Command::SetGpuMode`) and closes; the page's
//!   "Restart pending" banner takes over (with Undo).
//! * **Restart now** asks the service first (the "Waiting for authorization…" step,
//!   Cancel stops waiting), and once the change is pending asks logind to restart
//!   (`org.freedesktop.login1.Manager.Reboot(true)` on the system bus, the user's own polkit
//!   rules). The system service never restarts the machine. A failed request goes back to the
//!   question (the controller shows the error as a toast); a failed restart says so inline.
//!   In demo mode nothing restarts: the dialog closes and the demo goes on as after the restart,
//!   in the chosen mode, so every pair of modes can be tried.
//! * Closing the dialog (Escape) changes nothing.
//!
//! In the app the content sits in an `adw::Dialog`. The screenshot mode has no dialog host
//! (its toplevel is a plain `gtk::Window`), so [`preview`] puts the same content on a dimmed
//! stage instead: centred like the floating dialog, or as the bottom sheet `adw::Dialog` turns
//! into below its breakpoint (450 px wide or 360 px tall).

use std::{cell::Cell, rc::Rc};

use adw::prelude::*;
use gtk::{gio, glib};
use legion_control_core::GpuMode;

use super::{
    strings,
    widgets::{ICON_ARROW_RIGHT, ICON_INFO, path_icon},
};
use crate::{
    data::{Command, Controller, UiModel, demo},
    i18n::verbatim,
    strings as app_strings,
    widgets::{
        common::{Type, button, hbox, vbox, wrapping},
        icon::Icon,
        spinner::Spinner,
    },
};

/// The dialog's width (border-box, including the 1 px outline).
const WIDTH: i32 = 480;
const STAGE_MARGIN: i32 = 24;
/// `adw::Dialog`'s condition for presenting itself as a bottom sheet (`presentation-mode` auto).
const BOTTOM_SHEET_CONDITION: &str = verbatim!("max-width: 450px or max-height: 360px");
/// `adw::BreakpointBin` needs a minimum size; well below any screenshot size.
const PREVIEW_MIN: i32 = 200;

const LOGIN1: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_MANAGER: &str = "org.freedesktop.login1.Manager";
/// logind may wait for a polkit password dialog.
const REBOOT_TIMEOUT_MS: i32 = 120_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub current: Option<GpuMode>,
    pub target: GpuMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Ask,
    /// The service request is in flight (polkit).
    Waiting,
    /// logind was asked to restart.
    Restarting,
}

/// What a model update means while the request is in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Wait,
    /// The service accepted: the change waits for the restart.
    Reboot,
    /// Refused, cancelled or the service went away (the controller toasts the error).
    Failed,
}

/// The service reports `target` as waiting for the next boot, and it is sure of it: nothing left
/// to ask before the restart.
fn saved(m: &UiModel, target: GpuMode) -> bool {
    m.settings.gpu_mode_pending == Some(target) && !m.settings.gpu_mode_unconfirmed
}

/// `in_flight`: our `SetGpuMode` is still unanswered.
fn waiting_outcome(in_flight: bool, saved: bool) -> Outcome {
    if in_flight {
        Outcome::Wait
    } else if saved {
        Outcome::Reboot
    } else {
        Outcome::Failed
    }
}

/// One open dialog. The page forwards every model change to [`Flow::update`].
pub struct Flow {
    ctrl: Controller,
    spec: Spec,
    step: Cell<Step>,
    content: Content,
    dialog: glib::WeakRef<adw::Dialog>,
}

/// Opens the modal dialog over the window that contains `parent`. `on_closed` runs when it goes.
pub fn present(
    parent: &impl IsA<gtk::Widget>,
    ctrl: Controller,
    spec: Spec,
    on_closed: impl Fn() + 'static,
) -> Rc<Flow> {
    let dialog = adw::Dialog::builder()
        .title(strings::DIALOG_TITLE())
        .content_width(WIDTH)
        .build();
    dialog.add_css_class("gfx-gpu-dialog");
    let content = Content::new(spec);
    dialog.set_child(Some(&content.root));
    dialog.set_focus(Some(&content.later));
    let flow = Rc::new(Flow {
        ctrl,
        spec,
        step: Cell::new(Step::Ask),
        content,
        dialog: dialog.downgrade(),
    });

    let weak = Rc::downgrade(&flow);
    flow.content.later.connect_clicked(move |_| {
        if let Some(f) = weak.upgrade() {
            f.later();
        }
    });
    let weak = Rc::downgrade(&flow);
    flow.content.restart.connect_clicked(move |_| {
        if let Some(f) = weak.upgrade() {
            f.restart_now();
        }
    });
    let weak = Rc::downgrade(&flow);
    flow.content.cancel.connect_clicked(move |_| {
        if let Some(f) = weak.upgrade() {
            f.ctrl.cancel_pending();
            f.set_step(Step::Ask);
        }
    });
    dialog.connect_closed(move |_| on_closed());
    flow.ctrl.with_model(|m| flow.update(m));
    dialog.present(Some(parent));
    flow
}

impl Flow {
    fn later(&self) {
        if !self.ctrl.with_model(|m| saved(m, self.spec.target)) {
            self.ctrl.send(Command::SetGpuMode(self.spec.target));
        }
        self.close();
    }

    fn restart_now(self: &Rc<Self>) {
        self.content.error.set_visible(false);
        if self.ctrl.with_model(|m| saved(m, self.spec.target)) {
            self.reboot();
            return;
        }
        // The step first: in demo mode `send` answers (and notifies) before it returns.
        self.set_step(Step::Waiting);
        self.ctrl.send(Command::SetGpuMode(self.spec.target));
        // `send` ignores the request without the service; nothing will notify then.
        self.ctrl.with_model(|m| self.update(m));
    }

    /// Follows the request in flight; enables "Restart now" only when it can do something.
    pub fn update(self: &Rc<Self>, m: &UiModel) {
        let saved = saved(m, self.spec.target);
        self.content.restart.set_sensitive(saved || m.can_change());
        if self.step.get() != Step::Waiting {
            return;
        }
        let in_flight = m.pending.contains(&Command::SetGpuMode(self.spec.target));
        match waiting_outcome(in_flight, saved) {
            Outcome::Wait => {}
            Outcome::Failed => self.set_step(Step::Ask),
            Outcome::Reboot => self.reboot(),
        }
    }

    /// Asks logind to restart; never in demo mode.
    fn reboot(self: &Rc<Self>) {
        if self.ctrl.with_model(|m| m.demo) {
            tracing::info!("demo: a restart would follow now");
            self.step.set(Step::Ask);
            self.close();
            // Later: this may run inside the notification about the demo's own answer.
            let ctrl = self.ctrl.clone();
            glib::idle_add_local_once(move || ctrl.update_demo(demo::restart));
            return;
        }
        self.set_step(Step::Restarting);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = async {
                let bus = gio::bus_get_future(gio::BusType::System).await?;
                bus.call_future(
                    Some(LOGIN1),
                    LOGIN1_PATH,
                    LOGIN1_MANAGER,
                    verbatim!("Reboot"),
                    Some(&(true,).to_variant()),
                    None,
                    gio::DBusCallFlags::ALLOW_INTERACTIVE_AUTHORIZATION,
                    REBOOT_TIMEOUT_MS,
                )
                .await
            }
            .await;
            if let Err(e) = result {
                tracing::warn!("logind Reboot failed: {e}");
                if let Some(f) = weak.upgrade() {
                    f.set_step(Step::Ask);
                    f.content
                        .error
                        .set_text(&strings::reboot_failed(e.message()));
                    f.content.error.set_visible(true);
                }
            }
        });
    }

    fn set_step(&self, step: Step) {
        self.step.set(step);
        self.content.set_step(step);
    }

    fn close(&self) {
        if let Some(d) = self.dialog.upgrade() {
            d.close();
        }
    }
}

/// The dialog on a dimmed full-size stage, for screenshots (see the module docs).
pub fn preview(spec: Spec) -> adw::BreakpointBin {
    let stage = vbox(0);
    stage.add_css_class("gfx-dialog-stage");

    let card = Content::new(spec).root;
    card.add_css_class("gfx-dialog-card");
    card.add_css_class("shadow-pop");
    let floating = adw::Clamp::builder()
        .maximum_size(WIDTH)
        .tightening_threshold(WIDTH)
        .child(&card)
        .valign(gtk::Align::Center)
        .vexpand(true)
        .margin_top(STAGE_MARGIN)
        .margin_bottom(STAGE_MARGIN)
        .margin_start(STAGE_MARGIN)
        .margin_end(STAGE_MARGIN)
        .build();
    stage.append(&floating);

    // The bottom sheet: full width at the bottom edge, the drag handle laid over the content.
    let sheet_card = Content::new(spec).root;
    sheet_card.add_css_class("gfx-dialog-card");
    sheet_card.add_css_class("gfx-sheet");
    let handle = gtk::Box::builder()
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Start)
        .can_target(false)
        .build();
    handle.add_css_class("gfx-drag-handle");
    let sheet = gtk::Overlay::builder()
        .child(&sheet_card)
        .valign(gtk::Align::End)
        .vexpand(true)
        .margin_top(STAGE_MARGIN)
        .visible(false)
        .build();
    sheet.add_overlay(&handle);
    stage.append(&sheet);

    let bin = adw::BreakpointBin::builder()
        .width_request(PREVIEW_MIN)
        .height_request(PREVIEW_MIN)
        .child(&stage)
        .build();
    match adw::BreakpointCondition::parse(BOTTOM_SHEET_CONDITION) {
        Ok(condition) => {
            let breakpoint = adw::Breakpoint::new(condition);
            breakpoint.add_setter(&floating, "visible", Some(&false.to_value()));
            breakpoint.add_setter(&sheet, "visible", Some(&true.to_value()));
            bin.add_breakpoint(breakpoint);
        }
        Err(e) => tracing::warn!("dialog preview breakpoint: {e}"),
    }
    bin
}

/// The dialog body: the question (with the recovery note) and the waiting step.
struct Content {
    root: gtk::Box,
    ask: gtk::Box,
    error: gtk::Label,
    later: gtk::Button,
    restart: gtk::Button,
    waiting: gtk::Box,
    waiting_title: gtk::Label,
    waiting_body: gtk::Label,
    cancel: gtk::Button,
}

impl Content {
    fn new(spec: Spec) -> Self {
        let root = vbox(20);
        root.add_css_class("gfx-dialog");
        let ask = vbox(20);
        root.append(&ask);

        // 40 px warning tile with the restart icon.
        let tile = hbox(0);
        tile.add_css_class("gfx-dialog-tile");
        tile.set_halign(gtk::Align::Start);
        let icon = Icon::new("refresh", 20);
        icon.set_hexpand(true);
        tile.append(&icon);
        ask.append(&tile);

        let text = vbox(8);
        let title = wrapping(strings::DIALOG_TITLE(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        text.append(&title);
        text.append(&body_text(strings::dialog_body(spec.current, spec.target)));
        ask.append(&text);

        // Now → After restart, two equal columns around the arrow.
        let transition = hbox(12);
        transition.add_css_class("gfx-transition");
        let halves = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        let column = |caption: &str, value: &str| {
            let col = vbox(0);
            col.set_hexpand(true);
            col.append(&wrapping(caption, Type::Caption));
            col.append(&wrapping(value, Type::Label));
            halves.add_widget(&col);
            col
        };
        let now = spec
            .current
            .map(strings::mode_name)
            .unwrap_or(strings::MODE_UNKNOWN);
        transition.append(&column(strings::NOW(), now));
        let arrow = path_icon(ICON_ARROW_RIGHT, 16);
        arrow.add_css_class("muted");
        transition.append(&arrow);
        transition.append(&column(
            strings::AFTER_RESTART(),
            strings::mode_name(spec.target),
        ));
        ask.append(&transition);

        // The way back: BIOS setup if the panel stays dark (MUX), the boot menu for one start in
        // Hybrid (iGPU only). Back to Hybrid from iGPU only needs none.
        if let Some((title, body)) = strings::recovery(spec.current, spec.target) {
            let note = hbox(12);
            note.add_css_class("gfx-dialog-note");
            let info = path_icon(ICON_INFO, 16);
            info.add_css_class("muted");
            info.set_valign(gtk::Align::Start);
            info.set_margin_top(1);
            note.append(&info);
            let note_text = vbox(2);
            note_text.set_hexpand(true);
            note_text.append(&wrapping(title, Type::Label));
            note_text.append(&wrapping(body, Type::Caption));
            note.append(&note_text);
            ask.append(&note);
        }

        let error = wrapping("", Type::Caption);
        error.remove_css_class("muted");
        error.add_css_class("gfx-dialog-error");
        error.set_visible(false);
        ask.append(&error);

        let actions = hbox(8);
        actions.set_halign(gtk::Align::End);
        let later = button(strings::LATER(), &[]);
        actions.append(&later);
        let restart = button(strings::RESTART_NOW(), &["gfx-primary"]);
        actions.append(&restart);
        ask.append(&actions);

        // "Waiting for authorization…" / "Restarting…".
        let waiting = vbox(16);
        waiting.set_accessible_role(gtk::AccessibleRole::Status);
        waiting.set_halign(gtk::Align::Start);
        waiting.set_visible(false);
        let head = hbox(12);
        let spinner = Spinner::new(20);
        spinner.add_css_class("muted");
        head.append(&spinner);
        let waiting_title = wrapping(app_strings::WAITING_AUTH_TITLE(), Type::Title);
        waiting_title.set_accessible_role(gtk::AccessibleRole::Heading);
        head.append(&waiting_title);
        waiting.append(&head);
        let waiting_body = body_text(strings::WAITING_BODY());
        waiting.append(&waiting_body);
        let cancel = button(app_strings::CANCEL(), &[]);
        cancel.set_halign(gtk::Align::Start);
        waiting.append(&cancel);
        root.append(&waiting);

        Self {
            root,
            ask,
            error,
            later,
            restart,
            waiting,
            waiting_title,
            waiting_body,
            cancel,
        }
    }

    fn set_step(&self, step: Step) {
        self.ask.set_visible(step == Step::Ask);
        self.waiting.set_visible(step != Step::Ask);
        let restarting = step == Step::Restarting;
        self.waiting_title.set_text(if restarting {
            strings::RESTARTING_TITLE()
        } else {
            app_strings::WAITING_AUTH_TITLE()
        });
        self.waiting_body.set_text(if restarting {
            strings::RESTARTING_BODY()
        } else {
            strings::WAITING_BODY()
        });
        // logind's own prompt can't be cancelled from here.
        self.cancel.set_visible(!restarting);
    }
}

/// The dialog's 14 px muted paragraph.
fn body_text(text: &str) -> gtk::Label {
    let body = wrapping(text, Type::Label);
    body.remove_css_class("t-label");
    body.add_css_class("muted");
    body.add_css_class("gfx-dialog-body");
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::graphics::state;

    #[test]
    fn waits_for_the_service_then_restarts() {
        for saved in [false, true] {
            assert_eq!(waiting_outcome(true, saved), Outcome::Wait);
        }
        assert_eq!(waiting_outcome(false, true), Outcome::Reboot);
        // Refused or cancelled.
        assert_eq!(waiting_outcome(false, false), Outcome::Failed);

        let mut m = demo::model(false);
        for (from, to) in pairs() {
            demo::run_gpu_mode(&mut m, from);
            assert!(!saved(&m, to), "nothing pending: {from:?} -> {to:?}");
            m.settings.gpu_mode_pending = Some(to);
            for other in GpuMode::ALL {
                assert_eq!(saved(&m, other), other == to, "{from:?} -> {to:?}");
            }
            // Reported as pending, but the last change failed: ask again before the restart, and
            // don't restart if that fails too.
            m.settings.gpu_mode_unconfirmed = true;
            assert!(!saved(&m, to), "{from:?} -> {to:?}");
        }
    }

    /// The ten changes that need a restart: all but those between Hybrid and Hybrid-Auto.
    fn pairs() -> impl Iterator<Item = (GpuMode, GpuMode)> {
        GpuMode::ALL
            .into_iter()
            .flat_map(|from| GpuMode::ALL.into_iter().map(move |to| (from, to)))
            .filter(|&(from, to)| from != to && state::needs_restart(to, Some(from)))
    }

    /// Demo mode: the whole flow for every pair (the demo answers synchronously), then the
    /// restart it plays.
    #[test]
    fn demo_request_leaves_the_change_pending() {
        for (from, to) in pairs() {
            let mut m = demo::model(false);
            demo::run_gpu_mode(&mut m, from);
            demo::apply(&mut m, Command::SetGpuMode(to));
            assert!(saved(&m, to), "{from:?} -> {to:?}");
            demo::restart(&mut m);
            assert_eq!(
                (m.settings.gpu_mode_active, m.settings.gpu_mode_pending),
                (Some(to), None),
                "{from:?} -> {to:?}"
            );
        }
    }

    #[test]
    fn the_text_follows_the_change() {
        use GpuMode::*;
        let bios = Some(strings::RECOVERY_TITLE());
        let boot_menu = Some(strings::IGPU_RECOVERY_TITLE());
        // Every pair: how the body starts, and the way back. iGPU only: the boot menu; the MUX:
        // BIOS setup; back from iGPU only: nothing to undo.
        #[rustfmt::skip]
        let texts = [
            (Hybrid, Dgpu, "Switching the display to the dedicated GPU needs", bios),
            (Dgpu, Hybrid, "Switching the display back to the integrated GPU needs", bios),
            (Hybrid, IgpuOnly, "After a restart the NVIDIA driver won’t load", boot_menu),
            (IgpuOnly, Hybrid, "The NVIDIA driver loads again after a restart", None),
            (
                IgpuOnly, Dgpu,
                "After a restart the display runs on the dedicated GPU and the NVIDIA driver \
                 loads again",
                bios,
            ),
            (
                Dgpu, IgpuOnly,
                "After a restart the display runs on the integrated GPU and the dedicated GPU \
                 stays off until you choose another mode",
                boot_menu,
            ),
        ];
        // Hybrid-Auto is Hybrid as far as the restart goes.
        let hybrid = |mode| if mode == Auto { Hybrid } else { mode };
        let mut bodies = std::collections::HashSet::new();
        assert_eq!(pairs().count(), 10);
        for (from, to) in pairs() {
            let (.., start, way_back) = texts
                .into_iter()
                .find(|t| (t.0, t.1) == (hybrid(from), hybrid(to)))
                .unwrap_or_else(|| panic!("no text for {from:?} -> {to:?}"));
            let body = strings::dialog_body(Some(from), to);
            assert!(body.starts_with(start), "{from:?} -> {to:?}: {body}");
            assert!(body.ends_with("Open apps will close, so save your work first."));
            bodies.insert(body);
            let title = strings::recovery(Some(from), to).map(|(title, _)| title);
            assert_eq!(title, way_back, "{from:?} -> {to:?}");
        }
        assert_eq!(bodies.len(), texts.len(), "each has its own text");
        // The unit name in the note is the one the installer enables.
        assert!(
            strings::IGPU_RECOVERY_BODY().contains("systemd.mask=legion-control-gpu-boot.service")
        );
    }
}
