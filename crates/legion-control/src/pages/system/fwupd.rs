//! Read-only firmware listing from fwupd (`org.freedesktop.fwupd` on the system bus).
//!
//! Only getters are called: `GetDevices`, `GetUpgrades`, `GetRemotes` and the `DaemonVersion`
//! property. They need no authorization and download nothing (fwupd answers from its cached LVFS
//! metadata). Installing is left to the system's own updater ([`super::updater`]). The calls are
//! asynchronous GDBus calls, so the GTK main loop never waits on fwupd, which can take seconds to
//! start on demand.

use futures_util::future::join_all;
use gtk::{gio, glib, prelude::*};

const BUS_NAME: &str = "org.freedesktop.fwupd";
const PATH: &str = "/";
const IFACE: &str = "org.freedesktop.fwupd";
const TIMEOUT_MS: i32 = 30_000;

/// `FwupdDeviceFlags` bits used here (stable in fwupd's ABI).
pub const FLAG_INTERNAL: u64 = 1 << 0;
pub const FLAG_UPDATABLE: u64 = 1 << 1;
pub const FLAG_REQUIRE_AC: u64 = 1 << 3;
pub const FLAG_NEEDS_REBOOT: u64 = 1 << 8;
/// `FwupdVersionFormat::Number`: the version is a bare integer (UEFI ESRT, certificates).
const VERSION_FORMAT_NUMBER: u32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    /// Unix time.
    pub created: Option<u64>,
    pub summary: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    UpToDate,
    Available(Vec<Release>),
    /// The LVFS has no firmware for this device.
    NoReleases,
    /// fwupd could not tell (the device's own update error, or a D-Bus error).
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub vendor: Option<String>,
    pub summary: Option<String>,
    pub version: Option<String>,
    /// The version is fwupd's bare integer (ESRT system firmware: "1883717736"), not a
    /// human version string.
    pub numeric_version: bool,
    pub flags: u64,
    /// First fwupd icon name ("computer", "drive-harddisk", …).
    pub icon: Option<String>,
    pub plugin: Option<String>,
    pub status: Status,
}

impl Device {
    pub fn updatable(&self) -> bool {
        self.flags & FLAG_UPDATABLE != 0
    }

