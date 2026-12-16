//! Graphics & display page and the GPU mode dialog, with the corrections the 82RG's firmware
//! asked for (no panel e-sport modes, overdrive state only from the firmware getter, Undo kept
//! but not promised), iGPU only applied at start-up (with the ports note) and the automatic mode
//! as Hybrid-Auto (Hybrid plus a lock on battery).
//!
//! * GPU working mode: the modes the service offers (`caps.gpu_modes`; the static profile only
//!   while the service does not run), the running boot's mode, the user's choice and a change
//!   waiting for the restart, all from the shared [`UiModel`]. Any mode can be picked from any
//!   other. A change that needs a restart opens the restart dialog ([`dialog`]); one between
//!   Hybrid and Hybrid-Auto, and Undo (the running mode), go straight to the service
//!   (`Command::SetGpuMode`), whose refusals come back as toasts.
//!   [`state::choose`], [`state::card_lock`] and [`state::card_visible`] hold the rules; iGPU only
//!   shows why the service can't offer it in this boot, or why this boot left it out. Without our
//!   kernel module no mode can be picked, except Hybrid while Hybrid-Auto runs. A change
//!   that failed but may have reached the firmware is marked as not confirmed until a mode is
//!   picked again, also the running one.
//! * Hybrid-Auto, while it runs: a status line under the cards says what its lock service reports
//!   ([`state::auto_now`]), or that nothing is locked.
//! * Plain Hybrid on battery: once the NVIDIA GPU has been awake for 2 minutes without a break
//!   ([`state::awake_now`], from its runtime PM files only), a line under the cards says so, with
//!   the user's programs that use it (the apps of the probe, without the parts of the desktop) and,
//!   where Hybrid-Auto can be chosen now, "Use Hybrid-Auto" (the same as a click on its card). Not
//!   while a screen is on the GPU; where its power management is off, that is what it says.
//! * Overdrive: a real switch on the firmware's value (`GZ 50`), written only when the user
//!   flips it (`Command::SetPanelOverdrive`).
//! * Apps holding the dGPU, from `/proc/*/fd` (own processes only, never waking the GPU); while
//!   Hybrid-Auto has it locked, the programs its service reports, without the parts of the desktop.
//!   And the internal panel's refresh rate and resolution, from the GDK monitors with the DRM
//!   connector in sysfs as fallback.
//! * Adaptive refresh rate: the switch of a background service in the user's session
//!   ([`crate::refresh`]), with what that reports. Works without the system service.
//!
//! procfs/sysfs are read by [`probe`] on a worker thread while the page is mapped. Like every
//! page-local result, probe and monitor data are queued and applied from the controller's change
//! notifications, which the screenshot mode freezes before it paints, so a late answer can't
//! invalidate a captured frame. Demo mode uses [`demo::data`]. Page CSS:
//! `resources/style/pages/graphics.css`.
//!
//! [`UiModel`]: crate::data::UiModel

mod demo;
mod dialog;
mod probe;
mod state;
mod strings;
mod widgets;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use legion_control_core::{DgpuPower, GpuMode, profile::HardwareProfile};

use self::{
    state::{AppsLayout, Choice, DgpuApp, ModelView, PageData, PanelMode, SysfsPanel},
    widgets::{
        ICON_CHEVRON_DOWN, ICON_CHEVRON_UP, ICON_EXTERNAL, ICON_INFO, ICON_LOCK, SettingRow,
        heading, labelled_value, note_line, path_icon, reason_line,
    },
};
use super::{Navigate, PageId, page_box, scroller, title_block_with};
use crate::{
    data::{Command, Controller, UiModel, desktop::AdaptiveLine},
    strings as app_strings,
    style::tokens,
    widgets::{
        common::{Badge, BadgeTone, Type, button, card, hbox, label, pointer, vbox, wrapping},
        flex::{CrossAlign, FlexWrap, Justify},
        grid::AutoGrid,
        icon::Icon,
        toggle::Toggle,
    },
};

/// For the Dashboard's GPU mode row, the tray menu and the notifications.
pub use self::{
    probe::{program_names, user_apps},
    state::{
        AutoLine, AutoNow, AwakeNow, auto_now, awake_now, can_use_auto, closable, program_apps,
        restart_pending, running_mode, unconfirmed,
    },
    strings::{APPS_NONE_ACTIVE, USE_AUTO, auto_short, mode_name, programs_using_it},
};

/// How often the app list is refreshed while the page is visible.
const PROBE_SECONDS: u32 = 3;
/// Rows of the app list before "and N more".
const MAX_APPS: usize = 8;
/// Display settings of the desktops, tried in order by "Open display settings".
const DISPLAY_SETTINGS_APPS: &[(&str, &str)] = &[
    ("gnome-control-center", "display"),
    ("systemsettings", "kcm_kscreen"),
    ("kcmshell6", "kcm_kscreen"),
];

pub fn build(ctrl: &Controller, _navigate: Navigate) -> (gtk::ScrolledWindow, gtk::Box) {
    let demo = ctrl.with_model(|m| m.demo);
    let page = GraphicsPage::new(ctrl.clone(), demo);
    let root = scroller(&page.page);

    // Demo data follows the model (see `set_model`).
    if !demo {
        start_probes(&page);
        watch_monitors(&page);
    }

    // Applies the model and whatever was queued above, before the first frame.
    let p = page.clone();
    ctrl.subscribe(move |m| p.set_model(m));
    page.subscribed.set(true);
    if let Some(target) = demo.then(demo::dialog_requested).flatten() {
        show_dialog_preview(&page, &root, target);
    }
    let box_ = page.page.clone();
    (root, box_)
}

