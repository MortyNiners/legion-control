//! The progress indicator: the `spinner` arc icon turning once per
//! second at a steady speed (`animation: spin 1s linear infinite`). It stands still when the
//! desktop turns animations off.

use std::cell::{Cell, RefCell};

use gtk::{glib, graphene, prelude::*, subclass::prelude::*};

use super::icon::Icon;

const PERIOD_US: i64 = 1_000_000;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Spinner {
        pub icon: RefCell<Option<Icon>>,
        pub tick: RefCell<Option<gtk::TickCallbackId>>,
        /// Rotation in degrees.
        pub angle: Cell<f32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Spinner {
        const NAME: &'static str = "LcSpinner";
        type Type = super::Spinner;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-spinner");
            klass.set_accessible_role(gtk::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for Spinner {
        fn dispose(&self) {
            if let Some(icon) = self.icon.take() {
                icon.unparent();
            }
        }
    }

    impl WidgetImpl for Spinner {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            match self.icon.borrow().as_ref() {
                Some(icon) => icon.measure(orientation, for_size),
                None => (0, 0, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if let Some(icon) = self.icon.borrow().as_ref() {
                icon.allocate(width, height, baseline, None);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let Some(icon) = self.icon.borrow().clone() else {
                return;
            };
            let obj = self.obj();
            let centre = graphene::Point::new(obj.width() as f32 / 2.0, obj.height() as f32 / 2.0);
            snapshot.save();
            snapshot.translate(&centre);
            snapshot.rotate(self.angle.get());
            snapshot.translate(&graphene::Point::new(-centre.x(), -centre.y()));
            obj.snapshot_child(&icon, snapshot);
            snapshot.restore();
        }

        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            if !obj.settings().is_gtk_enable_animations() {
                return;
            }
            let id = obj.add_tick_callback(|spinner, clock| {
                let phase = clock.frame_time().rem_euclid(PERIOD_US) as f32 / PERIOD_US as f32;
                spinner.imp().angle.set(phase * 360.0);
                spinner.queue_draw();
                glib::ControlFlow::Continue
            });
            self.tick.replace(Some(id));
        }

        fn unmap(&self) {
            if let Some(id) = self.tick.take() {
                id.remove();
            }
            self.parent_unmap();
        }
    }
}

glib::wrapper! {
    pub struct Spinner(ObjectSubclass<imp::Spinner>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Spinner {
    /// `size` is the icon box in px.
    pub fn new(size: i32) -> Self {
        let spinner: Self = glib::Object::new();
        let icon = Icon::new("spinner", size);
        icon.set_parent(&spinner);
        spinner.imp().icon.replace(Some(icon));
        spinner.set_valign(gtk::Align::Center);
        spinner
    }
}
