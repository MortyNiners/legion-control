//! Small page-local building blocks of the Graphics page.

use gtk::{gsk, prelude::*};

use crate::{
    style::tokens,
    widgets::{
        common::{Type, hbox, label, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
    },
};

// Line icons the shared icon set does not have (24×24 viewBox, stroked like
// `widgets::icon::Icon`). The lock is the one of the Performance page's locked banner.
pub const ICON_LOCK: &str = "M5 11h14a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2zM7 11V7a5 5 0 0 1 10 0v4";
pub const ICON_EXTERNAL: &str =
    "M15 3h6v6M10 14 21 3M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6";
pub const ICON_INFO: &str = "M22 12a10 10 0 1 1-20 0a10 10 0 1 1 20 0zM12 16v-4M12 8h.01";
pub const ICON_ARROW_RIGHT: &str = "M5 12h14M13 6l6 6-6 6";
pub const ICON_CHEVRON_DOWN: &str = "M6 9l6 6 6-6";
pub const ICON_CHEVRON_UP: &str = "M6 15l6-6 6 6";

/// A stroked line icon from SVG path data, coloured with the widget's CSS `color` (SVG's
/// `currentColor`), 1.5 px strokes at 24 px like the shared icons.
pub fn path_icon(d: &'static str, size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .accessible_role(gtk::AccessibleRole::Presentation)
        .content_width(size)
        .content_height(size)
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Center)
        .can_target(false)
        .build();
    area.add_css_class("gfx-icon");
    let path = gsk::Path::parse(d)
        .inspect_err(|e| tracing::warn!("graphics icon {d:?}: {e}"))
        .ok();
    area.set_draw_func(move |area, cr, w, h| {
        let Some(path) = &path else {
            return;
        };
        let color = area.color();
        let scale = f64::from(size) / 24.0;
        cr.translate(f64::from(w - size) / 2.0, f64::from(h - size) / 2.0);
        cr.scale(scale, scale);
        path.to_cairo(cr);
        cr.set_source_rgba(
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
            f64::from(color.alpha()),
        );
        cr.set_line_width(1.5);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        let _ = cr.stroke();
    });
    area
}

/// Heading used for sections and cards (`.h`).
pub fn heading(text: &str, ty: Type) -> gtk::Label {
    let h = wrapping(text, ty);
    h.set_accessible_role(gtk::AccessibleRole::Heading);
    h
}

/// The "why this is locked" line under a row caption: 14 px lock and a muted caption
/// (the "temporarily unavailable, with the reason" pattern).
pub fn reason_line(text: &str) -> (gtk::Box, gtk::Label) {
    icon_line(ICON_LOCK, text)
}

/// The same line for something to know about a control that can be used.
pub fn note_line(text: &str) -> (gtk::Box, gtk::Label) {
    icon_line(ICON_INFO, text)
}

fn icon_line(icon: &'static str, text: &str) -> (gtk::Box, gtk::Label) {
    let line = hbox(6);
    line.add_css_class("gfx-reason");
    let icon = path_icon(icon, 14);
    icon.set_valign(gtk::Align::Start);
    icon.set_margin_top(1);
    line.append(&icon);
    let text = wrapping(text, Type::Caption);
    text.set_hexpand(true);
    line.append(&text);
    (line, text)
}

/// A settings row of the Display panel (`.row`): title, caption and reason on the left, the
/// control on the right.
pub struct SettingRow {
    pub root: FlexWrap,
    pub title: gtk::Label,
    pub caption: gtk::Label,
    pub reason: gtk::Box,
    pub reason_text: gtk::Label,
    note: gtk::Box,
    note_text: gtk::Label,
}

impl SettingRow {
    pub fn new(title: &str, caption: &str, first: bool) -> Self {
        let root = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        root.add_css_class("gfx-row");
        if first {
            root.add_css_class("first");
        }
        let text = vbox(0);
        let title = wrapping(title, Type::Label);
        title.add_css_class("gfx-row-title");
        text.append(&title);
        let caption = wrapping(caption, Type::Caption);
        text.append(&caption);
        let (reason, reason_text) = reason_line("");
        reason.set_margin_top(2);
        reason.set_visible(false);
        text.append(&reason);
        let (note, note_text) = note_line("");
        note.set_margin_top(2);
        note.set_visible(false);
        text.append(&note);
        // A long control goes below in a narrow window.
        root.push_flex(&text, Some(140), 1.0);
        Self {
            root,
            title,
            caption,
            reason,
            reason_text,
            note,
            note_text,
        }
    }

    /// Shows something to know about the row's control, which can be used.
    pub fn set_note(&self, note: Option<&str>) {
        self.note.set_visible(note.is_some());
        self.note_text.set_text(note.unwrap_or_default());
    }

    /// Shows why the row's control is locked (and fades the title), or clears it.
    pub fn set_reason(&self, reason: Option<&str>) {
        self.reason.set_visible(reason.is_some());
        self.reason_text.set_text(reason.unwrap_or_default());
        if reason.is_some() {
            self.root.add_css_class("locked");
        } else {
            self.root.remove_css_class("locked");
        }
    }

    pub fn append(&self, control: &impl IsA<gtk::Widget>) {
        self.root.push(control);
    }
}

/// A caption whose value part is in the ink colour ("Running now: Hybrid").
pub fn labelled_value(prefix: &str) -> (gtk::Box, gtk::Label) {
    let b = hbox(4);
    b.set_valign(gtk::Align::Center);
    b.append(&label(prefix, Type::Caption));
    let value = label("", Type::Caption);
    value.remove_css_class("muted");
    value.add_css_class("ink");
    b.append(&value);
    (b, value)
}
