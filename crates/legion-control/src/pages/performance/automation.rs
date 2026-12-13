//! The two rows under the thermal modes. Power-profile sync has no switch, because it needs none:
//! power-profiles-daemon keeps GNOME's power mode and the thermal mode the same, and the row says
//! whether it does. The mode per power source is the service's (docs/DESIGN.md 4.4), which
//! follows the charger with or without the app.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gtk::prelude::*;
use legion_control_core::{PowerSource, PowerSourceModes, ThermalMode};

use super::{reason_line, strings as s, view};
use crate::{
    data::{Command, Controller, UiModel, desktop::ProfileSync},
    strings,
    style::tokens,
    widgets::{
        common::{Badge, BadgeTone, Type, hbox, label, pointer, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
        toggle::Toggle,
    },
};

/// Title over a caption that can turn into "Unavailable · …".
struct RowText {
    col: gtk::Box,
    title: gtk::Label,
    caption: gtk::Label,
    icon: Option<gtk::Widget>,
}

impl RowText {
    fn new(title: &str) -> Self {
        let col = vbox(0);
        let title = wrapping(title, Type::Label);
        title.add_css_class("row-title");
        col.append(&title);
        let (line, caption) = reason_line("");
        line.set_margin_top(2);
        col.append(&line);
        Self {
            col,
            title,
            caption,
            icon: line.first_child(),
        }
    }

    fn set(&self, row: &impl IsA<gtk::Widget>, text: Result<&str, &str>) {
        match text {
            Ok(caption) => {
                row.remove_css_class("unavailable");
                self.caption.set_text(caption);
            }
            Err(reason) => {
                row.add_css_class("unavailable");
                self.caption.set_text(&strings::unavailable(reason));
            }
        }
        if let Some(icon) = &self.icon {
            icon.set_visible(text.is_err());
        }
    }
}

/// The list of modes for one power source.
struct ModeList {
    source: PowerSource,
    drop: gtk::DropDown,
    /// What it holds, in order.
    modes: Rc<RefCell<Vec<ThermalMode>>>,
}

impl ModeList {
    fn update(&self, view: &view::PowerModes) {
        let offered = view.offered(self.source);
        if *self.modes.borrow() != offered {
            let names: Vec<&str> = offered.iter().map(|&m| strings::mode_name(m)).collect();
            self.drop.set_model(Some(&gtk::StringList::new(&names)));
            self.modes.replace(offered.clone());
        }
        let mode = view.modes.mode_for(self.source);
        let index = offered.iter().position(|&m| m == mode);
        let index = index.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32);
        if self.drop.selected() != index {
            self.drop.set_selected(index);
        }
        self.drop.set_sensitive(view.can_change);
        self.drop.set_tooltip_text(if view.modes.enabled {
            Some(s::auto_list_tip(self.source))
        } else {
            view.tip
        });
    }
}

pub struct Automation {
    pub root: gtk::Box,
    sync: FlexWrap,
    sync_text: RowText,
    in_sync: Badge,
    auto: FlexWrap,
    auto_text: RowText,
    lists: Vec<ModeList>,
    toggle: Toggle,
    updating: Rc<Cell<bool>>,
}

impl Automation {
    pub fn new(ctrl: &Controller) -> Self {
        let root = vbox(0);
        let sync = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        sync.add_css_class("qs-row");
        let sync_text = RowText::new(s::SYNC_TITLE());
        // The badge goes below in a narrow window.
        sync.push_flex(&sync_text.col, Some(170), 1.0);
        let in_sync = Badge::with_icon(strings::IN_SYNC(), "check");
        in_sync.set_tone(BadgeTone::Positive);
        in_sync.root.set_tooltip_text(Some(s::SYNC_TIP()));
        sync.push(&in_sync.root);
        root.append(&sync);

        // Text and lists wrap like the other rows; the switch stays at the end.
        let auto = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        auto.add_css_class("qs-row");
        let body = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        let auto_text = RowText::new(s::AUTO_TITLE());
        body.push_flex(&auto_text.col, Some(260), 1.0);
        let selects = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
        let updating = Rc::new(Cell::new(false));
        let mut lists = Vec::new();
        for source in PowerSource::ALL {
            // Each caption stays with its list when the row wraps.
            let pair = hbox(tokens::SPACE_2);
            let l = label(s::auto_source(source), Type::Caption);
            l.set_valign(gtk::Align::Center);
            pair.append(&l);
            let drop = gtk::DropDown::from_strings(&[]);
            drop.add_css_class("sel");
            drop.set_valign(gtk::Align::Center);
            drop.update_relation(&[gtk::accessible::Relation::LabelledBy(&[l.upcast_ref()])]);
            pointer(&drop);
            pair.append(&drop);
            selects.push(&pair);
            let modes = Rc::new(RefCell::new(Vec::new()));
            let (c, held, quiet) = (ctrl.clone(), modes.clone(), updating.clone());
            drop.connect_selected_notify(move |drop| {
                let mode = held.borrow().get(drop.selected() as usize).copied();
                if let (Some(mode), false) = (mode, quiet.get()) {
                    change(&c, |modes| match source {
                        PowerSource::PluggedIn => modes.plugged_in = mode,
                        PowerSource::Battery => modes.on_battery = mode,
                    });
                }
            });
            lists.push(ModeList {
                source,
                drop,
                modes,
            });
        }
        body.push(&selects);
        // Basis 0: the body takes what the switch leaves, so the switch never wraps away.
        auto.push_flex(&body, Some(0), 1.0);
        let toggle = Toggle::default();
        let title = auto_text.title.upcast_ref();
        toggle.update_relation(&[gtk::accessible::Relation::LabelledBy(&[title])]);
        let c = ctrl.clone();
        toggle.connect_user_toggled(move |_, on| change(&c, |modes| modes.enabled = on));
        auto.push(&toggle);
        root.append(&auto);

        Self {
            root,
            sync,
            sync_text,
            in_sync,
            auto,
            auto_text,
            lists,
            toggle,
            updating,
        }
    }

    pub fn update(&self, m: &UiModel) {
        let extreme = m.device.desktop_performance_is_extreme;
        let sync = strings::profile_sync(m.profile_sync, extreme);
        self.sync_text.set(&self.sync, sync);
        // Not in step there: the desktop shows Balanced for our Performance.
        let in_sync = m.profile_sync == Some(ProfileSync::InSync) && !extreme;
        self.in_sync.root.set_visible(in_sync);

        let view = view::power_modes(m);
        let text = view.text.as_ref();
        self.auto_text
            .set(&self.auto, text.map(String::as_str).map_err(String::as_str));
        self.updating.set(true);
        for list in &self.lists {
            list.update(&view);
        }
        self.updating.set(false);
        self.toggle.set_active(view.modes.enabled);
        self.toggle.set_sensitive(view.can_change);
        self.toggle.set_tooltip_text(view.tip);
    }
}

/// The setter takes the switch and both modes together.
fn change(ctrl: &Controller, f: impl FnOnce(&mut PowerSourceModes)) {
    if let Some(mut modes) = ctrl.with_model(UiModel::power_source_modes) {
        f(&mut modes);
        ctrl.send(Command::SetPowerSourceModes(modes));
    }
}
