//! Hybrid-Auto (docs/DESIGN.md 4.2): `legion-controld --gpu-auto`, run by
//! `legion-control-gpu-auto.service` from boot while the mode is chosen.
//!
//! Plugged in, it does nothing: plain Hybrid. On battery it holds one kernel object, a device
//! filter that refuses every new open of the NVIDIA GPU ([`filter`]), so the GPU sleeps once the
//! programs that had it open are idle or closed. It makes no NVIDIA, desktop or firmware call,
//! changes no file permission, removes no device and ends no program.
//!
//! * [`facts`]: the GPU's device numbers, whether the GPU sleeps;
//! * [`holders`]: who has the GPU open;
//! * [`lock`]: engaging the filter and checking that it works;
//! * [`machine`]: when to lock, and what that means for the user;
//! * [`watch`]: logind, which like [`uevents`] wakes the loop here before its timer.
//!
//! It fails open. The filter exists only as long as this process: a crash, a kill, the watchdog or
//! `systemctl stop` leave plain Hybrid. So does every failed check, with the reason in the status
//! file. An unknown power source counts as plugged in. In a boot with the MUX on dGPU only, where
//! the desktop runs on the GPU, it ends at once.
//!
//! Its only inputs are the kernel, logind and whether the flag file exists; it has no D-Bus
//! interface.

mod facts;
mod filter;
mod holders;
mod lock;
mod machine;
mod notify;
mod powerd;
mod switcheroo;
mod watch;

use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, bail};
use legion_control_core::read::{SYSFS_ROOT_ENV, Sysfs};
use legion_control_core::uevents::{self, Uevents};
use legion_control_core::{GpuAutoReason, GpuAutoState, GpuAutoStatus, PowerSource, paths};
use rustix::time::{ClockId, clock_gettime};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, info, warn};
use zbus::Connection;
use zruntime::signal::{Signal, Signals};
use zruntime::{Event, SharedRuntime};

use self::facts::{Gpu, Role};
use self::holders::Holder;
use self::lock::{Kernel, Live, Lock, Places};
use self::machine::{Action, Desktop, LOGIN_GRACE, LOGIN_LIMIT, Look, Machine};
use self::notify::Notifier;
use self::powerd::Powerd;
use self::watch::{Front, Login, Logind};
use crate::store::{GPU_AUTO_FILE, SYSTEM_STATE_DIR, Store};

/// The unit that runs this.
pub const UNIT: &str = "legion-control-gpu-auto.service";

const VERSION: u32 = 1;
/// Kernel events that can change what there is to lock, or whether to.
const EVENTS: &[&str] = &[uevents::POWER_SUPPLY, uevents::DRM, "sound", "module"];
/// Longest time between two looks when the kernel's events cannot be received.
const BLIND_TICK: Duration = Duration::from_secs(2);
/// The boot clock runs on during suspend, the monotonic one does not. A larger jump between them
/// was one.
const SUSPEND_JUMP: Duration = Duration::from_secs(1);
/// After a screen may have been connected, how long and how often to look for it: the kernel only
/// knows once the compositor has asked it, and the screen's sound waits for that ([`facts`]).
const SCREEN_WATCH: Duration = Duration::from_secs(5);
const SCREEN_TICK: Duration = Duration::from_millis(500);

/// [`GPU_AUTO_FILE`] in the state store, `{"version":1}`: Hybrid-Auto is chosen. Only whether it
/// exists counts (the unit's condition can check no more). Written and removed by the daemon.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flag {
    version: u32,
}

impl Flag {
    pub fn is_set(store: &Store) -> bool {
        store.exists(GPU_AUTO_FILE)
    }

    pub fn set(store: &Store) -> io::Result<()> {
        store.save(GPU_AUTO_FILE, &Self { version: VERSION })
    }

    pub fn clear(store: &Store) -> io::Result<()> {
        store.remove(GPU_AUTO_FILE)
    }
}

