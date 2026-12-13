//! Fan-curve editor, made for the 82RG firmware:
//! one curve for both fans, 10 steps on the x axis at the firmware's fixed CPU and GPU
//! temperature thresholds (two label rows, not a uniform °C scale, since thresholds repeat), and
//! discrete levels on the y axis, each labelled with its target RPM per fan. A "Now" marker
//! shows where the current temperatures sit between the thresholds, and a marker on the y axis
//! the fans' real speed.
//!
//! Points are dragged up and down; with the keyboard left/right choose a point and up/down move
//! it by one level. Every change keeps the firmware's rules ([`view::move_point`]): the curve
//! stays non-decreasing and inside the per-point minimum and the top level. The editor only
//! reports the edited levels ([`CurveEditor::connect_edited`]); the card applies them.

use std::{cell::Cell, cell::RefCell, rc::Rc};

use gtk::{gdk, glib, graphene, gsk, pango, prelude::*, subclass::prelude::*};
use legion_control_core::{FAN_CURVE_POINTS, FanCurveLimits, profile::FanCurveSpec};

use super::{
    strings as s,
    view::{self, Levels},
};
use crate::{
    i18n::verbatim,
    strings,
    style::{self, Palette},
};

/// Called with the new levels after each change made by the user.
type EditHandler = Rc<dyn Fn(Levels)>;

/// The chart is at most 760 px wide and aligns left.
const MAX_WIDTH: f32 = 760.0;
const MIN_WIDTH: i32 = 240;
const FONT_PX: f64 = 11.0;
/// Below this width the y labels shorten ("3.4k") and the level-number column goes.
const COMPACT_WIDTH: f32 = 440.0;
const TOP: f32 = 10.0;
const POINT_RADIUS: f32 = 5.0;
const ROW_HEIGHT: f32 = 16.0;
const AXIS_GAP: f32 = 8.0;
const BADGE_HEIGHT: f32 = 20.0;
/// The focused point: accent ring and filled centre (r 11 / r 6).
const FOCUS_RING: f32 = 11.0;
const FOCUS_DOT: f32 = 6.0;
/// The live fan-speed marker: a small triangle between the y labels and the plot.
const MARKER_HALF: f32 = 5.0;

/// Fractional level of a fan speed on the level scale: 0 RPM at the baseline, each level's target
/// speed on its grid line, linear in between, the top level for anything faster.
pub fn rpm_level(rpm: u32, targets: &[u32]) -> f32 {
    let (mut prev_level, mut prev_rpm) = (0.0_f32, 0_u32);
    for (i, &target) in targets.iter().enumerate() {
        let level = (i + 1) as f32;
        if rpm <= target {
            let span = target.saturating_sub(prev_rpm).max(1) as f32;
            let into = rpm.saturating_sub(prev_rpm) as f32;
            return prev_level + (level - prev_level) * (into / span).min(1.0);
        }
        (prev_level, prev_rpm) = (level, target);
    }
    targets.len() as f32
}

