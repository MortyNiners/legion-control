//! "Custom mode" panel: the risk banner, the lock banner while another mode is selected (with
//! "Switch to Custom" and the first-entry note, which Custom through lenovo-wmi-other does not
//! need), "Start from Quiet / Balanced / Performance" where the stock values are known, and one card
//! per Custom limit.
//!
//! "Start from" sets every limit to the stock mode's own value, the one its tick shows
//! ([`view::start_from`]); a value outside the Custom range is left as it is, and its tooltip says
//! so. Each card has a small reset to its default while it is changed, and the short-term CPU limit
//! says when it is below the long-term one ([`view::short_below_long`]). All of them send
//! `SetCustomLimit` like the sliders, so the service checks every value again.
//!
//! Each card takes its range from the firmware (`m.custom_limit_range`), its value from the
//! daemon (`m.custom_limit`) and sends `SetCustomLimit` when the slider is released (keyboard:
//! shortly after the last key) or a valid number is typed; a typed number the firmware would
//! refuse is never clamped, the field goes back to the current value. The wheel scrolls the page,
//! never a limit. The profile only adds what the firmware does not report: the default (its
//! Performance row), the Quiet/Balanced ticks and the cTGP base (cTGP shown as base + offset).
//! Without the daemon the profile's ranges are shown read-only. The combined-load limit is not
//! offered (its getter is unsafe on this firmware).

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

use gtk::{gdk, glib, pango::EllipsizeMode, prelude::*};
use legion_control_core::{CustomLimit, ThermalMode, profile::HardwareProfile};

use super::{
    draw::{self, Glyph, TickKind, Ticks},
    stock,
    strings::{self as s, Placement},
    view::{self, Range},
};
use crate::{
    data::{Command, Controller, UiModel},
    strings,
    style::tokens,
    widgets::{
        common::{Type, button, card, hbox, label, may_be_cut, vbox, wrapping},
        flex::{CrossAlign, FlexWrap, Justify},
        grid::AutoGrid,
        icon::Icon,
    },
};

/// Keyboard changes are sent this long after the last key press.
const KEY_COMMIT_DELAY: Duration = Duration::from_millis(700);

pub struct CustomPanel {
    pub root: gtk::Box,
    profile: Option<&'static HardwareProfile>,
    risk: gtk::Box,
    foot: FlexWrap,
    /// The footer's text, which depends on the way Custom goes.
    note: gtk::Label,
    lock: FlexWrap,
    /// The first-entry note of the lock banner: our kernel module's slot initialisation.
    first_entry: gtk::Label,
    switch: gtk::Button,
    /// "Start from" and the stock modes' buttons.
    start: FlexWrap,
    start_buttons: Vec<(ThermalMode, gtk::Button)>,
    grid: AutoGrid,
    cards: Vec<Rc<LimitCard>>,
    empty: gtk::Box,
    empty_title: gtk::Label,
    empty_body: gtk::Label,
    reset: gtk::Button,
    reset_tip: String,
}

