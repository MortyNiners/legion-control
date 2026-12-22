//! System page, built from the app's panels, rows, badges and compatibility list:
//!
//! * **This laptop**: model, machine type (with the hardware-profile verdict), serial number
//!   behind "Show" when the kernel lets a user read it, BIOS/EC, battery, CPU, GPUs, memory, panel
//!   and the software stack, with "Copy all" for bug reports (never the serial number).
//! * **Firmware updates**: updatable devices and available releases from fwupd, read-only, and a
//!   button for the system's own updater ([`updater`]), which installs them.
//! * **Sensors**: every hwmon temperature and fan, exportable to a text file.
//! * **Compatibility**: supported / unavailable / not on this model, with the reason, from
//!   the daemon's capabilities and the static model profile, and "Send my model's data…"
//!   ([`report`]) and "Test my laptop…" ([`firmware_test`]) on every Lenovo laptop.
//!
//! Live data is read off the main loop (sysfs on the GIO thread pool, fwupd through async GDBus).
//! Results are applied from the controller's change notifications, which the screenshot mode
//! freezes before it paints, so a late answer can never invalidate a captured frame.

mod compat;
mod demo;
pub mod firmware_test;
mod fwupd;
mod hardware;
pub mod module;
pub mod report;
mod sensors;
mod sensors_module;
mod strings;
mod updater;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use gtk::{gio, glib, pango::EllipsizeMode, prelude::*};
use legion_control_core::{
    Capabilities, DgpuPower, ids, lll,
    profile::HardwareProfile,
    read as core_read,
    support::{self, Case, Support as Tested},
};

/// "Experimental", also next to the experimental fan speeds on the Dashboard and the Performance
/// page.
pub(crate) use self::strings::ST_EXPERIMENTAL;
use self::{
    compat::Support,
    fwupd::{Report, Status},
    hardware::{GpuRole, HardwareInfo, Serial},
    sensors::{Channel, Chip, Kind, Reading},
    strings as s,
    updater::Updater,
};
use super::{Navigate, PageId, on_screen, page_box, scroller, title_block};
use crate::{
    data::{
        Controller, ExperimentalFans, SensorsUsed, ServiceStatus, UiModel, due,
        sensors_module::GPU_TEMP_CHANNEL,
    },
    i18n, strings as app,
    style::tokens,
    widgets::{
        common::{Badge, BadgeTone, Type, button, hbox, label, may_be_cut, vbox, wrapping},
        flex::{CrossAlign, FlexWrap, Justify},
        grid::AutoGrid,
        icon::Icon,
        spinner::Spinner,
    },
};

const FEEDBACK: Duration = Duration::from_millis(2500);

pub fn build(ctrl: &Controller, _navigate: Navigate) -> (gtk::ScrolledWindow, gtk::Box) {
    let page = page_box();
    page.append(&title_block(PageId::System));
    let view = SystemPage::new(ctrl, &page);
    let v = view.clone();
    ctrl.subscribe(move |m| v.update(m));
    view.start();
    let root = scroller(&page);
    let weak = Rc::downgrade(&view);
    on_screen(&root, move |shown| {
        if let Some(v) = weak.upgrade() {
            v.show(shown);
        }
    });
    match std::env::var(report::DIALOG_ENV).as_deref() {
        Ok(report::DIALOG_MODEL_REPORT) => show_preview(&root, ctrl, report::preview),
        Ok(firmware_test::DIALOG_FIRMWARE_TEST) => {
            show_preview(&root, ctrl, firmware_test::preview);
        }
        _ => {}
    }
    (root, page)
}

/// For screenshots (`LEGION_CONTROL_DEMO_DIALOG=model-report` or `=firmware-test`): lays the
/// dialog "Send my model's data" or "Test my laptop", made by `preview`, over the window content,
/// as the Graphics page does with its GPU dialog, once the controller has settled (the dialog holds
/// what the app knows by then) and before the window is shown.
fn show_preview(
    root: &gtk::ScrolledWindow,
    ctrl: &Controller,
    preview: fn(&Controller) -> gtk::Widget,
) {
    let (root, ctrl) = (root.downgrade(), ctrl.clone());
    glib::idle_add_local_once(move || {
        let Some(root) = root.upgrade() else { return };
        let visible = root
            .parent()
            .and_downcast::<gtk::Stack>()
            .is_some_and(|s| s.visible_child().as_ref() == Some(root.upcast_ref()));
        let overlay = root
            .ancestor(gtk::Overlay::static_type())
            .and_downcast::<gtk::Overlay>();
        let Some(overlay) = overlay.filter(|_| visible) else {
            return;
        };
        if let Some(split) = root
            .ancestor(adw::OverlaySplitView::static_type())
            .and_downcast::<adw::OverlaySplitView>()
        {
            split.set_show_sidebar(false);
        }
        let done = Rc::new(Cell::new(false));
        let add = {
            let ctrl = ctrl.clone();
            move || {
                if !done.get() && ctrl.is_settled() {
                    done.set(true);
                    overlay.add_overlay(&preview(&ctrl));
                }
            }
        };
        add();
        ctrl.subscribe(move |_| add());
    });
}

/// What the rows need from the controller's model besides the hardware facts.
#[derive(Clone, Debug, PartialEq)]
struct Context {
    service: ServiceStatus,
    dgpu: DgpuPower,
    fan_sensors: bool,
    /// The sensors of the LenovoLegionLinux module are read for the Dashboard and the Performance
    /// page (`UiModel::lll_sensors_read`).
    lll_sensors: bool,
    /// The read-only sensors module, where it is loaded or turned on.
    sensors_module: Option<sensors_module::State>,
}

impl Context {
    fn from_model(m: &UiModel) -> Self {
        Self {
            service: m.service.clone(),
            dgpu: m.gpu.power,
            fan_sensors: m.caps.fan_sensors,
            lll_sensors: m.lll_sensors_read().is_some(),
            sensors_module: sensors_module::state(m),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum FwState {
    Loading,
    Ready(Report),
    Failed(fwupd::Error),
}

/// Results that arrived from workers, applied at the next model notification.
#[derive(Default)]
struct Pending {
    hardware: Option<HardwareInfo>,
    firmware: Option<FwState>,
    sensors: Option<Vec<Chip>>,
    /// The system's firmware updater, if any.
    updater: Option<Option<Updater>>,
}

struct SystemPage {
    ctrl: Controller,
    demo: bool,
    info: Rc<InfoPanel>,
    firmware: FirmwarePanel,
    sensors: SensorsPanel,
    compat: CompatPanel,
    /// "Test my laptop", while it is open.
    firmware_test: firmware_test::Opener,
    pending: RefCell<Pending>,
    fw_started: Cell<bool>,
    fw_in_flight: Cell<bool>,
    sensors_in_flight: Cell<bool>,
    last_sensor_read: Cell<Option<Instant>>,
    dgpu: Cell<DgpuPower>,
    /// The kernel's firmware driver (`lenovo_wmi_other`) shows fan speeds: the Sensors card has them.
    firmware_fans: Cell<bool>,
    /// So does the LenovoLegionLinux module's `legion_hwmon`.
    lll_fans: Cell<bool>,
    /// The page can be seen: mapped, and its window not suspended (`pages::on_screen`).
    shown: Cell<bool>,
}

/// Whether the Sensors card is read again at a notification of the model: live, when it is due,
/// and only while the page can be seen. A minimised window stays mapped, and some of the devices
/// read there are firmware calls (`lenovo_wmi_other`, `legion_hwmon` on some models).
fn sensors_wanted(demo: bool, due: bool, shown: bool) -> bool {
    !demo && due && shown
}

impl SystemPage {
    fn new(ctrl: &Controller, page: &gtk::Box) -> Rc<Self> {
        let demo = ctrl.with_model(|m| m.demo);
        let info = InfoPanel::new();
        let firmware = FirmwarePanel::new();
        let sensors = SensorsPanel::new();
        let compat = CompatPanel::new();
        page.append(&info.root);
        page.append(&firmware.root);
        page.append(&sensors.root);
        page.append(&compat.root);

        let view = Rc::new(Self {
            ctrl: ctrl.clone(),
            demo,
            info,
            firmware,
            sensors,
            compat,
            firmware_test: firmware_test::Opener::default(),
            pending: RefCell::default(),
            fw_started: Cell::new(false),
            fw_in_flight: Cell::new(false),
            sensors_in_flight: Cell::new(false),
            last_sensor_read: Cell::new(None),
            dgpu: Cell::new(DgpuPower::Unknown),
            firmware_fans: Cell::new(false),
            lll_fans: Cell::new(false),
            shown: Cell::new(false),
        });

        let weak = Rc::downgrade(&view);
        view.firmware.check.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.firmware.show(&FwState::Loading);
                v.start_firmware_query();
            }
        });
        let c = ctrl.clone();
        view.compat
            .send
            .connect_clicked(move |b| report::present(b, &c));
        let (c, dialog) = (ctrl.clone(), view.firmware_test.clone());
        view.compat
            .test
            .connect_clicked(move |b| dialog.open(b, &c));
        let weak = Rc::downgrade(&view);
        view.sensors.export.connect_clicked(move |b| {
            if let Some(v) = weak.upgrade() {
                glib::spawn_future_local(v.export(b.clone()));
            }
        });
        view
    }

