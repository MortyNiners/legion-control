//! Client of `legion-controld` on the system bus.
//!
//! All D-Bus traffic runs on one worker thread inside `zbus::block_on`, so the GTK main loop never
//! waits on the bus (setters can block for a long time while polkit asks for a password). The GUI
//! talks to the worker through two unbounded channels: [`Command`]s in, [`DaemonEvent`]s out.
//!
//! The worker outlives its bus connection: when the connection cannot be opened or is lost it
//! reports [`DaemonEvent::BusLost`] and opens a new one on the next [`Command::Reconnect`].
//!
//! The firmware test ([`Command::RunFirmwareTest`]) is asked for when the user runs it, or at the
//! start where the user turned on the experimental fan speeds for this machine type and BIOS and
//! they need checking again. Its answer may take a while the first time, so it is awaited beside
//! the other calls.

use std::{collections::HashMap, sync::Arc};

use futures_channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use futures_util::{FutureExt, StreamExt, select, stream::FuturesUnordered};
use legion_control_core::{
    BatteryMode, Capabilities, CustomLimit, FanCurve, FirmwareTest, GpuMode, GpuOverclock,
    PowerSourceModes, State, ThermalMode, dbus::DaemonProxy, ids,
};
use zbus::{Variant, proxy::CacheProperties};

use super::Failure;

/// A request from the GUI. Setters map 1:1 to the daemon's D-Bus methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    SetThermalMode(ThermalMode),
    SetBatteryMode(BatteryMode),
    SetFnLock(bool),
    SetUsbCharging(bool),
    SetKeyboardBacklight(u32),
    SetWinKeyLock(bool),
    SetTouchpadLock(bool),
    // Firmware features and GPU modes.
    SetPanelOverdrive(bool),
    SetFanFullSpeed(bool),
    SetFanCurve(FanCurve),
    SetCustomLimit(CustomLimit, u32),
    /// A MUX change stays pending until reboot; the running boot's mode cancels it.
    SetGpuMode(GpuMode),
    SetGpuOverclock(GpuOverclock),
    /// The thermal mode per power source; never sent to a service without the capability.
    SetPowerSourceModes(PowerSourceModes),
    /// Fetch capabilities and state again (also D-Bus-activates the service if installed), and
    /// open a new bus connection first if the last one was lost.
    Reconnect,
    /// Fetch the state again, for its readings (the CPU package power), which StateChanged does
    /// not announce. Nothing is reported when it fails.
    ReadState,
    /// Ask for the firmware test (GetFirmwareTest): the service reads its tables on the first
    /// call of its lifetime and gives the same answer to every later one. Answered with
    /// [`DaemonEvent::FirmwareTest`].
    RunFirmwareTest,
}

/// Why the firmware test gave no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestFailure {
    /// There is no connection to the system service.
    Unreachable,
    /// The service is older than its method GetFirmwareTest.
    TooOld,
    /// In the words of the service or of D-Bus, for the log.
    Failed(String),
}

#[derive(Debug)]
pub enum DaemonEvent {
    Connected {
        caps: Box<Capabilities>,
        state: Box<State>,
        version: Option<String>,
    },
    State(Box<State>),
    /// The bus works but the service does not answer.
    Disconnected(String),
    /// The bus connection could not be opened or was lost; nothing works until a reconnect.
    BusLost(String),
    /// polkit will ask the user for a password before `Command` can run.
    AuthPrompt(Command),
    CommandDone {
        command: Command,
        result: Result<(), Failure>,
    },
    /// The answer to [`Command::RunFirmwareTest`].
    FirmwareTest(Result<Arc<FirmwareTest>, TestFailure>),
}

#[derive(Clone)]
pub struct DaemonHandle {
    tx: UnboundedSender<Command>,
}

impl DaemonHandle {
    /// False when the worker thread is gone.
    #[must_use]
    pub fn send(&self, command: Command) -> bool {
        let sent = self.tx.unbounded_send(command).is_ok();
        if !sent {
            tracing::warn!("D-Bus worker is gone, dropping {command:?}");
        }
        sent
    }
}

