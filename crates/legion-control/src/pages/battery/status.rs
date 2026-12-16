//! The "Battery" panel: charge level with state badge, bar and time estimate on the left, and
//! the Health / Charge cycles / Adapter cards on the right (`flex: 1 1 300px` and
//! `flex: 2 1 420px`, cards in `repeat(auto-fill, minmax(180px, 1fr))`).

use gtk::prelude::*;

use super::{present::Presentation, strings as s};
use crate::{
    style::tokens,
    widgets::{
        common::{Badge, BadgeTone, Type, card, dot, hbox, label, vbox, wrapping},
        flex::FlexWrap,
        grid::AutoGrid,
        meter::Meter,
    },
};

pub struct BatteryPanel {
    pub root: FlexWrap,
    percent: gtk::Label,
    badge: Badge,
    meter: Meter,
    eta: gtk::Label,
    /// The charging rate, or how long the laptop has been on battery.
    power_line: gtk::Label,
    health: gtk::Label,
    capacity: gtk::Label,
    cycles: gtk::Label,
    voltage: gtk::Label,
    adapter: gtk::Label,
    adapter_caption: gtk::Label,
    adapter_dot: gtk::Box,
    adapter_card: gtk::Box,
}

/// Card with a caption title, a metric and a caption line (`gap: 4px`).
fn metric_card(title: &str, caption: &impl IsA<gtk::Widget>) -> (gtk::Box, gtk::Label) {
    let c = card(tokens::SPACE_1);
    c.append(&wrapping(title, Type::Caption));
    let value = wrapping("", Type::Metric);
    c.append(&value);
    c.append(caption);
    (c, value)
}

impl BatteryPanel {
    pub fn new() -> Self {
        let root = FlexWrap::new(tokens::SPACE_6);
        root.add_css_class("panel");

        // Left: level.
        let left = vbox(tokens::SPACE_3);
        let heading = wrapping(s::BATTERY(), Type::Heading);
        heading.set_accessible_role(gtk::AccessibleRole::Heading);
        left.append(&heading);

        let level = hbox(tokens::SPACE_3);
        let percent = label("", Type::Display);
        percent.remove_css_class("t-display");
        percent.add_css_class("bat-big");
        percent.set_valign(gtk::Align::BaselineFill);
        level.append(&percent);
        let badge = Badge::new("", BadgeTone::Positive);
        badge.label.set_valign(gtk::Align::BaselineFill);
        badge.root.set_valign(gtk::Align::BaselineCenter);
        level.append(&badge.root);
        left.append(&level);

        let meter = Meter::new(0.0, crate::widgets::meter::MeterTone::Positive);
        meter.add_css_class("bat-bar");
        left.append(&meter);
        // The estimate and the power line read as one block.
        let lines = vbox(2);
        let eta = wrapping("", Type::Caption);
        lines.append(&eta);
        let power_line = wrapping("", Type::Caption);
        power_line.add_css_class("numeric");
        power_line.set_visible(false);
        lines.append(&power_line);
        left.append(&lines);
        root.push_flex(&left, Some(300), 1.0);

        // Right: cards.
        let grid = AutoGrid::new(180, tokens::SPACE_3);
        let capacity = wrapping("", Type::Caption);
        capacity.add_css_class("numeric");
        let (c, health) = metric_card(s::HEALTH(), &capacity);
        c.set_tooltip_text(Some(s::HEALTH_TOOLTIP()));
        grid.push(&c);

        let voltage = wrapping("", Type::Caption);
        voltage.add_css_class("numeric");
        let (c, cycles) = metric_card(s::CHARGE_CYCLES(), &voltage);
        grid.push(&c);

        let adapter_line = hbox(6);
        let adapter_dot = dot();
        adapter_dot.set_valign(gtk::Align::Center);
        adapter_line.append(&adapter_dot);
        let adapter_caption = wrapping("", Type::Caption);
        adapter_caption.set_hexpand(true);
        adapter_line.append(&adapter_caption);
        let (adapter_card, adapter) = metric_card(s::ADAPTER(), &adapter_line);
        grid.push(&adapter_card);
        root.push_flex(&grid, Some(420), 2.0);

        Self {
            root,
            percent,
            badge,
            meter,
            eta,
            power_line,
            health,
            capacity,
            cycles,
            voltage,
            adapter,
            adapter_caption,
            adapter_dot,
            adapter_card,
        }
    }

    pub fn update(&self, p: &Presentation, percent: Option<u32>) {
        self.percent.set_text(&p.percent);
        self.badge.root.set_visible(p.badge.is_some());
        if let Some((text, tone)) = p.badge {
            self.badge.set_text(text);
            self.badge.set_tone(tone);
        }
        self.meter.set_value(p.fraction, p.meter_tone);
        if let Some(pct) = percent {
            self.meter
                .update_property(&[gtk::accessible::Property::Label(&s::battery_level_a11y(
                    pct.min(100),
                ))]);
        }
        self.eta.set_text(&p.eta);
        self.power_line.set_visible(p.power_line.is_some());
        self.power_line
            .set_text(p.power_line.as_deref().unwrap_or_default());
        self.power_line.set_tooltip_text(p.power_line_tip);
        self.health.set_text(&p.health);
        self.capacity.set_text(&p.capacity);
        self.cycles.set_text(&p.cycles);
        self.voltage.set_text(&p.voltage);
        self.adapter.set_text(p.adapter);
        self.adapter_caption.set_text(&p.adapter_caption);
        self.adapter_card.set_tooltip_text(p.adapter_tooltip);
        for (class, on) in [
            ("st-ok", p.adapter_connected == Some(true)),
            ("faint", p.adapter_connected != Some(true)),
        ] {
            if on {
                self.adapter_dot.add_css_class(class);
            } else {
                self.adapter_dot.remove_css_class(class);
            }
        }
    }
}