    /// Whether the page can be seen ([`build`] asks `pages::on_screen`). Fresh readings as soon as
    /// it can, and fwupd is asked on first view if it was not running at start-up (asking would
    /// start it).
    fn show(self: &Rc<Self>, shown: bool) {
        self.shown.set(shown);
        if shown && !self.demo {
            self.read_sensors();
            self.ctrl.ask_why_sensors_are_missing(true);
            if !self.fw_started.get() {
                self.start_firmware_query();
            }
        }
    }

    /// Demo: fixtures right away. Live: the first reads.
    fn start(self: &Rc<Self>) {
        if self.demo {
            let hw = self.ctrl.with_model(demo::hardware);
            self.firmware.set_bios(hw.bios_version.clone());
            self.info.set_hardware(hw);
            self.firmware.show(&FwState::Ready(demo::firmware()));
            self.firmware.set_updater(Some(Updater::Ubuntu));
            let chips = self.ctrl.with_model(demo::sensors);
            self.sensors.show(&chips, DgpuPower::Active);
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let hw = gio::spawn_blocking(hardware::read)
                .await
                .unwrap_or_default();
            if let Some(v) = weak.upgrade() {
                v.deliver(|p| p.hardware = Some(hw));
            }
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let found = gio::spawn_blocking(updater::find).await.unwrap_or(None);
            if let Some(v) = weak.upgrade() {
                v.deliver(|p| p.updater = Some(found));
            }
        });
        self.read_sensors();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if fwupd::is_running().await
                && let Some(v) = weak.upgrade()
                && !v.fw_started.get()
            {
                v.start_firmware_query();
            }
        });
    }

    /// Hands a worker's result to [`Self::update`], now rather than with the next sample.
    fn deliver(&self, f: impl FnOnce(&mut Pending)) {
        f(&mut self.pending.borrow_mut());
        self.ctrl.notify();
    }

    fn start_firmware_query(self: &Rc<Self>) {
        if self.demo {
            // Only reached from "Check again": a user action, so it may change the view now.
            self.firmware.show(&FwState::Ready(demo::firmware()));
            return;
        }
        if self.fw_in_flight.replace(true) {
            return;
        }
        self.fw_started.set(true);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let state = match fwupd::query().await {
                Ok(report) => FwState::Ready(report),
                Err(e) => FwState::Failed(e),
            };
            if let Some(v) = weak.upgrade() {
                v.fw_in_flight.set(false);
                v.deliver(|p| p.firmware = Some(state));
            }
        });
    }

    fn read_sensors(self: &Rc<Self>) {
        if self.demo || self.sensors_in_flight.replace(true) {
            return;
        }
        self.last_sensor_read.set(Some(Instant::now()));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let chips = gio::spawn_blocking(sensors::read_all)
                .await
                .unwrap_or_default();
            if let Some(v) = weak.upgrade() {
                v.sensors_in_flight.set(false);
                v.deliver(|p| p.sensors = Some(chips));
            }
        });
    }

    fn update(self: &Rc<Self>, m: &UiModel) {
        self.dgpu.set(m.gpu.power);
        let pending = std::mem::take(&mut *self.pending.borrow_mut());
        if let Some(found) = pending.updater {
            self.firmware.set_updater(found);
        }
        if let Some(hw) = pending.hardware {
            // Before the list is (re)drawn below, so the BIOS row gets the DMI version at once.
            self.firmware.set_bios(hw.bios_version.clone());
            self.info.set_hardware(hw);
        }
        if let Some(fw) = pending.firmware {
            self.firmware.show(&fw);
        }
        if let Some(chips) = pending.sensors {
            self.firmware_fans.set(sensors::firmware_fans(&chips));
            self.lll_fans.set(sensors::lll_fans(&chips));
            self.sensors.show(&chips, m.gpu.power);
        }

        self.sensors
            .caption
            .set_text(&s::sensors_sub(m.sensor_refresh));
        self.info.set_context(Context::from_model(m));
        if self.shown.get() {
            self.ctrl.ask_why_sensors_are_missing(false);
        }
        let lenovo = self.demo || self.info.is_lenovo();
        self.compat.send.set_visible(lenovo);
        self.compat.test.set_visible(lenovo);
        firmware_test::follow_service(&self.compat.test, m);
        self.firmware_test.update(m);
        if self.demo {
            let support = m.device.support.as_ref();
            self.compat.show(
                Some(&demo::capabilities(m)),
                Laptop {
                    profile: m.profile(),
                    machine_type: m.device.machine_type.as_deref(),
                    case: support.map(support::Support::case),
                    has_dgpu: true,
                    firmware_fans: false,
                    fans_confirmed: None,
                    lll_sensors: None,
                    experimental_fans: false,
                    sensors_module: m.sensors_used().unwrap_or_default(),
                },
            );
        } else {
            let known = m.service_known() || !m.caps.model.is_empty();
            let machine_type = self
                .info
                .machine_type()
                .or_else(|| machine_type_from_model(&m.caps.model));
            self.compat.show(
                known.then_some(&m.caps),
                Laptop {
                    profile: self.info.profile(),
                    machine_type: machine_type.as_deref(),
                    case: m.device.support.as_ref().map(support::Support::case),
                    has_dgpu: m.device.has_dgpu,
                    firmware_fans: self.firmware_fans.get(),
                    fans_confirmed: m
                        .device
                        .support
                        .as_ref()
                        .and_then(support::Support::fan_readings_confirmed),
                    // Only while the Sensors card finds that module's fans, as for the kernel's,
                    // and while they are read (not after a reload of the module).
                    lll_sensors: m.lll_sensors_read().filter(|_| self.lll_fans.get()),
                    experimental_fans: matches!(m.experimental_fans(), ExperimentalFans::On(_)),
                    sensors_module: m.sensors_used().unwrap_or_default(),
                },
            );
        }

        let due = due(self.last_sensor_read.get(), m.sensor_refresh);
        if sensors_wanted(self.demo, due, self.shown.get()) {
            self.read_sensors();
        }
    }

    async fn export(self: Rc<Self>, button: gtk::Button) {
        let now = glib::DateTime::now_local().ok();
        let day = now
            .as_ref()
            .and_then(|t| t.format("%Y-%m-%d").ok())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let dialog = gtk::FileDialog::builder()
            .title(s::EXPORT_TITLE())
            .initial_name(s::export_file_name(&day))
            .modal(true)
            .build();
        let parent = button.root().and_downcast::<gtk::Window>();
        let Ok(file) = dialog.save_future(parent.as_ref()).await else {
            return; // cancelled
        };
        button.set_sensitive(false);
        button.set_label(s::EXPORTING());
        let chips = if self.demo {
            self.ctrl.with_model(demo::sensors)
        } else {
            gio::spawn_blocking(sensors::read_all)
                .await
                .unwrap_or_default()
        };
        let when = now
            .as_ref()
            .and_then(|t| t.format("%Y-%m-%d %H:%M").ok())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let text = i18n::in_english(|| {
            let mut header = vec![s::export_title(env!("CARGO_PKG_VERSION"), &when)];
            header.extend(self.info.summary_lines());
            sensors::export_text(&header, &chips)
        });
        let result = file
            .replace_contents_future(
                text.into_bytes(),
                None,
                false,
                gio::FileCreateFlags::REPLACE_DESTINATION,
            )
            .await;
        button.set_sensitive(true);
        match result {
            Ok(_) => {
                button.set_tooltip_text(file.path().as_deref().and_then(|p| p.to_str()));
                flash(&button, s::EXPORTED(), s::EXPORT());
            }
            Err((_, e)) => {
                tracing::warn!("sensor export failed: {e}");
                button.set_tooltip_text(Some(&s::export_failed(e.message())));
                flash(&button, s::EXPORT_FAILED(), s::EXPORT());
            }
        }
    }
}

/// "82RG" from the daemon's "Legion 5 Pro 16ARH7H (82RG)", until the page's own read arrives.
fn machine_type_from_model(model: &str) -> Option<String> {
    let inner = model.trim().strip_suffix(')')?.rsplit_once('(')?.1.trim();
    (!inner.is_empty()).then(|| inner.to_owned())
}