/// A handle without a worker, for tests that play the worker's part.
#[cfg(test)]
pub fn channel() -> (DaemonHandle, UnboundedReceiver<Command>) {
    let (tx, rx) = mpsc::unbounded();
    (DaemonHandle { tx }, rx)
}

pub fn spawn() -> (DaemonHandle, UnboundedReceiver<DaemonEvent>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded();
    let (ev_tx, ev_rx) = mpsc::unbounded();
    std::thread::Builder::new()
        .name("legion-dbus".into())
        .spawn(move || zbus::block_on(worker(cmd_rx, ev_tx)))
        .expect("spawning the D-Bus thread");
    (DaemonHandle { tx: cmd_tx }, ev_rx)
}

fn emit(events: &UnboundedSender<DaemonEvent>, event: DaemonEvent) {
    let _ = events.unbounded_send(event);
}

/// `LEGION_CONTROL_BUS=session` talks to a daemon on the session bus instead (development and
/// tests with a mock service; the real daemon is only ever on the system bus).
async fn connect() -> zbus::Result<zbus::Connection> {
    if std::env::var("LEGION_CONTROL_BUS").as_deref() == Ok("session") {
        zbus::Connection::session().await
    } else {
        zbus::Connection::system().await
    }
}

/// How a [`Session`] ended.
enum End {
    /// The GUI dropped its [`DaemonHandle`]: the worker stops.
    Closed,
    /// The bus connection is gone.
    Lost(String),
}

async fn worker(mut cmds: UnboundedReceiver<Command>, events: UnboundedSender<DaemonEvent>) {
    loop {
        let reason = match Session::open().await {
            Ok(session) => match session.run(&mut cmds, &events).await {
                End::Closed => return,
                End::Lost(reason) => reason,
            },
            Err(e) => format!("bus: {e}"),
        };
        emit(&events, DaemonEvent::BusLost(reason));
        // Without a connection, setters fail at once; a reconnect request opens a new one.
        loop {
            match cmds.next().await {
                None => return,
                Some(Command::Reconnect) => break,
                Some(Command::ReadState) => {}
                Some(Command::RunFirmwareTest) => emit(
                    &events,
                    DaemonEvent::FirmwareTest(Err(TestFailure::Unreachable)),
                ),
                Some(command) => emit(
                    &events,
                    DaemonEvent::CommandDone {
                        command,
                        result: Err(Failure::Unreachable),
                    },
                ),
            }
        }
    }
}

/// One bus connection with its daemon proxy, signal subscriptions and polkit proxy.
struct Session {
    conn: zbus::Connection,
    proxy: DaemonProxy<'static>,
    /// Used to predict password prompts; `None` where polkit is not reachable (session bus).
    authority: Option<AuthorityProxy<'static>>,
}

impl Session {
    async fn open() -> zbus::Result<Self> {
        let conn = connect().await?;
        let proxy = DaemonProxy::builder(&conn)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        let authority = AuthorityProxy::builder(&conn)
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .ok();
        Ok(Self {
            conn,
            proxy,
            authority,
        })
    }

