//! Macros, adapted to the 82RG (numpad macros only, no M keys or Y key, at most 20 actions;
//! docs/DESIGN.md, section 6).
//!
//! The recording/playback engine runs in the user session (`crate::macros`), never in the root
//! daemon; this page only edits the macros through
//! [`crate::macros::Service`] and shows its state. Page CSS: `resources/style/pages/macros.css`
//! (scoped under `.macros-page`).
//!
//! * Header: title, caption and the input-service badge (running / off / waiting for a game /
//!   the problem, with details in its tooltip). A banner explains a problem. Keyboard access (a
//!   udev rule) is not installed by default: then a neutral banner says why and shows the command
//!   that sets it up, with Copy, and the one that removes it; once it is set up, a note at the
//!   bottom says what it allows and how to remove it.
//! * "Macros are": On / Only while a game runs / Off.
//! * Editor: the numpad (keys with a macro show their action count), the recording card
//!   (clock, progress, Start / Stop recording), the action table (remove single actions), the
//!   pause setting and the repeat stepper (1–10). "Delete macro…" asks first.
//!
//! `--demo` shows: macros only while a game runs, NUM 1/2/7 assigned, NUM 5 being
//! recorded at 00:06 with eight actions.

mod strings;
mod view;

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

use adw::prelude::*;
use gtk::{glib, pango::EllipsizeMode};

use self::view::{Card, Problem, Row, View};
use super::{Navigate, PageId, page_box, scroller};
use crate::{
    data::Controller,
    macros::{Install, Service, model::Mode},
    style::tokens,
    widgets::{
        common::{
            Badge, BadgeTone, Type, button, hbox, label, may_be_cut, pointer, vbox, wrapping,
        },
        flex::{CrossAlign, FlexWrap, Justify},
        icon::Icon,
    },
};

pub fn build(ctrl: &Controller, _navigate: Navigate) -> (gtk::ScrolledWindow, gtk::Box) {
    let service = crate::macros::service(ctrl);
    let page = page_box();
    page.add_css_class("macros-page");

    let selected = Cell::new(view::initial_selection(
        &service.set(),
        service.recording().as_ref(),
    ));

    // Header: title block and the service badge, bottom-aligned.
    let header = FlexWrap::new(tokens::SPACE_3)
        .justify(Justify::SpaceBetween)
        .align(CrossAlign::End);
    let titles = vbox(4);
    let title = wrapping(PageId::Macros.title(), Type::Display);
    title.set_accessible_role(gtk::AccessibleRole::Heading);
    titles.append(&title);
    titles.append(&wrapping(PageId::Macros.subtitle(), Type::Caption));
    header.push_flex(&titles, None, 0.0);
    let badge = Badge::with_dot(strings::BADGE_RUNNING());
    badge.root.set_valign(gtk::Align::End);
    header.push(&badge.root);
    page.append(&header);

    // The commands of keyboard access: the package's own, or install.sh's in the source folder.
    let install = Install::detect(&legion_control_core::read::Sysfs::from_env());
    let banner = ProblemBanner::new(install);
    page.append(&banner.root);

    let weak_service = Rc::downgrade(&service);
    let mode = ModePanel::new(move |i| {
        if let Some(s) = weak_service.upgrade() {
            s.set_mode(Mode::ALL[i]);
        }
    });
    page.append(&mode.root);

    let editor = Editor::new();
    page.append(&editor.root);

    let access_note = wrapping(&strings::access_note(install), Type::Caption);
    access_note.set_visible(false);
    page.append(&access_note);

    let p = Rc::new(Page {
        service: service.clone(),
        selected,
        badge,
        banner,
        mode,
        editor,
        access_note,
        shown_rows: RefCell::default(),
        timer: RefCell::default(),
    });
    p.connect();
    // Keyboard access may have been set up while the page was away.
    let weak_service = Rc::downgrade(&service);
    page.connect_map(move |_| {
        if let Some(s) = weak_service.upgrade() {
            s.check_access();
        }
    });
    let weak = Rc::downgrade(&p);
    service.subscribe(move || {
        if let Some(p) = weak.upgrade() {
            p.update();
        }
    });
    p.update();
    // The controller's listener owns the page; `Controller::shutdown` releases it with the
    // window. Every other callback holds a weak reference.
    ctrl.subscribe(move |_| {
        let _ = &p;
    });
    (scroller(&page), page)
}

