//! What the new versions look like: the notice above the pages, the dialog of a new version, the
//! question whether to look for them and "What's new". The dialogs look like those of the System
//! page ("Test my laptop"); for screenshots, [`preview`] lays one on a dimmed stage.

use std::{cell::RefCell, rc::Rc, time::Duration};

use adw::prelude::*;
use gtk::{gio, glib};

use super::{Found, install::Source, news, strings as s};
use crate::{
    strings as app,
    style::tokens,
    widgets::{
        common::{Type, button, hbox, pointer, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
        icon::Icon,
    },
};

const WIDTH: i32 = 560;
/// The release notes scroll beyond this height.
const NOTES_HEIGHT: i32 = 240;
/// How long "Copied" stays on the button.
const COPIED_FOR: Duration = Duration::from_millis(2500);

/// The notice of a new version, above the pages: hidden until one is found, and after "Hide" until
/// the next start.
pub fn banner() -> gtk::Revealer {
    let root = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
    root.add_css_class("banner");
    root.add_css_class("neutral");
    root.set_accessible_role(gtk::AccessibleRole::Note);
    let icon = Icon::new("refresh", 20);
    icon.add_css_class("muted");
    root.push(&icon);
    let text = wrapping("", Type::Label);
    text.set_hexpand(true);
    root.push_flex(&text, Some(200), 1.0);
    let buttons = hbox(tokens::SPACE_2);
    buttons.set_valign(gtk::Align::Center);
    let details = button(s::DETAILS(), &[]);
    buttons.append(&details);
    let hide = gtk::Button::new();
    for class in ["btn", "btn-q", "btn-i"] {
        hide.add_css_class(class);
    }
    hide.set_valign(gtk::Align::Center);
    pointer(&hide);
    hide.set_child(Some(&Icon::new("x", 16)));
    hide.set_tooltip_text(Some(s::HIDE()));
    hide.update_property(&[gtk::accessible::Property::Label(s::HIDE())]);
    buttons.append(&hide);
    root.push(&buttons);

    let revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .child(&root)
        .build();
    details.connect_clicked(|b| {
        if let Some(found) = news::shown() {
            present_release(b, &found);
        }
    });
    hide.connect_clicked(|_| news::hide());
    let (weak, label) = (revealer.downgrade(), text.downgrade());
    news::listen(move |found| {
        let (Some(revealer), Some(label)) = (weak.upgrade(), label.upgrade()) else {
            return false;
        };
        if let Some(found) = found {
            label.set_text(&s::available(&found.release.version.to_string()));
        }
        // Hidden, it takes no room: not even its margins.
        revealer.set_visible(found.is_some());
        revealer.set_reveal_child(found.is_some());
        true
    });
    revealer
}

/// A dialog over the window of `parent`, with the look of the System page's.
fn dialog(title: &str, content: &gtk::Widget) -> adw::Dialog {
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(WIDTH)
        .build();
    dialog.add_css_class("sys-report-dialog");
    dialog.set_child(Some(content));
    dialog
}

/// Closes the dialog that holds `widget`.
fn close_on_click(button: &gtk::Button, dialog: &adw::Dialog) {
    let weak = dialog.downgrade();
    button.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
}

fn content(title: &str) -> gtk::Box {
    let root = vbox(16);
    root.add_css_class("sys-report");
    let heading = wrapping(title, Type::Title);
    heading.set_accessible_role(gtk::AccessibleRole::Heading);
    root.append(&heading);
    root
}

fn footer() -> FlexWrap {
    let footer = FlexWrap::new(8).align(CrossAlign::Center);
    footer.add_css_class("sys-report-footer");
    footer
}

// ---------------------------------------------------------------------------------------------
// The dialog of a new version

struct ReleaseView {
    root: gtk::Box,
    open: gtk::Button,
    close: gtk::Button,
}

impl ReleaseView {
    fn new(found: &Found) -> Self {
        let root = content(&s::available(&found.release.version.to_string()));

        let notes = vbox(8);
        let heading = wrapping(s::NOTES(), Type::Heading);
        heading.set_accessible_role(gtk::AccessibleRole::Heading);
        notes.append(&heading);
        let shown = if found.release.notes.is_empty() {
            s::NO_NOTES()
        } else {
            &found.release.notes
        };
        // Plain text, never markup: it comes from the release page.
        let text = gtk::Label::builder()
            .label(shown)
            .use_markup(false)
            .selectable(true)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .xalign(0.0)
            .yalign(0.0)
            .valign(gtk::Align::Start)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(12)
            .margin_end(12)
            .build();
        text.update_property(&[gtk::accessible::Property::Label(s::NOTES())]);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(NOTES_HEIGHT)
            .propagate_natural_height(true)
            .child(&text)
            .build();
        scroller.add_css_class("sys-report-scroller");
        notes.append(&scroller);
        root.append(&notes);

        let how = vbox(8);
        let heading = wrapping(s::HOW(), Type::Heading);
        heading.set_accessible_role(gtk::AccessibleRole::Heading);
        how.append(&heading);
        how.append(&wrapping(how_text(found.source), Type::Label));
        if let Some(command) = found.source.command() {
            how.append(&command_row(command));
        }
        how.append(&wrapping(&s::restart(), Type::Label));
        root.append(&how);

        let footer = footer();
        let open = button(s::OPEN_PAGE(), &["sys-report-primary"]);
        footer.push(&open);
        let close = button(app::TOAST_CLOSE(), &[]);
        footer.push(&close);
        root.append(&footer);
        let page = found.release.page.clone();
        open.connect_clicked(move |b| open_page(b, &page));
        Self { root, open, close }
    }
}

/// What "How to update" says for the way the app was installed.
pub fn how_text(source: Source) -> &'static str {
    match source {
        Source::Ppa => s::HOW_PPA(),
        Source::Deb => s::HOW_DEB(),
        Source::Other => s::HOW_OTHER(),
    }
}

