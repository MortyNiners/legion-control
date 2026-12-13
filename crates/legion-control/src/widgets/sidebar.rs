//! Sidebar: brand row, "This device" card, eight navigation entries,
//! a divider, Settings and the system-service status line.
//!
//! The active entry gets the accent-soft fill from CSS; its 3 px accent marker sits 16 px left of
//! the entry, outside it, so this widget draws it in its own snapshot after the children.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gtk::{glib, graphene, gsk, pango::EllipsizeMode, prelude::*, subclass::prelude::*};

use super::{
    common::{Type, app_logo, dot, hbox, label, may_be_cut, pointer, set_mode_class, vbox},
    icon::Icon,
};
use crate::{
    data::{OutsideMode, ServiceStatus, UiModel},
    pages::PageId,
    strings,
    style::{self, tokens},
};

const MARKER_WIDTH: f32 = 3.0;
const MARKER_INSET: f32 = 10.0;
/// The row of the mode in the device card: the sidebar's 241 px without its padding (2 × 16) and the
/// card's border and padding (2 × 13).
const STATUS_WIDTH: i32 = 183;

type NavigateHandler = Rc<dyn Fn(PageId)>;

mod imp {
    use super::*;

    pub struct Sidebar {
        pub items: RefCell<Vec<(PageId, gtk::Button)>>,
        pub active: Cell<PageId>,
        pub handler: RefCell<Option<NavigateHandler>>,
        pub mode_dot: gtk::Box,
        pub mode_name: gtk::Label,
        /// The mode, "·" and the power source.
        pub status: gtk::Box,
        pub separator: gtk::Label,
        pub power: gtk::Label,
        /// The power source under the mode, where it has no room beside it.
        pub power_below: gtk::Label,
        pub model: gtk::Label,
        pub service_dot: gtk::Box,
        pub service_text: gtk::Label,
    }

