//! Offset slider of the GPU overclock card, drawn exactly like the Performance page's range inputs
//! (accent colour, a `gtk::Scale` styled in `performance.css`): a 20 px range with an 8 px track
//! whose unfilled part is `ink-muted`, the accent fill up to the value and a 16 px accent knob;
//! 8 px below it the 2×8 px `ink-muted` tick at the firmware preset, placed at
//! `left: calc(8px + (100% - 16px) * t)`. Keep the two in step if one changes.
//!
//! Input like a range control: press or drag on the track, or the arrow keys (Page Up / Down:
//! [`PAGE`] steps, Home / End: the ends) when focused. A value that is not on a step is shown as it is
//! until the user moves it; holding the knob without moving it changes nothing.
//! [`OffsetSlider::connect_changed`] follows every step; [`OffsetSlider::connect_committed`] fires once
//! when the pointer is released or the key let go, and only if the value changed, so the page sends one
//! request per gesture. While the user interacts, [`OffsetSlider::set`] leaves the value alone (model
//! updates arrive every second). The value is exposed to assistive technology through the slider role.
//! Colours come from the token palette and follow the theme.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gtk::{gdk, glib, graphene, gsk, prelude::*, subclass::prelude::*};

use crate::style;

/// Steps per Page Up / Page Down.
const PAGE: f64 = 5.0;
/// How far the pointer may shake (px) while it only holds the knob.
const SLACK: f64 = 3.0;

const RANGE_HEIGHT: f32 = 20.0;
/// Gap between the range and the tick strip (the Performance cards' `vbox(8)`).
const TICK_GAP: f32 = 8.0;
const TRACK: f32 = 8.0;
const THUMB: f32 = 16.0;
const TICK_W: f32 = 2.0;
const TICK_H: f32 = 8.0;

/// Thumb centre for `t` in 0..=1 across a slider `width` px wide: the 16 px thumb stays inside.
fn thumb_x(width: f32, t: f64) -> f32 {
    THUMB / 2.0 + (width - THUMB).max(0.0) * t.clamp(0.0, 1.0) as f32
}