/// The command in a box, with "Copy". It is shown, never run.
fn command_row(command: &'static str) -> gtk::Box {
    let row = hbox(8);
    let text = gtk::Label::builder()
        .label(command)
        .selectable(true)
        .xalign(0.0)
        .hexpand(true)
        .build();
    text.add_css_class("sys-report-text");
    let frame = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .hexpand(true)
        .child(&text)
        .build();
    frame.add_css_class("sys-report-scroller");
    row.append(&frame);
    let copy = button(s::COPY(), &[]);
    copy.connect_clicked(move |b| {
        b.clipboard().set_text(command);
        b.set_label(s::COPIED());
        let weak = b.downgrade();
        glib::timeout_add_local_once(COPIED_FOR, move || {
            if let Some(b) = weak.upgrade() {
                b.set_label(s::COPY());
            }
        });
    });
    row.append(&copy);
    row
}

fn open_page(widget: &gtk::Button, page: &str) {
    let launcher = gtk::UriLauncher::new(page);
    let parent = widget.root().and_downcast::<gtk::Window>();
    launcher.launch(parent.as_ref(), gio::Cancellable::NONE, |r| {
        if let Err(e) = r {
            tracing::warn!("could not open the release page: {e}");
        }
    });
}

/// The dialog of a new version over the window of `parent`.
pub fn present_release(parent: &impl IsA<gtk::Widget>, found: &Found) {
    let view = ReleaseView::new(found);
    let dialog = dialog(
        &s::available(&found.release.version.to_string()),
        view.root.upcast_ref(),
    );
    close_on_click(&view.close, &dialog);
    dialog.set_focus(Some(&view.open));
    dialog.present(Some(parent));
}

// ---------------------------------------------------------------------------------------------
// The question

struct AskView {
    root: gtk::Box,
    yes: gtk::Button,
    no: gtk::Button,
}

