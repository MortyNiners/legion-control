//! "Test my laptop": the dialog of the firmware test. The system service reads the laptop's
//! firmware tables (`GetFirmwareTest`, [`legion_control_core::fwtest`]) and the dialog shows, in
//! plain words, how the code of each function the app could use compares with the versions the app
//! knows. The dialog reads no table itself, and neither it nor the service calls anything in the
//! firmware.
//!
//! Nothing is asked before the user presses "Run the test": that press is the consent. The one
//! exception is a choice the user made earlier: where the experimental fan speeds were turned on for
//! this machine type and BIOS, the app asks for the test at the start to check them again
//! (`Controller::test_for_fans`). The answer stays for the session ([`FirmwareTestRun`]), so a later opening shows it at once. "Send the
//! result…" shows the report ([`firmware_report`]) with Copy, Save… and Open GitHub, as "Send my
//! model's data" does ([`super::report`]): nothing is sent, the user posts it.
//!
//! Opened from the Compatibility card of the System page, on every Lenovo laptop, and from the
//! Dashboard's notice on laptops the app was not tested on; both buttons work only while the
//! service runs ([`follow_service`]). The page that opened it forwards every change of the model
//! ([`Opener`]).
//!
//! On a model the project tested with its own kernel module, a line above the results says that the
//! app supports it already ([`tested_note`]): its rows that differ are no cause for alarm.
//!
//! Under the results, the switch "Show experimental fan speeds" turns on the fan speeds of
//! `lenovo-wmi-other` for this machine type, where the test recognised the code of every fan call
//! and nothing else shows fan speeds ([`ExperimentalFans`]); otherwise it says why it can't be
//! turned on, or is not there at all. The choice is stored with the BIOS and that code, and goes off
//! by itself when either changes.
//!
//! Below it, on a laptop the read-only sensors module is for, what that module shows or could show
//! here, with the command that turns it on or off ([`sensors_module::section`]). Where that module is
//! turned on or loaded, the result says so too ([`sensors_seen`]), and the text above names it.
//!
//! The screenshot mode has no dialog host, so [`preview`] puts the same content on a dimmed stage
//! (`LEGION_CONTROL_DEMO_DIALOG=firmware-test` with `--screenshot system`), in the demo with the
//! reference laptop's result.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use adw::prelude::*;
use gtk::{gio, glib};
use legion_control_core::{
    FirmwareFunction, FirmwareTest, Verdict,
    firmware_report::{self, FirmwareReport},
    read::Sysfs,
    support::Case,
};

