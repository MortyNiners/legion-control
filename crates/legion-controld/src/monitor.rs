//! Change detection: StateChanged whenever a setting or the power source differs from what was
//! last announced (see `service::Announced`).
//!
//! Most attributes (charge type, Fn lock, AC, battery) change silently, so the state is polled
//! every [`POLL_INTERVAL`], but only while a client is connected: a client is a bus connection
//! that has called the daemon (the GUI calls GetCapabilities and GetState as soon as it starts),
//! and it stops counting once it leaves the bus. Without clients nothing polls, so an idle system
//! does no periodic ACPI/EC work; GetState then reads afresh on demand.
//!
//! `platform_profile` additionally supports `sysfs_notify` (Fn+Q, other tools), so a watcher
//! thread wakes the loop at once when it changes, with or without clients. Reading the thermal
//! mode is a firmware call; where our kernel module is not bound, a poll reads it only after such
//! a signal, a change of the charger or [`MODE_INTERVAL`] (`service::mode_due`).
//!
//! The feature modules (docs/DESIGN.md 4) may ask for reads without clients
//! (`Ctx::poll_interval`: watchdog, re-apply on AC change, dGPU wake), and a logind watcher
//! reports resume from suspend. Every read hands the change to the modules (`crate::hooks`).
//!
//! The thermal mode per power source ([`crate::power_modes`]) has its own loop here, apart from
//! those reads: while it is on, the kernel's power supply events wake it, with or without clients,
//! and it reads nothing but the power source.
//!
//! The charging mode after a start ([`crate::charging`]): before the system sleeps, the mode is read
//! once more, since the laptop may not come back (an empty battery, a hibernation image that is not
//! resumed). While a choice is stored, logind's delay lock for sleep gives that read its time.

use std::collections::HashSet;
use std::convert::Infallible;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use legion_control_core::uevents::{POWER_SUPPLY, Uevents};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;
use tracing::{debug, info, warn};
use zbus::Connection;
use zbus::fdo::DBusProxy;
use zruntime::{Event, SharedRuntime};

use crate::hooks::Cause;
use crate::service::Ctx;

pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

pub use legion_control_core::profiles::MODE_INTERVAL;

/// Time between logind's "resumed" and the [`Cause::Resume`] read: the firmware and the NVIDIA
/// driver settle first (the vendor tool waits about 5 s before notifying the firmware).
pub const RESUME_SETTLE: Duration = Duration::from_secs(3);

/// Who holds the delay lock for sleep and why, as `systemd-inhibit --list` shows it.
const SLEEP_LOCK_WHO: &str = "Legion Control";
const SLEEP_LOCK_WHY: &str = "Reads the charging mode before the system sleeps";

/// How often the list of clients is checked against the bus while polling.
const PRUNE_INTERVAL: Duration = Duration::from_secs(30);

/// Minimum spacing between two wake-ups from the watcher, in case an attribute keeps signalling.
const WATCH_BACKOFF: Duration = Duration::from_millis(200);

/// Longest time between two looks at the power source when the kernel's events cannot be received
/// (or say nothing about a fake tree).
const BLIND_INTERVAL: Duration = Duration::from_secs(5);

/// Runs forever on the caller's runtime; returns only if it cannot start.
pub async fn run(conn: &Connection, ctx: &Arc<Ctx>) -> anyhow::Result<Infallible> {
    let runtime = SharedRuntime::current().context("no zruntime runtime on this thread")?;
    let bus = DBusProxy::new(conn)
        .await
        .context("cannot reach the bus driver")?;
    spawn_profile_watcher(
        ctx.sysfs.platform_profile_path(),
        ctx.wake().clone(),
        ctx.profile_signal().clone(),
    );
    spawn_sleep_watcher(&runtime, conn, ctx);
    spawn_power_follower(&runtime, ctx);

    let mut listener = ctx.wake().listen();
    let mut pruned_at = Instant::now();
    loop {
        // The listener exists before this check, so a client that arrives in between still
        // wakes the idle wait.
        match ctx.poll_interval() {
            // Ends early when woken; a time-out is the normal poll tick.
            Some(interval) => {
                let _ = runtime.timeout(interval, listener).await;
            }
            None => listener.await,
        }
        // Listen for the next round before reading: a change signalled while the read runs
        // (it can take a second behind a firmware mode switch) must not be lost.
        listener = ctx.wake().listen();
        let cause = if ctx.take_resumed() {
            Cause::Resume
        } else {
            Cause::Poll
        };
        ctx.refresh(cause).await;

        if ctx.has_clients() && pruned_at.elapsed() >= PRUNE_INTERVAL {
            prune_clients(&bus, ctx).await;
            pruned_at = Instant::now();
        }
    }
}

