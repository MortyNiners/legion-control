//! Line icons (`resources/icons/*.svg`, 24×24 viewBox, `stroke="currentColor"`).
//!
//! GTK's symbolic-icon pipeline recolours *fills*, which breaks stroke-only icons, so this widget
//! parses the small SVG subset the icons use (`path`, `rect`, `circle`) into a [`gsk::Path`] once
//! and strokes it with the widget's CSS `color` — the same semantics as SVG's `currentColor`.

use std::{cell::RefCell, collections::HashMap};

use gtk::{gio, glib, graphene, gsk, prelude::*, subclass::prelude::*};

use crate::style::RESOURCE_PREFIX;

const VIEWBOX: f32 = 24.0;
const STROKE_WIDTH: f32 = 1.5;

thread_local! {
    static CACHE: RefCell<HashMap<String, Option<gsk::Path>>> = RefCell::new(HashMap::new());
}

fn load(name: &str) -> Option<gsk::Path> {
    CACHE.with(|cache| {
        cache
            .borrow_mut()
            .entry(name.to_owned())
            .or_insert_with(|| {
                let path = format!("{RESOURCE_PREFIX}/icons/{name}.svg");
                let bytes = gio::resources_lookup_data(&path, gio::ResourceLookupFlags::NONE)
                    .inspect_err(|e| tracing::warn!("icon {name}: {e}"))
                    .ok()?;
                let svg = std::str::from_utf8(&bytes).ok()?;
                parse_svg(svg)
                    .inspect_err(|e| tracing::warn!("icon {name}: {e}"))
                    .ok()
            })
            .clone()
    })
}

/// Attribute value of `name` inside one element's tag text.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(pos) = rest.find(name) {
        let before_ok = pos == 0 || rest.as_bytes()[pos - 1].is_ascii_whitespace();
        let after = &rest[pos + name.len()..];
        if before_ok && after.starts_with("=\"") {
            let value = &after[2..];
            return value.find('"').map(|end| &value[..end]);
        }
        rest = after;
    }
    None
}