// ---------------------------------------------------------------------------------------------
// Page

struct GraphicsPage {
    page: gtk::Box,
    subtitle: gtk::Label,
    banner: Banner,
    modes: ModesPanel,
    apps: Rc<AppsCard>,
    display: DisplayPanel,
    view: RefCell<ModelView>,
    data: RefCell<PageData>,
    /// Page-local data waiting for the controller's next notification (see [`Self::queue`]).
    queued: RefCell<Option<PageData>>,
    /// Sends the setters and asks for notifications. The page is held by the controller's
    /// listener only, which the window drops on destroy, so this does not keep anything alive.
    ctrl: Controller,
    /// Set once the page listens to the controller; before that, `subscribe` applies the queue.
    subscribed: Cell<bool>,
    probing: Cell<bool>,
    /// The open restart dialog, which follows the model through [`Self::set_model`].
    flow: RefCell<Option<Rc<dialog::Flow>>>,
}

impl GraphicsPage {
    fn new(ctrl: Controller, demo: bool) -> Rc<Self> {
        let page = page_box();
        page.add_css_class("gfx-page");
        let subtitle = wrapping(PageId::Graphics.subtitle(), Type::Caption);
        page.append(&title_block_with(PageId::Graphics, &subtitle));

        let banner = Banner::new();
        page.append(&banner.root);
        let modes = ModesPanel::new();
        let apps = AppsCard::new();
        modes.root.append(&apps.root);
        page.append(&modes.root);
        let display = DisplayPanel::new();
        page.append(&display.root);

        let page = Rc::new(Self {
            page,
            subtitle,
            banner,
            modes,
            apps,
            display,
            view: RefCell::new(ModelView {
                demo,
                ..ModelView::default()
            }),
            data: RefCell::default(),
            queued: RefCell::default(),
            ctrl,
            subscribed: Cell::new(false),
            probing: Cell::new(false),
            flow: RefCell::default(),
        });

        // "Restart now" on the banner: the GPU mode dialog for the pending change.
        let weak = Rc::downgrade(&page);
        page.banner.restart.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                let pending = p.view.borrow().pending;
                if let Some(target) = pending {
                    p.open_dialog(target);
                }
            }
        });
        // Undo: ask for the running boot's mode again (cancels the pending change).
        let weak = Rc::downgrade(&page);
        page.banner.undo.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                let current = p.view.borrow().current;
                if let Some(mode) = current {
                    p.ctrl.send(Command::SetGpuMode(mode));
                }
            }
        });
        // Choosing the mode again starts its lock service.
        let weak = Rc::downgrade(&page);
        page.modes.auto.retry.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.ctrl.send(Command::SetGpuMode(GpuMode::Auto));
            }
        });
        // From plain Hybrid while the GPU stays awake: as a click on Hybrid-Auto's card.
        let weak = Rc::downgrade(&page);
        page.modes.awake.use_auto.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.pick(GpuMode::Auto);
            }
        });
        for card in &page.modes.cards {
            let weak = Rc::downgrade(&page);
            let mode = card.mode;
            card.root.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.pick(mode);
                }
            });
        }
        let weak = Rc::downgrade(&page);
        page.display
            .adaptive_toggle
            .connect_user_toggled(move |_, on| {
                if let Some(p) = weak.upgrade() {
                    p.ctrl.set_adaptive_refresh(on);
                }
            });
        let weak = Rc::downgrade(&page);
        page.display
            .overdrive_toggle
            .connect_user_toggled(move |_, on| {
                if let Some(p) = weak.upgrade() {
                    p.ctrl.send(Command::SetPanelOverdrive(on));
                }
            });
        page.render();
        page
    }

    /// The controller's listener: takes the model's values and the queued page data.
    fn set_model(self: &Rc<Self>, m: &UiModel) {
        let view = ModelView::new(m);
        if view.demo {
            self.queued.replace(Some(demo::data(m)));
        }
        let mut changed = false;
        if *self.view.borrow() != view {
            let programs = |v: &ModelView| v.auto.as_ref().map(|auto| auto.programs.clone());
            let name_them = programs(&view) != programs(&self.view.borrow());
            self.view.replace(view);
            changed = true;
            // Not only at the next round: until then they go by their kernel names.
            if name_them && !m.demo && self.page.is_mapped() {
                self.probe_now();
            }
        }
        if let Some(data) = self.queued.take()
            && *self.data.borrow() != data
        {
            self.data.replace(data);
            changed = true;
        }
        if changed {
            self.render();
        }
        let flow = self.flow.borrow().clone();
        if let Some(flow) = flow {
            flow.update(m);
        }
    }

    /// A mode card was clicked.
    fn pick(self: &Rc<Self>, mode: GpuMode) {
        let (current, selected, unconfirmed, switching) = {
            let v = self.view.borrow();
            (v.current, v.selected, v.unconfirmed, v.switching)
        };
        // One request at a time; the cards show its value meanwhile.
        if switching {
            return;
        }
        match state::choose(mode, current, selected, unconfirmed) {
            Choice::Nothing => {}
            Choice::Send(mode) => self.ctrl.send(Command::SetGpuMode(mode)),
            Choice::Dialog(target) => self.open_dialog(target),
        }
    }

    fn open_dialog(self: &Rc<Self>, target: GpuMode) {
        if self.flow.borrow().is_some() {
            return;
        }
        let current = self.view.borrow().current;
        let weak = Rc::downgrade(self);
        let flow = dialog::present(
            &self.page,
            self.ctrl.clone(),
            dialog::Spec { current, target },
            move || {
                if let Some(p) = weak.upgrade() {
                    p.flow.replace(None);
                }
            },
        );
        self.flow.replace(Some(flow));
    }

    /// Queues a change of the page-local data and asks the controller for a notification, whose
    /// listener applies it. A frozen controller (screenshot mode) thereby freezes this page too.
    fn queue(&self, f: impl FnOnce(&mut PageData)) {
        let mut next = self
            .queued
            .borrow()
            .clone()
            .unwrap_or_else(|| self.data.borrow().clone());
        f(&mut next);
        let changed = next != *self.data.borrow();
        self.queued.replace(changed.then_some(next));
        if changed && self.subscribed.get() {
            self.ctrl.notify();
        }
    }

    fn render(&self) {
        let view = self.view.borrow();
        let data = self.data.borrow();
        let programs = view
            .auto
            .as_ref()
            .map(|auto| state::program_apps(&auto.programs, &data.program_names))
            .unwrap_or_default();
        // A single GPU: no modes to choose and no dedicated GPU to watch.
        self.subtitle.set_text(if view.no_dgpu {
            strings::SUB_ONE_GPU()
        } else {
            PageId::Graphics.subtitle()
        });
        self.modes.root.set_visible(!view.no_dgpu);
        self.banner.update(&view);
        self.modes.update(&view, data.profile, &programs);
        self.modes.awake.update(&view, data.apps.as_deref());
        self.apps.update(&view, &data, programs);
        self.display.update(&view, &data);
    }

    /// Runs the procfs/sysfs probe on a worker thread, unless one is still running.
    fn probe_now(self: &Rc<Self>) {
        if self.probing.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        let own_pid = std::process::id();
        let programs = self.view.borrow().auto.as_ref().map(|a| a.programs.clone());
        let programs = programs.unwrap_or_default();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || probe::run(own_pid, &programs)).await;
            let Some(page) = weak.upgrade() else {
                return;
            };
            page.probing.set(false);
            match result {
                Ok(probe) => page.queue(|d| {
                    d.profile = Some(probe.profile);
                    d.apps = Some(probe.apps);
                    d.program_names = probe.program_names;
                    d.sysfs_panel = Some(probe.panel);
                }),
                Err(_) => tracing::warn!("graphics page probe panicked"),
            }
        });
    }
}

