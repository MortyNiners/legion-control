//! "Fans" panel: live fan speeds and temperatures, the fan-curve card and the full-speed row.
//!
//! Curve card: the editor shows the curve the daemon wrote last (`m.fan_curve()`; the firmware's
//! own curve can't be read), edits a draft within the firmware's limits (`caps.fan_curve`) that the
//! controller keeps, presets set the draft, Reset goes back to the applied curve, "Apply curve" sends
//! `SetFanCurve` (used while Custom runs; the daemon stores it otherwise). The daemon's
//! temperature watchdog backs it up and locks the editor while it holds the fans at full speed.
//!
//! Full speed: a live switch (`SetFanFullSpeed`), held on while the watchdog has tripped.
//! Extreme mode appears only on models whose profile has it (not on 82RG).
//!
//! The speeds are our kernel module's. On a machine type whose owner tested the fan speeds of
//! `lenovo-wmi-other` (`UiModel::firmware_fans_offered`) the first two cards show those instead,
//! as "Fan 1" and "Fan 2" ([`firmware_cards`]): the kernel does not say which fan cools what.

use std::{cell::Cell, rc::Rc};

use gtk::prelude::*;
use legion_control_core::{
    DgpuPower, FanCurveLimits, Feature, ThermalMode, profile::HardwareProfile, read,
};

use super::{
    curve::{CurveEditor, Now},
    sensors::EcReadings,
    stock, strings as s,
    thermal::{coming_text, disabled_toggle},
    view::{self, Levels, Preset},
};
use crate::{
    data::{Command, Controller, CurveDraft, UiModel, firmware_fans},
    strings,
    style::tokens,
    widgets::{
        common::{BadgeTone, Type, button, card, hbox, label, vbox, wrapping},
        flex::{CrossAlign, FlexWrap, Justify},
        grid::AutoGrid,
        segmented::{SegOption, Segmented},
        toggle::Toggle,
    },
};

/// A temperature is shown in the warning colour within this many °C of the limit at which the
/// current mode slows the chip down (the profile's stock value for that mode). Without a profile
/// or a known mode it stays in ink.
const WARN_MARGIN_C: f64 = 10.0;

/// The temperature limit (profile slider `key`) that `mode` applies.
fn temp_limit(
    profile: Option<&HardwareProfile>,
    key: &str,
    mode: Option<ThermalMode>,
) -> Option<f64> {
    let profile = profile?;
    let spec = profile.custom_sliders.iter().find(|s| s.key == key)?;
    let value = match mode? {
        ThermalMode::Custom => spec.custom_default,
        mode => {
            stock::values(profile, spec)
                .iter()
                .find(|v| v.mode == mode)?
                .value
        }
    };
    Some(f64::from(value))
}

fn near_limit(t: Option<f64>, limit: Option<f64>) -> bool {
    matches!((t, limit), (Some(t), Some(limit)) if t >= limit - WARN_MARGIN_C)
}

struct Metric {
    caption: gtk::Label,
    value: gtk::Label,
    suffix: gtk::Label,
    card: gtk::Box,
}

fn metric_card(caption: &str) -> Metric {
    let card = card(0);
    let caption = wrapping(caption, Type::Caption);
    card.append(&caption);
    let row = hbox(6);
    let value = label(strings::NO_VALUE, Type::Metric);
    value.set_valign(gtk::Align::BaselineFill);
    let suffix = wrapping("", Type::Caption);
    suffix.set_valign(gtk::Align::BaselineFill);
    row.append(&value);
    row.append(&suffix);
    card.append(&row);
    Metric {
        caption,
        value,
        suffix,
        card,
    }
}

/// What a card of a fan of `lenovo-wmi-other` shows.
#[derive(Debug, PartialEq)]
struct FanCard {
    caption: String,
    value: Option<String>,
    /// After the value: its unit, or why there is none.
    note: String,
    tip: String,
}