impl CustomPanel {
    pub fn new(ctrl: &Controller, profile: Option<&'static HardwareProfile>) -> Self {
        let root = vbox(tokens::SPACE_4);
        root.add_css_class("panel");

        let head = FlexWrap::new(tokens::SPACE_3)
            .justify(Justify::SpaceBetween)
            .align(CrossAlign::Center);
        let title = wrapping(s::CUSTOM_TITLE(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        head.push(&title);
        root.append(&head);

        // Risk banner: warning-soft banner with the triangle.
        let risk = hbox(tokens::SPACE_3);
        risk.add_css_class("banner");
        risk.add_css_class("warn");
        risk.update_property(&[gtk::accessible::Property::Description(s::RISK_TITLE())]);
        let icon = Icon::new("warning", 20);
        icon.set_valign(gtk::Align::Start);
        risk.append(&icon);
        let text = vbox(2);
        text.set_hexpand(true);
        text.append(&wrapping(s::RISK_TITLE(), Type::Label));
        let body = wrapping(s::RISK_BODY(), Type::Caption);
        body.remove_css_class("muted");
        body.add_css_class("cap-inherit");
        text.append(&body);
        risk.append(&text);
        root.append(&risk);

        // Lock banner while another mode is selected, with the first-entry note. The button
        // moves under the text in narrow windows.
        let lock = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        lock.add_css_class("banner");
        lock.add_css_class("perf-lock");
        let lead = hbox(tokens::SPACE_3);
        let icon = draw::icon(Glyph::Lock, 20);
        icon.add_css_class("muted");
        lead.append(&icon);
        let text = vbox(2);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        text.append(&wrapping(s::LOCK_TITLE(), Type::Label));
        let first_entry = wrapping(s::LOCK_FIRST_ENTRY(), Type::Caption);
        text.append(&first_entry);
        lead.append(&text);
        lock.push_flex(&lead, Some(240), 1.0);
        let switch = button(s::SWITCH_TO_CUSTOM(), &[]);
        let c = ctrl.clone();
        switch.connect_clicked(move |_| c.send(Command::SetThermalMode(ThermalMode::Custom)));
        lock.push(&switch);
        root.append(&lock);

        let empty = vbox(2);
        let empty_title = wrapping(s::NO_PROFILE_TITLE(), Type::Label);
        empty.append(&empty_title);
        let empty_body = wrapping(s::NO_PROFILE_BODY(), Type::Caption);
        empty.append(&empty_body);
        empty.set_visible(false);
        root.append(&empty);

        // The cards' sliders, for the keyboard focus after "Start from", which turns insensitive.
        let sliders: Rc<RefCell<Vec<glib::WeakRef<gtk::Scale>>>> = Rc::default();
        // Start from a stock mode's values: one button per mode, after a caption.
        let start = FlexWrap::new(tokens::SPACE_2).align(CrossAlign::Center);
        let start_label = label(s::START_FROM(), Type::Caption);
        start.push(&start_label);
        let start_buttons: Vec<(ThermalMode, gtk::Button)> = view::START_FROM
            .into_iter()
            .map(|mode| {
                let b = button(strings::mode_name(mode), &["btn-s"]);
                // Read as “Start from Quiet”.
                if let Some(name) = b.child() {
                    b.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
                        start_label.upcast_ref(),
                        name.upcast_ref(),
                    ])]);
                }
                let (c, sliders) = (ctrl.clone(), sliders.clone());
                b.connect_clicked(move |b| {
                    let start = c.with_model(|m| view::start_from(m, profile, mode));
                    // Nothing is left to do then, so the button turns insensitive: the focus goes
                    // to the first card instead of the window.
                    if b.has_focus() {
                        let first = sliders.borrow().iter().find_map(|s| {
                            s.upgrade().filter(|s| s.is_drawable() && s.is_sensitive())
                        });
                        if let Some(first) = first {
                            first.grab_focus();
                        }
                    }
                    for command in start.map(|s| s.commands).unwrap_or_default() {
                        c.send(command);
                    }
                });
                start.push(&b);
                (mode, b)
            })
            .collect();
        start.set_visible(false);
        root.append(&start);

        let grid = AutoGrid::new(360, tokens::SPACE_3);
        let base_w = profile.map(|p| p.dgpu_base_tgp_w);
        let cards: Vec<Rc<LimitCard>> = CustomLimit::ALL
            .into_iter()
            .map(|limit| {
                let card = LimitCard::new(ctrl, profile, limit, base_w);
                grid.push(&card.root);
                sliders.borrow_mut().push(card.scale.downgrade());
                card
            })
            .collect();
        root.append(&grid);

        let foot = FlexWrap::new(tokens::SPACE_2).align(CrossAlign::Center);
        let note = wrapping(s::CUSTOM_FOOTER(), Type::Caption);
        foot.push_flex(&note, None, 1.0);
        // Takes the free space of the button's line once it wraps, keeping it at the end.
        foot.push_flex(
            &gtk::Box::new(gtk::Orientation::Horizontal, 0),
            Some(0),
            0.001,
        );
        let differing: Vec<&str> = profile
            .map(stock::differing)
            .unwrap_or_default()
            .into_iter()
            .map(s::slider_name)
            .collect();
        let reset_tip = s::reset_tip(&differing);
        let reset = button(s::RESET_DEFAULTS(), &[]);
        let c = ctrl.clone();
        reset.connect_clicked(move |_| {
            for command in c.with_model(|m| view::reset_commands(m, profile)) {
                c.send(command);
            }
        });
        foot.push(&reset);
        root.append(&foot);

        Self {
            root,
            profile,
            risk,
            foot,
            note,
            lock,
            first_entry,
            switch,
            start,
            start_buttons,
            grid,
            cards,
            empty,
            empty_title,
            empty_body,
            reset,
            reset_tip,
        }
    }

    pub fn update(&self, m: &UiModel) {
        let preparing = m.custom_preparing();
        let reason = view::custom_reason(m);

        self.switch.set_label(if preparing {
            s::PREPARING()
        } else {
            s::SWITCH_TO_CUSTOM()
        });
        self.switch
            .set_sensitive(m.can_change() && reason.is_none() && !preparing);
        let tip = match (&reason, m.can_change()) {
            (Some(r), _) => Some(r.detail.clone()),
            (None, false) => Some(strings::SETTINGS_READ_ONLY().to_owned()),
            (None, true) => None,
        };
        self.switch.set_tooltip_text(tip.as_deref());

        let mut any = false;
        let mut editable = false;
        let below = view::short_below_long(m, self.profile);
        for card in &self.cards {
            let v = view::limit_view(m, self.profile, card.limit);
            card.update(&v, self.profile);
            let reset = view::reset_command(m, self.profile, card.limit);
            card.set_reset(v.editable && reset.is_some());
            card.set_below(below.filter(|_| card.limit == CustomLimit::CpuShortTerm));
            any |= v.range.is_some();
            editable |= v.editable;
        }
        // Where nothing can be shown (not tested here), or this laptop keeps Custom off (another
        // BIOS, another program), only the heading and why.
        let off = view::custom_off(m);
        let any = any && off.is_none();
        let (title, body) =
            off.unwrap_or_else(|| (s::NO_PROFILE_TITLE(), s::NO_PROFILE_BODY().to_owned()));
        self.empty_title.set_text(title);
        self.empty_body.set_text(&body);
        self.empty.set_visible(!any);
        self.grid.set_visible(any);
        self.risk.set_visible(any);
        self.foot.set_visible(any);
        self.update_start(m, any, editable);
        // Shown until Custom is really selected (also while it is being entered).
        let custom = m.settings.thermal_mode == Some(ThermalMode::Custom);
        self.lock.set_visible(any && (!custom || preparing));
        // Through lenovo-wmi-other there are no slots to set up, and the defaults are the
        // firmware's own.
        let mainline = m.caps.mainline_custom;
        self.first_entry.set_visible(!mainline);
        self.note.set_text(if mainline {
            s::CUSTOM_FOOTER_MAINLINE()
        } else {
            s::CUSTOM_FOOTER()
        });
        // A disabled group of controls.
        if editable {
            self.grid.remove_css_class("perf-locked");
        } else {
            self.grid.add_css_class("perf-locked");
        }

        let resettable = !view::reset_commands(m, self.profile).is_empty();
        self.reset.set_sensitive(editable && resettable);
        let tip = if editable && !resettable {
            format!("{}\n{}", self.reset_tip, s::RESET_NOTHING())
        } else {
            self.reset_tip.clone()
        };
        self.reset.set_tooltip_text(Some(&tip));
    }

    /// "Start from": only with the stock values (the tested model's profile).
    fn update_start(&self, m: &UiModel, any: bool, editable: bool) {
        let mut known = false;
        for (mode, button) in &self.start_buttons {
            let Some(start) = view::start_from(m, self.profile, *mode) else {
                continue;
            };
            known = true;
            let outside: Vec<&str> = start
                .outside
                .iter()
                .map(|l| s::slider_name(l.key()))
                .collect();
            let nothing = start.commands.is_empty();
            button.set_sensitive(editable && !nothing);
            button.set_tooltip_text(Some(&s::start_from_tip(
                *mode,
                &outside,
                editable && nothing,
            )));
        }
        self.start.set_visible(any && known);
    }
}

