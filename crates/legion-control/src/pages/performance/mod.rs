//! Performance & cooling, with the corrections the 82RG's firmware asked for (its real ranges,
//! one fan curve of 10 levels, no RGB and no Extreme).
//!
//! * Thermal mode: Quiet / Balanced / Performance / Custom through the daemon; Custom needs the
//!   full-power adapter and shows "Preparing Custom mode" while the daemon enters it; selected
//!   vs running mode, with a banner when the firmware holds the selected one back. Under them,
//!   whether GNOME's power mode is in sync, and the mode per power source ([`automation`]).
//! * Custom mode: the seven limits with the firmware's ranges, sent when a slider is released;
//!   Reset to the firmware's Performance values; the risk banner and the first-entry note.
//! * Fans: live speeds and temperatures, the single 10-level fan-curve editor (presets in
//!   levels, Apply through the daemon), the full-speed switch. On a machine type whose owner
//!   tested the fan speeds of `lenovo-wmi-other`, those instead of our kernel module's, read only
//!   while the page can be seen ([`fans`]).
//! * The daemon's temperature watchdog: a banner at the top while it forces the fans to full
//!   speed, or, where Custom goes through lenovo-wmi-other, after it left Custom for Balanced.
//!
//! The model is detected like on the other pages: DMI machine type through
//! `Sysfs::from_env()` (so `LEGION_CONTROL_SYSFS_ROOT` simulates other models), then
//! `profile::profile_for`. Ranges come from the daemon's capabilities; the profile only fills in
//! what the firmware does not report and stands in, read-only, while the daemon does not run
//! (see [`view`]). Page CSS: `resources/style/pages/performance.css` (scoped under `.perf-page`).

mod automation;
mod curve;
mod custom;
mod demo;
mod draw;
mod fans;
mod sensors;
mod stock;
mod strings;
mod thermal;
mod view;

pub use view::warning_title;

use gtk::{gio, glib, prelude::*};
use legion_control_core::profile::{self, HardwareProfile};

use self::{custom::CustomPanel, fans::FansPanel, strings as s, thermal::ThermalPanel};
use super::{Navigate, PageId, on_screen, page_box, scroller, title_block};
use crate::{
    data::{Adapter, Controller, UiModel, firmware_fans::FanView},
    strings::power_source,
    style::tokens,
    widgets::{
        common::{Badge, BadgeTone, Type, hbox, vbox, wrapping},
        flex::{CrossAlign, FlexWrap, Justify},
        icon::Icon,
    },
};

pub fn build(ctrl: &Controller, _navigate: Navigate) -> (gtk::ScrolledWindow, gtk::Box) {
    let page = page_box();
    page.add_css_class("perf-page");
    let demo = ctrl.with_model(|m| m.demo);

    let header = Header::new();
    page.append(&header.root);
    let watchdog = WatchdogBanner::new();
    page.append(&watchdog.root);
    let thermal = ThermalPanel::new(ctrl);
    page.append(&thermal.root);
    ctrl.subscribe(move |m| {
        header.update(m);
        watchdog.update(m);
        thermal.update(m);
    });

    let root = scroller(&page);
    if demo {
        // The demo's other laptop, which the project did not test, has no profile and none of our
        // full kernel module's readings.
        let tested = ctrl.with_model(|m| m.profile().is_some());
        let ec = sensors::fixed(if tested {
            demo::EC
        } else {
            sensors::EcReadings::default()
        });
        add_hardware_sections(&page, ctrl, tested.then_some(demo::PROFILE), ec);
    } else {
        // The fans of the firmware are read only while the page can be seen.
        let c = ctrl.clone();
        on_screen(&root, move |shown| c.show_fans(FanView::Performance, shown));
        // The profile is picked by the DMI machine type; even that read stays off the main loop.
        let ec = sensors::watch(ctrl, &page);
        let weak = page.downgrade();
        let ctrl = ctrl.clone();
        glib::spawn_future_local(async move {
            let profile = gio::spawn_blocking(detect_profile).await.ok().flatten();
            if let Some(page) = weak.upgrade() {
                add_hardware_sections(&page, &ctrl, profile, ec);
            }
        });
    }

    (root, page)
}