/// Fractional column (0 … n−1) of a temperature between non-decreasing thresholds: at a
/// threshold it sits on the last column that has reached it, between thresholds it is linear,
/// below the first or above the last it stays on the outer column.
pub fn temp_column(t: f64, thresholds: &[u32]) -> f64 {
    let n = thresholds.len();
    if n == 0 {
        return 0.0;
    }
    let reached = thresholds.iter().rposition(|&th| f64::from(th) <= t);
    match reached {
        None => 0.0,
        Some(j) if j + 1 >= n => (n - 1) as f64,
        Some(j) => {
            let (a, b) = (f64::from(thresholds[j]), f64::from(thresholds[j + 1]));
            j as f64 + ((t - a) / (b - a).max(f64::EPSILON)).clamp(0.0, 1.0)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Widget

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Now {
    pub cpu_c: Option<f64>,
    pub gpu_c: Option<f64>,
    /// Real fan speeds (CPU, GPU), RPM.
    pub fans: Option<[u32; 2]>,
}

/// Geometry for one width, shared by measuring, drawing and tooltips.
struct Layout {
    width: f32,
    /// Highest level (the firmware's level count), drawn at the top grid line.
    top_level: u8,
    compact: bool,
    gutter: f32,
    x_left: f32,
    x_right: f32,
    step: f32,
}

impl Layout {
    fn y(&self, level: f32) -> f32 {
        TOP + (f32::from(self.top_level) - level) * self.step
    }

    fn baseline(&self) -> f32 {
        self.y(0.0)
    }

    fn column_x(&self, i: usize, n: usize) -> f32 {
        if n < 2 {
            return self.x_left;
        }
        self.x_left + (self.x_right - self.x_left) * i as f32 / (n - 1) as f32
    }

    fn height(&self) -> f32 {
        self.baseline() + AXIS_GAP + 2.0 * ROW_HEIGHT
    }

    /// Tip of the live fan-speed marker, where the grid lines start; its base is towards the
    /// y labels.
    fn marker_x(&self) -> f32 {
        self.x_left - POINT_RADIUS
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct CurveEditor {
        pub spec: Cell<Option<FanCurveSpec>>,
        pub limits: Cell<Option<FanCurveLimits>>,
        pub levels: Cell<Levels>,
        pub now: Cell<Now>,
        pub editable: Cell<bool>,
        /// The point the keyboard moves (and the one being dragged).
        pub focus: Cell<usize>,
        pub dragging: Cell<bool>,
        pub on_edit: RefCell<Option<EditHandler>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CurveEditor {
        const NAME: &'static str = "LcPerfCurveEditor";
        type Type = super::CurveEditor;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("lc-fan-curve");
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for CurveEditor {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            style::redraw_on_theme_change(&*obj);
            obj.connect_input();
            obj.update_property(&[gtk::accessible::Property::Description(
                &s::chart_long_description(),
            )]);
            obj.set_has_tooltip(true);
            obj.connect_query_tooltip(|w, x, y, _keyboard, tooltip| {
                match w.tip_at(x as f32, y as f32) {
                    Some(text) => {
                        tooltip.set_text(Some(&text));
                        true
                    }
                    None => false,
                }
            });
        }
    }

    impl WidgetImpl for CurveEditor {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (MIN_WIDTH, MAX_WIDTH as i32, -1, -1),
                _ => {
                    let w = if for_size < 0 {
                        MAX_WIDTH as i32
                    } else {
                        for_size
                    };
                    let h = self.obj().layout(w as f32).height().ceil() as i32;
                    (h, h, -1, -1)
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().draw(snapshot);
        }
    }
}

glib::wrapper! {
    pub struct CurveEditor(ObjectSubclass<imp::CurveEditor>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl CurveEditor {
    pub fn new(spec: FanCurveSpec, limits: FanCurveLimits, levels: Levels) -> Self {
        let chart: Self = glib::Object::new();
        chart.imp().spec.set(Some(spec));
        chart.imp().limits.set(Some(limits));
        chart.set_levels(levels);
        chart.set_hexpand(true);
        chart
    }

    pub fn levels(&self) -> Levels {
        self.imp().levels.get()
    }

    /// Shows `levels` (from the model or a preset); does not report an edit.
    pub fn set_levels(&self, levels: Levels) {
        self.update_property(&[gtk::accessible::Property::Label(&s::chart_description(
            &levels,
        ))]);
        if self.imp().levels.replace(levels) != levels {
            self.queue_draw();
        }
    }

    pub fn set_limits(&self, limits: FanCurveLimits) {
        if self.imp().limits.replace(Some(limits)) != Some(limits) {
            self.queue_draw();
        }
    }

    pub fn set_editable(&self, editable: bool) {
        if self.imp().editable.replace(editable) != editable {
            self.set_focusable(editable);
            self.queue_draw();
        }
    }

    /// Called with the new levels after each change made by the user.
    pub fn connect_edited(&self, f: impl Fn(Levels) + 'static) {
        self.imp().on_edit.replace(Some(Rc::new(f)));
    }

    /// Moves point `i` to `target` within the firmware's rules and reports the edit.
    fn edit(&self, i: usize, target: i32) {
        let imp = self.imp();
        let Some(limits) = imp.limits.get() else {
            return;
        };
        if !imp.editable.get() || i >= FAN_CURVE_POINTS {
            return;
        }
        let old = imp.levels.get();
        let new = view::move_point(old, i, target, &limits);
        if new != old {
            self.set_levels(new);
            let f = imp.on_edit.borrow().clone();
            if let Some(f) = f {
                f(new);
            }
        }
    }

    fn connect_input(&self) {
        self.set_focusable(false);
        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(|c| {
            if let Some(w) = c.widget() {
                w.queue_draw();
            }
        });
        focus.connect_leave(|c| {
            if let Some(w) = c.widget() {
                w.queue_draw();
            }
        });
        self.add_controller(focus);

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(|c, key, _, _| {
            let Some(w) = c.widget().and_downcast::<CurveEditor>() else {
                return glib::Propagation::Proceed;
            };
            let imp = w.imp();
            if !imp.editable.get() {
                return glib::Propagation::Proceed;
            }
            let i = imp.focus.get();
            let level = i32::from(imp.levels.get()[i]);
            match key {
                gdk::Key::Left | gdk::Key::KP_Left => imp.focus.set(i.saturating_sub(1)),
                gdk::Key::Right | gdk::Key::KP_Right => {
                    imp.focus.set((i + 1).min(FAN_CURVE_POINTS - 1));
                }
                gdk::Key::Up | gdk::Key::KP_Up => w.edit(i, level + 1),
                gdk::Key::Down | gdk::Key::KP_Down => w.edit(i, level - 1),
                _ => return glib::Propagation::Proceed,
            }
            w.queue_draw();
            glib::Propagation::Stop
        });
        self.add_controller(keys);

        let drag = gtk::GestureDrag::new();
        drag.connect_drag_begin(|g, x, y| {
            let Some(w) = g.widget().and_downcast::<CurveEditor>() else {
                return;
            };
            let l = w.layout(w.width() as f32);
            match w.column_at(&l, x as f32, y as f32) {
                Some(i) if w.imp().editable.get() => {
                    g.set_state(gtk::EventSequenceState::Claimed);
                    w.imp().focus.set(i);
                    w.imp().dragging.set(true);
                    w.grab_focus();
                    w.queue_draw();
                }
                _ => {
                    g.set_state(gtk::EventSequenceState::Denied);
                }
            }
        });
        drag.connect_drag_update(|g, _, dy| {
            let Some(w) = g.widget().and_downcast::<CurveEditor>() else {
                return;
            };
            let Some((_, y0)) = g.start_point() else {
                return;
            };
            if !w.imp().dragging.get() {
                return;
            }
            let l = w.layout(w.width() as f32);
            let level = (f32::from(l.top_level) - ((y0 + dy) as f32 - TOP) / l.step).round();
            w.edit(w.imp().focus.get(), level as i32);
        });
        drag.connect_drag_end(|g, _, _| {
            if let Some(w) = g.widget().and_downcast::<CurveEditor>() {
                w.imp().dragging.set(false);
                w.queue_draw();
            }
        });
        self.add_controller(drag);
    }

    /// The column whose point a press at (x, y) grabs: the nearest one, inside the plot.
    fn column_at(&self, l: &Layout, x: f32, y: f32) -> Option<usize> {
        if y < TOP - FOCUS_RING || y > l.baseline() + POINT_RADIUS {
            return None;
        }
        let n = FAN_CURVE_POINTS;
        let half = (l.x_right - l.x_left) / (n - 1) as f32 / 2.0;
        (0..n)
            .map(|i| (i, (l.column_x(i, n) - x).abs()))
            .filter(|&(_, d)| d <= half.max(POINT_RADIUS + 4.0))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    /// The focused point is drawn while the editor has the keyboard focus or a point is dragged.
    fn focused_point(&self) -> Option<usize> {
        let imp = self.imp();
        (imp.editable.get() && (self.has_focus() || imp.dragging.get())).then(|| imp.focus.get())
    }

    pub fn set_now(&self, now: Now) {
        if self.imp().now.get() != now {
            self.imp().now.set(now);
            self.queue_draw();
        }
    }

    fn font(&self, weight: pango::Weight) -> pango::FontDescription {
        let mut fd = self.pango_context().font_description().unwrap_or_default();
        fd.set_absolute_size(FONT_PX * f64::from(pango::SCALE));
        fd.set_weight(weight);
        fd
    }

    fn text(&self, text: &str, weight: pango::Weight) -> pango::Layout {
        let layout = self.create_pango_layout(Some(text));
        layout.set_font_description(Some(&self.font(weight)));
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrFontFeatures::new(verbatim!("tnum 1")));
        layout.set_attributes(Some(&attrs));
        layout
    }

    fn text_width(&self, text: &str) -> f32 {
        self.text(text, pango::Weight::Normal).pixel_size().0 as f32
    }

    fn level_label(spec: &FanCurveSpec, level: u8, compact: bool) -> String {
        let i = usize::from(level.saturating_sub(1));
        match (spec.fan1_rpm.get(i), spec.fan2_rpm.get(i)) {
            (Some(&a), Some(&b)) => s::level_rpm(a, b, compact),
            _ => level.to_string(),
        }
    }

    fn layout(&self, width: f32) -> Layout {
        let width = width.min(MAX_WIDTH).max(MIN_WIDTH as f32);
        let compact = width < COMPACT_WIDTH;
        let spec = self.imp().spec.get();
        let top_level = spec.map_or(1, |spec| spec.levels.max(1));
        let rpm_w = spec
            .map(|spec| {
                (1..=top_level)
                    .map(|l| self.text_width(&Self::level_label(&spec, l, compact)))
                    .fold(0.0, f32::max)
            })
            .unwrap_or(0.0);
        let level_col = if compact {
            0.0
        } else {
            self.text_width(&top_level.to_string()) + 10.0
        };
        let headers = self
            .text_width(s::CHART_CPU())
            .max(self.text_width(s::CHART_GPU()));
        let gutter = (level_col + rpm_w).max(headers).ceil();
        let x_left = gutter + 8.0 + POINT_RADIUS;
        let x_right = width - 12.0;
        let step = if width >= 560.0 { 22.0 } else { 18.0 };
        Layout {
            width,
            top_level,
            compact,
            gutter,
            x_left,
            x_right,
            step,
        }
    }

    /// Y of the live fan-speed marker (CPU fan, the one the labels list first).
    fn marker_y(&self, l: &Layout, spec: &FanCurveSpec) -> Option<f32> {
        let [cpu, _] = self.imp().now.get().fans?;
        Some(l.y(rpm_level(cpu, &spec.fan1_rpm)))
    }

    /// Centres of the curve's points.
    fn points(&self, l: &Layout) -> Vec<(f32, f32)> {
        let levels = self.imp().levels.get();
        let n = levels.len();
        levels
            .iter()
            .enumerate()
            .map(|(i, &lv)| (l.column_x(i, n), l.y(f32::from(lv))))
            .collect()
    }

    /// The label next to the focused point ("70 °C · 56 %" right below the point),
    /// moved to the left / above where it would leave the plot.
    fn focus_label(
        &self,
        l: &Layout,
        spec: &FanCurveSpec,
        i: usize,
    ) -> (graphene::Rect, pango::Layout) {
        let level = self.imp().levels.get()[i];
        let text = s::chart_focus(level, &Self::level_label(spec, level, false));
        let layout = self.text(&text, pango::Weight::Medium);
        let (tw, _) = layout.pixel_size();
        let (bw, bh) = (tw as f32 + 16.0, BADGE_HEIGHT + 2.0);
        let (px, py) = (l.column_x(i, FAN_CURVE_POINTS), l.y(f32::from(level)));
        let mut bx = px + 7.0;
        if bx + bw > l.width {
            bx = (px - 7.0 - bw).max(0.0);
        }
        let mut by = py + 6.0;
        if by + bh > l.baseline() {
            by = py - 6.0 - bh;
        }
        (graphene::Rect::new(bx, by, bw, bh), layout)
    }

    /// Tooltip for what is under (x, y): the fan marker, a point, the preview badge or an axis.
    fn tip_at(&self, x: f32, y: f32) -> Option<String> {
        let spec = self.imp().spec.get()?;
        let l = self.layout(self.width() as f32);
        if let (Some(my), Some([cpu, gpu])) = (self.marker_y(&l, &spec), self.imp().now.get().fans)
        {
            let mx = l.marker_x() - MARKER_HALF;
            if (x - mx).abs() <= MARKER_HALF + 4.0 && (y - my).abs() <= MARKER_HALF + 4.0 {
                let cpu = strings::thousands(cpu.into());
                let gpu = strings::thousands(gpu.into());
                return Some(s::chart_fans_now(&cpu, &gpu));
            }
        }
        if let Some(tip) = self.point_tip(&l, &spec, x, y) {
            return Some(tip);
        }
        if y > l.baseline() + AXIS_GAP / 2.0 {
            Some(s::CURVE_LEGEND_X().to_owned())
        } else if x < l.x_left - POINT_RADIUS {
            Some(s::CURVE_LEGEND_Y().to_owned())
        } else {
            None
        }
    }

    /// Tooltip for the point under (x, y), if any.
    fn point_tip(&self, l: &Layout, spec: &FanCurveSpec, x: f32, y: f32) -> Option<String> {
        let levels = self.imp().levels.get();
        let n = levels.len();
        levels.iter().enumerate().find_map(|(i, &level)| {
            let (px, py) = (l.column_x(i, n), l.y(f32::from(level)));
            ((px - x).hypot(py - y) <= POINT_RADIUS + 6.0).then(|| {
                s::chart_point_tip(
                    i + 1,
                    level,
                    &Self::level_label(spec, level, false),
                    spec.cpu_thresholds_c[i],
                    spec.gpu_thresholds_c[i],
                )
            })
        })
    }

    fn put_text(snapshot: &gtk::Snapshot, layout: &pango::Layout, x: f32, y: f32, color: [f32; 4]) {
        snapshot.save();
        snapshot.translate(&graphene::Point::new(x.round(), y.round()));
        snapshot.append_layout(layout, &style::rgba(color));
        snapshot.restore();
    }

    fn draw(&self, snapshot: &gtk::Snapshot) {
        let Some(spec) = self.imp().spec.get() else {
            return;
        };
        let p: &Palette = style::palette();
        let l = self.layout(self.width() as f32);
        let levels = self.imp().levels.get();
        let n = spec.cpu_thresholds_c.len();
        let normal = pango::Weight::Normal;

        // Grid: one dashed line per level, solid baseline.
        let grid = gsk::PathBuilder::new();
        for level in 1..=l.top_level {
            let y = l.y(f32::from(level)).round() + 0.5;
            grid.move_to(l.x_left - POINT_RADIUS, y);
            grid.line_to(l.x_right + POINT_RADIUS, y);
        }
        let dashed = gsk::Stroke::new(1.0);
        dashed.set_dash(&[3.0, 4.0]);
        snapshot.append_stroke(&grid.to_path(), &dashed, &style::rgba(p.border));
        let base = gsk::PathBuilder::new();
        let by = l.baseline().round() + 0.5;
        base.move_to(l.x_left - POINT_RADIUS, by);
        base.line_to(l.x_right + POINT_RADIUS, by);
        snapshot.append_stroke(
            &base.to_path(),
            &gsk::Stroke::new(1.0),
            &style::rgba(p.border_strong),
        );

        // Y labels: level number (faint) and target RPM (muted), centred on each grid line.
        for level in 1..=l.top_level {
            let y = l.y(f32::from(level));
            let rpm = self.text(&Self::level_label(&spec, level, l.compact), normal);
            let (w, h) = rpm.pixel_size();
            Self::put_text(
                snapshot,
                &rpm,
                l.gutter - w as f32,
                y - h as f32 / 2.0,
                p.ink_muted,
            );
            if !l.compact {
                let num = self.text(&level.to_string(), normal);
                let (_, h) = num.pixel_size();
                Self::put_text(snapshot, &num, 0.0, y - h as f32 / 2.0, p.ink_faint);
            }
        }

        // X labels: thresholds per sensor, one row each, with the sensor in the gutter.
        for (row, (header, values)) in [
            (s::CHART_CPU(), &spec.cpu_thresholds_c),
            (s::CHART_GPU(), &spec.gpu_thresholds_c),
        ]
        .into_iter()
        .enumerate()
        {
            let y = l.baseline() + AXIS_GAP + row as f32 * ROW_HEIGHT;
            let head = self.text(header, normal);
            let (w, _) = head.pixel_size();
            Self::put_text(snapshot, &head, l.gutter - w as f32, y, p.ink_faint);
            for (i, &v) in values.iter().enumerate() {
                let t = self.text(&v.to_string(), normal);
                let (w, _) = t.pixel_size();
                Self::put_text(
                    snapshot,
                    &t,
                    l.column_x(i, n) - w as f32 / 2.0,
                    y,
                    p.ink_muted,
                );
            }
        }

        // Curve: area, line, points.
        if levels.len() == n && n > 1 {
            let pts = self.points(&l);
            let area = gsk::PathBuilder::new();
            area.move_to(pts[0].0, l.baseline());
            for &(x, y) in &pts {
                area.line_to(x, y);
            }
            area.line_to(pts[n - 1].0, l.baseline());
            area.close();
            let mut fill = p.bg_300;
            fill[3] *= 0.7;
            snapshot.append_fill(&area.to_path(), gsk::FillRule::Winding, &style::rgba(fill));

            let line = gsk::PathBuilder::new();
            for (i, &(x, y)) in pts.iter().enumerate() {
                if i == 0 {
                    line.move_to(x, y);
                } else {
                    line.line_to(x, y);
                }
            }
            snapshot.append_stroke(&line.to_path(), &gsk::Stroke::new(1.5), &style::rgba(p.ink));

            // The "Now" badges keep clear of the focused point's label.
            let focused = self.focused_point();
            let label = focused.map(|i| self.focus_label(&l, &spec, i));
            let reserved: Vec<graphene::Rect> = label.iter().map(|(r, _)| *r).collect();
            self.draw_now(snapshot, &l, &spec, p, &pts, &reserved);
            self.draw_fan_marker(snapshot, &l, &spec, p);

            let dots = gsk::PathBuilder::new();
            for (i, &(x, y)) in pts.iter().enumerate() {
                if Some(i) != focused {
                    dots.add_circle(&graphene::Point::new(x, y), POINT_RADIUS);
                }
            }
            let dots = dots.to_path();
            snapshot.append_fill(&dots, gsk::FillRule::Winding, &style::rgba(p.bg_100));
            snapshot.append_stroke(&dots, &gsk::Stroke::new(2.0), &style::rgba(p.ink));

            if let (Some(i), Some((rect, text))) = (focused, label) {
                let (x, y) = pts[i];
                let centre = graphene::Point::new(x, y);
                let ring = gsk::PathBuilder::new();
                ring.add_circle(&centre, FOCUS_RING);
                snapshot.append_stroke(
                    &ring.to_path(),
                    &gsk::Stroke::new(2.0),
                    &style::rgba(p.accent),
                );
                let dot = gsk::PathBuilder::new();
                dot.add_circle(&centre, FOCUS_DOT);
                snapshot.append_fill(&dot.to_path(), gsk::FillRule::Winding, &style::rgba(p.ink));
                Self::draw_badge(snapshot, rect, &text, p.bg_400, p.ink);
            }
        }
    }

    /// A rounded label like the "Now" badge.
    fn draw_badge(
        snapshot: &gtk::Snapshot,
        rect: graphene::Rect,
        layout: &pango::Layout,
        bg: [f32; 4],
        fg: [f32; 4],
    ) {
        let path = gsk::PathBuilder::new();
        path.add_rounded_rect(&gsk::RoundedRect::from_rect(rect, 6.0));
        snapshot.append_fill(&path.to_path(), gsk::FillRule::Winding, &style::rgba(bg));
        let (_, th) = layout.pixel_size();
        Self::put_text(
            snapshot,
            layout,
            rect.x() + 8.0,
            rect.y() + (rect.height() - th as f32) / 2.0,
            fg,
        );
    }

    /// The fans' real speed: a warning-coloured triangle pointing at the level scale, so the
    /// live speed and the previewed curve can be told apart.
    fn draw_fan_marker(
        &self,
        snapshot: &gtk::Snapshot,
        l: &Layout,
        spec: &FanCurveSpec,
        p: &Palette,
    ) {
        let Some(y) = self.marker_y(l, spec) else {
            return;
        };
        let tip = l.marker_x();
        let base = tip - 1.2 * MARKER_HALF;
        let path = gsk::PathBuilder::new();
        path.move_to(base, y - MARKER_HALF);
        path.line_to(tip, y);
        path.line_to(base, y + MARKER_HALF);
        path.close();
        snapshot.append_fill(
            &path.to_path(),
            gsk::FillRule::Winding,
            &style::rgba(p.warning),
        );
    }

    /// Dashed warning line(s) at the current temperatures, with a "Now …" badge. CPU and GPU get
    /// one badge together when their positions are close. Badges go to the top of the plot, or
    /// to the bottom where the curve runs high, so that they don't cover it or the `reserved` areas.
    /// Where there is no room for one, it does without "Now", then CPU and GPU get one each.
    fn draw_now(
        &self,
        snapshot: &gtk::Snapshot,
        l: &Layout,
        spec: &FanCurveSpec,
        p: &Palette,
        pts: &[(f32, f32)],
        reserved: &[graphene::Rect],
    ) {
        let now = self.imp().now.get();
        let n = spec.cpu_thresholds_c.len();
        let x_of = |t: f64, th: &[u32]| {
            let col = temp_column(t, th) as f32;
            l.x_left + (l.x_right - l.x_left) * col / (n.max(2) - 1) as f32
        };
        let mut marks: Vec<(f32, Vec<String>)> = Vec::new();
        if let Some(t) = now.cpu_c {
            let x = x_of(t, &spec.cpu_thresholds_c);
            marks.push((x, vec![s::chart_sensor("CPU", t)]));
        }
        if let Some(t) = now.gpu_c {
            let x = x_of(t, &spec.gpu_thresholds_c);
            let text = s::chart_sensor("GPU", t);
            match marks.first_mut() {
                Some((cx, texts)) if (x - *cx).abs() < 60.0 => texts.push(text),
                _ => marks.push((x, vec![text])),
            }
        }
        let line = gsk::PathBuilder::new();
        for (x, _) in &marks {
            line.move_to(x.round() + 0.25, TOP);
            line.line_to(x.round() + 0.25, l.baseline());
        }
        let stroke = gsk::Stroke::new(1.5);
        stroke.set_dash(&[4.0, 3.0]);
        snapshot.append_stroke(&line.to_path(), &stroke, &style::rgba(p.warning));

        let mut placed: Vec<graphene::Rect> = reserved.to_vec();
        for (x, texts) in marks {
            let together = texts.join(" · ");
            let whole = s::chart_now(&together);
            let choices = [vec![whole.clone()], vec![together], texts];
            let found = choices.iter().find_map(|labels| {
                let mut taken = placed.clone();
                let badges = labels.iter().map(|label| {
                    let layout = self.text(label, pango::Weight::Medium);
                    let rect = free_place(l, pts, &taken, x, badge_width(&layout))?;
                    taken.push(rect);
                    Some((rect, layout))
                });
                badges.collect::<Option<Vec<_>>>()
            });
            let badges = found.unwrap_or_else(|| {
                let layout = self.text(&whole, pango::Weight::Medium);
                let width = badge_width(&layout);
                let rect =
                    graphene::Rect::new(badge_x(l, x, width), TOP + 4.0, width, BADGE_HEIGHT);
                vec![(rect, layout)]
            });
            for (rect, layout) in badges {
                placed.push(rect);
                Self::draw_badge(snapshot, rect, &layout, p.warning_soft, p.warning);
            }
        }
    }
}

fn badge_width(text: &pango::Layout) -> f32 {
    text.pixel_size().0 as f32 + 16.0
}

/// Right of the line at `x`, or left of it.
fn badge_x(l: &Layout, x: f32, width: f32) -> f32 {
    if x + 6.0 + width > l.width {
        (x - 6.0 - width).max(0.0)
    } else {
        x + 6.0
    }
}

/// Where a badge next to the line at `x` covers neither the curve nor the y labels nor what is
/// `taken`.
fn free_place(
    l: &Layout,
    pts: &[(f32, f32)],
    taken: &[graphene::Rect],
    x: f32,
    width: f32,
) -> Option<graphene::Rect> {
    let (bx, bh) = (badge_x(l, x, width), BADGE_HEIGHT);
    let rows = [
        TOP + 4.0,
        TOP + bh + 8.0,
        l.baseline() - bh - 4.0,
        l.baseline() - 2.0 * bh - 8.0,
    ];
    let (lo, hi) = curve_y_range(pts, bx - 4.0, bx + width + 4.0);
    let mut free = rows
        .into_iter()
        .filter(|by| bx >= l.marker_x() && (by + bh + 4.0 < lo || by - 4.0 > hi))
        .map(|by| graphene::Rect::new(bx, by, width, bh));
    free.find(|rect| taken.iter().all(|r| r.intersection(rect).is_none()))
}

/// Lowest and highest y of the polyline `pts` between x0 and x1 (point radius included).
fn curve_y_range(pts: &[(f32, f32)], x0: f32, x1: f32) -> (f32, f32) {
    let y_at = |x: f32| {
        let i = pts.iter().rposition(|&(px, _)| px <= x);
        match i {
            None => pts.first().map_or(0.0, |p| p.1),
            Some(i) if i + 1 >= pts.len() => pts[i].1,
            Some(i) => {
                let ((ax, ay), (bx, by)) = (pts[i], pts[i + 1]);
                ay + (by - ay) * ((x - ax) / (bx - ax).max(f32::EPSILON))
            }
        }
    };
    let mut ys = vec![y_at(x0), y_at(x1)];
    ys.extend(
        pts.iter()
            .filter(|(px, _)| (x0..=x1).contains(px))
            .map(|p| p.1),
    );
    let lo = ys.iter().copied().fold(f32::INFINITY, f32::min) - POINT_RADIUS - 1.0;
    let hi = ys.iter().copied().fold(f32::NEG_INFINITY, f32::max) + POINT_RADIUS + 1.0;
    (lo, hi)
}

#[cfg(test)]
mod tests {
    use legion_control_core::profile::PROFILE_82RG;

    use super::*;

    #[test]
    fn places_fan_speeds_on_the_level_scale() {
        let rpm = PROFILE_82RG.fan_curve.fan1_rpm;
        assert_eq!(rpm_level(0, &rpm), 0.0);
        assert_eq!(rpm_level(2800, &rpm), 5.0);
        assert!((rpm_level(1900, &rpm) - 2.5).abs() < 1e-6);
        assert_eq!(rpm_level(6000, &rpm), 10.0);
    }

    #[test]
    fn the_badge_leaves_the_curve_alone() {
        // The plot of a phone-sized window, with the curve from the bottom left to the top right.
        let l = Layout {
            width: 286.0,
            top_level: 10,
            compact: true,
            gutter: 64.0,
            x_left: 77.0,
            x_right: 274.0,
            step: 18.0,
        };
        let pts: Vec<_> = [1, 2, 3, 4, 5, 6, 7, 8, 9, 9]
            .iter()
            .enumerate()
            .map(|(i, &level)| (l.column_x(i, 10), l.y(level as f32)))
            .collect();
        let place = |width, taken: &[_]| free_place(&l, &pts, taken, l.x_left, width);
        assert_eq!(place(180.0, &[]), None, "too long: over the last points");
        let cpu = place(70.0, &[]).unwrap();
        let gpu = place(70.0, &[cpu]).unwrap();
        assert!(cpu.intersection(&gpu).is_none());
        for badge in [cpu, gpu] {
            let covered = |&(x, y): &(f32, f32)| badge.contains_point(&graphene::Point::new(x, y));
            assert!(!pts.iter().any(covered));
        }
        // At the right end a long one would lie over the y labels.
        assert_eq!(free_place(&l, &pts, &[], l.x_right, 260.0), None);
    }

    #[test]
    fn places_temperatures_between_thresholds() {
        let th = PROFILE_82RG.fan_curve.cpu_thresholds_c;
        assert_eq!(temp_column(40.0, &th), 0.0);
        assert_eq!(temp_column(58.0, &th), 3.0);
        assert!((temp_column(62.5, &th) - 3.5).abs() < 1e-9);
        assert_eq!(temp_column(95.0, &th), 9.0);
        assert_eq!(temp_column(120.0, &th), 9.0);
    }
}
