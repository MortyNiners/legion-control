//! The window's keyboard shortcuts, and the list of them (Ctrl+?).
//!
//! * Alt+1 … Alt+9: the sidebar's pages in their order, as the tabs of GNOME's Console and Web.
//! * Ctrl+,: Settings, as in GNOME's apps. Ctrl+?: this list (also a row of the Settings page).
//!   Ctrl+Q: quit (`app.quit`, the tray module's).
//! * Ctrl+Z: "Undo" of the newest message that offers it ([`undo_controller`]).
//!
//! The first ones are the application's accelerators of `app.show-page`, `app.shortcuts` and
//! `app.quit` ([`accels`]), so they work wherever the window has the focus; the actions are the tray
//! module's, which owns the window. Ctrl+Z is the window's, in the bubble phase: a text field that
//! has typing to undo takes it first, and without an offer the key goes on. The list is libadwaita's
//! `AdwShortcutsDialog` (1.8 and newer), made at run time with GtkBuilder, so that the app still
//! builds and runs with libadwaita 1.6, where a plain dialog shows the same lines ([`present`]). Its
//! texts are in the app's language.
//!
//! Translators: The list of keyboard shortcuts (Ctrl+?)

use adw::prelude::*;
use gtk::glib;

use crate::{
    data::Controller,
    i18n::{texts, tr},
    pages::PageId,
    style::tokens,
    widgets::common::{Type, hbox, label, vbox, wrapping},
};

/// `app.show-page`, with a page's ID ([`PageId::id`]).
pub const PAGE_ACTION: &str = "show-page";
/// `app.shortcuts`: the list.
pub const DIALOG_ACTION: &str = "shortcuts";
const QUIT_ACTION: &str = "app.quit";
const QUIT_ACCEL: &str = "<Control>q";
const SETTINGS_ACCEL: &str = "<Control>comma";
pub const DIALOG_ACCEL: &str = "<Control>question";
const UNDO_ACCEL: &str = "<Control>z";
/// The first version with `AdwShortcutsDialog`.
const DIALOG_SINCE: (u32, u32) = (1, 8);

texts! {
    /// Title of the window that lists the keyboard shortcuts.
    pub const TITLE: &str = "Keyboard shortcuts";
    /// Heading in that list, over the names of the app's pages.
    const PAGES: &str = "shortcuts" | "Pages";
    /// Heading in that list, over Settings, this list and Quit.
    const GENERAL: &str = "shortcuts" | "General";
}

/// One line of the list: what it does, and its key (GTK's notation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub title: &'static str,
    pub accel: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub title: &'static str,
    pub items: Vec<Item>,
}

/// Alt+1 … Alt+9 for the sidebar's pages, in its order.
fn page_accel(index: usize) -> Option<String> {
    (index < 9).then(|| format!("<Alt>{}", index + 1))
}

/// The detailed action that shows `page`.
pub fn page_action(page: PageId) -> String {
    format!("app.{PAGE_ACTION}::{}", page.id())
}

/// Every accelerator, by the detailed name of its action.
pub fn accels() -> Vec<(String, Vec<String>)> {
    let pages = PageId::ALL.into_iter().enumerate().map(|(i, page)| {
        let mut accels: Vec<String> = page_accel(i).into_iter().collect();
        if page == PageId::Settings {
            accels.push(SETTINGS_ACCEL.to_owned());
        }
        (page_action(page), accels)
    });
    let rest = [
        (
            format!("app.{DIALOG_ACTION}"),
            vec![DIALOG_ACCEL.to_owned()],
        ),
        (QUIT_ACTION.to_owned(), vec![QUIT_ACCEL.to_owned()]),
    ];
    pages.chain(rest).collect()
}

/// Sets them on the application.
pub fn install(app: &adw::Application) {
    for (action, accels) in accels() {
        let accels: Vec<&str> = accels.iter().map(String::as_str).collect();
        app.set_accels_for_action(&action, &accels);
    }
}

/// Ctrl+Z for the window's content: "Undo" of the newest message that offers it. In the bubble
/// phase, after the focused widget: a text field with typing to undo keeps the key, and so does
/// whatever else uses it while no message offers "Undo".
pub fn undo_controller(ctrl: &Controller) -> gtk::ShortcutController {
    let controller = gtk::ShortcutController::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Bubble);
    let c = ctrl.clone();
    let action = gtk::CallbackAction::new(move |_, _| match c.undo_newest() {
        true => glib::Propagation::Stop,
        false => glib::Propagation::Proceed,
    });
    controller.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string(UNDO_ACCEL),
        Some(action),
    ));
    controller
}

/// The key of `accel` as the desktop writes it ("Ctrl+?").
pub fn keys(accel: &str) -> String {
    gtk::accelerator_parse(accel)
        .map(|(key, mods)| gtk::accelerator_get_label(key, mods).to_string())
        .unwrap_or_default()
}

// What each key does.
pub fn sections() -> Vec<Section> {
    let pages = PageId::ALL
        .into_iter()
        .enumerate()
        .filter_map(|(i, page)| {
            Some(Item {
                title: page.title(),
                accel: page_accel(i)?,
            })
        })
        .collect();
    let item = |title, accel: &str| Item {
        title,
        accel: accel.to_owned(),
    };
    let general = vec![
        item(PageId::Settings.title(), SETTINGS_ACCEL),
        item(TITLE(), DIALOG_ACCEL),
        // Translators: Ctrl+Z. After a risky change (a higher power limit, a fan curve), a message
        // offers “Undo” for 10 seconds: the key does the same.
        item(tr!("Undo, while a message offers it"), UNDO_ACCEL),
        // Translators: Ends the app.
        item(tr!("Quit"), QUIT_ACCEL),
    ];
    vec![
        Section {
            title: PAGES(),
            items: pages,
        },
        Section {
            title: GENERAL(),
            items: general,
        },
    ]
}