    async fn run(
        &self,
        cmds: &mut UnboundedReceiver<Command>,
        events: &UnboundedSender<DaemonEvent>,
    ) -> End {
        let proxy = &self.proxy;
        let mut owners = match proxy.inner().receive_owner_changed().await {
            Ok(s) => s.fuse(),
            Err(e) => return End::Lost(format!("owner watch: {e}")),
        };
        let mut states = match proxy.receive_state_changed().await {
            Ok(s) => s.fuse(),
            Err(e) => return End::Lost(format!("signal watch: {e}")),
        };

        refresh(proxy, events).await;

        let mut inflight = FuturesUnordered::new();
        let mut tests = FuturesUnordered::new();
        loop {
            select! {
                cmd = cmds.next() => match cmd {
                    None => return End::Closed,
                    Some(Command::Reconnect) => refresh(proxy, events).await,
                    Some(Command::ReadState) => match fetch_state(proxy).await {
                        Ok(state) => emit(events, DaemonEvent::State(Box::new(state))),
                        Err(e) => tracing::debug!("GetState: {e}"),
                    },
                    Some(Command::RunFirmwareTest) => tests.push(firmware_test(proxy).boxed_local()),
                    Some(command) => inflight.push(
                        async move {
                            if self.will_prompt().await {
                                emit(events, DaemonEvent::AuthPrompt(command));
                            }
                            (command, call(proxy, command).await)
                        }
                        .boxed_local(),
                    ),
                },
                owner = owners.next() => match owner {
                    Some(Some(_)) => refresh(proxy, events).await,
                    Some(None) => emit(events, DaemonEvent::Disconnected("service stopped".into())),
                    // The match rule's stream only ends with the connection.
                    None => return End::Lost("bus connection closed".into()),
                },
                signal = states.next() => match signal {
                    Some(signal) => {
                        match signal.args().map(|a| serde_json::from_str::<State>(a.state_json())) {
                            Ok(Ok(state)) => emit(events, DaemonEvent::State(Box::new(state))),
                            Ok(Err(e)) => tracing::warn!("bad StateChanged payload: {e}"),
                            Err(e) => tracing::warn!("bad StateChanged signal: {e}"),
                        }
                    }
                    None => return End::Lost("bus connection closed".into()),
                },
                done = inflight.select_next_some() => {
                    let (command, result) = done;
                    if result.is_ok() {
                        // The daemon also emits StateChanged; re-reading keeps us right if it is late.
                        if let Ok(state) = fetch_state(proxy).await {
                            emit(events, DaemonEvent::State(Box::new(state)));
                        }
                    }
                    emit(events, DaemonEvent::CommandDone { command, result });
                },
                answer = tests.select_next_some() => {
                    emit(events, DaemonEvent::FirmwareTest(answer));
                },
            }
        }
    }

    /// Asks polkit, without interaction, whether our own bus name is already allowed to change
    /// settings. The daemon checks the same subject, so "challenge" means a password dialog is
    /// about to appear. Any failure (no polkit, action not installed) answers "no".
    async fn will_prompt(&self) -> bool {
        let (Some(authority), Some(name)) = (&self.authority, self.conn.unique_name()) else {
            return false;
        };
        let subject = (
            "system-bus-name",
            HashMap::from([("name", Variant::from(name.as_str()))]),
        );
        match authority
            .check_authorization(&subject, ids::POLKIT_ACTION_CHANGE, &HashMap::new(), 0, "")
            .await
        {
            Ok((authorized, challenge, _)) => !authorized && challenge,
            Err(e) => {
                tracing::debug!("polkit pre-check failed: {e}");
                false
            }
        }
    }
}

#[zbus::proxy(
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

