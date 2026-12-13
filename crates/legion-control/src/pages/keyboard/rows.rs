//! Rows of the Keyboard panel: a title/caption column with a switch, a badge or a segmented
//! control at the end. Unusable rows follow the "temporarily unavailable, with the reason"
//! pattern: faint title, reason in the caption, disabled
//! control.

use std::cell::RefCell;

use gtk::prelude::*;

use crate::{
    data::{Command, Controller},
    strings as app,
    style::tokens,
    widgets::{
        common::{Type, hbox, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
        icon::Icon,
        segmented::{SegOption, Segmented},
        toggle::Toggle,
    },
};

/// Flex basis of the backlight segments (`.seg button { flex: 1 1 60px }`).
const SEGMENT_BASIS: i32 = 60;
/// `.seg { flex: 0 1 320px }` on a content-box track with 3 px padding: 326 px outside.
const SEG_BASIS: i32 = 326;
/// `flex: 1 1 200px` of the text column in the backlight row.
const TEXT_BASIS: i32 = 200;

/// Title over caption (gap 0, like `.lbl` + `.cap`). The caption line has a hidden circle-x for
/// the "Unavailable · …" state.
pub struct RowText {
    pub col: gtk::Box,
    pub title: gtk::Label,
    caption: gtk::Label,
    reason_icon: Icon,
}

impl RowText {
    pub fn new(title: &str, caption: &str) -> Self {
        let col = vbox(0);
        let t = wrapping(title, Type::Label);
        t.add_css_class("row-title");
        col.append(&t);
        let line = hbox(6);
        let reason_icon = Icon::new("circle-x", 14);
        reason_icon.add_css_class("reason-icon");
        reason_icon.set_valign(gtk::Align::Start);
        reason_icon.set_margin_top(1);
        reason_icon.set_visible(false);
        line.append(&reason_icon);
        let c = wrapping(caption, Type::Caption);
        c.set_hexpand(true);
        line.append(&c);
        col.append(&line);
        Self {
            col,
            title: t,
            caption: c,
            reason_icon,
        }
    }

    /// Shows `caption`, or "Unavailable · `reason`" with the row's title faint.
    pub fn set(&self, row: &impl IsA<gtk::Widget>, caption: &str, reason: Option<&str>) {
        match reason {
            Some(reason) => {
                row.add_css_class("unavailable");
                self.caption.set_text(&app::unavailable(reason));
            }
            None => {
                row.remove_css_class("unavailable");
                self.caption.set_text(caption);
            }
        }
        self.reason_icon.set_visible(reason.is_some());
    }
}

/// `.row` with a switch at the end.
pub struct SwitchRow {
    pub root: gtk::Box,
    pub text: RowText,
    pub toggle: Toggle,
}

impl SwitchRow {
    pub fn new(title: &str, caption: &str) -> Self {
        let root = hbox(tokens::SPACE_4);
        root.add_css_class("qs-row");
        let text = RowText::new(title, caption);
        text.col.set_hexpand(true);
        root.append(&text.col);
        let toggle = Toggle::default();
        toggle.update_relation(&[gtk::accessible::Relation::LabelledBy(&[text
            .title
            .upcast_ref()])]);
        root.append(&toggle);
        Self { root, text, toggle }
    }
}

/// The segmented control for one LED step count, with its (level, label) segments.
struct Levels {
    max: u32,
    levels: Vec<(u32, String)>,
    seg: Segmented,
}

/// `.row` with the backlight segments. The segments depend on the LED's step count, which is
/// only known once capabilities (or the hardware profile) arrive, so they are rebuilt when it
/// changes.
pub struct LevelRow {
    pub root: FlexWrap,
    pub text: RowText,
    slot: gtk::Box,
    current: RefCell<Option<Levels>>,
    ctrl: Controller,
}

impl LevelRow {
    pub fn new(ctrl: &Controller, title: &str, caption: &str) -> Self {
        let root = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        root.add_css_class("qs-row");
        let text = RowText::new(title, caption);
        root.push_flex(&text.col, Some(TEXT_BASIS), 1.0);
        let slot = hbox(0);
        slot.update_relation(&[gtk::accessible::Relation::LabelledBy(&[text
            .title
            .upcast_ref()])]);
        slot.set_accessible_role(gtk::AccessibleRole::Group);
        root.push_flex(&slot, Some(SEG_BASIS), 0.0);
        Self {
            root,
            text,
            slot,
            current: RefCell::default(),
            ctrl: ctrl.clone(),
        }
    }

    pub fn update(&self, max: Option<u32>, level: Option<u32>, sensitive: bool, tip: Option<&str>) {
        let mut current = self.current.borrow_mut();
        let Some(max) = max else {
            if let Some(old) = current.take() {
                self.slot.remove(old.seg.widget());
            }
            self.slot.set_visible(false);
            return;
        };
        self.slot.set_visible(true);
        if current.as_ref().is_none_or(|c| c.max != max) {
            if let Some(old) = current.take() {
                self.slot.remove(old.seg.widget());
            }
            let levels = app::keyboard_levels(max);
            let seg = Segmented::new(
                levels
                    .iter()
                    .map(|(_, name)| SegOption::text(name.clone()))
                    .collect(),
                SEGMENT_BASIS,
            );
            seg.widget().set_hexpand(true);
            let values: Vec<u32> = levels.iter().map(|(l, _)| *l).collect();
            let c = self.ctrl.clone();
            seg.connect_changed(move |i| c.send(Command::SetKeyboardBacklight(values[i])));
            self.slot.append(seg.widget());
            *current = Some(Levels { max, levels, seg });
        }
        let Some(Levels { levels, seg, .. }) = current.as_ref() else {
            return;
        };
        seg.set_selected(level.and_then(|l| app::keyboard_level_index(levels, l)));
        for i in 0..levels.len() {
            seg.set_option_sensitive(i, sensitive, tip);
        }
    }
}