/// Input state of one card: what the user moved and has not been sent yet.
#[derive(Default)]
struct Input {
    /// The range the controls show.
    range: Cell<Option<Range>>,
    /// The model's value (pending-aware).
    value: Cell<Option<u32>>,
    default: Cell<Option<u32>>,
    /// Slider moved by the user, not sent yet.
    local: Cell<Option<u32>>,
    /// A pointer button / touch is down on the slider.
    pressed: Cell<bool>,
    /// The number field has the keyboard focus.
    editing: Cell<bool>,
    /// Bumped on each keyboard change; a delayed send only runs if it is still the latest.
    generation: Cell<u32>,
}

struct LimitCard {
    limit: CustomLimit,
    base_w: Option<u32>,
    root: gtk::Box,
    /// Back to the default, while the value differs.
    reset: gtk::Button,
    field: gtk::Entry,
    unit: gtk::Label,
    slot: gtk::Box,
    scale: gtk::Scale,
    ticks: Ticks,
    min: gtk::Label,
    default: gtk::Label,
    max: gtk::Label,
    note: gtk::Label,
    /// The short-term limit is below the long-term one.
    below: gtk::Label,
    input: Input,
}

impl LimitCard {
    fn new(
        ctrl: &Controller,
        profile: Option<&'static HardwareProfile>,
        limit: CustomLimit,
        base_w: Option<u32>,
    ) -> Rc<Self> {
        let root = card(10);
        let name_text = s::slider_name(limit.key());

        // Name, help, number field, unit.
        let head = hbox(4);
        let name = wrapping(name_text, Type::Label);
        name.set_hexpand(true);
        head.append(&name);
        let help = gtk::Button::new();
        help.add_css_class("perf-help");
        help.set_child(Some(&draw::icon(Glyph::Info, 16)));
        help.set_valign(gtk::Align::Center);
        help.set_tooltip_text(Some(s::slider_help(limit.key())));
        help.update_property(&[gtk::accessible::Property::Label(&s::about(name_text))]);
        let reset = gtk::Button::new();
        reset.add_css_class("perf-help");
        reset.set_child(Some(&Icon::new("refresh", 16)));
        reset.set_valign(gtk::Align::Center);
        reset.set_visible(false);
        head.append(&reset);
        head.append(&help);
        let field = gtk::Entry::new();
        field.add_css_class("perf-numin");
        EntryExt::set_alignment(&field, 1.0);
        field.set_width_chars(3);
        field.set_max_width_chars(4);
        field.set_size_request(64, -1);
        field.set_valign(gtk::Align::Center);
        field.set_input_purpose(gtk::InputPurpose::Digits);
        field.update_property(&[gtk::accessible::Property::Label(name_text)]);
        head.append(&field);
        let unit = label(view::unit(limit).name(), Type::Caption);
        unit.set_size_request(20, -1);
        head.append(&unit);
        root.append(&head);

        // Slider with the default tick and the stock modes' ticks, 8 px below it.
        let slot = vbox(8);
        let scale = gtk::Scale::new(gtk::Orientation::Horizontal, None::<&gtk::Adjustment>);
        scale.add_css_class("perf-range");
        scale.set_draw_value(false);
        scale.update_relation(&[gtk::accessible::Relation::LabelledBy(&[name.upcast_ref()])]);
        slot.append(&scale);
        let ticks = Ticks::new();
        slot.append(&ticks.area);
        root.append(&slot);

        // min · default · max
        let range = gtk::CenterBox::new();
        let cap = || {
            let l = label("", Type::Caption);
            l.add_css_class("numeric");
            l
        };
        let (min, default, max) = (cap(), cap(), cap());
        may_be_cut(&default, EllipsizeMode::End);
        range.set_start_widget(Some(&min));
        range.set_center_widget(Some(&default));
        range.set_end_widget(Some(&max));
        root.append(&range);

        let note = wrapping("", Type::Caption);
        note.remove_css_class("muted");
        note.add_css_class("faint");
        note.set_visible(false);
        root.append(&note);
        let below = wrapping("", Type::Caption);
        below.set_visible(false);
        root.append(&below);
        root.set_visible(false);

        let card = Rc::new(Self {
            limit,
            base_w,
            root,
            reset,
            field,
            unit,
            slot,
            scale,
            ticks,
            min,
            default,
            max,
            note,
            below,
            input: Input::default(),
        });
        card.connect(ctrl, profile);
        card
    }

