//! The `io.github.legioncontrol.Daemon1` object (contract: `legion_control_core::dbus`).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use legion_control_core::profiles::ModeReading;
use legion_control_core::read::Sysfs;
use legion_control_core::{
    BatteryMode, BatteryModeRestore, Capabilities, ControlError, FanCurve, GpuAutoStatus, GpuMode,
    GpuOverclock, LimitValue, PowerSource, PowerSourceModes, State, ThermalMode,
};
use tracing::{debug, info, warn};
use zbus::interface;
use zbus::message::{Flags, Header};
use zbus::names::UniqueName;
use zbus::object_server::SignalEmitter;
use zruntime::Event;
use zruntime::lock::{Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};

use crate::charging::Charging;
use crate::cpu_power::CpuPower;
use crate::firmware::Firmware;
use crate::firmware_test::FirmwareTestCache;
use crate::gpu::{self, Gpu};
use crate::hooks::{Cause, Change};
use crate::monitor::{MODE_INTERVAL, POLL_INTERVAL};
use crate::polkit::Polkit;
use crate::power_modes::{Look, PowerModes};
use crate::profile_sync::{self, Followed};
use crate::setter::{self, Hw, Outcome, Request};
use crate::systemd::{self, Verb};

/// GetState answers from the last snapshot while it is at most this old: the monitor refreshes
/// it every [`crate::monitor::POLL_INTERVAL`] (plus the time a read takes) while clients are
/// connected, and every write refreshes it too.
const MAX_STATE_AGE: Duration = Duration::from_secs(3);

/// How much of a malformed argument a log line quotes.
const LOG_PREVIEW_CHARS: usize = 32;

/// D-Bus errors `io.github.legioncontrol.Error.*`.
#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "io.github.legioncontrol.Error")]
pub enum DaemonError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NotSupported(String),
    InvalidValue(String),
    NotAuthorized(String),
    Io(String),
}

impl From<ControlError> for DaemonError {
    fn from(err: ControlError) -> Self {
        let message = err.to_string();
        match err {
            ControlError::NotSupported(_) => Self::NotSupported(message),
            ControlError::InvalidValue(_) => Self::InvalidValue(message),
            ControlError::NotAuthorized => Self::NotAuthorized(message),
            ControlError::Io(_) => Self::Io(message),
        }
    }
}

pub enum Authorization {
    Polkit(Polkit),
    /// `--session-bus` development mode: every caller is trusted.
    Disabled,
}

/// The part of [`State`] whose changes StateChanged announces: the settings and the power source
/// (own setters, Fn+Q, Fn+Space, charger plugged in or out, other tools). Sensor readings
/// (temperatures, fan speed, battery charge and power, dGPU runtime PM) change on almost every
/// poll; a signal for each would wake every client every two seconds, so clients read them with
/// GetState instead. The signal still carries the complete current state.
#[derive(Clone, Debug, PartialEq)]
struct Announced {
    thermal_mode: Option<ThermalMode>,
    extreme_active: bool,
    battery_mode: Option<BatteryMode>,
    battery_mode_waiting: Option<BatteryMode>,
    fn_lock: Option<bool>,
    usb_charging: Option<bool>,
    keyboard_backlight: Option<u32>,
    win_key_lock: Option<bool>,
    touchpad_lock: Option<bool>,
    ac_online: Option<bool>,
    power_source: Option<PowerSource>,
    power_source_modes: Option<PowerSourceModes>,
    battery_status: Option<String>,
    // The watchdog warning counts by its presence and sensor, not its reading.
    effective_thermal_mode: Option<ThermalMode>,
    custom_active: Option<bool>,
    ac_full_power: Option<bool>,
    panel_overdrive: Option<bool>,
    fan_full_speed: Option<bool>,
    fan_curve: Option<FanCurve>,
    custom_limits: Vec<LimitValue>,
    thermal_warning: Option<String>,
    gpu_mode: Option<GpuMode>,
    gpu_mode_pending: Option<GpuMode>,
    gpu_mode_unconfirmed: bool,
    /// Without the GPU's awake time, a reading (kept at 0 here).
    gpu_auto: Option<GpuAutoStatus>,
    gpu_overclock: Option<GpuOverclock>,
    gpu_overclock_applied: Option<bool>,
    battery_mode_restore: Option<BatteryModeRestore>,
}

impl From<&State> for Announced {
    fn from(state: &State) -> Self {
        Self {
            thermal_mode: state.thermal_mode,
            extreme_active: state.extreme_active,
            battery_mode: state.battery_mode,
            battery_mode_waiting: state.battery_mode_waiting,
            fn_lock: state.fn_lock,
            usb_charging: state.usb_charging,
            keyboard_backlight: state.keyboard_backlight,
            win_key_lock: state.win_key_lock,
            touchpad_lock: state.touchpad_lock,
            ac_online: state.ac_online,
            power_source: state.power_source,
            power_source_modes: state.power_source_modes,
            battery_status: state.battery.status.clone(),
            effective_thermal_mode: state.effective_thermal_mode,
            custom_active: state.custom_active,
            ac_full_power: state.ac_full_power,
            panel_overdrive: state.panel_overdrive,
            fan_full_speed: state.fan_full_speed,
            fan_curve: state.fan_curve,
            custom_limits: state.custom_limits.clone(),
            thermal_warning: state.thermal_warning.as_ref().map(|w| w.sensor.clone()),
            gpu_mode: state.gpu_mode,
            gpu_mode_pending: state.gpu_mode_pending,
            gpu_mode_unconfirmed: state.gpu_mode_unconfirmed,
            gpu_auto: state.gpu_auto.clone().map(|status| GpuAutoStatus {
                awake_ms: 0,
                ..status
            }),
            gpu_overclock: state.gpu_overclock,
            gpu_overclock_applied: state.gpu_overclock_applied,
            battery_mode_restore: state.battery_mode_restore,
        }
    }
}

struct Snapshot {
    state: State,
    /// When the read that produced `state` started.
    read_at: Instant,
    /// When the last read that asked the firmware for the thermal mode started ([`mode_due`]).
    mode_read_at: Instant,
    /// What clients were last told: the last StateChanged, or the state at start-up.
    announced: Announced,
}

