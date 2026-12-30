//! Dashboard: header with mode and power badges, the System status grid, Quick settings and
//! Shortcuts. Also hosts the "service not running" banner, and on laptops the app was not tested
//! on the notice "Basic functions on this laptop" (once per machine type, until closed) with "Send
//! my model's data" and "Test my laptop…"; the waiting-for-polkit card and toasts float above the
//! page (`widgets::notice`).
//!
//! Quick settings follow what the 82RG's firmware does: the thermal mode shows when the
//! firmware runs another mode than the selected one, Custom is offered only when the service has it
//! and is locked with the reason off the full-power adapter; overdrive is the firmware's switch
//! (`Command::SetPanelOverdrive`); the GPU mode row shows a MUX change waiting for the restart and
//! "Change…" opens Graphics & display. The adaptive refresh rate is the same switch as there, and
//! works without the service too.
//!
//! The tiles of System status open a panel with more about their component ([`panels`]).
//!
//! The Fans tile shows our kernel module's fans. On a machine type whose owner tested the fan
//! speeds of `lenovo-wmi-other`, or whose fan readings another project or person confirmed
//! ([`UiModel::firmware_fans_offered`]), it shows those instead, as the kernel numbers them, read
//! every 5 seconds and only while the page can be seen.

mod panels;

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gtk::{gio, glib, pango::EllipsizeMode, prelude::*};
use legion_control_core::{
    BatteryMode, DgpuPower, Feature, ThermalMode, read, support::ModelStatus,
};

use super::{
    PageId, graphics, on_screen, page_box, page_link, performance, scroller, settings::store,
    system, title_block_with,
};
use crate::{
    data::{
        Command, Controller, OutsideMode, QuickRow, Trace, UiModel,
        desktop::{AdaptiveLine, AdaptiveView},
        details::Tile,
    },
    i18n::verbatim,
    strings,
    style::tokens,
    widgets::{
        common::{
            Badge, BadgeTone, Type, button, hbox, label, may_be_cut, mode_class, mode_icon,
            pointer, set_mode_class, vbox, wrapping,
        },
        flex::{CrossAlign, FlexWrap, Justify},
        grid::AutoGrid,
        icon::Icon,
        meter::{Meter, MeterTone},
        segmented::{SegOption, Segmented},
        service_banner::ServiceBanner,
        sparkline::{self, Series, Sparkline, Tone},
        toggle::Toggle,
    },
};

// Each card uses the unit printed on the box: RAM is sold in binary gigabytes (JEDEC,
// 1 GB = 2³⁰ bytes, "16 GB" of RAM is 16 GiB), drives in decimal ones (1 GB = 10⁹ bytes).
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const GB: u64 = 1_000_000_000;
const MAX_DISKS: usize = 3;
/// A filesystem this full gets the warning colour.
const DISK_FULL: f64 = 0.85;
/// The GPU's name fits beside its badge and the chevron.
const TILE_MIN_WIDTH: i32 = 304;

use panels::{Head, Panels};

pub type Navigate = Rc<dyn Fn(PageId)>;

pub struct Dashboard {
    pub root: gtk::ScrolledWindow,
    pub page: gtk::Box,
}

impl Dashboard {
    pub fn new(ctrl: &Controller, navigate: Navigate) -> Self {
        let page = page_box();

        let service = ServiceBanner::new(ctrl);
        page.append(&service.root);

        let header = Header::new();
        page.append(&header.root);

        let basic = BasicNotice::new(ctrl);
        page.append(&basic.root);

        let status = StatusCards::new(ctrl, &navigate);
        let section = vbox(tokens::SPACE_3);
        section.append(&heading(strings::SYSTEM_STATUS()));
        section.append(&status.grid);
        page.append(&section);

        let quick = QuickSettings::new(ctrl, navigate.clone());
        let shortcuts = Shortcuts::new(navigate);
        let bottom = FlexWrap::new(tokens::SPACE_6).align(CrossAlign::Start);
        bottom.push_flex(&quick.root, Some(480), 2.0);
        bottom.push_flex(&shortcuts.root, Some(260), 1.0);
        page.append(&bottom);

        let root = scroller(&page);
        // What an open status tile needs, and the fans of the firmware, are read only while the
        // page can be seen.
        let c = ctrl.clone();
        on_screen(&root, move |shown| c.show_details(shown));
        status.panels.close_with_escape(&root);

        ctrl.subscribe(move |m| {
            service.update(m);
            header.update(m);
            basic.update(m);
            status.update(m);
            quick.update(m);
            shortcuts.update(m);
        });
        Self { root, page }
    }
}

fn heading(text: &str) -> gtk::Label {
    let h = wrapping(text, Type::Heading);
    h.set_accessible_role(gtk::AccessibleRole::Heading);
    h
}

// ---------------------------------------------------------------------------------------------
// Header

struct Header {
    root: FlexWrap,
    subtitle: gtk::Label,
    mode: Badge,
    power: Badge,
}

impl Header {
    fn new() -> Self {
        let root = FlexWrap::new(tokens::SPACE_3)
            .justify(Justify::SpaceBetween)
            .align(CrossAlign::End);
        let subtitle = wrapping(strings::SUB_DASHBOARD(), Type::Caption);
        root.push(&title_block_with(PageId::Dashboard, &subtitle));
        let badges = FlexWrap::new(tokens::SPACE_2);
        let mode = Badge::with_dot("");
        mode.label.add_css_class("ink");
        let power = Badge::with_icon("", "plug");
        badges.push(&mode.root);
        badges.push(&power.root);
        root.push(&badges);
        Self {
            root,
            subtitle,
            mode,
            power,
        }
    }