/// Probes once now (so the first frame has data), on every map, and every few seconds while
/// the page is visible.
fn start_probes(page: &Rc<GraphicsPage>) {
    page.probe_now();
    let weak = Rc::downgrade(page);
    page.page.connect_map(move |_| {
        if let Some(p) = weak.upgrade() {
            p.probe_now();
        }
    });
    let weak = Rc::downgrade(page);
    glib::timeout_add_seconds_local(PROBE_SECONDS, move || {
        let Some(p) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if p.page.is_mapped() {
            p.probe_now();
        }
        glib::ControlFlow::Continue
    });
}

/// Follows the desktop's monitors for the internal panel's mode (GDK, main thread, no I/O).
fn watch_monitors(page: &Rc<GraphicsPage>) {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let monitors = display.monitors();
    let refresh: Rc<dyn Fn()> = {
        let weak = Rc::downgrade(page);
        // Weak: these handlers are connected to the list itself.
        let list = monitors.downgrade();
        Rc::new(move || {
            if let (Some(p), Some(list)) = (weak.upgrade(), list.upgrade()) {
                let panel = internal_monitor(&list);
                p.queue(|d| d.panel = panel);
            }
        })
    };
    let watch = {
        let refresh = refresh.clone();
        move |item: Option<glib::Object>| {
            let Some(monitor) = item.and_downcast::<gdk::Monitor>() else {
                return;
            };
            for property in ["refresh-rate", "geometry", "scale", "connector"] {
                let refresh = refresh.clone();
                monitor.connect_notify_local(Some(property), move |_, _| refresh());
            }
        }
    };
    for i in 0..monitors.n_items() {
        watch(monitors.item(i));
    }
    let r = refresh.clone();
    monitors.connect_items_changed(move |list, position, _removed, added| {
        for i in position..position + added {
            watch(list.item(i));
        }
        r();
    });
    refresh();
}

fn internal_monitor(list: &gio::ListModel) -> Option<PanelMode> {
    (0..list.n_items())
        .filter_map(|i| list.item(i).and_downcast::<gdk::Monitor>())
        .find(|m| {
            m.connector()
                .is_some_and(|c| state::is_internal_connector(&c))
        })
        .and_then(|m| {
            let g = m.geometry();
            Some(PanelMode {
                refresh_hz: state::refresh_hz(m.refresh_rate())?,
                width: state::physical(g.width(), m.scale()),
                height: state::physical(g.height(), m.scale()),
            })
        })
}

