//! Toggle switch: 40×24 pill, 18 px knob inset by 3 px, knob slides in
//! 150 ms. GtkSwitch sizes its slider from half its width, which cannot give exactly this
//! geometry, so this is a small custom widget. Colours come from CSS (`lc-toggle`, `.on`).
//!
//! `user-toggled(bool)` fires only for user input; [`Toggle::set_active`] never emits it, so model
//! updates cannot loop back into daemon calls.

use std::{cell::Cell, sync::OnceLock};

use adw::prelude::*;
use gtk::{gdk, glib, subclass::prelude::*};

const INSET: i32 = 3;

mod imp {
    use glib::subclass::Signal;

    use super::*;

    pub struct Toggle {
        pub knob: gtk::Box,
        pub active: Cell<bool>,
        /// Knob position 0.0 (off) … 1.0 (on), animated.
        pub pos: Cell<f64>,
        pub animation: std::cell::OnceCell<adw::TimedAnimation>,
    }

    impl Default for Toggle {
        fn default() -> Self {
            let knob = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            knob.add_css_class("knob");
            knob.set_can_target(false);
            Self {
                knob,
                active: Cell::new(false),
                pos: Cell::new(0.0),
                animation: Default::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Toggle {
        const NAME: &'static str = "LcToggle";
        type Type = super::Toggle;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-toggle");
            klass.set_accessible_role(gtk::AccessibleRole::Switch);
        }
    }

    impl ObjectImpl for Toggle {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    Signal::builder("user-toggled")
                        .param_types([bool::static_type()])
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            self.knob.set_parent(&*obj);
            obj.set_focusable(true);
            crate::widgets::common::pointer(&*obj);
            obj.set_valign(gtk::Align::Center);
            obj.set_halign(gtk::Align::End);

            let target = adw::CallbackAnimationTarget::new(glib::clone!(
                #[weak]
                obj,
                move |v| {
                    obj.imp().pos.set(v);
                    obj.queue_allocate();
                }
            ));
            let anim = adw::TimedAnimation::new(&*obj, 0.0, 1.0, 150, target);
            anim.set_easing(adw::Easing::EaseOutCubic);
            let _ = self.animation.set(anim);

            let click = gtk::GestureClick::new();
            click.connect_released(glib::clone!(
                #[weak]
                obj,
                move |gesture, _, _, _| {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    obj.user_toggle();
                }
            ));
            obj.add_controller(click);

            let keys = gtk::EventControllerKey::new();
            keys.connect_key_pressed(glib::clone!(
                #[weak]
                obj,
                #[upgrade_or]
                glib::Propagation::Proceed,
                move |_, key, _, _| match key {
                    gdk::Key::space
                    | gdk::Key::Return
                    | gdk::Key::KP_Enter
                    | gdk::Key::ISO_Enter => {
                        obj.user_toggle();
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            ));
            obj.add_controller(keys);
            obj.sync_state();
        }

        fn dispose(&self) {
            self.knob.unparent();
        }
    }

    impl WidgetImpl for Toggle {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            // The track size is CSS min-width/min-height; ask for at least knob + insets.
            let (min, _, _, _) = self.knob.measure(orientation, -1);
            let s = min + 2 * INSET;
            (s, s, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let (kw, _, _, _) = self.knob.measure(gtk::Orientation::Horizontal, -1);
            let (kh, _, _, _) = self.knob.measure(gtk::Orientation::Vertical, -1);
            let travel = (width - 2 * INSET - kw).max(0) as f64;
            let x = INSET + (travel * self.pos.get()).round() as i32;
            let y = (height - kh) / 2;
            self.knob
                .size_allocate(&gtk::Allocation::new(x, y, kw, kh), -1);
        }
    }
}

glib::wrapper! {
    pub struct Toggle(ObjectSubclass<imp::Toggle>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Toggle {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Toggle {
    pub fn is_active(&self) -> bool {
        self.imp().active.get()
    }

    /// Programmatic update (from the model). Does not emit `user-toggled`.
    pub fn set_active(&self, active: bool) {
        if self.imp().active.get() == active {
            return;
        }
        self.imp().active.set(active);
        self.sync_state();
    }

    pub fn connect_user_toggled<F: Fn(&Self, bool) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_closure(
            "user-toggled",
            false,
            glib::closure_local!(move |t: &Toggle, active: bool| f(t, active)),
        )
    }

    fn user_toggle(&self) {
        if !self.is_sensitive() {
            return;
        }
        let active = !self.is_active();
        self.set_active(active);
        self.emit_by_name::<()>("user-toggled", &[&active]);
    }

    fn sync_state(&self) {
        let imp = self.imp();
        let active = imp.active.get();
        if active {
            self.add_css_class("on")
        } else {
            self.remove_css_class("on")
        }
        self.update_state(&[gtk::accessible::State::Checked(if active {
            gtk::AccessibleTristate::True
        } else {
            gtk::AccessibleTristate::False
        })]);
        let target = if active { 1.0 } else { 0.0 };
        match imp.animation.get() {
            Some(anim) if self.is_mapped() => {
                anim.set_value_from(imp.pos.get());
                anim.set_value_to(target);
                anim.play();
            }
            _ => {
                imp.pos.set(target);
                self.queue_allocate();
            }
        }
    }
}
