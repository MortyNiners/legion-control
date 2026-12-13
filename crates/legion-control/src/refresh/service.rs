//! The service without a window: follows the charger and sets the panel's rate.
//!
//! [`Machine`] decides. It acts once per change of power source, like the thermal mode in
//! legion-controld ([`Follower`]), and when the service starts in a new session or is switched on.
//! A rate somebody picks in between stays until the next change. While the panel is off or mirrored
//! nothing is touched and the change waits.
//!
//! One thing undoes the rate without anybody picking another: Mutter keeps it for the session only,
//! and reads its saved layout back when the lid moves, a screen comes or goes, or the session returns
//! to the front (`meta_monitor_manager_ensure_configured` in Mutter 50.1). So the layout that follows
//! one of those is no pick, and the rate is set again. Every other change is somebody's
//! ([`Machine::hear`]), and then nothing is applied for [`TRIAL`].
//!
//! The loop sleeps until something happens: kernel events of the power supplies and the screens,
//! signals of Mutter, UPower (lid) and logind (suspend, session).
//!
//! Once per session, when the panel runs at its rate for the charger (set here, or found so), the
//! saved layout gets that rate too ([`saved`]), so that the next login on the charger needs no change.

use std::{
    path::PathBuf,
    process::ExitCode,
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use futures_util::{StreamExt, stream};
use legion_control_core::{
    PowerSource,
    follow::{Follower, Step},
    read::Sysfs,
    uevents::{DRM, POWER_SUPPLY, Uevents},
};
use tracing::{info, warn};
use zbus::Connection;

use super::{
    Reason, Status, VERSION,
    display::{self, DisplayConfigProxy},
    layout::{self, Change, Plan, Spec, State},
    saved, status_path,
};

/// A closed lid or a new screen changes the layout several times in a row: wait for the last one.
const SETTLE: Duration = Duration::from_secs(1);
/// How long Mutter may take to answer to the lid, a screen or a resume with its saved layout,
/// [`SETTLE`] included.
const UPSET: Duration = Duration::from_secs(5);
/// How long new display settings are left alone. GNOME takes them back after 20 s unless somebody
/// confirms them, and any other change ends that countdown: a screen that went black would stay so.
const TRIAL: Duration = Duration::from_secs(25);
/// Longest time between two looks when the kernel's events cannot be received (or say nothing about
/// a fake tree).
const BLIND_INTERVAL: Duration = Duration::from_secs(5);

/// The compositor, replaced by a fake in the tests.
trait Desktop {
    /// The layout right now, or why nothing can be done with it.
    fn layout(&mut self) -> Result<State, Reason>;
    fn apply(&mut self, change: &Change) -> Result<(), Refusal>;
    /// Makes the saved layout of `state`'s monitors start the panel in `mode`, its mode for the
    /// charger, at the next login; says in the log what it did or why not.
    fn keep_saved(&mut self, state: &State, mode: &str);
}

#[derive(Debug)]
enum Refusal {
    /// The layout changed since it was read.
    Stale,
    Other(String),
}

struct Machine {
    follower: Follower,
    reason: Option<Reason>,
    mode: Option<String>,
    picked: bool,
    /// The monitors at the last look; `None` before the first.
    connected: Option<Vec<Spec>>,
    /// The panel was off, mirrored or out of reach at the last look.
    interrupted: bool,
    /// Something happened that Mutter may answer with its saved layout, and has not yet.
    upset: Option<Instant>,
    /// Mutter still has to report the change made here.
    applied: bool,
    /// The last change of the layout was somebody's, not Mutter's answer.
    by_hand: bool,
    /// When somebody last changed the layout.
    tried: Option<Instant>,
    /// The saved layout was seen to in this session.
    saved: bool,
}

impl Machine {
    /// `last`: the status of the same session, if the service ran before.
    fn new(last: Option<Status>) -> Self {
        let last = last.unwrap_or_default();
        Self {
            follower: Follower {
                acted_on: last.acted_on,
                changed: None,
            },
            reason: last.reason,
            mode: last.mode,
            picked: last.picked,
            connected: None,
            interrupted: false,
            upset: None,
            applied: false,
            by_hand: true,
            tried: None,
            saved: last.saved_layout,
        }
    }

    fn status(&self) -> Status {
        Status {
            version: VERSION,
            reason: self.reason,
            acted_on: self.follower.acted_on,
            mode: self.mode.clone(),
            picked: self.picked,
            saved_layout: self.saved,
        }
    }

    /// What happened since the last look, in this order: tells Mutter's answers from changes that
    /// somebody made.
    fn hear(&mut self, wakes: &[Wake], now: Instant) {
        let mut answered = false;
        for wake in wakes {
            match wake {
                Wake::Upset => {
                    self.upset = Some(now);
                    answered = false;
                }
                Wake::Layout if std::mem::take(&mut self.applied) => {}
                Wake::Layout => {
                    answered = self
                        .upset
                        .is_some_and(|at| now.saturating_duration_since(at) < UPSET);
                    self.by_hand = !answered;
                    if self.by_hand {
                        self.tried = Some(now);
                    }
                }
                Wake::Power | Wake::Desktop | Wake::Lost => {}
            }
        }
        // It answers once; what comes later is a pick.
        if answered {
            self.upset = None;
        }
    }

    /// One look. Returns after how long to look again if nothing happens before.
    fn look(
        &mut self,
        desktop: &mut impl Desktop,
        now: Instant,
        source: Option<PowerSource>,
    ) -> Option<Duration> {
        let step = self.follower.look(now, source);
        if source.is_none() {
            self.reason = Some(Reason::PowerUnknown);
        } else if matches!(
            self.reason,
            Some(Reason::PowerUnknown | Reason::JustChanged)
        ) {
            self.reason = None;
        }
        match (step, source) {
            (Step::Wait(left), _) => Some(left),
            (Step::Act(source), _) => self.act(desktop, now, source),
            (Step::Nothing, Some(source)) => self.check(desktop, now, source),
            (Step::Nothing, None) => None,
        }
    }

    /// Brings the panel to its rate for `source`. While somebody tries new display settings out it
    /// touches nothing, and returns after how long to come back.
    fn act(
        &mut self,
        desktop: &mut impl Desktop,
        now: Instant,
        source: PowerSource,
    ) -> Option<Duration> {
        let left = self.tried.map_or(Duration::ZERO, |at| {
            TRIAL.saturating_sub(now.saturating_duration_since(at))
        });
        if !left.is_zero() {
            info!(?source, ?left, "the display settings were just changed");
            self.reason = Some(Reason::JustChanged);
            return Some(left);
        }
        // Somebody changed the layout when the power source was the new one already.
        let changed = self.follower.changed;
        let late = self.by_hand && changed.is_some_and(|(_, since)| self.tried > Some(since));
        let mut picked = false;
        let mut again = true;
        // The layout the panel's mode was found in or set from.
        let mut seen = None;
        let (mode, reason) = loop {
            let state: &State = match desktop.layout() {
                Ok(state) => seen.insert(state),
                Err(reason) => break (None, Some(reason)),
            };
            self.connected = Some(layout::connected(state));
            let change = match layout::plan(state, source) {
                Ok(Plan::Done(mode)) => break (Some(mode), None),
                Ok(Plan::Apply(change)) if late && self.left(state) => {
                    info!(
                        ?source,
                        "picked by hand after the charger changed; it stays"
                    );
                    picked = true;
                    break (Some(change.mode), None);
                }
                Ok(Plan::Apply(change)) => change,
                Err(blocked) => break (None, Some(blocked.into())),
            };
            match desktop.apply(&change) {
                Ok(()) => {
                    info!(?source, mode = change.mode, "refresh rate set");
                    self.applied = true;
                    break (Some(change.mode), None);
                }
                Err(Refusal::Stale) if again => again = false,
                Err(refusal) => {
                    let why = match &refusal {
                        Refusal::Stale => "the layout keeps changing",
                        Refusal::Other(why) => why,
                    };
                    warn!(?source, mode = change.mode, "refused: {why}");
                    break (None, Some(Reason::Refused));
                }
            }
        };
        if reason != self.reason
            && let Some(reason) = reason
        {
            info!(?source, ?reason, "refresh rate left alone");
        }
        if let (PowerSource::PluggedIn, None, false, Some(state), Some(mode)) =
            (source, reason, picked, &seen, &mode)
        {
            self.keep_saved(desktop, state, mode);
        }
        self.reason = reason;
        self.mode = mode;
        self.picked = picked;
        self.interrupted = false;
        if reason.is_some_and(Reason::is_waiting) {
            // Still to be done; every look tries again.
            self.follower.acted_on = None;
        } else {
            self.follower.settle(source);
        }
        None
    }

    /// Once per session: the saved layout gets the panel's mode for the charger, which it runs in.
    fn keep_saved(&mut self, desktop: &mut impl Desktop, state: &State, mode: &str) {
        if !std::mem::replace(&mut self.saved, true) {
            desktop.keep_saved(state, mode);
        }
    }

    /// The panel no longer runs in the mode the service left it in.
    fn left(&self, state: &State) -> bool {
        let ours = self.mode.as_deref();
        ours.is_some_and(|ours| layout::panel_mode(state).is_ok_and(|running| running != ours))
    }

    /// The power source is the one acted on: has Mutter gone back to its saved layout, or has
    /// somebody picked another mode?
    fn check(
        &mut self,
        desktop: &mut impl Desktop,
        now: Instant,
        source: PowerSource,
    ) -> Option<Duration> {
        self.mode.as_ref()?;
        let state = desktop.layout();
        let running = state.as_ref().ok().and_then(|s| layout::panel_mode(s).ok());
        let (Ok(state), Some(running)) = (&state, running) else {
            self.interrupted = true;
            return None;
        };
        let connected = layout::connected(state);
        if self.interrupted || self.connected.as_ref().is_some_and(|c| *c != connected) {
            self.by_hand = false;
        }
        self.connected = Some(connected);
        self.interrupted = false;
        if !self.left(state) {
            self.picked = false;
            // Started again in a session where it had set the rate already, by an update say.
            if let (PowerSource::PluggedIn, None, Ok(Plan::Done(mode))) =
                (source, self.reason, layout::plan(state, source))
            {
                self.keep_saved(desktop, state, &mode);
            }
        } else if !self.picked && self.by_hand {
            info!(
                mode = running,
                "picked by hand; it stays until the charger changes"
            );
            self.picked = true;
        } else if !self.picked {
            info!(mode = running, "the saved layout is back");
            return self.act(desktop, now, source);
        }
        None
    }
}

// ---------------------------------------------------------------------------------------------
// The real thing

/// What can end the loop's sleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    Power,
    /// Mutter has another layout.
    Layout,
    /// The lid moved, a screen came or went, the laptop slept, the session left or came back.
    Upset,
    /// Anything else about the desktop: the screens were blanked, say.
    Desktop,
    /// The session bus is gone.
    Lost,
}