fn num(tag: &str, name: &str) -> f32 {
    attr(tag, name).and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

fn parse_svg(svg: &str) -> Result<gsk::Path, String> {
    let builder = gsk::PathBuilder::new();
    let mut rest = svg;
    while let Some(start) = rest.find('<') {
        let end = rest[start..].find('>').ok_or("unterminated tag")? + start;
        let tag = &rest[start + 1..end];
        rest = &rest[end + 1..];
        let kind = tag.split_whitespace().next().unwrap_or_default();
        match kind {
            "path" => {
                let d = attr(tag, "d").ok_or("path without d")?;
                let p = gsk::Path::parse(d).map_err(|e| format!("bad path data {d:?}: {e}"))?;
                builder.add_path(&p);
            }
            "rect" => {
                let rect = graphene::Rect::new(
                    num(tag, "x"),
                    num(tag, "y"),
                    num(tag, "width"),
                    num(tag, "height"),
                );
                let rx = num(tag, "rx");
                builder.add_rounded_rect(&gsk::RoundedRect::from_rect(rect, rx));
            }
            "circle" => {
                let center = graphene::Point::new(num(tag, "cx"), num(tag, "cy"));
                builder.add_circle(&center, num(tag, "r"));
            }
            _ => {}
        }
    }
    Ok(builder.to_path())
}

mod imp {
    use std::cell::{Cell, RefCell};

    use super::*;

    pub struct Icon {
        pub name: RefCell<String>,
        pub size: Cell<i32>,
        pub stroke: Cell<f32>,
    }

    impl Default for Icon {
        fn default() -> Self {
            Self {
                name: RefCell::default(),
                size: Cell::new(16),
                stroke: Cell::new(STROKE_WIDTH),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Icon {
        const NAME: &'static str = "LcIcon";
        type Type = super::Icon;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-icon");
            klass.set_accessible_role(gtk::AccessibleRole::Presentation);
        }
    }

    impl ObjectImpl for Icon {}

    impl WidgetImpl for Icon {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let s = self.size.get();
            (s, s, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let Some(path) = load(&self.name.borrow()) else {
                return;
            };
            let widget = self.obj();
            let size = self.size.get() as f32;
            // Centre the icon box if the widget was allocated larger than requested.
            let dx = (widget.width() as f32 - size) / 2.0;
            let dy = (widget.height() as f32 - size) / 2.0;
            let stroke = gsk::Stroke::new(self.stroke.get());
            stroke.set_line_cap(gsk::LineCap::Round);
            stroke.set_line_join(gsk::LineJoin::Round);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(dx, dy));
            snapshot.scale(size / VIEWBOX, size / VIEWBOX);
            snapshot.append_stroke(&path, &stroke, &widget.color());
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    pub struct Icon(ObjectSubclass<imp::Icon>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Icon {
    /// `name` is the file stem in `resources/icons`, `size` the rendered box in px (16, 20, 24…).
    pub fn new(name: &str, size: i32) -> Self {
        let icon: Self = glib::Object::new();
        icon.set_icon(name);
        icon.imp().size.set(size);
        icon.set_valign(gtk::Align::Center);
        icon.set_halign(gtk::Align::Center);
        icon
    }

    pub fn set_icon(&self, name: &str) {
        if *self.imp().name.borrow() != name {
            self.imp().name.replace(name.to_owned());
            self.queue_draw();
        }
    }

    /// Stroke width in viewBox units (2.5 for the small check mark).
    pub fn set_stroke_width(&self, width: f32) {
        self.imp().stroke.set(width);
        self.queue_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::attr;

    #[test]
    fn reads_attributes_without_matching_suffixes() {
        let tag = r#"rect width="20" height="14" x="2" y="3" rx="2""#;
        assert_eq!(attr(tag, "x"), Some("2"));
        assert_eq!(attr(tag, "rx"), Some("2"));
        assert_eq!(attr(tag, "height"), Some("14"));
    }

    /// The line icons are Lucide's (ISC, parts from Feather under MIT), compiled into the app:
    /// their notice has to go wherever they go, the repository and the Debian package. The only
    /// icon of our own is the logo.
    #[test]
    fn the_icons_carry_lucides_notice() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let read = |path: &str| {
            std::fs::read_to_string(root.join(path)).unwrap_or_else(|err| panic!("{path}: {err}"))
        };
        let notice = read("resources/icons/LICENSE.lucide");
        for words in [
            "every *.svg file except app-logo.svg",
            "ISC License",
            "Copyright (c) 2026 Lucide Icons and Contributors",
            "provided that the above\ncopyright notice and this permission notice appear in all copies.",
            "The MIT License (MIT)",
            "Copyright (c) 2013-present Cole Bemis",
        ] {
            assert!(notice.contains(words), "LICENSE.lucide lacks {words:?}");
        }
        let copyright = read("../../packaging/deb/copyright");
        let paragraph = |files: &str| {
            copyright
                .split("\n\n")
                .find(|p| p.starts_with(&format!("Files: {files}\n")))
                .unwrap_or_else(|| panic!("packaging/deb/copyright has no Files: {files}"))
        };
        let icons = paragraph("crates/legion-control/resources/icons/*");
        assert!(icons.contains("Lucide Icons and Contributors") && icons.contains("Cole Bemis"));
        assert!(icons.contains("\nLicense: ISC and MIT\n"));
        assert!(
            paragraph("crates/legion-control/resources/icons/app-logo.svg").contains("GPL-3.0+")
        );
        for license in ["ISC", "MIT"] {
            assert!(
                copyright.contains(&format!("\n\nLicense: {license}\n ")),
                "packaging/deb/copyright lacks the text of {license}"
            );
        }
        assert!(read("../../README.md").contains("resources/icons/LICENSE.lucide"));
        // Nothing else in the folder that the notice does not name.
        for entry in std::fs::read_dir(root.join("resources/icons")).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(
                name.ends_with(".svg") || name == "LICENSE.lucide",
                "resources/icons/{name}"
            );
        }
    }
}
