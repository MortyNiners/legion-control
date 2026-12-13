//! Game tools and the Add apps dialog.
//!
//! Game detection and the actions on game start (close apps, switch the thermal mode through the
//! daemon) run in the user session (`crate::games`), never in the root daemon. Page CSS:
//! `resources/style/pages/game-tools.css` (scoped under `.games-page`; the dialog under
//! `.mg-add-dialog`).
//!
//! * Detected games: running games first, then Steam / Lutris / Heroic, then the ones the user
//!   added from the running apps (removable). Five rows, then "+ N more".
//! * When a game starts: Performance, the Super-key lock (only where offered), Do Not Disturb
//!   (GNOME's notification banners). Each is undone when the last game closes, unless the user
//!   changed that setting meanwhile, and takes effect at once when switched during a game. Macros have
//!   their own page: the row shows their mode and leads there.
//! * GPU overclock ([`overclock`]): one card, not a page of its own.
//! * Close apps automatically: the apps picked in the Add apps dialog get SIGTERM when a game
//!   starts and are started again when it closes.
//! * Network priority is not offered: see docs/ROADMAP.md ("Not planned").

mod dialog;
mod overclock;
mod slider;
mod strings;
mod view;

use std::{cell::Cell, rc::Rc, time::Duration};

use adw::prelude::*;
use gtk::{gio, glib, pango::EllipsizeMode};
use legion_control_core::ThermalMode;

use self::{
    overclock::OverclockCard,
    view::{GameRow, Tag},
};
use super::{Navigate, PageId, page_box, scroller, title_block_with};
use crate::{
    data::{Controller, UiModel},
    games::{
        AppList, Service,
        model::{Action, AppRef},
    },
    macros::model::Mode,
    style::tokens,
    widgets::{
        common::{
            Badge, BadgeTone, Type, button, hbox, label, may_be_cut, pointer, vbox, wrapping,
        },
        flex::{CrossAlign, FlexWrap},
        icon::Icon,
        toggle::Toggle,
    },
};

/// Demo only: `LEGION_CONTROL_DEMO_DIALOG=add-apps` draws the Add apps dialog over the page
/// (also in `--screenshot game-tools --demo --width 640 --height 640`).
const DIALOG_ENV: &str = "LEGION_CONTROL_DEMO_DIALOG";
const DIALOG_ADD_APPS: &str = "add-apps";

/// Each column gets at least this much (the overclock sliders and the three-way choice fit in it),
/// else the second one goes below the first.
const COLUMN_MIN_WIDTH: i32 = 360;
/// `SHOW_OVERCLOCK` follows the card this long while the page fills in.
const FILL_IN: Duration = Duration::from_secs(2);
const ACTIONS: &str = "game-tools";

/// Action of the page that scrolls to the GPU overclock card.
pub const SHOW_OVERCLOCK: &str = "game-tools.show-overclock";

