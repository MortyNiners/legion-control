//! The GPU overclock card: off, only in games or always, the two clock offsets, and whether they are
//! applied now or why not. It reuses the three-way choice of the Macros page and the sliders of the
//! Performance page (preset tick, warning banner, footer status).
//!
//! The choice belongs to [`Service`] ([`crate::games::overclock`]): Always is the service's own switch,
//! Only in games is the app's. The offsets are the service's, within the ranges it reports
//! (`caps.gpu_overclock`), and can be moved at any time: it stores them also while the switch is off or
//! the adapter is missing, and applies them through NVML on the full-power adapter outside Quiet. Every
//! move is one `Command::SetGpuOverclock`, sent when the slider is let go. The card never wakes the GPU.

use std::{cell::RefCell, rc::Rc};

use gtk::{pango::EllipsizeMode, prelude::*};
use legion_control_core::{DgpuPower, Feature, GpuOcLimits, GpuOverclock, ThermalMode};

use super::{panel_title, slider::OffsetSlider, strings};
use crate::{
    data::{Adapter, Command, Controller, ServiceStatus, UiModel},
    games::{Service, overclock::Choice},
    strings as app_strings,
    style::tokens,
    widgets::{
        common::{Type, button, dot, hbox, label, may_be_cut, pointer, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
        grid::AutoGrid,
        icon::Icon,
        segmented::{SegOption, Segmented},
    },
};

/// MHz per step of the sliders.
const CORE_STEP: u32 = 5;
const MEMORY_STEP: u32 = 10;
/// The sliders stand side by side when each gets this much.
const SLIDER_MIN_WIDTH: i32 = 280;

/// What the card shows once the service offers overclocking.
#[derive(Clone, Debug, PartialEq)]
struct View {
    limits: GpuOcLimits,
    /// The user's settings (in flight first).
    oc: GpuOverclock,
    choice: Choice,
    status: Status,
}

impl View {
    /// `Err`: the one line to show instead.
    fn new(m: &UiModel, choice: Option<Choice>, game: bool) -> Result<Self, String> {
        match m.service {
            ServiceStatus::Running { .. } => {}
            ServiceStatus::Connecting => return Err(app_strings::SERVICE_CONNECTING().into()),
            ServiceStatus::Starting => return Err(app_strings::SERVICE_STARTING().into()),
            ServiceStatus::NotRunning { .. } => return Err(strings::OC_NO_SERVICE().into()),
        }
        match (m.caps.gpu_overclock, m.gpu_overclock(), choice) {
            (Some(limits), Some(oc), Some(choice)) => Ok(Self {
                limits,
                oc,
                choice,
                status: status(m, oc, choice, game),
            }),
            _ => Err(m.unavailable(Feature::GpuOverclock, None).map_or_else(
                || strings::OC_NOT_OFFERED().into(),
                |r| app_strings::unavailable(&r),
            )),
        }
    }
}

/// Whether the offsets are applied, or why not (most specific first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Applied,
    Off,
    NoGame,
    NotThisGame,
    Applying,
    Zero,
    OnBattery,
    WeakCharger,
    AdapterUnknown,
    Quiet,
    GpuOff,
    GpuAsleep,
    Waiting,
}

fn status(m: &UiModel, oc: GpuOverclock, choice: Choice, game: bool) -> Status {
    if !oc.enabled {
        return match (choice, game) {
            (Choice::InGames, false) => Status::NoGame,
            (Choice::InGames, true) => Status::NotThisGame,
            _ => Status::Off,
        };
    }
    if m.pending
        .iter()
        .any(|c| matches!(c, Command::SetGpuOverclock(_)))
    {
        return Status::Applying;
    }
    if m.settings.gpu_overclock_applied == Some(true) {
        return Status::Applied;
    }
    if (oc.core_mhz, oc.memory_mhz) == (0, 0) {
        return Status::Zero;
    }
    match m.adapter() {
        Some(Adapter::Full) => {}
        Some(Adapter::Battery) => return Status::OnBattery,
        Some(Adapter::Limited) => return Status::WeakCharger,
        Some(Adapter::Plugged) | None => return Status::AdapterUnknown,
    }
    let quiet = Some(ThermalMode::Quiet);
    if m.thermal_mode() == quiet || m.settings.effective_thermal_mode == quiet {
        return Status::Quiet;
    }
    match m.gpu.power {
        DgpuPower::Off => Status::GpuOff,
        DgpuPower::Suspended => Status::GpuAsleep,
        _ => Status::Waiting,
    }
}

