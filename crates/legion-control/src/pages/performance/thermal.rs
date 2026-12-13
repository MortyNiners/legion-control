//! "Thermal mode" panel: four option cards, all through the daemon. Custom is selectable when the
//! daemon offers it and the full-power adapter is connected (else disabled with the reason), and
//! shows "Preparing Custom mode" while the daemon enters it. The title row has the selected mode
//! and, when the firmware holds it back, the mode it really runs; a banner then says why
//! (battery / weaker charger). Below them the two rows of [`super::automation`].

use std::{cell::Cell, rc::Rc};

use gtk::prelude::*;
use legion_control_core::ThermalMode;

use super::{automation::Automation, reason_line, strings as s, view};
use crate::{
    data::{Command, Controller, UiModel},
    strings,
    style::tokens,
    widgets::{
        common::{
            Badge, BadgeTone, Type, dot, hbox, mode_class, mode_icon, pointer, set_mode_class,
            vbox, wrapping,
        },
        flex::{CrossAlign, FlexWrap, Justify},
        grid::AutoGrid,
        icon::Icon,
        spinner::Spinner,
        toggle::Toggle,
    },
};

const ORDER: [ThermalMode; 4] = [
    ThermalMode::Quiet,
    ThermalMode::Balanced,
    ThermalMode::Performance,
    ThermalMode::Custom,
];

struct ModeCard {
    mode: ThermalMode,
    button: gtk::ToggleButton,
    caption: gtk::Label,
    reason: gtk::Box,
    reason_text: gtk::Label,
    /// "Preparing Custom mode…" with a spinner (Custom only).
    preparing: gtk::Box,
}

pub struct ThermalPanel {
    pub root: gtk::Box,
    cards: Vec<ModeCard>,
    updating: Rc<Cell<bool>>,
    selected_line: gtk::Box,
    selected_dot: gtk::Box,
    selected: gtk::Label,
    notes: gtk::Box,
    /// A mode turned on outside the app that it does not offer (Extreme, or Custom).
    outside: gtk::Box,
    outside_text: gtk::Label,
    held: gtk::Box,
    held_text: gtk::Label,
    read_only: gtk::Box,
    automation: Automation,
}

