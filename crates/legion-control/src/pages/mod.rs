//! The pages behind the sidebar entries.

pub mod battery;
pub mod dashboard;
pub mod game_tools;
pub mod graphics;
pub mod keyboard;
pub mod macros;
pub mod performance;
pub mod settings;
pub mod system;

pub use dashboard::Navigate;

use gtk::prelude::*;

use crate::{
    data::Controller,
    strings,
    style::tokens,
    widgets::{
        common::{Type, hbox, pointer, vbox, wrapping},
        icon::Icon,
    },
};

/// The sidebar destinations, in order. The GPU overclock is a card of Game tools
/// ([`Place::GpuOverclock`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PageId {
    Dashboard,
    Performance,
    Graphics,
    Battery,
    Keyboard,
    Macros,
    GameTools,
    System,
    Settings,
}

impl PageId {
    pub const ALL: [PageId; 9] = [
        Self::Dashboard,
        Self::Performance,
        Self::Graphics,
        Self::Battery,
        Self::Keyboard,
        Self::Macros,
        Self::GameTools,
        Self::System,
        Self::Settings,
    ];

    /// Stable id, used for `--screenshot <page>` and the GtkStack child names.
    pub fn id(self) -> &'static str {
        match self {
            Self::Dashboard => "dashboard",
            Self::Performance => "performance",
            Self::Graphics => "graphics",
            Self::Battery => "battery",
            Self::Keyboard => "keyboard",
            Self::Macros => "macros",
            Self::GameTools => "game-tools",
            Self::System => "system",
            Self::Settings => "settings",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Dashboard => strings::NAV_DASHBOARD(),
            Self::Performance => strings::NAV_PERFORMANCE(),
            Self::Graphics => strings::NAV_GRAPHICS(),
            Self::Battery => strings::NAV_BATTERY(),
            Self::Keyboard => strings::NAV_KEYBOARD(),
            Self::Macros => strings::NAV_MACROS(),
            Self::GameTools => strings::NAV_GAME_TOOLS(),
            Self::System => strings::NAV_SYSTEM(),
            Self::Settings => strings::NAV_SETTINGS(),
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Dashboard => strings::SUB_DASHBOARD(),
            Self::Performance => strings::SUB_PERFORMANCE(),
            Self::Graphics => strings::SUB_GRAPHICS(),
            Self::Battery => strings::SUB_BATTERY(),
            Self::Keyboard => strings::SUB_KEYBOARD(),
            Self::Macros => strings::SUB_MACROS(),
            Self::GameTools => strings::SUB_GAME_TOOLS(),
            Self::System => strings::SUB_SYSTEM(),
            Self::Settings => strings::SUB_SETTINGS(),
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Dashboard => "dashboard",
            Self::Performance => "gauge",
            Self::Graphics => "monitor",
            Self::Battery => "battery-bars",
            Self::Keyboard => "keyboard",
            Self::Macros => "command",
            Self::GameTools => "gamepad",
            Self::System => "chip",
            Self::Settings => "sliders-horizontal",
        }
    }
}

/// What `--page` and `--screenshot` open: a page, or a card of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Page(PageId),
    /// On Game tools; a page of its own before.
    GpuOverclock,
}

impl Place {
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "overclock" => Some(Self::GpuOverclock),
            id => PageId::from_id(id).map(Self::Page),
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Page(page) => page.id(),
            Self::GpuOverclock => "overclock",
        }
    }

    pub fn page(self) -> PageId {
        match self {
            Self::Page(page) => page,
            Self::GpuOverclock => PageId::GameTools,
        }
    }
}

/// Page title block: `.display` heading over a caption (gap 4).
pub fn title_block(page: PageId) -> gtk::Box {
    title_block_with(page, &wrapping(page.subtitle(), Type::Caption))
}