/// Demo only ([`demo::DIALOG_ENV`]): lays the dialog over the window content. Runs once the
/// view is assembled and before it is shown (the screenshot display paints a single frame): it
/// covers the content area and hides the sidebar, so the dialog is centred on the whole view.
/// `target`: the mode to preview; `None` is the pending change, else the other side of the MUX.
fn show_dialog_preview(
    page: &Rc<GraphicsPage>,
    root: &gtk::ScrolledWindow,
    target: Option<GpuMode>,
) {
    let weak = Rc::downgrade(page);
    let root = root.downgrade();
    glib::idle_add_local_once(move || {
        let (Some(page), Some(root)) = (weak.upgrade(), root.upgrade()) else {
            return;
        };
        let visible = root
            .parent()
            .and_downcast::<gtk::Stack>()
            .is_some_and(|s| s.visible_child().as_ref() == Some(root.upcast_ref()));
        let overlay = root
            .ancestor(gtk::Overlay::static_type())
            .and_downcast::<gtk::Overlay>();
        let Some(overlay) = overlay.filter(|_| visible) else {
            return;
        };
        if let Some(split) = root
            .ancestor(adw::OverlaySplitView::static_type())
            .and_downcast::<adw::OverlaySplitView>()
        {
            split.set_show_sidebar(false);
        }
        let (current, pending) = {
            let v = page.view.borrow();
            (v.current, v.pending)
        };
        let target = target.or(pending).unwrap_or(state::restart_target(current));
        if !state::needs_restart(target, current) {
            return;
        }
        overlay.add_overlay(&dialog::preview(dialog::Spec { current, target }));
    });
}

// ---------------------------------------------------------------------------------------------
// Restart pending banner, also for a change that failed and may have taken effect

struct Banner {
    root: FlexWrap,
    title: gtk::Label,
    body: gtk::Label,
    undo: gtk::Button,
    restart: gtk::Button,
}

impl Banner {
    fn new() -> Self {
        let root = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        root.add_css_class("banner");
        root.add_css_class("warn");
        root.set_accessible_role(gtk::AccessibleRole::Status);
        root.push(&Icon::new("refresh", 20));
        let text = vbox(2);
        let title = wrapping(strings::RESTART_PENDING(), Type::Label);
        text.append(&title);
        let body = wrapping("", Type::Caption);
        body.remove_css_class("muted");
        text.append(&body);
        root.push_flex(&text, Some(280), 1.0);
        let undo = button(strings::UNDO(), &["btn-q", "gfx-inherit"]);
        root.push(&undo);
        let restart = button(strings::RESTART_NOW(), &["gfx-inherit", "gfx-outline"]);
        root.push(&restart);
        root.set_visible(false);
        Self {
            root,
            title,
            body,
            undo,
            restart,
        }
    }

    fn update(&self, view: &ModelView) {
        self.restart.set_visible(view.pending.is_some());
        // Unconfirmed: the MUX, so the other mode in question involves dGPU only.
        let (title, body, undo, pending) = match (view.unconfirmed, view.pending) {
            (true, _) => (
                strings::UNCONFIRMED(),
                strings::UNCONFIRMED_BODY().to_owned(),
                view.current.map(strings::keep),
                GpuMode::Dgpu,
            ),
            (false, Some(pending)) => (
                strings::RESTART_PENDING(),
                strings::restart_pending_body(pending),
                None,
                pending,
            ),
            (false, None) => {
                self.root.set_visible(false);
                return;
            }
        };
        self.root.set_visible(true);
        self.title.set_text(title);
        self.body.set_text(&body);
        self.undo
            .set_label(undo.as_deref().unwrap_or(strings::UNDO()));
        // Undo asks the service; restarting goes through logind and works without it. An older
        // service is never asked for the Auto it runs.
        let can_ask = view
            .current
            .is_some_and(|mode| mode != GpuMode::Auto || view.offered.contains(&mode));
        self.undo
            .set_sensitive(view.can_change && can_ask && !view.switching);
        self.undo.set_tooltip_text(
            view.current
                .map(|running| strings::undo_tip(running, pending))
                .or((!view.can_change).then(|| app_strings::SETTINGS_READ_ONLY().to_owned()))
                .as_deref(),
        );
    }
}

// ---------------------------------------------------------------------------------------------
// GPU working mode

struct OptionCard {
    mode: GpuMode,
    root: gtk::Button,
    badges: FlexWrap,
    /// Hybrid's "Recommended", where it can be chosen.
    recommended: Option<Badge>,
    after_restart: Badge,
    /// Faint last line: what switching involves.
    status: gtk::Label,
    /// Why the card can't be picked right now (the "unavailable, with the reason" pattern).
    reason: gtk::Box,
    reason_text: gtk::Label,
    /// Why the start-up helper left iGPU only out of this start, while it can be picked.
    note: gtk::Box,
    note_text: gtk::Label,
}

impl OptionCard {
    fn new(mode: GpuMode) -> Self {
        let root = gtk::Button::builder()
            .accessible_role(gtk::AccessibleRole::Radio)
            .build();
        root.add_css_class("gfx-opt");
        pointer(&root);
        root.update_property(&[gtk::accessible::Property::Label(strings::mode_name(mode))]);
        let content = vbox(tokens::SPACE_2);
        content.set_valign(gtk::Align::Start);
        root.set_child(Some(&content));

        // The head row: the name on a single line and its badges, which go below it
        // when the card is too narrow (a pending Hybrid has two).
        let head = FlexWrap::new(tokens::SPACE_2).align(CrossAlign::Center);
        head.set_size_request(-1, 20);
        let name = wrapping(strings::mode_name(mode), Type::Heading);
        name.add_css_class("gfx-opt-title");
        head.push_flex(&name, None, 1.0);
        let badges = FlexWrap::new(tokens::SPACE_2).align(CrossAlign::Center);
        let recommended = (mode == GpuMode::Hybrid)
            .then(|| Badge::new(strings::RECOMMENDED(), BadgeTone::Positive));
        if let Some(badge) = &recommended {
            badges.push(&badge.root);
        }
        let after_restart = Badge::new(strings::AFTER_RESTART(), BadgeTone::Warning);
        badges.push(&after_restart.root);
        head.push(&badges);
        content.append(&head);

        content.append(&wrapping(strings::mode_description(mode), Type::Caption));
        let status = faint_caption("");
        content.append(&status);
        let (reason, reason_text) = reason_line("");
        content.append(&reason);
        let (note, note_text) = note_line("");
        content.append(&note);
        root.set_tooltip_text(strings::mode_tip(mode));
        Self {
            mode,
            root,
            badges,
            recommended,
            after_restart,
            status,
            reason,
            reason_text,
            note,
            note_text,
        }
    }