/// The NVIDIA GPU certainly has the built-in screen: the MUX is on dGPU only in this boot. For when
/// the kernel module, which knows the MUX, is missing.
pub fn drives_the_panel(sysfs: &Sysfs) -> bool {
    Gpu::find(sysfs).is_some_and(|gpu| gpu.role(sysfs) == Role::Panel)
}

/// `legion-controld --gpu-auto`: runs until the mode is no longer chosen or systemd stops it.
/// Success at once in a boot with the MUX on dGPU only. Whatever else is in the way of a lock is
/// reported instead.
pub fn run() -> ExitCode {
    if let Err(code) = check_root("--gpu-auto") {
        return code;
    }
    match zruntime::block_on(supervise()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            error!("{err:#}");
            ExitCode::FAILURE
        }
    }
}

/// `legion-controld --gpu-auto-stopped` (`ExecStopPost=`): undoes what a lock service that was
/// killed could not ([`switcheroo`], [`powerd`]). The lock itself went with its process.
pub fn run_stopped() -> ExitCode {
    if let Err(code) = check_root("--gpu-auto-stopped") {
        return code;
    }
    let switcheroo = Path::new(switcheroo::MARKER);
    let powerd = Path::new(powerd::MARKER);
    if switcheroo.exists() || powerd.exists() {
        let resumed = zruntime::block_on(async {
            let conn = Connection::system().await?;
            // Both, whatever becomes of the first one.
            let first = switcheroo::resume(&conn, switcheroo).await;
            powerd::resume(&conn, powerd).await.and(first)
        });
        if let Err(err) = resumed {
            // Expected while the system shuts down.
            info!("switcheroo-control or nvidia-powerd was not started again: {err:#}");
        }
    }
    ExitCode::SUCCESS
}

fn check_root(argument: &str) -> Result<(), ExitCode> {
    if std::env::var_os(SYSFS_ROOT_ENV).is_some() {
        warn!("{SYSFS_ROOT_ENV} is ignored by {argument}");
    }
    if rustix::process::geteuid().is_root() {
        return Ok(());
    }
    error!("{argument} must run as root ({UNIT})");
    Err(ExitCode::FAILURE)
}

async fn supervise() -> anyhow::Result<()> {
    let systemd = Notifier::from_env();
    let places = Places::live();
    if drives_the_panel(&places.sysfs) {
        info!("the display runs on the NVIDIA GPU in this boot (dGPU only): nothing to lock");
        // systemd takes an exit before this message for a failure.
        systemd.ready();
        systemd.stopping();
        return Ok(());
    }
    let runtime = SharedRuntime::current().context("no zruntime runtime on this thread")?;
    let wake = Arc::new(Event::new());
    let stop = stop_on_signals(&runtime, wake.clone())?;
    let woken = wake.clone();
    let uevents = Uevents::listen(EVENTS, move || {
        woken.notify(usize::MAX);
    })
    .inspect_err(|err| warn!("no kernel events ({err}); looking more often instead"))
    .ok();
    let conn = Connection::system()
        .await
        .context("cannot connect to the system bus")?;
    let logind = Logind::watch(&conn, &runtime, wake.clone())
        .await
        .context("cannot watch logind")?;

    let store = Store::new(SYSTEM_STATE_DIR);
    let switcheroo = Path::new(switcheroo::MARKER);
    let mut powerd = Powerd::default();
    let mut clocks = Clocks::default();
    let mut supervisor = Supervisor::new(Live, places);
    let mut written = None;
    let mut started = false;
    loop {
        // Before looking: what changes meanwhile ends the wait below at once.
        let listener = wake.listen();
        if stop.load(Ordering::Relaxed) {
            info!("stopping");
            break;
        }
        if !Flag::is_set(&store) {
            info!("Hybrid-Auto is no longer chosen");
            break;
        }
        if conn.is_closed() {
            bail!("the system bus connection ended");
        }
        // Unlocking never waits for logind: it is asked only on battery.
        let front = if supervisor.on_battery() {
            logind.front().await
        } else {
            Front::default()
        };
        let (now, resumed) = clocks.read();
        let events = Events {
            resumed,
            screens: uevents.as_ref().is_some_and(Uevents::take_screens),
        };
        let (status, tick) = supervisor.look(now, events, &front);

        let state = status.state;
        if written.as_ref() != Some(&status) {
            match write_status(&status) {
                Ok(()) => written = Some(status),
                // Tried again at the next look. The lock works without the file; only the app and
                // the daemon read it.
                Err(err) => warn!("cannot write {}: {err}", paths::GPU_AUTO_STATUS),
            }
        }
        if !started {
            systemd.ready();
            started = true;
        }
        systemd.alive(state.code());
        switcheroo::follow(&conn, switcheroo, state.is_locked()).await;
        let marker = Path::new(powerd::MARKER);
        powerd.follow(&conn, marker, state.is_locked()).await;

        let blind = !uevents.as_ref().is_some_and(Uevents::is_alive);
        let tick = if blind { tick.min(BLIND_TICK) } else { tick };
        // A time-out is the normal tick.
        let _ = runtime.timeout(tick, listener).await;
    }
    supervisor.release();
    systemd.stopping();
    switcheroo::follow(&conn, switcheroo, false).await;
    powerd.follow(&conn, Path::new(powerd::MARKER), false).await;
    Ok(())
}

