//! The Add apps dialog: the desktop apps running now, a search field,
//! checkboxes, "N selected", Cancel and "Add N apps". It fills either the list of apps to close
//! when a game starts or the user's own games ("Add game").
//!
//! In the app the content sits in an `adw::Dialog`. The screenshot mode has no dialog host, so
//! [`preview`] puts the same content on a dimmed stage instead (demo only,
//! `LEGION_CONTROL_DEMO_DIALOG=add-apps`), with three demo apps ticked.

use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

use adw::prelude::*;

use super::{strings, view};
use crate::{
    games::{AppList, Service, model::RunningApp},
    widgets::{
        common::{Type, button, hbox, label, pointer, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
        icon::Icon,
    },
};

/// The dialog's width (border-box).
const WIDTH: i32 = 520;
const LIST_MAX_HEIGHT: i32 = 300;

/// Opens the modal dialog over the window that contains `parent`.
pub fn present(parent: &impl IsA<gtk::Widget>, service: Rc<Service>, list: AppList) {
    let dialog = adw::Dialog::builder()
        .title(title(list))
        .content_width(WIDTH)
        .build();
    dialog.add_css_class("mg-add-dialog");
    let weak = dialog.downgrade();
    let picker = Picker::new(service, list, &[], move || {
        if let Some(d) = weak.upgrade() {
            d.close();
        }
    });
    dialog.set_child(Some(&picker.root));
    dialog.set_focus(Some(&picker.search));
    dialog.present(Some(parent));
}

/// The dialog on a dimmed full-size stage, for screenshots (see the module docs).
pub fn preview(service: Rc<Service>) -> gtk::Widget {
    let stage = vbox(0);
    stage.add_css_class("mg-dialog-stage");
    let picker = Picker::new(
        service,
        AppList::Close,
        &[
            "com.discordapp.Discord",
            "com.slack.Slack",
            "org.chromium.Chromium",
        ],
        || {},
    );
    picker.root.add_css_class("mg-dialog-card");
    picker.root.add_css_class("shadow-pop");
    let clamp = adw::Clamp::builder()
        .maximum_size(WIDTH)
        .tightening_threshold(WIDTH)
        .child(&picker.root)
        .valign(gtk::Align::Center)
        .vexpand(true)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(24)
        .margin_end(24)
        .build();
    stage.append(&clamp);
    stage.upcast()
}

fn title(list: AppList) -> &'static str {
    match list {
        AppList::Close => strings::DIALOG_CLOSE_TITLE(),
        AppList::Games => strings::DIALOG_GAMES_TITLE(),
    }
}

struct Item {
    app: RunningApp,
    root: gtk::Button,
}

struct Picker {
    root: gtk::Box,
    search: gtk::Entry,
}

struct State {
    service: Rc<Service>,
    list: AppList,
    items: RefCell<Vec<Item>>,
    selected: RefCell<BTreeSet<String>>,
    rows: gtk::Box,
    note: gtk::Label,
    count: gtk::Label,
    add: gtk::Button,
}

impl Picker {
    fn new(
        service: Rc<Service>,
        list: AppList,
        preselect: &[&str],
        on_close: impl Fn() + 'static,
    ) -> Self {
        let root = vbox(16);
        root.add_css_class("mg-dialog");

        let head = vbox(4);
        let t = wrapping(title(list), Type::Title);
        t.set_accessible_role(gtk::AccessibleRole::Heading);
        head.append(&t);
        head.append(&wrapping(
            match list {
                AppList::Close => strings::DIALOG_CLOSE_SUB(),
                AppList::Games => strings::DIALOG_GAMES_SUB(),
            },
            Type::Caption,
        ));
        root.append(&head);

        let search = gtk::Entry::new();
        search.add_css_class("mg-search");
        search.set_placeholder_text(Some(strings::SEARCH()));
        search.update_property(&[gtk::accessible::Property::Label(strings::SEARCH())]);
        let field = gtk::Overlay::new();
        field.set_child(Some(&search));
        let icon = Icon::new("mg-search", 16);
        icon.add_css_class("muted");
        icon.set_halign(gtk::Align::Start);
        icon.set_valign(gtk::Align::Center);
        icon.set_margin_start(12);
        icon.set_can_target(false);
        field.add_overlay(&icon);
        root.append(&field);

        let rows = vbox(2);
        rows.set_accessible_role(gtk::AccessibleRole::Group);
        rows.update_property(&[gtk::accessible::Property::Label(strings::RUNNING_APPS())]);
        let note = wrapping(strings::LOADING(), Type::Caption);
        note.add_css_class("mg-dialog-note");
        rows.append(&note);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(LIST_MAX_HEIGHT)
            .propagate_natural_height(true)
            .child(&rows)
            .build();
        root.append(&scroller);

        // In a narrow window the count goes above the buttons.
        let footer = FlexWrap::new(8).align(CrossAlign::Center);
        footer.add_css_class("mg-dialog-footer");
        let games = list == AppList::Games;
        let count = label(&strings::selected(0, games), Type::Caption);
        footer.push_flex(&count, None, 1.0);
        let buttons = FlexWrap::new(8);
        buttons.set_halign(gtk::Align::End);
        let cancel = button(strings::CANCEL(), &[]);
        buttons.push(&cancel);
        let add = button(&strings::add_button(0, games), &["mg-primary"]);
        add.set_sensitive(false);
        buttons.push(&add);
        footer.push_flex(&buttons, None, 1.0);
        root.append(&footer);

        let state = Rc::new(State {
            service: service.clone(),
            list,
            items: RefCell::default(),
            selected: RefCell::new(preselect.iter().map(|s| (*s).to_owned()).collect()),
            rows,
            note,
            count,
            add: add.clone(),
        });
        let on_close = Rc::new(on_close);
        let close = on_close.clone();
        cancel.connect_clicked(move |_| close());
        let s = state.clone();
        add.connect_clicked(move |_| {
            s.commit();
            on_close();
        });
        let s = state.clone();
        search.connect_changed(move |e| s.filter(&e.text()));

        let weak = Rc::downgrade(&state);
        service.running_apps(move |apps| {
            if let Some(s) = weak.upgrade() {
                s.fill(apps);
            }
        });
        Self { root, search }
    }
}

