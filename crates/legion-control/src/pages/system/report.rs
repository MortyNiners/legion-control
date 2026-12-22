//! "Send my model's data": the dialog that shows the model report
//! (`legion_control_core::report`) in full, to copy or save and post on GitHub. It reads only, at
//! the moment it opens, and sends nothing: "Open GitHub" opens the issue form in the browser, and
//! the user pastes the text there. Opened from the Compatibility card of the System page, on every
//! Lenovo laptop, and from the Dashboard's notice on laptops the app was not tested on.
//!
//! The report gets what the app already holds (the capabilities' reasons, the service's version),
//! so making it calls nothing in the service and no firmware. The user's and the computer's names
//! are given to it only so that it can leave them out.
//!
//! In the app the content sits in an `adw::Dialog`. The screenshot mode has no dialog host, so
//! [`preview`] puts the same content on a dimmed stage (`LEGION_CONTROL_DEMO_DIALOG=model-report`
//! with `--screenshot system`).
//!
//! "Test my laptop" ([`super::firmware_test`]) shows its report with the same buttons, made here.

use std::{cell::RefCell, rc::Rc};

use adw::prelude::*;
use gtk::{gio, glib};
use legion_control_core::{
    read::Sysfs,
    report::{self, Report},
};

use super::{demo, flash, strings as s};
use crate::{
    data::{Controller, ServiceStatus},
    i18n::verbatim,
    strings as app,
    widgets::{
        common::{Type, button, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
    },
};

const WIDTH: i32 = 640;
const TEXT_HEIGHT: i32 = 300;
/// The issue form in the repository (`.github/ISSUE_TEMPLATE/model-report.yml`).
const ISSUE_TEMPLATE: &str = "model-report.yml";
/// Shows the dialog over the System page in a screenshot.
pub const DIALOG_ENV: &str = "LEGION_CONTROL_DEMO_DIALOG";
pub const DIALOG_MODEL_REPORT: &str = "model-report";

/// Opens the modal dialog over the window that contains `parent`.
pub fn present(parent: &impl IsA<gtk::Widget>, ctrl: &Controller) {
    let dialog = adw::Dialog::builder()
        .title(app::SEND_MODEL_DATA())
        .content_width(WIDTH)
        .build();
    dialog.add_css_class("sys-report-dialog");
    let content = Content::new();
    dialog.set_child(Some(&content.root));
    dialog.set_focus(Some(&content.copy));
    // A click beside the dialog does not close it at every width: a button does.
    let weak = dialog.downgrade();
    content.close.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    content.load(ctrl);
    dialog.present(Some(parent));
}

/// The dialog on a dimmed full-size stage, for screenshots (see the module docs). The report is
/// made right here, on the main loop: the screenshot display paints a single frame, so it must be
/// complete before the window is shown.
pub fn preview(ctrl: &Controller) -> gtk::Widget {
    let stage = vbox(0);
    stage.add_css_class("sys-report-stage");
    let content = Content::new();
    content.root.add_css_class("sys-report-card");
    content.root.add_css_class("shadow-pop");
    let (demo, mut ctx) = context(ctrl);
    if demo {
        content.show(demo::model_report(ctx));
    } else {
        ctx.personal_names = personal_names();
        content.show(report::collect(&Sysfs::from_env(), &ctx));
    }
    let clamp = adw::Clamp::builder()
        .maximum_size(WIDTH)
        .tightening_threshold(WIDTH)
        .child(&content.root)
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

/// The address of the issue form, with the machine type and BIOS as its title.
fn issue_url(repository: &str, report: &Report) -> String {
    issue_address(repository, ISSUE_TEMPLATE, &report.issue_title())
}

/// The address of the issue form `template` of the repository, with `title`.
pub(super) fn issue_address(repository: &str, template: &str, title: &str) -> String {
    let title = glib::Uri::escape_string(title, None, false);
    format!(
        "{}/issues/new?template={template}&title={title}",
        repository.trim_end_matches('/')
    )
}

/// Opens `url`, an issue form, in the browser.
pub(super) fn open_issue_form(button: &gtk::Button, url: &str) {
    let parent = button.root().and_downcast::<gtk::Window>();
    gtk::UriLauncher::new(url).launch(parent.as_ref(), gio::Cancellable::NONE, |result| {
        if let Err(e) = result {
            tracing::warn!("could not open the issue form: {e}");
        }
    });
}

#[derive(Clone)]
struct Content {
    root: gtk::Box,
    text: gtk::Label,
    copy: gtk::Button,
    save: gtk::Button,
    github: gtk::Button,
    close: gtk::Button,
    copied: gtk::Label,
    report: Rc<RefCell<Option<Report>>>,
}

impl Content {
    fn new() -> Self {
        let root = vbox(16);
        root.add_css_class("sys-report");

        let head = vbox(8);
        let title = wrapping(app::SEND_MODEL_DATA(), Type::Title);
        title.set_accessible_role(gtk::AccessibleRole::Heading);
        head.append(&title);
        head.append(&wrapping(&s::report_intro(), Type::Label));
        head.append(&wrapping(s::REPORT_PRIVACY(), Type::Caption));
        root.append(&head);

        // A selectable label rather than a text view: it is laid out at once, so the screenshot
        // display's single frame is complete, and it cannot be edited.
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
        text.update_property(&[gtk::accessible::Property::Label(s::REPORT_TEXT())]);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(TEXT_HEIGHT)
            .max_content_height(TEXT_HEIGHT)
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

        let content = Self {
            root,
            text,
            copy,
            save,
            github,
            close,
            copied,
            report: Rc::default(),
        };
        content.connect();
        content
    }

    fn connect(&self) {
        let (report, copied) = (self.report.clone(), self.copied.clone());
        self.copy.connect_clicked(move |b| {
            if let Some(r) = report.borrow().as_ref() {
                b.clipboard().set_text(&r.text());
                copied.set_visible(true);
            }
        });
        let report = self.report.clone();
        self.save.connect_clicked(move |b| {
            if let Some(r) = report.borrow().clone() {
                glib::spawn_future_local(save(b.clone(), r));
            }
        });
        let report = self.report.clone();
        self.github.connect_clicked(move |b| {
            let url = report
                .borrow()
                .as_ref()
                .map(|r| issue_url(env!("CARGO_PKG_REPOSITORY"), r));
            if let Some(url) = url {
                open_issue_form(b, &url);
            }
        });
    }

    /// Makes the report off the main loop (demo: the reference laptop's) and shows it.
    fn load(&self, ctrl: &Controller) {
        let (demo, ctx) = context(ctrl);
        if demo {
            self.show(demo::model_report(ctx));
            return;
        }
        let mut ctx = ctx;
        ctx.personal_names = personal_names();
        let content = self.clone();
        glib::spawn_future_local(async move {
            let made = gio::spawn_blocking(move || report::collect(&Sysfs::from_env(), &ctx)).await;
            if let Ok(r) = made {
                content.show(r);
            }
        });
    }

    fn show(&self, r: Report) {
        self.text.set_text(&r.text());
        for b in [&self.copy, &self.save, &self.github] {
            b.set_sensitive(true);
        }
        self.report.replace(Some(r));
    }
}

/// Whether this is the demo, and what the report gets from the app: its version, the service's,
/// and the capabilities' reasons, as the app holds them.
pub(super) fn context(ctrl: &Controller) -> (bool, report::Context) {
    ctrl.with_model(|m| {
        let service_version = match &m.service {
            ServiceStatus::Running { version } => version.clone(),
            _ => None,
        };
        let ctx = report::Context {
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            service_version,
            personal_names: Vec::new(),
            unavailable: m.caps.unavailable.clone(),
        };
        (m.demo, ctx)
    })
}

/// The user's names and the computer's: the kernel's and the environment's
/// ([`report::personal_names`]), and GLib's, with the real name.
pub(super) fn personal_names() -> Vec<String> {
    let mut names = report::personal_names();
    for name in [glib::user_name(), glib::host_name().into()] {
        if let Some(name) = name.to_str() {
            names.push(name.to_owned());
        }
    }
    let real = glib::real_name();
    // GLib's word where the system has no real name.
    if let Some(real) = real.to_str().filter(|r| *r != verbatim!("Unknown")) {
        names.push(real.to_owned());
    }
    names.retain(|n| !n.trim().is_empty());
    names
}

/// Asks where, and writes exactly the text that the dialog shows.
async fn save(button: gtk::Button, report: Report) {
    save_text(
        button,
        s::REPORT_SAVE_TITLE(),
        report.file_name(),
        report.text(),
    )
    .await;
}

/// Asks where, with `title` and the file name `name`, and writes `text`. The button says how it
/// went, and its tooltip where the file went or why it failed.
pub(super) async fn save_text(button: gtk::Button, title: &str, name: String, text: String) {
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .initial_name(name)
        .modal(true)
        .build();
    let parent = button.root().and_downcast::<gtk::Window>();
    let Ok(file) = dialog.save_future(parent.as_ref()).await else {
        return; // cancelled
    };
    let result = file
        .replace_contents_future(
            text.into_bytes(),
            None,
            false,
            gio::FileCreateFlags::REPLACE_DESTINATION,
        )
        .await;
    match result {
        Ok(_) => {
            button.set_tooltip_text(file.path().as_deref().and_then(|p| p.to_str()));
            flash(&button, s::EXPORTED(), s::REPORT_SAVE());
        }
        Err((_, e)) => {
            tracing::warn!("saving the report failed: {e}");
            button.set_tooltip_text(Some(&s::export_failed(e.message())));
            flash(&button, s::EXPORT_FAILED(), s::REPORT_SAVE());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_the_issue_form_with_the_machine_type_and_bios() {
        let r = demo::model_report(report::Context::default());
        assert_eq!(
            issue_url(env!("CARGO_PKG_REPOSITORY"), &r),
            "https://github.com/MortyNiners/legion-control/issues/new?template=model-report.yml&title=82RG%20JUCN68WW"
        );
        assert_eq!(r.file_name(), "legion-control-82RG-JUCN68WW.json");
    }

    /// The issue form in the repository has the fields the dialog's texts and the plan name.
    #[test]
    fn the_issue_form_exists() {
        let form = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../.github/ISSUE_TEMPLATE/model-report.yml"
        ))
        .unwrap();
        assert!(form.contains("render: json"));
        assert!(form.contains(report::FORMAT) || form.contains("Send my model’s data"));
        for field in [
            "thermal-modes",
            "charging-modes",
            "fn-lock",
            "usb-charging",
            "keyboard-backlight",
            "fn-q",
            "anything-wrong",
            "nothing-private",
        ] {
            assert!(form.contains(&format!("id: {field}")), "{field}");
        }
    }

    /// The issue form of the firmware test (`firmware-test.yml`) has the fields the plan names,
    /// and the format of its report.
    #[test]
    fn the_firmware_test_form_exists() {
        let form = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../.github/ISSUE_TEMPLATE/firmware-test.yml"
        ))
        .unwrap();
        assert!(form.contains("render: json"));
        // The format is named in the comment at the top, for whoever reads the form's source;
        // the user sees where the report comes from.
        assert!(form.contains(legion_control_core::firmware_report::FORMAT));
        assert!(form.contains("Paste the text from System › Test my laptop › Send the result."));
        assert!(form.contains("labels: [\"firmware test\"]"));
        assert!(form.contains("full logs or ACPI dumps"));
        assert!(form.contains("or the sensors module's readings, if you turned them on"));
        for field in [
            "report",
            "readings-looked-right",
            "anything-odd",
            "nothing-private",
        ] {
            assert!(form.contains(&format!("id: {field}")), "{field}");
        }
        for option in ["\"Yes\"", "\"No\"", "Not shown", "Not tried"] {
            assert!(form.contains(&format!("- {option}\n")), "{option}");
        }
        // Nothing but our own repository.
        assert!(!form.contains("http"));
    }
}