pub fn build(ctrl: &Controller, navigate: Navigate) -> (gtk::ScrolledWindow, gtk::Box) {
    let service = crate::games::service(ctrl);
    let macros = crate::macros::service(ctrl);
    let page = page_box();
    page.add_css_class("games-page");
    let subtitle = wrapping(PageId::GameTools.subtitle(), Type::Caption);
    page.append(&title_block_with(PageId::GameTools, &subtitle));

    // Two independent columns, so a short card (an empty game list) is followed directly by the
    // next card in its column instead of leaving a gap the height of the card beside it. The lists
    // are on the left, the controls on the right. One below the other: games,
    // close apps, overclock, actions.
    let games = GamesPanel::new();
    let actions = ActionsPanel::new();
    let overclock = OverclockCard::new(ctrl, &service);
    let close = CloseAppsPanel::new();
    let columns = FlexWrap::new(tokens::SPACE_6).align(CrossAlign::Start);
    for cards in [[&games.root, &close.root], [&overclock.root, &actions.root]] {
        let column = vbox(tokens::SPACE_6);
        for card in cards {
            column.append(card);
        }
        columns.push_flex(&column, Some(COLUMN_MIN_WIDTH), 1.0);
    }
    page.append(&columns);

    let p = Rc::new(Page {
        ctrl: ctrl.clone(),
        subtitle,
        service: service.clone(),
        macros: macros.clone(),
        games,
        actions,
        overclock,
        close,
        expanded: Cell::new(false),
    });
    p.connect(navigate);
    let refresh = |p: &Rc<Page>| {
        let weak = Rc::downgrade(p);
        move || {
            if let Some(p) = weak.upgrade() {
                p.update();
            }
        }
    };
    service.subscribe(refresh(&p));
    macros.subscribe(refresh(&p));
    p.update();
    // The controller's listener owns the page; `Controller::shutdown` releases it with the
    // window. Every other callback holds a weak reference.
    let owner = p.clone();
    ctrl.subscribe(move |m| owner.update_settings(m));

    let root = scroller(&page);
    let show = gio::SimpleAction::new("show-overclock", None);
    let (r, pg, card) = (
        root.downgrade(),
        page.downgrade(),
        p.overclock.root.downgrade(),
    );
    show.connect_activate(move |_, _| {
        if let (Some(root), Some(page), Some(card)) = (r.upgrade(), pg.upgrade(), card.upgrade()) {
            scroll_to(&root, &page, &card);
        }
    });
    let group = gio::SimpleActionGroup::new();
    group.add_action(&show);
    root.insert_action_group(ACTIONS, Some(&group));
    let demo = ctrl.with_model(|m| m.demo);
    if demo && std::env::var(DIALOG_ENV).is_ok_and(|v| v == DIALOG_ADD_APPS) {
        show_dialog_preview(&root, service);
    }
    (root, page)
}

/// Brings `card` into view, its top first. The page may not be on screen yet, and it grows when the
/// games and the service's answer arrive, so this follows the layout of its frames for a moment.
fn scroll_to(root: &gtk::ScrolledWindow, page: &gtk::Box, card: &gtk::Box) {
    let (page, card) = (page.downgrade(), card.downgrade());
    let place = move |adj: &gtk::Adjustment| {
        let (page, card) = (page.upgrade()?, card.upgrade()?);
        let b = card.compute_bounds(&page)?;
        let top = f64::from(b.y()) + f64::from(page.margin_top());
        if top + f64::from(b.height()) > adj.page_size() {
            adj.set_value(top - f64::from(tokens::SPACE_4));
        }
        Some(())
    };
    let follow = move |root: &gtk::ScrolledWindow| {
        let Some(clock) = root.frame_clock() else {
            return;
        };
        let (place, adj) = (place.clone(), root.vadjustment());
        // After the window's own layout; a new position is laid out again before the frame is drawn.
        let id = clock.connect_layout(move |_| {
            place(&adj);
        });
        glib::timeout_add_local_once(FILL_IN, move || clock.disconnect(id));
        root.queue_allocate();
    };
    if root.is_realized() {
        follow(root);
    } else {
        let waits = Cell::new(true);
        root.connect_realize(move |root| {
            if waits.replace(false) {
                follow(root);
            }
        });
    }
}

struct Page {
    ctrl: Controller,
    subtitle: gtk::Label,
    service: Rc<Service>,
    macros: Rc<crate::macros::Service>,
    games: GamesPanel,
    actions: ActionsPanel,
    overclock: Rc<OverclockCard>,
    close: CloseAppsPanel,
    expanded: Cell<bool>,
}