use super::{demo, report, sensors_module, strings as s};
use crate::{
    data::{Command, Controller, ExperimentalFans, FirmwareTestRun, UiModel},
    strings as app,
    widgets::{
        common::{Type, button, hbox, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
        icon::Icon,
        spinner::Spinner,
        toggle::Toggle,
    },
};

const WIDTH: i32 = 640;
/// The results scroll beyond this height: about eight and a half rows, so that the first rows of
/// the catalogue, the display overdrive included, show without scrolling, and the cut row shows
/// that more follow. A smaller window gives less.
const RESULTS_HEIGHT: i32 = 468;
/// With the section of the sensors module below them they do not get lower than this, about one and
/// a half rows (the cut row shows that more follow); then the whole text of the dialog scrolls. Not
/// more, so that at 540 px (a 1080p screen at 200%) that section still begins in sight.
const RESULTS_MIN_HEIGHT: i32 = 84;
/// The report's text scrolls inside this height, as in "Send my model's data".
const REPORT_HEIGHT: i32 = 300;
/// The issue form in the repository (`.github/ISSUE_TEMPLATE/firmware-test.yml`).
const ISSUE_TEMPLATE: &str = "firmware-test.yml";
/// Shows the dialog over the System page in a screenshot (with [`report::DIALOG_ENV`]).
pub const DIALOG_FIRMWARE_TEST: &str = "firmware-test";

/// The button "Test my laptop…" of a page.
pub fn entry_button() -> gtk::Button {
    button(app::TEST_MY_LAPTOP_BUTTON(), &[])
}

/// The button works only while the service runs; otherwise its tooltip says that it is needed.
pub fn follow_service(button: &gtk::Button, m: &UiModel) {
    let (usable, tooltip) = entry_state(m);
    button.set_sensitive(usable);
    button.set_tooltip_text(tooltip);
}

/// Whether the button "Test my laptop…" works, and its tooltip.
fn entry_state(m: &UiModel) -> (bool, Option<&'static str>) {
    let usable = m.can_change();
    (usable, (!usable).then(s::FWTEST_NEEDS_SERVICE))
}

/// The dialog of one page, while it is open. The page forwards every change of the model to
/// [`Opener::update`].
#[derive(Clone, Default)]
pub struct Opener(Rc<RefCell<Option<Rc<View>>>>);

impl Opener {
    /// Opens the modal dialog over the window that contains `parent`.
    pub fn open(&self, parent: &impl IsA<gtk::Widget>, ctrl: &Controller) {
        let dialog = adw::Dialog::builder()
            .title(s::TEST_MY_LAPTOP())
            .content_width(WIDTH)
            .build();
        dialog.add_css_class("sys-report-dialog");
        let view = View::new(ctrl);
        dialog.set_child(Some(&view.root));
        // A click beside the dialog does not close it at every width: a button does.
        for close in [&view.close, &view.report.close] {
            let weak = dialog.downgrade();
            close.connect_clicked(move |_| {
                if let Some(dialog) = weak.upgrade() {
                    dialog.close();
                }
            });
        }
        // The slot may hold a newer dialog by the time this one's close animation ends: only this
        // dialog's own view is taken out.
        let slot = self.0.clone();
        let own = Rc::downgrade(&view);
        dialog.connect_closed(move |_| {
            let mine = matches!(
                (slot.borrow().as_ref(), own.upgrade()),
                (Some(held), Some(own)) if Rc::ptr_eq(held, &own)
            );
            if mine {
                slot.replace(None);
            }
        });
        ctrl.ask_why_sensors_are_missing(true);
        ctrl.with_model(|m| view.update(m));
        // The primary button: "Run the test", or "Send the result…" once there is one.
        let done = matches!(view.drawn.borrow().as_ref(), Some(Stage::Done(_)));
        dialog.set_focus(Some(if done { &view.send } else { &view.run }));
        self.0.replace(Some(view));
        dialog.present(Some(parent));
    }

    pub fn update(&self, m: &UiModel) {
        let view = self.0.borrow().clone();
        if let Some(view) = view {
            view.update(m);
        }
    }
}

/// The dialog on a dimmed full-size stage, for screenshots (see the module docs): in the demo with
/// the reference laptop's result, else as the dialog would open now.
pub fn preview(ctrl: &Controller) -> gtk::Widget {
    let stage = vbox(0);
    stage.add_css_class("sys-report-stage");
    let view = View::new(ctrl);
    view.root.add_css_class("sys-report-card");
    view.root.add_css_class("shadow-pop");
    if view.demo {
        let mut m = ctrl.with_model(UiModel::clone);
        m.firmware_test = FirmwareTestRun::Done(Arc::new(demo::firmware_test(&m)));
        view.update(&m);
    } else {
        ctrl.with_model(|m| view.update(m));
    }
    let clamp = adw::Clamp::builder()
        .maximum_size(WIDTH)
        .tightening_threshold(WIDTH)
        .child(&view.root)
        .valign(gtk::Align::Center)
        .vexpand(true)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(16)
        .margin_end(16)
        .build();
    stage.append(&clamp);
    stage.upcast()
}

/// What the dialog shows.
#[derive(Clone, Debug, PartialEq)]
enum Stage {
    /// "Run the test", not pressed yet (or pressed and failed, see [`Self::Failed`]).
    Ready,
    /// The service does not run.
    NeedsService,
    Running,
    /// The service is older than the test.
    TooOld,
    /// The service gave no answer; it may be tried again.
    Failed,
    Done(Arc<FirmwareTest>),
}

/// The stage of the dialog. A result stays shown while the service is away: it was made already.
fn stage(m: &UiModel) -> Stage {
    match &m.firmware_test {
        FirmwareTestRun::Done(test) => Stage::Done(test.clone()),
        _ if !m.can_change() => Stage::NeedsService,
        FirmwareTestRun::Running => Stage::Running,
        FirmwareTestRun::ServiceTooOld => Stage::TooOld,
        FirmwareTestRun::Failed(_) => Stage::Failed,
        FirmwareTestRun::NotRun => Stage::Ready,
    }
}

impl Stage {
    /// The line beside "Run the test".
    fn note(&self) -> Option<&'static str> {
        match self {
            Self::NeedsService => Some(s::FWTEST_NEEDS_SERVICE()),
            Self::Running => Some(s::FWTEST_RUNNING()),
            Self::TooOld => Some(s::FWTEST_SERVICE_TOO_OLD()),
            Self::Failed => Some(s::FWTEST_FAILED()),
            Self::Ready | Self::Done(_) => None,
        }
    }

    fn can_run(&self) -> bool {
        matches!(self, Self::Ready | Self::Failed)
    }
}

/// A verdict as the dialog words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Recognised,
    Avoid,
    Different,
    Missing,
    Unreadable,
    NotFirmware,
}

impl Shown {
    fn of(verdict: Verdict) -> Self {
        match verdict {
            Verdict::Recognised => Self::Recognised,
            Verdict::KnownAvoid => Self::Avoid,
            // Similar passes the property check, but is no version the app knows: to the user,
            // the same.
            Verdict::Similar | Verdict::Different => Self::Different,
            Verdict::Missing => Self::Missing,
            Verdict::NotApplicable => Self::NotFirmware,
            Verdict::Unparsed | Verdict::Ambiguous | Verdict::Unreadable | Verdict::Unknown => {
                Self::Unreadable
            }
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::Recognised => s::V_RECOGNISED(),
            Self::Avoid => s::V_AVOID(),
            Self::Different => s::V_DIFFERENT(),
            Self::Missing => s::V_MISSING(),
            Self::Unreadable => s::V_UNREADABLE(),
            Self::NotFirmware => s::V_NOT_FIRMWARE(),
        }
    }