/// The cards of the fans of `lenovo-wmi-other`, as the kernel numbers them.
fn firmware_cards(m: &UiModel) -> Vec<FanCard> {
    let every = strings::firmware_read_every(firmware_fans::EVERY);
    let fan_card = |number: u32, value: Option<String>, note: &str, tip: &str| FanCard {
        caption: strings::fan(number),
        value,
        note: note.to_owned(),
        tip: tip.to_owned(),
    };
    let numbers = 1..=firmware_fans::SHOWN as u32;
    match m.firmware_fans.as_deref() {
        // Before the first reading.
        None => numbers.map(|n| fan_card(n, None, "", &every)).collect(),
        Some([]) => {
            let reason = strings::unavailable_reason(read::CODE_NO_KERNEL_INTERFACE, "");
            let tip = strings::FIRMWARE_FANS_MISSING_TIP();
            numbers.map(|n| fan_card(n, None, &reason, tip)).collect()
        }
        Some(fans) => fans
            .iter()
            .map(|fan| match fan.rpm {
                Some(rpm) => {
                    let rpm = strings::thousands(rpm.into());
                    fan_card(fan.number, Some(rpm), s::RPM(), &every)
                }
                None => {
                    let reason = strings::unavailable_reason(read::CODE_UNREADABLE, "");
                    fan_card(fan.number, None, &reason, &every)
                }
            })
            .collect(),
    }
}

impl Metric {
    fn set(&self, value: Option<String>, suffix: &str, warn: bool) {
        self.value
            .set_text(value.as_deref().unwrap_or(strings::NO_VALUE));
        self.suffix.set_text(suffix);
        if warn {
            self.value.add_css_class("perf-warn");
        } else {
            self.value.remove_css_class("perf-warn");
        }
    }
}

pub struct FansPanel {
    pub root: gtk::Box,
    profile: Option<&'static HardwareProfile>,
    cpu_fan: Metric,
    gpu_fan: Metric,
    cpu_temp: Metric,
    gpu_temp: Metric,
    curve: Option<Rc<CurveCard>>,
    full_speed: Toggle,
    full_speed_sub: gtk::Label,
}