/// State shared by the D-Bus object and the change monitor.
pub struct Ctx {
    pub sysfs: Sysfs,
    /// Detected once at start-up; the contract has no CapabilitiesChanged signal.
    caps: Arc<Capabilities>,
    /// The feature modules.
    firmware: Arc<Firmware>,
    gpu: Arc<Gpu>,
    power_modes: Arc<PowerModes>,
    charging: Arc<Charging>,
    cpu_power: Arc<CpuPower>,
    auth: Authorization,
    emitter: SignalEmitter<'static>,
    /// Serialises all hardware access: validate → write → verify for setters, and
    /// read → compare → StateChanged for every refresh. So signals leave in the order their
    /// states were read, no read lands in the middle of a multi-step write, and GetState callers
    /// queued behind one read share its result. Thermal mode writes block in firmware for over
    /// a second, so this also limits the rate of writes to the firmware.
    hardware: AsyncMutex<()>,
    snapshot: Mutex<Snapshot>,
    /// Unique bus names of connected clients that have called the daemon. The monitor polls
    /// only while there is one (and prunes the names of clients that have left).
    clients: Mutex<HashSet<String>>,
    /// Wakes the monitor: `platform_profile` signalled a change, the first client arrived, or
    /// the system resumed.
    wake: Arc<Event>,
    /// Set by the logind watcher; the next monitor read reports [`Cause::Resume`].
    resumed: AtomicBool,
    /// Set by the `platform_profile` watcher; the next read asks for the thermal mode.
    profile_signal: Arc<AtomicBool>,
    /// Notified when a read found another thermal mode than the one before.
    mode_changed: Arc<Event>,
    /// The answer of GetFirmwareTest, made on its first call. Apart from the hardware lock: the
    /// test calls no firmware function and writes nothing.
    firmware_test: FirmwareTestCache,
}

impl Ctx {
    /// Takes the first snapshot, which clients receive with their first GetState. `hw`: the
    /// hardware with the start-up capabilities and the feature modules.
    pub async fn new(hw: Hw, auth: Authorization, emitter: SignalEmitter<'static>) -> Self {
        let read_at = Instant::now();
        let (state, _) = read_state(&hw, None).await;
        Self {
            sysfs: hw.sysfs,
            caps: hw.caps,
            firmware: hw.firmware,
            gpu: hw.gpu,
            power_modes: hw.power_modes,
            charging: hw.charging,
            cpu_power: hw.cpu_power,
            auth,
            emitter,
            hardware: AsyncMutex::new(()),
            snapshot: Mutex::new(Snapshot {
                announced: Announced::from(&state),
                state,
                read_at,
                mode_read_at: read_at,
            }),
            clients: Mutex::new(HashSet::new()),
            wake: Arc::new(Event::new()),
            resumed: AtomicBool::new(false),
            profile_signal: Arc::new(AtomicBool::new(false)),
            mode_changed: Arc::new(Event::new()),
            firmware_test: FirmwareTestCache::new(),
        }
    }

    /// What setters and hooks work with.
    pub fn hw(&self) -> Hw {
        Hw {
            sysfs: self.sysfs.clone(),
            caps: self.caps.clone(),
            firmware: self.firmware.clone(),
            gpu: self.gpu.clone(),
            power_modes: self.power_modes.clone(),
            charging: self.charging.clone(),
            cpu_power: self.cpu_power.clone(),
        }
    }

    pub fn power_modes(&self) -> &Arc<PowerModes> {
        &self.power_modes
    }

    /// Looks at the power source and switches the thermal mode if it is due
    /// ([`crate::power_modes`]). Returns how long to wait for the next look; `None` = until woken.
    pub async fn follow_power_source(&self) -> Option<Duration> {
        let _hardware = self.hardware.lock().await;
        loop {
            let hw = self.hw();
            let look = zruntime::unblock(move || hw.power_modes.look(&hw, Instant::now())).await;
            match look {
                Look::Idle => return None,
                Look::Wait(left) => return Some(left),
                // Announced like a setter's write. Then looked at again: the switch took a while.
                Look::Acted(wrote) => self.refresh_locked(Cause::OwnWrite, wrote).await,
            };
        }
    }

