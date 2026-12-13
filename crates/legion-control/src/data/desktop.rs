//! What the desktop does about the charger and the power mode: the switch of the adaptive refresh
//! rate ([`crate::refresh`]), and whether GNOME's power mode and the thermal mode are in sync. Needs
//! neither legion-controld nor a password.
//!
//! The switch is a systemd user unit: on = enabled. Everything runs on one worker thread, which asks
//! the desktop only when told to ([`Request::Look`]: start-up, a page that shows it) and otherwise
//! just reads the small status file of the running service.

use std::{
    collections::HashMap,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use legion_control_core::PowerSource;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, fdo::DBusProxy};

use super::Failure;
use crate::refresh::{
    self, Reason, Status, UNIT,
    display::{self, DisplayConfigProxy},
    layout::{self, Rates},
};

/// Between two looks at the status file.
const TICK: Duration = Duration::from_secs(2);
/// How long the service may take to report after it was started, or to end.
const SWITCH_LIMIT: Duration = Duration::from_secs(5);

/// Why the adaptive refresh rate cannot be turned on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshLock {
    /// No unit for it, or a masked one.
    NotInstalled,
    Because(Reason),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AdaptiveRefresh {
    pub on: bool,
    pub lock: Option<RefreshLock>,
    /// What the panel would switch between.
    pub rates: Option<Rates>,
    /// From the service while it runs.
    pub status: Option<Status>,
}

/// GNOME's power mode and the thermal mode: power-profiles-daemon keeps them the same, both ways,
/// through the kernel's platform profile (measured on the 82RG with version 0.30).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSync {
    InSync,
    NotRunning,
    /// Something that does not use the platform profile.
    Other,
}

/// What a look found.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub refresh: AdaptiveRefresh,
    pub sync: ProfileSync,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Look,
    AdaptiveRefresh(bool),
}

#[derive(Debug)]
pub enum DesktopEvent {
    Seen(Seen),
    Status(Option<Status>),
    /// The answer to [`Request::AdaptiveRefresh`], after a [`DesktopEvent::Seen`].
    Switched(Result<(), Failure>),
}

pub type Handle = mpsc::Sender<Request>;

pub fn spawn() -> (Handle, UnboundedReceiver<DesktopEvent>) {
    let (requests_tx, requests) = mpsc::channel();
    let (events, events_rx) = unbounded();
    thread::Builder::new()
        .name("legion-desktop".into())
        .spawn(move || work(&requests, &events))
        .expect("spawning the desktop thread");
    (requests_tx, events_rx)
}

/// Until the app drops one of the channels.
fn work(requests: &Receiver<Request>, events: &UnboundedSender<DesktopEvent>) {
    let mut client = Client::default();
    let path = refresh::status_path();
    let mut status = None;
    let mut request = Some(Request::Look);
    loop {
        let switched = match request {
            Some(Request::AdaptiveRefresh(on)) => Some(client.switch(on)),
            _ => None,
        };
        let now = Status::load(&path);
        // Started or stopped, maybe by somebody else.
        let look = request.is_some() || now.is_some() != status.is_some();
        let seen = look.then(|| DesktopEvent::Seen(client.look(now.clone())));
        let status_event = (!look && now != status).then(|| DesktopEvent::Status(now.clone()));
        status = now;
        let switched = switched.map(DesktopEvent::Switched);
        for event in [seen, status_event, switched].into_iter().flatten() {
            if events.unbounded_send(event).is_err() {
                return;
            }
        }
        request = match requests.recv_timeout(TICK) {
            Ok(request) => Some(request),
            Err(RecvTimeoutError::Timeout) if events.is_closed() => return,
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
    }
}

/// One row of what Enable- and DisableUnitFiles changed: kind, link, target.
type FileChange = (String, String, String);

/// The user's own service manager, on the session bus.
#[zbus::proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait Manager {
    fn get_unit_file_state(&self, name: &str) -> zbus::Result<String>;
    fn enable_unit_files(
        &self,
        names: &[&str],
        runtime: bool,
        force: bool,
    ) -> zbus::Result<(bool, Vec<FileChange>)>;
    fn disable_unit_files(&self, names: &[&str], runtime: bool) -> zbus::Result<Vec<FileChange>>;
    fn reload(&self) -> zbus::Result<()>;
    fn reset_failed_unit(&self, name: &str) -> zbus::Result<()>;
    fn start_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
}

#[derive(Default)]
struct Client {
    session: Option<Connection>,
    system: Option<Connection>,
}

impl Client {
    fn look(&mut self, status: Option<Status>) -> Seen {
        zbus::block_on(async {
            let (on, installed) = match self.manager().await {
                Ok(manager) => unit_state(manager.get_unit_file_state(UNIT).await),
                Err(_) => (false, false),
            };
            let rates = self.rates().await;
            let sync = self.sync().await.unwrap_or_else(|err| {
                tracing::debug!("power profiles: {err}");
                ProfileSync::NotRunning
            });
            Seen {
                refresh: AdaptiveRefresh {
                    on,
                    lock: if installed {
                        rates.err().map(RefreshLock::Because)
                    } else {
                        Some(RefreshLock::NotInstalled)
                    },
                    rates: rates.ok(),
                    status,
                },
                sync,
            }
        })
    }

