//! `FlexWrap`: the subset of CSS `display:flex; flex-wrap:wrap` the app relies on.
//!
//! Each child has a `flex-basis` (or its natural width) and a `flex-grow` factor. Children are
//! packed greedily into lines; leftover space on a line goes to growing children, or between
//! children with `justify-content: space-between`. Lines stack with the same gap (CSS `gap`).
//! This is what makes the header, the thermal-mode control and the quick-settings/shortcuts
//! columns reflow at narrow widths, as CSS `flex-wrap` does.
//!
//! [`FlexWrap::even`] is for children that are alike: the same width for all of a line if that is enough
//! for each, and once a child needs more than its minimum (its basis), rather two lines of two than one of
//! three and a last child alone. While every child keeps to its basis,
//! the lines are those CSS `flex-wrap` would make.

use std::cell::{Cell, RefCell};

use gtk::{glib, prelude::*, subclass::prelude::*};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Justify {
    #[default]
    Start,
    SpaceBetween,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CrossAlign {
    #[default]
    Stretch,
    Start,
    Center,
    End,
}

#[derive(Clone)]
struct Item {
    widget: gtk::Widget,
    basis: Option<i32>,
    grow: f32,
}

struct Placed {
    index: usize,
    x: i32,
    width: i32,
    height: i32,
}

struct Line {
    items: Vec<Placed>,
    height: i32,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FlexWrap {
        pub(super) items: RefCell<Vec<Item>>,
        pub gap: Cell<i32>,
        pub justify: Cell<Justify>,
        pub align: Cell<CrossAlign>,
        pub even: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FlexWrap {
        const NAME: &'static str = "LcFlexWrap";
        type Type = super::FlexWrap;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-flex");
        }
    }

    impl ObjectImpl for FlexWrap {
        fn dispose(&self) {
            for item in self.items.take() {
                item.widget.unparent();
            }
        }
    }

    impl WidgetImpl for FlexWrap {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let items = self.visible_items();
            if items.is_empty() {
                return (0, 0, -1, -1);
            }
            let gap = self.gap.get();
            match orientation {
                gtk::Orientation::Horizontal => {
                    let min = items.iter().map(min_width).max().unwrap_or(0);
                    let nat: i32 = items.iter().map(hypothetical).sum::<i32>()
                        + gap * (items.len() as i32 - 1);
                    (min, nat.max(min), -1, -1)
                }
                _ => {
                    let width = if for_size < 0 {
                        self.measure(gtk::Orientation::Horizontal, -1).1
                    } else {
                        for_size
                    };
                    let lines = self.layout(&items, width);
                    let h = lines.iter().map(|l| l.height).sum::<i32>()
                        + gap * (lines.len() as i32 - 1).max(0);
                    (h, h, -1, -1)
                }
            }
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            let items = self.visible_items();
            let lines = self.layout(&items, width);
            let mut y = 0;
            for line in &lines {
                for p in &line.items {
                    let (cy, ch) = match self.align.get() {
                        CrossAlign::Stretch => (0, line.height),
                        CrossAlign::Start => (0, p.height),
                        CrossAlign::Center => ((line.height - p.height) / 2, p.height),
                        CrossAlign::End => (line.height - p.height, p.height),
                    };
                    items[p.index]
                        .widget
                        .size_allocate(&gtk::Allocation::new(p.x, y + cy, p.width, ch), -1);
                }
                y += line.height + self.gap.get();
            }
        }
    }

    impl FlexWrap {
        pub(super) fn visible_items(&self) -> Vec<Item> {
            self.items
                .borrow()
                .iter()
                .filter(|i| i.widget.is_visible())
                .cloned()
                .collect()
        }

        pub(super) fn layout(&self, items: &[Item], width: i32) -> Vec<Line> {
            let gap = self.gap.get();
            let width = width.max(0);
            // 1. Break into lines using the hypothetical (basis) widths.
            let mut groups: Vec<Vec<usize>> = Vec::new();
            let mut used = 0;
            for (i, item) in items.iter().enumerate() {
                let w = hypothetical(item);
                match groups.last_mut() {
                    Some(group) if used + gap + w <= width => {
                        group.push(i);
                        used += gap + w;
                    }
                    _ => {
                        groups.push(vec![i]);
                        used = w;
                    }
                }
            }
            let wider = |item: &Item| {
                let (min, nat, _, _) = item.widget.measure(gtk::Orientation::Horizontal, -1);
                nat > min
            };
            if self.even.get() && groups.len() > 1 && items.iter().any(wider) {
                let all: Vec<usize> = (0..items.len()).collect();
                let lines = all.chunks(all.len().div_ceil(groups.len()));
                let used = |line: &[usize]| -> i32 {
                    line.iter().map(|&i| hypothetical(&items[i]) + gap).sum()
                };
                if lines
                    .clone()
                    .all(|l| l.len() == 1 || used(l) - gap <= width)
                {
                    groups = lines.map(<[usize]>::to_vec).collect();
                }
            }
            // 2. Resolve flexible widths per line, then the line height.
            groups
                .into_iter()
                .map(|group| {
                    let mut bases: Vec<i32> =
                        group.iter().map(|&i| hypothetical(&items[i])).collect();
                    let share = (width + gap) / group.len() as i32 - gap;
                    if self.even.get() && bases.iter().all(|b| *b <= share) {
                        bases.fill(share);
                    }
                    let mins: Vec<i32> = group.iter().map(|&i| min_width(&items[i])).collect();
                    let total: i32 = bases.iter().sum::<i32>() + gap * (group.len() as i32 - 1);
                    let free = width - total;
                    let grow: f32 = group.iter().map(|&i| items[i].grow).sum();
                    let mut widths = bases.clone();
                    let mut extra_gap = 0.0f32;
                    if free > 0 && grow > 0.0 {
                        distribute(&mut widths, free, |k| items[group[k]].grow / grow);
                    } else if free > 0
                        && self.justify.get() == Justify::SpaceBetween
                        && group.len() > 1
                    {
                        extra_gap = free as f32 / (group.len() - 1) as f32;
                    } else if free < 0 {
                        let sum: i32 = bases.iter().sum::<i32>().max(1);
                        distribute(&mut widths, free, |k| bases[k] as f32 / sum as f32);
                        for (w, m) in widths.iter_mut().zip(&mins) {
                            *w = (*w).max(*m);
                        }
                    }
                    let mut x = 0.0f32;
                    let mut placed = Vec::with_capacity(group.len());
                    for (k, &i) in group.iter().enumerate() {
                        let w = widths[k];
                        let h = items[i].widget.measure(gtk::Orientation::Vertical, w).1;
                        placed.push(Placed {
                            index: i,
                            x: x.round() as i32,
                            width: w,
                            height: h,
                        });
                        x += w as f32 + gap as f32 + extra_gap;
                    }
                    let height = placed.iter().map(|p| p.height).max().unwrap_or(0);
                    Line {
                        items: placed,
                        height,
                    }
                })
                .collect()
        }
    }

    /// Adds `amount` (may be negative) to `widths` in proportion to `share(k)`, keeping the total
    /// exact despite integer rounding.
    fn distribute(widths: &mut [i32], amount: i32, share: impl Fn(usize) -> f32) {
        let mut acc = 0.0f32;
        let mut given = 0;
        for (k, w) in widths.iter_mut().enumerate() {
            acc += amount as f32 * share(k);
            let target = acc.round() as i32;
            *w += target - given;
            given = target;
        }
    }

    pub(super) fn min_width(item: &Item) -> i32 {
        item.widget.measure(gtk::Orientation::Horizontal, -1).0
    }

    /// CSS hypothetical main size: the basis (or natural width), never below the minimum.
    pub(super) fn hypothetical(item: &Item) -> i32 {
        let (min, nat, _, _) = item.widget.measure(gtk::Orientation::Horizontal, -1);
        item.basis.unwrap_or(nat).max(min)
    }
}

glib::wrapper! {
    pub struct FlexWrap(ObjectSubclass<imp::FlexWrap>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl FlexWrap {
    pub fn new(gap: i32) -> Self {
        let flex: Self = glib::Object::new();
        flex.imp().gap.set(gap);
        flex
    }

    pub fn justify(self, justify: Justify) -> Self {
        self.imp().justify.set(justify);
        self
    }

    pub fn align(self, align: CrossAlign) -> Self {
        self.imp().align.set(align);
        self
    }

    pub fn even(self) -> Self {
        self.imp().even.set(true);
        self
    }

    /// Appends a child with natural width as basis and no growth.
    pub fn push(&self, child: &impl IsA<gtk::Widget>) {
        self.push_flex(child, None, 0.0);
    }

    /// Appends a child with `flex: <grow> 1 <basis>px`.
    pub fn push_flex(&self, child: &impl IsA<gtk::Widget>, basis: Option<i32>, grow: f32) {
        let widget = child.clone().upcast::<gtk::Widget>();
        widget.set_parent(self);
        self.imp().items.borrow_mut().push(Item {
            widget,
            basis,
            grow,
        });
        self.queue_resize();
    }
}