    impl Default for Sidebar {
        fn default() -> Self {
            Self {
                items: RefCell::default(),
                active: Cell::new(PageId::Dashboard),
                handler: RefCell::default(),
                mode_dot: dot(),
                mode_name: gtk::Label::new(None),
                status: hbox(tokens::SPACE_2),
                separator: gtk::Label::new(Some("·")),
                power: gtk::Label::new(None),
                power_below: gtk::Label::new(None),
                model: label("", Type::Label),
                service_dot: dot(),
                service_text: gtk::Label::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Sidebar {
        const NAME: &'static str = "LcSidebar";
        type Type = super::Sidebar;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-sidebar");
            klass.set_layout_manager_type::<gtk::BoxLayout>();
            klass.set_accessible_role(gtk::AccessibleRole::Navigation);
        }
    }

    impl ObjectImpl for Sidebar {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            let layout = obj
                .layout_manager()
                .and_downcast::<gtk::BoxLayout>()
                .expect("box layout");
            layout.set_orientation(gtk::Orientation::Vertical);
            layout.set_spacing(20);
            obj.build();
            style::redraw_on_theme_change(&*obj);
        }

        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Sidebar {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.parent_snapshot(snapshot);
            let obj = self.obj();
            let active = self.active.get();
            let items = self.items.borrow();
            let Some((_, button)) = items.iter().find(|(id, _)| *id == active) else {
                return;
            };
            let Some(b) = button.compute_bounds(&*obj) else {
                return;
            };
            // `left: -16px` relative to the entry, i.e. the sidebar's own edge.
            let rect = graphene::Rect::new(
                b.x() - tokens::SPACE_4 as f32,
                b.y() + MARKER_INSET,
                MARKER_WIDTH,
                (b.height() - 2.0 * MARKER_INSET).max(0.0),
            );
            let zero = graphene::Size::zero();
            let r = graphene::Size::new(MARKER_WIDTH, MARKER_WIDTH);
            snapshot.push_rounded_clip(&gsk::RoundedRect::new(rect, zero, r, r, zero));
            snapshot.append_color(&style::rgba(style::palette().accent), &rect);
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct Sidebar(ObjectSubclass<imp::Sidebar>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Sidebar {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Sidebar {
    fn build(&self) {
        let imp = self.imp();

        // Brand row, a drag handle up to the sidebar's edges
        let brand = hbox(10);
        brand.add_css_class("brand");
        brand.append(&app_logo(24));
        brand.append(&label(strings::APP_NAME, Type::Heading));
        let beta = gtk::Label::new(Some(strings::BETA()));
        beta.add_css_class("beta");
        beta.set_hexpand(true);
        beta.set_halign(gtk::Align::End);
        beta.set_valign(gtk::Align::Center);
        brand.append(&beta);
        let handle = gtk::WindowHandle::builder().child(&brand).build();
        handle.set_parent(self);

        // This device
        let device = vbox(tokens::SPACE_2);
        device.add_css_class("device-card");
        device.append(&label(strings::THIS_DEVICE(), Type::Caption));
        imp.model.add_css_class("semibold");
        may_be_cut(&imp.model, EllipsizeMode::End);
        device.append(&imp.model);
        let status = &imp.status;
        status.add_css_class("t-caption");
        status.add_css_class("muted");
        status.append(&imp.mode_dot);
        imp.mode_name.add_css_class("ink");
        status.append(&imp.mode_name);
        status.append(&imp.separator);
        may_be_cut(&imp.power, EllipsizeMode::End);
        status.append(&imp.power);
        let below = &imp.power_below;
        below.add_css_class("t-caption");
        below.add_css_class("muted");
        below.set_xalign(0.0);
        may_be_cut(below, EllipsizeMode::End);
        below.set_visible(false);
        let lines = vbox(0);
        lines.append(status);
        lines.append(below);
        device.append(&lines);
        device.set_parent(self);

        // Navigation
        let nav = vbox(2);
        for page in &PageId::ALL[..PageId::ALL.len() - 1] {
            nav.append(&self.nav_item(*page));
        }
        nav.set_parent(self);

        let divider = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        divider.add_css_class("divider");
        divider.set_parent(self);

        self.nav_item(PageId::Settings).set_parent(self);

        let service = hbox(tokens::SPACE_2);
        service.add_css_class("service-status");
        service.add_css_class("t-caption");
        service.add_css_class("muted");
        service.append(&imp.service_dot);
        imp.service_text.set_wrap(true);
        imp.service_text.set_xalign(0.0);
        service.append(&imp.service_text);
        service.set_parent(self);

        self.set_active(PageId::Dashboard);
    }

    fn nav_item(&self, page: PageId) -> gtk::Button {
        let content = hbox(tokens::SPACE_3);
        content.append(&Icon::new(page.icon(), 20));
        let text = gtk::Label::new(Some(page.title()));
        text.set_xalign(0.0);
        may_be_cut(&text, EllipsizeMode::End);
        content.append(&text);
        let button = gtk::Button::new();
        button.add_css_class("nv");
        pointer(&button);
        button.set_child(Some(&content));
        let weak = self.downgrade();
        button.connect_clicked(move |_| {
            if let Some(sidebar) = weak.upgrade() {
                sidebar.set_active(page);
                let handler = sidebar.imp().handler.borrow().clone();
                if let Some(h) = handler {
                    h(page);
                }
            }
        });
        self.imp().items.borrow_mut().push((page, button.clone()));
        button
    }

    pub fn set_active(&self, page: PageId) {
        self.imp().active.set(page);
        for (id, button) in self.imp().items.borrow().iter() {
            if *id == page {
                button.add_css_class("on");
                button.update_state(&[gtk::accessible::State::Selected(Some(true))]);
            } else {
                button.remove_css_class("on");
                button.update_state(&[gtk::accessible::State::Selected(Some(false))]);
            }
        }
        self.queue_draw();
    }

    pub fn connect_navigate(&self, f: impl Fn(PageId) + 'static) {
        self.imp().handler.replace(Some(Rc::new(f)));
    }

    /// The mode and the power source in one row, or in two where a long mode name leaves the power source
    /// no room.
    fn set_status(&self, name: &str, power: &str) {
        let imp = self.imp();
        imp.mode_name.set_text(name);
        imp.power.set_text(power);
        imp.power_below.set_text(power);
        imp.separator.set_visible(true);
        imp.power.set_visible(true);
        let room = match imp.status.width() {
            0 => STATUS_WIDTH,
            width => width,
        };
        let beside = imp.status.measure(gtk::Orientation::Horizontal, -1).1 <= room;
        imp.separator.set_visible(beside);
        imp.power.set_visible(beside);
        imp.power_below.set_visible(!beside);
        let dot = imp.mode_dot.measure(gtk::Orientation::Horizontal, -1).1;
        imp.power_below.set_margin_start(dot + tokens::SPACE_2);
    }

    pub fn update(&self, m: &UiModel) {
        let imp = self.imp();
        imp.model.set_text(&m.device.model);
        let mode = m.thermal_mode();
        set_mode_class(&imp.mode_dot, mode);
        let extreme = m.outside_mode() == Some(OutsideMode::Extreme);
        let name = match mode {
            _ if extreme => strings::EXTREME_MODE(),
            Some(mode) => strings::mode_name(mode),
            None => strings::NO_VALUE,
        };
        let power = match m.power.ac_online {
            Some(true) => strings::PLUGGED_IN(),
            Some(false) => strings::ON_BATTERY(),
            None => "",
        };
        if imp.mode_name.text() != name || imp.power_below.text() != power {
            self.set_status(name, power);
        }
        let (class, text) = match &m.service {
            ServiceStatus::Running { .. } => ("st-ok", strings::SERVICE_RUNNING()),
            ServiceStatus::NotRunning { .. } => ("st-bad", strings::SERVICE_NOT_RUNNING()),
            ServiceStatus::Connecting => ("st-wait", strings::SERVICE_CONNECTING()),
            ServiceStatus::Starting => ("st-wait", strings::SERVICE_STARTING()),
        };
        for c in ["st-ok", "st-bad", "st-wait"] {
            imp.service_dot.remove_css_class(c);
        }
        imp.service_dot.add_css_class(class);
        imp.service_text.set_text(text);
    }
}