    /// Turns the service on for this and every later login, or off.
    fn switch(&mut self, on: bool) -> Result<(), Failure> {
        let turned = zbus::block_on(async {
            let manager = self.manager().await?;
            if on {
                manager.enable_unit_files(&[UNIT], false, false).await?;
                manager.reload().await?;
                manager.reset_failed_unit(UNIT).await.ok();
                manager.start_unit(UNIT, "replace").await?;
            } else {
                manager.disable_unit_files(&[UNIT], false).await?;
                manager.reload().await?;
                manager.stop_unit(UNIT, "replace").await?;
            }
            zbus::Result::Ok(())
        });
        let result = turned
            .map_err(|err| Failure::Refused(err.to_string()))
            .and_then(|()| {
                // systemd only queued it. The file comes and goes with the service.
                let path = refresh::status_path();
                let start = Instant::now();
                while Status::load(&path).is_some() != on {
                    if start.elapsed() > SWITCH_LIMIT {
                        return Err(Failure::NoAnswer);
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                Ok(())
            });
        if on && result.is_err() {
            // Not a switch that is on and does nothing.
            let _ = self.switch(false);
        }
        result
    }

    /// The panel's two rates, or why there are none to switch between.
    async fn rates(&mut self) -> Result<Rates, Reason> {
        let state = async {
            let config = DisplayConfigProxy::connect(self.session().await?).await?;
            let state = config.get_current_state().await?;
            let allowed = config.apply_monitors_config_allowed().await;
            zbus::Result::Ok((state, allowed.unwrap_or(true)))
        };
        match state.await {
            Ok((_, false)) => Err(Reason::NotAllowed),
            Ok((state, true)) => layout::rates(&state).map_err(Reason::from),
            Err(err) => {
                tracing::debug!("no display configuration: {err}");
                Err(Reason::NoDesktop)
            }
        }
    }

    async fn sync(&mut self) -> zbus::Result<ProfileSync> {
        if self.system.is_none() {
            self.system = Some(display::system_bus().await?);
        }
        let Some(system) = &self.system else {
            return Ok(ProfileSync::NotRunning);
        };
        let bus = DBusProxy::new(system).await?;
        // The name since version 0.20, and the one before. Asking must not start it.
        for (name, path) in [
            (
                "org.freedesktop.UPower.PowerProfiles",
                "/org/freedesktop/UPower/PowerProfiles",
            ),
            ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles"),
        ] {
            if !bus.name_has_owner(name.try_into()?).await? {
                continue;
            }
            let service = zbus::Proxy::new(system, name, path, name).await?;
            let profiles: Vec<HashMap<String, OwnedVariant>> =
                service.get_property("Profiles").await?;
            return Ok(sync_by(&profiles));
        }
        Ok(ProfileSync::NotRunning)
    }

    async fn session(&mut self) -> zbus::Result<&Connection> {
        if self.session.is_none() {
            self.session = Some(display::session_bus().await?);
        }
        self.session
            .as_ref()
            .ok_or_else(|| zbus::Error::Failure("no session bus".into()))
    }

    async fn manager(&mut self) -> zbus::Result<ManagerProxy<'static>> {
        ManagerProxy::new(self.session().await?).await
    }
}

/// Whether the unit is enabled, and whether it can be.
fn unit_state(state: zbus::Result<String>) -> (bool, bool) {
    match state.as_deref() {
        Ok("enabled" | "enabled-runtime") => (true, true),
        Ok("masked" | "masked-runtime") | Err(_) => (false, false),
        Ok(_) => (false, true),
    }
}

/// `PlatformDriver`, or in older versions `Driver`, says what a profile is made of.
fn sync_by(profiles: &[HashMap<String, OwnedVariant>]) -> ProfileSync {
    let uses_platform_profile = |profile: &HashMap<String, OwnedVariant>| {
        ["PlatformDriver", "Driver"].iter().any(|key| {
            let driver = profile.get(*key).and_then(|v| <&str>::try_from(v).ok());
            driver == Some("platform_profile")
        })
    };
    if profiles.iter().any(uses_platform_profile) {
        ProfileSync::InSync
    } else {
        ProfileSync::Other
    }
}

/// The adaptive refresh rate as the Graphics page and the Dashboard show it.
#[derive(Clone, Debug, PartialEq)]
pub struct AdaptiveView {
    pub on: bool,
    /// It can always be turned off.
    pub can_switch: bool,
    /// (plugged in, on battery), in whole Hz.
    pub rates: Option<(u32, u32)>,
    pub line: Option<AdaptiveLine>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdaptiveLine {
    /// It cannot be turned on.
    Locked(RefreshLock),
    /// It switches as soon as this is over.
    Waiting(Reason),
    /// It left the rate alone this time.
    NotSwitched(Reason),
    /// On, but nothing follows the charger.
    NotRunning,
    /// Another rate was picked by hand.
    Picked(PowerSource),
}

impl AdaptiveRefresh {
    /// `pending`: the position the switch was just put in.
    pub fn view(&self, pending: Option<bool>) -> AdaptiveView {
        let on = pending.unwrap_or(self.on);
        let locked = self.lock.map(AdaptiveLine::Locked);
        let line = match (&self.status, pending) {
            (_, Some(_)) => None,
            _ if !self.on => locked,
            (None, None) => locked.or(Some(AdaptiveLine::NotRunning)),
            (Some(status), None) => match (status.reason, status.acted_on) {
                (Some(reason), _) if reason.is_waiting() => Some(AdaptiveLine::Waiting(reason)),
                (Some(reason), _) => Some(AdaptiveLine::NotSwitched(reason)),
                (None, Some(source)) if status.picked => Some(AdaptiveLine::Picked(source)),
                (None, _) => None,
            },
        };
        AdaptiveView {
            on,
            can_switch: pending.is_none() && (self.on || self.lock.is_none()),
            rates: self.rates.map(|r| {
                let whole = |hz: f64| hz.round() as u32;
                (whole(r.plugged_in), whole(r.on_battery))
            }),
            line,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refresh::layout::testing::props;

    #[test]
    fn enabled_is_on() {
        let state = |name: &str| unit_state(Ok(name.to_owned()));
        assert_eq!(state("enabled"), (true, true));
        assert_eq!(state("enabled-runtime"), (true, true));
        assert_eq!(state("disabled"), (false, true));
        assert_eq!(state("masked"), (false, false));
        let missing = Err(zbus::Error::Failure("No such file or directory".into()));
        assert_eq!(unit_state(missing), (false, false));
    }

    #[test]
    fn in_sync_only_through_the_platform_profile() {
        // Version 0.30 on the 82RG, 0.13, a desktop without a platform profile, tuned-ppd.
        let now = [
            ("Driver", "multiple"),
            ("PlatformDriver", "platform_profile"),
        ];
        for (profile, sync) in [
            (&now[..], ProfileSync::InSync),
            (&[("Driver", "platform_profile")], ProfileSync::InSync),
            (
                &[("Driver", "multiple"), ("CpuDriver", "amd_pstate")],
                ProfileSync::Other,
            ),
            (&[("Driver", "tuned")], ProfileSync::Other),
            (&[], ProfileSync::Other),
        ] {
            let profile: Vec<_> = profile.iter().map(|(k, v)| (*k, (*v).into())).collect();
            assert_eq!(sync_by(&[props(&profile)]), sync, "{profile:?}");
        }
        assert_eq!(sync_by(&[]), ProfileSync::Other);
    }

    #[test]
    fn every_state_has_its_line() {
        let rates = Some(Rates {
            plugged_in: 165.004,
            on_battery: 59.94,
        });
        let off = AdaptiveRefresh {
            rates,
            ..AdaptiveRefresh::default()
        };
        let view = off.view(None);
        assert_eq!((view.on, view.can_switch, view.line), (false, true, None));
        assert_eq!(view.rates, Some((165, 60)));

        // In flight: the new position, and nothing to say yet.
        let view = off.view(Some(true));
        assert_eq!((view.on, view.can_switch, view.line), (true, false, None));

        for lock in [
            RefreshLock::NotInstalled,
            RefreshLock::Because(Reason::NoDesktop),
        ] {
            let locked = AdaptiveRefresh {
                lock: Some(lock),
                ..AdaptiveRefresh::default()
            };
            let view = locked.view(None);
            let line = Some(AdaptiveLine::Locked(lock));
            assert_eq!((view.on, view.can_switch, view.line), (false, false, line));
            // On from another desktop: it can be turned off.
            let on = AdaptiveRefresh { on: true, ..locked };
            let view = on.view(None);
            assert_eq!((view.on, view.can_switch, view.line), (true, true, line));
        }

        let on = |status: Option<Status>| {
            let refresh = AdaptiveRefresh {
                on: true,
                rates,
                lock: None,
                status,
            };
            let view = refresh.view(None);
            assert!(view.on && view.can_switch);
            view.line
        };
        assert_eq!(on(None), Some(AdaptiveLine::NotRunning));
        let status = |reason, picked| {
            Some(Status {
                reason,
                picked,
                acted_on: Some(PowerSource::Battery),
                ..Status::default()
            })
        };
        assert_eq!(on(status(None, false)), None);
        assert_eq!(
            on(status(None, true)),
            Some(AdaptiveLine::Picked(PowerSource::Battery))
        );
        assert_eq!(
            on(status(Some(Reason::PanelOff), false)),
            Some(AdaptiveLine::Waiting(Reason::PanelOff))
        );
        assert_eq!(
            on(status(Some(Reason::Refused), false)),
            Some(AdaptiveLine::NotSwitched(Reason::Refused))
        );
    }
}