    fn update(&self, m: &UiModel) {
        self.subtitle
            .set_text(&strings::sub_dashboard(m.sensor_refresh));
        let mode = m.thermal_mode();
        let extreme = m.outside_mode() == Some(OutsideMode::Extreme);
        self.mode.root.set_visible(mode.is_some() || extreme);
        if extreme {
            self.mode.set_text(strings::EXTREME_MODE());
        } else if let Some(mode) = mode {
            self.mode.set_text(strings::mode_badge(mode));
        }
        if let Some(d) = &self.mode.dot {
            set_mode_class(d, mode.filter(|_| !extreme));
        }
        let adapter = m.adapter();
        self.power.root.set_visible(adapter.is_some());
        if let Some(adapter) = adapter {
            self.power
                .set_text(&strings::power_badge(adapter, m.power.battery.percent));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Notice on laptops the app was not tested on

/// "Basic functions on this laptop": only on Basic laptops (another graphics card, or not
/// tested), once per machine type, until it is closed. Neutral: it is no fault. "Test my laptop…"
/// works only while the service runs.
struct BasicNotice {
    root: FlexWrap,
    body: gtk::Label,
    test: gtk::Button,
    /// "Test my laptop", while it is open.
    firmware_test: system::firmware_test::Opener,
    /// The machine types whose notice was closed; `None` until the settings file was read.
    closed: Rc<RefCell<Option<Vec<String>>>>,
    /// The machine type whose notice is shown.
    shown: Rc<RefCell<Option<String>>>,
}

impl BasicNotice {
    fn new(ctrl: &Controller) -> Self {
        let root = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        root.add_css_class("banner");
        root.add_css_class("neutral");
        root.set_accessible_role(gtk::AccessibleRole::Note);
        root.set_visible(false);
        let icon = Icon::new("chip", 20);
        icon.add_css_class("muted");
        root.push(&icon);
        let text = vbox(2);
        text.set_hexpand(true);
        text.append(&wrapping(strings::BASIC_NOTICE_TITLE(), Type::Label));
        let body = wrapping("", Type::Caption);
        body.set_hexpand(true);
        text.append(&body);
        root.push_flex(&text, Some(240), 1.0);
        let buttons = FlexWrap::new(tokens::SPACE_2).align(CrossAlign::Center);
        let send = button(strings::SEND_MODEL_DATA(), &[]);
        let test = system::firmware_test::entry_button();
        let close = button(strings::TOAST_CLOSE(), &["btn-q"]);
        buttons.push(&send);
        buttons.push(&test);
        buttons.push(&close);
        root.push(&buttons);

        let c = ctrl.clone();
        send.connect_clicked(move |b| system::report::present(b, &c));
        let firmware_test = system::firmware_test::Opener::default();
        let (c, dialog) = (ctrl.clone(), firmware_test.clone());
        test.connect_clicked(move |b| dialog.open(b, &c));
        let closed: Rc<RefCell<Option<Vec<String>>>> = Rc::default();
        let shown: Rc<RefCell<Option<String>>> = Rc::default();
        let (list, which, notice) = (closed.clone(), shown.clone(), root.downgrade());
        close.connect_clicked(move |_| {
            let Some(machine_type) = which.borrow_mut().take() else {
                return;
            };
            list.borrow_mut()
                .get_or_insert_with(Vec::new)
                .push(machine_type.clone());
            if let Some(notice) = notice.upgrade() {
                notice.set_visible(false);
            }
            gio::spawn_blocking(move || {
                if let Err(e) = store::close_notice(&machine_type) {
                    tracing::warn!("could not remember the closed notice: {e}");
                }
            });
        });
        if ctrl.with_model(|m| m.demo) {
            closed.replace(Some(Vec::new()));
        } else {
            let (list, c) = (closed.clone(), ctrl.clone());
            glib::spawn_future_local(async move {
                let found = gio::spawn_blocking(store::closed_notices)
                    .await
                    .unwrap_or_default();
                list.replace(Some(found));
                c.notify();
            });
        }
        Self {
            root,
            body,
            test,
            firmware_test,
            closed,
            shown,
        }
    }

    fn update(&self, m: &UiModel) {
        system::firmware_test::follow_service(&self.test, m);
        self.firmware_test.update(m);
        let closed = self.closed.borrow();
        let notice = closed.as_deref().and_then(|closed| basic_notice(m, closed));
        if let Some((_, body)) = &notice {
            self.body.set_text(body);
        }
        self.root.set_visible(notice.is_some());
        self.shown
            .replace(notice.map(|(machine_type, _)| machine_type));
    }
}

/// The machine type and the text of the notice "Basic functions on this laptop", if it is shown: on a
/// Basic laptop whose notice was not closed.
fn basic_notice(m: &UiModel, closed: &[String]) -> Option<(String, String)> {
    let support = m.device.support.as_ref()?;
    let machine_type = m.device.machine_type.as_ref()?;
    (support.status == ModelStatus::Basic && !closed.contains(machine_type)).then(|| {
        let body = strings::basic_notice_body(support.case(), machine_type);
        (machine_type.clone(), body)
    })
}

// ---------------------------------------------------------------------------------------------
// System status

/// Tile header row: 16 px icon, caption text, and at the end an optional badge and the chevron.
fn tile_head(icon: &str, title: &gtk::Label) -> Head {
    let root = hbox(tokens::SPACE_2);
    root.add_css_class("tile-head");
    root.add_css_class("t-caption");
    root.add_css_class("muted");
    root.append(&Icon::new(icon, 16));
    may_be_cut(title, EllipsizeMode::End);
    title.set_hexpand(true);
    root.append(title);
    Head {
        root,
        title: title.clone(),
    }
}

/// Big number with a caption on the same baseline (gap 12). Both use tabular figures
/// (`.cap.num`) so live values do not make the text jitter.
fn metric_row(value: &gtk::Label, detail: &gtk::Label) -> gtk::Box {
    let row = hbox(tokens::SPACE_3);
    value.set_valign(gtk::Align::BaselineFill);
    detail.set_valign(gtk::Align::BaselineFill);
    detail.add_css_class("numeric");
    may_be_cut(detail, EllipsizeMode::End);
    row.append(value);
    row.append(detail);
    row
}

/// A box exactly as tall as a sparkline, content centred (32 px slots).
fn spark_slot(child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let slot = vbox(0);
    slot.set_size_request(-1, sparkline::HEIGHT);
    child.set_valign(gtk::Align::Center);
    child.set_vexpand(true);
    slot.append(child);
    // Stop the child's expand flag from propagating: when the grid stretches the card, the
    // extra height must stay below the slot.
    slot.set_vexpand(false);
    slot
}

fn trace_series(t: &Trace, tone: Tone, min_span: f64) -> Series {
    let values = t.to_vec();
    let range = t
        .range
        .unwrap_or_else(|| sparkline::auto_range(&values, min_span));
    Series::line(values, range, tone)
}

/// A trace with an area, or a dashed baseline while there are no readings (a sleeping dGPU), so
/// the card keeps the shape of its neighbours.
fn trace_or_baseline(t: &Trace, tone: Tone, min_span: f64) -> Series {
    if t.values.len() >= 2 {
        trace_series(t, tone, min_span).with_area()
    } else {
        Series::line(
            vec![0.75, 0.75],
            (0.0, f64::from(sparkline::HEIGHT)),
            Tone::Muted,
        )
        .dashed()
    }
}

/// "Unavailable · …" caption line with a 14 px circle-x.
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

/// What the Fans tile shows of the fans of `lenovo-wmi-other`.
#[derive(Debug, PartialEq)]
struct FirmwareTile {
    /// Caption and value of each column.
    columns: Vec<(String, String)>,
    /// The kernel reports no fans on this laptop.
    missing: bool,
    /// The top of the chart: the fans' top speed, or what they reached.
    top_rpm: f64,
}

fn firmware_tile(m: &UiModel) -> FirmwareTile {
    let fans = m.firmware_fans.as_deref();
    // The tile has room for the first two, as do its lines: a third or fourth fan (the 83RU's
    // `fan4`) is in the fan panel, and its top speed does not set the chart's.
    let shown = fans.map(|fans| &fans[..fans.len().min(crate::data::firmware_fans::SHOWN)]);
    let columns = match shown {
        Some(fans) if !fans.is_empty() => fans
            .iter()
            .map(|fan| {
                let rpm = fan.rpm.map(|rpm| strings::thousands(rpm.into()));
                let rpm = rpm.unwrap_or_else(|| strings::NO_VALUE.to_owned());
                (strings::fan_rpm(fan.number), rpm)
            })
            .collect(),
        // Before the first reading, and where there is none.
        _ => m
            .other_fans_numbers()
            .into_iter()
            .map(|number| (strings::fan_rpm(number), strings::NO_VALUE.to_owned()))
            .collect(),
    };
    let traces = m.history.firmware_fans.iter();
    let peak = traces
        .flat_map(|t| t.values.iter().copied())
        .fold(0.0, f64::max);
    let max = shown.into_iter().flatten().filter_map(|fan| fan.max).max();
    FirmwareTile {
        columns,
        missing: fans.is_some_and(<[_]>::is_empty),
        top_rpm: match max {
            Some(max) => f64::from(max).max(peak),
            None => (peak * 1.25).max(3000.0),
        },
    }
}

struct DiskRow {
    root: gtk::Box,
    name: gtk::Label,
    usage: gtk::Label,
    meter: Meter,
}

struct StatusCards {
    grid: AutoGrid,
    panels: Rc<Panels>,
    cpu_title: gtk::Label,
    cpu_value: gtk::Label,
    cpu_detail: gtk::Label,
    cpu_spark: Sparkline,
    gpu_title: gtk::Label,
    gpu_badge: Badge,
    gpu_value: gtk::Label,
    gpu_detail: gtk::Label,
    gpu_spark: Sparkline,
    mem_value: gtk::Label,
    mem_detail: gtk::Label,
    mem_meter: Meter,
    disks_box: gtk::Box,
    disks: RefCell<Vec<DiskRow>>,
    no_disks: gtk::Label,
    fans_row: gtk::Box,
    fan_cpu: gtk::Label,
    fan_gpu: gtk::Label,
    /// Under the values: what they are.
    fan_cpu_caption: gtk::Label,
    fan_gpu_caption: gtk::Label,
    /// The GPU fan's column, hidden on a laptop without a dedicated GPU.
    fan_gpu_col: gtk::Box,
    fan_spark: Sparkline,
    fan_reason: gtk::Box,
    fan_reason_text: gtk::Label,
    /// "Experimental", while the fan speeds are the experimental ones of `lenovo-wmi-other`.
    fan_badge: Badge,
    pow_badge: Badge,
    pow_value: gtk::Label,
    pow_detail: gtk::Label,
    pow_meter: Meter,
    pow_note: gtk::Label,
}

impl StatusCards {
    fn new(ctrl: &Controller, navigate: &Navigate) -> Self {
        let grid = AutoGrid::new(TILE_MIN_WIDTH, tokens::SPACE_3).fit();
        let panels = Panels::new(ctrl, &grid);
        // A tile: its header row and what is below it.
        let push = |tile, head: &Head, rows: &[&gtk::Widget]| {
            let content = vbox(tokens::SPACE_2);
            content.append(&head.root);
            for row in rows {
                content.append(*row);
            }
            panels.push(tile, &content, head, navigate);
        };
        let metric = || label(strings::NO_VALUE, Type::Metric);
        let caption = || label("", Type::Caption);

        // CPU
        let cpu_title = label("", Type::Caption);
        let (cpu_value, cpu_detail, cpu_spark) = (metric(), caption(), Sparkline::default());
        push(
            Tile::Cpu,
            &tile_head("chip", &cpu_title),
            &[
                metric_row(&cpu_value, &cpu_detail).upcast_ref(),
                cpu_spark.upcast_ref(),
            ],
        );

        // GPU
        let gpu_title = label("", Type::Caption);
        let gpu_badge = Badge::new("", BadgeTone::Positive);
        let (gpu_value, gpu_detail, gpu_spark) = (metric(), caption(), Sparkline::default());
        let head = tile_head("gpu-card", &gpu_title);
        head.root.append(&gpu_badge.root);
        push(
            Tile::Gpu,
            &head,
            &[
                metric_row(&gpu_value, &gpu_detail).upcast_ref(),
                gpu_spark.upcast_ref(),
            ],
        );

        // Memory
        let (mem_value, mem_detail) = (metric(), caption());
        let mem_meter = Meter::new(0.0, MeterTone::Info);
        push(
            Tile::Memory,
            &tile_head("memory", &label(strings::MEMORY(), Type::Caption)),
            &[
                metric_row(&mem_value, &mem_detail).upcast_ref(),
                spark_slot(&mem_meter).upcast_ref(),
            ],
        );

        // Storage
        let disks_box = vbox(6);
        let no_disks = wrapping(strings::NO_DISKS(), Type::Caption);
        disks_box.append(&no_disks);
        push(
            Tile::Storage,
            &tile_head("hard-drive", &label(strings::STORAGE(), Type::Caption)),
            &[disks_box.upcast_ref()],
        );

        // Fans
        let (fan_cpu, fan_gpu) = (metric(), metric());
        let fans_row = hbox(tokens::SPACE_6);
        let column = |value: &gtk::Label, cap: &str| {
            let col = vbox(0);
            col.append(value);
            let caption = wrapping(cap, Type::Caption);
            col.append(&caption);
            fans_row.append(&col);
            (col, caption)
        };
        let (_, fan_cpu_caption) = column(&fan_cpu, strings::CPU_FAN_RPM());
        let (fan_gpu_col, fan_gpu_caption) = column(&fan_gpu, strings::GPU_FAN_RPM());
        let fan_spark = Sparkline::default();
        let (reason, fan_reason_text) = reason_line(&strings::fan_driver_not_loaded());
        let fan_reason = spark_slot(&reason);
        let fan_badge = Badge::new(system::ST_EXPERIMENTAL(), BadgeTone::Neutral);
        fan_badge.root.set_visible(false);
        let head = tile_head("fan", &label(strings::FANS(), Type::Caption));
        head.root.append(&fan_badge.root);
        push(
            Tile::Fans,
            &head,
            &[
                fans_row.upcast_ref(),
                fan_spark.upcast_ref(),
                fan_reason.upcast_ref(),
            ],
        );

        // Power
        let pow_badge = Badge::new("", BadgeTone::Positive);
        let (pow_value, pow_detail) = (metric(), caption());
        let pow_meter = Meter::new(0.0, MeterTone::Positive);
        let pow_note = caption();
        may_be_cut(&pow_note, EllipsizeMode::End);
        let bottom = vbox(6);
        bottom.append(&pow_meter);
        bottom.append(&pow_note);
        let head = tile_head("battery", &label(strings::POWER(), Type::Caption));
        head.root.append(&pow_badge.root);
        push(
            Tile::Power,
            &head,
            &[
                metric_row(&pow_value, &pow_detail).upcast_ref(),
                spark_slot(&bottom).upcast_ref(),
            ],
        );

        Self {
            grid,
            panels,
            cpu_title,
            cpu_value,
            cpu_detail,
            cpu_spark,
            gpu_title,
            gpu_badge,
            gpu_value,
            gpu_detail,
            gpu_spark,
            mem_value,
            mem_detail,
            mem_meter,
            disks_box,
            disks: RefCell::default(),
            no_disks,
            fans_row,
            fan_cpu,
            fan_gpu,
            fan_cpu_caption,
            fan_gpu_caption,
            fan_gpu_col,
            fan_spark,
            fan_reason,
            fan_reason_text,
            fan_badge,
            pow_badge,
            pow_value,
            pow_detail,
            pow_meter,
            pow_note,
        }
    }

    fn update(&self, m: &UiModel) {
        let opt = |v: Option<String>| v.unwrap_or_else(|| strings::NO_VALUE.to_owned());

        // CPU
        self.cpu_title
            .set_text(&strings::card_title("CPU", &m.device.cpu_name));
        self.cpu_value
            .set_text(&opt(m.cpu.temp_c.map(strings::celsius)));
        self.cpu_detail.set_text(&strings::cpu_detail(
            m.cpu.freq_ghz,
            m.cpu.load_pct,
            m.cpu_power_watts(),
        ));
        self.cpu_spark
            .set_series(vec![trace_or_baseline(&m.history.cpu, Tone::Info, 20.0)]);

        // GPU: only where there is a discrete one.
        self.panels.set_tile_visible(Tile::Gpu, m.device.has_dgpu);
        let gpu_name = m
            .device
            .gpu_name
            .as_deref()
            .unwrap_or(strings::GPU_FALLBACK_NAME());
        self.gpu_title
            .set_text(&strings::card_title("GPU", gpu_name));
        let (badge, tone) = match m.gpu.power {
            DgpuPower::Active => (Some(strings::BADGE_ACTIVE()), BadgeTone::Positive),
            DgpuPower::Suspended => (Some(strings::BADGE_SLEEPING()), BadgeTone::Neutral),
            DgpuPower::Off => (Some(strings::BADGE_OFF()), BadgeTone::Neutral),
            DgpuPower::Unknown => (None, BadgeTone::Neutral),
        };
        self.gpu_badge.root.set_visible(badge.is_some());
        self.gpu_badge.set_text(badge.unwrap_or_default());
        self.gpu_badge.set_tone(tone);
        self.gpu_value
            .set_text(&opt(m.gpu.temp_c.map(strings::celsius)));
        self.gpu_value.set_tooltip_text(m.gpu_temp_tip().as_deref());
        self.gpu_detail.set_text(&m.gpu_detail());
        self.gpu_spark
            .set_series(vec![trace_or_baseline(&m.history.gpu, Tone::Warning, 20.0)]);

        // Memory: against installed RAM; what is set aside at start-up counts as used, so the value,
        // the total and the bar agree.
        if let Some(mem) = m.memory {
            let usable = mem.total_bytes as f64 / GIB;
            let total = mem.installed_bytes.map_or(usable, |b| b as f64 / GIB);
            let used = mem.used_bytes as f64 / GIB + (total - usable);
            let frac = used / total.max(f64::EPSILON);
            self.mem_value.set_text(&strings::memory_value(used));
            self.mem_detail
                .set_text(&strings::memory_detail(total, frac * 100.0));
            self.mem_meter.set_value(frac, MeterTone::Info);
            let tip = mem
                .installed_bytes
                .map(|_| strings::memory_tooltip(total, usable));
            self.mem_detail.set_tooltip_text(tip.as_deref());
        }

        // Storage
        self.update_disks(m);

        // Fans
        self.fan_badge.root.set_visible(m.other_fans_experimental());
        if m.firmware_fans_offered() {
            self.update_firmware_fans(m);
        } else {
            self.update_fans(m);
        }

        // Power
        let bat = &m.power.battery;
        let status = bat.status.as_deref();
        let (badge, tone) = match status {
            Some(verbatim!("Charging")) => (Some(strings::BADGE_CHARGING()), BadgeTone::Positive),
            Some(verbatim!("Discharging")) if m.power.ac_online == Some(true) => {
                (Some(strings::BADGE_DISCHARGING()), BadgeTone::Neutral)
            }
            Some(verbatim!("Discharging")) => (Some(strings::ON_BATTERY()), BadgeTone::Neutral),
            Some(verbatim!("Full")) => (Some(strings::BADGE_FULL()), BadgeTone::Positive),
            Some(verbatim!("Not charging")) => {
                (Some(strings::BADGE_NOT_CHARGING()), BadgeTone::Warning)
            }
            _ => (None, BadgeTone::Neutral),
        };
        self.pow_badge.root.set_visible(badge.is_some());
        self.pow_badge.set_text(badge.unwrap_or_default());
        self.pow_badge.set_tone(tone);
        self.pow_value
            .set_text(&opt(bat.percent.map(|p| strings::percent(p.into()))));
        self.pow_detail
            .set_text(&strings::power_detail(m.adapter(), bat.power_watts));
        let pct = bat.percent.unwrap_or(0) as f64 / 100.0;
        let meter_tone = if pct < 0.15 && m.power.ac_online != Some(true) {
            MeterTone::Negative
        } else {
            MeterTone::Positive
        };
        self.pow_meter.set_value(pct, meter_tone);
        let note = match (status, m.battery_minutes()) {
            (Some(verbatim!("Charging")), Some(min)) => strings::full_in(min),
            (Some(verbatim!("Discharging")), Some(min)) => strings::time_left(min),
            _ => bat
                .health_percent
                .map(|h| strings::battery_health(h, bat.cycle_count))
                .unwrap_or_default(),
        };
        self.pow_note.set_text(&note);

        self.panels.update(m);
    }

    /// Our kernel module's fans, or why there are none.
    fn update_fans(&self, m: &UiModel) {
        self.fan_gpu_col.set_visible(m.device.has_dgpu);
        let fans_ok = m.caps.fan_sensors || m.fans.is_some();
        match m.fans.filter(|_| fans_ok) {
            Some([a, b]) => {
                self.fan_cpu.set_text(&strings::thousands(a.into()));
                self.fan_gpu.set_text(&strings::thousands(b.into()));
            }
            None => {
                self.fan_cpu.set_text(strings::NO_VALUE);
                self.fan_gpu.set_text(strings::NO_VALUE);
            }
        }
        self.fan_spark.set_visible(fans_ok);
        self.fan_reason.set_visible(!fans_ok);
        if !fans_ok {
            // The reason the service gives (on other models: not tested), else the driver.
            let reason = m.unavailable(Feature::FanSensors, None);
            let text =
                reason.map_or_else(strings::fan_driver_not_loaded, |r| strings::unavailable(&r));
            self.fan_reason_text.set_text(&text);
            let tip = strings::fan_driver_tooltip(m.fans_not_tested());
            self.fan_reason.set_tooltip_text(Some(&tip));
        }
        if fans_ok {
            let cpu = m.history.fan_cpu.to_vec();
            let gpu = m.history.fan_gpu.to_vec();
            let peak = cpu.iter().chain(&gpu).copied().fold(0.0, f64::max);
            let shared = (0.0, (peak * 1.25).max(3000.0));
            let range = |t: &Trace| t.range.unwrap_or(shared);
            self.fan_spark.set_series(vec![
                Series::line(cpu, range(&m.history.fan_cpu), Tone::Info),
                Series::line(gpu, range(&m.history.fan_gpu), Tone::Muted).dashed(),
            ]);
        }
    }

    /// The fans of `lenovo-wmi-other`, of the LenovoLegionLinux module or of the read-only sensors
    /// module, as the kernel numbers them.
    fn update_firmware_fans(&self, m: &UiModel) {
        let tile = firmware_tile(m);
        let columns = [
            (&self.fan_cpu, &self.fan_cpu_caption),
            (&self.fan_gpu, &self.fan_gpu_caption),
        ];
        for ((value, caption), (text, number)) in columns.into_iter().zip(&tile.columns) {
            caption.set_text(text);
            value.set_text(number);
        }
        self.fan_gpu_col.set_visible(tile.columns.len() > 1);
        let every = m.other_fans_note();
        let tip = (!tile.missing).then_some(every.as_str());
        self.fans_row.set_tooltip_text(tip);
        self.fan_spark.set_visible(!tile.missing);
        self.fan_reason.set_visible(tile.missing);
        if tile.missing {
            let reason = strings::unavailable_reason(read::CODE_NO_KERNEL_INTERFACE, "");
            self.fan_reason_text
                .set_text(&strings::unavailable(&reason));
            self.fan_reason
                .set_tooltip_text(Some(m.other_fans_missing_tip()));
            return;
        }
        let range = (0.0, tile.top_rpm);
        let [first, second] = &m.history.firmware_fans;
        self.fan_spark.set_series(vec![
            Series::line(first.to_vec(), range, Tone::Info),
            Series::line(second.to_vec(), range, Tone::Muted).dashed(),
        ]);
    }

    fn update_disks(&self, m: &UiModel) {
        let wanted = m.disks.len().min(MAX_DISKS);
        let mut rows = self.disks.borrow_mut();
        while rows.len() > wanted {
            if let Some(r) = rows.pop() {
                self.disks_box.remove(&r.root);
            }
        }
        while rows.len() < wanted {
            let root = vbox(6);
            if !rows.is_empty() {
                root.set_margin_top(4);
            }
            let line = hbox(tokens::SPACE_2);
            let name = label("", Type::Code);
            name.set_hexpand(true);
            may_be_cut(&name, EllipsizeMode::Middle);
            let usage = label("", Type::Caption);
            usage.add_css_class("numeric");
            line.append(&name);
            line.append(&usage);
            root.append(&line);
            let meter = Meter::new(0.0, MeterTone::Info);
            root.append(&meter);
            self.disks_box.append(&root);
            rows.push(DiskRow {
                root,
                name,
                usage,
                meter,
            });
        }
        self.no_disks.set_visible(wanted == 0);
        for (row, d) in rows.iter().zip(&m.disks) {
            row.name.set_text(&strings::disk_label(&d.device, &d.mount));
            row.usage
                .set_text(&strings::disk_usage(d.used_bytes / GB, d.total_bytes / GB));
            let frac = d.used_bytes as f64 / d.total_bytes.max(1) as f64;
            row.meter.set_value(
                frac,
                if frac >= DISK_FULL {
                    MeterTone::Warning
                } else {
                    MeterTone::Info
                },
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Quick settings

const THERMAL_ORDER: [ThermalMode; 4] = [
    ThermalMode::Quiet,
    ThermalMode::Balanced,
    ThermalMode::Performance,
    ThermalMode::Custom,
];
const BATTERY_ORDER: [BatteryMode; 3] = [
    BatteryMode::Normal,
    BatteryMode::Conservation,
    BatteryMode::Rapid,
];

/// Title + caption column at the start of a settings row. The caption turns into the
/// "temporarily unavailable, with the reason" pattern when needed.
struct RowText {
    col: gtk::Box,
    caption: gtk::Label,
    reason_icon: Icon,
}

impl RowText {
    fn new(title: &str, caption: &str) -> (Self, gtk::Label) {
        let col = vbox(0);
        let t = wrapping(title, Type::Label);
        t.add_css_class("row-title");
        col.append(&t);
        let (line, caption) = reason_line(caption);
        let reason_icon = line
            .first_child()
            .and_downcast::<Icon>()
            .expect("reason icon");
        reason_icon.set_visible(false);
        col.append(&line);
        (
            Self {
                col,
                caption,
                reason_icon,
            },
            t,
        )
    }

    /// `reason`: why the row's control cannot be used on this machine right now (not the
    /// service being down, which the banner explains).
    fn set(&self, row: &gtk::Widget, caption: &str, reason: Option<&str>) {
        match reason {
            Some(reason) => {
                row.add_css_class("unavailable");
                self.caption.set_text(&strings::unavailable(reason));
            }
            None => {
                row.remove_css_class("unavailable");
                self.caption.set_text(caption);
            }
        }
        self.reason_icon.set_visible(reason.is_some());
    }
}

/// The segmented control built for one LED step count, with its (level, label) segments.
struct Levels {
    max: u32,
    levels: Vec<(u32, String)>,
    seg: Segmented,
}

/// The keyboard-backlight segments depend on the LED's step count, which is only known once
/// capabilities arrive, so the control is rebuilt when it changes.
struct LevelControl {
    slot: gtk::Box,
    current: RefCell<Option<Levels>>,
    ctrl: Controller,
}

impl LevelControl {
    fn update(&self, max: u32, level: Option<u32>, editable: bool, tip: Option<&str>) {
        let mut current = self.current.borrow_mut();
        if current.as_ref().is_none_or(|c| c.max != max) {
            if let Some(old) = current.take() {
                self.slot.remove(old.seg.widget());
            }
            let levels = strings::keyboard_levels(max);
            let seg = Segmented::new(
                levels
                    .iter()
                    .map(|(_, n)| SegOption::text(n.clone()))
                    .collect(),
                96,
            );
            seg.widget().set_hexpand(true);
            let values: Vec<u32> = levels.iter().map(|(l, _)| *l).collect();
            let c = self.ctrl.clone();
            seg.connect_changed(move |i| c.send(Command::SetKeyboardBacklight(values[i])));
            self.slot.append(seg.widget());
            *current = Some(Levels { max, levels, seg });
        }
        let Some(Levels { levels, seg, .. }) = current.as_ref() else {
            return;
        };
        seg.set_selected(level.and_then(|l| strings::keyboard_level_index(levels, l)));
        for i in 0..levels.len() {
            seg.set_option_sensitive(i, editable, tip);
        }
    }
}

enum RowControl {
    Gpu { change: gtk::Button },
    Toggle(Toggle),
    Seg(Segmented),
    Levels(LevelControl),
}

struct Row {
    widget: gtk::Widget,
    text: RowText,
    control: RowControl,
}

struct QuickSettings {
    root: gtk::Box,
    thermal: Segmented,
    hint: gtk::Label,
    custom_reason: gtk::Box,
    custom_reason_text: gtk::Label,
    rows: HashMap<QuickRow, Row>,
}

impl QuickSettings {
    fn new(ctrl: &Controller, navigate: Navigate) -> Self {
        let root = vbox(tokens::SPACE_4);
        root.add_css_class("panel");
        let title = wrapping(strings::QUICK_SETTINGS(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        root.append(&title);

        // Thermal mode
        let block = vbox(tokens::SPACE_2);
        block.append(&wrapping(strings::THERMAL_MODE(), Type::Label));
        let thermal = Segmented::new(
            THERMAL_ORDER
                .iter()
                .map(|&m| SegOption::with_icon(strings::mode_name(m), mode_icon(m), mode_class(m)))
                .collect(),
            130,
        );
        let c = ctrl.clone();
        thermal.connect_changed(move |i| c.send(Command::SetThermalMode(THERMAL_ORDER[i])));
        block.append(thermal.widget());
        let hint = wrapping("", Type::Caption);
        block.append(&hint);
        let (custom_reason, custom_reason_text) = reason_line("");
        block.append(&custom_reason);
        root.append(&block);

        // Rows
        let list = vbox(0);
        let mut rows = HashMap::new();
        for row in QuickRow::ALL {
            let r = Self::build_row(row, ctrl, &navigate);
            list.append(&r.widget);
            rows.insert(row, r);
        }
        root.append(&list);

        Self {
            root,
            thermal,
            hint,
            custom_reason,
            custom_reason_text,
            rows,
        }
    }

    fn build_row(row: QuickRow, ctrl: &Controller, navigate: &Navigate) -> Row {
        let toggle_row = |title: &str, caption: &str, on_toggle: Box<dyn Fn(bool)>| {
            let r = hbox(tokens::SPACE_4);
            r.add_css_class("qs-row");
            let (text, t) = RowText::new(title, caption);
            text.col.set_hexpand(true);
            r.append(&text.col);
            let toggle = Toggle::default();
            toggle.update_relation(&[gtk::accessible::Relation::LabelledBy(&[t.upcast_ref()])]);
            toggle.connect_user_toggled(move |_, on| on_toggle(on));
            r.append(&toggle);
            Row {
                widget: r.upcast(),
                text,
                control: RowControl::Toggle(toggle),
            }
        };
        let seg_row = |title: &str, caption: &str, control: &gtk::Widget| {
            let r = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
            r.add_css_class("qs-row");
            let (text, _) = RowText::new(title, caption);
            r.push_flex(&text.col, Some(160), 1.0);
            // `flex-basis: 280px` on a content-box `.seg` with 3 px padding: 286 px outside.
            r.push_flex(control, Some(286), 1.0);
            (r.upcast::<gtk::Widget>(), text)
        };

        match row {
            QuickRow::GpuMode => {
                let r = hbox(tokens::SPACE_4);
                r.add_css_class("qs-row");
                let (text, _) = RowText::new(strings::GPU_MODE(), "");
                text.col.set_hexpand(true);
                r.append(&text.col);
                // `gpu-mode` trims the padding by 1 px: GTK rounds the label up to whole pixels
                // where the browser keeps 90.5 px, and the caption beside it would wrap at 400 px.
                let change = button(strings::GPU_MODE_CHANGE(), &["gpu-mode"]);
                let nav = navigate.clone();
                change.connect_clicked(move |_| nav(PageId::Graphics));
                r.append(&change);
                Row {
                    widget: r.upcast(),
                    text,
                    control: RowControl::Gpu { change },
                }
            }
            QuickRow::DisplayOverdrive => {
                // Written only on the user's action.
                let c = ctrl.clone();
                toggle_row(
                    strings::DISPLAY_OVERDRIVE(),
                    strings::DISPLAY_OVERDRIVE_SUB(),
                    Box::new(move |on| c.send(Command::SetPanelOverdrive(on))),
                )
            }
            QuickRow::AdaptiveRefresh => {
                let c = ctrl.clone();
                toggle_row(
                    strings::ADAPTIVE_REFRESH(),
                    "",
                    Box::new(move |on| c.set_adaptive_refresh(on)),
                )
            }
            QuickRow::TouchpadLock => {
                let c = ctrl.clone();
                toggle_row(
                    strings::TOUCHPAD_LOCK(),
                    strings::TOUCHPAD_LOCK_SUB(),
                    Box::new(move |on| c.send(Command::SetTouchpadLock(on))),
                )
            }
            QuickRow::FnLock => {
                let c = ctrl.clone();
                toggle_row(
                    strings::FN_LOCK(),
                    strings::FN_LOCK_SUB(),
                    Box::new(move |on| c.send(Command::SetFnLock(on))),
                )
            }
            QuickRow::UsbCharging => {
                let c = ctrl.clone();
                toggle_row(
                    strings::USB_CHARGING(),
                    strings::USB_CHARGING_SUB(),
                    Box::new(move |on| c.send(Command::SetUsbCharging(on))),
                )
            }
            QuickRow::KeyboardBacklight => {
                let slot = hbox(0);
                let (widget, text) = seg_row(
                    strings::KBD_BACKLIGHT(),
                    strings::KBD_BACKLIGHT_SUB(),
                    slot.upcast_ref(),
                );
                let levels = LevelControl {
                    slot,
                    current: RefCell::default(),
                    ctrl: ctrl.clone(),
                };
                Row {
                    widget,
                    text,
                    control: RowControl::Levels(levels),
                }
            }
            QuickRow::ChargingMode => {
                let seg = Segmented::new(
                    BATTERY_ORDER
                        .iter()
                        .map(|&b| SegOption::text(strings::battery_mode_name(b)))
                        .collect(),
                    96,
                );
                let c = ctrl.clone();
                seg.connect_changed(move |i| c.send(Command::SetBatteryMode(BATTERY_ORDER[i])));
                let (widget, text) = seg_row(
                    strings::CHARGING_MODE(),
                    strings::CHARGING_MODE_SUB(),
                    seg.widget().upcast_ref(),
                );
                Row {
                    widget,
                    text,
                    control: RowControl::Seg(seg),
                }
            }
        }
    }

    fn update(&self, m: &UiModel) {
        let editable = m.can_change();
        let read_only_tip = (!editable).then_some(strings::SETTINGS_READ_ONLY());

        // Thermal mode
        let mode = m.thermal_mode();
        self.thermal
            .set_selected(mode.and_then(|mode| THERMAL_ORDER.iter().position(|&x| x == mode)));
        let custom = custom_blocked(m);
        // No thermal mode at all (a kernel before 6.17, say): why, once for the whole row.
        let missing = m.thermal_modes_missing();
        for (i, &tm) in THERMAL_ORDER.iter().enumerate() {
            let reason = if tm == ThermalMode::Custom {
                custom.clone()
            } else {
                m.thermal_mode_unavailable(tm)
            };
            let selectable = m.thermal_mode_selectable(tm);
            let tip = reason
                .as_deref()
                .map(strings::unavailable)
                .or(read_only_tip.map(str::to_owned))
                .or((!selectable).then(|| strings::NOT_SUPPORTED_HERE().to_owned()));
            self.thermal.set_option_sensitive(
                i,
                editable && selectable && reason.is_none(),
                tip.as_deref(),
            );
        }
        // The modes' hint and Fn+Q only where there is a mode to choose.
        self.hint.set_text(&thermal_hint(m));
        self.hint.set_visible(missing.is_none());
        self.custom_reason
            .set_visible(custom.is_some() || missing.is_some());
        match (&missing, custom) {
            (Some(reason), _) => self
                .custom_reason_text
                .set_text(&strings::unavailable(reason)),
            (None, Some(reason)) => self
                .custom_reason_text
                .set_text(&strings::custom_unavailable(&reason)),
            (None, None) => {}
        }

        // Rows. A row whose value cannot be read says so instead of showing a stale default.
        let reason_for = |feature: Feature, readable: bool| {
            m.unavailable(feature, None)
                .or((!readable).then(|| strings::VALUE_UNREADABLE().to_owned()))
        };
        let visible = m.quick_rows();
        for (row, r) in &self.rows {
            r.widget.set_visible(visible.contains(row));
            match (row, &r.control) {
                (QuickRow::GpuMode, RowControl::Gpu { change }) => {
                    // "Change…" opens the Graphics page, which explains each mode and switches.
                    r.text.set(&r.widget, &gpu_mode_caption(m), None);
                    change.set_sensitive(true);
                }
                (QuickRow::AdaptiveRefresh, RowControl::Toggle(t)) => {
                    let Some(adaptive) = &m.adaptive else {
                        continue;
                    };
                    let view = adaptive.view(m.adaptive_pending);
                    let (caption, reason) = adaptive_caption(&view);
                    r.text.set(&r.widget, &caption, reason);
                    t.set_active(view.on);
                    t.set_sensitive(view.can_switch);
                }
                (_, RowControl::Toggle(t)) => {
                    let (value, feature, caption) = match row {
                        QuickRow::DisplayOverdrive => (
                            m.panel_overdrive(),
                            Some(Feature::PanelOverdrive),
                            strings::DISPLAY_OVERDRIVE_SUB(),
                        ),
                        QuickRow::TouchpadLock => (
                            m.touchpad_lock(),
                            Some(Feature::TouchpadLock),
                            strings::TOUCHPAD_LOCK_SUB(),
                        ),
                        QuickRow::FnLock => {
                            (m.fn_lock(), Some(Feature::FnLock), strings::FN_LOCK_SUB())
                        }
                        QuickRow::UsbCharging => (
                            m.usb_charging(),
                            Some(Feature::UsbCharging),
                            strings::USB_CHARGING_SUB(),
                        ),
                        _ => (None, None, ""),
                    };
                    let reason = feature.and_then(|f| reason_for(f, value.is_some())).or(
                        // The service runs but this panel's overdrive has no firmware switch.
                        (*row == QuickRow::DisplayOverdrive && editable && !m.caps.panel_overdrive)
                            .then(|| strings::NOT_SUPPORTED_HERE().to_owned()),
                    );
                    r.text.set(&r.widget, caption, reason.as_deref());
                    t.set_active(value.unwrap_or(false));
                    t.set_sensitive(editable && reason.is_none());
                    t.set_tooltip_text(read_only_tip);
                }
                (QuickRow::ChargingMode, RowControl::Seg(seg)) => {
                    let mode = m.battery_mode();
                    let reason = reason_for(Feature::BatteryMode, mode.is_some());
                    let lock = rapid_charge_lock(m);
                    // While it is the chosen mode; the others need no adapter.
                    let caption = lock.as_deref().filter(|_| mode == Some(BatteryMode::Rapid));
                    let caption = caption.unwrap_or(strings::CHARGING_MODE_SUB());
                    r.text.set(&r.widget, caption, reason.as_deref());
                    seg.set_selected(mode.and_then(|b| BATTERY_ORDER.iter().position(|&x| x == b)));
                    for (i, b) in BATTERY_ORDER.iter().enumerate() {
                        let ok = m.caps.battery_modes.contains(b);
                        let missing = lock.as_deref().filter(|_| *b == BatteryMode::Rapid);
                        let missing = missing.unwrap_or(strings::NOT_SUPPORTED_HERE());
                        let tip = read_only_tip.or((!ok).then_some(missing));
                        seg.set_option_sensitive(i, editable && ok && reason.is_none(), tip);
                    }
                }
                (QuickRow::KeyboardBacklight, RowControl::Levels(levels)) => {
                    let level = m.keyboard_backlight();
                    let reason = reason_for(Feature::KeyboardBacklight, level.is_some());
                    r.text
                        .set(&r.widget, strings::KBD_BACKLIGHT_SUB(), reason.as_deref());
                    if let Some(max) = m.caps.keyboard_backlight_max {
                        levels.update(max, level, editable && reason.is_none(), read_only_tip);
                    }
                }
                _ => {}
            }
        }
    }
}

/// What Rapid charge waits for, with its name: the row is about all three charging modes.
fn rapid_charge_lock(m: &UiModel) -> Option<String> {
    m.rapid_charge_lock()
        .map(super::battery::rapid_charge_lock_line)
}

/// What the adaptive refresh rate does, or what is in its way: the caption, and the reason if it
/// cannot be turned on.
fn adaptive_caption(view: &AdaptiveView) -> (String, Option<&'static str>) {
    match view.line {
        None => (strings::adaptive_rates(view.rates), None),
        Some(AdaptiveLine::Locked(lock)) => (String::new(), Some(strings::refresh_lock(lock))),
        Some(line) => (strings::adaptive_line(line), None),
    }
}

/// Why Custom can't be picked right now: the service's reason; the watchdog that left it and
/// holds it (`UiModel::custom_held`); else (the 82RG's firmware) the firmware allows entering it
/// only on the full-power adapter, which the service checks the same way
/// (`UiModel::custom_adapter_ok`). Already in Custom, it stays selectable then.
fn custom_blocked(m: &UiModel) -> Option<String> {
    let held = || m.custom_held().map(performance::warning_title);
    m.thermal_mode_unavailable(ThermalMode::Custom)
        .or_else(held)
        .or_else(|| {
            (m.thermal_mode_selectable(ThermalMode::Custom)
                && !m.custom_adapter_ok()
                && m.thermal_mode() != Some(ThermalMode::Custom))
            .then(|| strings::NEEDS_FULL_ADAPTER().to_owned())
        })
}

/// The line under the thermal modes: what the mode does, or that the firmware runs another one
/// right now (selected `GZ 45` vs effective `GZ 55`, e.g. Custom armed on battery).
fn thermal_hint(m: &UiModel) -> String {
    let mode = m.thermal_mode();
    let settling = m
        .pending
        .iter()
        .any(|c| matches!(c, Command::SetThermalMode(_)));
    if let Some(outside) = m.outside_mode() {
        return strings::outside_mode(outside);
    }
    let hint = if m.custom_preparing() {
        strings::PREPARING_CUSTOM().to_owned()
    } else {
        match (mode, m.settings.effective_thermal_mode) {
            (Some(sel), Some(eff)) if sel != eff && !settling => strings::running_as(eff),
            (Some(sel), _) => strings::mode_hint(sel).to_owned(),
            (None, _) => String::new(),
        }
    };
    if hint.is_empty() {
        strings::FN_Q_HINT().to_owned()
    } else {
        format!("{hint} · {}", strings::FN_Q_HINT())
    }
}

/// "Hybrid · switching may need a restart", "Hybrid · dGPU only after restart", "Hybrid-Auto · GPU
/// asleep".
fn gpu_mode_caption(m: &UiModel) -> String {
    let Some(current) = graphics::running_mode(m) else {
        return strings::MODE_UNKNOWN().to_owned();
    };
    let name = graphics::mode_name(current);
    if graphics::unconfirmed(m) {
        return strings::gpu_mode_unconfirmed(name);
    }
    let auto = graphics::auto_now(m).and_then(|auto| graphics::auto_short(auto.line));
    match (graphics::restart_pending(m), auto) {
        (Some(next), _) => strings::gpu_mode_pending(name, graphics::mode_name(next)),
        (None, Some(state)) => format!("{name} · {state}"),
        // The service runs without GPU mode support on this laptop.
        (None, None) if m.can_change() && m.caps.gpu_modes.is_empty() => {
            strings::gpu_mode_fixed(name)
        }
        (None, None) => strings::gpu_mode_caption(name),
    }
}

// ---------------------------------------------------------------------------------------------
// Shortcuts

struct Shortcuts {
    root: gtk::Box,
    macros: (gtk::Button, gtk::Label),
    lighting: gtk::Label,
    games: (gtk::Button, gtk::Label),
    firmware: gtk::Label,
    firmware_badge: Badge,
    firmware_chevron: Icon,
}

impl Shortcuts {
    fn new(navigate: Navigate) -> Self {
        let root = vbox(tokens::SPACE_3);
        root.append(&heading(strings::SHORTCUTS()));

        let link = |icon: &str, title: &str, target: PageId| {
            let button = gtk::Button::new();
            button.add_css_class("link-card");
            pointer(&button);
            let content = hbox(tokens::SPACE_3);
            let i = Icon::new(icon, 20);
            i.add_css_class("muted");
            content.append(&i);
            let text = vbox(0);
            text.set_hexpand(true);
            // The column may shrink to its 260 px basis (CSS `min-width: 0`).
            text.append(&wrapping(title, Type::Label));
            let caption = wrapping("", Type::Caption);
            text.append(&caption);
            content.append(&text);
            button.set_child(Some(&content));
            let nav = navigate.clone();
            button.connect_clicked(move |_| nav(target));
            root.append(&button);
            (button, content, caption)
        };
        let chevron = |content: &gtk::Box| {
            let c = Icon::new("chevron-right", 16);
            c.add_css_class("muted");
            content.append(&c);
            c
        };

        let (macros_button, c, macros) = link("command", strings::SC_MACROS(), PageId::Macros);
        chevron(&c);
        let (_, c, lighting) = link("keyboard", strings::SC_LIGHTING(), PageId::Keyboard);
        chevron(&c);
        let (games_button, c, games) = link("gamepad", strings::SC_GAME_TOOLS(), PageId::GameTools);
        chevron(&c);
        let (_, c, firmware) = link("refresh", strings::SC_FIRMWARE(), PageId::System);
        let firmware_badge = Badge::new("", BadgeTone::Warning);
        c.append(&firmware_badge.root);
        let firmware_chevron = chevron(&c);

        Self {
            root,
            macros: (macros_button, macros),
            lighting,
            games: (games_button, games),
            firmware,
            firmware_badge,
            firmware_chevron,
        }
    }

    fn update(&self, m: &UiModel) {
        let s = &m.shortcuts;
        for ((button, caption), text) in [(&self.macros, &s.macros), (&self.games, &s.game_tools)] {
            button.set_visible(text.is_some());
            caption.set_text(text.as_deref().unwrap_or_default());
        }
        self.lighting.set_text(&s.lighting);
        self.lighting.set_visible(!s.lighting.is_empty());
        self.firmware.set_text(&s.firmware);
        self.firmware_badge
            .root
            .set_visible(s.firmware_badge.is_some());
        self.firmware_chevron
            .set_visible(s.firmware_badge.is_none());
        if let Some(b) = &s.firmware_badge {
            self.firmware_badge.set_text(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::GpuMode;

    use super::*;
    use crate::data::demo;

    #[test]
    fn gpu_mode_row_shows_a_pending_restart() {
        let mut m = demo::model(false);
        assert_eq!(
            gpu_mode_caption(&m),
            "Hybrid · switching may need a restart"
        );
        demo::apply(&mut m, Command::SetGpuMode(GpuMode::Dgpu));
        assert_eq!(gpu_mode_caption(&m), "Hybrid · dGPU only after restart");
        // Undo.
        demo::apply(&mut m, Command::SetGpuMode(GpuMode::Hybrid));
        assert_eq!(
            gpu_mode_caption(&m),
            "Hybrid · switching may need a restart"
        );
        // iGPU only waits for the restart as well, from the moment it is asked for.
        m.pending.push(Command::SetGpuMode(GpuMode::IgpuOnly));
        assert_eq!(gpu_mode_caption(&m), "Hybrid · iGPU only after restart");
        m.pending.clear();
        // Every pair that needs a restart, also without a stop in Hybrid.
        let modes = [GpuMode::Hybrid, GpuMode::IgpuOnly, GpuMode::Dgpu];
        for from in modes {
            for to in modes.into_iter().filter(|&to| to != from) {
                demo::run_gpu_mode(&mut m, from);
                demo::apply(&mut m, Command::SetGpuMode(to));
                let (from, to) = (graphics::mode_name(from), graphics::mode_name(to));
                assert_eq!(gpu_mode_caption(&m), format!("{from} · {to} after restart"));
            }
        }
        // A failed change that may have reached the firmware, until a choice settles it.
        demo::run_gpu_mode(&mut m, GpuMode::Dgpu);
        m.settings.gpu_mode_unconfirmed = true;
        assert_eq!(
            gpu_mode_caption(&m),
            "dGPU only · last change not confirmed"
        );
        demo::apply(&mut m, Command::SetGpuMode(GpuMode::Dgpu));
        assert_eq!(
            gpu_mode_caption(&m),
            "dGPU only · switching may need a restart"
        );
        demo::run_gpu_mode(&mut m, GpuMode::Hybrid);
        m.caps.gpu_modes.clear();
        assert_eq!(
            gpu_mode_caption(&m),
            "Hybrid · switching isn’t available on this laptop"
        );
        m.settings.gpu_mode_active = None;
        m.settings.gpu_mode = None;
        assert_eq!(gpu_mode_caption(&m), strings::MODE_UNKNOWN());
    }

    /// The row of the charging mode names the one mode that needs the adapter.
    #[test]
    fn what_rapid_charge_waits_for_names_it() {
        let mut m = demo::model(false);
        assert_eq!(rapid_charge_lock(&m), None);
        m.settings.battery_mode = Some(BatteryMode::Normal);
        m.settings.battery_mode_waiting = Some(BatteryMode::Rapid);
        m.power.ac_online = Some(false);
        m.settings.ac_full_power = Some(false);
        assert_eq!(
            rapid_charge_lock(&m).as_deref(),
            Some("Rapid charge · Needs the full-power adapter")
        );
    }

    #[test]
    fn gpu_mode_row_follows_hybrid_auto() {
        use demo::LockService::{NotRunning, Reports};
        use legion_control_core::{GpuAutoReason::*, GpuAutoState::*};
        let mut m = demo::model(false);
        // At once, so nothing is announced for after a restart, not even in flight.
        m.pending.push(Command::SetGpuMode(GpuMode::Auto));
        assert_eq!(
            gpu_mode_caption(&m),
            "Hybrid · switching may need a restart"
        );
        m.pending.clear();
        demo::apply(&mut m, Command::SetGpuMode(GpuMode::Auto));
        assert_eq!(
            gpu_mode_caption(&m),
            "Hybrid-Auto · switching may need a restart"
        );
        for (lock, caption) in [
            (Reports(Asleep, None), "Hybrid-Auto · GPU asleep"),
            (Reports(InUse, None), "Hybrid-Auto · GPU still in use"),
            (
                Reports(InUse, Some(ExternalScreen)),
                "Hybrid-Auto · external screen keeps the GPU on",
            ),
            (
                Reports(Failed, Some(NotRefused)),
                "Hybrid-Auto · the lock isn’t working",
            ),
            (NotRunning, "Hybrid-Auto · the lock isn’t running"),
        ] {
            demo::run_lock_service(&mut m, lock);
            assert_eq!(gpu_mode_caption(&m), caption);
        }
        // The restart comes first.
        demo::apply(&mut m, Command::SetGpuMode(GpuMode::Dgpu));
        assert_eq!(
            gpu_mode_caption(&m),
            "Hybrid-Auto · dGPU only after restart"
        );
        for from in [GpuMode::IgpuOnly, GpuMode::Dgpu] {
            demo::run_gpu_mode(&mut m, from);
            demo::apply(&mut m, Command::SetGpuMode(GpuMode::Auto));
            let from = graphics::mode_name(from);
            assert_eq!(
                gpu_mode_caption(&m),
                format!("{from} · Hybrid-Auto after restart")
            );
        }
    }

    #[test]
    fn custom_needs_the_full_power_adapter() {
        let mut m = demo::model(false);
        assert_eq!(custom_blocked(&m), None);
        m.settings.ac_full_power = Some(false);
        assert_eq!(
            custom_blocked(&m).as_deref(),
            Some(strings::NEEDS_FULL_ADAPTER())
        );
        // Unknown counts as not full power, like the service's own check.
        m.settings.ac_full_power = None;
        assert_eq!(
            custom_blocked(&m).as_deref(),
            Some(strings::NEEDS_FULL_ADAPTER())
        );
        // Already in Custom (armed on battery): it stays selected and selectable.
        m.settings.thermal_mode = Some(ThermalMode::Custom);
        assert_eq!(custom_blocked(&m), None);
        // Not offered at all: the segment's "not supported" tooltip says so instead.
        m.settings.thermal_mode = Some(ThermalMode::Balanced);
        m.caps.thermal_modes.retain(|&t| t != ThermalMode::Custom);
        assert_eq!(custom_blocked(&m), None);
        // Through lenovo-wmi-other the laptop's own adapter input counts, as for the service.
        m.caps.thermal_modes.push(ThermalMode::Custom);
        m.caps.mainline_custom = true;
        m.settings.ac_online = Some(true);
        assert_eq!(custom_blocked(&m), None);
        m.settings.ac_online = Some(false);
        assert_eq!(
            custom_blocked(&m).as_deref(),
            Some(strings::NEEDS_FULL_ADAPTER())
        );
        // The watchdog that left it holds it: why, as on the Performance page.
        m.settings.ac_online = Some(true);
        let warning = legion_control_core::ThermalWarning {
            sensor: "cpu".into(),
            celsius: 105.0,
            since_unix_s: 0,
            action: legion_control_core::WatchdogAction::LeftCustom,
        };
        m.settings.thermal_warning = Some(warning.clone());
        assert_eq!(
            custom_blocked(&m),
            Some(performance::warning_title(&warning))
        );
        // The fans' watchdog of the 82RG does not.
        m.settings.thermal_warning = Some(legion_control_core::ThermalWarning {
            action: legion_control_core::WatchdogAction::FullSpeed,
            ..warning
        });
        assert_eq!(custom_blocked(&m), None);
    }

    #[test]
    fn the_basic_notice_on_every_fake_laptop() {
        use legion_control_core::fake::{FakeLaptop, Model};
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let mut m = demo::model(false);
            m.device = crate::data::metrics::device_info(laptop.sysfs());
            let notice = basic_notice(&m, &[]);
            // Tested by users (the mainline list's fake laptop) is no Basic model either.
            let on_82rg = laptop.sysfs().machine_type().as_deref() == Some("82RG");
            let tested =
                (on_82rg && model != "82rg-rtx3060") || model.starts_with("mainline-tested");
            assert_eq!(notice.is_none(), tested, "{model}");
            let Some((machine_type, body)) = notice else {
                continue;
            };
            if model == "82rg-rtx3060" {
                assert!(
                    body.starts_with("Tested only with another graphics card"),
                    "{body}"
                );
            } else {
                assert_eq!(
                    body,
                    format!(
                        "This version has no test reports for the {machine_type}. Thermal modes, \
                         charging and keyboard settings use the standard Linux drivers. Fan \
                         control, power limits and GPU modes stay off."
                    )
                );
            }
            // Closed once for this machine type: gone.
            assert_eq!(basic_notice(&m, &[machine_type]), None, "{model}");
        }
        assert_eq!(
            basic_notice(&demo::model(false), &[]),
            None,
            "the demo is verified"
        );
    }

    /// Where another project confirmed the fan readings (the 83NN), the Fans tile shows the fans of
    /// the firmware, and the laptop stays a Basic one: its notice as on any untested model.
    #[test]
    fn confirmed_fan_readings_show_on_a_basic_laptop() {
        use legion_control_core::{
            fake::FakeLaptop,
            support::{Case, ModelStatus},
        };

        use crate::data::firmware_fans::FirmwareFan;
        let mut m = UiModel::of_sysfs(FakeLaptop::new("83nn-linux-7.2").sysfs());
        assert!(m.firmware_fans_offered());
        let support = m.device.support.as_ref().unwrap();
        assert_eq!(support.status, ModelStatus::Basic);
        assert_eq!(support.case(), Case::NotTested);
        let (machine_type, body) = basic_notice(&m, &[]).unwrap();
        assert_eq!(machine_type, "83NN");
        assert!(body.starts_with("This version has no test reports for the 83NN."));
        // Its owner's readings under load.
        let fan = |number, rpm| FirmwareFan {
            number,
            rpm: Some(rpm),
            max: Some(5300),
        };
        m.firmware_fans = Some(vec![fan(1, 2300), fan(2, 2500)]);
        let tile = firmware_tile(&m);
        let column = |number: u32, value: &str| (format!("Fan {number} · RPM"), value.to_owned());
        assert_eq!(tile.columns, [column(1, "2 300"), column(2, "2 500")]);
        assert!(!tile.missing);
        assert_eq!(tile.top_rpm, 5300.0);
        // The 83KY on Linux 6.17, before the kernel had those fans: the tile says that it has none.
        let mut m = UiModel::of_sysfs(FakeLaptop::new("83ky-linux-6.17").sysfs());
        assert!(m.firmware_fans_offered());
        assert_eq!(m.device.support.as_ref().unwrap().case(), Case::NotTested);
        m.firmware_fans = Some(Vec::new());
        assert!(firmware_tile(&m).missing);
    }

    /// The 83S0's second fan reads the first one's speed (sensors through LenovoLegionLinux): one
    /// column, also before the first reading and where there is none; two elsewhere.
    #[test]
    fn the_fans_tile_keeps_a_place_for_each_fan_of_the_entry() {
        use legion_control_core::{fake::FakeLaptop, paths};
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        laptop.put(paths::DMI_PRODUCT_NAME, "83S0\n");
        laptop.put(paths::DMI_BIOS_VERSION, "SUCN15WW\n");
        let mut m = UiModel::of_sysfs(laptop.sysfs());
        assert!(m.firmware_fans_offered());
        let column = || ("Fan 1 · RPM".to_owned(), "—".to_owned());
        assert_eq!(firmware_tile(&m).columns, [column()]);
        m.firmware_fans = Some(Vec::new());
        let tile = firmware_tile(&m);
        assert_eq!(tile.columns, [column()]);
        assert!(tile.missing);
        let n2 = UiModel::of_sysfs(FakeLaptop::new("lll-0.1.11-7.3-83n2").sysfs());
        assert_eq!(firmware_tile(&n2).columns.len(), 2);
    }

    /// The experimental fans 1 and 4 (the second reads the first one's speed): the tile keeps a
    /// place for each of them, as the kernel numbers them, before the first reading.
    #[test]
    fn the_fans_tile_keeps_the_numbers_of_the_experimental_fans() {
        use crate::data::firmware_fans::testing;
        let m = testing::turned_on(&testing::laptop(), testing::first_and_fourth());
        assert!(m.firmware_fans_offered() && m.other_fans_experimental());
        let column = |n: u32| (format!("Fan {n} · RPM"), "—".to_owned());
        assert_eq!(firmware_tile(&m).columns, [column(1), column(4)]);
    }

    /// The Fans tile where the owner of the machine type tested the fans of the firmware.
    #[test]
    fn the_fans_tile_shows_the_fans_of_the_firmware() {
        use legion_control_core::fake::FakeLaptop;

        use crate::data::firmware_fans::FirmwareFan;
        // The demo and the tested laptop: our kernel module's fans, as before.
        assert!(!demo::model(false).firmware_fans_offered());
        let tested = UiModel::of_sysfs(FakeLaptop::new("82rg").sysfs());
        assert!(!tested.firmware_fans_offered());

        let mut m = UiModel::of_sysfs(FakeLaptop::new("mainline-tested").sysfs());
        assert!(m.firmware_fans_offered());
        let column = |number: u32, value: &str| (format!("Fan {number} · RPM"), value.to_owned());
        // Before the first reading.
        let tile = firmware_tile(&m);
        assert_eq!(tile.columns, [column(1, "—"), column(2, "—")]);
        assert!(!tile.missing);
        assert_eq!(tile.top_rpm, 3000.0);

        let fan = |number, rpm, max| FirmwareFan { number, rpm, max };
        m.firmware_fans = Some(vec![
            fan(1, Some(2200), Some(5000)),
            fan(2, Some(2400), Some(5200)),
        ]);
        let tile = firmware_tile(&m);
        assert_eq!(tile.columns, [column(1, "2 200"), column(2, "2 400")]);
        assert_eq!(tile.top_rpm, 5200.0, "the higher top speed of the two");
        // A reading above the driver's top speed stays on the chart.
        m.history.firmware_fans[0].values.push_back(5600.0);
        assert_eq!(firmware_tile(&m).top_rpm, 5600.0);
        m.history.firmware_fans[0].values.clear();
        // Four fans (the 83RU has a `fan4`): the tile keeps the first two, and the top speed of
        // the others does not set the chart's.
        m.firmware_fans = Some(vec![
            fan(1, Some(2200), Some(5000)),
            fan(2, Some(2400), Some(5200)),
            fan(3, Some(1900), None),
            fan(4, Some(3100), Some(6000)),
        ]);
        let tile = firmware_tile(&m);
        assert_eq!(tile.columns, [column(1, "2 200"), column(2, "2 400")]);
        assert_eq!(tile.top_rpm, 5200.0);

        // One fan, whose reading failed and whose top speed is not known.
        m.firmware_fans = Some(vec![fan(1, None, None)]);
        let tile = firmware_tile(&m);
        assert_eq!(tile.columns, [column(1, "—")]);
        assert_eq!(tile.top_rpm, 3000.0);
        // The kernel reports none.
        m.firmware_fans = Some(Vec::new());
        let tile = firmware_tile(&m);
        assert!(tile.missing);
        assert_eq!(tile.columns, [column(1, "—"), column(2, "—")]);
        assert_eq!(
            strings::FIRMWARE_FANS_MISSING_TIP(),
            "Fan speeds come from the kernel’s lenovo-wmi-other driver (Linux 7.0 and newer), \
             which reports none on this laptop"
        );
    }

    #[test]
    fn extreme_and_custom_turned_on_elsewhere() {
        let mut m = demo::model(false);
        m.settings.thermal_mode = None;
        m.settings.extreme_active = true;
        assert_eq!(m.outside_mode(), Some(OutsideMode::Extreme));
        assert_eq!(
            thermal_hint(&m),
            "Extreme mode was turned on outside Legion Control. Choose another mode to leave it."
        );
        // Leaving it: nothing while the change is on its way.
        m.pending
            .push(Command::SetThermalMode(ThermalMode::Balanced));
        assert_eq!(m.outside_mode(), None);
        m.pending.clear();
        m.settings.extreme_active = false;
        m.settings.thermal_mode = Some(ThermalMode::Custom);
        assert_eq!(m.outside_mode(), None, "offered here");
        m.caps.thermal_modes.retain(|&x| x != ThermalMode::Custom);
        assert_eq!(m.outside_mode(), Some(OutsideMode::Custom));
        assert!(thermal_hint(&m).starts_with("Custom mode was turned on outside"));
        m.caps.thermal_modes.clear();
        assert_eq!(m.outside_mode(), None, "nothing known yet");
    }

    #[test]
    fn thermal_hint_shows_the_effective_mode() {
        let mut m = demo::model(false);
        assert!(thermal_hint(&m).starts_with(strings::mode_hint(ThermalMode::Performance)));
        m.settings.thermal_mode = Some(ThermalMode::Custom);
        m.settings.effective_thermal_mode = Some(ThermalMode::Balanced);
        assert!(thermal_hint(&m).starts_with("Running as Balanced right now"));
        // While a change is in flight the firmware's reading lags: no claim.
        m.pending.push(Command::SetThermalMode(ThermalMode::Quiet));
        assert!(thermal_hint(&m).starts_with(strings::mode_hint(ThermalMode::Quiet)));
        m.pending = vec![Command::SetThermalMode(ThermalMode::Custom)];
        assert!(thermal_hint(&m).starts_with(strings::PREPARING_CUSTOM()));
    }
}