/// The flag this returns is set, and the loop woken, when the service has to stop.
fn stop_on_signals(runtime: &SharedRuntime, wake: Arc<Event>) -> anyhow::Result<Arc<AtomicBool>> {
    let mut signals = Signals::new(runtime, [Signal::Terminate, Signal::Interrupt])
        .context("cannot handle termination signals")?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    runtime
        .spawn("termination signals", async move {
            // An error means no signal can be received any more: stop as well.
            let _ = signals.recv().await;
            flag.store(true, Ordering::Relaxed);
            wake.notify(usize::MAX);
        })
        .detach();
    Ok(stop)
}

fn write_status(status: &GpuAutoStatus) -> io::Result<()> {
    let mut json = serde_json::to_string(status).map_err(io::Error::other)?;
    json.push('\n');
    super::boot::write_file(Path::new(paths::GPU_AUTO_STATUS), &json)
}

/// Tells a resume from the two clocks, whatever caused the suspend.
#[derive(Default)]
struct Clocks {
    suspended: Option<Duration>,
}

impl Clocks {
    /// The time without suspend, and whether the system was suspended since the last call.
    fn read(&mut self) -> (Duration, bool) {
        let read = |id| Duration::try_from(clock_gettime(id)).unwrap_or_default();
        let now = read(ClockId::Monotonic);
        (now, self.jumped(read(ClockId::Boottime), now))
    }

    fn jumped(&mut self, boot: Duration, now: Duration) -> bool {
        let suspended = boot.saturating_sub(now);
        let before = self.suspended.replace(suspended).unwrap_or(suspended);
        suspended.saturating_sub(before) > SUSPEND_JUMP
    }
}

/// What happened since the last look.
#[derive(Clone, Copy, Debug, Default)]
struct Events {
    /// The system was suspended.
    resumed: bool,
    /// A screen may have been connected or removed.
    screens: bool,
}

/// One look at a time: reads the facts, lets the [`Machine`] decide, does it, and says what to
/// report.
struct Supervisor<K: Kernel> {
    places: Places,
    lock: Lock<K>,
    machine: Machine,
    /// Who has the GPU open, while it is locked.
    holders: Vec<Holder>,
    /// The last event that may have been a screen.
    screens_at: Option<Duration>,
    reported: Option<(GpuAutoState, Option<GpuAutoReason>)>,
}

impl<K: Kernel> Supervisor<K> {
    fn new(kernel: K, places: Places) -> Self {
        Self {
            lock: Lock::new(kernel, places.clone()),
            places,
            machine: Machine::new(),
            holders: Vec::new(),
            screens_at: None,
            reported: None,
        }
    }