    /// Icon and colour. A known version turns nothing on, so it is muted, never the colour of a
    /// supported feature; one the app never calls is a caution.
    fn look(self) -> (&'static str, &'static str) {
        match self {
            Self::Recognised => ("check", "muted"),
            Self::Avoid => ("circle-x", "st-wait"),
            Self::Different | Self::Missing | Self::Unreadable => ("warning", "muted"),
            Self::NotFirmware => ("x", "muted"),
        }
    }
}

/// The name of a function of the firmware, as the Compatibility card and the pages call it; `None`
/// for one a newer service knows and this app does not.
fn name(function: FirmwareFunction) -> Option<&'static str> {
    use FirmwareFunction as F;
    Some(match function {
        F::FanRpm => s::F_FAN_SPEEDS(),
        F::EcTemp => s::F_EC_TEMPS(),
        F::ModeReadout => s::F_MODE_READ(),
        F::AdapterReadout => s::F_ADAPTER_READ(),
        F::FanCurve => app::FAN_CURVE(),
        F::FanMax => s::F_FULL_SPEED(),
        F::Overdrive => app::DISPLAY_OVERDRIVE(),
        F::SuperKeyLock => s::F_WIN_LOCK(),
        F::TouchpadLock => app::TOUCHPAD_LOCK(),
        F::CustomLimits => s::F_CUSTOM(),
        F::GpuLimits => s::F_GPU_LIMITS(),
        F::Mux => s::F_MUX(),
        F::OcTable => app::GPU_OVERCLOCK(),
        F::IgpuOnly => s::F_IGPU(),
        F::HybridAuto => s::F_AUTO(),
        F::Unknown => return None,
    })
}

/// What the switch of the experimental fan speeds shows: whether it is on, whether it can be
/// turned on or off, and the text under it. `None`: no switch (not for this laptop, or no result).
fn fans_switch(fans: &ExperimentalFans) -> Option<(bool, bool, &'static str)> {
    Some(match fans {
        ExperimentalFans::NotHere | ExperimentalFans::Untested => return None,
        ExperimentalFans::NoDriver => (false, false, s::EXPERIMENTAL_FANS_NO_DRIVER()),
        ExperimentalFans::Blocked => (false, false, s::EXPERIMENTAL_FANS_BLOCKED()),
        ExperimentalFans::Offered { reset: true, .. } => {
            (false, true, s::EXPERIMENTAL_FANS_RESET())
        }
        ExperimentalFans::Offered { reset: false, .. } => (false, true, s::EXPERIMENTAL_FANS_SUB()),
        ExperimentalFans::On(_) => (true, true, s::EXPERIMENTAL_FANS_SUB()),
    })
}

/// The switch "Show experimental fan speeds", with the text under it.
struct FansRow {
    root: gtk::Box,
    toggle: Toggle,
    caption: gtk::Label,
}

impl FansRow {
    fn new(ctrl: &Controller) -> Self {
        let root = hbox(12);
        root.add_css_class("sys-compat-row");
        let text = vbox(0);
        text.set_hexpand(true);
        let title = wrapping(s::EXPERIMENTAL_FANS_SWITCH(), Type::Label);
        text.append(&title);
        let caption = wrapping("", Type::Caption);
        text.append(&caption);
        root.append(&text);
        let toggle = Toggle::default();
        toggle.set_valign(gtk::Align::Center);
        toggle.update_relation(&[
            gtk::accessible::Relation::LabelledBy(&[title.upcast_ref()]),
            gtk::accessible::Relation::DescribedBy(&[caption.upcast_ref()]),
        ]);
        root.append(&toggle);
        let ctrl = ctrl.clone();
        toggle.connect_user_toggled(move |_, on| ctrl.set_experimental_fans(on));
        Self {
            root,
            toggle,
            caption,
        }
    }

    fn show(&self, fans: &ExperimentalFans) {
        let Some((on, usable, text)) = fans_switch(fans) else {
            self.root.set_visible(false);
            return;
        };
        self.root.set_visible(true);
        self.toggle.set_active(on);
        self.toggle.set_sensitive(usable);
        self.caption.set_text(text);
    }
}

/// The line above the results where the app supports this laptop with its own kernel module and
/// tested settings, where the System page says "Tested by the project": the machine type, graphics
/// card and BIOS the project tested (also while the graphics card is off the bus, which changes no
/// firmware). Not with another graphics card ("Basic functions") or another BIOS, whose firmware
/// may truly differ. There the test only compares the firmware with the versions the app knows.
fn tested_note(m: &UiModel) -> Option<&'static str> {
    let tested = m.device.support.as_ref().is_some_and(|s| {
        s.module
            && s.tested_bios.is_none()
            && matches!(s.case(), Case::Verified | Case::GpuNotFound)
    });
    tested.then(s::FWTEST_TESTED_MODEL)
}

