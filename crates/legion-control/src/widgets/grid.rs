//! `AutoGrid`: CSS `grid-template-columns: repeat(auto-fill, minmax(<min>, 1fr))` with `gap`.
//! As many equal columns as fit at `min_column` width; every row is as tall as its tallest card
//! and the cards stretch to it, like the System status grid of the Dashboard. [`AutoGrid::fit`]
//! makes it `auto-fit`: no more columns than visible cards, so a short row fills the width. It also
//! takes fewer columns rather than leave a hole in the last row (four cards: 4, 2 or 1; six: 6, 3, 2
//! or 1).
//!
//! A card can have a panel ([`AutoGrid::push_with_panel`]): it spans the grid right below the row
//! its card is in, whatever the number of columns, and the cards keep their size.

use std::cell::{Cell, RefCell};

use gtk::{glib, prelude::*, subclass::prelude::*};

struct Row {
    height: i32,
    /// Card, x, width.
    cells: Vec<(gtk::Widget, i32, i32)>,
    /// The panels of its cards, with their heights.
    panels: Vec<(gtk::Widget, i32)>,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct AutoGrid {
        /// The cards with their panels.
        pub children: RefCell<Vec<(gtk::Widget, Option<gtk::Widget>)>>,
        pub min_column: Cell<i32>,
        pub gap: Cell<i32>,
        pub row_gap: Cell<i32>,
        /// `auto-fit` instead of `auto-fill`.
        pub fit: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AutoGrid {
        const NAME: &'static str = "LcAutoGrid";
        type Type = super::AutoGrid;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-grid");
        }
    }

    impl ObjectImpl for AutoGrid {
        fn dispose(&self) {
            for (card, panel) in self.children.take() {
                card.unparent();
                if let Some(panel) = panel {
                    panel.unparent();
                }
            }
        }
    }

    impl WidgetImpl for AutoGrid {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => {
                    let min = self
                        .visible()
                        .iter()
                        .flat_map(|(card, panel)| std::iter::once(card).chain(panel))
                        .map(|w| w.measure(gtk::Orientation::Horizontal, -1).0)
                        .max()
                        .unwrap_or(0);
                    (min, min.max(self.min_column.get()), -1, -1)
                }
                _ => {
                    let width = if for_size < 0 {
                        self.min_column.get()
                    } else {
                        for_size
                    };
                    let rows = self.rows(width);
                    let gaps = self.row_gap.get() * (rows.len() as i32 - 1).max(0);
                    let h = gaps
                        + rows
                            .iter()
                            .map(|r| r.height + r.panels.iter().map(|(_, h)| h).sum::<i32>())
                            .sum::<i32>();
                    (h, h, -1, -1)
                }
            }
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            let mut y = 0;
            for row in self.rows(width) {
                for (card, x, w) in row.cells {
                    card.size_allocate(&gtk::Allocation::new(x, y, w, row.height), -1);
                }
                y += row.height;
                for (panel, h) in row.panels {
                    panel.size_allocate(&gtk::Allocation::new(0, y, width, h), -1);
                    y += h;
                }
                y += self.row_gap.get();
            }
        }
    }

    impl AutoGrid {
        fn visible(&self) -> Vec<(gtk::Widget, Option<gtk::Widget>)> {
            let children = self.children.borrow();
            // The property: `is_visible` also asks the parents, false before the window shows.
            let visible = children.iter().filter(|(card, _)| card.get_visible());
            visible.cloned().collect()
        }

        /// Column count and the x/width of each column, distributing rounding like CSS `1fr`.
        /// `cards`: how many are visible (the cap of `auto-fit`).
        fn columns(&self, width: i32, cards: usize) -> Vec<(i32, i32)> {
            let gap = self.gap.get();
            let mut n = ((width + gap) / (self.min_column.get() + gap)).max(1);
            if self.fit.get() {
                n = fit_columns(n, i32::try_from(cards).unwrap_or(i32::MAX));
            }
            let col = (width - gap * (n - 1)) as f32 / n as f32;
            (0..n)
                .map(|i| {
                    let x0 = (i as f32 * (col + gap as f32)).round() as i32;
                    let x1 = (i as f32 * (col + gap as f32) + col).round() as i32;
                    (x0, x1 - x0)
                })
                .collect()
        }

        fn rows(&self, width: i32) -> Vec<Row> {
            let height = |w: &gtk::Widget, width| w.measure(gtk::Orientation::Vertical, width).1;
            let children = self.visible();
            let cols = self.columns(width, children.len());
            children
                .chunks(cols.len())
                .map(|chunk| {
                    let cells: Vec<_> = chunk
                        .iter()
                        .zip(&cols)
                        .map(|((card, _), &(x, w))| (card.clone(), x, w))
                        .collect();
                    Row {
                        height: cells
                            .iter()
                            .map(|(c, _, w)| height(c, *w))
                            .max()
                            .unwrap_or(0),
                        cells,
                        panels: chunk
                            .iter()
                            .filter_map(|(_, panel)| panel.clone())
                            .map(|panel| {
                                let h = height(&panel, width);
                                (panel, h)
                            })
                            .collect(),
                    }
                })
                .collect()
        }
    }
}