    /// Never locks on a guess: an unknown power source counts as plugged in.
    fn on_battery(&self) -> bool {
        self.places.sysfs.power_source() == Some(PowerSource::Battery)
    }

    /// Also done by the kernel when this process ends.
    fn release(&mut self) {
        self.lock.release();
    }

    /// `front` is used only on battery. Returns the status and the longest time to the next look.
    fn look(&mut self, now: Duration, events: Events, front: &Front) -> (GpuAutoStatus, Duration) {
        let battery = self.on_battery();
        let look = Look {
            battery,
            resumed: events.resumed,
            desktop: if battery {
                self.desktop(now, front)
            } else {
                Desktop::None
            },
        };
        let result = match self.machine.next(now, &look) {
            Action::Nothing => None,
            Action::Unlock => {
                self.lock.release();
                info!("the NVIDIA GPU is unlocked");
                None
            }
            Action::Lock => Some(self.lock.engage(front.logind)),
            Action::Check => Some(self.lock.check(front.logind)),
        };
        self.holders = match result {
            Some(result) => {
                let power = self.gpu().map(|gpu| gpu.power()).unwrap_or_default();
                let done = result.as_ref().map(|_| ()).map_err(|&reason| reason);
                self.machine.done(now, done, power);
                result.unwrap_or_default()
            }
            None => Vec::new(),
        };
        debug_assert_eq!(self.machine.is_locked(), self.lock.is_engaged());
        if events.screens {
            self.screens_at = Some(now);
        }
        (self.status(), self.tick(now))
    }

    fn tick(&self, now: Duration) -> Duration {
        let tick = self.machine.tick();
        let watched = |at: Duration| now.saturating_sub(at) < SCREEN_WATCH;
        if self.machine.is_locked() && self.screens_at.is_some_and(watched) {
            tick.min(SCREEN_TICK)
        } else {
            tick
        }
    }

    fn gpu(&self) -> Option<Gpu> {
        Gpu::find(&self.places.sysfs)
    }

    fn desktop(&self, now: Duration, front: &Front) -> Desktop {
        match front.session {
            Login::Greeter => Desktop::Greeter,
            Login::None => Desktop::None,
            Login::User { uid, since } => {
                let age = now.saturating_sub(since);
                // Looked for only while it can make a difference.
                let drm = (LOGIN_GRACE..LOGIN_LIMIT).contains(&age)
                    && self.lock.numbers().is_ok_and(|numbers| {
                        let holders = self.lock.holders(&numbers);
                        holders.iter().any(|h| h.uid == uid && h.drm)
                    });
                Desktop::User { age, drm }
            }
        }
    }

    fn status(&mut self) -> GpuAutoStatus {
        let state = self.machine.state();
        let reason = match state {
            GpuAutoState::Failed => self.machine.failure(),
            GpuAutoState::InUse => self.why_awake(),
            _ => None,
        };
        if self.reported != Some((state, reason)) {
            let why = reason.map(GpuAutoReason::code);
            if state == GpuAutoState::Failed {
                warn!(why, "the lock does not work; running as plain Hybrid");
            } else {
                info!(state = state.code(), why, "Hybrid-Auto");
            }
            self.reported = Some((state, reason));
        }
        if state == GpuAutoState::InUse {
            debug!(holders = ?self.holders, "still awake");
        }
        GpuAutoStatus {
            version: GpuAutoStatus::VERSION,
            state,
            reason,
            holders: self.holders.iter().map(Holder::status).collect(),
            awake_ms: self.machine.awake_ms(),
        }
    }

    /// The reason to show, or `None` for the programs that could be closed.
    fn why_awake(&self) -> Option<GpuAutoReason> {
        let gpu = self.gpu();
        if gpu.as_ref().is_some_and(Gpu::external_screen) {
            Some(GpuAutoReason::ExternalScreen)
        } else if gpu.as_ref().is_some_and(Gpu::sleep_disabled) {
            Some(GpuAutoReason::SleepDisabled)
        } else if self.holders.iter().all(|holder| holder.desktop) {
            Some(GpuAutoReason::Unknown)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests;