    fn connect(self: &Rc<Self>, ctrl: &Controller, profile: Option<&'static HardwareProfile>) {
        // Back to the default, as the model has it when clicked.
        let (c, limit) = (ctrl.clone(), self.limit);
        let weak = Rc::downgrade(self);
        self.reset.connect_clicked(move |b| {
            if let Some(command) = c.with_model(|m| view::reset_command(m, profile, limit)) {
                // The button hides once the default is set: the focus goes to the card's slider
                // instead of the window (not to its number, which would send what it shows when
                // left).
                if let Some(card) = weak.upgrade().filter(|_| b.has_focus()) {
                    card.scale.grab_focus();
                }
                c.send(command);
            }
        });

        // The user moves the slider: snap to a firmware step, show it, send on release.
        let weak = Rc::downgrade(self);
        let c = ctrl.clone();
        self.scale.connect_change_value(move |scale, _, value| {
            let Some(card) = weak.upgrade() else {
                return glib::Propagation::Stop;
            };
            let Some(range) = card.input.range.get() else {
                return glib::Propagation::Stop;
            };
            let v = range.snap(value);
            scale.set_value(f64::from(v));
            card.input.local.set(Some(v));
            card.show_value(Some(v), profile);
            if !card.input.pressed.get() {
                card.commit_later(&c);
            }
            glib::Propagation::Stop
        });

        // Press / release anywhere on the slider (seen before the slider's own gestures).
        let events = gtk::EventControllerLegacy::new();
        events.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        let c = ctrl.clone();
        events.connect_event(move |_, event| {
            if let Some(card) = weak.upgrade() {
                match event.event_type() {
                    gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                        card.input.pressed.set(true);
                    }
                    gdk::EventType::ButtonRelease
                    | gdk::EventType::TouchEnd
                    | gdk::EventType::TouchCancel => {
                        card.input.pressed.set(false);
                        card.commit(&c);
                    }
                    _ => {}
                }
            }
            glib::Propagation::Proceed
        });
        self.slot.add_controller(events);
        scroll_page_instead(&self.scale);