impl Status {
    fn reason(self, oc: GpuOverclock) -> String {
        match self {
            Self::Applied => return strings::applied_offsets(oc.core_mhz, oc.memory_mhz),
            Self::Off => strings::OC_WHY_OFF(),
            Self::NoGame => strings::OC_WHY_NO_GAME(),
            Self::NotThisGame => strings::OC_WHY_NOT_THIS_GAME(),
            Self::Applying => strings::OC_WHY_APPLYING(),
            Self::Zero => strings::OC_WHY_ZERO(),
            Self::OnBattery => strings::OC_WHY_BATTERY(),
            Self::WeakCharger => strings::OC_WHY_WEAK(),
            Self::AdapterUnknown => strings::OC_WHY_ADAPTER(),
            Self::Quiet => strings::OC_WHY_QUIET(),
            Self::GpuOff => strings::OC_WHY_GPU_OFF(),
            Self::GpuAsleep => strings::OC_WHY_GPU_ASLEEP(),
            Self::Waiting => strings::OC_WHY_WAITING(),
        }
        .to_owned()
    }
}

fn presets(oc: GpuOverclock, limits: GpuOcLimits) -> GpuOverclock {
    GpuOverclock {
        core_mhz: limits.core_preset_mhz,
        memory_mhz: limits.memory_preset_mhz,
        ..oc
    }
}

// ---------------------------------------------------------------------------------------------

/// One offset: name and caption, the value at the end; the slider with the preset tick; min, preset
/// and max underneath.
struct Offset {
    root: gtk::Box,
    value: gtk::Label,
    slider: OffsetSlider,
    preset: gtk::Label,
    max: gtk::Label,
}

impl Offset {
    fn new(name: &str, caption: &str, step: u32) -> Self {
        let root = vbox(tokens::SPACE_2);
        let top = hbox(tokens::SPACE_3);
        let text = vbox(0);
        text.set_hexpand(true);
        let title = wrapping(name, Type::Label);
        text.append(&title);
        text.append(&wrapping(caption, Type::Caption));
        top.append(&text);
        // The value follows the slider (typed values are not offered).
        let value = label("", Type::Label);
        value.add_css_class("numeric");
        value.set_valign(gtk::Align::Start);
        top.append(&value);
        root.append(&top);

        let slider = OffsetSlider::new(step);
        pointer(&slider);
        slider.update_relation(&[gtk::accessible::Relation::LabelledBy(&[title.upcast_ref()])]);
        let v = value.clone();
        let s = slider.downgrade();
        slider.connect_changed(move |mhz| {
            let text = strings::offset(mhz.round() as u32);
            v.set_text(&text);
            if let Some(s) = s.upgrade() {
                s.set_value_text(&text);
            }
        });
        root.append(&slider);

        // `justify-content: space-between` with three captions: equal gaps between them.
        let caps = hbox(0);
        let min = label(&strings::offset(0), Type::Caption);
        let (preset, max) = (label("", Type::Caption), label("", Type::Caption));
        may_be_cut(&preset, EllipsizeMode::End);
        for (i, l) in [&min, &preset, &max].into_iter().enumerate() {
            l.add_css_class("numeric");
            if i > 0 {
                let gap = hbox(0);
                gap.set_hexpand(true);
                caps.append(&gap);
            }
            caps.append(l);
        }
        root.append(&caps);
        Self {
            root,
            value,
            slider,
            preset,
            max,
        }
    }

    fn set(&self, max: u32, preset: u32, value: u32) {
        self.slider.set(
            0.0,
            max.into(),
            value.into(),
            &strings::offset(value),
            Some(preset.into()),
        );
        // While the user drags, the value follows the slider instead.
        self.value
            .set_text(&strings::offset(self.slider.value().round() as u32));
        self.preset.set_text(&strings::preset(preset));
        self.max.set_text(&strings::offset(max));
    }
}

pub struct OverclockCard {
    pub root: gtk::Box,
    /// Why there are no controls.
    message: gtk::Label,
    body: gtk::Box,
    choice: Segmented,
    choice_sub: gtk::Label,
    core: Offset,
    memory: Offset,
    status_dot: gtk::Box,
    status_title: gtk::Label,
    status_reason: gtk::Label,
    reset: gtk::Button,
    /// What is on screen (`None` before the first update).
    shown: RefCell<Option<Result<View, String>>>,
}

