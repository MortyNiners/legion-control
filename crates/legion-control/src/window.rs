//! Main view and window.
//!
//! [`MainView`] is an `AdwBreakpointBin` (so the narrow layout follows the size of the view
//! itself, which the screenshot mode relies on) holding an `AdwOverlaySplitView`: the sidebar is
//! pinned beside the content above 720 px and becomes an overlay below, opened from the top bar's
//! menu button.
//!
//! The app has no title bar. In a real window the controls sit in a pinned strip that takes the
//! place of the page's 32 px top padding in the wide layout, and at the end of the narrow top bar.
//! Both bars stay put while the page scrolls below them, so nothing ever slides under the window
//! controls; once the page is scrolled, the bar gets a hairline in the border colour. The two bars
//! and the sidebar's brand header are the window's drag handles, like a title bar; nothing else
//! is, so a drag on a slider stays a drag on it.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{glib, pango::EllipsizeMode};
use legion_control_core::{ThermalMode, ids};

use crate::{
    data::{Controller, OutsideMode, UiModel},
    pages::{PageId, Place, game_tools, settings},
    strings, updates,
    widgets::{
        common::{Badge, Type, app_logo, hbox, label, may_be_cut, pointer, set_mode_class, vbox},
        icon::Icon,
        notice::Notices,
        sidebar::Sidebar,
    },
};

/// Width below which the layout switches to the narrow one (`max-width: 720px` in CSS terms).
pub const NARROW_MAX_WIDTH: f64 = 720.0;
/// For what CSS sets in the narrow layout: `.lc-root.narrow`.
pub const NARROW: &str = "narrow";
/// Sidebar column: 240 px plus its 1 px right border.
const SIDEBAR_WIDTH: f64 = 241.0;
/// What the narrow top bar of the smallest window has for the name of the mode.
const MODE_WIDTH: i32 = 88;

pub struct MainView {
    pub root: adw::BreakpointBin,
    split: adw::OverlaySplitView,
    sidebar: Sidebar,
    stack: gtk::Stack,
}