impl Page {
    fn connect(self: &Rc<Self>, navigate: Navigate) {
        let weak = Rc::downgrade(self);
        self.games.add.connect_clicked(move |b| {
            if let Some(p) = weak.upgrade() {
                dialog::present(b, p.service.clone(), AppList::Games);
            }
        });
        let weak = Rc::downgrade(self);
        self.close.add.connect_clicked(move |b| {
            if let Some(p) = weak.upgrade() {
                dialog::present(b, p.service.clone(), AppList::Close);
            }
        });
        let weak = Rc::downgrade(self);
        self.games.more.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.expanded.set(!p.expanded.get());
                p.update();
            }
        });
        let a = &self.actions;
        for (toggle, action) in [
            (&a.performance.toggle, Action::Performance),
            (&a.super_key.toggle, Action::SuperKey),
            (&a.dnd.toggle, Action::Dnd),
        ] {
            let weak = Rc::downgrade(self);
            toggle.connect_user_toggled(move |_, on| {
                if let Some(p) = weak.upgrade() {
                    p.service.set_action(action, on);
                }
            });
        }
        a.macros_change
            .connect_clicked(move |_| navigate(PageId::Macros));
    }

    fn update(self: &Rc<Self>) {
        let config = self.service.config();
        let (rows, hidden) = view::game_rows(
            &self.service.library(),
            &config.manual_games,
            &self.service.running(),
            self.expanded.get(),
        );
        self.games.fill(self, &rows);
        let more = if hidden > 0 {
            Some(strings::more(hidden))
        } else if self.expanded.get() && rows.len() > view::COLLAPSED_ROWS {
            Some(strings::SHOW_LESS().to_owned())
        } else {
            None
        };
        self.games.more.set_visible(more.is_some());
        self.games
            .more
            .set_label(more.as_deref().unwrap_or_default());
        self.close.fill(self, &config.close_apps);
        self.ctrl.with_model(|m| self.update_settings(m));
    }

    /// What the model has a part in: the actions and the overclock.
    fn update_settings(&self, m: &UiModel) {
        // No dedicated GPU: nothing to overclock.
        self.overclock.root.set_visible(m.device.has_dgpu);
        self.subtitle.set_text(if m.device.has_dgpu {
            PageId::GameTools.subtitle()
        } else {
            strings::SUB_NO_DGPU()
        });
        self.overclock.update(m, &self.service);
        let a = &self.actions;
        let acts = self.service.config().actions;
        a.performance
            .show(m.thermal_mode_selectable(ThermalMode::Performance) || m.demo);
        a.performance.toggle.set_active(acts.performance);
        a.super_key.show(m.caps.win_key_lock);
        a.super_key.toggle.set_active(acts.super_key);
        a.dnd.show(self.service.dnd_available());
        a.dnd.toggle.set_active(acts.dnd);
        a.macros.set_text(match self.macros.set().mode {
            Mode::On => strings::MACROS_ON(),
            Mode::Gaming => strings::MACROS_GAMING(),
            Mode::Off => strings::MACROS_OFF(),
        });
    }

    fn remove(&self, list: AppList, id: &str) {
        self.service.remove_app(list, id);
    }
}

/// The 32 px initial tile (`.ava`).
pub(super) fn avatar(name: &str) -> gtk::Label {
    let a = gtk::Label::new(Some(&crate::games::model::initial(name)));
    a.add_css_class("mg-ava");
    a.set_valign(gtk::Align::Center);
    a.set_xalign(0.5);
    a
}

fn panel_title(text: &str) -> gtk::Label {
    let t = wrapping(text, Type::Title);
    t.set_accessible_role(gtk::AccessibleRole::Heading);
    t
}

/// Title over a caption, with a button on the right (the panels' header row).
fn panel_head(title: &str, caption: &str, action: &str) -> (gtk::Box, gtk::Button) {
    let head = hbox(tokens::SPACE_3);
    let text = vbox(2);
    text.set_hexpand(true);
    text.append(&panel_title(title));
    text.append(&wrapping(caption, Type::Caption));
    head.append(&text);
    let b = button("", &[]);
    let content = hbox(8);
    content.append(&Icon::new("mg-plus", 16));
    content.append(&gtk::Label::new(Some(action)));
    b.set_child(Some(&content));
    head.append(&b);
    (head, b)
}