impl OverclockCard {
    pub fn new(ctrl: &Controller, service: &Rc<Service>) -> Rc<Self> {
        let root = vbox(tokens::SPACE_4);
        root.add_css_class("panel");
        let head = hbox(tokens::SPACE_3);
        let text = vbox(2);
        text.set_hexpand(true);
        text.append(&panel_title(strings::OC_TITLE()));
        text.append(&wrapping(strings::OC_SUB(), Type::Caption));
        head.append(&text);
        root.append(&head);
        let message = wrapping("", Type::Caption);
        root.append(&message);

        let body = vbox(tokens::SPACE_4);
        root.append(&body);
        let when = vbox(tokens::SPACE_2);
        let options = Choice::ALL.map(|c| {
            SegOption::text(match c {
                Choice::Off => strings::OC_OFF(),
                Choice::InGames => strings::OC_IN_GAMES(),
                Choice::Always => strings::OC_ALWAYS(),
            })
        });
        let choice = Segmented::new(options.into(), 96);
        let seg = choice.widget();
        seg.set_accessible_role(gtk::AccessibleRole::Group);
        seg.update_property(&[gtk::accessible::Property::Label(strings::OC_CHOICE())]);
        when.append(seg);
        let choice_sub = wrapping("", Type::Caption);
        when.append(&choice_sub);
        body.append(&when);

        let risk = hbox(tokens::SPACE_3);
        risk.add_css_class("banner");
        risk.add_css_class("warn");
        risk.set_accessible_role(gtk::AccessibleRole::Note);
        let icon = Icon::new("warning", 16);
        icon.set_valign(gtk::Align::Start);
        risk.append(&icon);
        let text = wrapping(strings::OC_RISK(), Type::Caption);
        text.remove_css_class("muted");
        text.set_hexpand(true);
        risk.append(&text);
        body.append(&risk);

        let sliders = AutoGrid::new(SLIDER_MIN_WIDTH, tokens::SPACE_6);
        let core = Offset::new(strings::OC_CORE(), strings::OC_CORE_SUB(), CORE_STEP);
        let memory = Offset::new(strings::OC_MEMORY(), strings::OC_MEMORY_SUB(), MEMORY_STEP);
        sliders.push(&core.root);
        sliders.push(&memory.root);
        body.append(&sliders);

        // Status line on the left, "Reset to presets" at the end.
        let footer = FlexWrap::new(tokens::SPACE_2).align(CrossAlign::Center);
        let status = hbox(tokens::SPACE_2);
        status.set_accessible_role(gtk::AccessibleRole::Status);
        status.set_tooltip_text(Some(strings::OC_STATUS_TIP()));
        let status_dot = dot();
        status_dot.add_css_class("mg-oc-dot");
        status_dot.set_valign(gtk::Align::Start);
        status_dot.set_margin_top(5);
        status.append(&status_dot);
        let text = vbox(0);
        text.set_hexpand(true);
        let status_title = label("", Type::Label);
        text.append(&status_title);
        let status_reason = wrapping("", Type::Caption);
        text.append(&status_reason);
        status.append(&text);
        footer.push_flex(&status, Some(160), 1.0);
        let reset = button(strings::OC_RESET(), &[]);
        footer.push(&reset);
        body.append(&footer);

        let card = Rc::new(Self {
            root,
            message,
            body,
            choice,
            choice_sub,
            core,
            memory,
            status_dot,
            status_title,
            status_reason,
            reset,
            shown: RefCell::default(),
        });
        card.connect(ctrl, service);
        card
    }

    /// The user's actions: the choice, a slider let go, "Reset to presets".
    fn connect(self: &Rc<Self>, ctrl: &Controller, service: &Rc<Service>) {
        let weak = Rc::downgrade(service);
        self.choice.connect_changed(move |i| {
            if let Some(s) = weak.upgrade() {
                s.set_overclock(Choice::ALL[i]);
            }
        });
        let send = |change: fn(&View, f64) -> GpuOverclock| {
            let (weak, ctrl) = (Rc::downgrade(self), ctrl.clone());
            move |v: f64| {
                let next = weak.upgrade().and_then(|card| {
                    let shown = card.shown.borrow();
                    let view = shown.as_ref()?.as_ref().ok()?;
                    let next = change(view, v);
                    (next != view.oc).then_some(next)
                });
                if let Some(next) = next {
                    ctrl.send(Command::SetGpuOverclock(next));
                }
            }
        };
        self.core
            .slider
            .connect_committed(send(|view, v| GpuOverclock {
                core_mhz: v.round() as u32,
                ..view.oc
            }));
        self.memory
            .slider
            .connect_committed(send(|view, v| GpuOverclock {
                memory_mhz: v.round() as u32,
                ..view.oc
            }));
        let reset = send(|view, _| presets(view.oc, view.limits));
        self.reset.connect_clicked(move |_| reset(0.0));
    }