/// One row per function, in the service's order, each function once.
fn rows(test: &FirmwareTest) -> Vec<(&'static str, Shown)> {
    let mut seen = Vec::new();
    test.functions
        .iter()
        .filter(|f| {
            let first = !seen.contains(&f.function);
            seen.push(f.function);
            first
        })
        .filter_map(|f| Some((name(f.function)?, Shown::of(f.verdict))))
        .collect()
}

/// The open dialog's content.
struct View {
    ctrl: Controller,
    demo: bool,
    root: gtk::Box,
    pages: gtk::Stack,
    run_row: FlexWrap,
    run: gtk::Button,
    spinner: Spinner,
    note: gtk::Label,
    reset: gtk::Label,
    /// That the result also says what there is of the sensors module.
    sensors_note: gtk::Label,
    results: gtk::Box,
    /// [`tested_note`], above the results.
    tested: gtk::Label,
    list: gtk::Box,
    list_scroller: gtk::ScrolledWindow,
    fans: FansRow,
    sensors: sensors_module::SectionView,
    send: gtk::Button,
    close: gtk::Button,
    report: ReportPage,
    /// The stage shown, so that a notification that changes nothing redraws nothing.
    drawn: RefCell<Option<Stage>>,
}

impl View {
    fn new(ctrl: &Controller) -> Rc<Self> {
        let root = vbox(16);
        root.add_css_class("sys-report");
        let title = wrapping(s::TEST_MY_LAPTOP(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        root.append(&title);

        let test = vbox(16);
        let body = vbox(16);
        let head = vbox(8);
        head.append(&wrapping(s::FWTEST_INTRO(), Type::Label));
        head.append(&wrapping(s::FWTEST_PRIVACY(), Type::Caption));
        // Only where the result has that part.
        let sensors_note = wrapping(s::FWTEST_SENSORS_PRIVACY(), Type::Caption);
        sensors_note.set_visible(false);
        head.append(&sensors_note);
        // Before a result: why the experimental fan speeds are off after a BIOS update.
        let reset = wrapping(s::EXPERIMENTAL_FANS_RESET(), Type::Caption);
        reset.set_visible(false);
        head.append(&reset);
        body.append(&head);

        let run_row = FlexWrap::new(12).align(CrossAlign::Center);
        let run = button(s::FWTEST_RUN(), &["sys-report-primary"]);
        run_row.push(&run);
        let status = hbox(8);
        let spinner = Spinner::new(16);
        spinner.add_css_class("muted");
        status.append(&spinner);
        let note = wrapping("", Type::Caption);
        note.set_hexpand(true);
        status.append(&note);
        run_row.push_flex(&status, Some(200), 1.0);
        body.append(&run_row);

        let results = vbox(8);
        let tested = wrapping(s::FWTEST_TESTED_MODEL(), Type::Caption);
        tested.set_visible(false);
        results.append(&tested);
        let list = vbox(0);
        list.add_css_class("sys-compat-list");
        let list_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(RESULTS_HEIGHT)
            .propagate_natural_height(true)
            .child(&list)
            .build();
        results.append(&list_scroller);
        results.append(&wrapping(s::FWTEST_NOTHING_CHANGES(), Type::Caption));
        let fans = FansRow::new(ctrl);
        fans.root.set_visible(false);
        results.append(&fans.root);
        body.append(&results);
        // On its own: with the module loaded it needs no result.
        let sensors = sensors_module::SectionView::new();
        body.append(&sensors.root);
        // In a low window the list of the results shrinks first, then all of this scrolls: the
        // buttons below it always stay in sight.
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&body)
            .build();
        scroller.add_css_class("sys-report-body");
        test.append(&scroller);

        let footer = FlexWrap::new(8).align(CrossAlign::Center);
        footer.add_css_class("sys-report-footer");
        let send = button(s::FWTEST_REPORT(), &[]);
        footer.push(&send);
        let close = button(app::TOAST_CLOSE(), &[]);
        footer.push(&close);
        test.append(&footer);

        let report = ReportPage::new();
        let pages = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::None)
            .vhomogeneous(false)
            .build();
        pages.add_named(&test, Some("test"));
        pages.add_named(&report.root, Some("report"));
        root.append(&pages);

        let view = Rc::new(Self {
            ctrl: ctrl.clone(),
            demo: ctrl.with_model(|m| m.demo),
            root,
            pages,
            run_row,
            run,
            spinner,
            note,
            reset,
            sensors_note,
            results,
            tested,
            list,
            list_scroller,
            fans,
            sensors,
            send,
            close,
            report,
            drawn: RefCell::default(),
        });
        let weak = Rc::downgrade(&view);
        view.run.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.run();
            }
        });
        let weak = Rc::downgrade(&view);
        view.send.connect_clicked(move |_| {
            if let Some(v) = weak.upgrade() {
                v.show_report();
            }
        });
        view
    }

    fn update(&self, m: &UiModel) {
        self.show_tested(m);
        // The switch follows the model on its own: the stage may stay as it was.
        self.fans.show(&m.experimental_fans());
        let section = self.sensors.show(m);
        self.list_scroller
            .set_min_content_height(if section { RESULTS_MIN_HEIGHT } else { -1 });
        self.sensors_note.set_visible(sensors_seen(m).is_some());
        self.ctrl.ask_why_sensors_are_missing(false);
        let done = matches!(m.firmware_test, FirmwareTestRun::Done(_));
        self.reset.set_visible(m.experimental_fans_reset() && !done);
        let stage = stage(m);
        if self.drawn.borrow().as_ref() == Some(&stage) {
            return;
        }
        self.draw(&stage);
    }

    fn show_tested(&self, m: &UiModel) {
        self.tested.set_visible(tested_note(m).is_some());
    }

    fn draw(&self, stage: &Stage) {
        let done = matches!(stage, Stage::Done(_));
        let was_done = matches!(self.drawn.borrow().as_ref(), Some(Stage::Done(_)));
        self.run_row.set_visible(!done);
        self.run.set_sensitive(stage.can_run());
        self.note.set_text(stage.note().unwrap_or_default());
        self.note.set_visible(stage.note().is_some());
        self.spinner.set_visible(*stage == Stage::Running);
        // Disabled until there is a result; then the primary button.
        self.send.set_sensitive(done);
        if done {
            self.send.add_css_class("sys-report-primary");
        } else {
            self.send.remove_css_class("sys-report-primary");
        }
        self.results.set_visible(done);
        if let Stage::Done(test) = stage {
            while let Some(child) = self.list.first_child() {
                self.list.remove(&child);
            }
            for (name, shown) in rows(test) {
                self.list.append(&result_row(name, shown));
            }
        }
        // "Run the test" goes away with the result: the focus moves on to the next step.
        if done && !was_done {
            self.send.grab_focus();
        }
        self.drawn.replace(Some(stage.clone()));
    }

    /// The press is the consent: only now is the service asked (unless the start already did, for
    /// the experimental fan speeds turned on earlier). The demo has the reference
    /// laptop's result.
    fn run(&self) {
        if self.demo {
            let test = Arc::new(self.ctrl.with_model(demo::firmware_test));
            self.ctrl
                .update_demo(|m| m.firmware_test = FirmwareTestRun::Done(test));
        } else {
            self.ctrl.send(Command::RunFirmwareTest);
        }
    }

    /// "Send the result…": the report, made off the main loop (demo: the reference laptop's).
    fn show_report(&self) {
        let Some(Stage::Done(test)) = self.drawn.borrow().clone() else {
            return;
        };
        self.pages.set_visible_child_name("report");
        // "Copy" takes the focus once the report is made.
        self.report.close.grab_focus();
        let (demo, model) = report::context(&self.ctrl);
        let mut ctx = firmware_report::Context {
            model,
            firmware_test: Some(test),
            sensors_module: self.ctrl.with_model(sensors_seen),
        };
        if demo {
            self.report.show(demo::firmware_report(ctx));
            return;
        }
        ctx.model.personal_names = report::personal_names();
        let page = self.report.clone();
        glib::spawn_future_local(async move {
            let made =
                gio::spawn_blocking(move || firmware_report::collect(&Sysfs::from_env(), &ctx))
                    .await;
            if let Ok(r) = made {
                page.show(r);
            }
        });
    }
}