/// Forgets clients that have left the bus. One ListNames call, answered by the bus itself.
async fn prune_clients(bus: &DBusProxy<'_>, ctx: &Ctx) {
    let names = match bus.list_names().await {
        Ok(names) => names,
        Err(err) => return warn!("cannot list bus names to prune clients: {err}"),
    };
    // Clients are tracked by unique name, which is what the bus lists first for every
    // connection (`:1.42`); a set of `&str` is enough for the lookup.
    let connected: HashSet<&str> = names.iter().map(|name| name.as_str()).collect();
    if ctx.retain_clients(|name| connected.contains(name)) == 0 {
        debug!("no clients left; polling paused");
    }
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Login1Manager {
    /// `start` true before suspend, false after resume.
    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;

    /// A lock (`what` "sleep", `mode` "delay"): held until the returned descriptor is closed.
    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zbus::Result<zbus::OwnedFd>;
}

/// logind's delay lock for sleep, held while the charging mode is read before a sleep
/// ([`Ctx::looks_before_sleep`]): logind waits for its release (up to its `InhibitDelayMaxSec=`,
/// 5 s by default) before the system sleeps. Released right after that read, taken again after the
/// resume and when the first choice is stored.
struct SleepLock {
    proxy: Login1ManagerProxy<'static>,
    held: Mutex<Option<zbus::OwnedFd>>,
    /// Between logind's "going to sleep" and "resumed": no new lock, which would hold the sleep up.
    sleeping: AtomicBool,
    /// A failure is logged once.
    failed: AtomicBool,
}

impl SleepLock {
    fn held(&self) -> std::sync::MutexGuard<'_, Option<zbus::OwnedFd>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the lock if the mode is to be read before a sleep and it is not held.
    async fn take(&self, ctx: &Ctx) {
        if self.sleeping.load(Ordering::Relaxed)
            || !ctx.looks_before_sleep()
            || self.held().is_some()
        {
            return;
        }
        match (self.proxy)
            .inhibit("sleep", SLEEP_LOCK_WHO, SLEEP_LOCK_WHY, "delay")
            .await
        {
            // The sleep began meanwhile: not held into it (dropped, so released at once).
            Ok(_) if self.sleeping.load(Ordering::Relaxed) => {}
            Ok(fd) => {
                debug!("logind's delay lock for sleep taken");
                // Two takes at once: the older descriptor is closed, one lock stays.
                *self.held() = Some(fd);
            }
            Err(err) => {
                if !self.failed.swap(true, Ordering::Relaxed) {
                    warn!(
                        "cannot take logind's delay lock for sleep ({err}); the charging mode is \
                         read before a sleep only if there is time"
                    );
                }
            }
        }
    }

    fn release(&self) {
        if self.held().take().is_some() {
            debug!("logind's delay lock for sleep released");
        }
    }
}

/// Reports every resume to `ctx` ([`Ctx::note_resume`]) after [`RESUME_SETTLE`], and reads the
/// charging mode before every sleep ([`Ctx::before_sleep`]) under [`SleepLock`]. Without logind
/// the daemon still works; re-apply then waits for the next AC or mode change, and the charging
/// mode is last read when the service stops.
fn spawn_sleep_watcher(runtime: &SharedRuntime, conn: &Connection, ctx: &Arc<Ctx>) {
    let (conn, weak, timer) = (conn.clone(), Arc::downgrade(ctx), runtime.clone());
    let spawner = runtime.clone();
    runtime
        .spawn("logind sleep watcher", async move {
            let watch = async {
                let proxy = Login1ManagerProxy::new(&conn).await?;
                let stream = proxy.receive_prepare_for_sleep().await?;
                zbus::Result::Ok((proxy, stream))
            };
            let (proxy, mut stream) = match watch.await {
                Ok(watch) => watch,
                Err(err) => {
                    return warn!(
                        "cannot watch logind for sleep and resume ({err}); no re-apply after \
                         suspend, and the charging mode is not read before a sleep"
                    );
                }
            };
            let lock = Arc::new(SleepLock {
                proxy,
                held: Mutex::new(None),
                sleeping: AtomicBool::new(false),
                failed: AtomicBool::new(false),
            });
            spawn_sleep_lock_keeper(&spawner, &weak, &lock);
            loop {
                let next = std::future::poll_fn(|cx| {
                    futures_core::Stream::poll_next(Pin::new(&mut stream), cx)
                });
                let Some(signal) = next.await else {
                    return debug!("logind signal stream ended");
                };
                let Ok(args) = signal.args() else { continue };
                if args.start {
                    lock.sleeping.store(true, Ordering::Relaxed);
                    let Some(ctx) = weak.upgrade() else { return };
                    ctx.before_sleep().await;
                    drop(ctx);
                    lock.release();
                } else {
                    lock.sleeping.store(false, Ordering::Relaxed);
                    if let Some(ctx) = weak.upgrade() {
                        lock.take(&ctx).await;
                    }
                    timer.sleep(RESUME_SETTLE).await;
                    let Some(ctx) = weak.upgrade() else { return };
                    info!("resumed from suspend");
                    ctx.note_resume();
                }
            }
        })
        .detach();
}

/// Takes the [`SleepLock`] at start and whenever the first choice of a charging mode is stored.
fn spawn_sleep_lock_keeper(runtime: &SharedRuntime, ctx: &Weak<Ctx>, lock: &Arc<SleepLock>) {
    let (weak, lock) = (ctx.clone(), lock.clone());
    runtime
        .spawn("sleep lock keeper", async move {
            loop {
                let Some(ctx) = weak.upgrade() else { return };
                // Before the check: a choice stored meanwhile ends the wait below at once.
                let chosen = ctx.charging_chosen().listen();
                lock.take(&ctx).await;
                drop(ctx);
                chosen.await;
            }
        })
        .detach();
}

/// Lets [`Ctx::follow_power_source`] look at start, at every power supply event, after a resume
/// and when the setting is turned on. While it is off, nothing is read.
fn spawn_power_follower(runtime: &SharedRuntime, ctx: &Arc<Ctx>) {
    let wake = ctx.power_modes().wake().clone();
    let (weak, timer) = (Arc::downgrade(ctx), runtime.clone());
    runtime
        .spawn("power source follower", async move {
            // Opened once, when the setting is on for the first time.
            let mut events: Option<Option<Uevents>> = None;
            loop {
                // Before looking: what changes meanwhile ends the wait below at once.
                let listener = wake.listen();
                let Some(ctx) = weak.upgrade() else { return };
                let mut wait = None;
                if ctx.power_modes().is_on() {
                    let events = events.get_or_insert_with(|| {
                        let wake = wake.clone();
                        Uevents::listen(&[POWER_SUPPLY], move || {
                            wake.notify(usize::MAX);
                        })
                        .inspect_err(|err| {
                            warn!("no kernel events ({err}); looking at the charger regularly");
                        })
                        .ok()
                    });
                    wait = ctx.follow_power_source().await;
                    let told = events.as_ref().is_some_and(Uevents::is_alive);
                    if !told || !ctx.sysfs.is_live() {
                        wait = Some(wait.map_or(BLIND_INTERVAL, |left| left.min(BLIND_INTERVAL)));
                    }
                }
                drop(ctx);
                match wait {
                    // Ends early when woken.
                    Some(left) => {
                        let _ = timer.timeout(left, listener).await;
                    }
                    None => listener.await,
                }
            }
        })
        .detach();
}

/// `signal` is set before each wake-up, so the next read asks for the thermal mode.
fn spawn_profile_watcher(path: PathBuf, wake: Arc<Event>, signal: Arc<AtomicBool>) {
    let spawned = thread::Builder::new().name("profile-watch".into()).spawn(move || {
        if let Err(err) = watch(&path, &wake, &signal) {
            debug!(path = %path.display(), "platform_profile watcher stopped ({err}); polling only");
        }
    });
    if let Err(err) = spawned {
        warn!("cannot start the platform_profile watcher ({err}); polling only");
    }
}

/// Blocks in `poll(POLLPRI)`. kernfs raises POLLPRI | POLLERR after `sysfs_notify`; a plain file
/// (fake tree) never does, so there the thread simply sleeps and polling does the work.
fn watch(path: &Path, wake: &Event, signal: &AtomicBool) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut contents = Vec::new();
    loop {
        // kernfs re-arms the notification only once the attribute has been read again.
        file.seek(SeekFrom::Start(0))?;
        contents.clear();
        file.read_to_end(&mut contents)?;

        let mut fds = [PollFd::new(&file, PollFlags::PRI | PollFlags::ERR)];
        match poll(&mut fds, None) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(err) => return Err(err.into()),
        }
        signal.store(true, Ordering::Relaxed);
        wake.notify(usize::MAX);
        thread::sleep(WATCH_BACKOFF);
    }
}