/// Shows `text` on the button for a moment, then `restore`.
fn flash(button: &gtk::Button, text: &str, restore: &'static str) {
    button.set_label(text);
    let weak = button.downgrade();
    glib::timeout_add_local_once(FEEDBACK, move || {
        if let Some(b) = weak.upgrade() {
            b.set_label(restore);
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Shared pieces

fn panel(spacing: i32) -> gtk::Box {
    let p = vbox(spacing);
    p.add_css_class("panel");
    p
}

fn heading(text: &str, ty: Type) -> gtk::Label {
    let h = wrapping(text, ty);
    h.set_accessible_role(gtk::AccessibleRole::Heading);
    h
}

/// Panel header: title and caption on the start side, actions on the end side; wraps when narrow.
fn panel_header(title: &str, caption: &gtk::Label, actions: &[&gtk::Widget]) -> FlexWrap {
    let header = FlexWrap::new(tokens::SPACE_3)
        .justify(Justify::SpaceBetween)
        .align(CrossAlign::Center);
    let text = vbox(4);
    text.append(&heading(title, Type::Title));
    text.append(caption);
    header.push_flex(&text, Some(280), 1.0);
    if !actions.is_empty() {
        let bar = FlexWrap::new(tokens::SPACE_2);
        for a in actions {
            bar.push(*a);
        }
        header.push(&bar);
    }
    header
}

fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

// ---------------------------------------------------------------------------------------------
// This laptop

#[derive(Clone, Debug, PartialEq)]
enum Extra {
    None,
    Badge(String, BadgeTone),
    /// The serial number's Show/Hide button.
    Reveal,
    /// The value is an explanation rather than a value.
    Faint,
}

#[derive(Clone, Debug, PartialEq)]
struct KvRow {
    key: String,
    value: String,
    detail: Option<String>,
    mono: bool,
    extra: Extra,
}

fn kv(key: &str, value: impl Into<String>) -> KvRow {
    KvRow {
        key: key.to_owned(),
        value: value.into(),
        detail: None,
        mono: false,
        extra: Extra::None,
    }
}

impl KvRow {
    fn detail(mut self, detail: impl Into<String>) -> Self {
        let d = detail.into();
        self.detail = (!d.is_empty()).then_some(d);
        self
    }

    fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    fn extra(mut self, extra: Extra) -> Self {
        self.extra = extra;
        self
    }
}

struct Column {
    rows: gtk::Box,
    last: RefCell<Vec<KvRow>>,
}

struct InfoPanel {
    root: gtk::Box,
    copy: gtk::Button,
    columns: [Column; 3],
    hardware: RefCell<Option<HardwareInfo>>,
    context: RefCell<Option<Context>>,
    revealed: Cell<bool>,
}

impl InfoPanel {
    fn new() -> Rc<Self> {
        let root = panel(tokens::SPACE_4);
        let copy = button(s::COPY_ALL(), &[]);
        copy.set_tooltip_text(Some(s::COPY_ALL_TIP()));
        let header = FlexWrap::new(tokens::SPACE_3)
            .justify(Justify::SpaceBetween)
            .align(CrossAlign::Center);
        header.push(&heading(s::THIS_LAPTOP(), Type::Title));
        header.push(&copy);
        root.append(&header);

        let body = FlexWrap::new(tokens::SPACE_6).align(CrossAlign::Start);
        let make = |title: &str| {
            let col = vbox(tokens::SPACE_2);
            col.append(&heading(title, Type::Heading));
            let rows = vbox(0);
            rows.add_css_class("sys-kv-list");
            col.append(&rows);
            body.push_flex(&col, Some(260), 1.0);
            Column {
                rows,
                last: RefCell::default(),
            }
        };
        let columns = [
            make(s::GROUP_DEVICE()),
            make(s::GROUP_COMPONENTS()),
            make(s::GROUP_SOFTWARE()),
        ];
        root.append(&body);

        let info = Rc::new(Self {
            root,
            copy,
            columns,
            hardware: RefCell::default(),
            context: RefCell::default(),
            revealed: Cell::new(false),
        });
        let weak = Rc::downgrade(&info);
        info.copy.connect_clicked(move |b| {
            if let Some(info) = weak.upgrade() {
                b.clipboard().set_text(&i18n::in_english(|| info.report()));
                flash(b, s::COPIED(), s::COPY_ALL());
            }
        });
        info.render();
        info
    }

    fn machine_type(&self) -> Option<String> {
        self.hardware
            .borrow()
            .as_ref()
            .and_then(|h| h.machine_type.clone())
    }

    /// DMI names Lenovo as the maker.
    fn is_lenovo(&self) -> bool {
        let hardware = self.hardware.borrow();
        hardware
            .as_ref()
            .is_some_and(|h| h.vendor.as_deref() == Some(i18n::verbatim!("Lenovo")))
    }

    /// The hardware profile, where the project tested this configuration.
    fn profile(&self) -> Option<&'static HardwareProfile> {
        let hardware = self.hardware.borrow();
        hardware.as_ref()?.support.as_ref()?.profile
    }

    fn set_hardware(self: &Rc<Self>, hw: HardwareInfo) {
        self.hardware.replace(Some(hw));
        self.render();
    }

    fn set_context(self: &Rc<Self>, ctx: Context) {
        if self.context.borrow().as_ref() == Some(&ctx) {
            return;
        }
        self.context.replace(Some(ctx));
        self.render();
    }

    fn columns(&self, for_report: bool) -> [Vec<KvRow>; 3] {
        let hw = self.hardware.borrow();
        let ctx = self.context.borrow();
        build_rows(hw.as_ref(), ctx.as_ref(), self.revealed.get(), for_report)
    }

    fn render(self: &Rc<Self>) {
        let columns = self.columns(false);
        for (col, rows) in self.columns.iter().zip(columns) {
            if *col.last.borrow() == rows {
                continue;
            }
            clear(&col.rows);
            for row in &rows {
                col.rows.append(&self.row_widget(row));
            }
            col.last.replace(rows);
        }
    }

    fn row_widget(self: &Rc<Self>, row: &KvRow) -> gtk::Box {
        let b = vbox(2);
        b.add_css_class("sys-kv");
        b.append(&wrapping(&row.key, Type::Caption));
        let line = hbox(tokens::SPACE_2);
        let value = wrapping(&row.value, if row.mono { Type::Code } else { Type::Label });
        if row.mono {
            value.add_css_class("ink");
        }
        if row.extra == Extra::Faint {
            value.add_css_class("faint");
        }
        value.set_hexpand(row.extra == Extra::Reveal);
        line.append(&value);
        match &row.extra {
            Extra::Badge(text, tone) => {
                let badge = Badge::new(text, *tone);
                line.append(&badge.root);
            }
            Extra::Reveal => {
                let revealed = self.revealed.get();
                let toggle = button(
                    if revealed {
                        s::SERIAL_HIDE()
                    } else {
                        s::SERIAL_SHOW()
                    },
                    &["btn-q", "btn-s"],
                );
                toggle.set_tooltip_text(Some(s::SERIAL_SHOW_TIP()));
                let weak: Weak<Self> = Rc::downgrade(self);
                toggle.connect_clicked(move |_| {
                    if let Some(info) = weak.upgrade() {
                        info.revealed.set(!info.revealed.get());
                        // Rebuilding drops this button; do it after the handler returns.
                        glib::idle_add_local_once(move || info.render());
                    }
                });
                line.append(&toggle);
            }
            Extra::None | Extra::Faint => {}
        }
        b.append(&line);
        if let Some(detail) = &row.detail {
            b.append(&wrapping(detail, Type::Caption));
        }
        b
    }

    /// Plain-text report for "Copy all": every row except the serial number.
    fn report(&self) -> String {
        let mut out = s::report_title(env!("CARGO_PKG_VERSION"));
        out.push('\n');
        let titles = [
            s::GROUP_DEVICE(),
            s::GROUP_COMPONENTS(),
            s::GROUP_SOFTWARE(),
        ];
        for (title, rows) in titles.iter().zip(self.columns(true)) {
            out.push_str(&format!("\n{title}\n"));
            for row in rows {
                out.push_str(&format!("  {}: {}", row.key, row.value));
                if let Extra::Badge(text, _) = &row.extra {
                    out.push_str(&format!(" ({text})"));
                }
                if let Some(d) = &row.detail {
                    out.push_str(&format!(" · {d}"));
                }
                out.push('\n');
            }
        }
        out
    }

    /// A few identifying lines for the head of the sensor export.
    fn summary_lines(&self) -> Vec<String> {
        let wanted = [
            s::KEY_MODEL(),
            s::KEY_MACHINE_TYPE(),
            s::KEY_BIOS,
            s::KEY_KERNEL(),
        ];
        self.columns(true)
            .into_iter()
            .flatten()
            .filter(|r| wanted.contains(&r.key.as_str()))
            .map(|r| format!("{}: {}", r.key, r.value))
            .collect()
    }
}

fn build_rows(
    hw: Option<&HardwareInfo>,
    ctx: Option<&Context>,
    revealed: bool,
    for_report: bool,
) -> [Vec<KvRow>; 3] {
    let dash = || app::NO_VALUE.to_owned();
    let mut device = Vec::new();
    let mut components = Vec::new();
    let mut software = Vec::new();

    match hw {
        None => {
            device.push(kv(s::KEY_MODEL(), s::READING()).extra(Extra::Faint));
            components.push(kv(s::KEY_CPU(), s::READING()).extra(Extra::Faint));
        }
        Some(hw) => {
            device.push(kv(
                s::KEY_MODEL(),
                hw.model
                    .as_deref()
                    .map(|m| s::model_value(hw.vendor.as_deref(), m))
                    .unwrap_or_else(dash),
            ));
            if let Some(mt) = &hw.machine_type {
                let row = kv(s::KEY_MACHINE_TYPE(), mt).mono();
                let row = match hw.support.as_ref().map(Tested::case) {
                    Some(case) => row
                        .detail(app::case_detail(case, hw.bios_version.as_deref()))
                        .extra(Extra::Badge(app::case_badge(case).into(), case_tone(case))),
                    None => row,
                };
                device.push(row);
            }
            if !for_report {
                match &hw.serial {
                    Serial::Readable(serial) => device.push(
                        kv(
                            s::KEY_SERIAL(),
                            if revealed {
                                serial.as_str()
                            } else {
                                s::SERIAL_MASK
                            },
                        )
                        .mono()
                        .extra(Extra::Reveal),
                    ),
                    Serial::RootOnly => {
                        device.push(kv(s::KEY_SERIAL(), s::SERIAL_ROOT_ONLY()).extra(Extra::Faint))
                    }
                    Serial::Absent => {}
                }
            }
            if let Some(bios) = &hw.bios_version {
                let date = hw.bios_date.map(|(y, m, d)| s::date(y, m, d));
                device.push(kv(s::KEY_BIOS, bios).mono().detail(s::bios_detail(
                    date.as_deref(),
                    hw.bios_release.as_deref(),
                    hw.ec_release.as_deref(),
                )));
            }
            if let Some(b) = &hw.battery {
                let name = [b.vendor.as_deref(), b.model.as_deref()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                device.push(
                    kv(
                        s::KEY_BATTERY(),
                        if name.is_empty() { dash() } else { name },
                    )
                    .detail(s::battery_detail(
                        b.design_wh,
                        b.full_wh,
                        b.cycles,
                        b.technology.as_deref(),
                    )),
                );
            }

            if let Some(cpu) = &hw.cpu {
                // The profile's stock boost; amd-pstate's
                // cpuinfo_max_freq (5 169 MHz on 82RG) is a driver ceiling, not the CPU's boost.
                let profile = hw.support.as_ref().and_then(|s| s.profile);
                let (boost, bios_oc) = match profile {
                    Some(p) => (Some(p.cpu_max_boost_mhz), compat::bios_oc_boost_mhz(p)),
                    None => (cpu.max_mhz, None),
                };
                components.push(kv(s::KEY_CPU(), &cpu.name).detail(s::cpu_detail(
                    cpu.cores,
                    cpu.threads,
                    boost,
                    bios_oc,
                )));
            }
            for gpu in &hw.gpus {
                let state = match gpu.role {
                    GpuRole::Discrete => match ctx.map(|c| c.dgpu) {
                        Some(DgpuPower::Active) => Some(s::GPU_AWAKE()),
                        Some(DgpuPower::Suspended) => Some(s::GPU_SLEEPING()),
                        Some(DgpuPower::Off) => Some(s::GPU_OFF()),
                        _ => match gpu.runtime.as_deref() {
                            Some("active") => Some(s::GPU_AWAKE()),
                            Some("suspended") => Some(s::GPU_SLEEPING()),
                            _ => None,
                        },
                    },
                    GpuRole::Integrated => None,
                };
                let mut states: Vec<&str> = state.into_iter().collect();
                if gpu.drives_panel {
                    states.push(s::GPU_DRIVES_PANEL());
                }
                let key = match gpu.role {
                    GpuRole::Discrete => s::KEY_DGPU(),
                    GpuRole::Integrated => s::KEY_IGPU(),
                };
                let state = (!states.is_empty()).then(|| states.join(" · "));
                components.push(
                    kv(key, &gpu.name)
                        .detail(s::gpu_detail(gpu.driver.as_deref(), state.as_deref())),
                );
            }
            let gib = |b: u64| b as f64 / (1024.0 * 1024.0 * 1024.0);
            match (hw.memory_installed, hw.memory_usable) {
                (Some(installed), Some(usable)) if installed > usable => components.push(
                    kv(app::MEMORY(), app::gigabytes(gib(installed), 0))
                        .detail(s::memory_detail(gib(usable))),
                ),
                (Some(b), _) | (None, Some(b)) => {
                    components.push(kv(app::MEMORY(), app::gigabytes(gib(b), 0)))
                }
                (None, None) => {}
            }
            if let Some(p) = &hw.panel {
                components.push(
                    kv(
                        s::KEY_DISPLAY(),
                        s::display_value(p.diagonal_in, p.width, p.height, p.max_hz),
                    )
                    .detail(s::display_detail(p.name.as_deref(), &p.connector)),
                );
            }

            software.push(kv(s::KEY_OS(), hw.os.clone().unwrap_or_else(dash)).detail(
                s::desktop_detail(hw.desktop.as_deref(), hw.session.as_deref()),
            ));
            if let Some(k) = &hw.kernel {
                software.push(kv(s::KEY_KERNEL(), k).mono());
            }
        }
    }

    software.push(
        kv(app::APP_NAME, env!("CARGO_PKG_VERSION"))
            .mono()
            .detail(s::APP_DETAIL()),
    );
    let service = match ctx.map(|c| &c.service) {
        Some(ServiceStatus::Running { version }) => s::service_value(version.as_deref()),
        Some(ServiceStatus::NotRunning { .. }) => s::SERVICE_NOT_RUNNING().to_owned(),
        _ => s::SERVICE_CONNECTING().to_owned(),
    };
    software.push(kv(s::KEY_SERVICE(), service).detail(s::SERVICE_DETAIL()));
    let loaded = hw.is_some_and(|h| h.module_loaded) || ctx.is_some_and(|c| c.fan_sensors);
    // Loaded or not, it does not bind on a machine type it doesn't know.
    let not_for_this_model = hw
        .and_then(|h| h.support.as_ref())
        .is_some_and(|support| !support.module);
    let why = hw.and_then(|h| h.module_not_loaded.as_ref());
    software.push(
        kv(s::KEY_MODULE(), core_read::KERNEL_MODULE_NAME)
            .mono()
            .detail(if not_for_this_model {
                s::MODULE_NOT_USED().to_owned()
            } else if loaded {
                s::MODULE_LOADED().to_owned()
            } else {
                s::module_not_loaded(why, &module::FULL)
            }),
    );
    // The read-only sensors module, only while it is loaded or turned on, on a laptop it is for.
    if let Some(state) = ctx.and_then(|c| c.sensors_module.as_ref()) {
        software.push(
            kv(s::SENSORS_MODULE(), ids::SENSORS_MODULE)
                .mono()
                .detail(state.text()),
        );
    }
    // The LenovoLegionLinux module, while it is loaded: whether it works with this laptop, and what
    // that keeps off. Loaded alone it is only this line.
    let support = hw
        .and_then(|h| h.support.as_ref())
        .filter(|support| support.lll().loaded || support.lll().bound());
    if let Some(support) = support {
        let lll = support.lll();
        // Custom, the fan curve and the GPU modes are off because of it only where they could be
        // offered at all: elsewhere they are not tested, and the Compatibility list says so.
        let keeps_off = support.module || support.mainline_tested();
        let detail = if lll.holds_gamezone() && keeps_off {
            s::LLL_HOLDS_GAMEZONE()
        } else if lll.holds_gamezone() {
            s::LLL_HOLDS_GAMEZONE_ONLY()
        } else if !lll.bound() {
            s::LLL_IDLE()
        } else if keeps_off {
            s::LLL_BOUND()
        } else if ctx.is_some_and(|c| c.lll_sensors) {
            s::LLL_IN_USE_SENSORS()
        } else {
            s::LLL_IN_USE()
        };
        software.push(
            kv(i18n::verbatim!("LenovoLegionLinux"), lll::MODULE)
                .mono()
                .detail(detail),
        );
    }
    [device, components, software]
}

/// The badge's colour: only Verified is good news, and Basic is no fault (neutral).
fn case_tone(case: Case) -> BadgeTone {
    match case {
        Case::Verified => BadgeTone::Positive,
        Case::UserTested => BadgeTone::Accent,
        Case::GpuNotFound => BadgeTone::Warning,
        Case::OtherBios(_) | Case::OtherGpu | Case::NotTested => BadgeTone::Neutral,
    }
}

// ---------------------------------------------------------------------------------------------
// Firmware updates

struct FirmwarePanel {
    root: gtk::Box,
    caption: gtk::Label,
    check: gtk::Button,
    /// Opens the system's updater, once one is found.
    open: gtk::Button,
    /// `None` until it was looked for.
    updater: Rc<Cell<Option<Option<Updater>>>>,
    /// The terminal command, where there is none.
    command: FlexWrap,
    warning: gtk::Box,
    body: gtk::Box,
    footer: gtk::Label,
    last: RefCell<Option<FwState>>,
    /// DMI BIOS version, shown for the ESRT system firmware instead of fwupd's bare integer.
    bios: RefCell<Option<String>>,
}

impl FirmwarePanel {
    fn new() -> Self {
        let root = panel(tokens::SPACE_4);
        let caption = wrapping(s::FW_READ_ONLY(), Type::Caption);
        let check = button(s::CHECK_AGAIN(), &["btn-q"]);
        let open = button("", &[]);
        // The updater's name in a language such as Russian is long: two lines rather than a page
        // wider than a narrow window.
        if let Some(label) = open.child().and_downcast::<gtk::Label>() {
            label.set_wrap(true);
            open.add_css_class("wraps");
        }
        open.set_tooltip_text(Some(s::OPEN_UPDATER_TIP()));
        open.set_visible(false);
        let updater: Rc<Cell<Option<Option<Updater>>>> = Rc::default();
        let u = updater.clone();
        open.connect_clicked(move |b| {
            let Some(updater) = u.get().flatten() else {
                return;
            };
            if let Err(e) = updater.open() {
                tracing::warn!("could not open {updater:?}: {e}");
                flash(b, s::OPEN_UPDATER_FAILED(), s::open_updater(updater));
            }
        });
        root.append(&panel_header(
            app::SC_FIRMWARE(),
            &caption,
            &[check.upcast_ref(), open.upcast_ref()],
        ));

        let warning = hbox(tokens::SPACE_3);
        warning.add_css_class("banner");
        warning.add_css_class("warn");
        let icon = Icon::new("warning", 20);
        icon.set_valign(gtk::Align::Start);
        warning.append(&icon);
        let text = wrapping(s::FW_UPDATE_WARNING(), Type::Label);
        text.set_hexpand(true);
        warning.append(&text);
        warning.set_visible(false);
        root.append(&warning);

        let body = vbox(0);
        root.append(&body);
        let command = command_row();
        command.set_visible(false);
        root.append(&command);
        let footer = wrapping("", Type::Caption);
        footer.set_visible(false);
        root.append(&footer);

        let panel = Self {
            root,
            caption,
            check,
            open,
            updater,
            command,
            warning,
            body,
            footer,
            last: RefCell::default(),
            bios: RefCell::default(),
        };
        panel.show(&FwState::Loading);
        panel
    }

    fn set_updater(&self, updater: Option<Updater>) {
        self.updater.set(Some(updater));
        if let Some(updater) = updater {
            self.open.set_label(s::open_updater(updater));
        }
        self.open.set_visible(updater.is_some());
        self.show_command();
    }

    /// Without an updater, and only where fwupd is there to run it.
    fn show_command(&self) {
        let no_fwupd = *self.last.borrow() == Some(FwState::Failed(fwupd::Error::NotInstalled));
        self.command
            .set_visible(self.updater.get() == Some(None) && !no_fwupd);
    }

    fn set_bios(&self, bios: Option<String>) {
        if *self.bios.borrow() == bios {
            return;
        }
        self.bios.replace(bios);
        let state = self.last.borrow().clone();
        if let Some(state @ FwState::Ready(_)) = state {
            self.render(&state);
        }
    }

    fn show(&self, state: &FwState) {
        if self.last.borrow().as_ref() == Some(state) {
            return;
        }
        self.last.replace(Some(state.clone()));
        self.render(state);
        self.show_command();
    }

    fn render(&self, state: &FwState) {
        clear(&self.body);
        self.check.set_sensitive(*state != FwState::Loading);
        self.warning.set_visible(false);
        self.footer.set_visible(false);
        match state {
            FwState::Loading => {
                let row = hbox(tokens::SPACE_3);
                row.add_css_class("sys-fw-status");
                let spinner = Spinner::new(16);
                spinner.add_css_class("muted");
                row.append(&spinner);
                row.append(&wrapping(s::FW_CHECKING(), Type::Caption));
                self.body.append(&row);
                self.caption.set_text(s::FW_READ_ONLY());
            }
            FwState::Failed(e) => {
                let (title, body) = match e {
                    fwupd::Error::NotInstalled => {
                        (s::FW_NOT_INSTALLED(), s::FW_NOT_INSTALLED_BODY().to_owned())
                    }
                    fwupd::Error::Failed(msg) => (s::FW_FAILED(), msg.clone()),
                };
                let row = hbox(tokens::SPACE_3);
                row.add_css_class("sys-fw-status");
                let icon = Icon::new("circle-x", 16);
                icon.add_css_class("reason-icon");
                icon.set_valign(gtk::Align::Start);
                icon.set_margin_top(1);
                row.append(&icon);
                let text = vbox(2);
                text.set_hexpand(true);
                text.append(&wrapping(title, Type::Label));
                text.append(&wrapping(&body, Type::Caption));
                row.append(&text);
                self.body.append(&row);
                self.caption.set_text(s::FW_READ_ONLY());
            }
            FwState::Ready(report) => {
                let date = |t: u64| {
                    glib::DateTime::from_unix_local(t as i64).ok().map(|d| {
                        let (y, m, day) = d.ymd();
                        s::date(y, m as u32, day as u32)
                    })
                };
                let metadata = report.metadata_time.and_then(date);
                self.caption.set_text(&s::fw_caption(
                    report.daemon_version.as_deref(),
                    metadata.as_deref(),
                ));
                self.warning.set_visible(report.updates() > 0);
                if report.devices.is_empty() {
                    let empty = wrapping(s::FW_NO_DEVICES(), Type::Caption);
                    empty.add_css_class("sys-fw-status");
                    self.body.append(&empty);
                }
                let bios = self.bios.borrow();
                for device in &report.devices {
                    self.body
                        .append(&device_row(device, bios.as_deref(), &date));
                }
                let note = wrapping(s::FW_READ_ONLY(), Type::Caption);
                note.add_css_class("sys-fw-note");
                // The hairline above spans the list, not just the text.
                note.set_halign(gtk::Align::Fill);
                self.body.append(&note);
                self.footer.set_text(&s::fw_footer(
                    report.devices.len(),
                    report.updates(),
                    report.others,
                ));
                self.footer.set_visible(true);
            }
        }
    }
}

/// What to type where no updater is installed, to select or copy.
fn command_row() -> FlexWrap {
    let row = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
    let text = vbox(2);
    text.append(&wrapping(s::FW_COMMAND(), Type::Caption));
    let command = wrapping(updater::COMMAND, Type::Code);
    command.add_css_class("ink");
    command.set_selectable(true);
    text.append(&command);
    row.push_flex(&text, Some(240), 1.0);
    let copy = button(s::COPY(), &[]);
    copy.connect_clicked(|b| {
        b.clipboard().set_text(updater::COMMAND);
        flash(b, s::COPIED(), s::COPY());
    });
    row.push(&copy);
    row
}

fn fw_icon(device: &fwupd::Device) -> &'static str {
    match device.icon.as_deref() {
        Some("drive-harddisk" | "drive-harddisk-solidstate" | "media-flash") => "hard-drive",
        Some("video-display") => "monitor",
        Some("battery") => "battery",
        Some("input-keyboard") => "keyboard",
        Some("gpu") => "gpu-card",
        _ if device.name.to_lowercase().contains("ssd")
            || device.plugin.as_deref() == Some("nvme") =>
        {
            "hard-drive"
        }
        _ => "chip",
    }
}

/// `bios`: the DMI BIOS version, shown for the ESRT system firmware, whose fwupd version is a
/// bare integer ("1883717736") that means nothing next to the BIOS row above.
fn device_row(
    device: &fwupd::Device,
    bios: Option<&str>,
    date: &dyn Fn(u64) -> Option<String>,
) -> FlexWrap {
    let row = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
    row.add_css_class("sys-fw-row");

    let start = hbox(tokens::SPACE_3);
    let icon = Icon::new(fw_icon(device), 20);
    icon.add_css_class("muted");
    icon.set_valign(gtk::Align::Start);
    start.append(&icon);
    let text = vbox(0);
    text.set_hexpand(true);
    let name = wrapping(&device.name, Type::Label);
    text.append(&name);
    let available = matches!(device.status, Status::Available(_));
    let mut notes = Vec::new();
    if available && device.flags & fwupd::FLAG_REQUIRE_AC != 0 {
        notes.push(s::FW_NEEDS_AC());
    }
    if available && device.flags & fwupd::FLAG_NEEDS_REBOOT != 0 {
        notes.push(s::FW_NEEDS_REBOOT());
    }
    let caption = s::fw_device_caption(device.vendor.as_deref(), device.summary.as_deref(), &notes);
    if !caption.is_empty() {
        text.append(&wrapping(&caption, Type::Caption));
    }
    start.append(&text);
    row.push_flex(&start, Some(240), 1.0);

    let end = hbox(tokens::SPACE_3);
    let raw_system = device.is_system_firmware() && device.numeric_version;
    if let Some(v) = &device.version {
        let (shown, tip) = match bios {
            Some(b) if raw_system => (b.to_owned(), s::fw_raw_version_tip(v)),
            _ if device.numeric_version => (v.clone(), s::FW_NUMERIC_VERSION_TIP().to_owned()),
            _ => (v.clone(), v.clone()),
        };
        let version = label(&shown, Type::Code);
        version.add_css_class("muted");
        version.set_ellipsize(EllipsizeMode::Middle);
        version.set_max_width_chars(18);
        version.set_tooltip_text(Some(&tip));
        end.append(&version);
    }
    let badge = match &device.status {
        Status::UpToDate => Badge::new(s::FW_UP_TO_DATE(), BadgeTone::Positive),
        Status::Available(releases) => {
            let newest = &releases[0];
            // A new BIOS comes as another bare integer: the version is only in the tooltip.
            let text = if raw_system {
                s::FW_UPDATE_AVAILABLE().to_owned()
            } else {
                s::fw_available(&newest.version)
            };
            let b = Badge::new(&text, BadgeTone::Warning);
            let when = newest.created.and_then(date);
            b.root.set_tooltip_text(Some(&s::fw_release_tip(
                &newest.version,
                when.as_deref(),
                newest.summary.as_deref(),
            )));
            b
        }
        Status::NoReleases => {
            let b = Badge::new(s::FW_NO_RELEASES(), BadgeTone::Neutral);
            b.root.set_tooltip_text(Some(s::FW_NO_RELEASES_TIP()));
            b
        }
        Status::Unknown(msg) => {
            let b = Badge::new(s::FW_CANT_CHECK(), BadgeTone::Neutral);
            b.root.set_tooltip_text(Some(msg));
            b
        }
    };
    end.append(&badge.root);
    row.push(&end);
    row
}

// ---------------------------------------------------------------------------------------------
// Sensors

struct SensorCard {
    values: Vec<gtk::Label>,
}

/// Devices and their channels, in display order: the grid is rebuilt only when this changes.
type Layout = Vec<(String, Vec<(sensors::Kind, u32)>)>;

/// Why a channel of `chip` has no reading. The GPU's sleep says it for our full kernel module, and
/// of the sensors module only for the GPU's temperature, should the GPU fall asleep between the
/// look at it and the reading: a fan or the processor's temperature fails for another reason.
fn no_data_tip(chip: &Chip, ch: &Channel, dgpu: DgpuPower) -> &'static str {
    let of_the_gpu = chip.name == ids::HWMON_NAME
        || (chip.name == ids::SENSORS_MODULE
            && ch.kind == Kind::Temp
            && ch.index == GPU_TEMP_CHANNEL);
    if of_the_gpu && dgpu != DgpuPower::Active {
        s::GPU_SLEEPING_TIP()
    } else {
        s::NO_DATA_TIP()
    }
}

struct SensorsPanel {
    root: gtk::Box,
    caption: gtk::Label,
    export: gtk::Button,
    slot: gtk::Box,
    empty: gtk::Label,
    layout: RefCell<Layout>,
    cards: RefCell<HashMap<String, SensorCard>>,
}

impl SensorsPanel {
    fn new() -> Self {
        let root = panel(tokens::SPACE_4);
        let export = button(s::EXPORT(), &[]);
        let caption = wrapping("", Type::Caption);
        root.append(&panel_header(
            s::SENSORS(),
            &caption,
            &[export.upcast_ref()],
        ));
        let slot = vbox(0);
        root.append(&slot);
        let empty = label(s::READING(), Type::Caption);
        slot.append(&empty);
        root.append(&wrapping(s::SENSORS_FOOTER(), Type::Caption));
        Self {
            root,
            caption,
            export,
            slot,
            empty,
            layout: RefCell::default(),
            cards: RefCell::default(),
        }
    }

    fn show(&self, chips: &[Chip], dgpu: DgpuPower) {
        let visible: Vec<&Chip> = chips
            .iter()
            .filter(|c| c.table_channels().next().is_some())
            .collect();
        let layout: Layout = visible
            .iter()
            .map(|c| {
                (
                    c.key(),
                    c.table_channels().map(|ch| (ch.kind, ch.index)).collect(),
                )
            })
            .collect();
        if *self.layout.borrow() != layout {
            self.rebuild(&visible);
            self.layout.replace(layout);
        }
        let cards = self.cards.borrow();
        for chip in &visible {
            let Some(card) = cards.get(&chip.key()) else {
                continue;
            };
            for (value, ch) in card.values.iter().zip(chip.table_channels()) {
                let (text, tip) = match &ch.reading {
                    Reading::Value(v) => (s::value(ch.kind, *v), None),
                    Reading::NoData => {
                        (app::NO_VALUE.to_owned(), Some(no_data_tip(chip, ch, dgpu)))
                    }
                    Reading::Sleeping => (app::NO_VALUE.to_owned(), Some(s::SLEEPING_TIP())),
                };
                value.set_text(&text);
                value.set_tooltip_text(tip);
                if tip.is_some() {
                    value.add_css_class("faint");
                } else {
                    value.remove_css_class("faint");
                }
            }
        }
    }

    fn rebuild(&self, chips: &[&Chip]) {
        clear(&self.slot);
        let mut cards = self.cards.borrow_mut();
        cards.clear();
        if chips.is_empty() {
            self.empty.set_text(s::SENSORS_NONE());
            self.slot.append(&self.empty);
            return;
        }
        let grid = AutoGrid::new(240, tokens::SPACE_3);
        for chip in chips {
            let card = vbox(tokens::SPACE_2);
            card.add_css_class("card");
            card.add_css_class("sys-sensor-card");
            let head = vbox(0);
            let title = chip.description().unwrap_or_else(|| chip.name.clone());
            let title = wrapping(&title, Type::Label);
            head.append(&title);
            let id = label(&format!("{} · {}", chip.name, chip.node), Type::Code);
            id.add_css_class("muted");
            may_be_cut(&id, EllipsizeMode::End);
            head.append(&id);
            if let Some(note) = chip.read_every_note() {
                head.append(&wrapping(&note, Type::Caption));
            }
            card.append(&head);
            let rows = vbox(0);
            let mut values = Vec::new();
            for ch in chip.table_channels() {
                let row = hbox(tokens::SPACE_3);
                row.add_css_class("sys-sensor-row");
                let name = label(&ch.label(), Type::Caption);
                name.set_hexpand(true);
                may_be_cut(&name, EllipsizeMode::End);
                row.append(&name);
                let value = label("", Type::Label);
                value.add_css_class("numeric");
                value.set_halign(gtk::Align::End);
                value.set_xalign(1.0);
                let mut limits = Vec::new();
                if let Some(m) = ch.max {
                    limits.push(s::limit_max(&s::value(ch.kind, m)));
                }
                if let Some(c) = ch.crit {
                    limits.push(s::limit_critical(&s::value(ch.kind, c)));
                }
                if !limits.is_empty() {
                    row.set_tooltip_text(Some(&limits.join(" · ")));
                }
                row.append(&value);
                rows.append(&row);
                values.push(value);
            }
            card.append(&rows);
            grid.push(&card);
            cards.insert(chip.key(), SensorCard { values });
        }
        self.slot.append(&grid);
    }
}

// ---------------------------------------------------------------------------------------------
// Compatibility

/// One list in one panel, with the detected features above the ones known for the model: the two
/// sources stay apart without two unbalanced columns.
struct CompatPanel {
    root: gtk::Box,
    /// "Send my model's data…", once the laptop is known to be a Lenovo.
    send: gtk::Button,
    /// "Test my laptop…", as "Send my model's data…"; it works only while the service runs.
    test: gtk::Button,
    waiting: gtk::Label,
    groups: gtk::Box,
    detected: gtk::Box,
    model: gtk::Box,
    model_sub: gtk::Label,
    last: RefCell<Option<(Vec<compat::Row>, Vec<compat::Row>)>>,
}

impl CompatPanel {
    fn new() -> Self {
        let root = panel(tokens::SPACE_4);
        let caption = wrapping(s::COMPAT_SUB(), Type::Caption);
        let send = button(app::SEND_MODEL_DATA_DIALOG(), &[]);
        send.set_visible(false);
        let test = firmware_test::entry_button();
        test.set_visible(false);
        root.append(&panel_header(
            s::COMPAT(),
            &caption,
            &[send.upcast_ref(), test.upcast_ref()],
        ));
        let waiting = wrapping(s::COMPAT_WAITING(), Type::Caption);
        root.append(&waiting);

        let groups = vbox(tokens::SPACE_6);
        let group = |title: &str, sub: &gtk::Label| {
            let g = vbox(tokens::SPACE_2);
            g.add_css_class("sys-compat-group");
            let head = vbox(2);
            head.append(&heading(title, Type::Heading));
            head.append(sub);
            g.append(&head);
            let rows = vbox(0);
            rows.add_css_class("sys-compat-list");
            g.append(&rows);
            groups.append(&g);
            rows
        };
        let detected = group(
            s::COMPAT_DETECTED(),
            &wrapping(s::COMPAT_DETECTED_SUB(), Type::Caption),
        );
        let model_sub = wrapping("", Type::Caption);
        let model = group(s::COMPAT_MODEL(), &model_sub);
        groups.set_visible(false);
        root.append(&groups);
        Self {
            root,
            send,
            test,
            waiting,
            groups,
            detected,
            model,
            model_sub,
            last: RefCell::default(),
        }
    }

    fn show(&self, caps: Option<&Capabilities>, laptop: Laptop<'_>) {
        self.waiting.set_visible(caps.is_none());
        self.groups.set_visible(caps.is_some());
        let Some(caps) = caps else {
            return;
        };
        let rows = (
            compat::detected(
                caps,
                laptop.firmware_fans,
                laptop.fans_confirmed,
                laptop.lll_sensors,
                laptop.experimental_fans,
                laptop.sensors_module,
            ),
            compat::model(caps, laptop.profile, laptop.has_dgpu),
        );
        // A tested machine type whose graphics card is another one, or gone: what that means.
        let sub = match laptop.case {
            Some(case @ (support::Case::OtherGpu | support::Case::GpuNotFound)) => {
                app::case_detail(case, None)
            }
            _ => s::compat_model_sub(laptop.profile.and(laptop.machine_type)),
        };
        self.model_sub.set_text(&sub);
        if self.last.borrow().as_ref() == Some(&rows) {
            return;
        }
        for (container, list) in [(&self.detected, &rows.0), (&self.model, &rows.1)] {
            clear(container);
            for r in list {
                container.append(&compat_row(r));
            }
        }
        self.last.replace(Some(rows));
    }
}

/// What the Compatibility card needs to know of the laptop besides the capabilities.
struct Laptop<'a> {
    profile: Option<&'static HardwareProfile>,
    machine_type: Option<&'a str>,
    /// How far it was tested, once known.
    case: Option<support::Case>,
    has_dgpu: bool,
    /// The Sensors card shows fan speeds of the kernel's firmware driver.
    firmware_fans: bool,
    /// Another project or person confirmed those readings on this machine type.
    fans_confirmed: Option<&'static support::FanReadings>,
    /// The sensors of the LenovoLegionLinux module are read, as that project confirmed them.
    lll_sensors: Option<&'static support::LllSensors>,
    /// The user turned on the experimental fan speeds, and every gate holds.
    experimental_fans: bool,
    /// What the read-only sensors module gives.
    sensors_module: SensorsUsed,
}

fn compat_row(r: &compat::Row) -> gtk::Box {
    let row = hbox(10);
    row.add_css_class("sys-compat-row");
    let (icon, class) = match r.support {
        Support::Supported => ("check", "st-ok"),
        // Not tested: no fault, so neutral.
        Support::Unknown => ("warning", "muted"),
        // CPU overclock on in the BIOS: a caution (higher current limits in every mode).
        Support::EnabledInBios => ("warning", "st-wait"),
        // Shown, but not tested here: neutral, never the colour of a supported feature.
        Support::Experimental => ("check", "muted"),
        Support::NotOnModel | Support::Unavailable => ("circle-x", "st-bad"),
    };
    let icon = Icon::new(icon, 16);
    icon.add_css_class(class);
    icon.set_valign(gtk::Align::Start);
    icon.set_margin_top(1);
    row.append(&icon);
    let text = vbox(0);
    text.set_hexpand(true);
    let name = wrapping(r.feature, Type::Label);
    if matches!(r.support, Support::NotOnModel | Support::Unavailable) {
        name.add_css_class("sys-dim");
    }
    text.append(&name);
    if !r.reason.is_empty() {
        text.append(&wrapping(&r.reason, Type::Caption));
    }
    row.append(&text);
    let status = label(r.support.status(), Type::Caption);
    status.set_valign(gtk::Align::Start);
    status.set_margin_top(1);
    row.append(&status);
    // Screen readers get the verdict with the name, not just the icon colour.
    let parts = [r.feature, r.support.status(), &r.reason];
    let parts: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
    row.update_property(&[gtk::accessible::Property::Label(&parts.join(" · "))]);
    row
}

#[cfg(test)]
mod tests {
    use legion_control_core::fake::{FakeLaptop, Model};

    use super::*;

    /// The Sensors card is read again only while the page can be seen, not while its window is
    /// minimised (it stays mapped then), and never in the demo.
    #[test]
    fn the_sensors_are_read_only_while_the_page_can_be_seen() {
        assert!(sensors_wanted(false, true, true));
        assert!(!sensors_wanted(false, true, false), "minimised or hidden");
        assert!(!sensors_wanted(false, false, true), "not due");
        assert!(!sensors_wanted(true, true, true), "demo");
    }

    /// The "Machine type" row and the kernel module's row of every fake laptop.
    #[test]
    fn every_fake_laptop_says_how_far_it_was_tested() {
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let sysfs = laptop.sysfs();
            let on_82rg = sysfs.machine_type().as_deref() == Some("82RG");
            let hw = HardwareInfo {
                machine_type: sysfs.machine_type(),
                bios_version: core_read::read_trimmed(
                    &sysfs.path(legion_control_core::paths::DMI_BIOS_VERSION),
                ),
                module_loaded: on_82rg,
                support: Some(sysfs.support()),
                ..HardwareInfo::default()
            };
            let [device, _, software] = build_rows(Some(&hw), None, false, false);
            let row = device
                .iter()
                .find(|r| r.key == s::KEY_MACHINE_TYPE())
                .unwrap();
            let (badge, tone) = match &row.extra {
                Extra::Badge(text, tone) => (text.as_str(), *tone),
                other => panic!("{model}: {other:?}"),
            };
            let detail = row.detail.as_deref().unwrap();
            let (want, want_tone, starts) = match model.as_str() {
                // The LenovoLegionLinux module changes no badge either.
                "82rg" | "lll-0.0.20-7.0-unbound" | "lll-0.1.11-7.0" => (
                    "Verified",
                    BadgeTone::Positive,
                    "Tested by the project with BIOS JUCN68WW",
                ),
                "82rg-other-bios" => (
                    "Other BIOS",
                    BadgeTone::Neutral,
                    "Tested with BIOS JUCN68WW. With JUCN99WW, Custom mode stays off.",
                ),
                "82rg-rtx3060" => (
                    "Basic functions",
                    BadgeTone::Neutral,
                    "Tested only with another graphics card.",
                ),
                "82rg-gpu-missing" => (
                    "GPU not found",
                    BadgeTone::Warning,
                    "The NVIDIA graphics card can’t be found right now.",
                ),
                "mainline-tested" | "mainline-tested-6.17" => (
                    "Tested by users",
                    BadgeTone::Accent,
                    "Users reported that thermal and charging modes work",
                ),
                // The 83NN and the 83KY too: fan readings that others confirmed change no badge.
                _ => (
                    "Basic functions",
                    BadgeTone::Neutral,
                    "Not tested yet. Legion Control uses only the standard Linux drivers here.",
                ),
            };
            assert_eq!((badge, tone), (want, want_tone), "{model}");
            assert!(detail.starts_with(starts), "{model}: {detail}");
            let module = software.iter().find(|r| r.key == s::KEY_MODULE()).unwrap();
            let want = if on_82rg {
                s::MODULE_LOADED()
            } else {
                s::MODULE_NOT_USED()
            };
            assert_eq!(module.detail.as_deref(), Some(want), "{model}");
            // The LenovoLegionLinux module, while it is loaded: whether it is in use, and what that
            // keeps off: on the 82RG Custom, the fan curve and the GPU modes; on an untested model
            // nothing that was offered (those are not tested there), but its sensors are read where
            // they may be.
            let lll = |ctx: Option<&Context>| {
                let [_, _, software] = build_rows(Some(&hw), ctx, false, false);
                let row = software.iter().find(|r| r.key == "LenovoLegionLinux")?;
                Some((row.value.clone(), row.detail.clone()?))
            };
            let want = match model.as_str() {
                "lll-0.0.20-7.0-unbound" => Some(s::LLL_IDLE()),
                "lll-0.1.11-7.0" => Some(s::LLL_HOLDS_GAMEZONE()),
                "lll-0.0.20-6.18" | "lll-0.1.11-7.3-83n2" => Some(s::LLL_IN_USE()),
                _ => None,
            };
            let want = want.map(|w| ("legion_laptop".to_owned(), w.to_owned()));
            assert_eq!(lll(None), want, "{model}");
            let mut m = UiModel::of_sysfs(sysfs);
            let ctx = Context::from_model(&m);
            let read = match model.as_str() {
                "lll-0.1.11-7.3-83n2" => Some(s::LLL_IN_USE_SENSORS()),
                _ => want.as_ref().map(|(_, w)| w.as_str()),
            };
            let read = read.map(|w| ("legion_laptop".to_owned(), w.to_owned()));
            assert_eq!(lll(Some(&ctx)), read, "{model}");
            // The module loaded again after the service's start: its sensors are not read, and
            // the row does not say they are.
            m.lll_reloaded = true;
            let ctx = Context::from_model(&m);
            assert!(!ctx.lll_sensors, "{model}");
            assert_eq!(lll(Some(&ctx)), want, "{model}");
        }
    }

    /// A reading that failed is not blamed on the sleeping GPU unless it is the GPU's: of the
    /// sensors module only its temperature. Our full kernel module's keep the text they have.
    #[test]
    fn a_failed_reading_blames_the_gpu_only_for_its_own() {
        use crate::data::sensors_module::testing::MODEL;
        let laptop = FakeLaptop::new(MODEL);
        let failing = ["fan1", "fan2", "temp1", "temp2"].map(|channel| (channel, ""));
        laptop.bind_sensors_module(&failing);
        let read = |laptop: &FakeLaptop| {
            let chips = sensors::read_all_at(laptop.sysfs(), &mut core_read::read_trimmed);
            let ours = |chip: &Chip| chip.name == ids::SENSORS_MODULE;
            chips.into_iter().find(ours).unwrap()
        };
        let tips = |chip: &Chip, dgpu| -> Vec<(String, Option<&'static str>)> {
            let tip =
                |ch: &Channel| (ch.reading == Reading::NoData).then(|| no_data_tip(chip, ch, dgpu));
            chip.channels
                .iter()
                .map(|ch| (ch.label(), tip(ch)))
                .collect()
        };
        let row = |label: &str, tip| (label.to_owned(), tip);
        let failed = Some(s::NO_DATA_TIP());
        // Asleep before the look: the GPU's temperature is not even asked for.
        assert_eq!(
            tips(&read(&laptop), DgpuPower::Suspended),
            [
                row("EC CPU", failed),
                row("EC GPU", None),
                row("Fan 1", failed),
                row("Fan 2", failed),
            ]
        );
        // Asked for while it was awake; asleep by now.
        laptop.put(crate::data::sensors_module::testing::GPU, "active\n");
        let chip = read(&laptop);
        for (dgpu, gpu) in [
            (DgpuPower::Suspended, s::GPU_SLEEPING_TIP()),
            (DgpuPower::Active, s::NO_DATA_TIP()),
        ] {
            assert_eq!(
                tips(&chip, dgpu),
                [
                    row("EC CPU", failed),
                    row("EC GPU", Some(gpu)),
                    row("Fan 1", failed),
                    row("Fan 2", failed),
                ]
            );
        }
        // On the 82RG as before.
        let full = Chip {
            name: ids::HWMON_NAME.to_owned(),
            ..chip
        };
        let all = |dgpu| tips(&full, dgpu).into_iter().map(|(_, tip)| tip.unwrap());
        assert!(all(DgpuPower::Suspended).all(|tip| tip == s::GPU_SLEEPING_TIP()));
        assert!(all(DgpuPower::Active).all(|tip| tip == s::NO_DATA_TIP()));
    }

    /// The sensors module's row: only while it is loaded or turned on, never on the 82RG, whose list
    /// stays as it was.
    #[test]
    fn the_sensors_module_row_only_where_there_is_something_to_say() {
        use crate::data::sensors_module::testing::G1;
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let hw = HardwareInfo {
                support: Some(laptop.sysfs().support()),
                ..HardwareInfo::default()
            };
            let rows = |laptop: &FakeLaptop| {
                let ctx = Context::from_model(&UiModel::of_sysfs(laptop.sysfs()));
                build_rows(Some(&hw), Some(&ctx), false, false)
            };
            let before = rows(&laptop);
            let row = |rows: &[Vec<KvRow>; 3]| {
                let mut rows = rows[2].iter();
                rows.find(|r| r.key == s::SENSORS_MODULE()).cloned()
            };
            assert_eq!(row(&before), None, "{model}");
            laptop.bind_sensors_module(&G1);
            let after = rows(&laptop);
            if hw.support.as_ref().unwrap().module {
                assert_eq!(after, before, "{model}");
            } else {
                let row = row(&after).unwrap();
                assert_eq!(row.value, "legion_control_sensors");
                assert!(row.detail.is_some(), "{model}");
            }
        }
    }

    /// The LenovoLegionLinux row names Custom, the fan curve and the GPU modes only where its
    /// module keeps them off: on our module's machine types, not where they are untested anyway.
    #[test]
    fn the_lenovo_legion_linux_row_says_what_it_keeps_off() {
        let row = |laptop: &FakeLaptop| {
            let hw = HardwareInfo {
                support: Some(laptop.sysfs().support()),
                ..HardwareInfo::default()
            };
            let [_, _, software] = build_rows(Some(&hw), None, false, false);
            let row = software.iter().find(|r| r.key == "LenovoLegionLinux");
            row.and_then(|r| r.detail.clone())
        };
        // The 82RG with the module bound, GameZone left to the kernel.
        let laptop = FakeLaptop::new("82rg");
        assert_eq!(row(&laptop), None);
        laptop.bind_lll();
        assert_eq!(row(&laptop).as_deref(), Some(s::LLL_BOUND()));
        // An untested model whose GameZone it holds: only that.
        let laptop = FakeLaptop::new("lll-0.1.11-7.3-83n2");
        let device = "/sys/bus/wmi/devices/887B54E3-DDDC-4B2C-8B88-68A26A8835D0/driver";
        laptop.remove(device);
        std::os::unix::fs::symlink("../../drivers/legion_wmi", laptop.sysfs().path(device))
            .unwrap();
        assert_eq!(row(&laptop).as_deref(), Some(s::LLL_HOLDS_GAMEZONE_ONLY()));
        assert_eq!(
            s::LLL_IN_USE_SENSORS(),
            "In use · its sensors are read on the Dashboard and the Performance & cooling page"
        );
    }

    /// Without the module, the 82RG says what keeps it away and what to do; a model that does
    /// not use it says only that.
    #[test]
    fn the_kernel_module_row_says_why_it_is_not_loaded() {
        use module::NotLoaded;
        let detail = |model: &str, why: Option<NotLoaded>| {
            let laptop = FakeLaptop::new(model);
            let hw = HardwareInfo {
                module_not_loaded: why,
                support: Some(laptop.sysfs().support()),
                ..HardwareInfo::default()
            };
            let [_, _, software] = build_rows(Some(&hw), None, false, false);
            let row = software.iter().find(|r| r.key == s::KEY_MODULE()).unwrap();
            row.detail.clone().unwrap()
        };
        let cases = [
            (None, "Not loaded · fan speeds are unavailable"),
            (
                Some(NotLoaded::NotInstalled),
                "Not loaded · fan speeds are unavailable",
            ),
            (
                Some(NotLoaded::NotBuilt {
                    kernel: "7.0.0-48-generic".into(),
                    package: "linux-headers-7.0.0-48-generic".into(),
                }),
                "Not loaded · it isn’t built for Linux 7.0.0-48-generic: install \
                 linux-headers-7.0.0-48-generic, then restart the laptop",
            ),
            (
                Some(NotLoaded::BuildFailed {
                    kernel: "7.0.0-48-generic".into(),
                    version: "0.1.0".into(),
                    log: "/var/lib/dkms/legion-control-wmi/0.1.0/build/make.log".into(),
                }),
                "Not loaded · DKMS couldn’t build it for Linux 7.0.0-48-generic: please report it \
                 with /var/lib/dkms/legion-control-wmi/0.1.0/build/make.log. To try again, run \
                 sudo dkms install legion-control-wmi/0.1.0 -k 7.0.0-48-generic, then restart the \
                 laptop",
            ),
            (
                Some(NotLoaded::KeyPending),
                "Not loaded · Secure Boot loads it once its key is enrolled: restart, choose “Enroll \
                 MOK” in the blue screen and type the password you chose when installing",
            ),
            (
                Some(NotLoaded::KeyNotEnrolled {
                    command: "sudo update-secureboot-policy --enroll-key",
                }),
                "Not loaded · Secure Boot loads it only once its key is enrolled: run sudo \
                 update-secureboot-policy --enroll-key, choose a password, restart, then choose \
                 “Enroll MOK” in the blue screen and type that password",
            ),
            (
                Some(NotLoaded::SecureBoot),
                "Not loaded · Secure Boot loads it only once the key it is signed with is enrolled",
            ),
            (
                Some(NotLoaded::Installed),
                "Not loaded · it loads at the next start, or now with sudo modprobe \
                 legion_control_wmi && sudo systemctl restart legion-controld",
            ),
        ];
        for (why, want) in cases {
            assert_eq!(detail("82rg", why.clone()), want, "{why:?}");
            assert_eq!(detail("82wm-linux-7.3", why), s::MODULE_NOT_USED());
        }
    }
}