impl FansPanel {
    pub fn new(ctrl: &Controller, profile: Option<&'static HardwareProfile>) -> Self {
        let root = vbox(tokens::SPACE_4);
        root.add_css_class("panel");
        let title = wrapping(strings::FANS(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        root.append(&title);

        let grid = AutoGrid::new(180, tokens::SPACE_3);
        let cpu_fan = metric_card(s::CPU_FAN());
        let gpu_fan = metric_card(s::GPU_FAN());
        let cpu_temp = metric_card(s::CPU_TEMP());
        let gpu_temp = metric_card(s::GPU_TEMP());
        for m in [&cpu_fan, &gpu_fan, &cpu_temp, &gpu_temp] {
            grid.push(&m.card);
        }
        root.append(&grid);

        // The thresholds and RPM per level are the profile's: no chart without one.
        let curve = profile.map(|p| {
            let limits = ctrl.with_model(|m| view::curve_limits(m, Some(p))).map_or(
                FanCurveLimits {
                    min_levels: p.fan_curve.min_levels,
                    max_level: p.fan_curve.levels,
                },
                |(l, _)| l,
            );
            let card = CurveCard::new(ctrl, p, limits);
            root.append(&card.root);
            card
        });

        let rows = vbox(0);
        let full = hbox(tokens::SPACE_4);
        full.add_css_class("qs-row");
        let text = vbox(0);
        text.set_hexpand(true);
        let title = wrapping(s::FULL_SPEED_TITLE(), Type::Label);
        title.add_css_class("row-title");
        text.append(&title);
        let full_speed_sub = wrapping(s::FULL_SPEED_SUB(), Type::Caption);
        full_speed_sub.set_margin_top(2);
        text.append(&full_speed_sub);
        full.append(&text);
        let full_speed = Toggle::default();
        full_speed.set_valign(gtk::Align::Center);
        full_speed.update_relation(&[gtk::accessible::Relation::LabelledBy(&[title.upcast_ref()])]);
        let c = ctrl.clone();
        full_speed.connect_user_toggled(move |_, on| c.send(Command::SetFanFullSpeed(on)));
        full.append(&full_speed);
        rows.append(&full);
        if profile.is_some_and(|p| p.has_extreme_mode) {
            let row = hbox(tokens::SPACE_4);
            row.add_css_class("qs-row");
            let text = coming_text(
                s::EXTREME_TITLE(),
                s::EXTREME_SUB(),
                Some((s::EXTREME_BADGE(), BadgeTone::Warning)),
            );
            text.set_hexpand(true);
            row.append(&text);
            row.append(&disabled_toggle(false));
            rows.append(&row);
        }
        root.append(&rows);

        Self {
            root,
            profile,
            cpu_fan,
            gpu_fan,
            cpu_temp,
            gpu_temp,
            curve,
            full_speed,
            full_speed_sub,
        }
    }

    pub fn update(&self, m: &UiModel, ec: &EcReadings) {
        let fans = if m.firmware_fans_offered() {
            self.update_firmware_fans(m);
            None
        } else {
            self.update_fans(m)
        };

        // The EC sensor is the one the fan thresholds refer to; the processor's own sensor
        // (k10temp, coretemp) when it is missing.
        let mode = m.thermal_mode();
        let cpu_c = ec.cpu_temp_c.or(m.cpu.temp_c);
        self.cpu_temp.set(
            cpu_c.map(strings::celsius),
            "",
            near_limit(cpu_c, temp_limit(self.profile, "cpu-temp-limit", mode)),
        );
        self.cpu_temp
            .card
            .set_tooltip_text(match (ec.cpu_temp_c, m.cpu.temp_c) {
                (Some(_), _) => Some(s::EC_TIP()),
                (None, Some(_)) => Some(s::CPU_TEMP_SOC_TIP()),
                _ => None,
            });

        // The EC reads 0 while the dGPU sleeps: the model already turns that into None.
        let gpu_c = m.gpu.temp_c;
        let gpu_note = match (gpu_c, m.gpu.power) {
            (None, DgpuPower::Suspended) => s::GPU_SLEEPING(),
            (None, DgpuPower::Off) => s::GPU_OFF(),
            _ => "",
        };
        self.gpu_temp.set(
            gpu_c.map(strings::celsius),
            gpu_note,
            near_limit(gpu_c, temp_limit(self.profile, "gpu-temp-limit", mode)),
        );

        if let Some(curve) = &self.curve {
            curve.editor.set_now(Now { cpu_c, gpu_c, fans });
            curve.update(m);
        }

        let f = view::full_speed(m, ec.full_speed);
        self.full_speed.set_active(f.active);
        self.full_speed.set_sensitive(f.sensitive);
        let refused = m
            .unavailable(Feature::FanFullSpeed, None)
            .filter(|_| !m.caps.fan_full_speed);
        match (f.held, refused) {
            (true, _) => self.full_speed_sub.set_text(s::FULL_SPEED_HELD()),
            (false, Some(reason)) => self.full_speed_sub.set_text(&strings::unavailable(&reason)),
            (false, None) => self.full_speed_sub.set_text(s::FULL_SPEED_SUB()),
        }
        let tip = if f.held {
            Some(s::FULL_SPEED_HELD())
        } else if !m.can_change() {
            Some(strings::SETTINGS_READ_ONLY())
        } else if !m.caps.fan_full_speed {
            Some(s::FULL_SPEED_NO_DRIVER())
        } else {
            None
        };
        self.full_speed.set_tooltip_text(tip);
    }

    /// Our kernel module's fans, or why there are none. Returns their speeds.
    fn update_fans(&self, m: &UiModel) -> Option<[u32; 2]> {
        // No dedicated GPU: neither its fan nor its temperature.
        self.gpu_fan.card.set_visible(m.device.has_dgpu);
        self.gpu_temp.card.set_visible(m.device.has_dgpu);
        let fans_ok = m.caps.fan_sensors || m.fans.is_some();
        let fans = m.fans.filter(|_| fans_ok);
        match fans {
            Some([a, b]) => {
                self.cpu_fan
                    .set(Some(strings::thousands(a.into())), s::RPM(), false);
                self.gpu_fan
                    .set(Some(strings::thousands(b.into())), s::RPM(), false);
            }
            None => {
                // On a model the app was not tested on the module is not used: say so.
                let not_tested = m
                    .unavailable(Feature::FanSensors, None)
                    .filter(|_| m.fans_not_tested());
                let note = not_tested.as_deref().unwrap_or(s::NO_DRIVER());
                self.cpu_fan.set(None, note, false);
                self.gpu_fan.set(None, note, false);
            }
        }
        fans
    }

    /// The fans of `lenovo-wmi-other` in the first two cards.
    fn update_firmware_fans(&self, m: &UiModel) {
        self.gpu_temp.card.set_visible(m.device.has_dgpu);
        let cards = firmware_cards(m);
        self.gpu_fan.card.set_visible(cards.len() > 1);
        for (metric, card) in [&self.cpu_fan, &self.gpu_fan].into_iter().zip(&cards) {
            metric.caption.set_text(&card.caption);
            metric.set(card.value.clone(), &card.note, false);
            metric.card.set_tooltip_text(Some(&card.tip));
        }
    }
}

/// The fan-curve card: editor, presets, status, Reset and Apply.
struct CurveCard {
    root: gtk::Box,
    editor: CurveEditor,
    presets: Segmented,
    status: gtk::Label,
    reset: gtk::Button,
    apply: gtk::Button,
    profile: &'static HardwareProfile,
    limits: Cell<FanCurveLimits>,
    /// What the user changed (editor, preset); without it the editor follows the model.
    draft: CurveDraft,
}

impl CurveCard {
    fn new(
        ctrl: &Controller,
        profile: &'static HardwareProfile,
        limits: FanCurveLimits,
    ) -> Rc<Self> {
        let c = card(tokens::SPACE_4);
        c.add_css_class("perf-curve");

        let head = FlexWrap::new(tokens::SPACE_3)
            .justify(Justify::SpaceBetween)
            .align(CrossAlign::Center);
        let text = vbox(2);
        let title = wrapping(strings::FAN_CURVE(), Type::Heading);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        text.append(&title);
        text.append(&wrapping(s::CURVE_SUB(), Type::Caption));
        head.push_flex(&text, Some(320), 1.0);
        c.append(&head);

        // The axis legends are the chart's tooltips and accessible description.
        let editor = CurveEditor::new(profile.fan_curve, limits, Preset::DEFAULT.levels(&limits));
        c.append(&editor);

        let foot = FlexWrap::new(tokens::SPACE_2).align(CrossAlign::Center);
        let preset_label = label(s::PRESET(), Type::Caption);
        foot.push(&preset_label);
        let presets = Segmented::new(
            Preset::ALL
                .iter()
                .map(|p| SegOption::text(p.name()))
                .collect(),
            80,
        );
        presets
            .widget()
            .update_relation(&[gtk::accessible::Relation::LabelledBy(&[
                preset_label.upcast_ref()
            ])]);
        foot.push_flex(presets.widget(), Some(340), 0.0);
        let status = wrapping("", Type::Caption);
        foot.push_flex(&status, Some(160), 1.0);
        let reset = button(s::RESET(), &[]);
        reset.set_tooltip_text(Some(s::RESET_CURVE_TIP()));
        foot.push(&reset);
        let apply = button(s::APPLY_CURVE(), &["btn-p"]);
        apply.set_tooltip_text(Some(s::APPLY_CURVE_TIP()));
        foot.push(&apply);
        c.append(&foot);

        let card = Rc::new(Self {
            root: c,
            editor,
            presets,
            status,
            reset,
            apply,
            profile,
            limits: Cell::new(limits),
            draft: ctrl.curve_draft(),
        });

        // Every user change: a new draft, or none after Reset; refresh the controls.
        let edit = {
            let weak = Rc::downgrade(&card);
            let ctrl = ctrl.clone();
            move |draft: Option<Levels>| {
                if let Some(card) = weak.upgrade() {
                    card.draft.set(draft);
                    ctrl.with_model(|m| card.update(m));
                }
            }
        };
        let on_edit = edit.clone();
        card.editor
            .connect_edited(move |levels| on_edit(Some(levels)));
        let on_preset = edit.clone();
        let weak = Rc::downgrade(&card);
        card.presets.connect_changed(move |i| {
            if let Some(card) = weak.upgrade() {
                on_preset(Some(Preset::ALL[i].levels(&card.limits.get())));
            }
        });
        card.reset.connect_clicked(move |_| edit(None));
        let weak = Rc::downgrade(&card);
        let c = ctrl.clone();
        card.apply.connect_clicked(move |_| {
            if let Some(card) = weak.upgrade() {
                c.send(view::curve_command(card.editor.levels()));
            }
        });
        card
    }

    /// The curve shown until the user edits: the applied one, else the default preset.
    fn baseline(&self, m: &UiModel) -> Levels {
        m.fan_curve()
            .map(|c| c.levels)
            .filter(|l| view::curve_valid(l, &self.limits.get()))
            .unwrap_or_else(|| Preset::DEFAULT.levels(&self.limits.get()))
    }

    fn update(&self, m: &UiModel) {
        let (limits, live) =
            view::curve_limits(m, Some(self.profile)).expect("the card exists only with a profile");
        self.limits.set(limits);
        self.editor.set_limits(limits);
        let baseline = self.baseline(m);
        let draft = view::curve_draft(self.draft.get(), &baseline, &limits);
        self.draft.set(draft);
        let draft = draft.unwrap_or(baseline);
        self.editor.set_levels(draft);

        let controls = view::curve_controls(m, live, &limits, &draft);
        self.editor.set_editable(controls.editable);
        self.presets.set_selected(Preset::matching(&draft, &limits));
        for i in 0..Preset::ALL.len() {
            self.presets
                .set_option_sensitive(i, controls.editable, controls.reason.as_deref());
        }
        self.status.set_text(&controls.status);
        self.apply.set_sensitive(controls.can_apply);
        self.reset
            .set_sensitive(controls.editable && draft != baseline);
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::fake::FakeLaptop;

    use super::*;
    use crate::data::{demo, firmware_fans::FirmwareFan};

    /// The cards where the owner of the machine type tested the fans of the firmware.
    #[test]
    fn firmware_cards_show_the_fans_of_the_firmware() {
        // The demo and the tested laptop: our kernel module's fans, as before.
        assert!(!demo::model(false).firmware_fans_offered());
        let tested = UiModel::of_sysfs(FakeLaptop::new("82rg").sysfs());
        assert!(!tested.firmware_fans_offered());

        let mut m = UiModel::of_sysfs(FakeLaptop::new("mainline-tested").sysfs());
        assert!(m.firmware_fans_offered());
        let every = "Updates every 5 seconds: each reading asks the firmware";
        let card = |number: u32, value: Option<&str>, note: &str, tip: &str| FanCard {
            caption: format!("Fan {number}"),
            value: value.map(str::to_owned),
            note: note.to_owned(),
            tip: tip.to_owned(),
        };
        // Before the first reading.
        assert_eq!(
            firmware_cards(&m),
            [card(1, None, "", every), card(2, None, "", every)]
        );
        let fan = |number, rpm| FirmwareFan {
            number,
            rpm,
            max: Some(5000),
        };
        m.firmware_fans = Some(vec![fan(1, Some(2200)), fan(2, None)]);
        assert_eq!(
            firmware_cards(&m),
            [
                card(1, Some("2 200"), "RPM", every),
                card(2, None, "can’t be read", every)
            ]
        );
        // One fan: one card.
        m.firmware_fans = Some(vec![fan(1, Some(2200))]);
        assert_eq!(firmware_cards(&m).len(), 1);
        // The kernel reports none.
        m.firmware_fans = Some(Vec::new());
        let missing = "no kernel interface on this laptop";
        let tip = strings::FIRMWARE_FANS_MISSING_TIP();
        assert_eq!(
            firmware_cards(&m),
            [card(1, None, missing, tip), card(2, None, missing, tip)]
        );
    }
}