pub fn run() -> ExitCode {
    match follow() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("{err:#}");
            ExitCode::FAILURE
        }
    }
}

/// Until the session ends (an error too: systemd tries again if it did not).
fn follow() -> anyhow::Result<()> {
    let session = zbus::block_on(display::session_bus()).context("no session bus")?;
    let system = zbus::block_on(display::system_bus())
        .inspect_err(|err| {
            warn!("no system bus ({err}): the lid, suspend and the session go unnoticed")
        })
        .ok();
    let (wake, woken) = channel();
    let listen = |subsystem: &'static [&'static str], event: Wake| {
        let tx = wake.clone();
        Uevents::listen(subsystem, move || {
            let _ = tx.send(event);
        })
    };
    let events = listen(&[POWER_SUPPLY], Wake::Power)
        .inspect_err(|err| warn!("no kernel events ({err}); looking at the charger regularly"))
        .ok();
    if let Err(err) = listen(&[DRM], Wake::Upset) {
        warn!("no kernel events ({err}): a screen that drops out for a moment goes unnoticed");
    }
    let (bus, other) = (session.clone(), system.clone());
    thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            if let Err(err) = zbus::block_on(watch(&bus, other.as_ref(), &wake)) {
                warn!("cannot watch the session: {err}");
            }
            let _ = wake.send(Wake::Lost);
        })?;

    let sysfs = Sysfs::from_env();
    let path = status_path();
    let mut desktop = zbus::block_on(Mutter::new(session, system))?;
    let mut machine = Machine::new(Status::load(&path));
    let mut written = None;
    loop {
        let mut wait = machine.look(&mut desktop, Instant::now(), sysfs.power_source());
        let status = machine.status();
        if written.as_ref() != Some(&status) {
            match status.save(&path) {
                Ok(()) => written = Some(status),
                Err(err) => warn!("cannot write {}: {err}", path.display()),
            }
        }
        if !sysfs.is_live() || !events.as_ref().is_some_and(Uevents::is_alive) {
            wait = Some(wait.map_or(BLIND_INTERVAL, |left| left.min(BLIND_INTERVAL)));
        }
        let wakes = sleep(&woken, wait);
        if wakes.contains(&Wake::Lost) {
            anyhow::bail!("the session bus is gone");
        }
        machine.hear(&wakes, Instant::now());
    }
}

