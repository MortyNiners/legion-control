//! The "service not running" banner: negative tone, circle-x, "Settings can’t
//! be changed until it starts. How to install it" and a "Start service" button. Pages that
//! change settings show it above their content. Where the service is installed (it did not
//! start), the link gives way to the command that shows its log.

use std::cell::Cell;

use gtk::prelude::*;
use legion_control_core::{ids, read::Sysfs};

use crate::{
    data::{Command, Controller, ServiceStatus, UiModel},
    strings as app,
    style::tokens,
    widgets::{
        common::{Type, button, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
        icon::Icon,
    },
};

/// Shown while the service is not running and while the user's "Start service" is pending, so
/// the page does not jump under the pointer; the button shows the pending state instead.
pub struct ServiceBanner {
    pub root: FlexWrap,
    body: gtk::Label,
    /// D-Bus can start the service: it is installed (by the package or `scripts/install.sh`).
    installed: bool,
    /// Whether `body` shows the log's command rather than the link; `None` before the first
    /// update.
    shows_log: Cell<Option<bool>>,
    start: gtk::Button,
    start_label: gtk::Stack,
}

impl ServiceBanner {
    pub fn new(ctrl: &Controller) -> Self {
        let root = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        root.add_css_class("banner");
        root.add_css_class("neg");
        root.set_accessible_role(gtk::AccessibleRole::Alert);
        root.set_visible(false);

        root.push(&Icon::new("circle-x", 20));
        let text = vbox(2);
        text.set_hexpand(true);
        let title = wrapping(&app::banner_not_running_title(), Type::Label);
        title.set_hexpand(true);
        text.append(&title);
        let body = wrapping("", Type::Caption);
        body.remove_css_class("muted");
        body.set_hexpand(true);
        text.append(&body);
        root.push_flex(&text, Some(240), 1.0);

        // Both labels share the button's width, so it does not resize while starting.
        let start_label = gtk::Stack::new();
        start_label.set_hhomogeneous(true);
        start_label.add_named(
            &gtk::Label::new(Some(app::BANNER_START_SERVICE())),
            Some("idle"),
        );
        start_label.add_named(&gtk::Label::new(Some(app::BANNER_STARTING())), Some("busy"));
        let start = button("", &["inherit"]);
        start.set_child(Some(&start_label));
        let c = ctrl.clone();
        start.connect_clicked(move |_| c.send(Command::Reconnect));
        root.push(&start);
        Self {
            root,
            body,
            installed: service_installed(&Sysfs::from_env()),
            shows_log: Cell::new(None),
            start,
            start_label,
        }
    }

    pub fn update(&self, m: &UiModel) {
        // The demo shows the plain banner, whatever this computer has.
        let shows_log = self.installed && !m.demo;
        if self.shows_log.replace(Some(shows_log)) != Some(shows_log) {
            self.body.set_markup(&if shows_log {
                format!(
                    "{} {}",
                    escape(app::BANNER_NOT_RUNNING_BODY()),
                    escape(&app::banner_service_log())
                )
            } else {
                format!(
                    "{} <a href=\"{}#installation\">{}</a>",
                    escape(app::BANNER_NOT_RUNNING_BODY()),
                    env!("CARGO_PKG_REPOSITORY"),
                    escape(app::BANNER_HOW_TO_INSTALL())
                )
            });
        }
        let starting = m.service == ServiceStatus::Starting;
        self.root
            .set_visible(starting || matches!(m.service, ServiceStatus::NotRunning { .. }));
        self.start.set_sensitive(!starting);
        self.start_label
            .set_visible_child_name(if starting { "busy" } else { "idle" });
    }
}

fn escape(s: &str) -> String {
    gtk::glib::markup_escape_text(s).to_string()
}

/// D-Bus's file that lets it start the service, which the package and `scripts/install.sh`
/// install.
fn service_installed(sysfs: &Sysfs) -> bool {
    sysfs
        .path(&format!(
            "/usr/share/dbus-1/system-services/{}.service",
            ids::BUS_NAME
        ))
        .is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_whether_the_service_is_installed() {
        let laptop = legion_control_core::fake::FakeLaptop::new("82rg");
        assert!(!service_installed(laptop.sysfs()));
        laptop.put(
            "/usr/share/dbus-1/system-services/io.github.legioncontrol.Daemon.service",
            "[D-BUS Service]\n",
        );
        assert!(service_installed(laptop.sysfs()));
        // Where both ways of installing it put it.
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for script in ["scripts/install.sh", "packaging/deb/build.sh"] {
            let text = std::fs::read_to_string(repo.join(script)).unwrap();
            assert!(text.contains("dbus-1/system-services/"), "{script}");
        }
    }
}