fn icon_button(aria: &str) -> gtk::Button {
    let b = gtk::Button::new();
    b.add_css_class("mg-icon-btn");
    b.set_child(Some(&Icon::new("x", 16)));
    b.set_valign(gtk::Align::Center);
    b.set_tooltip_text(Some(aria));
    b.update_property(&[gtk::accessible::Property::Label(aria)]);
    pointer(&b);
    b
}

fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

// ---------------------------------------------------------------------------------------------

struct GamesPanel {
    root: gtk::Box,
    add: gtk::Button,
    list: gtk::Box,
    more: gtk::Button,
    /// The rows on screen (`None` before the first fill).
    shown: std::cell::RefCell<Option<Vec<GameRow>>>,
}

impl GamesPanel {
    fn new() -> Self {
        let root = vbox(tokens::SPACE_3);
        root.add_css_class("panel");
        let (head, add) = panel_head(
            strings::DETECTED(),
            strings::DETECTED_SUB(),
            strings::ADD_GAME(),
        );
        root.append(&head);
        let list = vbox(0);
        list.add_css_class("mg-rows");
        root.append(&list);
        let more = gtk::Button::with_label("");
        more.add_css_class("mg-more");
        more.set_halign(gtk::Align::Start);
        pointer(&more);
        root.append(&more);
        Self {
            root,
            add,
            list,
            more,
            shown: Default::default(),
        }
    }

    fn fill(&self, page: &Rc<Page>, rows: &[GameRow]) {
        if self.shown.borrow().as_deref() == Some(rows) {
            return;
        }
        self.shown.replace(Some(rows.to_vec()));
        clear(&self.list);
        if rows.is_empty() {
            self.list
                .append(&wrapping(strings::NO_GAMES(), Type::Caption));
        }
        for r in rows {
            let row = hbox(tokens::SPACE_3);
            row.add_css_class("mg-row");
            row.append(&avatar(&r.name));
            let text = vbox(0);
            text.set_hexpand(true);
            let name = label(&r.name, Type::Label);
            may_be_cut(&name, EllipsizeMode::End);
            text.append(&name);
            let detail = label(&r.detail, Type::Caption);
            may_be_cut(&detail, EllipsizeMode::End);
            text.append(&detail);
            row.append(&text);
            let badge = match r.tag {
                Tag::Running => {
                    let b = Badge::with_dot(strings::RUNNING());
                    b.set_tone(BadgeTone::Positive);
                    b
                }
                Tag::Source(s) => Badge::new(s, BadgeTone::Neutral),
                Tag::Manual => Badge::new(strings::MANUAL(), BadgeTone::Neutral),
            };
            row.append(&badge.root);
            if let Some(id) = &r.removable {
                let x = icon_button(&strings::remove_aria(&r.name));
                let weak = Rc::downgrade(page);
                let id = id.clone();
                x.connect_clicked(move |_| {
                    if let Some(p) = weak.upgrade() {
                        p.remove(AppList::Games, &id);
                    }
                });
                row.append(&x);
            }
            self.list.append(&row);
        }
    }
}

/// A row of the actions card: title over caption, and a control at the end.
fn action_row(title: &str, sub: &str, control: &impl IsA<gtk::Widget>) -> (gtk::Box, gtk::Label) {
    let root = hbox(tokens::SPACE_4);
    root.add_css_class("mg-action-row");
    let text = vbox(0);
    text.set_hexpand(true);
    text.append(&wrapping(title, Type::Label));
    let caption = wrapping(sub, Type::Caption);
    text.append(&caption);
    root.append(&text);
    root.append(control);
    (root, caption)
}

struct SwitchRow {
    root: gtk::Box,
    toggle: Toggle,
}

impl SwitchRow {
    fn new(title: &str, sub: &str) -> Self {
        let toggle = Toggle::default();
        toggle.update_property(&[gtk::accessible::Property::Label(title)]);
        let (root, _) = action_row(title, sub, &toggle);
        Self { root, toggle }
    }

    fn show(&self, visible: bool) {
        self.root.set_visible(visible);
    }
}

