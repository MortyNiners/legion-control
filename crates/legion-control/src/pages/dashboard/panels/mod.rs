//! The tiles of "System status" open: a click shows more about that component in a panel right
//! below the tile's row ([`AutoGrid::push_with_panel`]). One is open at a time; the tile again or
//! Escape closes it.
//!
//! What is open is in the model ([`Controller::open_tile`]), what a panel says in [`content`]. A
//! panel opens when its first reading is there, which takes a moment for a load or a speed, so it has
//! its full height at once. The readings that follow only change texts and bars.

mod content;
mod strings;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use gtk::{
    gdk, glib,
    pango::{EllipsizeMode, WrapMode},
    prelude::*,
};

use content::{Line, Section, Shape};

use super::{Navigate, PageId, page_link};
use crate::{
    data::{Controller, UiModel, details::Tile},
    style::tokens,
    widgets::{
        common::{Type, hbox, label, may_be_cut, pointer, vbox, wrapping},
        flex::FlexWrap,
        grid::AutoGrid,
        icon::Icon,
        meter::{Meter, MeterTone},
    },
};

/// How long a panel takes to open or close.
const MOTION: Duration = Duration::from_millis(200);
/// A panel opens without a reading when the first one takes longer than this.
const PATIENCE: Duration = Duration::from_millis(600);
/// A bar this short can still be read; the label beside it gives way first.
const MIN_BAR: i32 = 48;

/// Where the thing is set.
fn settings_page(tile: Tile) -> Option<PageId> {
    match tile {
        Tile::Cpu | Tile::Fans => Some(PageId::Performance),
        Tile::Gpu => Some(PageId::Graphics),
        Tile::Power => Some(PageId::Battery),
        Tile::Memory | Tile::Storage => None,
    }
}

/// The header row of a tile.
pub struct Head {
    pub root: gtk::Box,
    pub title: gtk::Label,
}

/// The tiles with their panels, in the order of [`Tile::ALL`].
pub struct Panels {
    ctrl: Controller,
    grid: AutoGrid,
    tiles: RefCell<Vec<(gtk::Button, Panel)>>,
    /// The panel on screen. It follows the open tile with the first reading.
    shown: Cell<Option<usize>>,
    /// Counts the changes of tile, for the one that [`PATIENCE`] is about.
    asked: Cell<(Option<usize>, u32)>,
}

impl Panels {
    pub fn new(ctrl: &Controller, grid: &AutoGrid) -> Rc<Self> {
        Rc::new(Self {
            ctrl: ctrl.clone(),
            grid: grid.clone(),
            tiles: RefCell::default(),
            shown: Cell::default(),
            asked: Cell::default(),
        })
    }

    /// Adds the next tile; `content` has its header row.
    pub fn push(&self, tile: Tile, content: &gtk::Box, head: &Head, navigate: &Navigate) {
        let chevron = Icon::new("chevron-right", 16);
        chevron.add_css_class("tile-chevron");
        head.root.append(&chevron);
        let button = gtk::Button::new();
        button.add_css_class("link-card");
        button.add_css_class("tile");
        button.set_child(Some(content));
        pointer(&button);
        let ctrl = self.ctrl.clone();
        button.connect_clicked(move |_| {
            let open = ctrl.with_model(|m| m.open_tile) == Some(tile);
            ctrl.open_tile((!open).then_some(tile));
        });

        let link = settings_page(tile).map(|page| page_link(page, navigate.clone()));
        let panel = Panel::new(link);
        self.grid.push_with_panel(&button, &panel.root);
        use gtk::accessible::{Property, Relation, State};
        button.update_relation(&[
            Relation::LabelledBy(&[head.title.upcast_ref()]),
            Relation::Controls(&[panel.body.upcast_ref()]),
        ]);
        // What the tile says, read out with its name: as it is now, not again with every reading.
        let (title, rows) = (head.title.clone(), content.clone());
        button.connect_has_focus_notify(move |button| {
            if button.has_focus() {
                let mut texts = Vec::new();
                visible_texts(rows.upcast_ref(), &title, &mut texts);
                button.update_property(&[Property::Description(&texts.join(", "))]);
            }
        });
        button.update_state(&[State::Expanded(Some(false))]);
        panel
            .body
            .update_relation(&[Relation::LabelledBy(&[head.title.upcast_ref()])]);
        self.tiles.borrow_mut().push((button, panel));
    }