struct Page {
    service: Rc<Service>,
    selected: Cell<u8>,
    badge: Badge,
    banner: ProblemBanner,
    mode: ModePanel,
    editor: Editor,
    /// What keyboard access allows and how to remove it, while it is set up.
    access_note: gtk::Label,
    /// What the action table shows, so it is rebuilt only when it changes.
    shown_rows: RefCell<Option<(Vec<Row>, bool, &'static str)>>,
    /// Ticks the recording clock.
    timer: RefCell<Option<glib::SourceId>>,
}

impl Page {
    fn view(&self) -> View {
        let set = self.service.set();
        let status = self.service.status();
        let recording = self.service.recording();
        view::derive(&view::Input {
            set: &set,
            status: &status,
            recording: recording.as_ref(),
            nothing_recorded: self.service.nothing_recorded(),
            game_running: self.service.game_running(),
            selected: self.selected.get(),
            rule_installed: self.service.rule_installed(),
        })
    }

    /// The editor acts on the key it shows (a recording's key while one runs).
    fn digit(&self) -> u8 {
        self.service
            .recording()
            .map_or(self.selected.get(), |r| r.digit)
    }

    fn connect(self: &Rc<Self>) {
        let e = &self.editor;
        for (digit, key) in &e.keys {
            let weak = Rc::downgrade(self);
            let digit = *digit;
            key.root.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    // Picking another key ends a recording (what was recorded is kept).
                    if p.service.recording().is_some_and(|r| r.digit != digit) {
                        p.service.stop_recording();
                    }
                    p.selected.set(digit);
                    p.update();
                }
            });
        }
        let weak = Rc::downgrade(self);
        e.start.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.service.start_recording(p.digit());
            }
        });
        let weak = Rc::downgrade(self);
        e.stop.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.service.stop_recording();
            }
        });
        let weak = Rc::downgrade(self);
        e.delete.connect_clicked(move |b| {
            if let Some(p) = weak.upgrade() {
                p.confirm_delete(b);
            }
        });
        let weak = Rc::downgrade(self);
        e.pauses.connect_changed(move |i| {
            if let Some(p) = weak.upgrade() {
                p.service.set_keep_pauses(p.digit(), i == 0);
            }
        });
        for (button, delta) in [(&e.less, -1i8), (&e.more, 1)] {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    let d = p.digit();
                    let now = p.service.set().slot(d).map_or(1, |m| m.repeat);
                    p.service.set_repeat(d, now.saturating_add_signed(delta));
                }
            });
        }
    }

    fn confirm_delete(self: &Rc<Self>, parent: &gtk::Button) {
        let digit = self.digit();
        let n = self.service.set().action_count(digit);
        let dialog = adw::AlertDialog::new(
            Some(&strings::delete_heading(digit)),
            Some(&strings::delete_body(n)),
        );
        dialog.add_responses(&[
            ("cancel", strings::CANCEL()),
            ("delete", strings::DELETE_CONFIRM()),
        ]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(Some("delete"), move |_, _| {
            if let Some(p) = weak.upgrade() {
                p.service.cancel_recording();
                p.service.delete(digit);
            }
        });
        dialog.present(Some(parent));
    }

    fn update(self: &Rc<Self>) {
        let v = self.view();
        self.badge.set_text(v.badge.text);
        self.badge.set_tone(v.badge.tone);
        self.badge.root.set_tooltip_text(v.badge.tip.as_deref());
        self.banner.update(v.problem);
        self.access_note.set_visible(v.access_note);
        self.mode.seg.set_selected(Some(view::mode_index(v.mode)));
        self.update_editor(&v);
        self.ensure_timer(matches!(v.card, Card::Recording { .. }));
    }

    fn update_editor(self: &Rc<Self>, v: &View) {
        let e = &self.editor;
        for (key, k) in e.keys.iter().map(|(_, w)| w).zip(&v.keys) {
            key.update(k);
        }
        e.title.set_text(&v.title);
        e.delete.set_sensitive(v.can_delete);
        match &v.card {
            Card::Idle { blocked } => {
                e.idle.set_visible(true);
                e.recording.set_visible(false);
                e.start.set_sensitive(blocked.is_none());
                e.start.set_tooltip_text(*blocked);
            }
            Card::Recording { clock, caption } => {
                e.idle.set_visible(false);
                e.recording.set_visible(true);
                e.clock.set_text(clock);
                e.progress.set_text(caption);
            }
        }
        let rows = (v.rows.clone(), v.removable, v.empty);
        if self.shown_rows.borrow().as_ref() != Some(&rows) {
            self.fill_table(&v.rows, v.removable, v.empty);
            self.shown_rows.replace(Some(rows));
        }
        e.pauses
            .set_selected(Some(if v.keep_pauses { 0 } else { 1 }));
        e.pauses.set_sensitive(v.editable);
        e.repeat.set_text(&strings::repeat_value(v.repeat));
        e.less.set_sensitive(v.can_less);
        e.more.set_sensitive(v.can_more);
    }

    fn fill_table(self: &Rc<Self>, rows: &[Row], removable: bool, empty: &str) {
        let body = &self.editor.body;
        while let Some(child) = body.first_child() {
            body.remove(&child);
        }
        if rows.is_empty() {
            let empty = wrapping(empty, Type::Caption);
            empty.add_css_class("mg-empty-row");
            body.append(&empty);
            return;
        }
        for row in rows {
            let r = hbox(0);
            r.add_css_class("mg-tr");
            let n = label(&row.n.to_string(), Type::Caption);
            n.add_css_class("mg-col-n");
            r.append(&n);

            let action = hbox(8);
            action.add_css_class("mg-col-action");
            action.set_hexpand(true);
            action.append(&Badge::new(row.kind, BadgeTone::Neutral).root);
            let key = label(&row.key, Type::Code);
            key.add_css_class("ink");
            action.append(&key);
            r.append(&action);

            let ms = gtk::Label::new(Some(&row.ms));
            ms.add_css_class("mg-col-ms");
            ms.add_css_class("numeric");
            ms.set_xalign(1.0);
            r.append(&ms);

            let remove = gtk::Button::new();
            remove.add_css_class("mg-icon-btn");
            remove.set_child(Some(&Icon::new("x", 16)));
            remove.set_tooltip_text(Some(&row.aria));
            remove.update_property(&[gtk::accessible::Property::Label(&row.aria)]);
            remove.set_valign(gtk::Align::Center);
            remove.set_sensitive(removable);
            pointer(&remove);
            let weak = Rc::downgrade(self);
            let index = row.n - 1;
            remove.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.service.remove_action(p.digit(), index);
                }
            });
            let cell = hbox(0);
            cell.add_css_class("mg-col-x");
            cell.append(&remove);
            r.append(&cell);
            body.append(&r);
        }
    }

    /// Ticks the clock twice a second while a recording runs.
    fn ensure_timer(self: &Rc<Self>, recording: bool) {
        if !recording || self.timer.borrow().is_some() {
            return;
        }
        let weak: Weak<Self> = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(500), move || {
            let Some(p) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            match p.service.recording() {
                Some(r) => {
                    p.editor
                        .clock
                        .set_text(&strings::clock(r.elapsed().as_secs()));
                    glib::ControlFlow::Continue
                }
                None => {
                    p.timer.replace(None);
                    glib::ControlFlow::Break
                }
            }
        });
        self.timer.replace(Some(id));
    }
}