    /// How long the monitor may wait before the next read: the poll interval while clients are
    /// connected, or what a feature module needs (watchdog, re-apply); `None` = only when woken.
    pub fn poll_interval(&self) -> Option<Duration> {
        [
            self.has_clients().then_some(POLL_INTERVAL),
            self.firmware.poll_interval(),
            self.gpu.poll_interval(),
            self.charging.poll_interval(&self.caps),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Called by the logind watcher once the system has resumed (and settled).
    pub fn note_resume(&self) {
        self.resumed.store(true, Ordering::Relaxed);
        self.wake.notify(usize::MAX);
        self.power_modes.wake().notify(usize::MAX);
    }

    /// True once after [`Ctx::note_resume`].
    pub fn take_resumed(&self) -> bool {
        self.resumed.swap(false, Ordering::Relaxed)
    }

    /// The kernel is to tell of the laptop's charger for the charging mode ([`Self::charger_moved`]).
    pub fn watches_charger(&self) -> bool {
        self.charging.watches_charger(&self.caps)
    }

    /// The kernel told of a change of the laptop's charger input: the monitor looks at once.
    pub fn charger_moved(&self) {
        self.charging.charger_moved();
        self.wake.notify(usize::MAX);
    }

    pub fn caps(&self) -> &Capabilities {
        &self.caps
    }

    pub fn wake(&self) -> &Arc<Event> {
        &self.wake
    }

    /// For the `platform_profile` watcher: set when the kernel signalled a change.
    pub fn profile_signal(&self) -> &Arc<AtomicBool> {
        &self.profile_signal
    }

    /// For the loop that calls [`Ctx::keep_desktop_profile`].
    pub fn mode_changed(&self) -> &Arc<Event> {
        &self.mode_changed
    }

    /// Asks power-profiles-daemon for the profile of the thermal mode if it missed the change
    /// ([`crate::profile_sync`]). Under the hardware lock: none of our setters changes the mode
    /// between the look at it and the request. Not in development mode, which must leave the system
    /// alone. False if the look failed.
    pub async fn keep_desktop_profile(&self) -> bool {
        if matches!(self.auth, Authorization::Disabled) {
            return true;
        }
        let _hardware = self.hardware.lock().await;
        let sysfs = self.sysfs.clone();
        let expected = move || {
            let sysfs = sysfs.clone();
            zruntime::unblock(move || profile_sync::expected(&sysfs))
        };
        let Some(profile) = expected().await else {
            return true;
        };
        let still = async move { expected().await == Some(profile) };
        match profile_sync::follow(self.emitter.connection(), profile, still).await {
            Ok(Followed::Asked { from }) => {
                info!(
                    from,
                    to = profile,
                    "the desktop's power profile had not followed the thermal mode"
                );
            }
            Ok(Followed::Already | Followed::Moved | Followed::NotOurs) => {}
            Err(err) => {
                warn!(profile, "cannot set the desktop's power profile: {err:#}");
                return false;
            }
        }
        true
    }

    /// Waits until no hardware access is in progress and keeps new ones out while the guard
    /// lives, so a write is never cut off between its steps. Used when the service stops: then the
    /// charging mode is read once more, as the one this boot ends with ([`Charging::before_off`]).
    pub async fn stop(&self) -> AsyncMutexGuard<'_, ()> {
        let hardware = self.hardware.lock().await;
        let hw = self.hw();
        zruntime::unblock(move || hw.charging.before_off(&hw)).await;
        hardware
    }

    /// The system is about to sleep and may not come back from it: the charging mode is read once
    /// more ([`Charging::before_off`]), after a write in progress.
    pub async fn before_sleep(&self) {
        let _hardware = self.hardware.lock().await;
        let hw = self.hw();
        zruntime::unblock(move || hw.charging.before_off(&hw)).await;
        self.charging.going_to_sleep();
    }

    /// The charging mode is to be read before the system sleeps (logind's delay lock is held for
    /// it, `crate::monitor`).
    pub fn looks_before_sleep(&self) -> bool {
        self.charging.looks_before_sleep(&self.caps)
    }

    /// Notified when [`Ctx::looks_before_sleep`] may have become true.
    pub fn charging_chosen(&self) -> &Event {
        self.charging.chosen()
    }

    /// The JSON of the firmware test ([`crate::firmware_test`]): made on the first call, without
    /// the hardware lock, and the same on every later one.
    pub async fn firmware_test(&self) -> Result<Arc<str>, serde_json::Error> {
        self.firmware_test.get(&self.sysfs).await
    }

    /// Re-reads the hardware and announces a change (monitor tick, start-up, resume).
    pub async fn refresh(&self, cause: Cause) {
        let _hardware = self.hardware.lock().await;
        self.refresh_locked(cause, false).await;
    }

    /// The state for GetState: the snapshot if it is recent, otherwise one fresh read that all
    /// callers waiting at the same time share.
    pub async fn state(&self) -> State {
        if let Some(state) = self.recent_state() {
            return state;
        }
        let _hardware = self.hardware.lock().await;
        if let Some(state) = self.recent_state() {
            return state;
        }
        self.refresh_locked(Cause::Poll, false).await
    }

    fn recent_state(&self) -> Option<State> {
        let snapshot = self.snapshot();
        (snapshot.read_at.elapsed() <= MAX_STATE_AGE).then(|| snapshot.state.clone())
    }

    /// Reads the hardware, lets the feature modules react to the change (re-apply, watchdog),
    /// stores the snapshot and sends StateChanged if the announced part changed (or always, with
    /// `force`). The caller holds `hardware`.
    async fn refresh_locked(&self, cause: Cause, force: bool) -> State {
        let mut read_at = Instant::now();
        let hw = self.hw();
        let (before, mode_read_at) = {
            let snapshot = self.snapshot();
            (snapshot.state.clone(), snapshot.mode_read_at)
        };
        let signalled = self.profile_signal.swap(false, Ordering::Relaxed);
        let due = mode_due(
            self.caps.fan_sensors,
            cause,
            signalled,
            mode_read_at.elapsed(),
        );
        let mode_before = before.thermal_mode;
        let (mut state, mut mode_read) = read_state(&hw, (!due).then(|| before.clone())).await;
        let again = {
            let (hw, after) = (hw.clone(), state.clone());
            zruntime::unblock(move || {
                let change = Change {
                    cause,
                    before: &before,
                    after: &after,
                };
                after_read(&hw, &change)
            })
            .await
        };
        if again {
            read_at = Instant::now();
            (state, mode_read) = read_state(&hw, None).await;
        } else {
            // What the look at it decided: the read could only say what was known before.
            self.charging.fill_state(&self.caps, &mut state);
        }
        let announce = {
            let mut snapshot = self.snapshot();
            let announced = Announced::from(&state);
            let changed = snapshot.announced != announced;
            snapshot.state = state.clone();
            snapshot.read_at = read_at;
            if mode_read {
                snapshot.mode_read_at = read_at;
            }
            snapshot.announced = announced;
            changed || force
        };
        tell_mode_change(&self.mode_changed, mode_before, state.thermal_mode);
        if announce {
            match serde_json::to_string(&state) {
                Ok(json) => {
                    if let Err(err) = Daemon::state_changed(&self.emitter, &json).await {
                        warn!("cannot emit StateChanged: {err}");
                    }
                }
                Err(err) => warn!("cannot serialise state: {err}"),
            }
        }
        state
    }

    fn snapshot(&self) -> MutexGuard<'_, Snapshot> {
        self.snapshot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Authorize → validate → write the allowlisted attribute → read back → refresh.
    async fn change(
        &self,
        request: &Request,
        sender: Option<&UniqueName<'_>>,
        interactive: bool,
    ) -> Result<Outcome, ControlError> {
        if let Authorization::Polkit(polkit) = &self.auth {
            polkit
                .check(sender.ok_or(ControlError::NotAuthorized)?, interactive)
                .await?;
        }

        let _hardware = self.hardware.lock().await;
        let (hw, owned) = (self.hw(), request.clone());
        let mut result = zruntime::unblock(move || {
            let result = match &owned {
                Request::BatteryMode(name) => hw.charging.pick(&hw, name),
                _ => setter::execute(&hw, &owned),
            };
            match (&owned, &result) {
                (Request::ThermalMode(_), Ok(_)) => hw.power_modes.mode_picked(&hw.sysfs),
                // The loop there listens for the charger from the first choice on.
                (Request::BatteryMode(_), Ok(_)) => {
                    hw.power_modes.wake().notify(usize::MAX);
                }
                _ => {}
            }
            result
        })
        .await;
        if let (Request::GpuMode(mode), Ok(_)) = (request, &result) {
            result = self.follow_gpu_mode(mode).await.and(result);
        }
        // Refreshed before the reply, so a GetState right after it sees the result. Also after
        // a failure: a multi-step write may have got half-way. A real write always announces
        // itself; anything else only if something moved.
        self.refresh_locked(Cause::OwnWrite, result == Ok(Outcome::Written))
            .await;
        result
    }

    /// Hybrid-Auto and Hybrid apply at once: starts or stops the lock service after a mode was
    /// set, also when it was set already (choosing Hybrid-Auto again starts a service that failed).
    /// systemd is asked on the system bus only; the development mode has no such unit.
    async fn follow_gpu_mode(&self, mode: &str) -> Result<(), ControlError> {
        if matches!(self.auth, Authorization::Disabled) {
            return Ok(());
        }
        let Some(verb) = self.gpu.lock_service(&self.sysfs, mode) else {
            return Ok(());
        };
        let done = systemd::finish(self.emitter.connection(), verb, gpu::auto::UNIT).await;
        match (verb, done) {
            (_, Ok(())) => Ok(()),
            (Verb::Start, Err(err)) => {
                self.gpu.withdraw_auto();
                Err(ControlError::Io(format!(
                    "the lock service of Hybrid-Auto cannot be started: {err:#}"
                )))
            }
            (Verb::Stop, Err(err)) => {
                // It ends by itself at its next look, without the choice on disk.
                warn!("cannot stop the lock service of Hybrid-Auto: {err:#}");
                Ok(())
            }
        }
    }

    /// Remembers `sender` as a client, so the monitor polls while it stays connected.
    pub fn note_client(&self, sender: Option<&UniqueName<'_>>) {
        let Some(sender) = sender else { return };
        let first = {
            let mut clients = self.clients();
            if clients.contains(sender.as_str()) {
                return;
            }
            clients.insert(sender.to_string());
            clients.len() == 1
        };
        if first {
            debug!(client = %sender, "first client; polling resumes");
            self.wake.notify(usize::MAX);
        }
    }

    pub fn has_clients(&self) -> bool {
        !self.clients().is_empty()
    }

    /// Forgets the clients for which `connected` is false; returns how many remain.
    pub fn retain_clients(&self, connected: impl Fn(&str) -> bool) -> usize {
        let mut clients = self.clients();
        clients.retain(|name| connected(name));
        clients.len()
    }

    fn clients(&self) -> MutexGuard<'_, HashSet<String>> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the feature modules do after a read (re-apply, watchdog, clean-up at start, the charging
/// mode). True when the state is to be read again. Each runs, whatever the others did.
fn after_read(hw: &Hw, change: &Change<'_>) -> bool {
    let firmware = hw.firmware.on_refresh(hw, change);
    let gpu = hw.gpu.on_refresh(hw, change);
    let charging = hw.charging.on_refresh(hw, change);
    firmware || gpu || charging
}

/// Wakes the loop that looks at the desktop's power profile, after another thermal mode was read.
fn tell_mode_change(changed: &Event, before: Option<ThermalMode>, after: Option<ThermalMode>) {
    if before != after {
        changed.notify(usize::MAX);
    }
}

/// Whether a read asks the firmware for the thermal mode.
/// With our kernel module (the 82RG) every read. Elsewhere it is read at start, after a
/// write and a resume, when the kernel signalled a change (Fn+Q does), when the charger changed
/// ([`read_hw_state`]) and otherwise every [`MODE_INTERVAL`].
fn mode_due(module: bool, cause: Cause, signalled: bool, since: Duration) -> bool {
    module || signalled || cause != Cause::Poll || since >= MODE_INTERVAL
}

/// Reads a fresh snapshot on the blocking pool: firmware-backed attributes and the hwmon reads
/// of our kernel module may wait for the EC mutex for over a second. `keep`: the last snapshot,
/// whose thermal mode is kept unless the charger changed ([`read_hw_state`]). True when the
/// mode was read.
async fn read_state(hw: &Hw, keep: Option<State>) -> (State, bool) {
    let hw = hw.clone();
    zruntime::unblock(move || read_hw_state(&hw, keep.as_ref())).await
}

/// The snapshot, with what the feature modules add (stored curve and limits, pending GPU mode,
/// watchdog warning, the modes per power source, the CPU package power).
fn read_hw_state(hw: &Hw, keep: Option<&State>) -> (State, bool) {
    // First, so that the time between two looks at the energy counter is that between two reads.
    let cpu_power = hw.cpu_power.look();
    let types = hw.charging.before_read();
    let (mut state, mode_read) = match keep {
        None => {
            let mode = hw.sysfs.mode_reading();
            (hw.sysfs.state_with(mode, types), true)
        }
        Some(last) => {
            let state = hw.sysfs.state_with(ModeReading::of(last), types);
            if state.power_source == last.power_source && state.ac_online == last.ac_online {
                (state, false)
            } else {
                let mode = hw.sysfs.mode_reading();
                let state = State {
                    thermal_mode: mode.mode,
                    extreme_active: mode.extreme,
                    ..state
                };
                (state, true)
            }
        }
    };
    hw.firmware.fill_state(&hw.caps, &mut state);
    hw.gpu.fill_state(&hw.sysfs, &mut state);
    hw.power_modes.fill_state(&mut state);
    hw.charging.fill_state(&hw.caps, &mut state);
    state.cpu_power_watts = cpu_power;
    (state, mode_read)
}

pub struct Daemon {
    ctx: Arc<Ctx>,
}

impl Daemon {
    pub fn new(ctx: Arc<Ctx>) -> Self {
        Self { ctx }
    }

    async fn handle(&self, request: Request, header: &Header<'_>) -> Result<(), DaemonError> {
        let sender = header.sender();
        self.ctx.note_client(sender);
        let caller = sender.map_or("<unknown>", |s| s.as_str());
        let interactive = header
            .primary()
            .flags()
            .contains(Flags::ALLOW_INTERACTIVE_AUTH);
        match self.ctx.change(&request, sender, interactive).await {
            Ok(outcome) => {
                info!(caller, ?request, ?outcome, "request applied");
                Ok(())
            }
            Err(err) => {
                warn!(caller, ?request, "request refused: {err}");
                Err(err.into())
            }
        }
    }
}

/// Logs a request whose argument failed the shape check, quoting only a short, escaped prefix.
fn log_malformed(header: &Header<'_>, method: &str, raw: &str, err: &ControlError) {
    let caller = header.sender().map_or("<unknown>", |s| s.as_str());
    let preview: String = raw.chars().take(LOG_PREVIEW_CHARS).collect();
    warn!(caller, method, argument = ?preview, bytes = raw.len(), "request refused: {err}");
}

fn json_error(err: serde_json::Error) -> DaemonError {
    DaemonError::Io(format!("cannot serialise reply: {err}"))
}

#[interface(name = "io.github.legioncontrol.Daemon1")]
impl Daemon {
    /// JSON of `Capabilities`.
    async fn get_capabilities(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String, DaemonError> {
        self.ctx.note_client(header.sender());
        serde_json::to_string(self.ctx.caps()).map_err(json_error)
    }

    /// JSON of `State`, at most a few seconds old.
    async fn get_state(&self, #[zbus(header)] header: Header<'_>) -> Result<String, DaemonError> {
        self.ctx.note_client(header.sender());
        serde_json::to_string(&self.ctx.state().await).map_err(json_error)
    }

    /// JSON of `FirmwareTest`. No polkit: it calls no firmware function, writes nothing, and only
    /// facts derived from the firmware's code leave. Made on the first call only.
    async fn get_firmware_test(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<String, DaemonError> {
        self.ctx.note_client(header.sender());
        let json = self.ctx.firmware_test().await.map_err(json_error)?;
        Ok(json.to_string())
    }

    /// "quiet" | "balanced" | "performance" ("custom" is refused with NotSupported).
    async fn set_thermal_mode(
        &self,
        mode: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        // The shape check runs before polkit; everything else keeps the polkit-first order.
        let request = Request::thermal_mode(mode)
            .inspect_err(|err| log_malformed(&header, "SetThermalMode", mode, err))?;
        self.handle(request, &header).await
    }

    /// "normal" | "conservation" | "rapid".
    async fn set_battery_mode(
        &self,
        mode: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        let request = Request::battery_mode(mode)
            .inspect_err(|err| log_malformed(&header, "SetBatteryMode", mode, err))?;
        self.handle(request, &header).await
    }

    async fn set_fn_lock(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.handle(Request::FnLock(enabled), &header).await
    }

    async fn set_usb_charging(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.handle(Request::UsbCharging(enabled), &header).await
    }

    /// Firmware Win-key lock (true = the Super key of the built-in keyboard is blocked).
    async fn set_win_key_lock(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.handle(Request::WinKeyLock(enabled), &header).await
    }

    /// Firmware touchpad lock. Locking is refused while no other mouse is connected.
    async fn set_touchpad_lock(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.handle(Request::TouchpadLock(enabled), &header).await
    }

    /// 0 ..= `keyboard_backlight_max`.
    async fn set_keyboard_backlight(
        &self,
        level: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.handle(Request::KeyboardBacklight(level), &header)
            .await
    }

    // Firmware features and GPU modes.

    /// Panel overdrive on/off.
    async fn set_panel_overdrive(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.handle(Request::PanelOverdrive(enabled), &header).await
    }

    /// Both fans at full speed.
    async fn set_fan_full_speed(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        self.handle(Request::FanFullSpeed(enabled), &header).await
    }

    /// Mode 1..=3 and exactly 10 levels.
    async fn set_fan_curve(
        &self,
        mode: u8,
        levels: Vec<u8>,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        let request = Request::fan_curve(mode, &levels).inspect_err(|err| {
            log_malformed(
                &header,
                "SetFanCurve",
                &format!("{} levels", levels.len()),
                err,
            )
        })?;
        self.handle(request, &header).await
    }

    /// "cpu-long-term" | "cpu-short-term" | "cpu-peak" | "cpu-temp-limit" | "gpu-ctgp" |
    /// "gpu-dynamic-boost" | "gpu-temp-limit".
    async fn set_custom_limit(
        &self,
        limit: &str,
        value: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        let request = Request::custom_limit(limit, value)
            .inspect_err(|err| log_malformed(&header, "SetCustomLimit", limit, err))?;
        self.handle(request, &header).await
    }

    /// "hybrid" | "igpu-only" | "auto" (Hybrid-Auto) | "dgpu".
    async fn set_gpu_mode(
        &self,
        mode: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        let request = Request::gpu_mode(mode)
            .inspect_err(|err| log_malformed(&header, "SetGpuMode", mode, err))?;
        self.handle(request, &header).await
    }

    /// GPU clock offsets in MHz; `enabled` false resets them to 0.
    async fn set_gpu_overclock(
        &self,
        enabled: bool,
        core_mhz: u32,
        memory_mhz: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        let oc = GpuOverclock {
            enabled,
            core_mhz,
            memory_mhz,
        };
        self.handle(Request::GpuOverclock(oc), &header).await
    }

    /// The thermal mode for each power source: "quiet" | "balanced" | "performance", and "custom"
    /// for `plugged_in`.
    async fn set_power_source_modes(
        &self,
        enabled: bool,
        plugged_in: &str,
        on_battery: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), DaemonError> {
        let request =
            Request::power_source_modes(enabled, plugged_in, on_battery).inspect_err(|err| {
                let raw =
                    format!("{plugged_in:.LOG_PREVIEW_CHARS$} {on_battery:.LOG_PREVIEW_CHARS$}");
                log_malformed(&header, "SetPowerSourceModes", &raw, err);
            })?;
        self.handle(request, &header).await
    }

    /// JSON of `State`. Sent when a setting or the power source changes (see [`Announced`]),
    /// not for sensor readings alone.
    #[zbus(signal)]
    pub async fn state_changed(emitter: &SignalEmitter<'_>, state_json: &str) -> zbus::Result<()>;

    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setter::testing::{fake_laptop, hw};
    use legion_control_core::fake::Model;
    use legion_control_core::{FanReading, TempReading, paths};
    use std::fs;
    use zbus::DBusError as _;
    use zruntime::SharedRuntime;

    #[test]
    fn only_another_mode_wakes_the_look_at_the_desktops_profile() {
        let heard = |before, after| {
            let changed = Event::new();
            let listener = changed.listen();
            tell_mode_change(&changed, before, after);
            zruntime::block_on(async {
                let runtime = SharedRuntime::current().unwrap();
                let wait = Duration::from_millis(20);
                runtime.timeout(wait, listener).await.is_ok()
            })
        };
        let (quiet, fast) = (Some(ThermalMode::Quiet), Some(ThermalMode::Performance));
        assert!(heard(fast, quiet) && heard(None, quiet));
        assert!(!heard(quiet, quiet) && !heard(None, None));
    }

    #[test]
    fn control_errors_map_to_contract_names() {
        let cases = [
            (
                ControlError::NotSupported("x".into()),
                "io.github.legioncontrol.Error.NotSupported",
            ),
            (
                ControlError::InvalidValue("x".into()),
                "io.github.legioncontrol.Error.InvalidValue",
            ),
            (
                ControlError::NotAuthorized,
                "io.github.legioncontrol.Error.NotAuthorized",
            ),
            (
                ControlError::Io("x".into()),
                "io.github.legioncontrol.Error.Io",
            ),
        ];
        for (err, name) in cases {
            let message = err.to_string();
            let mapped = DaemonError::from(err);
            assert_eq!(mapped.name().as_str(), name);
            assert_eq!(mapped.description(), Some(message.as_str()));
        }
    }

    #[test]
    fn sensor_readings_alone_are_not_announced() {
        let state = State {
            thermal_mode: Some(ThermalMode::Balanced),
            fn_lock: Some(false),
            ac_online: Some(true),
            ..State::default()
        };
        let mut sensors = state.clone();
        sensors.battery.percent = Some(80);
        sensors.battery.power_watts = Some(21.4);
        sensors.fans = vec![FanReading {
            label: "CPU fan".into(),
            rpm: 2400,
        }];
        sensors.temps = vec![TempReading {
            label: "CPU".into(),
            celsius: 71.0,
        }];
        sensors.dgpu = legion_control_core::DgpuPower::Active;
        assert_eq!(Announced::from(&state), Announced::from(&sensors));

        for changed in [
            State {
                thermal_mode: Some(ThermalMode::Performance),
                ..state.clone()
            },
            State {
                fn_lock: Some(true),
                ..state.clone()
            },
            State {
                thermal_mode: None,
                extreme_active: true,
                ..state.clone()
            },
            State {
                ac_online: Some(false),
                ..state.clone()
            },
            State {
                power_source: Some(PowerSource::Battery),
                ..state.clone()
            },
            State {
                power_source_modes: Some(PowerSourceModes::default()),
                ..state.clone()
            },
            State {
                keyboard_backlight: Some(1),
                ..state.clone()
            },
            State {
                panel_overdrive: Some(true),
                ..state.clone()
            },
            State {
                gpu_mode_pending: Some(GpuMode::Dgpu),
                ..state.clone()
            },
            State {
                thermal_warning: Some(legion_control_core::ThermalWarning {
                    sensor: "cpu".into(),
                    celsius: 96.0,
                    since_unix_s: 1,
                    action: legion_control_core::WatchdogAction::FullSpeed,
                }),
                ..state.clone()
            },
        ] {
            assert_ne!(Announced::from(&state), Announced::from(&changed));
        }
        // The lock service: what it says counts, the GPU's awake time is a reading.
        let locked = |state, awake_ms| State {
            gpu_auto: Some(GpuAutoStatus {
                version: GpuAutoStatus::VERSION,
                state,
                reason: None,
                holders: Vec::new(),
                awake_ms,
            }),
            ..State::default()
        };
        use legion_control_core::GpuAutoState::{Asleep, InUse};
        let asleep = Announced::from(&locked(Asleep, 10));
        assert_eq!(asleep, Announced::from(&locked(Asleep, 25_000)));
        assert_ne!(asleep, Announced::from(&locked(InUse, 10)));
        assert_ne!(asleep, Announced::from(&State::default()));
        let mut discharging = state.clone();
        discharging.battery.status = Some("Discharging".into());
        assert_ne!(Announced::from(&state), Announced::from(&discharging));
    }

    #[test]
    fn the_mode_is_read_less_often_without_our_kernel_module() {
        let second = Duration::from_secs(1);
        // Our module (the 82RG): every read.
        assert!(mode_due(true, Cause::Poll, false, Duration::ZERO));
        // Elsewhere: at start, after a write or a resume, after a signal, every 30 s.
        for cause in [Cause::Start, Cause::OwnWrite, Cause::Resume] {
            assert!(mode_due(false, cause, false, Duration::ZERO), "{cause:?}");
        }
        assert!(mode_due(false, Cause::Poll, true, Duration::ZERO));
        assert!(!mode_due(false, Cause::Poll, false, MODE_INTERVAL - second));
        assert!(mode_due(false, Cause::Poll, false, MODE_INTERVAL));
        assert_eq!(MODE_INTERVAL, 30 * second);
    }

    #[test]
    fn a_kept_mode_reads_no_profile_file_until_the_charger_changes() {
        for model in Model::names() {
            let dir = tempfile::TempDir::new().unwrap();
            let hw = hw(fake_laptop(&model, &dir.path().join("sys")), dir.path());
            let (first, read) = read_hw_state(&hw, None);
            assert!(read, "{model}");
            // The profile can no longer be read at all: a kept mode does not try.
            for file in [
                hw.sysfs.profiles().read_path(),
                hw.sysfs.platform_profile_path(),
            ] {
                let _ = fs::remove_file(&file);
                fs::create_dir_all(&file).unwrap();
            }
            let (kept, read) = read_hw_state(&hw, Some(&first));
            assert!(!read, "{model}");
            assert_eq!(
                (kept.thermal_mode, kept.extreme_active),
                (first.thermal_mode, first.extreme_active),
                "{model}"
            );
            // The charger changes: the mode is read (and here cannot be).
            let supplies = hw.sysfs.path(paths::POWER_SUPPLIES);
            for supply in fs::read_dir(&supplies).unwrap().flatten() {
                let online = supply.path().join("online");
                if let Ok(text) = fs::read_to_string(&online) {
                    let flipped = if text.trim() == "1" { "0" } else { "1" };
                    fs::write(&online, flipped).unwrap();
                }
            }
            let (after, read) = read_hw_state(&hw, Some(&kept));
            assert!(read, "{model}");
            assert_ne!(after.power_source, kept.power_source, "{model}");
            assert_eq!(after.thermal_mode, None, "{model}");
        }
    }

    /// On a laptop the project did not test, starting the
    /// service writes nothing to the hardware, whatever an earlier run stored (unless the mode
    /// follows the charger, which the user turns on, or a charging mode the user chose was changed
    /// while Linux was off or both charging modes are on, `charging::tests`). The one exception is the
    /// way out of a
    /// Custom mode the firmware still runs, which another tool may have entered on an 82RG
    /// with another graphics card: Balanced (`firmware::tests`). Where Custom goes through
    /// lenovo-wmi-other (`mainline-tested*`) it is offered, and a stored choice the firmware no
    /// longer runs is forgotten without a write; one it still runs is entered again
    /// (`a_custom_mode_the_firmware_still_runs_is_entered_again`).
    #[test]
    fn starting_on_a_basic_laptop_writes_nothing() {
        use crate::firmware::Settings;
        use crate::gpu::boot::BootRequest;
        use crate::setter::written;
        use crate::store::Store;
        use legion_control_core::support::ModelStatus;
        use legion_control_core::{FanCurve, GpuBootMode, ThermalMode};

        let mut untested = 0;
        for (model, in_custom) in Model::names()
            .into_iter()
            .flat_map(|model| [(model.clone(), false), (model, true)])
        {
            let dir = tempfile::TempDir::new().unwrap();
            let sysfs = fake_laptop(&model, &dir.path().join("sys"));
            if sysfs.support().status == ModelStatus::Verified {
                continue;
            }
            untested += 1;
            // What a run on another configuration may have left: Custom, a curve, overdrive, iGPU
            // only for the next start, a firmware iGPU mode set outside it, the firmware in
            // Custom.
            let state = Store::new(dir.path().join("state"));
            Settings {
                custom_selected: true,
                panel_overdrive: Some(false),
                fan_curve: Some(FanCurve {
                    mode: 2,
                    levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9],
                }),
                ..Settings::default()
            }
            .save(&state);
            BootRequest::save(&state, GpuBootMode::IgpuOnly).unwrap();
            // A charging mode chosen through the service, as it is now.
            if let Some(mode) = sysfs.state().battery_mode {
                Charging::load(state.clone(), sysfs.boot_id()).picked(mode.code());
                assert!(state.exists(crate::store::CHARGING_FILE), "{model}");
            }
            let module = sysfs.lcw_path(paths::IGPU_MODE).exists();
            if module {
                fs::write(sysfs.lcw_path(paths::IGPU_MODE), "2\n").unwrap();
            }
            let in_custom = in_custom && module;
            if in_custom {
                fs::write(sysfs.lcw_path(paths::THERMAL_MODE_SELECTED), "255\n").unwrap();
                fs::write(sysfs.lcw_path(paths::THERMAL_MODE_EFFECTIVE), "3\n").unwrap();
                fs::write(sysfs.profiles().read_path(), "custom\n").unwrap();
            }
            let hw = hw(sysfs, dir.path());
            let listed = model.starts_with("mainline-tested");
            assert_eq!(
                hw.caps.thermal_modes.contains(&ThermalMode::Custom),
                listed,
                "{model}"
            );
            written::take();

            // As `main` starts it: the key locks, the first snapshot, the start-up read.
            setter::unlock_key_locks(&hw.sysfs, &hw.caps);
            let (first, _) = read_hw_state(&hw, None);
            let (state, _) = read_hw_state(&hw, None);
            let change = Change {
                cause: Cause::Start,
                before: &first,
                after: &state,
            };
            after_read(&hw, &change);
            let look = hw.power_modes.look(&hw, Instant::now());
            assert!(matches!(look, Look::Idle), "{model}");
            let writes = written::take();
            if in_custom {
                let balanced = (hw.sysfs.platform_profile_path(), "balanced".to_owned());
                assert_eq!(writes, [balanced], "{model}");
            } else {
                assert_eq!(writes, [], "{model}");
            }
            // Where the GPU modes go without the MUX, iGPU only waits for the start-up helper
            // (which did not run here); elsewhere no MUX interface could take it back.
            let request = if listed {
                GpuBootMode::IgpuOnly
            } else {
                GpuBootMode::Hybrid
            };
            let store = Store::new(dir.path().join("state"));
            assert_eq!(BootRequest::load(&store), request, "{model}");
            // The stored Custom choice is forgotten everywhere.
            assert!(!Settings::load(&store).custom_selected, "{model}");
        }
        assert!(untested >= 24, "{untested}");
    }

    /// Where Custom goes through lenovo-wmi-other, a selected Custom that the firmware still runs
    /// at the start is entered again, with the stored limits; on battery it is left for Balanced.
    #[test]
    fn a_custom_mode_the_firmware_still_runs_is_entered_again() {
        use crate::firmware::Settings;
        use crate::setter::written;
        use crate::store::Store;
        use legion_control_core::{CustomLimit, LimitValue, ThermalMode};

        for plugged in [true, false] {
            let dir = tempfile::TempDir::new().unwrap();
            let sysfs = fake_laptop("mainline-tested", &dir.path().join("sys"));
            let state = Store::new(dir.path().join("state"));
            Settings {
                custom_selected: true,
                custom_limits: vec![LimitValue {
                    limit: CustomLimit::CpuPeak,
                    value: 120,
                }],
                ..Settings::default()
            }
            .save(&state);
            fs::write(sysfs.profiles().read_path(), "custom\n").unwrap();
            if !plugged {
                fs::write(sysfs.path(paths::AC_ONLINE), "0\n").unwrap();
            }
            let hw = hw(sysfs, dir.path());
            written::take();
            let (first, _) = read_hw_state(&hw, None);
            let (after, _) = read_hw_state(&hw, None);
            assert_eq!(after.thermal_mode, Some(ThermalMode::Custom));
            let change = Change {
                cause: Cause::Start,
                before: &first,
                after: &after,
            };
            assert!(after_read(&hw, &change));
            let root = hw.sysfs.root().to_owned();
            let writes: Vec<(String, String)> = written::take()
                .into_iter()
                .map(|(path, value)| {
                    let inside = path.strip_prefix(&root).unwrap();
                    (format!("/{}", inside.display()), value)
                })
                .collect();
            let attribute = |name: &str| {
                format!(
                    "/sys/class/firmware-attributes/lenovo-wmi-other-0/attributes/{name}/current_value"
                )
            };
            if plugged {
                let expected = [
                    (
                        "/sys/class/platform-profile/platform-profile-0/profile".to_owned(),
                        "custom",
                    ),
                    (attribute("ppt_pl1_spl"), "70"),
                    (attribute("ppt_pl2_sppt"), "85"),
                    (attribute("ppt_pl3_fppt"), "120"),
                    (attribute("cpu_temp"), "100"),
                ]
                .map(|(path, value)| (path, value.to_owned()));
                assert_eq!(writes, expected);
                assert!(Settings::load(&state).custom_selected);
                let (now, _) = read_hw_state(&hw, None);
                let values: Vec<u32> = now.custom_limits.iter().map(|v| v.value).collect();
                assert_eq!(values, [70, 85, 120, 100]);
            } else {
                let balanced = (paths::PLATFORM_PROFILE.to_owned(), "balanced".to_owned());
                assert_eq!(writes, [balanced]);
                assert!(!Settings::load(&state).custom_selected);
            }
        }
    }

    /// What GetCapabilities and GetState answer right after the start, on every fake laptop, on
    /// the 82RG under another machine type (our module bound with `force=1`), on the 82RG after
    /// each decision of the GPU start-up helper, and on `mainline-tested` (GPU modes without the
    /// MUX) after the helper ran and in a boot with the display on the NVIDIA GPU: the files in
    /// `testdata/dbus/`, one pair per case (the inode of the LenovoLegionLinux module's folder,
    /// which differs in each tree, as a stand-in).
    /// Any change of behaviour there shows as a change of those files. Run the test with
    /// `LEGION_CONTROL_BLESS=1` to write them again, and read the difference before keeping it.
    #[test]
    fn the_dbus_answers_of_the_fake_laptops_stay_as_they_were() {
        use crate::setter::testing::{hw_started, put};
        use legion_control_core::{GpuBootMode, GpuBootReason, GpuBootStatus};
        use std::path::Path;

        struct Case {
            name: String,
            model: String,
            /// Another DMI `product_name` for the tree.
            machine_type: Option<&'static str>,
            /// What the start-up helper decided in this boot.
            boot: Option<GpuBootStatus>,
            /// Files of the tree written before the start.
            files: &'static [(&'static str, &'static str)],
        }
        let boot = |requested, applied, reason| GpuBootStatus {
            version: GpuBootStatus::VERSION,
            requested,
            applied,
            reason,
        };
        let on_82rg = |name: &str, machine_type, boot| Case {
            name: name.to_owned(),
            model: "82rg".to_owned(),
            machine_type,
            boot,
            files: &[],
        };
        let mut cases: Vec<Case> = Model::names()
            .into_iter()
            .map(|model| Case {
                name: model.clone(),
                model,
                machine_type: None,
                boot: None,
                files: &[],
            })
            .collect();
        cases.extend([
            on_82rg("82rg-as-82wm", Some("82WM"), None),
            on_82rg(
                "82rg-boot-not-requested",
                None,
                Some(boot(
                    GpuBootMode::Hybrid,
                    GpuBootMode::Hybrid,
                    Some(GpuBootReason::NotRequested),
                )),
            ),
            on_82rg(
                "82rg-boot-igpu-only",
                None,
                Some(boot(GpuBootMode::IgpuOnly, GpuBootMode::IgpuOnly, None)),
            ),
            on_82rg(
                "82rg-boot-display-on-dgpu",
                None,
                Some(boot(
                    GpuBootMode::IgpuOnly,
                    GpuBootMode::Hybrid,
                    Some(GpuBootReason::DisplayOnDgpu),
                )),
            ),
            Case {
                name: "mainline-tested-boot-not-requested".to_owned(),
                model: "mainline-tested".to_owned(),
                machine_type: None,
                boot: Some(boot(
                    GpuBootMode::Hybrid,
                    GpuBootMode::Hybrid,
                    Some(GpuBootReason::NotRequested),
                )),
                files: &[],
            },
            // The MUX switched to dGPU only in the firmware setup.
            Case {
                name: "mainline-tested-display-on-dgpu".to_owned(),
                model: "mainline-tested".to_owned(),
                machine_type: None,
                boot: Some(boot(
                    GpuBootMode::IgpuOnly,
                    GpuBootMode::Hybrid,
                    Some(GpuBootReason::DisplayOnDgpu),
                )),
                files: &[
                    ("/sys/bus/pci/devices/0000:02:00.0/boot_vga", "1\n"),
                    ("/sys/bus/pci/devices/0000:00:02.0/boot_vga", "0\n"),
                ],
            },
        ]);

        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/dbus");
        let bless = std::env::var_os("LEGION_CONTROL_BLESS").is_some_and(|v| v == "1");
        let mut expected_files = Vec::new();
        let mut changed = Vec::new();
        for case in &cases {
            let dir = tempfile::TempDir::new().unwrap();
            let sysfs = fake_laptop(&case.model, &dir.path().join("sys"));
            if let Some(machine_type) = case.machine_type {
                put(
                    &sysfs,
                    paths::DMI_PRODUCT_NAME,
                    &format!("{machine_type}\n"),
                );
            }
            if let Some(status) = case.boot {
                let text = serde_json::to_string(&status).unwrap();
                put(&sysfs, paths::GPU_BOOT_STATUS, &format!("{text}\n"));
            }
            for (file, text) in case.files {
                put(&sysfs, file, text);
            }
            let hw = hw_started(sysfs, dir.path());
            let (state, _) = read_hw_state(&hw, None);
            // Equal pretty JSON is equal compact JSON, which is what the bus carries; but for the
            // load of the LenovoLegionLinux module, the inode of its folder, which differs in each
            // tree: checked here, and kept as a stand-in.
            let mut caps = serde_json::to_string_pretty(&*hw.caps).unwrap();
            if let Some(load) = hw.caps.lll_instance {
                assert_eq!(
                    Some(load),
                    legion_control_core::lll::instance(&hw.sysfs),
                    "{}",
                    case.name
                );
                caps = caps.replace(
                    &format!("\"lll_instance\": {load}"),
                    "\"lll_instance\": \"(the inode of /sys/module/legion_laptop)\"",
                );
            }
            let answers = [
                ("capabilities", caps),
                ("state", serde_json::to_string_pretty(&state).unwrap()),
            ];
            for (what, json) in answers {
                let text = json + "\n";
                let file = format!("{}.{what}.json", case.name);
                let path = folder.join(&file);
                expected_files.push(file.clone());
                if bless {
                    fs::create_dir_all(&folder).unwrap();
                    fs::write(&path, &text).unwrap();
                    continue;
                }
                let kept = fs::read_to_string(&path).unwrap_or_else(|err| {
                    panic!(
                        "{}: {err} (LEGION_CONTROL_BLESS=1 writes it)",
                        path.display()
                    )
                });
                if kept != text {
                    let line = kept
                        .lines()
                        .zip(text.lines())
                        .position(|(a, b)| a != b)
                        .unwrap_or_else(|| kept.lines().count().min(text.lines().count()));
                    changed.push(format!("{file} from line {}", line + 1));
                }
            }
        }
        assert!(
            changed.is_empty(),
            "the answers changed: {changed:?}; compare with LEGION_CONTROL_BLESS=1 and git diff"
        );
        // No file is left of a case that is gone.
        let mut found: Vec<String> = fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        found.sort();
        expected_files.sort();
        assert_eq!(found, expected_files, "{}", folder.display());
    }
}