/// The columns of [`AutoGrid::fit`] when `room` of them fit: not more than `cards`, and only full
/// rows (two columns are as narrow as that rule goes).
fn fit_columns(room: i32, cards: i32) -> i32 {
    let most = room.clamp(1, cards.max(1));
    (2..=most)
        .rev()
        .find(|n| *n == 2 || cards % n == 0)
        .unwrap_or(most)
}

glib::wrapper! {
    pub struct AutoGrid(ObjectSubclass<imp::AutoGrid>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl AutoGrid {
    pub fn new(min_column: i32, gap: i32) -> Self {
        let grid: Self = glib::Object::new();
        grid.imp().min_column.set(min_column);
        grid.imp().gap.set(gap);
        grid.imp().row_gap.set(gap);
        grid
    }

    /// CSS `auto-fit`: never more columns than visible cards (they share the whole width), and no
    /// hole in the last row of three or more columns.
    pub fn fit(self) -> Self {
        self.imp().fit.set(true);
        self
    }

    /// CSS `row-gap`, when it is not the gap between the columns.
    pub fn row_gap(self, gap: i32) -> Self {
        self.imp().row_gap.set(gap);
        self
    }

    pub fn push(&self, child: &impl IsA<gtk::Widget>) {
        self.add(child.upcast_ref(), None);
    }

    /// Adds a card and the panel below its row. There is no gap between them: a closed panel takes
    /// no space.
    pub fn push_with_panel(&self, child: &impl IsA<gtk::Widget>, panel: &impl IsA<gtk::Widget>) {
        self.add(child.upcast_ref(), Some(panel.upcast_ref()));
    }

    fn add(&self, card: &gtk::Widget, panel: Option<&gtk::Widget>) {
        card.set_parent(self);
        if let Some(panel) = panel {
            panel.set_parent(self);
        }
        let child = (card.clone(), panel.cloned());
        self.imp().children.borrow_mut().push(child);
        self.queue_resize();
    }
}

#[cfg(test)]
mod tests {
    use super::fit_columns;

    #[test]
    fn the_last_row_has_no_hole() {
        let columns = |cards| [1, 2, 3, 4, 5, 6, 7].map(|room| fit_columns(room, cards));
        assert_eq!(columns(8), [1, 2, 2, 4, 4, 4, 4]);
        assert_eq!(columns(6), [1, 2, 3, 3, 3, 6, 6]);
        assert_eq!(columns(4), [1, 2, 2, 4, 4, 4, 4]);
        assert_eq!(columns(3), [1, 2, 3, 3, 3, 3, 3]);
        assert_eq!(columns(2), [1, 2, 2, 2, 2, 2, 2]);
        assert_eq!(columns(1), [1; 7]);
        assert_eq!(columns(0), [1; 7]);
    }
}
