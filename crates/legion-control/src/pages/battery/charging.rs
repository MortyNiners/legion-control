//! "Charging mode": three selectable option cards (`.opt` with a radio dot) in a
//! `repeat(auto-fill, minmax(220px, 1fr))` grid. The modes go through the daemon
//! (the battery's `charge_types`); conservation and rapid charge exclude each other, which the
//! card that would switch the other one off says in warning colour. A caption under the cards says
//! that the service sets the choice back after a start in which something else changed it while
//! the laptop was off, where it does.
//!
//! The firmware of most Legions has rapid charge only with the laptop's own adapter. Chosen without
//! it, the card is the selected one and says what it waits for; after a start without it, it cannot
//! be picked and says so ([`UiModel::rapid_charge_lock`]).
//!
//! While GNOME's “Preserve Battery Health” is on, UPower sets Conservation at its next start, which
//! the service then takes as the choice: Normal or Rapid charge picked here would not last. A note
//! says so, with a button that turns GNOME's switch off ([`LimitNotice`]); nothing changes it
//! without that click.

use std::{cell::Cell, rc::Rc};

use gtk::prelude::*;
use legion_control_core::{BatteryMode, Feature};

use super::{data::DemoMode, strings as s};
use crate::{
    data::{Command, Controller, RapidChargeLock, UiModel},
    strings as app,
    style::tokens,
    widgets::{
        common::{Type, button, hbox, pointer, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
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
    group: gtk::Box,
    options: Vec<ModeOption>,
    reason: gtk::Box,
    reason_text: gtk::Label,
    limit: LimitNotice,
    /// "… sets your choice back at the next start."
    kept: gtk::Label,
}

/// GNOME's “Preserve Battery Health” takes the mode shown back at the next start: what it does,
/// and a button that turns it off (then the mode is set again). Without the service, the text alone.
struct LimitNotice {
    root: FlexWrap,
    text: gtk::Label,
    off: gtk::Button,
    /// The mode the button keeps.
    keep: Rc<Cell<Option<BatteryMode>>>,
}

impl LimitNotice {
    fn new(ctrl: &Controller) -> Self {
        let root = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        root.add_css_class("banner");
        root.add_css_class("warn");
        root.set_accessible_role(gtk::AccessibleRole::Note);
        root.set_visible(false);
        let icon = Icon::new("warning", 20);
        root.push(&icon);
        let text = wrapping("", Type::Label);
        text.set_hexpand(true);
        root.push_flex(&text, Some(240), 1.0);
        let off = button(s::CHARGE_LIMIT_OFF(), &[]);
        // Read with the text before it, which says what “it” is.
        off.update_relation(&[gtk::accessible::Relation::DescribedBy(&[text.upcast_ref()])]);
        root.push(&off);
        let keep: Rc<Cell<Option<BatteryMode>>> = Rc::default();
        let (c, kept) = (ctrl.clone(), keep.clone());
        off.connect_clicked(move |_| {
            if let Some(mode) = kept.get() {
                c.turn_off_charge_limit(mode);
            }
        });
        Self {
            root,
            text,
            off,
            keep,
        }
    }

    fn update(&self, m: &UiModel, mode: Option<BatteryMode>) {
        let taken_back = m.charge_limit_takes_back(mode);
        self.root.set_visible(taken_back.is_some());
        self.keep.set(taken_back);
        if let Some(mode) = taken_back {
            self.text.set_text(&s::charge_limit_takes_back(mode));
        }
        self.off.set_visible(m.can_change());
        self.off.set_sensitive(m.charge_limit_pending.is_none());
    }
}

/// Whether the card of `mode` can be picked, and its tooltip: only a mode the kernel lists (no Rapid
/// charge through lenovo-wmi-other, for one), while the service runs.
fn offered(m: &UiModel, mode: BatteryMode) -> (bool, Option<&'static str>) {
    let editable = m.can_change();
    let supported = m.caps.battery_modes.contains(&mode);
    let blocked = m.unavailable(Feature::BatteryMode, None).is_some();
    let tip = if !editable {
        Some(app::SETTINGS_READ_ONLY())
    } else if supported {
        None
    } else {
        // The card itself says it when it is only for now.
        let locked = mode == BatteryMode::Rapid && m.rapid_charge_lock().is_some();
        (!locked).then(app::NOT_SUPPORTED_HERE)
    };
    (editable && supported && !blocked, tip)
}

/// The line at the end of a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Note {
    /// What the mode waits for.
    Lock(&'static str),
    /// What picking the mode turns off.
    TurnsOff(&'static str),
}

/// The note on the card of `mode` while `selected` is the chosen one. A card that cannot be picked
/// turns nothing off.
fn note(m: &UiModel, mode: BatteryMode, selected: Option<BatteryMode>) -> Option<Note> {
    if mode == BatteryMode::Rapid
        && let Some(lock) = m.rapid_charge_lock()
    {
        return Some(Note::Lock(s::rapid_charge_lock(lock)));
    }
    let (pickable, _) = offered(m, mode);
    selected
        .filter(|&selected| pickable && excludes(mode) == Some(selected))
        .and_then(s::turns_off)
        .map(Note::TurnsOff)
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
                name.add_css_class("bat-opt-title");
                top.append(&name);
                content.append(&top);
                let desc = wrapping(s::mode_description(mode), Type::Caption);
                content.append(&desc);
                let note = wrapping("", Type::Caption);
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

        let limit = LimitNotice::new(ctrl);
        root.append(&limit.root);

        let kept = wrapping(s::CHARGING_MODE_KEPT(), Type::Caption);
        kept.set_visible(false);
        root.append(&kept);

        Self {
            root,
            group,
            options,
            reason,
            reason_text,
            limit,
            kept,
        }
    }

    pub fn update(&self, m: &UiModel, mode: Option<BatteryMode>) {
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

            let (sensitive, tip) = offered(m, opt.mode);
            opt.button.set_sensitive(sensitive);
            opt.button.set_tooltip_text(tip);

            let note = note(m, opt.mode, mode);
            opt.note.set_visible(note.is_some());
            let (text, class) = match note {
                Some(Note::TurnsOff(text)) => (text, "bat-note"),
                Some(Note::Lock(text)) => (text, "muted"),
                None => ("", "muted"),
            };
            opt.note.set_text(text);
            for name in ["bat-note", "muted"] {
                match name == class {
                    true => opt.note.add_css_class(name),
                    false => opt.note.remove_css_class(name),
                }
            }
        }

        // A card that cannot be picked takes no focus, so the group reads its note out.
        match m.rapid_charge_lock() {
            Some(lock @ RapidChargeLock::AfterRestart) => {
                let text = s::rapid_charge_lock_line(lock);
                self.group
                    .update_property(&[gtk::accessible::Property::Description(&text)]);
            }
            _ => self
                .group
                .reset_property(gtk::AccessibleProperty::Description),
        }
        self.limit.update(m, mode);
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

#[cfg(test)]
mod tests {
    use legion_control_core::fake::FakeLaptop;

    use super::*;
    use crate::data::ServiceStatus;

    fn model(laptop: &str) -> UiModel {
        let mut m = UiModel::of_sysfs(FakeLaptop::new(laptop).sysfs());
        m.service = ServiceStatus::Running { version: None };
        m
    }

    /// Linux 7.2's lenovo-wmi-other, where ideapad has no battery methods: Normal and Conservation
    /// can be picked, Rapid charge cannot (the kernel has no Fast there), as on any laptop whose
    /// kernel lacks a mode.
    #[test]
    fn lenovo_wmi_other_offers_normal_and_conservation_alone() {
        use BatteryMode::{Conservation, Normal, Rapid};
        let m = model("wmi-other-battery-7.2");
        assert_eq!(m.battery_mode(), Some(Normal));
        assert_eq!(offered(&m, Normal), (true, None));
        assert_eq!(offered(&m, Conservation), (true, None));
        assert_eq!(offered(&m, Rapid), (false, Some(app::NOT_SUPPORTED_HERE())));
        // The tested laptop has all three; without the service none can be picked.
        let mut m = model("82rg");
        for mode in BatteryMode::ALL {
            assert_eq!(offered(&m, mode), (true, None), "{mode:?}");
        }
        m.service = ServiceStatus::Connecting;
        assert_eq!(
            offered(&m, Normal),
            (false, Some(app::SETTINGS_READ_ONLY()))
        );
    }

    /// Rapid charge picked, or left on, without the full-power adapter: it is the selected card, it
    /// says what it needs, and nothing says that the battery charges rapidly.
    #[test]
    fn a_waiting_rapid_charge_is_selected_and_says_what_it_needs() {
        use BatteryMode::{Conservation, Normal, Rapid};
        let needs = Some(Note::Lock(s::RAPID_NEEDS_ADAPTER()));
        let mut m = model("82rg");
        m.settings.battery_mode = Some(Normal);
        m.settings.battery_mode_waiting = Some(Rapid);
        for (online, full) in [(false, Some(false)), (true, Some(false)), (true, None)] {
            m.power.ac_online = Some(online);
            m.settings.ac_full_power = full;
            assert_eq!(m.battery_mode(), Some(Rapid));
            assert_eq!(m.battery_mode_now(), Some(Normal));
            assert_eq!(note(&m, Rapid, Some(Rapid)), needs, "{online} {full:?}");
            assert_eq!(offered(&m, Rapid), (true, None));
            // The other cards are as with Rapid charge on.
            let turns_off = s::turns_off(Rapid).map(Note::TurnsOff);
            assert_eq!(note(&m, Conservation, Some(Rapid)), turns_off);
            assert_eq!(note(&m, Normal, Some(Rapid)), None);
        }
        // The adapter is there: it starts within seconds, and the note would contradict it.
        m.settings.ac_full_power = Some(true);
        assert_eq!(note(&m, Rapid, Some(Rapid)), None);
        // Another mode is being set.
        m.settings.ac_full_power = Some(false);
        m.pending.push(Command::SetBatteryMode(Conservation));
        assert_eq!(m.battery_mode(), Some(Conservation));
        let turns_off = s::turns_off(Conservation).map(Note::TurnsOff);
        assert_eq!(note(&m, Rapid, m.battery_mode()), turns_off);
        // Without the service the card cannot be picked, so it turns nothing off.
        m.service = ServiceStatus::Connecting;
        assert_eq!(note(&m, Rapid, m.battery_mode()), None);
    }

    /// Started without the charger: the card cannot be picked, says when it can, and does not say
    /// what picking it would turn off.
    #[test]
    fn rapid_charge_after_a_restart_is_no_missing_feature() {
        use BatteryMode::{Conservation, Normal, Rapid};
        let mut m = model("82rg");
        m.caps.battery_modes = vec![Normal, Conservation];
        assert_eq!(offered(&m, Rapid), (false, Some(app::NOT_SUPPORTED_HERE())));
        assert_eq!(note(&m, Rapid, Some(Conservation)), None);
        m.caps.unavailable.push(legion_control_core::Unavailable {
            feature: Feature::BatteryMode,
            value: Some(Rapid.code().to_owned()),
            reason: String::new(),
            code: legion_control_core::read::CODE_RAPID_AFTER_RESTART.to_owned(),
        });
        let later = Some(Note::Lock(s::RAPID_AFTER_RESTART()));
        for selected in BatteryMode::ALL {
            assert_eq!(note(&m, Rapid, Some(selected)), later, "{selected:?}");
        }
        assert_eq!(offered(&m, Rapid), (false, None), "the card says it");
        // It says nothing about the other two.
        assert_eq!(m.unavailable(Feature::BatteryMode, None), None);
        assert_eq!(offered(&m, Normal), (true, None));
        assert_eq!(offered(&m, Conservation), (true, None));
        // Chosen before that start: still the selected card.
        m.settings.battery_mode = Some(Normal);
        m.settings.battery_mode_waiting = Some(Rapid);
        assert_eq!(m.battery_mode(), Some(Rapid));
    }

    /// Both modes on in the firmware, with and without the service: the page is as with Conservation.
    #[test]
    fn both_modes_on_leaves_the_page_as_it_is() {
        let laptop = FakeLaptop::new("82rg");
        laptop.put(
            legion_control_core::paths::BAT_CHARGE_TYPES,
            legion_control_core::fake::EINVAL,
        );
        let mut m = UiModel::of_sysfs(laptop.sysfs());
        assert_eq!(m.battery_mode(), Some(BatteryMode::Conservation));
        assert_eq!(m.unavailable(Feature::BatteryMode, None), None);
        m.service = ServiceStatus::Running { version: None };
        for mode in BatteryMode::ALL {
            assert_eq!(offered(&m, mode), (true, None), "{mode:?}");
        }
    }
}