/// The sensors module for the report, where it is turned on or loaded; the dialog then says that the
/// result holds it.
fn sensors_seen(m: &UiModel) -> Option<firmware_report::SensorsModule> {
    let sensors = Some(&m.sensors).filter(|s| m.sensors_here() && (s.opted_in || s.present))?;
    let module = sensors.module.as_ref();
    Some(firmware_report::SensorsModule {
        version: module.and_then(|module| module.version.clone()),
        opted_in: sensors.opted_in,
        loaded: module.is_some(),
        stopped: module.is_some_and(|module| module.stopped),
        codes: module
            .map(|module| module.codes.clone())
            .unwrap_or_default(),
        channels: module.map(|module| module.channels()).unwrap_or_default(),
    })
}

/// One function: its name, and under it the verdict in words, as the rows of the Compatibility card.
fn result_row(name: &str, shown: Shown) -> gtk::Box {
    let row = hbox(10);
    row.add_css_class("sys-compat-row");
    let (icon, class) = shown.look();
    let icon = Icon::new(icon, 16);
    icon.add_css_class(class);
    icon.set_valign(gtk::Align::Start);
    icon.set_margin_top(1);
    row.append(&icon);
    let text = vbox(0);
    text.set_hexpand(true);
    text.append(&wrapping(name, Type::Label));
    text.append(&wrapping(shown.text(), Type::Caption));
    row.append(&text);
    // Screen readers get the verdict with the name, not just the icon.
    let label = [name, shown.text()].join(" · ");
    row.update_property(&[gtk::accessible::Property::Label(&label)]);
    row
}