    pub fn update(&self, m: &UiModel, service: &Service) {
        let view = View::new(m, service.overclock(m), service.game_runs());
        if self.shown.borrow().as_ref() == Some(&view) {
            return;
        }
        self.shown.replace(Some(view.clone()));
        self.body.set_visible(view.is_ok());
        self.message.set_visible(view.is_err());
        let v = match view {
            Ok(v) => v,
            Err(message) => return self.message.set_text(&message),
        };
        self.choice
            .set_selected(Choice::ALL.iter().position(|c| *c == v.choice));
        self.choice_sub.set_text(match v.choice {
            Choice::Off => strings::OC_OFF_SUB(),
            Choice::InGames => strings::OC_IN_GAMES_SUB(),
            Choice::Always => strings::OC_ALWAYS_SUB(),
        });
        let l = v.limits;
        self.core
            .set(l.core_max_mhz, l.core_preset_mhz, v.oc.core_mhz);
        self.memory
            .set(l.memory_max_mhz, l.memory_preset_mhz, v.oc.memory_mhz);
        self.reset.set_sensitive(presets(v.oc, l) != v.oc);
        let applied = v.status == Status::Applied;
        if applied {
            self.status_dot.add_css_class("applied");
        } else {
            self.status_dot.remove_css_class("applied");
        }
        self.status_title.set_text(if applied {
            strings::OC_APPLIED()
        } else {
            strings::OC_NOT_APPLIED()
        });
        self.status_reason.set_text(&v.status.reason(v.oc));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::demo;

    const LIMITS: GpuOcLimits = GpuOcLimits {
        core_max_mhz: 150,
        core_preset_mhz: 100,
        memory_max_mhz: 300,
        memory_preset_mhz: 200,
    };

    fn oc(enabled: bool, core_mhz: u32, memory_mhz: u32) -> GpuOverclock {
        GpuOverclock {
            enabled,
            core_mhz,
            memory_mhz,
        }
    }

    #[test]
    fn the_status_names_the_most_specific_reason() {
        let mut m = demo::model(false);
        let on = oc(true, 100, 200);
        let of = |m: &UiModel| status(m, on, Choice::Always, false);
        assert_eq!(of(&m), Status::Applied);
        m.settings.gpu_overclock_applied = Some(false);
        assert_eq!(of(&m), Status::Waiting);
        m.gpu.power = DgpuPower::Suspended;
        assert_eq!(of(&m), Status::GpuAsleep);
        m.gpu.power = DgpuPower::Off;
        assert_eq!(of(&m), Status::GpuOff);
        m.settings.effective_thermal_mode = Some(ThermalMode::Quiet);
        assert_eq!(of(&m), Status::Quiet);
        m.settings.effective_thermal_mode = None;
        m.settings.thermal_mode = Some(ThermalMode::Quiet);
        assert_eq!(of(&m), Status::Quiet);
        m.settings.ac_full_power = None;
        assert_eq!(of(&m), Status::AdapterUnknown);
        m.settings.ac_full_power = Some(false);
        assert_eq!(of(&m), Status::WeakCharger);
        m.power.ac_online = Some(false);
        assert_eq!(of(&m), Status::OnBattery);
        assert_eq!(
            status(&m, oc(true, 0, 0), Choice::Always, false),
            Status::Zero
        );
        m.pending.push(Command::SetGpuOverclock(on));
        assert_eq!(of(&m), Status::Applying);

        // Off needs no other reason.
        let off = |choice, game| status(&m, oc(false, 100, 200), choice, game);
        assert_eq!(off(Choice::Off, true), Status::Off);
        assert_eq!(off(Choice::InGames, false), Status::NoGame);
        assert_eq!(off(Choice::InGames, true), Status::NotThisGame);
    }

    #[test]
    fn the_controls_need_only_a_service_that_offers_them() {
        let mut m = demo::model(false);
        let view = |m: &UiModel| View::new(m, Some(Choice::InGames), true);
        let v = view(&m).unwrap();
        assert_eq!((v.limits, v.oc), (LIMITS, oc(true, 100, 200)));
        assert_eq!(v.status, Status::Applied);
        // On battery too.
        m.power.ac_online = Some(false);
        m.settings.gpu_overclock_applied = Some(false);
        assert_eq!(view(&m).unwrap().status, Status::OnBattery);

        demo::run_gpu_mode(&mut m, legion_control_core::GpuMode::IgpuOnly);
        assert_eq!(
            view(&m).unwrap_err(),
            "Unavailable · kernel driver not loaded"
        );
        m.caps.unavailable.clear();
        assert_eq!(view(&m).unwrap_err(), strings::OC_NOT_OFFERED());
        m.service = ServiceStatus::NotRunning { reason: "x".into() };
        assert_eq!(view(&m).unwrap_err(), strings::OC_NO_SERVICE());
    }

    #[test]
    fn the_presets_keep_the_switch() {
        assert_eq!(presets(oc(true, 3, 4), LIMITS), oc(true, 100, 200));
        assert_eq!(presets(oc(false, 3, 4), LIMITS), oc(false, 100, 200));
    }

    #[test]
    fn texts_with_values() {
        assert_eq!(strings::offset(0), "0 MHz");
        assert_eq!(strings::offset(1500), "+1 500 MHz");
        assert_eq!(strings::preset(200), "Preset +200 MHz");
        assert_eq!(
            Status::Applied.reason(oc(true, 28, 223)),
            "+28 MHz core · +223 MHz memory"
        );
    }
}