/// Everything that happened by the time there is something to look at; nothing after `wait`.
fn sleep(woken: &Receiver<Wake>, wait: Option<Duration>) -> Vec<Wake> {
    let first = match wait {
        Some(wait) => woken.recv_timeout(wait),
        None => woken.recv().map_err(RecvTimeoutError::from),
    };
    let first = match first {
        Ok(first) => first,
        Err(RecvTimeoutError::Timeout) => return Vec::new(),
        Err(RecvTimeoutError::Disconnected) => return vec![Wake::Lost],
    };
    if matches!(first, Wake::Layout | Wake::Upset | Wake::Desktop) {
        thread::sleep(SETTLE);
    }
    std::iter::once(first).chain(woken.try_iter()).collect()
}

#[zbus::proxy(
    interface = "org.freedesktop.UPower",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower"
)]
trait UPower {
    #[zbus(property)]
    fn lid_is_closed(&self) -> zbus::Result<bool>;
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Login1Manager {
    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
}

/// The only seat of a laptop.
#[zbus::proxy(
    interface = "org.freedesktop.login1.Seat",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1/seat/seat0"
)]
trait Seat {}

/// Reports every signal that calls for a look. Returns when the session bus is gone.
async fn watch(
    session: &Connection,
    system: Option<&Connection>,
    wake: &Sender<Wake>,
) -> zbus::Result<()> {
    let config = DisplayConfigProxy::connect(session).await?;
    let properties = changed_properties(
        config.inner(),
        &["PowerSaveMode", "ApplyMonitorsConfigAllowed"],
        Wake::Desktop,
    );
    let layouts = config.receive_monitors_changed().await?;
    let owners = config.inner().receive_owner_changed().await?;
    let mut session = stream::select_all([
        layouts.map(|_| Some(Wake::Layout)).boxed(),
        owners.map(|_| Some(Wake::Desktop)).boxed(),
        properties.await?,
    ])
    .fuse();

    let mut upsets = stream::SelectAll::new();
    if let Some(system) = system {
        let added = async {
            let upower = UPowerProxy::new(system).await?;
            upsets.push(changed_properties(upower.inner(), &["LidIsClosed"], Wake::Upset).await?);
            let logind = Login1ManagerProxy::new(system).await?;
            let sleeps = logind.receive_prepare_for_sleep().await?;
            upsets.push(sleeps.map(|_| Some(Wake::Upset)).boxed());
            // Another user's session or a text console, and back.
            let seat = SeatProxy::new(system).await?;
            upsets.push(changed_properties(seat.inner(), &["ActiveSession"], Wake::Upset).await?);
            zbus::Result::Ok(())
        };
        if let Err(err) = added.await {
            warn!("cannot watch the lid, suspend and the session: {err}");
        }
    }
    // Never ends, with or without a system bus.
    let mut upsets = upsets.chain(stream::pending()).fuse();
    loop {
        // What Mutter answers to comes before its answer.
        let event = futures_util::select_biased! {
            event = upsets.next() => event,
            event = session.next() => event,
        };
        match event {
            Some(Some(event)) => {
                let _ = wake.send(event);
            }
            Some(None) => {}
            None => return Ok(()),
        }
    }
}