/// The report in a box, with Copy, Save…, Open GitHub and Close.
#[derive(Clone)]
struct ReportPage {
    root: gtk::Box,
    text: gtk::Label,
    copy: gtk::Button,
    save: gtk::Button,
    github: gtk::Button,
    close: gtk::Button,
    report: Rc<RefCell<Option<FirmwareReport>>>,
}

impl ReportPage {
    fn new() -> Self {
        let root = vbox(16);
        root.append(&wrapping(s::REPORT_PRIVACY(), Type::Caption));
        // A selectable label rather than a text view, as in "Send my model's data".
        let text = gtk::Label::builder()
            .label(s::READING())
            .selectable(true)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .xalign(0.0)
            .yalign(0.0)
            .valign(gtk::Align::Start)
            .build();
        text.add_css_class("sys-report-text");
        text.update_property(&[gtk::accessible::Property::Label(s::TEST_MY_LAPTOP())]);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(REPORT_HEIGHT)
            .max_content_height(REPORT_HEIGHT)
            .child(&text)
            .build();
        scroller.add_css_class("sys-report-scroller");
        root.append(&scroller);
        let copied = wrapping(s::REPORT_COPIED(), Type::Caption);
        copied.set_visible(false);
        root.append(&copied);

        let footer = FlexWrap::new(8).align(CrossAlign::Center);
        footer.add_css_class("sys-report-footer");
        let copy = button(s::COPY(), &["sys-report-primary"]);
        let save = button(s::REPORT_SAVE(), &[]);
        let github = button(s::REPORT_OPEN_GITHUB(), &[]);
        github.set_tooltip_text(Some(s::REPORT_GITHUB_TIP()));
        for b in [&copy, &save, &github] {
            b.set_sensitive(false);
            footer.push(b);
        }
        let close = button(app::TOAST_CLOSE(), &[]);
        footer.push(&close);
        root.append(&footer);

        let page = Self {
            root,
            text,
            copy,
            save,
            github,
            close,
            report: Rc::default(),
        };
        let made = page.report.clone();
        page.copy.connect_clicked(move |b| {
            if let Some(r) = made.borrow().as_ref() {
                b.clipboard().set_text(&r.text());
                copied.set_visible(true);
            }
        });
        let made = page.report.clone();
        page.save.connect_clicked(move |b| {
            if let Some(r) = made.borrow().as_ref() {
                let save =
                    report::save_text(b.clone(), s::TEST_MY_LAPTOP(), r.file_name(), r.text());
                glib::spawn_future_local(save);
            }
        });
        let made = page.report.clone();
        page.github.connect_clicked(move |b| {
            let url = made
                .borrow()
                .as_ref()
                .map(|r| issue_url(env!("CARGO_PKG_REPOSITORY"), r));
            if let Some(url) = url {
                report::open_issue_form(b, &url);
            }
        });
        page
    }

    fn show(&self, r: FirmwareReport) {
        self.text.set_text(&r.text());
        for b in [&self.copy, &self.save, &self.github] {
            b.set_sensitive(true);
        }
        self.copy.grab_focus();
        self.report.replace(Some(r));
    }
}

/// The address of the firmware test's issue form, with the machine type and BIOS in its title.
fn issue_url(repository: &str, r: &FirmwareReport) -> String {
    report::issue_address(repository, ISSUE_TEMPLATE, &r.issue_title())
}

#[cfg(test)]
mod tests {
    use legion_control_core::{
        FunctionResult,
        fake::{FakeLaptop, Model},
        fwtest::catalogue,
    };

    use super::*;
    use crate::data::ServiceStatus;

    fn running() -> ServiceStatus {
        ServiceStatus::Running {
            version: Some("0.2.0".into()),
        }
    }