    /// The system firmware (BIOS) comes first in the list.
    pub fn is_system_firmware(&self) -> bool {
        self.plugin.as_deref() == Some("uefi_capsule") && self.name == "System Firmware"
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub daemon_version: Option<String>,
    /// Updatable devices, system firmware first, then devices with updates, then by name.
    pub devices: Vec<Device>,
    /// Devices fwupd knows but cannot update.
    pub others: usize,
    /// Newest modification time of the enabled download remotes' metadata (Unix time).
    pub metadata_time: Option<u64>,
}

impl Report {
    pub fn updates(&self) -> usize {
        self.devices
            .iter()
            .filter(|d| matches!(d.status, Status::Available(_)))
            .count()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// fwupd is neither running nor D-Bus activatable.
    NotInstalled,
    Failed(String),
}

fn remote_name(e: &glib::Error) -> Option<String> {
    gio::DBusError::remote_error(e).map(|s| s.to_string())
}

fn message(e: &glib::Error) -> String {
    let mut e = e.clone();
    gio::DBusError::strip_remote_error(&mut e);
    e.message().to_owned()
}

async fn call(
    conn: &gio::DBusConnection,
    method: &str,
    args: Option<&glib::Variant>,
    reply: &str,
) -> Result<glib::Variant, glib::Error> {
    conn.call_future(
        Some(BUS_NAME),
        PATH,
        IFACE,
        method,
        args,
        glib::VariantTy::new(reply).ok(),
        gio::DBusCallFlags::NONE,
        TIMEOUT_MS,
    )
    .await
}

/// True when fwupd currently owns its name (asking would not start it).
pub async fn is_running() -> bool {
    let Ok(conn) = gio::bus_get_future(gio::BusType::System).await else {
        return false;
    };
    conn.call_future(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some(&(BUS_NAME,).to_variant()),
        glib::VariantTy::new("(b)").ok(),
        gio::DBusCallFlags::NONE,
        5_000,
    )
    .await
    .ok()
    .and_then(|v| v.child_value(0).get::<bool>())
    .unwrap_or(false)
}

/// Lists updatable devices and their available releases.
pub async fn query() -> Result<Report, Error> {
    let conn = gio::bus_get_future(gio::BusType::System)
        .await
        .map_err(|e| Error::Failed(e.message().to_owned()))?;
    let devices = match call(&conn, "GetDevices", None, "(aa{sv})").await {
        Ok(v) => v.child_value(0),
        Err(e) => {
            return Err(match remote_name(&e).as_deref() {
                Some("org.freedesktop.DBus.Error.ServiceUnknown")
                | Some("org.freedesktop.DBus.Error.NameHasNoOwner") => Error::NotInstalled,
                _ => Error::Failed(message(&e)),
            });
        }
    };

    let all: Vec<Device> = (0..devices.n_children())
        .filter_map(|i| parse_device(&devices.child_value(i)))
        .collect();
    let others = all.iter().filter(|d| !d.updatable()).count();
    let updatable: Vec<Device> = all.into_iter().filter(Device::updatable).collect();

    let statuses = join_all(updatable.iter().map(|d| upgrades(&conn, d))).await;
    let mut devices: Vec<Device> = updatable
        .into_iter()
        .zip(statuses)
        .map(|(mut d, status)| {
            d.status = status;
            d
        })
        .collect();
    sort_devices(&mut devices);

    let daemon_version = conn
        .call_future(
            Some(BUS_NAME),
            PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(IFACE, "DaemonVersion").to_variant()),
            glib::VariantTy::new("(v)").ok(),
            gio::DBusCallFlags::NONE,
            TIMEOUT_MS,
        )
        .await
        .ok()
        .and_then(|v| v.child_value(0).as_variant())
        .and_then(|v| v.get::<String>());

    let metadata_time = call(&conn, "GetRemotes", None, "(aa{sv})")
        .await
        .ok()
        .and_then(|v| metadata_time(&v.child_value(0)));

