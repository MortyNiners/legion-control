//! "Charging mode": three selectable option cards (`.opt` with a radio dot) in a
//! `repeat(auto-fill, minmax(220px, 1fr))` grid. The modes go through the daemon
//! (the battery's `charge_types`); conservation and rapid charge exclude each other, which the
//! card that would switch the other one off says in warning colour. A caption under the cards says
//! that the service sets the choice back after a start in which something else changed it while
//! the laptop was off (docs/ARCHITECTURE.md, rule 15), where it does.

use std::rc::Rc;

use gtk::prelude::*;
use legion_control_core::{BatteryMode, Feature};

use super::{data::DemoMode, strings as s};
use crate::{
    data::{Command, Controller, UiModel},
    strings as app,
    style::tokens,
    widgets::{
        common::{Type, hbox, pointer, vbox, wrapping},
        grid::AutoGrid,
        icon::Icon,
    },
};

const ORDER: [BatteryMode; 3] = [
    BatteryMode::Normal,
    BatteryMode::Conservation,
    BatteryMode::Rapid,
];

struct ModeOption {
    mode: BatteryMode,
    button: gtk::Button,
    note: gtk::Label,
}

pub struct ChargingPanel {
    pub root: gtk::Box,
    options: Vec<ModeOption>,
    reason: gtk::Box,
    reason_text: gtk::Label,
    /// "… sets your choice back at the next start."
    kept: gtk::Label,
}

/// The mode that `mode` switches off when chosen, if they exclude each other.
fn excludes(mode: BatteryMode) -> Option<BatteryMode> {
    match mode {
        BatteryMode::Conservation => Some(BatteryMode::Rapid),
        BatteryMode::Rapid => Some(BatteryMode::Conservation),
        BatteryMode::Normal => None,
    }
}

impl ChargingPanel {
    pub fn new(ctrl: &Controller, demo_mode: Rc<DemoMode>) -> Self {
        let root = vbox(tokens::SPACE_4);
        root.add_css_class("panel");

        let head = vbox(tokens::SPACE_1);
        let title = wrapping(app::CHARGING_MODE(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        head.append(&title);
        head.append(&wrapping(s::CHARGING_MODE_BODY(), Type::Caption));
        // "Unavailable · …" when the mode cannot be read or set on this machine.
        let reason = hbox(6);
        let icon = Icon::new("circle-x", 14);
        icon.add_css_class("reason-icon");
        icon.set_valign(gtk::Align::Start);
        icon.set_margin_top(1);
        reason.append(&icon);
        let reason_text = wrapping("", Type::Caption);
        reason_text.set_hexpand(true);
        reason.append(&reason_text);
        reason.set_visible(false);
        head.append(&reason);
        root.append(&head);

        let group = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::RadioGroup)
            .build();
        group.update_relation(&[gtk::accessible::Relation::LabelledBy(&[title.upcast_ref()])]);
        let grid = AutoGrid::new(220, tokens::SPACE_3);
        group.append(&grid);
        root.append(&group);

        let options = ORDER
            .iter()
            .map(|&mode| {
                let button = gtk::Button::builder()
                    .accessible_role(gtk::AccessibleRole::Radio)
                    .build();
                button.add_css_class("bat-opt");
                pointer(&button);

                let content = vbox(tokens::SPACE_2);
                let top = hbox(10);
                let radio = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                radio.add_css_class("bat-radio");
                radio.set_valign(gtk::Align::Center);
                let inner = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                inner.add_css_class("bat-radio-dot");
                inner.set_halign(gtk::Align::Center);
                inner.set_valign(gtk::Align::Center);
                inner.set_hexpand(true);
                radio.append(&inner);
                // Keep the dot's expand flag inside the 16 px ring.
                radio.set_hexpand(false);
                top.append(&radio);
                let name = wrapping(s::mode_title(mode), Type::Heading);
                top.append(&name);
                content.append(&top);
                let desc = wrapping(s::mode_description(mode), Type::Caption);
                content.append(&desc);
                let note = wrapping("", Type::Caption);
                note.remove_css_class("muted");
                note.add_css_class("bat-note");
                note.set_visible(false);
                content.append(&note);
                button.set_child(Some(&content));
                button.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
                    name.upcast_ref()
                ])]);
                button.update_relation(&[gtk::accessible::Relation::DescribedBy(&[
                    desc.upcast_ref(),
                    note.upcast_ref(),
                ])]);

                let c = ctrl.clone();
                let demo_mode = demo_mode.clone();
                button.connect_clicked(move |b| {
                    if b.has_css_class("checked") {
                        return;
                    }
                    demo_mode.release();
                    c.send(Command::SetBatteryMode(mode));
                });
                grid.push(&button);
                ModeOption { mode, button, note }
            })
            .collect();

        let kept = wrapping(s::CHARGING_MODE_KEPT(), Type::Caption);
        kept.set_visible(false);
        root.append(&kept);

        Self {
            root,
            options,
            reason,
            reason_text,
            kept,
        }
    }

    pub fn update(&self, m: &UiModel, mode: Option<BatteryMode>) {
        let editable = m.can_change();
        let feature_reason = m.unavailable(Feature::BatteryMode, None);
        let unreadable = mode.is_none() && !m.caps.battery_modes.is_empty();

        for opt in &self.options {
            let checked = mode == Some(opt.mode);
            if checked {
                opt.button.add_css_class("checked");
            } else {
                opt.button.remove_css_class("checked");
            }
            opt.button
                .update_state(&[gtk::accessible::State::Checked(if checked {
                    gtk::AccessibleTristate::True
                } else {
                    gtk::AccessibleTristate::False
                })]);

            let supported = m.caps.battery_modes.contains(&opt.mode);
            opt.button
                .set_sensitive(editable && supported && feature_reason.is_none());
            let tip = if !editable {
                Some(app::SETTINGS_READ_ONLY())
            } else if !supported {
                Some(app::NOT_SUPPORTED_HERE())
            } else {
                None
            };
            opt.button.set_tooltip_text(tip);

            let excluded = mode.filter(|&sel| excludes(opt.mode) == Some(sel));
            let warning = excluded.and_then(s::turns_off);
            opt.note.set_visible(warning.is_some());
            opt.note.set_text(warning.unwrap_or_default());
        }

        self.kept
            .set_visible(m.caps.battery_mode_restore && !m.caps.battery_modes.is_empty());

        let reason = feature_reason.or_else(|| {
            (unreadable && m.service_known()).then(|| app::VALUE_UNREADABLE().to_owned())
        });
        self.reason.set_visible(reason.is_some());
        if let Some(reason) = reason {
            self.reason_text.set_text(&app::unavailable(&reason));
        }
    }
}