impl MainView {
    /// `chrome`: show window controls (off for screenshots).
    pub fn new(ctrl: &Controller, chrome: bool) -> Rc<Self> {
        let root = adw::BreakpointBin::new();
        root.add_css_class("lc-root");
        root.set_size_request(360, 360);

        let sidebar = Sidebar::default();
        let sidebar_scroll = gtk::ScrolledWindow::new();
        sidebar_scroll.set_hscrollbar_policy(gtk::PolicyType::Never);
        sidebar_scroll.set_child(Some(&sidebar));

        let split = adw::OverlaySplitView::new();
        split.set_sidebar_width_unit(adw::LengthUnit::Px);
        split.set_min_sidebar_width(SIDEBAR_WIDTH);
        split.set_max_sidebar_width(SIDEBAR_WIDTH);
        split.set_sidebar(Some(&sidebar_scroll));

        // Narrow top bar (`.mbar`): menu button, brand, current mode.
        let mbar = hbox(12);
        mbar.add_css_class("mbar");
        mbar.set_visible(false);
        let menu = gtk::Button::new();
        menu.add_css_class("btn");
        menu.add_css_class("btn-q");
        menu.add_css_class("btn-i");
        pointer(&menu);
        menu.set_child(Some(&Icon::new("menu", 20)));
        menu.set_tooltip_text(Some(strings::NAV_OPEN()));
        menu.update_property(&[gtk::accessible::Property::Label(strings::NAV_OPEN())]);
        let s = split.downgrade();
        menu.connect_clicked(move |_| {
            if let Some(split) = s.upgrade() {
                split.set_show_sidebar(true);
            }
        });
        mbar.append(&menu);
        mbar.append(&app_logo(24));
        // It gives way first, then a long name of the mode (`set_mode`).
        let name = label(strings::APP_NAME, Type::Heading);
        may_be_cut(&name, EllipsizeMode::End);
        mbar.append(&name);
        let mode_badge = Badge::with_dot("");
        mode_badge.root.set_hexpand(true);
        mode_badge.root.set_halign(gtk::Align::End);
        mbar.append(&mode_badge.root);
        if chrome {
            mbar.append(&gtk::WindowControls::new(gtk::PackType::End));
        }

        // Wide layout: the strip with the window controls, above the scrolling page.
        let wbar = hbox(0);
        wbar.add_css_class("wbar");
        wbar.set_visible(chrome);
        let wide_controls = gtk::WindowControls::new(gtk::PackType::End);
        wide_controls.set_hexpand(true);
        wide_controls.set_halign(gtk::Align::End);
        wbar.append(&wide_controls);

        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        let navigate: Rc<dyn Fn(PageId)> = {
            let stack = stack.downgrade();
            let sidebar = sidebar.downgrade();
            let split = split.downgrade();
            Rc::new(move |page: PageId| {
                if let (Some(stack), Some(sidebar), Some(split)) =
                    (stack.upgrade(), sidebar.upgrade(), split.upgrade())
                {
                    show_page(&stack, &sidebar, &split, page);
                }
            })
        };

        let mut page_boxes = Vec::new();
        for page in PageId::ALL {
            let (scroller, page_box) = crate::pages::build(page, ctrl, navigate.clone());
            stack.add_titled(&scroller, Some(page.id()), page.title());
            if chrome {
                // The strip is the top padding.
                page_box.set_margin_top(0);
            }
            let stack_weak = stack.downgrade();
            let bars = [mbar.downgrade(), wbar.downgrade()];
            scroller.vadjustment().connect_value_changed(move |_| {
                if let Some(stack) = stack_weak.upgrade() {
                    mark_scrolled(&stack, &bars);
                }
            });
            page_boxes.push(page_box);
        }
        let bars = [mbar.downgrade(), wbar.downgrade()];
        stack.connect_visible_child_notify(move |stack| mark_scrolled(stack, &bars));

        let content = vbox(0);
        for bar in [&mbar, &wbar] {
            content.append(&gtk::WindowHandle::builder().child(bar).build());
        }
        // The notice of a new version, above the page, with its sides.
        let news = updates::banner();
        news.set_margin_start(32);
        news.set_margin_end(32);
        news.set_margin_top(if chrome { 0 } else { 24 });
        news.set_margin_bottom(8);
        content.append(&news);
        content.append(&stack);
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&content));
        let notices = Notices::new(ctrl);
        overlay.add_overlay(&notices.root);
        updates::show_preview(&overlay, ctrl);
        root.add_controller(crate::shortcuts::undo_controller(ctrl));
        split.set_content(Some(&overlay));
        root.set_child(Some(&split));

        let breakpoint = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            NARROW_MAX_WIDTH,
            adw::LengthUnit::Px,
        ));
        breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
        breakpoint.add_setter(&mbar, "visible", Some(&true.to_value()));
        if chrome {
            breakpoint.add_setter(&wbar, "visible", Some(&false.to_value()));
        }
        for prop in ["margin-start", "margin-end"] {
            breakpoint.add_setter(&news, prop, Some(&16.to_value()));
        }
        // `.pg` padding drops to 16 px. The pinned top bar above the page provides 12 + 36 + 8, so
        // the header still starts 24 px below the bar's buttons.
        for page in &page_boxes {
            for (prop, px) in [
                ("margin-top", 16),
                ("margin-start", 16),
                ("margin-end", 16),
                ("margin-bottom", 16),
            ] {
                breakpoint.add_setter(page, prop, Some(&px.to_value()));
            }
        }
        let r = root.downgrade();
        breakpoint.connect_apply(move |_| {
            if let Some(root) = r.upgrade() {
                root.add_css_class(NARROW);
            }
        });
        let r = root.downgrade();
        breakpoint.connect_unapply(move |_| {
            if let Some(root) = r.upgrade() {
                root.remove_css_class(NARROW);
            }
        });
        root.add_breakpoint(breakpoint);

        {
            let stack = stack.downgrade();
            let split_weak = split.downgrade();
            sidebar.connect_navigate(move |page| {
                if let (Some(stack), Some(split)) = (stack.upgrade(), split_weak.upgrade()) {
                    stack.set_visible_child_name(page.id());
                    if split.is_collapsed() {
                        split.set_show_sidebar(false);
                    }
                }
            });
        }

        let sb = sidebar.clone();
        ctrl.subscribe(move |m: &UiModel| {
            sb.update(m);
            let mode = m.thermal_mode();
            let extreme = m.outside_mode() == Some(OutsideMode::Extreme);
            set_mode(&mode_badge, mode, extreme);
        });

        Rc::new(Self {
            root,
            split,
            sidebar,
            stack,
        })
    }

    /// The page on screen.
    pub fn page(&self) -> PageId {
        let name = self.stack.visible_child_name();
        let page = name.and_then(|name| PageId::from_id(&name));
        page.unwrap_or(PageId::Dashboard)
    }

    /// Puts the focus on the list of languages, as before the view was made again.
    pub fn focus_language(&self) {
        if let Some(page) = self.stack.visible_child() {
            let _ = page.activate_action(settings::FOCUS_LANGUAGE, None);
        }
    }

    pub fn show(&self, place: Place) {
        show_page(&self.stack, &self.sidebar, &self.split, place.page());
        if let (Place::GpuOverclock, Some(page)) = (place, self.stack.visible_child()) {
            let _ = page.activate_action(game_tools::SHOW_OVERCLOCK, None);
        }
    }
}