/// Shows the list over `parent`.
pub fn present(parent: &impl IsA<gtk::Widget>) {
    let version = (adw::major_version(), adw::minor_version());
    let dialog = (version >= DIALOG_SINCE)
        .then(|| {
            let builder = gtk::Builder::new();
            match builder.add_from_string(&dialog_ui(&sections())) {
                Ok(()) => builder.object::<adw::Dialog>("dialog"),
                Err(e) => {
                    tracing::warn!("AdwShortcutsDialog: {e}");
                    None
                }
            }
        })
        .flatten()
        .unwrap_or_else(|| plain_dialog(&sections()));
    dialog.present(Some(parent));
}

/// `AdwShortcutsDialog` in GtkBuilder's words, every text escaped.
fn dialog_ui(sections: &[Section]) -> String {
    let property = |name: &str, value: &str| {
        let value = glib::markup_escape_text(value);
        format!("<property name=\"{name}\">{value}</property>")
    };
    let mut ui = String::from("<interface><object class=\"AdwShortcutsDialog\" id=\"dialog\">");
    ui += &property("title", TITLE());
    for section in sections {
        ui += "<child><object class=\"AdwShortcutsSection\">";
        ui += &property("title", section.title);
        for item in &section.items {
            ui += "<child><object class=\"AdwShortcutsItem\">";
            ui += &property("title", item.title);
            ui += &property("accelerator", &item.accel);
            ui += "</object></child>";
        }
        ui += "</object></child>";
    }
    ui + "</object></interface>"
}

/// The same list without `AdwShortcutsDialog` (libadwaita before 1.8).
fn plain_dialog(sections: &[Section]) -> adw::Dialog {
    let content = vbox(tokens::SPACE_6);
    margins(&content, tokens::SPACE_6);
    for section in sections {
        let group = vbox(tokens::SPACE_2);
        let heading = wrapping(section.title, Type::Heading);
        heading.set_accessible_role(gtk::AccessibleRole::Heading);
        group.append(&heading);
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        for item in &section.items {
            let row = hbox(tokens::SPACE_4);
            margins(&row, tokens::SPACE_3);
            let title = wrapping(item.title, Type::Label);
            title.set_hexpand(true);
            row.append(&title);
            let keys = label(&keys(&item.accel), Type::Label);
            keys.add_css_class("dim-label");
            row.append(&keys);
            list.append(&row);
        }
        group.append(&list);
        content.append(&group);
    }
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
    scroller.set_propagate_natural_height(true);
    scroller.set_child(Some(&content));
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&scroller));
    let dialog = adw::Dialog::new();
    dialog.set_title(TITLE());
    dialog.set_content_width(420);
    dialog.set_child(Some(&view));
    dialog
}

fn margins(widget: &impl IsA<gtk::Widget>, px: i32) {
    widget.set_margin_top(px);
    widget.set_margin_bottom(px);
    widget.set_margin_start(px);
    widget.set_margin_end(px);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_and_a_number_open_the_pages_in_their_order() {
        let accels = accels();
        let of = |action: &str| -> Vec<String> {
            let found = accels.iter().find(|(a, _)| a == action);
            found.map(|(_, accels)| accels.clone()).unwrap_or_default()
        };
        assert_eq!(of("app.show-page::dashboard"), ["<Alt>1"]);
        assert_eq!(of("app.show-page::performance"), ["<Alt>2"]);
        assert_eq!(of("app.show-page::system"), ["<Alt>8"]);
        assert_eq!(of("app.show-page::settings"), ["<Alt>9", "<Control>comma"]);
        assert_eq!(of("app.shortcuts"), ["<Control>question"]);
        assert_eq!(of("app.quit"), ["<Control>q"]);
        // Every page has one, and no key is used twice.
        assert!(
            PageId::ALL
                .into_iter()
                .all(|p| !of(&page_action(p)).is_empty())
        );
        let mut all: Vec<&String> = accels.iter().flat_map(|(_, a)| a).collect();
        let count = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), count);
        // Each action is that of a page the window knows.
        for page in PageId::ALL {
            let id = page_action(page).rsplit("::").next().map(str::to_owned);
            assert_eq!(id.as_deref().and_then(PageId::from_id), Some(page));
        }
    }

    #[test]
    fn the_list_shows_every_key() {
        let sections = sections();
        let listed: Vec<&str> = sections
            .iter()
            .flat_map(|s| &s.items)
            .map(|i| i.accel.as_str())
            .collect();
        for (_, accels) in accels() {
            for accel in accels {
                assert!(listed.contains(&accel.as_str()), "{accel} is not listed");
            }
        }
        // The window's own.
        assert!(listed.contains(&UNDO_ACCEL));
        assert_eq!(sections[0].items.len(), PageId::ALL.len());
        assert_eq!(sections[0].items[8].title, PageId::Settings.title());
    }

    /// The dialog's description escapes what GtkBuilder would read as markup: “Performance & cooling”
    /// and the keys' `<Alt>`.
    #[test]
    fn the_dialog_escapes_its_texts() {
        let ui = dialog_ui(&sections());
        assert!(ui.starts_with("<interface><object class=\"AdwShortcutsDialog\" id=\"dialog\">"));
        assert!(ui.contains("<property name=\"title\">Performance &amp; cooling</property>"));
        assert!(ui.contains("<property name=\"accelerator\">&lt;Alt&gt;2</property>"));
        assert!(!ui.contains("& "));
        assert_eq!(
            ui.matches("<object").count(),
            ui.matches("</object>").count()
        );
        assert_eq!(ui.matches("class=\"AdwShortcutsItem\"").count(), 13);
    }
}
