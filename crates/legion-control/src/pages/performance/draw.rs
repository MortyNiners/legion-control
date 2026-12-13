//! Small drawn pieces of this page: the two line icons the shared icon set lacks (lock, info,
//! drawn like `widgets::icon`: 24 px viewBox, 1.5 stroke in the CSS colour) and the tick strip
//! under each Custom-mode slider (it follows the firmware range and the value).

use std::{cell::RefCell, f64::consts::PI, rc::Rc};

use gtk::{cairo, prelude::*};

use crate::style::{self, Palette};

#[derive(Clone, Copy, Debug)]
pub enum Glyph {
    /// Padlock (lock banner of the Custom section).
    Lock,
    /// Circled "i" (help button of each slider).
    Info,
}

/// A stroked line icon in the widget's CSS `color`.
pub fn icon(glyph: Glyph, size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(size);
    area.set_content_height(size);
    area.set_halign(gtk::Align::Center);
    area.set_valign(gtk::Align::Center);
    area.set_can_target(false);
    area.set_accessible_role(gtk::AccessibleRole::Presentation);
    area.set_draw_func(move |area, cr, w, h| {
        let s = f64::from(w.min(h)) / 24.0;
        cr.translate(
            (f64::from(w) - 24.0 * s) / 2.0,
            (f64::from(h) - 24.0 * s) / 2.0,
        );
        cr.scale(s, s);
        let c = area.color();
        cr.set_source_rgba(
            f64::from(c.red()),
            f64::from(c.green()),
            f64::from(c.blue()),
            f64::from(c.alpha()),
        );
        cr.set_line_width(1.5);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        match glyph {
            Glyph::Lock => {
                rounded_rect(cr, 3.0, 11.0, 18.0, 11.0, 2.0);
                cr.move_to(7.0, 11.0);
                cr.line_to(7.0, 7.0);
                cr.arc(12.0, 7.0, 5.0, PI, 2.0 * PI);
                cr.line_to(17.0, 11.0);
            }
            Glyph::Info => {
                cr.new_sub_path();
                cr.arc(12.0, 12.0, 10.0, 0.0, 2.0 * PI);
                cr.move_to(12.0, 16.0);
                cr.line_to(12.0, 12.0);
                cr.move_to(12.0, 8.0);
                cr.line_to(12.01, 8.0);
            }
        }
        let _ = cr.stroke();
    });
    area
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

/// Height of the tick strip (the 2×8 px default tick under the slider).
pub const TICK_HEIGHT: i32 = 8;
/// Half the slider knob: the knob centre travels from 8 px to width − 8 px, so do the ticks
/// (`calc(8px + (100% - 16px) * f)` in CSS terms).
const KNOB_HALF: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TickKind {
    /// The default (2×8 px, `ink-muted`).
    Default,
    /// The default while the value differs from it (2×8 px, `warning`).
    Changed,
    /// A stock mode's value (2×5 px in the mode colour).
    Quiet,
    Balanced,
}

impl TickKind {
    fn color(self, p: &Palette) -> [f32; 4] {
        match self {
            TickKind::Default => p.ink_muted,
            TickKind::Changed => p.warning,
            TickKind::Quiet => p.info,
            TickKind::Balanced => p.ink,
        }
    }

    fn height(self) -> f64 {
        match self {
            TickKind::Default | TickKind::Changed => f64::from(TICK_HEIGHT),
            _ => 5.0,
        }
    }

    fn on_top(self) -> bool {
        matches!(self, TickKind::Default | TickKind::Changed)
    }
}

/// Ticks at fractions 0…1 of the slider travel; the default tick is drawn last, on top. A mark
/// outside 0…1 is not drawn: clamping it would put a firmware value where it is not.
#[derive(Clone)]
pub struct Ticks {
    pub area: gtk::DrawingArea,
    marks: Rc<RefCell<Vec<(f64, TickKind)>>>,
}

impl Ticks {
    pub fn new() -> Self {
        let area = gtk::DrawingArea::new();
        area.set_content_height(TICK_HEIGHT);
        area.set_hexpand(true);
        area.set_accessible_role(gtk::AccessibleRole::Presentation);
        style::redraw_on_theme_change(&area);
        let marks: Rc<RefCell<Vec<(f64, TickKind)>>> = Rc::default();
        let shared = marks.clone();
        area.set_draw_func(move |_, cr, w, _| {
            let palette = style::palette();
            let travel = (f64::from(w) - 2.0 * KNOB_HALF).max(0.0);
            let mut ordered = shared.borrow().clone();
            ordered.sort_by_key(|(_, k)| k.on_top());
            for (frac, kind) in ordered {
                if !(0.0..=1.0).contains(&frac) {
                    continue;
                }
                let x = KNOB_HALF + travel * frac;
                let [r, g, b, a] = kind.color(palette);
                cr.set_source_rgba(r.into(), g.into(), b.into(), a.into());
                rounded_rect(cr, x - 1.0, 0.0, 2.0, kind.height(), 1.0);
                let _ = cr.fill();
            }
        });
        Self { area, marks }
    }

    pub fn set(&self, marks: Vec<(f64, TickKind)>) {
        if *self.marks.borrow() != marks {
            self.marks.replace(marks);
            self.area.queue_draw();
        }
    }
}