    fn update(&self, view: &ModelView, profile: Option<Option<&HardwareProfile>>) {
        let mode = self.mode;
        let current = view.current == Some(mode);
        let pressed = view.selected == Some(mode);
        self.root
            .set_visible(state::card_visible(mode, view, profile));
        set_class(&self.root, "pressed", pressed);
        let after_restart = view.pending == Some(mode);
        self.after_restart.root.set_visible(after_restart);
        let lock = state::card_lock(mode, view);
        // Not on a card that can't be chosen.
        let recommended = self.recommended.is_some() && (lock.is_none() || current);
        if let Some(badge) = &self.recommended {
            badge.root.set_visible(recommended);
        }
        self.badges.set_visible(after_restart || recommended);

        self.root.set_sensitive(lock.is_none());
        let line = strings::restart_line(
            state::needs_restart(mode, view.current),
            mode == GpuMode::IgpuOnly,
        );
        self.status.set_text(&line);
        // The running mode needs no reason why it can't be picked.
        let reason = lock.filter(|_| !current).map(|l| strings::lock_line(&l));
        self.reason.set_visible(reason.is_some());
        self.reason_text
            .set_text(reason.as_deref().unwrap_or_default());
        let note = state::card_note(mode, view).map(strings::lock_line);
        self.note.set_visible(note.is_some());
        self.note_text.set_text(note.as_deref().unwrap_or_default());

        let line = match reason.or(note) {
            Some(r) => format!("{line} · {r}"),
            None => line,
        };
        let description = app_strings::sentences(strings::mode_description(mode), &line);
        self.root
            .update_property(&[gtk::accessible::Property::Description(&description)]);
        self.root
            .update_state(&[gtk::accessible::State::Checked(if pressed {
                gtk::AccessibleTristate::True
            } else {
                gtk::AccessibleTristate::False
            })]);
    }
}

/// The line under the cards while Hybrid-Auto runs: what its lock service reports.
struct AutoStatus {
    root: FlexWrap,
    /// One of them is shown: locked, nothing to lock, not working.
    locked: gtk::DrawingArea,
    info: gtk::DrawingArea,
    broken: Icon,
    text: gtk::Label,
    retry: gtk::Button,
}

impl AutoStatus {
    fn new() -> Self {
        let root = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        root.add_css_class("banner");
        root.add_css_class("gfx-auto");
        root.set_accessible_role(gtk::AccessibleRole::Status);
        let line = hbox(tokens::SPACE_3);
        let locked = path_icon(ICON_LOCK, 20);
        let info = path_icon(ICON_INFO, 20);
        let broken = Icon::new("warning", 20);
        for icon in [
            locked.upcast_ref::<gtk::Widget>(),
            info.upcast_ref(),
            broken.upcast_ref(),
        ] {
            icon.set_valign(gtk::Align::Start);
            line.append(icon);
        }
        let text = wrapping("", Type::Label);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        line.append(&text);
        root.push_flex(&line, Some(280), 1.0);
        let retry = button(strings::AUTO_RETRY(), &["gfx-inherit", "gfx-outline"]);
        root.push(&retry);
        Self {
            root,
            locked,
            info,
            broken,
            text,
            retry,
        }
    }

    /// `programs`: the names for [`AutoLine::Programs`].
    fn update(&self, view: &ModelView, programs: &[DgpuApp]) {
        self.root.set_visible(view.auto.is_some());
        let Some(auto) = &view.auto else {
            return;
        };
        let names: Vec<&str> = programs.iter().map(|app| app.name.as_str()).collect();
        self.text.set_text(&strings::auto_status(auto.line, &names));
        let (locked, broken) = (auto.line.is_locked(), auto.line.is_broken());
        self.locked.set_visible(locked);
        self.broken.set_visible(broken);
        self.info.set_visible(!locked && !broken);
        set_class(&self.root, "warn", broken);
        // Asking again would take a change that waits for the restart back.
        self.retry.set_visible(
            auto.line == AutoLine::NotRunning
                && view.pending.is_none()
                && view.offered.contains(&GpuMode::Auto),
        );
    }
}

/// The line under the cards while plain Hybrid runs on battery and the NVIDIA GPU stays awake.
struct AwakeStatus {
    root: FlexWrap,
    text: gtk::Label,
    use_auto: gtk::Button,
}

impl AwakeStatus {
    fn new() -> Self {
        let root = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        root.add_css_class("banner");
        root.add_css_class("gfx-auto");
        root.set_accessible_role(gtk::AccessibleRole::Status);
        let line = hbox(tokens::SPACE_3);
        let info = path_icon(ICON_INFO, 20);
        info.set_valign(gtk::Align::Start);
        line.append(&info);
        let text = wrapping("", Type::Label);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        line.append(&text);
        root.push_flex(&line, Some(280), 1.0);
        let use_auto = button(strings::USE_AUTO(), &["gfx-inherit", "gfx-outline"]);
        use_auto.set_tooltip_text(Some(strings::mode_description(GpuMode::Auto)));
        root.push(&use_auto);
        root.set_visible(false);
        Self {
            root,
            text,
            use_auto,
        }
    }