        // The number field: Enter or leaving it sends a valid value, else restores the shown one.
        let weak = Rc::downgrade(self);
        let c = ctrl.clone();
        self.field.connect_activate(move |_| {
            if let Some(card) = weak.upgrade() {
                card.commit_field(&c, profile);
            }
        });
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_enter(move |_| {
            if let Some(card) = weak.upgrade() {
                card.input.editing.set(true);
            }
        });
        let weak: Weak<Self> = Rc::downgrade(self);
        let c = ctrl.clone();
        focus.connect_leave(move |_| {
            if let Some(card) = weak.upgrade() {
                card.input.editing.set(false);
                card.commit_field(&c, profile);
            }
        });
        self.field.add_controller(focus);
    }

    /// Sends the slider's value if the user changed it.
    fn commit(&self, ctrl: &Controller) {
        self.input
            .generation
            .set(self.input.generation.get().wrapping_add(1));
        match self.input.local.take() {
            Some(v) if Some(v) != self.input.value.get() => {
                ctrl.send(Command::SetCustomLimit(self.limit, v));
            }
            _ => {}
        }
    }

    /// Keyboard changes: send once the keys have been still for a moment.
    fn commit_later(self: &Rc<Self>, ctrl: &Controller) {
        let generation = self.input.generation.get().wrapping_add(1);
        self.input.generation.set(generation);
        let weak = Rc::downgrade(self);
        let ctrl = ctrl.clone();
        glib::timeout_add_local_once(KEY_COMMIT_DELAY, move || {
            let Some(card) = weak.upgrade() else {
                return;
            };
            if card.input.generation.get() == generation && !card.input.pressed.get() {
                card.commit(&ctrl);
            }
        });
    }

    fn commit_field(&self, ctrl: &Controller, profile: Option<&'static HardwareProfile>) {
        let Some(range) = self.input.range.get() else {
            return;
        };
        if !self.field.is_sensitive() {
            return;
        }
        match view::parse_entry(&self.field.text(), self.limit, range, self.base_w) {
            Some(v) if Some(v) != self.input.value.get() => {
                self.input.local.set(None);
                ctrl.send(Command::SetCustomLimit(self.limit, v));
            }
            _ => self.show_value(self.input.value.get(), profile),
        }
    }

    /// The reset beside the number, while the value differs from the default and can be changed.
    fn set_reset(&self, shown: bool) {
        self.reset.set_visible(shown);
        if let Some(d) = self.input.default.get().filter(|_| shown) {
            let tip = s::reset_limit(&self.fmt(d));
            self.reset.set_tooltip_text(Some(&tip));
            self.reset
                .update_property(&[gtk::accessible::Property::Label(&tip)]);
        }
    }

    /// The note under the short-term slider: `long` is the long-term limit above it.
    fn set_below(&self, long: Option<u32>) {
        self.below.set_visible(long.is_some());
        if let Some(long) = long {
            self.below.set_text(&s::below_long_term(&self.fmt(long)));
        }
    }

    fn shown(&self, v: u32) -> String {
        view::shown_value(self.limit, v, self.base_w)
    }

    fn fmt(&self, v: u32) -> String {
        view::unit(self.limit).with(&self.shown(v))
    }

    fn update(&self, v: &view::LimitView, profile: Option<&'static HardwareProfile>) {
        self.root.set_visible(v.range.is_some());
        let Some(range) = v.range else {
            return;
        };
        if self.input.range.get() != Some(range) {
            let spec = view::profile_slider(profile, self.limit);
            self.input.range.set(Some(range));
            let adj = self.scale.adjustment();
            let value = v.value.unwrap_or(range.min).clamp(range.min, range.max);
            adj.configure(
                f64::from(value),
                f64::from(range.min),
                f64::from(range.max),
                f64::from(range.step),
                f64::from(range.step * 5),
                0.0,
            );
            self.min.set_text(&self.fmt(range.min));
            self.max.set_text(&self.fmt(range.max));
            let modes = profile.zip(spec).map(|(p, spec)| stock::values(p, spec));
            if let Some(modes) = &modes {
                self.slot
                    .set_tooltip_text(Some(&self.ticks_tip(range, modes, v.default)));
            }
            // A stock Performance value above what Custom allows (Dynamic Boost).
            let performance = modes.map(|m| m[2].value);
            let note = match (self.limit, self.base_w, performance) {
                (CustomLimit::GpuCtgp, Some(base), _) => Some(s::ctgp_note(base)),
                (_, _, Some(p)) if u32::try_from(p).is_ok_and(|p| p > range.max) => Some(
                    s::above_custom_note(&self.fmt(p as u32), &self.fmt(range.max)),
                ),
                _ => None,
            };
            self.note.set_visible(note.is_some());
            self.note.set_text(note.as_deref().unwrap_or(""));
        }
        self.input.value.set(v.value);
        self.input.default.set(v.default);

        self.scale.set_sensitive(v.editable);
        self.field.set_sensitive(v.editable);
        self.unit.set_sensitive(v.editable);
        self.root
            .set_tooltip_text((!v.live).then_some(s::LIMIT_NO_DRIVER()));
        if !v.editable {
            self.input.local.set(None);
        }
        // Keep what the user is doing; the model wins otherwise.
        if !self.input.pressed.get() && self.input.local.get().is_none() {
            if let Some(value) = v.value {
                self.scale.set_value(f64::from(value));
            }
            if !self.input.editing.get() {
                self.show_value(v.value, profile);
                return;
            }
        }
        self.show_caption(self.input.local.get().or(v.value), profile);
    }

    /// The field, the caption and the ticks for value `v`.
    fn show_value(&self, v: Option<u32>, profile: Option<&'static HardwareProfile>) {
        self.field
            .set_text(&v.map_or_else(|| strings::NO_VALUE.to_owned(), |v| self.shown(v)));
        self.show_caption(v, profile);
    }

    fn show_caption(&self, v: Option<u32>, profile: Option<&'static HardwareProfile>) {
        let Some(range) = self.input.range.get() else {
            return;
        };
        let default = self.input.default.get();
        let changed = matches!((v, default), (Some(v), Some(d)) if v != d);
        self.default
            .set_text(&default.map_or_else(String::new, |d| {
                let offset =
                    (self.limit == CustomLimit::GpuCtgp && self.base_w.is_some()).then_some(d);
                s::default_caption(&self.fmt(d), offset, changed)
            }));

        let mut marks: Vec<(f64, TickKind)> = Vec::new();
        if let (Some(profile), Some(spec)) = (profile, view::profile_slider(profile, self.limit)) {
            for stock in stock::values(profile, spec) {
                let kind = match stock.mode {
                    ThermalMode::Quiet => TickKind::Quiet,
                    ThermalMode::Balanced => TickKind::Balanced,
                    _ => continue,
                };
                // A stock value outside the range gets no tick (the tooltip still gives it).
                match u32::try_from(stock.value) {
                    Ok(value) if (range.min..=range.max).contains(&value) => {
                        marks.push((range.fraction(f64::from(value)), kind));
                    }
                    _ => {}
                }
            }
        }
        if let Some(d) = default {
            let kind = if changed {
                TickKind::Changed
            } else {
                TickKind::Default
            };
            marks.push((range.fraction(f64::from(d)), kind));
        }
        self.ticks.set(marks);
    }

    /// Tooltip of the ticks: the stock values (with the ones outside the range marked), what the
    /// tall tick is, and where a stock mode differs from the firmware table.
    fn ticks_tip(
        &self,
        range: Range,
        modes: &[stock::StockValue; 3],
        default: Option<u32>,
    ) -> String {
        let fmt_i = |v: i32| u32::try_from(v).map_or_else(|_| v.to_string(), |v| self.fmt(v));
        let placement = |v: i32| match u32::try_from(v) {
            Ok(v) if v > range.max => Placement::Above,
            Ok(v) if v >= range.min => Placement::Inside,
            _ => Placement::Below,
        };
        let values: Vec<String> = modes
            .iter()
            .map(|v| s::stock_value(v.mode, &fmt_i(v.value), placement(v.value)))
            .collect();
        let mut lines = vec![values.join(" · ")];
        let performance = modes[2].value;
        if let Some(d) = default {
            lines.push(if placement(performance) == Placement::Above {
                s::default_tick_capped(&self.fmt(d), &fmt_i(performance))
            } else {
                s::default_tick(&self.fmt(d))
            });
        }
        for v in modes {
            if let Some(table) = v.table {
                lines.push(s::table_differs(
                    v.mode,
                    &fmt_i(table),
                    &fmt_i(v.value),
                    v.on_ac,
                ));
            }
        }
        lines.join("\n")
    }
}

/// The wheel over a limit's slider scrolls the page instead of changing a firmware limit.
fn scroll_page_instead(scale: &gtk::Scale) {
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
    scroll.connect_scroll(|c, _, dy| {
        let page = c
            .widget()
            .and_then(|w| w.ancestor(gtk::ScrolledWindow::static_type()))
            .and_downcast::<gtk::ScrolledWindow>();
        if let Some(page) = page {
            let adj = page.vadjustment();
            let delta = match c.unit() {
                gdk::ScrollUnit::Wheel => dy * adj.page_size().powf(2.0 / 3.0),
                _ => dy,
            };
            adj.set_value(adj.value() + delta);
        }
        glib::Propagation::Stop
    });
    scale.add_controller(scroll);
}
