//! Sparkline: one or more polylines across the full width, 32 px high, optionally with the area
//! under the line filled (`bg-300`). Strokes are 1.5 device px
//! (`vector-effect: non-scaling-stroke`), dashed series use a 3/3 dash.

use std::cell::RefCell;

use gtk::{glib, gsk, prelude::*, subclass::prelude::*};

use crate::style::{self, Palette};

pub const HEIGHT: i32 = 32;
/// Ink over a card's `bg-200` in this strength is `bg-300` in both themes, and it still shows on a
/// card that turns `bg-300` under the pointer.
const AREA: f32 = 0.048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Info,
    Warning,
    Positive,
    Negative,
    Muted,
}

impl Tone {
    fn color(self, p: &Palette) -> [f32; 4] {
        match self {
            Tone::Info => p.info,
            Tone::Warning => p.warning,
            Tone::Positive => p.positive,
            Tone::Negative => p.negative,
            Tone::Muted => p.ink_muted,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub values: Vec<f64>,
    /// Value range mapped to the bottom and top edge.
    pub range: (f64, f64),
    pub tone: Tone,
    pub dashed: bool,
    pub area: bool,
}

impl Series {
    pub fn line(values: Vec<f64>, range: (f64, f64), tone: Tone) -> Self {
        Self {
            values,
            range,
            tone,
            dashed: false,
            area: false,
        }
    }

    pub fn with_area(mut self) -> Self {
        self.area = true;
        self
    }

    pub fn dashed(mut self) -> Self {
        self.dashed = true;
        self
    }
}

/// A range that fits `values` with some headroom, never narrower than `min_span`.
pub fn auto_range(values: &[f64], min_span: f64) -> (f64, f64) {
    let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !lo.is_finite() || !hi.is_finite() {
        return (0.0, 1.0);
    }
    let mid = (lo + hi) / 2.0;
    let span = ((hi - lo) * 1.6).max(min_span);
    (mid - span / 2.0, mid + span / 2.0)
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Sparkline {
        pub series: RefCell<Vec<Series>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Sparkline {
        const NAME: &'static str = "LcSparkline";
        type Type = super::Sparkline;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-sparkline");
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for Sparkline {
        fn constructed(&self) {
            self.parent_constructed();
            style::redraw_on_theme_change(&*self.obj());
        }
    }

    impl WidgetImpl for Sparkline {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (0, 120, -1, -1),
                _ => (HEIGHT, HEIGHT, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let (w, h) = (widget.width() as f32, widget.height() as f32);
            let palette = style::palette();
            for s in self.series.borrow().iter() {
                if s.values.len() < 2 {
                    continue;
                }
                let (lo, hi) = s.range;
                let span = if (hi - lo).abs() < f64::EPSILON {
                    1.0
                } else {
                    hi - lo
                };
                let step = w / (s.values.len() - 1) as f32;
                let point = |i: usize, v: f64| {
                    let t = ((v - lo) / span).clamp(0.0, 1.0) as f32;
                    (i as f32 * step, h - t * h)
                };

                if s.area {
                    let b = gsk::PathBuilder::new();
                    for (i, &v) in s.values.iter().enumerate() {
                        let (x, y) = point(i, v);
                        if i == 0 {
                            b.move_to(x, y)
                        } else {
                            b.line_to(x, y)
                        }
                    }
                    b.line_to(w, h);
                    b.line_to(0.0, h);
                    b.close();
                    let area = style::rgba([palette.ink[0], palette.ink[1], palette.ink[2], AREA]);
                    snapshot.append_fill(&b.to_path(), gsk::FillRule::Winding, &area);
                }

                let b = gsk::PathBuilder::new();
                for (i, &v) in s.values.iter().enumerate() {
                    let (x, y) = point(i, v);
                    if i == 0 {
                        b.move_to(x, y)
                    } else {
                        b.line_to(x, y)
                    }
                }
                let stroke = gsk::Stroke::new(1.5);
                stroke.set_line_join(gsk::LineJoin::Miter);
                if s.dashed {
                    stroke.set_dash(&[3.0, 3.0]);
                }
                snapshot.append_stroke(&b.to_path(), &stroke, &style::rgba(s.tone.color(palette)));
            }
        }
    }
}

glib::wrapper! {
    pub struct Sparkline(ObjectSubclass<imp::Sparkline>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Sparkline {
    fn default() -> Self {
        let s: Self = glib::Object::new();
        s.set_hexpand(true);
        s
    }
}

impl Sparkline {
    pub fn set_series(&self, series: Vec<Series>) {
        if *self.imp().series.borrow() != series {
            self.imp().series.replace(series);
            self.queue_draw();
        }
    }
}
