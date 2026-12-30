//! What the desktop does about the charger, the power mode and the battery: the switch of the
//! adaptive refresh rate ([`crate::refresh`]), whether GNOME's power mode and the thermal mode are in
//! sync, and GNOME's “Preserve Battery Health” ([`ChargeLimit`], UPower's). Needs neither
//! legion-controld nor a password.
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
use legion_control_core::{BatteryMode, PowerSource, read::Sysfs};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, fdo::DBusProxy, proxy::CacheProperties};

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
/// through the kernel's platform profile (measured on the 82RG with version 0.30). A change of the
/// thermal mode that it misses is made up for by the service (`profile_sync` of legion-controld).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSync {
    InSync,
    NotRunning,
    /// Something that does not use the platform profile.
    Other,
}

/// UPower's charge limit of the laptop's battery, which GNOME Settings shows as “Preserve battery
/// health” (Power › Battery Charging). From UPower's properties, which anybody may read; its own
/// file is root's (the service reads that one).
///
/// While it is on, UPower sets the limit again at each of its starts. On a battery whose only limit
/// is `charge_types` (UPower 1.90.10 and newer) that is `Long_Life`, Conservation: a Normal or Rapid
/// charge chosen in the app lasts until the next start ([`super::UiModel::charge_limit_takes_back`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChargeLimit {
    /// `ChargeThresholdSupported`: UPower can limit this battery.
    pub supported: bool,
    /// `ChargeThresholdEnabled`: the switch is on.
    pub enabled: bool,
    /// `ChargeStrategy` where UPower has it (1.91.6 and newer): the active `charge_types` as its
    /// flag ([`ChargeLimit::strategy_mode`]). UPower reads it from the battery and does not store
    /// it, so a strategy set through UPower (`SetChargeStrategy`) is a change while the system runs,
    /// which the service takes as the choice, and is not set again at UPower's start: only the
    /// switch is. For the log.
    pub strategy: Option<u32>,
}

impl ChargeLimit {
    /// The charging mode that [`Self::strategy`] names: 8 Fast, 16 Standard, 128 Long-life (UPower's
    /// `UpDeviceChargeStrategies`); `None` for its other values.
    pub fn strategy_mode(&self) -> Option<BatteryMode> {
        match self.strategy? {
            8 => Some(BatteryMode::Rapid),
            16 => Some(BatteryMode::Normal),
            128 => Some(BatteryMode::Conservation),
            _ => None,
        }
    }
}

/// What a look found.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub refresh: AdaptiveRefresh,
    pub sync: ProfileSync,
    /// `None` without UPower, or where it does not know the battery whose charging modes the app
    /// shows (BAT0 or BAT1), or does not have these properties.
    pub charge_limit: Option<ChargeLimit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Look,
    AdaptiveRefresh(bool),
    /// Turns GNOME's “Preserve Battery Health” off, through UPower's own method (and its polkit
    /// action, `org.freedesktop.UPower.enable-charging-limit`). Only when the user asked for it.
    ChargeLimitOff,
}