impl AskView {
    fn new() -> Self {
        let root = content(s::ASK_TITLE());
        root.append(&wrapping(&s::ask_body(), Type::Label));
        let footer = footer();
        let no = button(s::ASK_NO(), &[]);
        let yes = button(s::ASK_YES(), &["sys-report-primary"]);
        footer.push(&no);
        footer.push(&yes);
        root.append(&footer);
        Self { root, yes, no }
    }
}

/// "Check for new versions?" over `window`. `answer` gets the choice, or `None` when the dialog
/// was closed without one; `closed` runs when it is gone either way.
pub fn present_ask(
    window: &impl IsA<gtk::Widget>,
    answer: impl Fn(Option<bool>) + 'static,
    closed: impl Fn() + 'static,
) {
    let view = AskView::new();
    let dialog = dialog(s::ASK_TITLE(), view.root.upcast_ref());
    let chosen: Rc<RefCell<Option<bool>>> = Rc::default();
    for (b, on) in [(&view.yes, true), (&view.no, false)] {
        let (chosen, weak) = (chosen.clone(), dialog.downgrade());
        b.connect_clicked(move |_| {
            chosen.replace(Some(on));
            if let Some(dialog) = weak.upgrade() {
                dialog.close();
            }
        });
    }
    dialog.connect_closed(move |_| {
        answer(chosen.take());
        closed();
    });
    dialog.set_focus(Some(&view.yes));
    dialog.present(Some(window));
}

// ---------------------------------------------------------------------------------------------
// What's new

struct WhatsNewView {
    root: gtk::Box,
    close: gtk::Button,
}

impl WhatsNewView {
    fn new(version: &str, lines: &[&str]) -> Self {
        let root = content(&s::whats_new_title(version));
        let list = vbox(10);
        for line in lines {
            let row = hbox(10);
            let bullet = gtk::Label::new(Some("•"));
            bullet.set_valign(gtk::Align::Start);
            bullet.add_css_class("muted");
            row.append(&bullet);
            let text = wrapping(line, Type::Label);
            text.set_hexpand(true);
            row.append(&text);
            list.append(&row);
        }
        root.append(&list);
        let footer = footer();
        let close = button(app::TOAST_CLOSE(), &["sys-report-primary"]);
        footer.push(&close);
        root.append(&footer);
        Self { root, close }
    }
}

/// "What's new in Legion Control X" over `window`; `closed` runs when it is gone.
pub fn present_whats_new(
    window: &impl IsA<gtk::Widget>,
    version: &str,
    lines: &[&str],
    closed: impl Fn() + 'static,
) {
    let view = WhatsNewView::new(version, lines);
    let dialog = dialog(&s::whats_new_title(version), view.root.upcast_ref());
    close_on_click(&view.close, &dialog);
    dialog.connect_closed(move |_| closed());
    dialog.set_focus(Some(&view.close));
    dialog.present(Some(window));
}

// ---------------------------------------------------------------------------------------------
// Screenshots

/// Which dialog a screenshot shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preview {
    Ask,
    WhatsNew,
    /// The notice above the pages and the dialog of the new version.
    Release,
    /// The notice alone.
    Banner,
}

/// One of the dialogs on a dimmed full-size stage, like the System page's previews; `None` for
/// the notice alone.
pub fn preview(which: Preview, found: &Found) -> Option<gtk::Widget> {
    let card = match which {
        Preview::Ask => AskView::new().root,
        Preview::WhatsNew => {
            let version = env!("CARGO_PKG_VERSION");
            WhatsNewView::new(version, &s::highlights(version)).root
        }
        Preview::Release => ReleaseView::new(found).root,
        Preview::Banner => return None,
    };
    let stage = vbox(0);
    stage.add_css_class("sys-report-stage");
    card.add_css_class("sys-report-card");
    card.add_css_class("shadow-pop");
    let clamp = adw::Clamp::builder()
        .maximum_size(WIDTH)
        .tightening_threshold(WIDTH)
        .child(&card)
        .valign(gtk::Align::Center)
        .vexpand(true)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(16)
        .margin_end(16)
        .build();
    stage.append(&clamp);
    Some(stage.upcast())
}
