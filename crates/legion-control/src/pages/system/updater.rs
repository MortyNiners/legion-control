//! The system's own firmware updater, which the page opens for installing. Legion Control only
//! lists what fwupd reports and never installs firmware itself.

use gtk::{gdk, gio, glib, prelude::*};

use crate::i18n::verbatim;

const GNOME_SOFTWARE: &str = "gnome-software";
/// For a terminal, where no updater is installed. fwupd asks before it installs anything.
pub const COMMAND: &str = verbatim!("fwupdmgr update");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Updater {
    /// Ubuntu's Firmware Updater, a snap.
    Ubuntu,
    GnomeFirmware,
    /// GNOME Software's list of updates.
    GnomeSoftware,
}

impl Updater {
    /// The ones made for firmware first.
    const ALL: [Self; 3] = [Self::Ubuntu, Self::GnomeFirmware, Self::GnomeSoftware];

    /// `None`: started as a program, because its desktop entry does not open the updates.
    fn desktop_id(self) -> Option<&'static str> {
        match self {
            Self::Ubuntu => Some("firmware-updater_firmware-updater.desktop"),
            Self::GnomeFirmware => Some("org.gnome.Firmware.desktop"),
            Self::GnomeSoftware => None,
        }
    }

    /// Opens its window; nothing is installed before the user asks for it there.
    pub fn open(self) -> Result<(), glib::Error> {
        let context = gdk::Display::default().map(|d| d.app_launch_context());
        let app = match self.desktop_id() {
            Some(id) => installed(id).ok_or_else(|| {
                glib::Error::new(
                    gio::IOErrorEnum::NotFound,
                    &format!(verbatim!("{} is gone"), id),
                )
            })?,
            None => gio::AppInfo::create_from_commandline(
                format!("{GNOME_SOFTWARE} --mode=updates"),
                None,
                gio::AppInfoCreateFlags::NONE,
            )?,
        };
        app.launch(&[], context.as_ref())
    }
}

fn installed(id: &str) -> Option<gio::AppInfo> {
    gio::AppInfo::all()
        .into_iter()
        .find(|app| app.id().is_some_and(|found| found == id))
}

/// The updater to offer. Reads the desktop entries and scans `PATH`: call it from a worker thread.
pub fn find() -> Option<Updater> {
    first(
        |id| installed(id).is_some(),
        || glib::find_program_in_path(GNOME_SOFTWARE).is_some(),
    )
}

fn first(entry: impl Fn(&str) -> bool, software: impl Fn() -> bool) -> Option<Updater> {
    Updater::ALL
        .into_iter()
        .find(|updater| updater.desktop_id().map_or_else(&software, &entry))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_the_updaters_made_for_firmware() {
        let snap = "firmware-updater_firmware-updater.desktop";
        let gnome = "org.gnome.Firmware.desktop";
        let pick = |entries: &[&str], software| first(|id| entries.contains(&id), || software);
        assert_eq!(pick(&[gnome, snap], true), Some(Updater::Ubuntu));
        assert_eq!(pick(&[gnome], true), Some(Updater::GnomeFirmware));
        assert_eq!(pick(&[], true), Some(Updater::GnomeSoftware));
        // The snap's helper entry, which opens nothing.
        let helper = "firmware-updater_firmware-updater-app.desktop";
        assert_eq!(pick(&[helper], false), None);
    }
}