async fn fetch_state(proxy: &DaemonProxy<'_>) -> Result<State, String> {
    let json = proxy.get_state().await.map_err(describe)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Asks for the firmware test. A service without the method answers UnknownMethod: it is older.
async fn firmware_test(proxy: &DaemonProxy<'_>) -> Result<Arc<FirmwareTest>, TestFailure> {
    let json = proxy.get_firmware_test().await.map_err(test_failure)?;
    serde_json::from_str(&json)
        .map(Arc::new)
        .map_err(|e| TestFailure::Failed(format!("bad firmware test: {e}")))
}

fn test_failure(e: zbus::Error) -> TestFailure {
    let unknown = match &e {
        zbus::Error::MethodError(name, ..) => unknown_method(name.as_str()),
        zbus::Error::FDO(e) => matches!(**e, zbus::fdo::Error::UnknownMethod(_)),
        _ => false,
    };
    if unknown {
        TestFailure::TooOld
    } else {
        TestFailure::Failed(describe(e))
    }
}

/// The error of a call to a method the service does not have.
fn unknown_method(error: &str) -> bool {
    error == "org.freedesktop.DBus.Error.UnknownMethod"
}

/// Fetches capabilities and state. The method call D-Bus-activates the service when it is
/// installed but not running.
async fn refresh(proxy: &DaemonProxy<'_>, events: &UnboundedSender<DaemonEvent>) {
    let caps = match proxy.get_capabilities().await {
        Ok(json) => match serde_json::from_str::<Capabilities>(&json) {
            Ok(c) => c,
            Err(e) => {
                return emit(
                    events,
                    DaemonEvent::Disconnected(format!("bad capabilities: {e}")),
                );
            }
        },
        Err(e) => return emit(events, DaemonEvent::Disconnected(describe(e))),
    };
    let state = match fetch_state(proxy).await {
        Ok(s) => s,
        Err(e) => return emit(events, DaemonEvent::Disconnected(e)),
    };
    let version = proxy.version().await.ok();
    emit(
        events,
        DaemonEvent::Connected {
            caps: Box::new(caps),
            state: Box::new(state),
            version,
        },
    );
}

/// Calls setter `$method` through the typed [`DaemonProxy`]; the shared contract marks setters
/// `allow_interactive_auth`, so polkit may prompt and the compiler checks names and argument types.
macro_rules! setter {
    ($proxy:expr, $method:ident ( $($arg:expr),* )) => {{
        $proxy.$method($($arg),*).await
    }};
}

/// Setters are sent with ALLOW_INTERACTIVE_AUTH so polkit may show its password dialog.
async fn call(proxy: &DaemonProxy<'_>, command: Command) -> Result<(), Failure> {
    let result = match command {
        Command::SetThermalMode(m) => {
            let mode = wire_name(serde_json::to_value(m));
            setter!(proxy, set_thermal_mode(mode.as_str()))
        }
        Command::SetBatteryMode(m) => {
            let mode = wire_name(serde_json::to_value(m));
            setter!(proxy, set_battery_mode(mode.as_str()))
        }
        Command::SetFnLock(on) => setter!(proxy, set_fn_lock(on)),
        Command::SetUsbCharging(on) => setter!(proxy, set_usb_charging(on)),
        Command::SetKeyboardBacklight(level) => setter!(proxy, set_keyboard_backlight(level)),
        Command::SetWinKeyLock(on) => setter!(proxy, set_win_key_lock(on)),
        Command::SetTouchpadLock(on) => setter!(proxy, set_touchpad_lock(on)),
        Command::SetPanelOverdrive(on) => setter!(proxy, set_panel_overdrive(on)),
        Command::SetFanFullSpeed(on) => setter!(proxy, set_fan_full_speed(on)),
        Command::SetFanCurve(curve) => setter!(proxy, set_fan_curve(curve.mode, &curve.levels)),
        Command::SetCustomLimit(limit, value) => {
            setter!(proxy, set_custom_limit(limit.key(), value))
        }
        Command::SetGpuMode(mode) => {
            let mode = wire_name(serde_json::to_value(mode));
            setter!(proxy, set_gpu_mode(mode.as_str()))
        }
        Command::SetGpuOverclock(oc) => setter!(
            proxy,
            set_gpu_overclock(oc.enabled, oc.core_mhz, oc.memory_mhz)
        ),
        Command::SetPowerSourceModes(modes) => setter!(
            proxy,
            set_power_source_modes(
                modes.enabled,
                modes.plugged_in.code(),
                modes.on_battery.code()
            )
        ),
        Command::Reconnect | Command::ReadState | Command::RunFirmwareTest => return Ok(()),
    };
    result.map(|_| ()).map_err(|e| match &e {
        zbus::Error::MethodError(name, ..) if name.as_str().ends_with(".NotAuthorized") => {
            Failure::NotAuthorized
        }
        _ => Failure::Refused(describe(e)),
    })
}

/// kebab-case wire name of a model enum, straight from its serde representation.
fn wire_name(value: serde_json::Result<serde_json::Value>) -> String {
    value
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn describe(e: zbus::Error) -> String {
    match &e {
        zbus::Error::MethodError(name, desc, _) => desc.clone().unwrap_or_else(|| name.to_string()),
        _ => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::StreamExt;
    use legion_control_core::ThermalMode;

    use super::*;

    /// A service older than GetFirmwareTest says so with UnknownMethod; other errors are failures.
    #[test]
    fn an_old_service_is_told_from_a_failure() {
        assert!(unknown_method("org.freedesktop.DBus.Error.UnknownMethod"));
        assert!(!unknown_method("org.freedesktop.DBus.Error.NoReply"));
        assert!(!unknown_method(
            "io.github.legioncontrol.Daemon1.Error.Failed"
        ));
        let fdo = |e| zbus::Error::FDO(Box::new(e));
        assert_eq!(
            test_failure(fdo(zbus::fdo::Error::UnknownMethod("no".into()))),
            TestFailure::TooOld
        );
        assert!(matches!(
            test_failure(fdo(zbus::fdo::Error::NoReply("gone".into()))),
            TestFailure::Failed(_)
        ));
        // The same names as a plain method error, as another bus library may give them.
        let call =
            zbus::Message::method_call("/io/github/legioncontrol/Daemon1", "GetFirmwareTest")
                .build(&())
                .unwrap();
        let method_error = |name: &str| {
            let reply = zbus::Message::error(&call.header(), name)
                .build(&("no",))
                .unwrap();
            zbus::Error::MethodError(name.try_into().unwrap(), Some("no".into()), reply)
        };
        assert_eq!(
            test_failure(method_error("org.freedesktop.DBus.Error.UnknownMethod")),
            TestFailure::TooOld
        );
        assert_eq!(
            test_failure(method_error("io.github.legioncontrol.Error.Io")),
            TestFailure::Failed("no".into())
        );
    }

    #[test]
    fn wire_names_match_contract() {
        assert_eq!(wire_name(serde_json::to_value(ThermalMode::Quiet)), "quiet");
        assert_eq!(
            wire_name(serde_json::to_value(BatteryMode::Conservation)),
            "conservation"
        );
        assert_eq!(
            wire_name(serde_json::to_value(GpuMode::IgpuOnly)),
            "igpu-only"
        );
    }

    /// Needs a mock service on the session bus:
    /// `LEGION_CONTROL_BUS=session cargo test -p legion-control -- --ignored`.
    #[test]
    #[ignore]
    fn talks_to_a_daemon() {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(10));
            eprintln!("talks_to_a_daemon: timed out");
            std::process::exit(1);
        });
        let (handle, mut events) = spawn();
        zbus::block_on(async {
            match events.next().await {
                Some(DaemonEvent::Connected { caps, state, .. }) => {
                    assert!(!caps.thermal_modes.contains(&ThermalMode::Custom));
                    assert!(state.thermal_mode.is_some());
                }
                other => panic!("expected Connected, got {other:?}"),
            }
            assert!(handle.send(Command::SetThermalMode(ThermalMode::Performance)));
            let mut saw_state = false;
            loop {
                match events.next().await {
                    Some(DaemonEvent::State(s)) => {
                        saw_state |= s.thermal_mode == Some(ThermalMode::Performance);
                    }
                    Some(DaemonEvent::CommandDone { command, result }) => {
                        assert_eq!(command, Command::SetThermalMode(ThermalMode::Performance));
                        assert_eq!(result, Ok(()));
                        break;
                    }
                    other => panic!("unexpected {other:?}"),
                }
            }
            assert!(saw_state, "no state update after the setter");
            assert!(handle.send(Command::SetThermalMode(ThermalMode::Custom)));
            loop {
                if let Some(DaemonEvent::CommandDone { result, .. }) = events.next().await {
                    assert!(result.is_err(), "custom must be refused");
                    break;
                }
            }
        });
    }

    /// Checks the polkit pre-check against the real system bus with an action every desktop has
    /// (`org.freedesktop.login1.reboot`), proving the call shape polkit accepts from an
    /// unprivileged caller: `cargo test -p legion-control polkit -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn polkit_accepts_the_pre_check() {
        zbus::block_on(async {
            let conn = zbus::Connection::system().await.unwrap();
            let authority = AuthorityProxy::new(&conn).await.unwrap();
            let name = conn.unique_name().unwrap().to_string();
            let subject = (
                "system-bus-name",
                HashMap::from([("name", Variant::from(name.as_str()))]),
            );
            // POLKIT_ACTION picks another action, e.g. an auth_admin one to see a challenge.
            let action = std::env::var("POLKIT_ACTION")
                .unwrap_or_else(|_| "org.freedesktop.login1.reboot".into());
            let reply = authority
                .check_authorization(&subject, &action, &HashMap::new(), 0, "")
                .await;
            eprintln!("polkit answered {reply:?}");
            assert!(reply.is_ok());
        });
    }
}