// ---------------------------------------------------------------------------------------------
// Segmented control

type SegHandler = Box<dyn Fn(usize)>;

/// `.seg` with segments that keep their whole label (CSS `white-space: nowrap`): each segment's
/// basis is the larger of 96 px and its text, as min-content works in CSS.
#[derive(Clone)]
struct Seg {
    root: FlexWrap,
    buttons: Rc<Vec<gtk::ToggleButton>>,
    updating: Rc<Cell<bool>>,
    handler: Rc<RefCell<Option<SegHandler>>>,
}

impl Seg {
    fn new(labels: &[&str], accessible: &str) -> Self {
        let root = FlexWrap::new(2);
        root.add_css_class("seg");
        root.set_accessible_role(gtk::AccessibleRole::Group);
        root.update_property(&[gtk::accessible::Property::Label(accessible)]);
        let updating = Rc::new(Cell::new(false));
        let handler: Rc<RefCell<Option<SegHandler>>> = Rc::default();
        let mut buttons: Vec<gtk::ToggleButton> = Vec::new();
        for (index, text) in labels.iter().enumerate() {
            let b = gtk::ToggleButton::with_label(text);
            b.add_css_class("seg-btn");
            pointer(&b);
            if let Some(first) = buttons.first() {
                b.set_group(Some(first));
            }
            let (u, h) = (updating.clone(), handler.clone());
            b.connect_toggled(move |b| {
                if b.is_active()
                    && !u.get()
                    && let Some(h) = h.borrow().as_ref()
                {
                    h(index);
                }
            });
            root.push_flex(&b, Some(96), 1.0);
            buttons.push(b);
        }
        Self {
            root,
            buttons: Rc::new(buttons),
            updating,
            handler,
        }
    }