type Wakes = stream::BoxStream<'static, Option<Wake>>;

/// `wake` whenever one of the properties `names` of the proxy's object changes.
async fn changed_properties(
    proxy: &zbus::Proxy<'static>,
    names: &'static [&'static str],
    wake: Wake,
) -> zbus::Result<Wakes> {
    let properties = zbus::fdo::PropertiesProxy::builder(proxy.connection())
        .destination(proxy.destination().to_owned())
        .path(proxy.path().to_owned())
        .build()
        .await?;
    let changes = properties.receive_properties_changed().await?;
    Ok(changes
        .map(move |signal| {
            let args = signal.args().ok()?;
            let changed = |name: &&str| {
                args.changed_properties().contains_key(*name)
                    || args.invalidated_properties().contains(name)
            };
            names.iter().any(changed).then_some(wake)
        })
        .boxed())
}

struct Mutter {
    config: DisplayConfigProxy<'static>,
    upower: Option<UPowerProxy<'static>>,
    /// Its saved layout, `monitors.xml`.
    saved: PathBuf,
}

impl Mutter {
    async fn new(session: Connection, system: Option<Connection>) -> zbus::Result<Self> {
        let upower = match &system {
            Some(system) => UPowerProxy::builder(system)
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .ok(),
            None => None,
        };
        Ok(Self {
            config: DisplayConfigProxy::connect(&session).await?,
            upower,
            saved: saved::path(),
        })
    }
}