#[derive(Debug)]
pub enum DesktopEvent {
    Seen(Seen),
    Status(Option<Status>),
    /// The answer to [`Request::AdaptiveRefresh`], after a [`DesktopEvent::Seen`].
    Switched(Result<(), Failure>),
    /// The answer to [`Request::ChargeLimitOff`], after a [`DesktopEvent::Seen`].
    ChargeLimitOff(Result<(), Failure>),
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
    let mut client = Client {
        battery: battery_name(&Sysfs::from_env()),
        ..Client::default()
    };
    let path = refresh::status_path();
    let mut status = None;
    let mut request = Some(Request::Look);
    loop {
        let switched = match request {
            Some(Request::AdaptiveRefresh(on)) => Some(client.switch(on)),
            _ => None,
        };
        let limit_off = match request {
            Some(Request::ChargeLimitOff) => Some(client.charge_limit_off()),
            _ => None,
        };
        let now = Status::load(&path);
        // Started or stopped, maybe by somebody else.
        let look = request.is_some() || now.is_some() != status.is_some();
        let seen = look.then(|| DesktopEvent::Seen(client.look(now.clone())));
        let status_event = (!look && now != status).then(|| DesktopEvent::Status(now.clone()));
        status = now;
        let switched = switched.map(DesktopEvent::Switched);
        let limit_off = limit_off.map(DesktopEvent::ChargeLimitOff);
        for event in [seen, status_event, switched, limit_off]
            .into_iter()
            .flatten()
        {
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

/// The name of the battery whose charging modes the app shows (BAT0 or BAT1), which is UPower's
/// `NativePath` of it. None on a fake tree: UPower's battery is the real one.
fn battery_name(sysfs: &Sysfs) -> Option<String> {
    if !sysfs.is_live() {
        return None;
    }
    let file = sysfs.charge_types_path()?;
    Some(file.parent()?.file_name()?.to_str()?.to_owned())
}

/// UPower's daemon, on the system bus.
#[zbus::proxy(
    interface = "org.freedesktop.UPower",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower"
)]
trait Upower {
    fn enumerate_devices(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
}

/// One of UPower's devices (`/org/freedesktop/UPower/devices/…`).
#[zbus::proxy(
    interface = "org.freedesktop.UPower.Device",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower/devices/DisplayDevice"
)]
trait UpowerDevice {
    /// Turns the charge limit on or off. polkit's `org.freedesktop.UPower.enable-charging-limit`:
    /// the user of the active session without a password.
    #[zbus(allow_interactive_auth)]
    fn enable_charge_threshold(&self, charge_threshold: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn native_path(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn charge_threshold_supported(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn charge_threshold_enabled(&self) -> zbus::Result<bool>;
}

const UPOWER: &str = "org.freedesktop.UPower";

#[derive(Default)]
struct Client {
    session: Option<Connection>,
    system: Option<Connection>,
    /// [`battery_name`], found once.
    battery: Option<String>,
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
            let charge_limit = self.charge_limit().await.unwrap_or_else(|err| {
                tracing::debug!("UPower's charge limit: {err}");
                None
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
                charge_limit,
            }
        })
    }

    /// GNOME's “Preserve Battery Health” of the laptop's battery, as UPower tells it.
    async fn charge_limit(&mut self) -> zbus::Result<Option<ChargeLimit>> {
        let Some(device) = self.upower_battery().await? else {
            return Ok(None);
        };
        // Not there before UPower 1.91.6.
        let strategy = device
            .inner()
            .get_property::<u32>("ChargeStrategy")
            .await
            .ok();
        let limit = ChargeLimit {
            supported: device.charge_threshold_supported().await?,
            enabled: device.charge_threshold_enabled().await?,
            strategy,
        };
        if let Some(strategy) = limit.strategy {
            let mode = limit.strategy_mode();
            tracing::debug!("UPower's charge strategy: {strategy} ({mode:?})");
        }
        Ok(Some(limit))
    }

    /// Turns it off, at the user's request. UPower then writes a `charge_types` of its own (in 1.91
    /// Fast where the battery has it, else Standard), so the app sets the user's mode again
    /// afterwards.
    fn charge_limit_off(&mut self) -> Result<(), Failure> {
        let off = zbus::block_on(async {
            let device = self
                .upower_battery()
                .await?
                .ok_or_else(|| zbus::Error::Failure("UPower does not know the battery".into()))?;
            device.enable_charge_threshold(false).await
        });
        off.map_err(|err| match &err {
            zbus::Error::MethodError(name, ..)
                if name.as_str() == "org.freedesktop.DBus.Error.AccessDenied" =>
            {
                Failure::NotAuthorized
            }
            zbus::Error::MethodError(_, Some(text), _) => Failure::Refused(text.clone()),
            _ => Failure::Refused(err.to_string()),
        })
    }

    /// UPower's device of the laptop's battery: the one whose `NativePath` is its name. `None`
    /// while UPower does not run: asking must not start it.
    async fn upower_battery(&mut self) -> zbus::Result<Option<UpowerDeviceProxy<'static>>> {
        let Some(name) = self.battery.clone() else {
            return Ok(None);
        };
        let system = self.system().await?;
        let bus = DBusProxy::new(system).await?;
        if !bus.name_has_owner(UPOWER.try_into()?).await? {
            return Ok(None);
        }
        let upower = UpowerProxy::builder(system)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        for path in upower.enumerate_devices().await? {
            let device = UpowerDeviceProxy::builder(system)
                .path(path)
                .cache_properties(CacheProperties::No)
                .build()
                .await?;
            if device.native_path().await.ok().as_deref() == Some(name.as_str()) {
                return Ok(Some(device));
            }
        }
        Ok(None)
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
        let system = self.system().await?;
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

    async fn system(&mut self) -> zbus::Result<&Connection> {
        if self.system.is_none() {
            self.system = Some(display::system_bus().await?);
        }
        self.system
            .as_ref()
            .ok_or_else(|| zbus::Error::Failure("no system bus".into()))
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

    /// Reads GNOME's “Preserve Battery Health” of this laptop's battery from the real UPower, and
    /// changes nothing: `cargo test -p legion-control upowers_charge_limit -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn reads_upowers_charge_limit() {
        let mut client = Client {
            battery: battery_name(&Sysfs::new("/")),
            ..Client::default()
        };
        let limit = zbus::block_on(client.charge_limit());
        eprintln!("battery {:?}: {limit:?}", client.battery);
        assert!(limit.unwrap().is_some());
    }

    /// UPower's flags of `ChargeStrategy` (1.91.6) for the three values of `charge_types`.
    #[test]
    fn upowers_charge_strategy_names_the_mode() {
        let limit = |strategy| ChargeLimit {
            supported: true,
            enabled: false,
            strategy,
        };
        assert_eq!(limit(Some(8)).strategy_mode(), Some(BatteryMode::Rapid));
        assert_eq!(limit(Some(16)).strategy_mode(), Some(BatteryMode::Normal));
        assert_eq!(
            limit(Some(128)).strategy_mode(),
            Some(BatteryMode::Conservation)
        );
        // Unknown, N/A, Trickle, Adaptive, Custom, Bypass; an older UPower.
        for other in [1, 2, 4, 32, 64, 256] {
            assert_eq!(limit(Some(other)).strategy_mode(), None, "{other}");
        }
        assert_eq!(limit(None).strategy_mode(), None);
    }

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