    /// `apps`: what the probe found, `None` before its first round.
    fn update(&self, view: &ModelView, apps: Option<&[DgpuApp]>) {
        self.root.set_visible(view.awake.is_some());
        let Some(awake) = view.awake else {
            return;
        };
        let programs = apps.map(state::closable);
        self.text
            .set_text(&strings::awake_status(awake, programs.as_deref()));
        // Where its power management is off, Hybrid-Auto can't let it sleep either.
        self.use_auto
            .set_visible(matches!(awake, AwakeNow::Awake { .. }) && state::can_use_auto_view(view));
    }
}

struct ModesPanel {
    root: gtk::Box,
    running: gtk::Label,
    running_box: gtk::Box,
    grid: AutoGrid,
    cards: Vec<OptionCard>,
    /// Instead of the cards where GPU modes stay off and the running one can't be read.
    off: gtk::Box,
    off_text: gtk::Label,
    auto: AutoStatus,
    awake: AwakeStatus,
}

impl ModesPanel {
    fn new() -> Self {
        let root = vbox(tokens::SPACE_4);
        root.add_css_class("panel");
        root.set_accessible_role(gtk::AccessibleRole::Group);

        let header = FlexWrap::new(tokens::SPACE_3)
            .justify(Justify::SpaceBetween)
            .align(CrossAlign::Center);
        let title = heading(strings::GPU_WORKING_MODE(), Type::Title);
        header.push(&title);
        let (running_box, running) = labelled_value(strings::RUNNING_NOW());
        header.push(&running_box);
        root.append(&header);
        root.update_relation(&[gtk::accessible::Relation::LabelledBy(&[title.upcast_ref()])]);

        // auto-fit: with an older service there are fewer cards, and a missing column would leave
        // a gap.
        let grid = AutoGrid::new(200, tokens::SPACE_3).fit();
        grid.set_accessible_role(gtk::AccessibleRole::RadioGroup);
        let cards: Vec<OptionCard> = GpuMode::ALL.into_iter().map(OptionCard::new).collect();
        for c in &cards {
            grid.push(&c.root);
        }
        root.append(&grid);
        let off = vbox(2);
        let off_text = wrapping("", Type::Label);
        off.append(&off_text);
        off.append(&wrapping(strings::MODES_OFF_BIOS(), Type::Caption));
        off.set_visible(false);
        root.append(&off);
        let auto = AutoStatus::new();
        root.append(&auto.root);
        let awake = AwakeStatus::new();
        root.append(&awake.root);

        Self {
            root,
            running,
            running_box,
            grid,
            cards,
            off,
            off_text,
            auto,
            awake,
        }
    }

    fn update(
        &self,
        view: &ModelView,
        profile: Option<Option<&HardwareProfile>>,
        programs: &[DgpuApp],
    ) {
        let off = state::modes_off(view);
        if let Some(reason) = off {
            self.off_text.set_text(&strings::modes_off(reason));
        }
        self.off.set_visible(off.is_some());
        self.grid.set_visible(off.is_none());
        self.running_box.set_visible(off.is_none());
        self.running.set_text(
            view.current
                .map(strings::mode_name)
                .unwrap_or(strings::MODE_UNKNOWN),
        );
        let tip = view
            .current
            .is_none()
            .then_some(strings::MODE_UNKNOWN_TIP());
        self.running_box.set_tooltip_text(tip);
        for c in &self.cards {
            c.update(view, profile);
        }
        self.auto.update(view, programs);
    }
}

fn faint_caption(text: &str) -> gtk::Label {
    let l = wrapping(text, Type::Caption);
    l.remove_css_class("muted");
    l.add_css_class("faint");
    l
}

fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

// ---------------------------------------------------------------------------------------------
// Apps using the dGPU

struct AppsCard {
    root: gtk::Box,
    sub: gtk::Label,
    badge: Badge,
    message: gtk::Label,
    /// "4 apps have it open": opens the list while the dGPU sleeps.
    disclosure: gtk::Button,
    disclosure_text: gtk::Label,
    chevron_down: gtk::DrawingArea,
    chevron_up: gtk::DrawingArea,
    expanded: Cell<bool>,
    list: gtk::Box,
    shown: RefCell<Option<Vec<DgpuApp>>>,
    footnote: gtk::Label,
    /// Shown under the list.
    with_footnote: Cell<bool>,
    /// The last layout, so the disclosure can re-apply it.
    layout: Cell<AppsLayout>,
}

impl AppsCard {
    fn new() -> Rc<Self> {
        let root = card(tokens::SPACE_3);
        let head = FlexWrap::new(tokens::SPACE_2)
            .justify(Justify::SpaceBetween)
            .align(CrossAlign::Center);
        let text = vbox(2);
        text.append(&heading(strings::APPS_TITLE(), Type::Heading));
        let sub = wrapping(strings::APPS_SUB(), Type::Caption);
        text.append(&sub);
        head.push_flex(&text, Some(240), 1.0);
        let badge = Badge::with_dot("");
        badge.set_tone(BadgeTone::Positive);
        head.push(&badge.root);
        root.append(&head);

        let message = wrapping(strings::APPS_LOOKING(), Type::Caption);
        root.append(&message);

        let disclosure = gtk::Button::new();
        disclosure.add_css_class("gfx-disclosure");
        disclosure.set_halign(gtk::Align::Start);
        pointer(&disclosure);
        let content = hbox(4);
        let disclosure_text = gtk::Label::new(None);
        content.append(&disclosure_text);
        let chevron_down = path_icon(ICON_CHEVRON_DOWN, 16);
        let chevron_up = path_icon(ICON_CHEVRON_UP, 16);
        content.append(&chevron_down);
        content.append(&chevron_up);
        disclosure.set_child(Some(&content));
        root.append(&disclosure);

        let list = vbox(0);
        root.append(&list);
        let footnote = faint_caption("");
        root.append(&footnote);

        let card = Rc::new(Self {
            root,
            sub,
            badge,
            message,
            disclosure,
            disclosure_text,
            chevron_down,
            chevron_up,
            expanded: Cell::new(false),
            list,
            shown: RefCell::default(),
            footnote,
            with_footnote: Cell::new(false),
            layout: Cell::new(AppsLayout::Looking),
        });
        // A user action, so it may change the view right away.
        let weak = Rc::downgrade(&card);
        card.disclosure.connect_clicked(move |_| {
            if let Some(c) = weak.upgrade() {
                c.expanded.set(!c.expanded.get());
                c.show_list();
            }
        });
        card
    }

