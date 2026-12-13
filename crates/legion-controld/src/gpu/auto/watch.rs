//! What wakes the loop before its timer besides the kernel's events ([`legion_control_core::uevents`]): logind.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tracing::{debug, warn};
use zbus::OwnedObjectPath;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;
use zbus::proxy::CacheProperties;
use zbus::{Connection, MatchRule, MessageStream};
use zruntime::{Event, SharedRuntime};

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
/// The seat of the laptop's own screen and keyboard; the path is fixed.
const SEAT_PATH: &str = "/org/freedesktop/login1/seat/seat0";
/// logind answers at once or is in trouble; the lock must not wait for it.
const LOGIND_LIMIT: Duration = Duration::from_secs(2);

#[zbus::proxy(
    interface = "org.freedesktop.login1.Seat",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1/seat/seat0"
)]
trait Seat {
    /// The session in front: its ID and path, an empty ID for none.
    #[zbus(property)]
    fn active_session(&self) -> zbus::Result<(String, OwnedObjectPath)>;
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Session",
    default_service = "org.freedesktop.login1"
)]
trait Session {
    #[zbus(property)]
    fn class(&self) -> zbus::Result<String>;
    #[zbus(property, name = "Type")]
    fn kind(&self) -> zbus::Result<String>;
    /// The user's ID and path.
    #[zbus(property)]
    fn user(&self) -> zbus::Result<(u32, OwnedObjectPath)>;
    /// When it started, in microseconds of CLOCK_MONOTONIC.
    #[zbus(property)]
    fn timestamp_monotonic(&self) -> zbus::Result<u64>;
}

/// Who is in front of the laptop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Front {
    pub session: Login,
    /// logind's process: it opens the DRM card nodes for the compositor.
    pub logind: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Login {
    Greeter,
    /// A graphical session of a user; `since` in CLOCK_MONOTONIC.
    User {
        uid: u32,
        since: Duration,
    },
    /// No session, a text console, or not known.
    #[default]
    None,
}

impl Login {
    /// By class and type, not by user ID: the login screen may run as any user.
    fn new(class: &str, kind: &str, uid: u32, since: Duration) -> Self {
        let graphical = matches!(kind, "wayland" | "x11" | "mir");
        match class {
            "greeter" => Self::Greeter,
            // "user", "user-early", "user-light", ...
            _ if class.starts_with("user") && graphical => Self::User { uid, since },
            _ => Self::None,
        }
    }
}

/// logind over the system bus.
pub struct Logind {
    conn: Connection,
    runtime: SharedRuntime,
}

impl Logind {
    /// Wakes the loop for logins, logouts, session switches, suspend and resume from now on.
    pub async fn watch(
        conn: &Connection,
        runtime: &SharedRuntime,
        wake: Arc<Event>,
    ) -> zbus::Result<Self> {
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(LOGIND)
            .path_namespace(LOGIND_PATH)
            .build()?;
        let mut signals = MessageStream::for_match_rule(rule, conn, None).await?;
        runtime
            .spawn("logind watcher", async move {
                loop {
                    let next = std::future::poll_fn(|cx| {
                        futures_core::Stream::poll_next(Pin::new(&mut signals), cx)
                    });
                    let Some(Ok(signal)) = next.await else {
                        // The connection ended; the loop notices that itself.
                        wake.notify(usize::MAX);
                        return;
                    };
                    let header = signal.header();
                    let member = header.member().map(|m| m.as_str()).unwrap_or_default();
                    let path = header.path().map(|p| p.as_str()).unwrap_or_default();
                    if is_login_event(member, path) {
                        wake.notify(usize::MAX);
                    }
                }
            })
            .detach();
        Ok(Self {
            conn: conn.clone(),
            runtime: runtime.clone(),
        })
    }

    /// The session in front and logind's process; nothing of it when logind does not answer.
    pub async fn front(&self) -> Front {
        let asked = self.runtime.timeout(LOGIND_LIMIT, async {
            let logind = self.process().await.ok();
            (logind, self.login().await)
        });
        match asked.await {
            Ok((logind, login)) => Front {
                session: login.unwrap_or_else(|err| {
                    debug!("logind does not say which session is active: {err}");
                    Login::None
                }),
                logind,
            },
            Err(_) => {
                warn!("logind does not answer");
                Front::default()
            }
        }
    }

    async fn process(&self) -> zbus::Result<u32> {
        let bus = DBusProxy::new(&self.conn).await?;
        let name = BusName::try_from(LOGIND)?;
        Ok(bus.get_connection_unix_process_id(name).await?)
    }

    async fn login(&self) -> zbus::Result<Login> {
        let seat = SeatProxy::builder(&self.conn)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        let (id, path) = seat.active_session().await?;
        if id.is_empty() {
            return Ok(Login::None);
        }
        let session = SessionProxy::builder(&self.conn)
            .path(path)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        Ok(Login::new(
            &session.class().await?,
            &session.kind().await?,
            session.user().await?.0,
            Duration::from_micros(session.timestamp_monotonic().await?),
        ))
    }
}

fn is_login_event(member: &str, path: &str) -> bool {
    match member {
        "SessionNew" | "SessionRemoved" | "PrepareForSleep" => true,
        // ActiveSession.
        "PropertiesChanged" => path == SEAT_PATH,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_are_told_apart_by_class_and_type() {
        let since = Duration::from_secs(17);
        let user = Login::User { uid: 1000, since };
        for (class, kind, login) in [
            ("greeter", "wayland", Login::Greeter),
            ("greeter", "x11", Login::Greeter),
            ("user", "wayland", user),
            ("user", "x11", user),
            ("user-early", "wayland", user),
            ("user", "tty", Login::None),
            ("user", "unspecified", Login::None),
            ("manager", "unspecified", Login::None),
            // A separate lock screen is no new login: the lock stays as it is.
            ("lock-screen", "wayland", Login::None),
            ("", "", Login::None),
        ] {
            let found = Login::new(class, kind, 1000, since);
            assert_eq!(found, login, "{class} {kind}");
        }
    }

    #[test]
    fn logins_and_resume_wake_the_loop() {
        let manager = "/org/freedesktop/login1";
        for member in ["SessionNew", "SessionRemoved", "PrepareForSleep"] {
            assert!(is_login_event(member, manager), "{member}");
        }
        assert!(is_login_event("PropertiesChanged", SEAT_PATH));
        assert!(!is_login_event(
            "PropertiesChanged",
            "/org/freedesktop/login1/session/_32"
        ));
        assert!(!is_login_event("UserNew", manager));
    }
}
