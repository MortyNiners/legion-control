//! Usage bar: a 6 px pill track with a coloured fill. Both parts are
//! drawn by CSS (`lc-meter`, `lc-meter > .fill.tone-*`), so they follow the theme by themselves.

use std::cell::Cell;

use gtk::{glib, prelude::*, subclass::prelude::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeterTone {
    Info,
    Warning,
    Positive,
    Negative,
}

impl MeterTone {
    fn class(self) -> &'static str {
        match self {
            MeterTone::Info => "tone-info",
            MeterTone::Warning => "tone-warning",
            MeterTone::Positive => "tone-positive",
            MeterTone::Negative => "tone-negative",
        }
    }
}

mod imp {
    use super::*;

    pub struct Meter {
        pub fill: gtk::Box,
        pub fraction: Cell<f64>,
    }

    impl Default for Meter {
        fn default() -> Self {
            let fill = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            fill.add_css_class("fill");
            Self {
                fill,
                fraction: Cell::new(0.0),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Meter {
        const NAME: &'static str = "LcMeter";
        type Type = super::Meter;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-meter");
            klass.set_accessible_role(gtk::AccessibleRole::Meter);
        }
    }

    impl ObjectImpl for Meter {
        fn constructed(&self) {
            self.parent_constructed();
            self.fill.set_parent(&*self.obj());
            self.obj().set_overflow(gtk::Overflow::Hidden);
        }

        fn dispose(&self) {
            self.fill.unparent();
        }
    }

    impl WidgetImpl for Meter {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            // Width and height come from CSS (`min-height: 6px`); the fill never adds to it.
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let w = (width as f64 * self.fraction.get().clamp(0.0, 1.0)).round() as i32;
            // GTK wants every child measured before it is allocated.
            let _ = self.fill.measure(gtk::Orientation::Horizontal, -1);
            self.fill.set_child_visible(w > 0);
            self.fill
                .size_allocate(&gtk::Allocation::new(0, 0, w, height), -1);
        }
    }
}

glib::wrapper! {
    pub struct Meter(ObjectSubclass<imp::Meter>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Meter {
    pub fn new(fraction: f64, tone: MeterTone) -> Self {
        let m: Self = glib::Object::new();
        m.set_hexpand(true);
        m.set_valign(gtk::Align::Center);
        m.set_value(fraction, tone);
        m
    }

    pub fn set_value(&self, fraction: f64, tone: MeterTone) {
        let imp = self.imp();
        if (imp.fraction.get() - fraction).abs() > f64::EPSILON {
            imp.fraction.set(fraction);
            self.queue_allocate();
        }
        for t in [
            MeterTone::Info,
            MeterTone::Warning,
            MeterTone::Positive,
            MeterTone::Negative,
        ] {
            if t == tone {
                imp.fill.add_css_class(t.class())
            } else {
                imp.fill.remove_css_class(t.class())
            }
        }
        self.update_property(&[
            gtk::accessible::Property::ValueMin(0.0),
            gtk::accessible::Property::ValueMax(100.0),
            gtk::accessible::Property::ValueNow(fraction * 100.0),
        ]);
    }
}