    /// `programs`: the ones Hybrid-Auto's lock service reports, shown while the GPU is locked.
    fn update(&self, view: &ModelView, data: &PageData, programs: Vec<DgpuApp>) {
        let gpu = view.gpu_name.as_deref();
        let badge = strings::gpu_badge(view.dgpu, data.dgpu_watts);
        self.badge.root.set_visible(badge.is_some());
        self.badge.set_text(badge.as_deref().unwrap_or_default());
        self.badge.set_tone(if view.dgpu == DgpuPower::Active {
            BadgeTone::Positive
        } else {
            BadgeTone::Neutral
        });
        self.badge
            .root
            .set_tooltip_text(Some(&strings::gpu_badge_tip(
                gpu.unwrap_or(app_strings::GPU_FALLBACK_NAME()),
                view.dgpu,
            )));

        let locked = view
            .auto
            .as_ref()
            .map(|auto| auto.line)
            .filter(|line| line.is_locked());
        let apps = if locked.is_some() {
            Some(programs)
        } else {
            data.apps.clone()
        };
        let count = apps.as_ref().map(Vec::len);
        let layout = match (locked, count) {
            (Some(line), Some(count)) => AppsLayout::locked(line, count),
            _ => AppsLayout::new(count, view.dgpu),
        };
        if *self.shown.borrow() != apps {
            self.rebuild(apps.as_deref().unwrap_or_default());
            self.shown.replace(apps);
        }
        self.layout.set(layout);
        self.sub.set_text(match locked {
            Some(_) => strings::APPS_LOCKED_SUB(),
            None => strings::APPS_SUB(),
        });
        self.message.set_visible(layout != AppsLayout::List);
        self.message.set_text(match locked {
            Some(line) => strings::apps_locked(line, layout),
            None => match (layout, view.dgpu) {
                (AppsLayout::Looking, _) => strings::APPS_LOOKING(),
                (_, DgpuPower::Off) => strings::APPS_DGPU_OFF(),
                (AppsLayout::Collapsed, _) => strings::APPS_IDLE_SLEEPING(),
                (_, DgpuPower::Active) => strings::APPS_NONE_ACTIVE(),
                _ => strings::APPS_NONE_SLEEPING(),
            },
        });
        self.disclosure_text
            .set_text(&strings::apps_open(count.unwrap_or_default()));
        // Demo rows carry sample memory figures; live there are none to explain.
        self.with_footnote.set(locked.is_some() || !view.demo);
        self.footnote.set_text(&match locked {
            Some(_) => strings::APPS_LOCKED_FOOTNOTE().to_owned(),
            None => strings::apps_footnote(gpu),
        });
        self.show_list();
    }

    /// The list is the content while the dGPU is awake; while it sleeps, behind the disclosure.
    fn show_list(&self) {
        let layout = self.layout.get();
        let collapsed = layout == AppsLayout::Collapsed;
        let expanded = self.expanded.get();
        let visible = layout == AppsLayout::List || (collapsed && expanded);
        self.disclosure.set_visible(collapsed);
        self.chevron_down.set_visible(!expanded);
        self.chevron_up.set_visible(expanded);
        self.disclosure
            .update_state(&[gtk::accessible::State::Expanded(Some(expanded))]);
        self.list.set_visible(visible);
        self.footnote
            .set_visible(visible && self.with_footnote.get());
    }