/// Blocking: the profile of the running model, found the same way as on the other pages.
fn detect_profile() -> Option<&'static HardwareProfile> {
    profile::current()
}

/// Sections that need the hardware profile (ranges, curve) and the page-local EC readings.
fn add_hardware_sections(
    page: &gtk::Box,
    ctrl: &Controller,
    profile: Option<&'static HardwareProfile>,
    ec: sensors::Shared,
) {
    let custom = CustomPanel::new(ctrl, profile);
    page.append(&custom.root);
    let fans = FansPanel::new(ctrl, profile);
    page.append(&fans.root);
    ctrl.subscribe(move |m| {
        custom.update(m);
        fans.update(m, &ec.borrow());
    });
}

struct Header {
    root: FlexWrap,
    power: Badge,
}

impl Header {
    fn new() -> Self {
        let root = FlexWrap::new(tokens::SPACE_3)
            .justify(Justify::SpaceBetween)
            .align(CrossAlign::End);
        root.push(&title_block(PageId::Performance));
        let power = Badge::with_icon("", "plug");
        root.push(&power.root);
        Self { root, power }
    }

    fn update(&self, m: &UiModel) {
        // That Performance may wait for the charger is known of the tested laptop only.
        let tested = m.profile().is_some();
        let (text, tone) = match m.adapter() {
            Some(Adapter::Limited) if tested => (s::BADGE_LIMITED_ADAPTER(), BadgeTone::Warning),
            Some(Adapter::Battery) if tested => (s::BADGE_ON_BATTERY(), BadgeTone::Warning),
            Some(a @ (Adapter::Limited | Adapter::Battery)) => {
                (power_source(a), BadgeTone::Neutral)
            }
            Some(a) => (power_source(a), BadgeTone::Positive),
            None => ("", BadgeTone::Neutral),
        };
        self.power.root.set_visible(!text.is_empty());
        self.power.set_text(text);
        self.power.set_tone(tone);
    }
}

/// The daemon's temperature watchdog forced the fans to full speed (custom limits or curve and
/// a temperature at 95 °C or more for 5 s), or left Custom for Balanced (Custom through
/// lenovo-wmi-other and the CPU 5 °C above its limit for 5 s).
struct WatchdogBanner {
    root: gtk::Box,
    title: gtk::Label,
    body: gtk::Label,
}

impl WatchdogBanner {
    fn new() -> Self {
        let root = hbox(tokens::SPACE_3);
        root.add_css_class("banner");
        root.add_css_class("neg");
        root.set_accessible_role(gtk::AccessibleRole::Alert);
        let icon = Icon::new("warning", 20);
        icon.set_valign(gtk::Align::Start);
        root.append(&icon);
        let text = vbox(2);
        text.set_hexpand(true);
        let title = wrapping("", Type::Label);
        text.append(&title);
        let body = wrapping(s::WARNING_BODY(), Type::Caption);
        body.remove_css_class("muted");
        body.add_css_class("cap-inherit");
        text.append(&body);
        root.append(&text);
        root.set_visible(false);
        Self { root, title, body }
    }

    fn update(&self, m: &UiModel) {
        let warning = m.settings.thermal_warning.as_ref();
        if let Some(w) = warning {
            self.title.set_text(&view::warning_title(w));
            self.body.set_text(view::warning_body(w));
        }
        self.root.set_visible(warning.is_some());
    }
}

/// "Unavailable · …" caption line with a 14 px circle-x (as on the Dashboard).
fn reason_line(text: &str) -> (gtk::Box, gtk::Label) {
    let line = hbox(6);
    let icon = Icon::new("circle-x", 14);
    icon.add_css_class("reason-icon");
    icon.set_valign(gtk::Align::Start);
    icon.set_margin_top(1);
    line.append(&icon);
    let text = wrapping(text, Type::Caption);
    text.set_hexpand(true);
    line.append(&text);
    (line, text)
}