    fn connect_changed(&self, f: impl Fn(usize) + 'static) {
        self.handler.replace(Some(Box::new(f)));
    }

    fn set_selected(&self, index: Option<usize>) {
        self.updating.set(true);
        for (i, b) in self.buttons.iter().enumerate() {
            b.set_active(Some(i) == index);
        }
        self.updating.set(false);
    }

    fn set_sensitive(&self, on: bool) {
        for b in self.buttons.iter() {
            b.set_sensitive(on);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Panels

struct ProblemBanner {
    root: FlexWrap,
    icon: Icon,
    title: gtk::Label,
    body: gtk::Label,
    /// The command that sets up keyboard access, with Copy, and how to undo it.
    set_up: gtk::Box,
    install: Install,
}

impl ProblemBanner {
    fn new(install: Install) -> Self {
        let root = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        root.add_css_class("banner");
        root.set_accessible_role(gtk::AccessibleRole::Alert);
        root.set_visible(false);
        let icon = Icon::new("warning", 20);
        root.push(&icon);
        let text = vbox(2);
        let title = wrapping("", Type::Label);
        text.append(&title);
        let body = wrapping("", Type::Caption);
        body.remove_css_class("muted");
        text.append(&body);
        let set_up = set_up_command(install);
        set_up.set_visible(false);
        text.append(&set_up);
        root.push_flex(&text, Some(240), 1.0);
        Self {
            root,
            icon,
            title,
            body,
            set_up,
            install,
        }
    }

    fn update(&self, problem: Option<Problem>) {
        self.root.set_visible(problem.is_some());
        let Some(problem) = problem else { return };
        // (The role stays Alert: GTK refuses a new one once a screen reader has seen the widget.)
        self.set_up.set_visible(problem == Problem::NotSetUp);
        let (tone, icon, title, body) = match problem {
            Problem::NotSetUp => (
                "neutral",
                "keyboard",
                strings::SET_UP_TITLE(),
                strings::set_up_body(self.install),
            ),
            Problem::NoAccess => (
                "neg",
                "circle-x",
                strings::NO_ACCESS_TITLE(),
                strings::NO_ACCESS_BODY(),
            ),
            Problem::NoKeyboard => (
                "warn",
                "warning",
                strings::NO_KEYBOARD_TITLE(),
                strings::NO_KEYBOARD_BODY(),
            ),
            Problem::Stopped => (
                "warn",
                "warning",
                strings::STOPPED_TITLE(),
                strings::STOPPED_BODY(),
            ),
        };
        for t in ["neg", "warn", "neutral"] {
            self.root.remove_css_class(t);
        }
        self.root.add_css_class(tone);
        self.icon.set_icon(icon);
        self.title.set_text(title);
        self.body.set_text(body);
    }
}

/// The command that sets up keyboard access, to select or copy, and the one that removes it.
fn set_up_command(install: Install) -> gtk::Box {
    let root = vbox(tokens::SPACE_2);
    root.set_margin_top(tokens::SPACE_2);
    let row = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
    let command = wrapping(install.set_up_command(), Type::Code);
    command.set_selectable(true);
    row.push_flex(&command, Some(200), 1.0);
    let copy = button(strings::COPY(), &[]);
    copy.connect_clicked(move |b| {
        b.clipboard().set_text(install.set_up_command());
        b.set_label(strings::COPIED());
        let weak = b.downgrade();
        glib::timeout_add_local_once(Duration::from_millis(2500), move || {
            if let Some(b) = weak.upgrade() {
                b.set_label(strings::COPY());
            }
        });
    });
    row.push(&copy);
    root.append(&row);
    let undo = wrapping(&strings::undo_note(install.undo_command()), Type::Caption);
    undo.remove_css_class("muted");
    root.append(&undo);
    root
}

struct ModePanel {
    root: FlexWrap,
    seg: Seg,
}

impl ModePanel {
    fn new(on_pick: impl Fn(usize) + 'static) -> Self {
        let root = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        root.add_css_class("panel");
        let text = vbox(0);
        let l = wrapping(strings::MODE_LABEL(), Type::Label);
        text.append(&l);
        text.append(&wrapping(strings::MODE_SUB(), Type::Caption));
        root.push_flex(&text, Some(240), 1.0);
        let seg = Seg::new(
            &[
                strings::MODE_ON(),
                strings::MODE_GAMING(),
                strings::MODE_OFF(),
            ],
            strings::MODE_LABEL(),
        );
        seg.root.set_tooltip_text(Some(strings::NUMLOCK_NOTE()));
        seg.connect_changed(on_pick);
        root.push_flex(&seg.root, Some(420), 0.0);
        Self { root, seg }
    }
}

/// One numpad key of the picker (`.np`): "NUM 7" over its action count.
struct KeyButton {
    root: gtk::Button,
    count: gtk::Label,
}

impl KeyButton {
    fn new(digit: u8) -> Self {
        let root = gtk::Button::new();
        root.add_css_class("mg-np");
        pointer(&root);
        let content = vbox(2);
        content.set_valign(gtk::Align::Center);
        content.set_halign(gtk::Align::Center);
        let name = gtk::Label::new(Some(&strings::key_label(digit)));
        name.add_css_class("mg-np-name");
        content.append(&name);
        let count = gtk::Label::new(None);
        may_be_cut(&count, EllipsizeMode::End);
        count.add_css_class("mg-np-count");
        count.add_css_class("muted");
        content.append(&count);
        root.set_child(Some(&content));
        Self { root, count }
    }

    fn update(&self, k: &view::Key) {
        self.count.set_visible(k.count.is_some());
        self.count.set_text(k.count.as_deref().unwrap_or_default());
        if k.selected {
            self.root.add_css_class("selected");
        } else {
            self.root.remove_css_class("selected");
        }
        self.root
            .update_property(&[gtk::accessible::Property::Label(&k.aria)]);
        self.root
            .update_state(&[gtk::accessible::State::Pressed(if k.selected {
                gtk::AccessibleTristate::True
            } else {
                gtk::AccessibleTristate::False
            })]);
    }
}

struct Editor {
    root: FlexWrap,
    keys: Vec<(u8, KeyButton)>,
    title: gtk::Label,
    delete: gtk::Button,
    idle: FlexWrap,
    start: gtk::Button,
    recording: FlexWrap,
    clock: gtk::Label,
    progress: gtk::Label,
    stop: gtk::Button,
    body: gtk::Box,
    pauses: Seg,
    repeat: gtk::Label,
    less: gtk::Button,
    more: gtk::Button,
}

impl Editor {
    fn new() -> Self {
        let root = FlexWrap::new(tokens::SPACE_6).align(CrossAlign::Start);
        root.add_css_class("panel");

        // ---- left: the numpad ----
        let left = vbox(tokens::SPACE_3);
        let h = wrapping(strings::PICK_A_KEY(), Type::Heading);
        h.set_accessible_role(gtk::AccessibleRole::Heading);
        left.append(&h);
        let grid = gtk::Grid::new();
        grid.set_column_homogeneous(true);
        grid.set_row_spacing(8);
        grid.set_column_spacing(8);
        grid.set_accessible_role(gtk::AccessibleRole::Group);
        grid.update_property(&[gtk::accessible::Property::Label(strings::KEYPAD_LABEL())]);
        let mut keys = Vec::new();
        for (i, &d) in view::KEYPAD.iter().enumerate() {
            let key = KeyButton::new(d);
            let (col, row) = ((i % 3) as i32, (i / 3) as i32);
            let width = if d == 0 { 3 } else { 1 };
            grid.attach(&key.root, col, row, width, 1);
            keys.push((d, key));
        }
        left.append(&grid);
        left.append(&wrapping(strings::KEYPAD_NOTE(), Type::Caption));
        root.push_flex(&left, Some(260), 1.0);

        // ---- right: the selected key ----
        let right = vbox(tokens::SPACE_4);
        let head = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        let title = wrapping("", Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        head.push_flex(&title, Some(130), 1.0);
        let delete = button("", &["mg-delete"]);
        let content = hbox(8);
        content.append(&Icon::new("mg-trash", 16));
        content.append(&gtk::Label::new(Some(strings::DELETE())));
        delete.set_child(Some(&content));
        head.push(&delete);
        right.append(&head);

        // The recording card: idle or recording.
        let card = vbox(0);
        card.add_css_class("card");
        card.add_css_class("mg-rec-card");
        let idle = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        let idle_text = vbox(0);
        idle_text.append(&wrapping(strings::READY(), Type::Label));
        idle_text.append(&wrapping(strings::READY_SUB(), Type::Caption));
        idle.push_flex(&idle_text, Some(240), 1.0);
        let start = button("", &["mg-primary", "mg-lg"]);
        let content = hbox(8);
        let dot = hbox(0);
        dot.add_css_class("mg-start-dot");
        dot.set_valign(gtk::Align::Center);
        content.append(&dot);
        content.append(&gtk::Label::new(Some(strings::START_RECORDING())));
        start.set_child(Some(&content));
        idle.push(&start);
        card.append(&idle);

        let recording = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        recording.set_visible(false);
        let status = hbox(tokens::SPACE_3);
        status.set_accessible_role(gtk::AccessibleRole::Status);
        let blink = hbox(0);
        blink.add_css_class("mg-rec-dot");
        blink.set_valign(gtk::Align::Center);
        status.append(&blink);
        let rec_text = vbox(0);
        let clock = label("", Type::Metric);
        rec_text.append(&clock);
        let progress = wrapping("", Type::Caption);
        rec_text.append(&progress);
        status.append(&rec_text);
        recording.push_flex(&status, Some(240), 1.0);
        let stop = button("", &["mg-lg"]);
        let content = hbox(8);
        let square = hbox(0);
        square.add_css_class("mg-stop-square");
        square.set_valign(gtk::Align::Center);
        content.append(&square);
        content.append(&gtk::Label::new(Some(strings::STOP_RECORDING())));
        stop.set_child(Some(&content));
        recording.push(&stop);
        card.append(&recording);
        right.append(&card);

        // The action table; it scrolls sideways when the column is too narrow (overflow-x).
        let table = vbox(0);
        table.set_hexpand(true);
        let th = hbox(0);
        th.add_css_class("mg-th");
        let n = label(strings::COL_NUMBER, Type::Caption);
        n.add_css_class("mg-col-n");
        th.append(&n);
        // The titles wrap before the remove buttons leave a narrow window.
        let a = wrapping(strings::COL_ACTION(), Type::Caption);
        a.add_css_class("mg-col-action");
        a.set_hexpand(true);
        th.append(&a);
        let ms = wrapping(strings::COL_INTERVAL(), Type::Caption);
        ms.add_css_class("mg-col-ms");
        ms.set_xalign(1.0);
        th.append(&ms);
        let x = hbox(0);
        x.add_css_class("mg-col-x");
        th.append(&x);
        table.append(&th);
        let body = vbox(0);
        table.append(&body);
        let frame = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .propagate_natural_width(true)
            .child(&table)
            .build();
        frame.add_css_class("mg-table");
        right.append(&frame);

        // Pauses and repeat.
        let options = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        let pauses = Seg::new(
            &[strings::KEEP_PAUSES(), strings::IGNORE_PAUSES()],
            strings::PAUSES_LABEL(),
        );
        options.push_flex(&pauses.root, Some(280), 1.0);
        let stepper = hbox(8);
        let rl = label(strings::REPEAT(), Type::Label);
        stepper.append(&rl);
        let less = step_button("−", strings::FEWER());
        stepper.append(&less);
        let repeat = gtk::Label::new(Some("1×"));
        repeat.add_css_class("t-metric");
        repeat.add_css_class("mg-repeat");
        repeat.set_width_chars(3);
        repeat.set_xalign(0.5);
        stepper.append(&repeat);
        let more = step_button("+", strings::MORE());
        stepper.append(&more);
        options.push(&stepper);
        right.append(&options);

        root.push_flex(&right, Some(480), 3.0);

        Self {
            root,
            keys,
            title,
            delete,
            idle,
            start,
            recording,
            clock,
            progress,
            stop,
            body,
            pauses,
            repeat,
            less,
            more,
        }
    }
}

fn step_button(text: &str, aria: &str) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.add_css_class("mg-step");
    b.set_valign(gtk::Align::Center);
    b.set_tooltip_text(Some(aria));
    b.update_property(&[gtk::accessible::Property::Label(aria)]);
    pointer(&b);
    b
}