/// The mode in the narrow top bar: whole, unless the window is too narrow for a long name.
/// `extreme`: the firmware runs Extreme, turned on outside the app.
fn set_mode(badge: &Badge, mode: Option<ThermalMode>, extreme: bool) {
    let name = match mode {
        _ if extreme => strings::EXTREME_MODE(),
        Some(mode) => strings::mode_name(mode),
        None => strings::NO_VALUE,
    };
    let label = &badge.label;
    if label.text() != name {
        badge.set_text(name);
        label.set_ellipsize(EllipsizeMode::End);
        label.set_width_request(-1);
        let whole = label.measure(gtk::Orientation::Horizontal, -1).1;
        label.set_width_request(whole.min(MODE_WIDTH));
    }
    if let Some(dot) = &badge.dot {
        set_mode_class(dot, mode);
    }
}

/// Hairline under the pinned bars while the visible page is scrolled.
fn mark_scrolled(stack: &gtk::Stack, bars: &[glib::WeakRef<gtk::Box>]) {
    let scrolled = stack
        .visible_child()
        .and_downcast::<gtk::ScrolledWindow>()
        .is_some_and(|s| s.vadjustment().value() > 0.0);
    for bar in bars.iter().filter_map(glib::WeakRef::upgrade) {
        if scrolled {
            bar.add_css_class("scrolled");
        } else {
            bar.remove_css_class("scrolled");
        }
    }
}

fn show_page(stack: &gtk::Stack, sidebar: &Sidebar, split: &adw::OverlaySplitView, page: PageId) {
    stack.set_visible_child_name(page.id());
    sidebar.set_active(page);
    if split.is_collapsed() {
        split.set_show_sidebar(false);
    }
}

/// The application window. There is no header bar: [`MainView`] has the window
/// controls and the drag handles.
pub fn build(
    app: &adw::Application,
    ctrl: &Controller,
    place: Place,
) -> (adw::ApplicationWindow, Rc<MainView>) {
    let view = MainView::new(ctrl, true);
    view.show(place);

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(strings::APP_NAME)
        .icon_name(ids::APP_ID)
        .default_width(1280)
        .default_height(860)
        .content(&view.root)
        .build();
    window.add_css_class("lc-window");
    // The pages subscribe to the controller and its callbacks hold the widgets: release both
    // with the window.
    let c = ctrl.clone();
    window.connect_destroy(move |_| c.shutdown());
    (window, view)
}

/// Makes the window's content again in the app's language, with the same page.
pub fn translate(
    window: &adw::ApplicationWindow,
    ctrl: &Controller,
    old: &MainView,
) -> Rc<MainView> {
    ctrl.release_views();
    let view = MainView::new(ctrl, true);
    view.show(Place::Page(old.page()));
    window.set_content(Some(&view.root));
    view.focus_language();
    view
}
