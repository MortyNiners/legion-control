//! `org.gnome.Mutter.DisplayConfig`, the interface GNOME Settings uses for its Displays page.

use std::time::Duration;

use zbus::{Connection, proxy::CacheProperties};

use super::layout::{Change, Placed, Properties, State};

/// A compositor that takes longer is in trouble of its own.
pub const CALL_LIMIT: Duration = Duration::from_secs(5);

/// The method that changes the layout for this session only. Checked in the sources of Mutter 50.1
/// (src/backends/meta-monitor-manager.c): only 2, "persistent", calls
/// `request_persistent_confirmation`, which brings up the "Keep changes?" dialog, and only the
/// answer to that writes monitors.xml (`meta_monitor_manager_confirm_configuration`).
const TEMPORARY: u32 = 1;

#[zbus::proxy(
    interface = "org.gnome.Mutter.DisplayConfig",
    default_service = "org.gnome.Mutter.DisplayConfig",
    default_path = "/org/gnome/Mutter/DisplayConfig"
)]
pub trait DisplayConfig {
    fn get_current_state(&self) -> zbus::Result<State>;
    fn apply_monitors_config(
        &self,
        serial: u32,
        method: u32,
        logical_monitors: &[Placed],
        properties: &Properties,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    fn monitors_changed(&self) -> zbus::Result<()>;
    #[zbus(property)]
    fn apply_monitors_config_allowed(&self) -> zbus::Result<bool>;
    /// 0 = on, above = the screens are blanked, below = not supported.
    #[zbus(property)]
    fn power_save_mode(&self) -> zbus::Result<i32>;
}

impl<'a> DisplayConfigProxy<'a> {
    pub async fn connect(conn: &Connection) -> zbus::Result<DisplayConfigProxy<'a>> {
        Self::builder(conn)
            .cache_properties(CacheProperties::No)
            .build()
            .await
    }

    /// The one call that changes something.
    pub async fn apply(&self, change: &Change) -> zbus::Result<()> {
        let Change {
            serial,
            logical,
            properties,
            ..
        } = change;
        self.apply_monitors_config(*serial, TEMPORARY, logical, properties)
            .await
    }
}

pub async fn session_bus() -> zbus::Result<Connection> {
    zbus::connection::Builder::session()
        .method_timeout(CALL_LIMIT)
        .build()
        .await
}

pub async fn system_bus() -> zbus::Result<Connection> {
    zbus::connection::Builder::system()
        .method_timeout(CALL_LIMIT)
        .build()
        .await
}

/// The D-Bus name of an error answer.
pub fn error_name(err: &zbus::Error) -> Option<String> {
    match err {
        zbus::Error::MethodError(name, ..) => Some(name.to_string()),
        zbus::Error::FDO(err) => Some(zbus::DBusError::name(&**err).to_string()),
        _ => None,
    }
}
