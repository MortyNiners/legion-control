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
//! Under the panel's title, one line says what decides about the fans right now
//! ([`UiModel::fan_control`], as the Dashboard's "Controlled by"): the firmware's curve, the user's
//! curve in Custom mode, the full-speed switch or the temperature watchdog. It reads nothing of its
//! own and is hidden where our kernel module's fans are not read.
//!
//! The speeds are our kernel module's. On a machine type whose owner tested the fan speeds of
//! `lenovo-wmi-other`, or whose fan readings another project or person confirmed
//! (`UiModel::firmware_fans_offered`), the first two cards show those instead, as "Fan 1" and
//! "Fan 2" ([`firmware_cards`]): the kernel does not say which fan cools what. So it does with
//! the fans of the LenovoLegionLinux module and of the read-only sensors module.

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
    data::{Command, Controller, CurveDraft, UiModel, details::FansDetail},
    pages::system,
    strings,
    style::tokens,
    widgets::{
        common::{Badge, BadgeTone, Type, button, card, hbox, label, vbox, wrapping},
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
    let every = m.other_fans_note();
    let fan_card = |number: u32, value: Option<String>, note: &str, tip: &str| FanCard {
        caption: strings::fan(number),
        value,
        note: note.to_owned(),
        tip: tip.to_owned(),
    };
    let numbers = m.other_fans_numbers().into_iter();
    match m.firmware_fans.as_deref() {
        // Before the first reading.
        None => numbers.map(|n| fan_card(n, None, "", &every)).collect(),
        Some([]) => {
            let reason = strings::unavailable_reason(read::CODE_NO_KERNEL_INTERFACE, "");
            let tip = m.other_fans_missing_tip();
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

/// The processor's temperature that its card shows, and the card's tooltip: which sensor it is.
fn cpu_temp(m: &UiModel, ec: &EcReadings) -> (Option<f64>, Option<String>) {
    if ec.cpu_temp_c.is_some() {
        (ec.cpu_temp_c, Some(s::EC_TIP().to_owned()))
    } else if m.cpu.temp_c.is_some() {
        (m.cpu.temp_c, Some(s::CPU_TEMP_SOC_TIP().to_owned()))
    } else {
        (m.ec_cpu_temp, m.ec_cpu_temp_tip())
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
    /// What decides about the fans right now ([`control_line`]).
    control: gtk::Label,
    /// "Experimental", while the fan speeds are the experimental ones of `lenovo-wmi-other` or
    /// those of the read-only sensors module.
    experimental: Badge,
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
        let head = vbox(2);
        let title = wrapping(strings::FANS(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        let title_row = hbox(tokens::SPACE_2);
        title_row.append(&title);
        let experimental = Badge::new(system::ST_EXPERIMENTAL(), BadgeTone::Neutral);
        experimental.root.set_visible(false);
        title_row.append(&experimental.root);
        head.append(&title_row);
        let control = wrapping("", Type::Caption);
        control.set_visible(false);
        head.append(&control);
        root.append(&head);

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
            control,
            experimental,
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
        let control = control_line(m, ec);
        self.control.set_visible(control.is_some());
        self.control.set_text(control.unwrap_or_default());
        self.experimental
            .root
            .set_visible(m.other_fans_experimental());

        let fans = if m.firmware_fans_offered() {
            self.update_firmware_fans(m);
            None
        } else {
            self.update_fans(m)
        };

        // The EC sensor is the one the fan thresholds refer to; the processor's own sensor
        // (k10temp, coretemp) when it is missing. The EC's through the read-only sensors module,
        // which nobody tested on that model, only where the processor's own is missing too.
        let mode = m.thermal_mode();
        let (cpu_c, cpu_tip) = cpu_temp(m, ec);
        self.cpu_temp.set(
            cpu_c.map(strings::celsius),
            "",
            near_limit(cpu_c, temp_limit(self.profile, "cpu-temp-limit", mode)),
        );
        self.cpu_temp.card.set_tooltip_text(cpu_tip.as_deref());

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
        // Where it comes from, where that is another program's driver.
        self.gpu_temp
            .card
            .set_tooltip_text(m.gpu_temp_tip().as_deref());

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

/// The line under the panel's title: what decides about the fans right now. `None` where our kernel
/// module's fans are not read (also on a model with the fans of `lenovo-wmi-other`), and in Custom
/// mode while nobody can say whether the firmware runs it.
fn control_line(m: &UiModel, ec: &EcReadings) -> Option<&'static str> {
    let fans = FansDetail {
        full_speed: ec.full_speed,
        ..FansDetail::default()
    };
    m.fan_control(&fans).map(s::fan_control)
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

    use legion_control_core::{ThermalWarning, WatchdogAction};

    use super::*;
    use crate::data::{demo, details::FanControl, firmware_fans::FirmwareFan};

    /// The line under the title: why the fans turn as they do, where our kernel module's fans are
    /// read (the 82RG), and nowhere else.
    #[test]
    fn the_control_line_says_what_runs_the_fans() {
        let ec = |full_speed| EcReadings {
            cpu_temp_c: None,
            full_speed,
        };
        let mut m = demo::model(false);
        assert_eq!(
            control_line(&m, &ec(Some(false))),
            Some(s::fan_control(FanControl::Automatic))
        );
        assert_eq!(
            control_line(&m, &ec(None)),
            Some("Firmware curve in control")
        );
        demo::apply(&mut m, Command::SetThermalMode(ThermalMode::Custom));
        assert_eq!(
            control_line(&m, &ec(Some(false))),
            Some("Your fan curve in control (Custom mode)")
        );
        // Custom chosen, but whether the firmware runs it is not known: nothing is said.
        m.settings.custom_active = None;
        assert_eq!(control_line(&m, &ec(Some(false))), None);
        m.settings.custom_active = Some(true);
        demo::apply(&mut m, Command::SetFanFullSpeed(true));
        assert_eq!(
            control_line(&m, &ec(Some(true))),
            Some("Full speed · the switch below is on")
        );
        // The firmware's own switch counts too, while the service does not say.
        m.settings.fan_full_speed = None;
        assert_eq!(
            control_line(&m, &ec(Some(true))),
            Some("Full speed · the switch below is on")
        );
        m.settings.thermal_warning = Some(ThermalWarning {
            sensor: "cpu".into(),
            celsius: 96.0,
            since_unix_s: 0,
            action: WatchdogAction::FullSpeed,
        });
        assert_eq!(
            control_line(&m, &ec(Some(true))),
            Some("Full speed · temperature watchdog")
        );

        // The tested laptop without the service: our module's fans, the firmware's curve.
        let mut tested = UiModel::of_sysfs(FakeLaptop::new("82rg").sysfs());
        tested.fans = Some([1900, 2100]);
        assert_eq!(
            control_line(&tested, &ec(Some(false))),
            Some("Firmware curve in control")
        );
        // Without our module's fans (another model, the module not loaded): no line.
        for laptop in ["mainline-tested", "83f5-linux-7.2", "no-dgpu"] {
            let m = UiModel::of_sysfs(FakeLaptop::new(laptop).sysfs());
            assert_eq!(m.fans, None, "{laptop}");
            assert_eq!(control_line(&m, &ec(None)), None, "{laptop}");
        }
    }

    /// Where another project confirmed the fan readings (the 83NN), the first two cards show them,
    /// and our kernel module's fan functions stay off as on any untested model.
    #[test]
    fn firmware_cards_where_others_confirmed_the_readings() {
        let mut m = UiModel::of_sysfs(FakeLaptop::new("83nn-linux-7.2").sysfs());
        assert!(m.firmware_fans_offered());
        assert!(m.fans_not_tested());
        assert!(m.caps.fan_curve.is_none() && !m.caps.fan_full_speed);
        let fan = |number, rpm| FirmwareFan {
            number,
            rpm: Some(rpm),
            max: Some(5300),
        };
        m.firmware_fans = Some(vec![fan(1, 2300), fan(2, 2500)]);
        let cards = firmware_cards(&m);
        let shown: Vec<(&str, Option<&str>)> = cards
            .iter()
            .map(|c| (c.caption.as_str(), c.value.as_deref()))
            .collect();
        assert_eq!(shown, [("Fan 1", Some("2 300")), ("Fan 2", Some("2 500"))]);
    }

    /// The experimental fans 1 and 4 (the second reads the first one's speed): a card for each of
    /// them, as the kernel numbers them, before the first reading.
    #[test]
    fn firmware_cards_keep_the_numbers_of_the_experimental_fans() {
        use crate::data::firmware_fans::testing;
        let m = testing::turned_on(&testing::laptop(), testing::first_and_fourth());
        assert!(m.firmware_fans_offered() && m.other_fans_experimental());
        let captions: Vec<String> = firmware_cards(&m).into_iter().map(|c| c.caption).collect();
        assert_eq!(captions, ["Fan 1", "Fan 4"]);
    }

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

    /// The sensors module: the first two cards show its fans, as experimental; the processor's
    /// card keeps the processor's own sensor, and shows the EC's only where that is missing.
    #[test]
    fn cards_with_the_sensors_module() {
        use crate::data::sensors_module::testing::{G1, laptop};
        let mut m = UiModel::of_sysfs(laptop(&G1).sysfs());
        assert!(m.firmware_fans_offered() && m.other_fans_experimental());
        let captions = |m: &UiModel| -> Vec<String> {
            firmware_cards(m).into_iter().map(|c| c.caption).collect()
        };
        assert_eq!(captions(&m), ["Fan 1", "Fan 2"], "before the first reading");
        let tip = firmware_cards(&m).remove(0).tip;
        assert!(tip.starts_with(strings::FAN_SPEEDS_EXPERIMENTAL_NOTE()));
        m.firmware_fans = Some(Vec::new());
        assert_eq!(
            firmware_cards(&m)[0].tip,
            strings::SENSORS_FANS_MISSING_TIP()
        );

        let ec = |cpu_temp_c| EcReadings {
            cpu_temp_c,
            full_speed: None,
        };
        m.cpu.temp_c = Some(58.0);
        m.ec_cpu_temp = Some(52.0);
        let own = Some(s::CPU_TEMP_SOC_TIP().to_owned());
        assert_eq!(cpu_temp(&m, &ec(None)), (Some(58.0), own));
        m.cpu.temp_c = None;
        assert_eq!(
            cpu_temp(&m, &ec(None)),
            (Some(52.0), Some(m.other_fans_note()))
        );
        m.ec_cpu_temp = None;
        assert_eq!(cpu_temp(&m, &ec(None)), (None, None));
        // Our full kernel module's sensor first, as before.
        m.cpu.temp_c = Some(58.0);
        let of_ec = Some(s::EC_TIP().to_owned());
        assert_eq!(cpu_temp(&m, &ec(Some(50.0))), (Some(50.0), of_ec));
    }

    /// Sensors through LenovoLegionLinux: the first two cards show its fans, with where they come
    /// from and how often they are read; our kernel module's fan functions stay off.
    #[test]
    fn firmware_cards_with_the_sensors_through_lenovo_legion_linux() {
        let mut m = UiModel::of_sysfs(FakeLaptop::new("lll-0.1.11-7.3-83n2").sysfs());
        assert!(m.firmware_fans_offered() && m.fans_not_tested());
        assert!(m.caps.fan_curve.is_none() && !m.caps.fan_full_speed);
        let every = "Sensors through LenovoLegionLinux · updates every 5 seconds";
        let fan = |number, rpm| FirmwareFan {
            number,
            rpm: Some(rpm),
            max: None,
        };
        m.firmware_fans = Some(vec![fan(1, 2210), fan(2, 2240)]);
        let cards = firmware_cards(&m);
        let shown: Vec<(&str, Option<&str>, &str)> = cards
            .iter()
            .map(|c| (c.caption.as_str(), c.value.as_deref(), c.tip.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Fan 1", Some("2 210"), every),
                ("Fan 2", Some("2 240"), every)
            ]
        );
        // The module no longer in use: none, and why.
        m.firmware_fans = Some(Vec::new());
        let cards = firmware_cards(&m);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].tip, strings::LLL_FANS_MISSING_TIP());
        // Loaded again after the service's start: why there are none.
        m.lll_reloaded = true;
        assert_eq!(firmware_cards(&m)[0].tip, strings::LLL_RELOADED_TIP());
        m.lll_reloaded = false;
        // The 83S0, whose second fan reads the first one's speed: one card, also before the first
        // reading and where there is none.
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.put(legion_control_core::paths::DMI_PRODUCT_NAME, "83S0\n");
        laptop.put(legion_control_core::paths::DMI_BIOS_VERSION, "SUCN15WW\n");
        let mut s0 = UiModel::of_sysfs(laptop.sysfs());
        assert_eq!(firmware_cards(&s0).len(), 1);
        s0.firmware_fans = Some(Vec::new());
        assert_eq!(firmware_cards(&s0).len(), 1);
        // Without the service's word (its force, an older service): our module's cards, untested.
        m.caps.lll_sensors = false;
        assert!(!m.firmware_fans_offered());
    }
}
