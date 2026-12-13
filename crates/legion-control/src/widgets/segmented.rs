//! Segmented control: grouped toggle buttons on a `bg-300` track. Built on [`FlexWrap`] so the
//! segments wrap onto a second line in narrow windows, as CSS `flex: 1 1 130px` / `96px` would.
//! A label that needs more has it: only one that is wider than the whole control is cut.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gtk::{pango::EllipsizeMode, prelude::*};

use super::{
    common::{may_be_cut, pointer},
    flex::FlexWrap,
    icon::Icon,
};

pub struct SegOption {
    pub label: String,
    /// Icon name and the CSS class that colours it (e.g. the per-mode colours).
    pub icon: Option<(&'static str, &'static str)>,
}

impl SegOption {
    pub fn text(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon: None,
        }
    }

    pub fn with_icon(label: impl Into<String>, icon: &'static str, class: &'static str) -> Self {
        Self {
            label: label.into(),
            icon: Some((icon, class)),
        }
    }
}

/// At least this much between a label and the next segment.
const MARGIN: i32 = 6;

type Handler = Box<dyn Fn(usize)>;

#[derive(Clone)]
pub struct Segmented {
    root: FlexWrap,
    buttons: Rc<Vec<gtk::ToggleButton>>,
    updating: Rc<Cell<bool>>,
    handler: Rc<RefCell<Option<Handler>>>,
}

impl Segmented {
    /// `basis` is the segment flex-basis: 130 for the wide thermal-mode control, 96 otherwise. A segment
    /// with a longer label is wider.
    pub fn new(options: Vec<SegOption>, basis: i32) -> Self {
        let root = FlexWrap::new(2).even();
        root.add_css_class("seg");
        let updating = Rc::new(Cell::new(false));
        let handler: Rc<RefCell<Option<Handler>>> = Rc::default();
        let mut buttons: Vec<gtk::ToggleButton> = Vec::new();

        for (index, opt) in options.into_iter().enumerate() {
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            // Centred without CSS padding: 10 px on each side appear as free space while
            // there is room.
            content.set_halign(gtk::Align::Center);
            content.set_margin_start(MARGIN);
            content.set_margin_end(MARGIN);
            if let Some((icon, class)) = opt.icon {
                let icon = Icon::new(icon, 16);
                icon.add_css_class(class);
                content.append(&icon);
            }
            let label = gtk::Label::new(Some(&opt.label));
            may_be_cut(&label, EllipsizeMode::End);
            content.append(&label);

            let button = gtk::ToggleButton::new();
            button.add_css_class("seg-btn");
            pointer(&button);
            button.set_child(Some(&content));
            if let Some(first) = buttons.first() {
                button.set_group(Some(first));
            }
            button.connect_toggled({
                let updating = updating.clone();
                let handler = handler.clone();
                move |b| {
                    if b.is_active()
                        && !updating.get()
                        && let Some(h) = handler.borrow().as_ref()
                    {
                        h(index);
                    }
                }
            });
            button.set_size_request(basis, -1);
            root.push_flex(&button, None, 1.0);
            buttons.push(button);
        }

        Self {
            root,
            buttons: Rc::new(buttons),
            updating,
            handler,
        }
    }

    pub fn widget(&self) -> &FlexWrap {
        &self.root
    }

    pub fn set_selected(&self, index: Option<usize>) {
        self.updating.set(true);
        for (i, b) in self.buttons.iter().enumerate() {
            b.set_active(Some(i) == index);
        }
        self.updating.set(false);
    }

    /// Disables one segment and explains why in its tooltip.
    pub fn set_option_sensitive(&self, index: usize, sensitive: bool, reason: Option<&str>) {
        if let Some(b) = self.buttons.get(index) {
            b.set_sensitive(sensitive);
            b.set_tooltip_text(reason);
        }
    }

    pub fn connect_changed(&self, f: impl Fn(usize) + 'static) {
        self.handler.replace(Some(Box::new(f)));
    }
}
