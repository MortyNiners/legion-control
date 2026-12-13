//! Adaptive refresh rate (docs/DESIGN.md 5.1): the built-in panel at its highest rate when
//! plugged in and at about 60 Hz on battery. Off by default.
//!
//! It is this program run without a window ([`FLAG`], [`service`]) by a systemd user unit
//! ([`UNIT`]), from login, whether or not the app is open. The unit being enabled *is* the setting;
//! the app's side of the switch is `crate::data::desktop`. The rate goes through Mutter's
//! D-Bus interface ([`display`]), because on Wayland only the compositor can change it; what is
//! asked for is worked out in [`layout`]. The service keeps its status, which is also its memory
//! across a restart, in the unit's runtime directory: that is gone with the session. Once per session
//! it also puts the rate for the charger into Mutter's saved layout ([`saved`]), which the next login
//! starts with.

pub mod display;
pub mod layout;
pub mod saved;
pub mod service;

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use gtk::glib;
use legion_control_core::PowerSource;
use serde::{Deserialize, Serialize};

use self::layout::Blocked;

/// Installed under /usr/lib/systemd/user, enabled by the switch.
pub const UNIT: &str = "legion-control-refresh-rate.service";
/// The argument the unit runs this program with.
pub const FLAG: &str = "--refresh-rate-service";
/// `RuntimeDirectory=` of the unit.
const RUNTIME_DIR: &str = "legion-control-refresh-rate";
const STATUS_FILE: &str = "status.json";
const VERSION: u32 = 1;

/// Why the panel does not run at the rate for the power source.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    PowerUnknown,
    /// Nobody offers Mutter's interface: another desktop.
    NoDesktop,
    /// The administrator's monitor policy.
    NotAllowed,
    NoPanel,
    PanelOff,
    Mirrored,
    /// Somebody changed the display settings a moment ago, and GNOME may still take them back.
    JustChanged,
    OneRate,
    Layout,
    /// Mutter said no.
    Refused,
}

impl Reason {
    /// It switches as soon as this is over; otherwise at the next change of power source.
    pub fn is_waiting(self) -> bool {
        matches!(
            self,
            Self::PowerUnknown
                | Self::NoDesktop
                | Self::PanelOff
                | Self::Mirrored
                | Self::JustChanged
        )
    }
}

impl From<Blocked> for Reason {
    fn from(blocked: Blocked) -> Self {
        match blocked {
            Blocked::NoPanel => Self::NoPanel,
            Blocked::PanelOff => Self::PanelOff,
            Blocked::Mirrored => Self::Mirrored,
            Blocked::OneRate => Self::OneRate,
            Blocked::Layout => Self::Layout,
        }
    }
}

/// What the service reports, and all it has to remember.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub version: u32,
    /// `None`: all is as it should be.
    pub reason: Option<Reason>,
    /// The power source last acted on; `None` while that is still to come.
    pub acted_on: Option<PowerSource>,
    /// The panel's mode as the service left it.
    pub mode: Option<String>,
    /// Somebody picked another mode since, which stays until the next change of power source.
    pub picked: bool,
    /// The saved layout was seen to in this session ([`saved`]): written, right already, or left
    /// alone for a reason that is in the log.
    #[serde(default)]
    pub saved_layout: bool,
}

impl Status {
    pub fn load(path: &Path) -> Option<Self> {
        let status: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        (status.version == VERSION).then_some(status)
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec(self).map_err(io::Error::other)?)?;
        fs::rename(&tmp, path)
    }
}

pub fn status_path() -> PathBuf {
    glib::user_runtime_dir().join(RUNTIME_DIR).join(STATUS_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_round_trips() {
        let dir = std::env::temp_dir().join(format!("lc-refresh-test-{}", std::process::id()));
        let path = dir.join(RUNTIME_DIR).join(STATUS_FILE);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(Status::load(&path), None);
        for reason in [None, Some(Reason::PanelOff), Some(Reason::PowerUnknown)] {
            let status = Status {
                version: VERSION,
                reason,
                acted_on: Some(PowerSource::PluggedIn),
                mode: Some("2560x1600@165.004+vrr".into()),
                picked: true,
                saved_layout: reason.is_none(),
            };
            status.save(&path).unwrap();
            assert_eq!(Status::load(&path), Some(status));
        }
        // Written before the saved layout was seen to: that is still to be done.
        fs::write(
            &path,
            r#"{"version":1,"acted_on":"plugged-in","picked":false}"#,
        )
        .unwrap();
        let status = Status::load(&path).unwrap();
        assert_eq!(status.acted_on, Some(PowerSource::PluggedIn));
        assert!(!status.saved_layout);
        // Another version's, or not ours at all.
        for text in [r#"{"version":2,"picked":false}"#, "not json", ""] {
            fs::write(&path, text).unwrap();
            assert_eq!(Status::load(&path), None, "{text}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_unit_runs_this_for_the_session() {
        let unit = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/legion-control-refresh-rate.service"
        ));
        let has = |line: &str| assert!(unit.lines().any(|l| l == line), "{line}");
        has(&format!("ExecStart=/usr/local/bin/legion-control {FLAG}"));
        has(&format!("RuntimeDirectory={RUNTIME_DIR}"));
        // Kept for an update within the session, gone with it: a login starts afresh.
        has("RuntimeDirectoryPreserve=restart");
        has("PartOf=graphical-session.target");
        has("WantedBy=graphical-session.target");
        // The kernel's event socket (charger) and the two buses.
        has("RestrictAddressFamilies=AF_UNIX AF_NETLINK");
        // It writes the saved layout, ~/.config/monitors.xml.
        assert!(!unit.contains("ProtectHome"));
    }
}