impl ThermalPanel {
    pub fn new(ctrl: &Controller) -> Self {
        let root = vbox(tokens::SPACE_4);
        root.add_css_class("panel");
        // Title, with the selected mode at the end of its row (under it in narrow windows).
        let head = FlexWrap::new(tokens::SPACE_3)
            .justify(Justify::SpaceBetween)
            .align(CrossAlign::Center);
        let title = wrapping(strings::THERMAL_MODE(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        head.push(&title);
        let selected_line = hbox(tokens::SPACE_2);
        let selected_dot = dot();
        selected_dot.set_valign(gtk::Align::Center);
        selected_line.append(&selected_dot);
        let selected = wrapping("", Type::Caption);
        selected_line.append(&selected);
        head.push(&selected_line);
        root.append(&head);

        let updating = Rc::new(Cell::new(false));
        let grid = AutoGrid::new(200, tokens::SPACE_3);
        let mut cards = Vec::new();
        let mut first: Option<gtk::ToggleButton> = None;
        for mode in ORDER {
            let card = Self::card(mode);
            if let Some(f) = &first {
                card.button.set_group(Some(f));
            } else {
                first = Some(card.button.clone());
            }
            let (c, updating) = (ctrl.clone(), updating.clone());
            card.button.connect_toggled(move |b| {
                if b.is_active() && !updating.get() {
                    c.send(Command::SetThermalMode(mode));
                }
            });
            grid.push(&card.button);
            cards.push(card);
        }
        root.append(&grid);

        // Banner when the firmware holds the selected mode back (battery / weaker charger); the
        // read-only reason while the service is down. Without either the whole block goes.
        let notes = vbox(tokens::SPACE_2);
        let outside = hbox(tokens::SPACE_3);
        outside.add_css_class("banner");
        outside.add_css_class("warn");
        let icon = Icon::new("warning", 20);
        icon.set_valign(gtk::Align::Start);
        outside.append(&icon);
        let outside_text = wrapping("", Type::Label);
        outside_text.set_hexpand(true);
        outside.append(&outside_text);
        outside.set_visible(false);
        notes.append(&outside);
        let held = hbox(tokens::SPACE_3);
        held.add_css_class("banner");
        held.add_css_class("warn");
        let icon = Icon::new("plug", 20);
        icon.set_valign(gtk::Align::Start);
        held.append(&icon);
        let held_text = wrapping("", Type::Label);
        held_text.set_hexpand(true);
        held.append(&held_text);
        held.set_visible(false);
        notes.append(&held);
        let (read_only, _) = reason_line(strings::SETTINGS_READ_ONLY());
        notes.append(&read_only);
        notes.set_visible(false);
        root.append(&notes);

        let automation = Automation::new(ctrl);
        root.append(&automation.root);

        Self {
            root,
            cards,
            updating,
            selected_line,
            selected_dot,
            selected,
            notes,
            outside,
            outside_text,
            held,
            held_text,
            read_only,
            automation,
        }
    }

    fn card(mode: ThermalMode) -> ModeCard {
        let button = gtk::ToggleButton::new();
        button.add_css_class("perf-opt");
        pointer(&button);
        let content = vbox(tokens::SPACE_2);
        content.set_valign(gtk::Align::Start);
        let head = hbox(0);
        let icon = Icon::new(mode_icon(mode), 24);
        icon.add_css_class(mode_class(mode));
        icon.set_halign(gtk::Align::Start);
        icon.set_hexpand(true);
        head.append(&icon);
        let d = dot();
        d.add_css_class(mode_class(mode));
        head.append(&d);
        content.append(&head);
        let title = wrapping(strings::mode_name(mode), Type::Heading);
        title.add_css_class("perf-opt-title");
        content.append(&title);
        let caption = wrapping(s::mode_description(mode, false), Type::Caption);
        content.append(&caption);
        let (reason, reason_text) = reason_line("");
        reason.set_visible(false);
        content.append(&reason);
        let preparing = hbox(6);
        let spinner = Spinner::new(14);
        spinner.set_valign(gtk::Align::Start);
        spinner.set_margin_top(1);
        preparing.append(&spinner);
        let text = wrapping(s::PREPARING_CUSTOM(), Type::Caption);
        text.set_hexpand(true);
        preparing.append(&text);
        preparing.set_visible(false);
        content.append(&preparing);
        button.set_child(Some(&content));
        ModeCard {
            mode,
            button,
            caption,
            reason,
            reason_text,
            preparing,
        }
    }

    pub fn update(&self, m: &UiModel) {
        let editable = m.can_change();
        let mode = m.thermal_mode();
        let caps_known = !m.caps.thermal_modes.is_empty();
        let preparing = m.custom_preparing();

        self.updating.set(true);
        for card in &self.cards {
            card.button.set_active(mode == Some(card.mode));
            let (reason, detail) = if card.mode == ThermalMode::Custom {
                match view::custom_reason(m) {
                    Some(r) => (Some(r.short), Some(r.detail)),
                    None => (None, None),
                }
            } else {
                // Its own reason, else why there are none at all (a kernel before 6.17, say).
                let reason = m.thermal_mode_unavailable(card.mode).or_else(|| {
                    (caps_known && !m.thermal_mode_selectable(card.mode))
                        .then(|| s::NOT_SUPPORTED().to_owned())
                });
                (reason, None)
            };
            let busy = card.mode == ThermalMode::Custom && preparing;
            let selectable = reason.is_none() && m.thermal_mode_selectable(card.mode);
            card.button.set_sensitive(editable && selectable && !busy);
            let tip = if busy {
                Some(s::LOCK_FIRST_ENTRY().to_owned())
            } else {
                detail
                    .or_else(|| reason.as_deref().map(strings::unavailable))
                    .or_else(|| (!editable).then(|| strings::SETTINGS_READ_ONLY().to_owned()))
            };
            card.button.set_tooltip_text(tip.as_deref());
            card.caption
                .set_text(s::mode_description(card.mode, m.profile().is_some()));
            card.caption.set_visible(reason.is_none() && !busy);
            card.reason.set_visible(reason.is_some() && !busy);
            card.preparing.set_visible(busy);
            if let Some(reason) = &reason {
                card.reason_text.set_text(&strings::unavailable(reason));
            }
        }
        self.updating.set(false);

        self.selected.set_text(&view::selected_line(m));
        let pending = m.pending.iter().rev().find_map(|c| match c {
            Command::SetThermalMode(x) => Some(*x),
            _ => None,
        });
        let shown = pending.or(mode);
        self.selected_dot.set_visible(shown.is_some());
        set_mode_class(&self.selected_dot, shown);
        self.selected_line.set_tooltip_text(
            m.settings
                .effective_thermal_mode
                .is_none()
                .then_some(s::EFFECTIVE_UNKNOWN()),
        );

        let outside = m.outside_mode();
        if let Some(mode) = outside {
            self.outside_text.set_text(&strings::outside_mode(mode));
        }
        self.outside.set_visible(outside.is_some());
        let held = view::held_back(m).filter(|_| outside.is_none());
        if let Some(h) = held {
            self.held_text
                .set_text(&s::held_back(h.selected, h.running, h.cause));
        }
        self.held.set_visible(held.is_some());
        let read_only = m.service_known() && !editable;
        self.read_only.set_visible(read_only);
        self.notes
            .set_visible(outside.is_some() || held.is_some() || read_only);
        self.automation.update(m);
    }
}

/// Title (with its own badge, if any) over its caption, followed by a
/// "Coming in a later version" badge.
pub fn coming_text(title: &str, caption: &str, extra: Option<(&str, BadgeTone)>) -> gtk::Box {
    let col = vbox(0);
    let t = wrapping(title, Type::Label);
    t.add_css_class("row-title");
    match extra {
        Some((text, tone)) => {
            let head = FlexWrap::new(6).align(CrossAlign::Center);
            head.push(&t);
            head.push(&Badge::new(text, tone).root);
            col.append(&head);
        }
        None => col.append(&t),
    }
    let line = FlexWrap::new(tokens::SPACE_2).align(CrossAlign::Center);
    line.push(&wrapping(caption, Type::Caption));
    let badge = Badge::new(s::COMING_LATER(), BadgeTone::Neutral);
    badge.root.add_css_class("perf-inline-badge");
    line.push(&badge.root);
    line.set_margin_top(2);
    col.append(&line);
    col
}

/// A switch for a feature of a later version: shows `active`, cannot be changed.
pub fn disabled_toggle(active: bool) -> Toggle {
    let toggle = Toggle::default();
    toggle.set_active(active);
    toggle.set_sensitive(false);
    toggle.set_tooltip_text(Some(s::COMING_LATER()));
    toggle
}