/// [`title_block`] with a caption that the page changes.
pub fn title_block_with(page: PageId, subtitle: &gtk::Label) -> gtk::Box {
    let b = vbox(4);
    let title = wrapping(page.title(), Type::Display);
    title.set_accessible_role(gtk::AccessibleRole::Heading);
    b.append(&title);
    b.append(subtitle);
    b
}

/// Text link to another page: its title with a chevron.
pub fn page_link(page: PageId, navigate: Navigate) -> gtk::Button {
    let link = gtk::Button::new();
    link.add_css_class("page-link");
    link.set_valign(gtk::Align::Center);
    link.set_halign(gtk::Align::Start);
    pointer(&link);
    let content = hbox(6);
    content.append(&wrapping(page.title(), Type::Label));
    content.append(&Icon::new("chevron-right", 16));
    link.set_child(Some(&content));
    link.update_property(&[gtk::accessible::Property::Label(page.title())]);
    link.connect_clicked(move |_| navigate(page));
    link
}

/// Page body: a column with the section gap (24 px) and page padding (`.pg`, 32 px).
/// The padding is set as margins so the narrow breakpoint can change it with property setters
/// (see `window.rs`), which take effect within the same layout pass.
pub fn page_box() -> gtk::Box {
    let page = vbox(tokens::SPACE_6);
    page.set_margin_top(tokens::SPACE_8);
    page.set_margin_bottom(tokens::SPACE_8);
    page.set_margin_start(tokens::SPACE_8);
    page.set_margin_end(tokens::SPACE_8);
    page
}

/// Scrolls a page vertically.
pub fn scroller(content: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let s = gtk::ScrolledWindow::new();
    s.set_hscrollbar_policy(gtk::PolicyType::Never);
    s.set_child(Some(content));
    s.set_vexpand(true);
    s
}

/// Tells `report` whether a page can be seen: it is mapped, and the window is not suspended
/// (minimised, on another workspace, behind the lock screen).
pub(crate) fn on_screen(root: &gtk::ScrolledWindow, report: impl Fn(bool) + Clone + 'static) {
    let window = |root: &gtk::ScrolledWindow| root.root().and_downcast::<gtk::Window>();
    let r = report.clone();
    root.connect_map(move |root| {
        r(window(root).is_none_or(|w| !w.is_suspended()));
    });
    let r = report.clone();
    root.connect_unmap(move |_| r(false));
    root.connect_root_notify(move |root| {
        let Some(window) = window(root) else { return };
        let (r, root) = (report.clone(), root.downgrade());
        window.connect_suspended_notify(move |window| {
            // Gone when the window's content was made again.
            if let Some(root) = root.upgrade() {
                r(root.is_mapped() && !window.is_suspended());
            }
        });
    });
}

/// Builds the page behind a sidebar entry: (scrolling root, padded page column).
pub fn build(
    page: PageId,
    ctrl: &Controller,
    navigate: Navigate,
) -> (gtk::ScrolledWindow, gtk::Box) {
    let built = match page {
        PageId::Dashboard => {
            let d = dashboard::Dashboard::new(ctrl, navigate);
            (d.root, d.page)
        }
        PageId::Performance => performance::build(ctrl, navigate),
        PageId::Graphics => graphics::build(ctrl, navigate),
        PageId::Battery => battery::build(ctrl, navigate),
        PageId::Keyboard => keyboard::build(ctrl, navigate),
        PageId::System => system::build(ctrl, navigate),
        PageId::Settings => settings::build(ctrl, navigate),
        PageId::Macros => macros::build(ctrl, navigate),
        PageId::GameTools => game_tools::build(ctrl, navigate),
    };
    // The pages that show what the desktop does: somebody may have changed it outside the app.
    if matches!(
        page,
        PageId::Dashboard | PageId::Performance | PageId::Graphics | PageId::Battery
    ) {
        let ctrl = ctrl.clone();
        built.1.connect_map(move |_| ctrl.look_at_desktop());
    }
    built
}