    /// Shows or hides a tile (the GPU's on a laptop without a discrete GPU). The grid lays out
    /// only the visible ones.
    pub fn set_tile_visible(&self, tile: Tile, visible: bool) {
        let tiles = self.tiles.borrow();
        // The property, not `is_visible`: before the window is shown nothing "is visible", and the
        // first frame (the only one a screenshot paints) would keep the tile.
        if let Some((button, _)) = tiles.get(tile as usize)
            && button.get_visible() != visible
        {
            button.set_visible(visible);
        }
    }

    /// Escape closes the panel while `page` is on screen, wherever the focus is: leaving the narrow
    /// layout moves it to the sidebar.
    pub fn close_with_escape(self: &Rc<Self>, page: &gtk::ScrolledWindow) {
        let panels = Rc::downgrade(self);
        page.connect_root_notify(move |page| {
            let Some(window) = page.root() else { return };
            let keys = gtk::EventControllerKey::new();
            let (panels, page) = (panels.clone(), page.downgrade());
            keys.connect_key_pressed(move |_, key, _, _| {
                let on_screen = page
                    .upgrade()
                    .is_some_and(|page| page.is_mapped() && !is_behind_sidebar(&page));
                let closed = key == gdk::Key::Escape
                    && on_screen
                    && panels.upgrade().is_some_and(|panels| panels.close());
                if closed {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            window.add_controller(keys);
        });
    }

    /// False if none is open.
    fn close(&self) -> bool {
        let Some(tile) = self.ctrl.with_model(|m| m.open_tile) else {
            return false;
        };
        {
            // The focus must not vanish with the panel.
            let tiles = self.tiles.borrow();
            let (button, panel) = &tiles[tile as usize];
            if panel.root.focus_child().is_some() {
                button.grab_focus();
            }
        }
        self.ctrl.open_tile(None);
        true
    }

    pub fn update(self: &Rc<Self>, m: &UiModel) {
        let open = m.open_tile.map(|tile| tile as usize);
        let (asked, n) = self.asked.get();
        if asked != open {
            self.asked.set((open, n + 1));
            for i in [asked, open].into_iter().flatten() {
                self.mark(i, Some(i) == open);
            }
        }
        let Some(i) = open else {
            return self.show(None);
        };
        if let Some(detail) = &m.detail {
            let late = {
                let panel = &self.tiles.borrow()[i].1;
                panel.set(&content::sections(m, detail))
            };
            self.show(Some(i));
            if late {
                self.bring_into_view(i, None);
            }
        } else if asked != open {
            let panels = Rc::downgrade(self);
            glib::timeout_add_local_once(PATIENCE, move || {
                let panels = panels.upgrade();
                if let Some(panels) = panels.filter(|p| p.asked.get() == (open, n + 1)) {
                    panels.show_without_reading(i);
                }
            });
        }
    }

    fn mark(&self, i: usize, open: bool) {
        let button = &self.tiles.borrow()[i].0;
        let moves = !motion(button).is_zero();
        for (class, on) in [("open", open), ("moves", moves)] {
            if on {
                button.add_css_class(class);
            } else {
                button.remove_css_class(class);
            }
        }
        button.update_state(&[gtk::accessible::State::Expanded(Some(open))]);
    }

    fn show_without_reading(&self, i: usize) {
        if self.shown.get() != Some(i) {
            self.tiles.borrow()[i].1.set_waiting();
            self.show(Some(i));
        }
    }

    /// Opens panel `next` and closes the one before. Within one row the panel stays in its place and
    /// only says something else.
    fn show(&self, next: Option<usize>) {
        let before = self.shown.replace(next);
        if before == next {
            return;
        }
        let same_row = before
            .zip(next)
            .is_some_and(|(a, b)| self.top(a) == self.top(b));
        let motion = if same_row {
            Duration::ZERO
        } else {
            motion(&self.grid)
        };
        {
            let tiles = self.tiles.borrow();
            for (i, reveal) in [(before, false), (next, true)] {
                let Some(i) = i else { continue };
                let root = &tiles[i].1.root;
                root.set_transition_duration(motion.as_millis() as u32);
                root.set_reveal_child(reveal);
            }
        }
        if let Some(i) = next {
            self.bring_into_view(i, before);
        }
    }

    /// Where tile `i` is in the grid.
    fn top(&self, i: usize) -> Option<f32> {
        let tiles = self.tiles.borrow();
        tiles[i].0.compute_bounds(&self.grid).map(|b| b.y())
    }

    /// Scrolls the page just enough to show tile `i` with its panel, while that opens and the one of
    /// tile `closing` closes.
    fn bring_into_view(&self, i: usize, closing: Option<usize>) {
        let page = self.grid.ancestor(gtk::ScrolledWindow::static_type());
        let Some(page) = page.and_downcast::<gtk::ScrolledWindow>() else {
            return;
        };
        let laid_out = page.is_mapped() && self.grid.width() > 0;
        let tiles = self.tiles.borrow();
        let (button, panel) = &tiles[i];
        let Some(bounds) = button.compute_bounds(&page).filter(|_| laid_out) else {
            return;
        };
        let scroll = page.vadjustment();
        let from = scroll.value();
        let mut top = from + f64::from(bounds.y());
        if let Some(closing) = closing.filter(|c| self.top(*c) < self.top(i)) {
            top -= f64::from(tiles[closing].1.root.height());
        }
        let open = panel
            .body
            .measure(gtk::Orientation::Vertical, self.grid.width());
        let bottom = top + f64::from(bounds.height()) + f64::from(open.1);
        let margin = f64::from(tokens::SPACE_4);
        let to = scroll_target(from, scroll.page_size(), top - margin, bottom + margin);
        if (to - from).abs() >= 1.0 {
            scroll_to(&page, to);
        }
    }
}

/// The narrow layout's sidebar lies over the page: Escape is for closing that.
fn is_behind_sidebar(page: &gtk::ScrolledWindow) -> bool {
    page.ancestor(adw::OverlaySplitView::static_type())
        .and_downcast::<adw::OverlaySplitView>()
        .is_some_and(|split| split.is_collapsed() && split.shows_sidebar())
}

/// [`MOTION`], or nothing when the desktop asks for no animations or for less motion. GTK has the
/// second setting since 4.20, and leaves it to the app what it stops.
fn motion(widget: &impl IsA<gtk::Widget>) -> Duration {
    const REDUCED: &str = "gtk-interface-reduced-motion";
    let settings = widget.settings();
    let reduced = settings.find_property(REDUCED).is_some() && {
        let value = settings.property_value(REDUCED);
        glib::EnumValue::from_value(&value).is_some_and(|(_, v)| v.nick() == "reduce")
    };
    if reduced || !settings.is_gtk_enable_animations() {
        Duration::ZERO
    } else {
        MOTION
    }
}

/// The labels in `widget` without `title`.
fn visible_texts(widget: &gtk::Widget, title: &gtk::Label, texts: &mut Vec<glib::GString>) {
    if !widget.is_visible() || widget == title {
        return;
    }
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        texts.push(label.text());
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        visible_texts(&c, title, texts);
        child = c.next_sibling();
    }
}

/// The scroll position closest to `value` that shows `top` to `bottom`, or at least the top.
fn scroll_target(value: f64, page_size: f64, top: f64, bottom: f64) -> f64 {
    value.max(bottom - page_size).min(top).max(0.0)
}

/// Scrolls along with an opening panel. The page reaches its new height only with the last frame, so
/// the end may take one more.
fn scroll_to(page: &gtk::ScrolledWindow, to: f64) {
    const SPARE_FRAMES: u32 = 3;
    let scroll = page.vadjustment();
    let from = scroll.value();
    let motion = motion(page).as_micros() as f64;
    let start = Cell::new(None);
    let spare = Cell::new(SPARE_FRAMES);
    page.add_tick_callback(move |_, clock| {
        let now = clock.frame_time();
        let start = start.get().unwrap_or_else(|| {
            start.set(Some(now));
            now
        });
        let left = 1.0 - ((now - start) as f64 / motion.max(1.0)).min(1.0);
        // Ease out, like the panel.
        scroll.set_value(to + (from - to) * left.powi(3));
        if left > 0.0 || (scroll.value() - to).abs() >= 1.0 && spare.replace(spare.get() - 1) > 0 {
            glib::ControlFlow::Continue
        } else {
            glib::ControlFlow::Break
        }
    });
}

/// What opens below a tile.
struct Panel {
    root: gtk::Revealer,
    body: gtk::Box,
    waiting: gtk::Label,
    columns: FlexWrap,
    /// Made when they are first needed, then only updated.
    sections: RefCell<Vec<SectionView>>,
}

impl Panel {
    fn new(link: Option<gtk::Button>) -> Self {
        let body = vbox(tokens::SPACE_4);
        body.add_css_class("tile-panel");
        body.set_accessible_role(gtk::AccessibleRole::Group);
        // The grid's gap, as a part of what opens.
        body.set_margin_top(tokens::SPACE_3);
        let waiting = label(strings::READING(), Type::Caption);
        waiting.set_visible(false);
        body.append(&waiting);
        let columns = FlexWrap::new(tokens::SPACE_6);
        body.append(&columns);
        if let Some(link) = link {
            body.append(&link);
        }
        let root = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .child(&body)
            .build();
        Self {
            root,
            body,
            waiting,
            columns,
            sections: RefCell::default(),
        }
    }

    /// True when this ends the waiting.
    fn set(&self, content: &[Section]) -> bool {
        let mut views = self.sections.borrow_mut();
        for section in &content[views.len().min(content.len())..] {
            let view = SectionView::new(section.shape);
            let Shape { basis, grow, .. } = section.shape;
            self.columns.push_flex(&view.root, Some(basis), grow);
            views.push(view);
        }
        for (i, view) in views.iter().enumerate() {
            view.set(content.get(i));
        }
        self.columns.set_visible(true);
        let late = self.waiting.get_visible();
        self.waiting.set_visible(false);
        late
    }

    fn set_waiting(&self) {
        self.columns.set_visible(false);
        self.waiting.set_visible(true);
    }
}

struct SectionView {
    root: gtk::Box,
    head: gtk::Box,
    title: gtk::Label,
    caption: gtk::Label,
    lines: AutoGrid,
    views: RefCell<Vec<LineView>>,
    /// Bars that start and end at the same place.
    labels: gtk::SizeGroup,
    values: gtk::SizeGroup,
    note: gtk::Label,
}

impl SectionView {
    fn new(shape: Shape) -> Self {
        let root = vbox(tokens::SPACE_2);
        let head = hbox(tokens::SPACE_2);
        // A name is cut in `set`, other texts wrap.
        let title = wrapping("", Type::Heading);
        may_be_cut(&title, EllipsizeMode::None);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        let caption = wrapping("", Type::Caption);
        for text in [&title, &caption] {
            text.set_valign(gtk::Align::BaselineFill);
            text.set_wrap_mode(WrapMode::Word);
            head.append(text);
        }
        root.append(&head);
        let lines = AutoGrid::new(shape.column, tokens::SPACE_6)
            .row_gap(0)
            .fit();
        root.append(&lines);
        let note = wrapping("", Type::Caption);
        root.append(&note);
        Self {
            root,
            head,
            title,
            caption,
            lines,
            views: RefCell::default(),
            labels: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
            values: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
            note,
        }
    }

    fn set(&self, section: Option<&Section>) {
        let section = section.filter(|s| !s.is_empty());
        self.root.set_visible(section.is_some());
        let Some(section) = section else { return };
        self.head.set_visible(!section.title.is_empty());
        self.title.set_wrap(!section.named);
        self.title.set_ellipsize(if section.named {
            EllipsizeMode::End
        } else {
            EllipsizeMode::None
        });
        self.title.set_text(&section.title);
        self.caption.set_text(&section.caption);
        let mut views = self.views.borrow_mut();
        while views.len() < section.lines.len() {
            let view = LineView::new();
            self.lines.push(&view.root);
            views.push(view);
        }
        for (i, view) in views.iter().enumerate() {
            let line = section.lines.get(i);
            view.root.set_visible(line.is_some());
            if let Some(line) = line {
                view.set(line, &self.labels, &self.values);
            }
        }
        self.lines.set_visible(!section.lines.is_empty());
        self.note.set_visible(!section.note.is_empty());
        self.note.set_text(&section.note);
    }
}

struct LineView {
    root: gtk::Box,
    label: gtk::Label,
    bars: gtk::Box,
    meters: RefCell<Vec<Meter>>,
    value: gtk::Label,
}

impl LineView {
    fn new() -> Self {
        let root = hbox(tokens::SPACE_3);
        root.add_css_class("tile-line");
        // A name is cut in `set`, other texts wrap.
        let name = wrapping("", Type::Caption);
        name.set_wrap_mode(WrapMode::Word);
        may_be_cut(&name, EllipsizeMode::None);
        root.append(&name);
        let bars = vbox(2);
        bars.set_valign(gtk::Align::Center);
        bars.set_hexpand(true);
        root.append(&bars);
        let value = wrapping("", Type::Label);
        value.set_wrap_mode(WrapMode::Word);
        value.add_css_class("numeric");
        value.set_xalign(1.0);
        value.set_halign(gtk::Align::End);
        root.append(&value);
        Self {
            root,
            label: name,
            bars,
            meters: RefCell::default(),
            value,
        }
    }

    fn set(&self, line: &Line, labels: &gtk::SizeGroup, values: &gtk::SizeGroup) {
        self.label.set_wrap(!line.name);
        self.label.set_ellipsize(if line.name {
            EllipsizeMode::Middle
        } else {
            EllipsizeMode::None
        });
        self.label.set_text(&line.label);
        self.value.set_text(&line.value);
        if line.warn {
            self.value.add_css_class("st-wait");
        } else {
            self.value.remove_css_class("st-wait");
        }
        self.root
            .set_tooltip_text(Some(line.tip.as_ref()).filter(|tip| !tip.is_empty()));
        // A blank line only keeps its place.
        self.root
            .set_opacity(if line.is_blank() { 0.0 } else { 1.0 });
        let mut meters = self.meters.borrow_mut();
        if !line.bars.is_empty() {
            if meters.is_empty() {
                labels.add_widget(&self.label);
                values.add_widget(&self.value);
            }
            // "8 %" after "12 %" must not move the end of the bar.
            let width = self.value.measure(gtk::Orientation::Horizontal, -1).1;
            self.value.set_width_request(width);
        }
        if line.bars.len() > 1 {
            self.bars.add_css_class("threads");
        }
        let min = if line.bars.len() == 1 { MIN_BAR } else { -1 };
        self.bars.set_size_request(min, -1);
        while meters.len() < line.bars.len() {
            let meter = Meter::new(0.0, MeterTone::Info);
            meter.update_relation(&[gtk::accessible::Relation::LabelledBy(&[self
                .label
                .upcast_ref()])]);
            self.bars.append(&meter);
            meters.push(meter);
        }
        for (i, meter) in meters.iter().enumerate() {
            meter.set_visible(i < line.bars.len());
            meter.set_value(line.bars.get(i).copied().unwrap_or(0.0), line.tone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::scroll_target;

    #[test]
    fn scrolls_just_enough() {
        // All of it is on screen already.
        assert_eq!(scroll_target(0.0, 800.0, 100.0, 500.0), 0.0);
        assert_eq!(scroll_target(50.0, 800.0, 100.0, 850.0), 50.0);
        // The panel ends below the window.
        assert_eq!(scroll_target(0.0, 800.0, 500.0, 900.0), 100.0);
        // Taller than the window: from the tile on.
        assert_eq!(scroll_target(0.0, 400.0, 300.0, 900.0), 300.0);
        // The tile moved up because the panel above it closed.
        assert_eq!(scroll_target(400.0, 800.0, 250.0, 700.0), 250.0);
        assert_eq!(scroll_target(400.0, 800.0, -16.0, 700.0), 0.0);
    }
}