impl State {
    fn taken(&self) -> Vec<crate::games::model::AppRef> {
        let c = self.service.config();
        match self.list {
            AppList::Close => c.close_apps,
            AppList::Games => c.manual_games,
        }
    }

    fn fill(self: &Rc<Self>, apps: Vec<RunningApp>) {
        let apps = view::pickable(&apps, &self.taken());
        self.note.set_text(if apps.is_empty() {
            strings::NO_APPS()
        } else {
            strings::NO_MATCH()
        });
        self.note.set_visible(apps.is_empty());
        let mut items = Vec::new();
        for app in apps {
            let root = gtk::Button::builder()
                .accessible_role(gtk::AccessibleRole::Checkbox)
                .build();
            root.add_css_class("mg-it");
            pointer(&root);
            let content = hbox(12);
            let cb = hbox(0);
            cb.add_css_class("mg-cb");
            cb.set_valign(gtk::Align::Center);
            cb.set_hexpand(false);
            let tick = Icon::new("check", 12);
            tick.set_stroke_width(2.5);
            tick.set_hexpand(true);
            tick.set_halign(gtk::Align::Center);
            tick.set_valign(gtk::Align::Center);
            cb.append(&tick);
            content.append(&cb);
            content.append(&super::avatar(&app.name));
            let text = vbox(0);
            text.set_hexpand(true);
            text.append(&label(&app.name, Type::Label));
            if let Some(bytes) = app.memory_bytes {
                text.append(&label(&strings::memory(bytes), Type::Caption));
            }
            content.append(&text);
            root.set_child(Some(&content));
            root.update_property(&[gtk::accessible::Property::Label(&app.name)]);
            let weak = Rc::downgrade(self);
            let id = app.app_id.clone();
            root.connect_clicked(move |_| {
                if let Some(s) = weak.upgrade() {
                    s.toggle(&id);
                }
            });
            self.rows.append(&root);
            items.push(Item { app, root });
        }
        self.items.replace(items);
        self.sync();
    }

    fn toggle(&self, id: &str) {
        {
            let mut sel = self.selected.borrow_mut();
            if !sel.remove(id) {
                sel.insert(id.to_owned());
            }
        }
        self.sync();
    }

    fn filter(&self, query: &str) {
        let mut any = false;
        for item in self.items.borrow().iter() {
            let show = view::matches(&item.app, query);
            item.root.set_visible(show);
            any |= show;
        }
        let empty = self.items.borrow().is_empty();
        self.note.set_visible(empty || !any);
    }

    /// Ticks, the count and the Add button from the selection (only apps in the list count).
    fn sync(&self) {
        let sel = self.selected.borrow();
        let mut n = 0;
        for item in self.items.borrow().iter() {
            let on = sel.contains(&item.app.app_id);
            n += usize::from(on);
            if on {
                item.root.add_css_class("checked");
            } else {
                item.root.remove_css_class("checked");
            }
            item.root
                .update_state(&[gtk::accessible::State::Checked(if on {
                    gtk::AccessibleTristate::True
                } else {
                    gtk::AccessibleTristate::False
                })]);
        }
        let games = self.list == AppList::Games;
        self.count.set_text(&strings::selected(n, games));
        self.add.set_label(&strings::add_button(n, games));
        self.add.set_sensitive(n > 0);
    }

    fn commit(&self) {
        let sel = self.selected.borrow();
        let picked = self
            .items
            .borrow()
            .iter()
            .filter(|i| sel.contains(&i.app.app_id))
            .map(|i| view::to_ref(&i.app))
            .collect();
        self.service.add_apps(self.list, picked);
    }
}