fn fraction(min: f64, max: f64, v: f64) -> f64 {
    if max > min {
        ((v - min) / (max - min)).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// The value under `x` (widget coordinates), on the `step` grid inside `min..=max`, or `max`.
fn value_at(x: f64, width: f64, min: f64, max: f64, step: f64) -> f64 {
    let span = (width - f64::from(THUMB)).max(1.0);
    let t = ((x - f64::from(THUMB) / 2.0) / span).clamp(0.0, 1.0);
    snap(min + t * (max - min), min, max, step)
}

fn snap(v: f64, min: f64, max: f64, step: f64) -> f64 {
    if v >= max {
        return max;
    }
    (min + ((v - min) / step).round() * step).clamp(min, max)
}

/// `steps` grid points up (or down) from `v`, which may lie between two.
fn moved(v: f64, steps: f64, min: f64, max: f64, step: f64) -> f64 {
    let at = (v - min) / step;
    let from = if steps > 0.0 { at.floor() } else { at.ceil() };
    (min + (from + steps) * step).clamp(min, max)
}

type Callback = Rc<dyn Fn(f64)>;

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> gsk::Path {
    let b = gsk::PathBuilder::new();
    b.add_rounded_rect(&gsk::RoundedRect::from_rect(
        graphene::Rect::new(x, y, w, h),
        r,
    ));
    b.to_path()
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct OffsetSlider {
        pub min: Cell<f64>,
        pub max: Cell<f64>,
        pub step: Cell<f64>,
        pub value: Cell<f64>,
        pub mark: Cell<Option<f64>>,
        /// A drag or key press is in progress.
        pub active: Cell<bool>,
        /// The value when the interaction began.
        pub started_at: Cell<f64>,
        pub drag_x: Cell<f64>,
        /// The pointer holds the knob and has not moved it yet.
        pub holds: Cell<bool>,
        pub on_change: RefCell<Option<Callback>>,
        pub on_commit: RefCell<Option<Callback>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for OffsetSlider {
        const NAME: &'static str = "LcOcSlider";
        type Type = super::OffsetSlider;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-oc-slider");
            klass.set_accessible_role(gtk::AccessibleRole::Slider);
        }
    }

    impl ObjectImpl for OffsetSlider {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            style::redraw_on_theme_change(&*obj);
            obj.set_focusable(true);

            let drag = gtk::GestureDrag::new();
            drag.set_button(gdk::BUTTON_PRIMARY);
            let weak = obj.downgrade();
            drag.connect_drag_begin(move |g, x, _| {
                if let Some(s) = weak.upgrade() {
                    // Nothing around the slider (a scrolling page, a window handle) may take over.
                    g.set_state(gtk::EventSequenceState::Claimed);
                    s.grab_focus();
                    s.begin();
                    let imp = s.imp();
                    let t = fraction(imp.min.get(), imp.max.get(), imp.value.get());
                    let knob = f64::from(thumb_x(s.width() as f32, t));
                    let holds = (x - knob).abs() <= f64::from(THUMB) / 2.0;
                    imp.holds.set(holds);
                    // The knob moves with the pointer from where it is.
                    imp.drag_x.set(if holds { knob } else { x });
                    if !holds {
                        s.set_from_x(x);
                    }
                }
            });
            let weak = obj.downgrade();
            drag.connect_drag_update(move |_, dx, _| {
                if let Some(s) = weak.upgrade() {
                    let imp = s.imp();
                    if imp.holds.get() && dx.abs() < SLACK {
                        return;
                    }
                    imp.holds.set(false);
                    s.set_from_x(imp.drag_x.get() + dx);
                }
            });
            let weak = obj.downgrade();
            drag.connect_drag_end(move |_, _, _| {
                if let Some(s) = weak.upgrade() {
                    s.commit();
                }
            });
            obj.add_controller(drag);

            let keys = gtk::EventControllerKey::new();
            let weak = obj.downgrade();
            keys.connect_key_pressed(move |_, key, _, _| {
                let Some(s) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let imp = s.imp();
                let (min, max, v) = (imp.min.get(), imp.max.get(), imp.value.get());
                let by = |steps| moved(v, steps, min, max, imp.step.get());
                let next = match key {
                    gdk::Key::Left | gdk::Key::Down | gdk::Key::KP_Left | gdk::Key::KP_Down => {
                        by(-1.0)
                    }
                    gdk::Key::Right | gdk::Key::Up | gdk::Key::KP_Right | gdk::Key::KP_Up => {
                        by(1.0)
                    }
                    gdk::Key::Page_Down => by(-PAGE),
                    gdk::Key::Page_Up => by(PAGE),
                    gdk::Key::Home => min,
                    gdk::Key::End => max,
                    _ => return glib::Propagation::Proceed,
                };
                if !imp.active.get() {
                    s.begin();
                }
                s.set_user_value(next);
                glib::Propagation::Stop
            });
            let weak = obj.downgrade();
            keys.connect_key_released(move |_, _, _, _| {
                if let Some(s) = weak.upgrade() {
                    s.commit();
                }
            });
            obj.add_controller(keys);

            // A key held while focus moves away never sees its release.
            let focus = gtk::EventControllerFocus::new();
            let weak = obj.downgrade();
            focus.connect_leave(move |_| {
                if let Some(s) = weak.upgrade() {
                    s.commit();
                }
            });
            obj.add_controller(focus);
        }
    }

    impl WidgetImpl for OffsetSlider {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (THUMB as i32 * 2, 200, -1, -1),
                _ => {
                    let h = (RANGE_HEIGHT + TICK_GAP + TICK_H) as i32;
                    (h, h, -1, -1)
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let w = self.obj().width() as f32;
            let p = style::palette();
            let (min, max) = (self.min.get(), self.max.get());
            let value = self.value.get();
            let cy = RANGE_HEIGHT / 2.0;
            let x = thumb_x(w, fraction(min, max, value));

            let track = rounded(0.0, cy - TRACK / 2.0, w, TRACK, TRACK / 2.0);
            snapshot.append_fill(&track, gsk::FillRule::Winding, &style::rgba(p.ink_muted));
            if x > 0.0 {
                let fill = rounded(0.0, cy - TRACK / 2.0, x, TRACK, TRACK / 2.0);
                snapshot.append_fill(&fill, gsk::FillRule::Winding, &style::rgba(p.accent));
            }

            if let Some(mark) = self.mark.get() {
                let tx = thumb_x(w, fraction(min, max, mark));
                let tick = rounded(
                    tx - TICK_W / 2.0,
                    RANGE_HEIGHT + TICK_GAP,
                    TICK_W,
                    TICK_H,
                    1.0,
                );
                // Muted while the value sits on the preset, warning once it differs.
                let color = if (value - mark).abs() < f64::EPSILON {
                    p.ink_muted
                } else {
                    p.warning
                };
                snapshot.append_fill(&tick, gsk::FillRule::Winding, &style::rgba(color));
            }

            let thumb = gsk::PathBuilder::new();
            thumb.add_circle(&graphene::Point::new(x, cy), THUMB / 2.0);
            snapshot.append_fill(
                &thumb.to_path(),
                gsk::FillRule::Winding,
                &style::rgba(p.accent),
            );
        }
    }
}

glib::wrapper! {
    pub struct OffsetSlider(ObjectSubclass<imp::OffsetSlider>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl OffsetSlider {
    pub fn new(step: u32) -> Self {
        let s: Self = glib::Object::new();
        s.imp().step.set(step.max(1).into());
        s.set_hexpand(true);
        s
    }

    /// Range, shown value (with its spoken form) and the preset tick. The value is kept while
    /// the user drags or presses a key.
    pub fn set(&self, min: f64, max: f64, value: f64, text: &str, mark: Option<f64>) {
        let imp = self.imp();
        imp.min.set(min);
        imp.max.set(max);
        imp.mark.set(mark);
        self.update_property(&[
            gtk::accessible::Property::ValueMin(min),
            gtk::accessible::Property::ValueMax(max),
        ]);
        if !imp.active.get() {
            imp.value.set(value);
            self.update_property(&[
                gtk::accessible::Property::ValueNow(value),
                gtk::accessible::Property::ValueText(text),
            ]);
        }
        self.queue_draw();
    }

    /// The spoken form of the value, for the page to update while the user moves it.
    pub fn set_value_text(&self, text: &str) {
        self.update_property(&[gtk::accessible::Property::ValueText(text)]);
    }

    pub fn value(&self) -> f64 {
        self.imp().value.get()
    }

    /// Every step of a drag or key press.
    pub fn connect_changed(&self, f: impl Fn(f64) + 'static) {
        self.imp().on_change.replace(Some(Rc::new(f)));
    }

    /// Once per gesture, when the value differs from where it began.
    pub fn connect_committed(&self, f: impl Fn(f64) + 'static) {
        self.imp().on_commit.replace(Some(Rc::new(f)));
    }

    fn begin(&self) {
        let imp = self.imp();
        imp.active.set(true);
        imp.started_at.set(imp.value.get());
    }

    fn set_from_x(&self, x: f64) {
        let imp = self.imp();
        self.set_user_value(value_at(
            x,
            f64::from(self.width()),
            imp.min.get(),
            imp.max.get(),
            imp.step.get(),
        ));
    }

    fn set_user_value(&self, v: f64) {
        let imp = self.imp();
        if v == imp.value.get() {
            return;
        }
        imp.value.set(v);
        self.update_property(&[gtk::accessible::Property::ValueNow(v)]);
        self.queue_draw();
        let f = imp.on_change.borrow().clone();
        if let Some(f) = f {
            f(v);
        }
    }

    fn commit(&self) {
        let imp = self.imp();
        if !imp.active.replace(false) {
            return;
        }
        let v = imp.value.get();
        if v == imp.started_at.get() {
            return;
        }
        let f = imp.on_commit.borrow().clone();
        if let Some(f) = f {
            f(v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_and_tick_follow_the_design_formula() {
        // 8 px + (100% − 16 px) × t
        assert_eq!(thumb_x(416.0, 0.0), 8.0);
        assert_eq!(thumb_x(416.0, 1.0), 408.0);
        let preset = thumb_x(416.0, fraction(0.0, 150.0, 100.0));
        assert!((preset - (8.0 + 400.0 * 2.0 / 3.0)).abs() < 1e-3);
        assert_eq!(fraction(0.0, 0.0, 5.0), 0.0);
        assert_eq!(fraction(0.0, 300.0, 400.0), 1.0);
    }

    #[test]
    fn pointer_positions_map_to_whole_steps() {
        // 416 px wide, 0..150 MHz: the thumb centre runs from 8 to 408 px.
        assert_eq!(value_at(8.0, 416.0, 0.0, 150.0, 1.0), 0.0);
        assert_eq!(value_at(-30.0, 416.0, 0.0, 150.0, 1.0), 0.0);
        assert_eq!(value_at(408.0, 416.0, 0.0, 150.0, 1.0), 150.0);
        assert_eq!(value_at(900.0, 416.0, 0.0, 150.0, 1.0), 150.0);
        // Inverse of the drawing formula at the preset.
        let x = f64::from(thumb_x(416.0, fraction(0.0, 150.0, 100.0)));
        assert_eq!(value_at(x, 416.0, 0.0, 150.0, 1.0), 100.0);
        assert_eq!(value_at(208.4, 416.0, 0.0, 300.0, 1.0), 150.0);
        // The steps of the card: 5 MHz (core) and 10 MHz (memory).
        for px in 0..=416 {
            let core = value_at(px.into(), 416.0, 0.0, 150.0, 5.0);
            let memory = value_at(px.into(), 416.0, 0.0, 300.0, 10.0);
            assert_eq!((core % 5.0, memory % 10.0), (0.0, 0.0), "{px}");
        }
        assert_eq!(snap(-5.0, 0.0, 300.0, 10.0), 0.0);
        assert_eq!(snap(301.0, 0.0, 300.0, 10.0), 300.0);
        assert_eq!(snap(14.0, 0.0, 300.0, 10.0), 10.0);
        // The end of the range can be reached when it is not on a step.
        assert_eq!(value_at(408.0, 416.0, 0.0, 152.0, 5.0), 152.0);
    }

    #[test]
    fn keys_go_to_the_next_step() {
        let core = |v, steps| moved(v, steps, 0.0, 150.0, 5.0);
        assert_eq!((core(100.0, 1.0), core(100.0, -1.0)), (105.0, 95.0));
        assert_eq!((core(28.0, 1.0), core(28.0, -1.0)), (30.0, 25.0));
        assert_eq!((core(28.0, PAGE), core(28.0, -PAGE)), (50.0, 5.0));
        assert_eq!((core(150.0, 1.0), core(0.0, -1.0)), (150.0, 0.0));
        let memory = |v, steps| moved(v, steps, 0.0, 300.0, 10.0);
        assert_eq!((memory(223.0, 1.0), memory(223.0, -1.0)), (230.0, 220.0));
    }
}