    /// What the dialog shows: no service, a service older than the test, running, a failure that
    /// can be tried again, and a result that stays.
    #[test]
    fn the_dialog_follows_the_test() {
        let mut m = crate::data::demo::model(false);
        let test = Arc::new(demo::firmware_test(&m));
        let cases = [
            (FirmwareTestRun::NotRun, running(), Stage::Ready),
            (FirmwareTestRun::Running, running(), Stage::Running),
            (FirmwareTestRun::ServiceTooOld, running(), Stage::TooOld),
            (
                FirmwareTestRun::Failed("why".into()),
                running(),
                Stage::Failed,
            ),
            (
                FirmwareTestRun::Done(test.clone()),
                running(),
                Stage::Done(test.clone()),
            ),
            (
                FirmwareTestRun::NotRun,
                ServiceStatus::Connecting,
                Stage::NeedsService,
            ),
            (
                FirmwareTestRun::ServiceTooOld,
                ServiceStatus::NotRunning {
                    reason: "stopped".into(),
                },
                Stage::NeedsService,
            ),
            // Made already: it stays while the service is away.
            (
                FirmwareTestRun::Done(test.clone()),
                ServiceStatus::NotRunning {
                    reason: "stopped".into(),
                },
                Stage::Done(test),
            ),
        ];
        for (run, service, expected) in cases {
            m.firmware_test = run;
            m.service = service;
            assert_eq!(stage(&m), expected, "{:?} {:?}", m.firmware_test, m.service);
        }
        // Only a test that was not asked for, or that failed, can be run; every other stage
        // without a result says why on its line.
        for (stage, runs) in [
            (Stage::Ready, true),
            (Stage::Failed, true),
            (Stage::Running, false),
            (Stage::TooOld, false),
            (Stage::NeedsService, false),
        ] {
            assert_eq!(stage.can_run(), runs, "{stage:?}");
            assert_eq!(stage.note().is_some(), stage != Stage::Ready, "{stage:?}");
        }
        assert_eq!(Stage::NeedsService.note(), Some(s::FWTEST_NEEDS_SERVICE()));
        assert_eq!(Stage::TooOld.note(), Some(s::FWTEST_SERVICE_TOO_OLD()));
        assert_eq!(Stage::Failed.note(), Some(s::FWTEST_FAILED()));
        assert_eq!(Stage::Running.note(), Some(s::FWTEST_RUNNING()));
    }

    /// Every function of the catalogue has its name, and every verdict its words: Similar reads
    /// as Different, and whatever could not be checked as one text.
    #[test]
    fn every_function_and_verdict_has_words() {
        for function in catalogue::CATALOGUE {
            assert!(name(function.function).is_some(), "{:?}", function.function);
        }
        assert_eq!(name(FirmwareFunction::Unknown), None);
        let words = |v| Shown::of(v).text();
        assert_eq!(words(Verdict::Recognised), s::V_RECOGNISED());
        assert_eq!(words(Verdict::KnownAvoid), s::V_AVOID());
        assert_eq!(words(Verdict::Similar), s::V_DIFFERENT());
        assert_eq!(words(Verdict::Different), s::V_DIFFERENT());
        assert_eq!(words(Verdict::Missing), s::V_MISSING());
        for v in [
            Verdict::Unparsed,
            Verdict::Ambiguous,
            Verdict::Unreadable,
            Verdict::Unknown,
        ] {
            assert_eq!(words(v), s::V_UNREADABLE(), "{v:?}");
        }
        assert_eq!(words(Verdict::NotApplicable), s::V_NOT_FIRMWARE());
        // A known version is no supported feature: never its colour.
        for v in [Verdict::Recognised, Verdict::Different, Verdict::Missing] {
            assert_eq!(Shown::of(v).look().1, "muted", "{v:?}");
        }
        assert_eq!(
            Shown::of(Verdict::KnownAvoid).look(),
            ("circle-x", "st-wait")
        );
    }

    /// The rows follow the service's order, each function once, without those this app does not
    /// know.
    #[test]
    fn one_row_per_known_function() {
        let function = |function, verdict| FunctionResult {
            function,
            verdict,
            ..FunctionResult::default()
        };
        let test = FirmwareTest {
            functions: vec![
                function(FirmwareFunction::EcTemp, Verdict::Missing),
                function(FirmwareFunction::Unknown, Verdict::Recognised),
                function(FirmwareFunction::FanRpm, Verdict::Recognised),
                function(FirmwareFunction::EcTemp, Verdict::Recognised),
            ],
            ..FirmwareTest::default()
        };
        assert_eq!(
            rows(&test),
            [
                (s::F_EC_TEMPS(), Shown::Missing),
                (s::F_FAN_SPEEDS(), Shown::Recognised)
            ]
        );
        assert!(rows(&FirmwareTest::default()).is_empty());
    }

    /// The demo's result is the reference laptop's: every function of the catalogue, and every key
    /// it names is in the known table.
    #[test]
    fn the_demo_has_the_reference_laptops_result() {
        let test = demo::firmware_test(&crate::data::demo::model(false));
        assert_eq!(rows(&test).len(), catalogue::CATALOGUE.len());
        assert_eq!(test.keys.len(), 7, "a key of the demo left the known table");
        assert_eq!(
            test.function(FirmwareFunction::FanRpm).map(|f| f.verdict),
            Some(Verdict::Recognised)
        );
        let r = demo::firmware_report(firmware_report::Context {
            firmware_test: Some(Arc::new(test)),
            ..firmware_report::Context::default()
        });
        assert!(!r.text().contains(legion_control_core::report::OMITTED));
        assert_eq!(
            issue_url(env!("CARGO_PKG_REPOSITORY"), &r),
            "https://github.com/MortyNiners/legion-control/issues/new?template=firmware-test.yml&title=82RG%20JUCN68WW%20firmware%20test"
        );
        assert_eq!(r.file_name(), "legion-control-firmware-82RG-JUCN68WW.json");
    }