    fn rebuild(&self, apps: &[DgpuApp]) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        for app in apps.iter().take(MAX_APPS) {
            let row = hbox(tokens::SPACE_4);
            row.add_css_class("gfx-app-row");
            let name = wrapping(&app.name, Type::Label);
            name.set_hexpand(true);
            row.append(&name);
            let pid = label(
                &strings::pid(app.pid, app.processes.saturating_sub(1)),
                Type::Code,
            );
            pid.add_css_class("muted");
            row.append(&pid);
            if let Some(mb) = app.vram_mb {
                let vram = label(&strings::vram(mb), Type::Caption);
                vram.add_css_class("numeric");
                vram.set_xalign(1.0);
                vram.set_width_request(80);
                row.append(&vram);
            }
            self.list.append(&row);
        }
        if apps.len() > MAX_APPS {
            let more = label(&strings::more_apps(apps.len() - MAX_APPS), Type::Caption);
            more.add_css_class("gfx-app-row");
            self.list.append(&more);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Display

struct DisplayPanel {
    root: gtk::Box,
    overdrive: SettingRow,
    overdrive_toggle: Toggle,
    overdrive_unknown: Badge,
    adaptive: SettingRow,
    adaptive_toggle: Toggle,
    refresh: SettingRow,
}

impl DisplayPanel {
    fn new() -> Self {
        let root = vbox(tokens::SPACE_2);
        root.add_css_class("panel");
        let title = heading(strings::DISPLAY(), Type::Title);
        title.set_margin_bottom(tokens::SPACE_2);
        root.append(&title);

        let overdrive = SettingRow::new(strings::OVERDRIVE(), strings::OVERDRIVE_SUB(), true);
        let overdrive_toggle = Toggle::default();
        overdrive_toggle.update_relation(&[gtk::accessible::Relation::LabelledBy(&[overdrive
            .title
            .upcast_ref()])]);
        overdrive.append(&overdrive_toggle);
        let overdrive_unknown = Badge::new(strings::OVERDRIVE_UNKNOWN(), BadgeTone::Neutral);
        overdrive_unknown
            .root
            .set_tooltip_text(Some(strings::OVERDRIVE_UNKNOWN_TIP()));
        overdrive.append(&overdrive_unknown.root);
        root.append(&overdrive.root);

        let adaptive = SettingRow::new(app_strings::ADAPTIVE_REFRESH(), "", false);
        let adaptive_toggle = Toggle::default();
        adaptive_toggle.update_relation(&[gtk::accessible::Relation::LabelledBy(&[adaptive
            .title
            .upcast_ref()])]);
        adaptive.append(&adaptive_toggle);
        root.append(&adaptive.root);

        let refresh = SettingRow::new(strings::CURRENT_REFRESH(), app_strings::NO_VALUE, false);
        refresh.caption.add_css_class("numeric");
        refresh.append(&display_settings_link());
        root.append(&refresh.root);

        Self {
            root,
            overdrive,
            overdrive_toggle,
            overdrive_unknown,
            adaptive,
            adaptive_toggle,
            refresh,
        }
    }

    fn update(&self, view: &ModelView, data: &PageData) {
        // The service decides (GZ 49); without it, the static profile, and an unknown model
        // gets no row rather than a guess.
        let overdrive_here = view.overdrive_supported
            || view.overdrive.is_some()
            || (!view.can_change
                && match data.profile {
                    None => true,
                    Some(None) => false,
                    Some(Some(p)) => p.has_overdrive,
                });
        self.overdrive.root.set_visible(overdrive_here);
        let lock = state::overdrive_lock(view);
        self.overdrive_toggle.set_visible(view.overdrive.is_some());
        self.overdrive_toggle
            .set_active(view.overdrive.unwrap_or(false));
        self.overdrive_toggle
            .set_sensitive(lock.is_none() && view.overdrive.is_some());
        self.overdrive_toggle
            .set_tooltip_text(Some(strings::OVERDRIVE_TIP()));
        self.overdrive_unknown
            .root
            .set_visible(view.overdrive.is_none());
        self.overdrive
            .set_reason(lock.map(|l| strings::lock_line(&l)).as_deref());

        let adaptive = view.adaptive.as_ref();
        let rates = adaptive.and_then(|a| a.rates);
        self.adaptive
            .caption
            .set_text(&strings::adaptive_sub(rates));
        self.adaptive_toggle
            .set_active(adaptive.is_some_and(|a| a.on));
        self.adaptive_toggle
            .set_sensitive(adaptive.is_some_and(|a| a.can_switch));
        let line = adaptive.and_then(|a| a.line);
        let text = line.map(app_strings::adaptive_line);
        let locked = matches!(line, Some(AdaptiveLine::Locked(_)));
        let (reason, note) = if locked { (text, None) } else { (None, text) };
        self.adaptive.set_reason(reason.as_deref());
        self.adaptive.set_note(note.as_deref());

        let line = match (data.panel, data.sysfs_panel) {
            (Some(p), _) => strings::refresh_line(p.refresh_hz, p.width, p.height),
            (None, Some(SysfsPanel::On(Some((w, h))))) => strings::native_line(w, h),
            (None, Some(SysfsPanel::Off)) => strings::INTERNAL_OFF().to_owned(),
            (None, Some(SysfsPanel::Absent)) => strings::NO_INTERNAL().to_owned(),
            (None, Some(SysfsPanel::On(None)) | None) => app_strings::NO_VALUE.to_owned(),
        };
        self.refresh.caption.set_text(&line);
    }
}

/// "Open display settings ↗": the desktop's display panel (GNOME Settings, KDE System Settings).
fn display_settings_link() -> gtk::Button {
    let link = gtk::Button::new();
    link.add_css_class("gfx-link");
    pointer(&link);
    let content = hbox(6);
    let text = gtk::Label::new(Some(strings::OPEN_DISPLAY_SETTINGS()));
    content.append(&text);
    content.append(&path_icon(ICON_EXTERNAL, 16));
    link.set_child(Some(&content));
    link.connect_clicked(|b| {
        if !open_display_settings(b) {
            b.set_sensitive(false);
            b.set_tooltip_text(Some(strings::NO_DISPLAY_SETTINGS()));
        }
    });
    link
}

fn open_display_settings(widget: &gtk::Button) -> bool {
    let context = widget.display().app_launch_context();
    DISPLAY_SETTINGS_APPS.iter().any(|(program, args)| {
        glib::find_program_in_path(program).is_some()
            && gio::AppInfo::create_from_commandline(
                format!("{program} {args}"),
                None,
                gio::AppInfoCreateFlags::NONE,
            )
            .and_then(|app| app.launch(&[], Some(&context)))
            .inspect_err(|e| tracing::warn!("launching {program}: {e}"))
            .is_ok()
    })
}