struct ActionsPanel {
    root: gtk::Box,
    performance: SwitchRow,
    super_key: SwitchRow,
    dnd: SwitchRow,
    /// The mode of the Macros page.
    macros: gtk::Label,
    macros_change: gtk::Button,
}

impl ActionsPanel {
    fn new() -> Self {
        let root = vbox(tokens::SPACE_3);
        root.add_css_class("panel");
        let head = vbox(2);
        head.append(&panel_title(strings::WHEN_STARTS()));
        head.append(&wrapping(strings::WHEN_STARTS_SUB(), Type::Caption));
        root.append(&head);
        let rows = vbox(0);
        rows.add_css_class("mg-actions");
        let performance =
            SwitchRow::new(strings::ACT_PERFORMANCE(), strings::ACT_PERFORMANCE_SUB());
        let super_key = SwitchRow::new(strings::ACT_SUPER(), strings::ACT_SUPER_SUB());
        let dnd = SwitchRow::new(strings::ACT_DND(), strings::ACT_DND_SUB());
        for r in [&performance, &super_key, &dnd] {
            rows.append(&r.root);
        }
        let macros_change = button(strings::MACROS_CHANGE(), &[]);
        macros_change.set_tooltip_text(Some(strings::MACROS_CHANGE_TIP()));
        macros_change.update_property(&[gtk::accessible::Property::Label(
            strings::MACROS_CHANGE_TIP(),
        )]);
        let (row, macros) = action_row(strings::MACROS(), "", &macros_change);
        rows.append(&row);
        root.append(&rows);
        Self {
            root,
            performance,
            super_key,
            dnd,
            macros,
            macros_change,
        }
    }
}

struct CloseAppsPanel {
    root: gtk::Box,
    add: gtk::Button,
    list: gtk::Box,
    shown: std::cell::RefCell<Option<Vec<AppRef>>>,
}

impl CloseAppsPanel {
    fn new() -> Self {
        let root = vbox(tokens::SPACE_3);
        root.add_css_class("panel");
        let (head, add) = panel_head(
            strings::CLOSE_APPS(),
            strings::CLOSE_APPS_SUB(),
            strings::ADD(),
        );
        head.set_tooltip_text(Some(strings::CLOSE_APPS_REOPEN()));
        root.append(&head);
        let list = vbox(0);
        list.add_css_class("mg-rows");
        root.append(&list);
        Self {
            root,
            add,
            list,
            shown: Default::default(),
        }
    }

    fn fill(&self, page: &Rc<Page>, apps: &[AppRef]) {
        if self.shown.borrow().as_deref() == Some(apps) {
            return;
        }
        self.shown.replace(Some(apps.to_vec()));
        clear(&self.list);
        if apps.is_empty() {
            self.list
                .append(&wrapping(strings::NO_CLOSE_APPS(), Type::Caption));
        }
        for a in apps {
            let row = hbox(tokens::SPACE_3);
            row.add_css_class("mg-row");
            row.append(&avatar(&a.name));
            let text = vbox(0);
            text.set_hexpand(true);
            let name = label(&a.name, Type::Label);
            may_be_cut(&name, EllipsizeMode::End);
            text.append(&name);
            if !a.note.is_empty() {
                let note = label(&a.note, Type::Caption);
                may_be_cut(&note, EllipsizeMode::End);
                text.append(&note);
            }
            row.append(&text);
            let x = icon_button(&strings::remove_aria(&a.name));
            let weak = Rc::downgrade(page);
            let id = a.app_id.clone();
            x.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.remove(AppList::Close, &id);
                }
            });
            row.append(&x);
            self.list.append(&row);
        }
    }
}

/// Demo only: lays the Add apps dialog over the window content (see [`DIALOG_ENV`]), like the
/// Graphics page's GPU dialog preview: it hides the sidebar and covers the view.
fn show_dialog_preview(root: &gtk::ScrolledWindow, service: Rc<Service>) {
    let root = root.downgrade();
    glib::idle_add_local_once(move || {
        let Some(root) = root.upgrade() else { return };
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
        overlay.add_overlay(&dialog::preview(service));
    });
}
