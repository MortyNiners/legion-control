//! Authorization through polkit (`org.freedesktop.PolicyKit1.Authority.CheckAuthorization`).
//! Fails closed: any error talking to polkit denies the request.

use std::collections::HashMap;

use legion_control_core::{ControlError, ids};
use zbus::names::UniqueName;
use zbus::proxy::CacheProperties;
use zbus::{Connection, Variant, proxy};

/// `CheckAuthorizationFlags.AllowUserInteraction`: let polkit ask the user's agent for a password.
const ALLOW_USER_INTERACTION: u32 = 1;

#[proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority"
)]
trait Authority {
    /// Returns `(is_authorized, is_challenge, details)`.
    fn check_authorization(
        &self,
        subject: &(&str, HashMap<&str, Variant<'_>>),
        action_id: &str,
        details: &HashMap<&str, &str>,
        flags: u32,
        cancellation_id: &str,
    ) -> zbus::Result<(bool, bool, HashMap<String, String>)>;
}

pub struct Polkit {
    authority: AuthorityProxy<'static>,
}

impl Polkit {
    pub async fn new(system_bus: &Connection) -> zbus::Result<Self> {
        let authority = AuthorityProxy::builder(system_bus)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        Ok(Self { authority })
    }

    /// Checks [`ids::POLKIT_ACTION_CHANGE`] for the bus client `sender`. With `interactive`,
    /// polkit may first ask the user to authenticate. The D-Bus specification allows that only
    /// when the caller set `ALLOW_INTERACTIVE_AUTH` on its message, so scripts and other
    /// non-interactive callers get a plain refusal instead of a password dialog.
    pub async fn check(
        &self,
        sender: &UniqueName<'_>,
        interactive: bool,
    ) -> Result<(), ControlError> {
        // The subject is the caller's unique bus name: polkit resolves it to a process and session
        // itself, so the caller cannot claim to be someone else.
        let subject = (
            "system-bus-name",
            HashMap::from([("name", Variant::from(sender.as_str()))]),
        );
        let reply = self
            .authority
            .check_authorization(
                &subject,
                ids::POLKIT_ACTION_CHANGE,
                &HashMap::new(),
                if interactive {
                    ALLOW_USER_INTERACTION
                } else {
                    0
                },
                "",
            )
            .await;
        match reply {
            Ok((true, _, _)) => Ok(()),
            Ok((false, _, _)) => Err(ControlError::NotAuthorized),
            Err(err) => {
                tracing::warn!(%sender, "polkit check failed, denying: {err}");
                Err(ControlError::NotAuthorized)
            }
        }
    }
}