impl Desktop for Mutter {
    fn layout(&mut self) -> Result<State, Reason> {
        zbus::block_on(async {
            // Blanked by the desktop, or behind a closed lid, where Mutter lists a lone panel as on.
            let blanked = self.config.power_save_mode().await.is_ok_and(|m| m > 0);
            let closed = match &self.upower {
                Some(upower) => upower.lid_is_closed().await.unwrap_or(false),
                None => false,
            };
            // Last, so that the serial number is fresh.
            let allowed = self.config.apply_monitors_config_allowed().await;
            let state = self.config.get_current_state().await.map_err(|err| {
                tracing::debug!("no layout: {err}");
                Reason::NoDesktop
            })?;
            match (allowed, blanked || closed) {
                (Ok(false), _) => Err(Reason::NotAllowed),
                (_, true) => Err(Reason::PanelOff),
                _ => Ok(state),
            }
        })
    }

    fn apply(&mut self, change: &Change) -> Result<(), Refusal> {
        zbus::block_on(self.config.apply(change)).map_err(|err| {
            // What Mutter answers to an old serial number.
            match display::error_name(&err).as_deref() {
                Some("org.freedesktop.DBus.Error.AccessDenied") => Refusal::Stale,
                _ => Refusal::Other(err.to_string()),
            }
        })
    }

    fn keep_saved(&mut self, state: &State, mode: &str) {
        let file = self.saved.display();
        match saved::target(state, mode).and_then(|target| saved::keep(&self.saved, &target)) {
            Ok(saved::Kept::Already) => info!(mode, "{file} starts the panel at this rate already"),
            Ok(saved::Kept::Written { was }) => {
                info!(
                    mode,
                    was = was.as_str(),
                    "{file} now starts the panel at this rate"
                );
            }
            Err(skip) if skip.is_fault() => warn!(mode, "{file} left as it is: {skip}"),
            Err(skip) => info!(mode, "{file} left as it is: {skip}"),
        }
    }
}

#[cfg(test)]
mod tests;