    Ok(Report {
        daemon_version,
        devices,
        others,
        metadata_time,
    })
}

async fn upgrades(conn: &gio::DBusConnection, device: &Device) -> Status {
    match call(
        conn,
        "GetUpgrades",
        Some(&(device.id.as_str(),).to_variant()),
        "(aa{sv})",
    )
    .await
    {
        Ok(v) => {
            let list = v.child_value(0);
            let releases: Vec<Release> = (0..list.n_children())
                .filter_map(|i| parse_release(&list.child_value(i)))
                .collect();
            if releases.is_empty() {
                Status::UpToDate
            } else {
                Status::Available(releases)
            }
        }
        Err(e) => status_for_error(remote_name(&e).as_deref(), &message(&e)),
    }
}

/// fwupd answers "no upgrades" with an error. NothingToDo covers two cases that its (untranslated)
/// message tells apart: "No releases found" (the LVFS has no firmware for the device) and
/// "current version is X: X=same" (nothing newer). NotSupported/NotFound: no firmware either.
pub fn status_for_error(name: Option<&str>, message: &str) -> Status {
    match name {
        Some("org.freedesktop.fwupd.NothingToDo") if message.starts_with("No releases") => {
            Status::NoReleases
        }
        Some("org.freedesktop.fwupd.NothingToDo") => Status::UpToDate,
        Some("org.freedesktop.fwupd.NotSupported" | "org.freedesktop.fwupd.NotFound") => {
            Status::NoReleases
        }
        _ => Status::Unknown(message.to_owned()),
    }
}

fn dict(v: &glib::Variant) -> glib::VariantDict {
    glib::VariantDict::new(Some(v))
}

fn string(d: &glib::VariantDict, key: &str) -> Option<String> {
    d.lookup::<String>(key)
        .ok()
        .flatten()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn parse_device(v: &glib::Variant) -> Option<Device> {
    let d = dict(v);
    Some(Device {
        id: string(&d, "DeviceId")?,
        name: string(&d, "Name")?,
        vendor: string(&d, "Vendor").filter(|v| v != "Unknown"),
        summary: string(&d, "Summary"),
        version: string(&d, "Version"),
        numeric_version: d.lookup::<u32>("VersionFormat").ok().flatten()
            == Some(VERSION_FORMAT_NUMBER),
        flags: d.lookup::<u64>("Flags").ok().flatten().unwrap_or(0),
        icon: d
            .lookup::<Vec<String>>("Icon")
            .ok()
            .flatten()
            .and_then(|i| i.into_iter().next()),
        plugin: string(&d, "Plugin"),
        status: string(&d, "UpdateError")
            .map(Status::Unknown)
            .unwrap_or(Status::UpToDate),
    })
}

fn parse_release(v: &glib::Variant) -> Option<Release> {
    let d = dict(v);
    Some(Release {
        version: string(&d, "Version")?,
        created: d.lookup::<u64>("Created").ok().flatten(),
        summary: string(&d, "Summary"),
    })
}

fn metadata_time(remotes: &glib::Variant) -> Option<u64> {
    (0..remotes.n_children())
        .filter_map(|i| {
            let d = dict(&remotes.child_value(i));
            let enabled = d.lookup::<bool>("Enabled").ok().flatten().unwrap_or(false);
            // Type 1 = download remote (the LVFS); local and directory remotes have no metadata age.
            let download = d.lookup::<u32>("Type").ok().flatten() == Some(1);
            let time = d.lookup::<u64>("ModificationTime").ok().flatten()?;
            (enabled && download && time != u64::MAX && time > 0).then_some(time)
        })
        .max()
}

pub fn sort_devices(devices: &mut [Device]) {
    devices.sort_by(|a, b| {
        let rank = |d: &Device| {
            (
                !d.is_system_firmware(),
                !matches!(d.status, Status::Available(_)),
                d.name.to_lowercase(),
            )
        };
        rank(a).cmp(&rank(b))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, plugin: &str, status: Status) -> Device {
        Device {
            id: name.into(),
            name: name.into(),
            vendor: None,
            summary: None,
            version: None,
            numeric_version: false,
            flags: FLAG_UPDATABLE,
            icon: None,
            plugin: Some(plugin.into()),
            status,
        }
    }

    #[test]
    fn maps_errors_and_sorts() {
        assert_eq!(
            status_for_error(
                Some("org.freedesktop.fwupd.NothingToDo"),
                "current version is 2023: 2023=same"
            ),
            Status::UpToDate
        );
        assert_eq!(
            status_for_error(
                Some("org.freedesktop.fwupd.NothingToDo"),
                "No releases found"
            ),
            Status::NoReleases
        );
        assert_eq!(
            status_for_error(Some("org.freedesktop.fwupd.NotSupported"), "x"),
            Status::NoReleases
        );
        assert_eq!(
            status_for_error(None, "boom"),
            Status::Unknown("boom".into())
        );

        let mut list = vec![
            device("UEFI CA", "uefi_db", Status::UpToDate),
            device("SSD", "nvme", Status::Available(vec![])),
            device("System Firmware", "uefi_capsule", Status::UpToDate),
        ];
        sort_devices(&mut list);
        let names: Vec<_> = list.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["System Firmware", "SSD", "UEFI CA"]);
    }

    #[test]
    fn parses_device_dicts() {
        let dict = glib::VariantDict::new(None);
        dict.insert("DeviceId", "abc");
        dict.insert("Name", "System Firmware");
        dict.insert("Vendor", "Lenovo");
        dict.insert("Flags", 570425643u64);
        dict.insert("Plugin", "uefi_capsule");
        dict.insert("Icon", vec!["computer".to_owned()]);
        dict.insert("Version", "1883717736");
        dict.insert("VersionFormat", 2u32);
        let d = parse_device(&dict.end()).unwrap();
        assert!(d.updatable());
        assert!(d.flags & FLAG_REQUIRE_AC != 0);
        assert!(d.is_system_firmware());
        assert_eq!(d.icon.as_deref(), Some("computer"));
        assert!(d.numeric_version);
    }
}