    /// The buttons that open the dialog work only while the service runs, on every fake laptop:
    /// without the service, the dialog could only say that it needs it.
    #[test]
    fn the_buttons_need_the_service_on_every_fake_laptop() {
        for model in Model::names() {
            let laptop = FakeLaptop::new(&model);
            let mut m = UiModel::of_sysfs(laptop.sysfs());
            assert_eq!(stage(&m), Stage::NeedsService, "{model}");
            assert_eq!(
                entry_state(&m),
                (false, Some(s::FWTEST_NEEDS_SERVICE())),
                "{model}"
            );
            m.service = running();
            assert_eq!(entry_state(&m), (true, None), "{model}");
            assert_eq!(stage(&m), Stage::Ready, "{model}");
        }
    }

    /// The line for a tested model: on the 82RG with its tested graphics card and BIOS (also with
    /// the card off the bus) and in the demo, which is the 82RG; not with another graphics card,
    /// where the System page says "Basic functions", or another BIOS, nor on models the app was
    /// not tested on.
    #[test]
    fn the_tested_model_line_only_on_a_tested_model() {
        for model in ["82rg", "82rg-gpu-missing"] {
            let m = UiModel::of_sysfs(FakeLaptop::new(model).sysfs());
            assert_eq!(tested_note(&m), Some(s::FWTEST_TESTED_MODEL()), "{model}");
        }
        for model in [
            "82rg-rtx3060",
            "82rg-other-bios",
            "83f5",
            "loq-bat1",
            "mainline-tested",
            "no-dgpu",
        ] {
            let m = UiModel::of_sysfs(FakeLaptop::new(model).sysfs());
            assert_eq!(tested_note(&m), None, "{model}");
        }
        let mut demo = crate::data::demo::model(false);
        assert!(tested_note(&demo).is_some());
        // Not known yet.
        demo.device.support = None;
        assert_eq!(tested_note(&demo), None);
    }

    /// What the report says of the sensors module: nothing where it is neither loaded nor turned
    /// on, and nothing on the 82RG; else what the app sees of it.
    #[test]
    fn the_report_says_what_the_app_sees_of_the_sensors_module() {
        use legion_control_core::paths;

        use crate::data::sensors_module::testing::{G1, MODEL, laptop};
        let of = |laptop: &FakeLaptop| sensors_seen(&UiModel::of_sysfs(laptop.sysfs()));
        let plain = FakeLaptop::new(MODEL);
        assert_eq!(of(&plain), None);
        plain.put(paths::SENSORS_OPT_IN, "legion_control_sensors\n");
        let waits = of(&plain).unwrap();
        assert!(waits.opted_in && !waits.loaded && waits.codes.is_empty());
        let loaded = of(&laptop(&G1)).unwrap();
        assert!(loaded.loaded && !loaded.opted_in && !loaded.stopped);
        assert_eq!(loaded.version.as_deref(), Some("0.1.0"));
        assert_eq!(loaded.channels, ["fan1", "fan2", "temp1", "temp2"]);
        assert!(loaded.codes.contains(&("g1-sensors-a".into(), "OK".into())));
        let tested = FakeLaptop::new("82rg");
        tested.bind_sensors_module(&G1);
        assert_eq!(of(&tested), None);
    }

    /// The switch of the experimental fan speeds: none where they are not for this laptop or
    /// before a result; off, with the reason and no way to turn it on, where the driver shows no
    /// fan or the firmware does not match; usable once every gate but the user's choice holds; on
    /// with it; after a BIOS update, off with what happened.
    #[test]
    fn the_experimental_fans_switch_says_why() {
        use crate::data::firmware_fans::FanSet;
        let fans = FanSet::NONE.with(1).with(2);
        let offered = |reset| ExperimentalFans::Offered {
            keys: [("OTHER.17.04030001".to_owned(), "ab".repeat(16))].into(),
            fans,
            reset,
        };
        assert_eq!(fans_switch(&ExperimentalFans::NotHere), None);
        assert_eq!(fans_switch(&ExperimentalFans::Untested), None);
        assert_eq!(
            fans_switch(&ExperimentalFans::NoDriver),
            Some((false, false, s::EXPERIMENTAL_FANS_NO_DRIVER()))
        );
        assert_eq!(
            fans_switch(&ExperimentalFans::Blocked),
            Some((false, false, s::EXPERIMENTAL_FANS_BLOCKED()))
        );
        assert_eq!(
            fans_switch(&offered(false)),
            Some((false, true, s::EXPERIMENTAL_FANS_SUB()))
        );
        assert_eq!(
            fans_switch(&offered(true)),
            Some((false, true, s::EXPERIMENTAL_FANS_RESET()))
        );
        assert_eq!(
            fans_switch(&ExperimentalFans::On(fans)),
            Some((true, true, s::EXPERIMENTAL_FANS_SUB()))
        );
        // The demo's laptop is the 82RG: no switch there.
        let mut m = crate::data::demo::model(false);
        m.firmware_test = FirmwareTestRun::Done(Arc::new(demo::firmware_test(&m)));
        assert_eq!(fans_switch(&m.experimental_fans()), None);
    }
}
