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
//! a signal, a change of the charger or [`MODE_INTERVAL`] (`service::mode_due`). The watcher's own
//! read, which the kernel needs before it signals again, is one too: it is not made while only the
//! LenovoLegionLinux module's handler would answer it (`Sysfs::lll_mode_refusal`).
//!
//! The feature modules may ask for reads without clients
//! (`Ctx::poll_interval`: watchdog, re-apply on AC change, dGPU wake), and a logind watcher
//! reports resume from suspend. Every read hands the change to the modules (`crate::hooks`).
//!
//! The thermal mode per power source ([`crate::power_modes`]) has its own loop here, apart from
//! those reads: while it is on, the kernel's power supply events wake it, with or without clients,
//! and it reads nothing but the power source.
//!
//! The desktop's power profile ([`crate::profile_sync`]): its own loop too, woken by every change
//! of the thermal mode that a read here finds.
//!
//! The charging mode ([`crate::charging`]): before the system sleeps, the mode is read once more,
//! since the laptop may not come back (an empty battery, a hibernation image that is not resumed).
//! While a choice is stored, logind's delay lock for sleep gives that read its time. An event of the
//! laptop's charger input wakes the loop of the reads, with or without clients, where rapid charge
//! depends on it.

use std::collections::HashSet;
use std::convert::Infallible;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use legion_control_core::read::Sysfs;
use legion_control_core::uevents::{POWER_SUPPLY, Uevents};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;
use tracing::{debug, info, warn};
use zbus::Connection;
use zbus::fdo::DBusProxy;
use zruntime::{Event, EventListener, SharedRuntime};

use crate::hooks::Cause;
use crate::profile_sync::{RETRY, SETTLE};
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
        ctx.sysfs.clone(),
        ctx.wake().clone(),
        ctx.profile_signal().clone(),
    );
    spawn_sleep_watcher(&runtime, conn, ctx);
    spawn_power_follower(&runtime, ctx);
    spawn_profile_follower(&runtime, ctx);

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
/// and when the setting is turned on. While it is off, nothing is read. The same events tell
/// [`Ctx::charger_moved`], while the charging mode depends on the charger.
fn spawn_power_follower(runtime: &SharedRuntime, ctx: &Arc<Ctx>) {
    let wake = ctx.power_modes().wake().clone();
    let (weak, timer) = (Arc::downgrade(ctx), runtime.clone());
    runtime
        .spawn("power source follower", async move {
            // Opened once, when the setting is on, or the charger is watched, for the first time.
            let mut events: Option<Option<Uevents>> = None;
            loop {
                // Before looking: what changes meanwhile ends the wait below at once.
                let listener = wake.listen();
                let Some(ctx) = weak.upgrade() else { return };
                let mut wait = None;
                let (follows, watches) = (ctx.power_modes().is_on(), ctx.watches_charger());
                if follows || watches {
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
                    let told = events.as_ref().is_some_and(Uevents::is_alive);
                    if watches && events.as_ref().is_some_and(Uevents::take_charger) {
                        ctx.charger_moved();
                    } else if watches && !told {
                        // The read finds another charger by itself.
                        ctx.wake().notify(usize::MAX);
                    }
                    if follows {
                        wait = ctx.follow_power_source().await;
                    }
                    if !told || (follows && !ctx.sysfs.is_live()) {
                        let blind = |left: Duration| left.min(BLIND_INTERVAL);
                        wait = Some(wait.map_or(BLIND_INTERVAL, blind));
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

/// Lets [`Ctx::keep_desktop_profile`] look once after the start and after every change of the thermal
/// mode, when the mode has stayed for [`SETTLE`]. A look that failed (the service was restarting) is
/// made once more after [`RETRY`].
fn spawn_profile_follower(runtime: &SharedRuntime, ctx: &Arc<Ctx>) {
    let changed = ctx.mode_changed().clone();
    let (weak, timer) = (Arc::downgrade(ctx), runtime.clone());
    runtime
        .spawn("desktop profile follower", async move {
            // The look now is the second one after a failure.
            let mut retried = false;
            loop {
                // A listener from before the look: a change made during it is not missed.
                let next = settled(&timer, &changed, SETTLE).await;
                let Some(ctx) = weak.upgrade() else { return };
                let done = ctx.keep_desktop_profile().await;
                drop(ctx);
                if done || std::mem::take(&mut retried) {
                    retried = false;
                    next.await;
                } else {
                    // Ends early at a change.
                    retried = timer.timeout(RETRY, next).await.is_err();
                }
            }
        })
        .detach();
}

/// Waits until `changed` has been quiet for `quiet`; returns the listener for the next change.
async fn settled(timer: &SharedRuntime, changed: &Event, quiet: Duration) -> EventListener {
    loop {
        let mut next = changed.listen();
        if timer.timeout(quiet, &mut next).await.is_err() {
            return next;
        }
    }
}

/// `signal` is set before each wake-up, so the next read asks for the thermal mode.
fn spawn_profile_watcher(sysfs: Sysfs, wake: Arc<Event>, signal: Arc<AtomicBool>) {
    let spawned = thread::Builder::new().name("profile-watch".into()).spawn(move || {
        let path = sysfs.platform_profile_path();
        let refused = || sysfs.lll_mode_refusal().is_some();
        if let Err(err) = watch(&path, refused, &wake, &signal, MODE_INTERVAL) {
            debug!(path = %path.display(), "platform_profile watcher stopped ({err}); polling only");
        }
    });
    if let Err(err) = spawned {
        warn!("cannot start the platform_profile watcher ({err}); polling only");
    }
}

/// Blocks in `poll(POLLPRI)`. kernfs raises POLLPRI | POLLERR after `sysfs_notify`; a plain file
/// (fake tree) never does, so there the thread simply sleeps and polling does the work.
///
/// Each read of the legacy `platform_profile` asks every handler for the mode, a firmware call.
/// While `refused` says that only the LenovoLegionLinux module's handler would answer,
/// the file is not read: the watcher looks again every `recheck`
/// instead (links and lists only), and wakes the loop once it may read again, so that a change
/// made in between is read.
///
/// When a handler comes or goes (a driver loaded or unloaded, GameZone taken or let go), the kernel
/// makes the legacy file anew (`sysfs_update_group`), and removes it while no handler is left: the
/// old descriptor then only answers `ENODEV`. The watcher wakes the loop and opens the file again,
/// waiting `recheck` at a time while it is missing, instead of stopping for good.
fn watch(
    path: &Path,
    mut refused: impl FnMut() -> bool,
    wake: &Event,
    signal: &AtomicBool,
    recheck: Duration,
) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut contents = Vec::new();
    let mut was_refused = false;
    loop {
        if refused() {
            was_refused = true;
            thread::sleep(recheck);
            continue;
        }
        if std::mem::take(&mut was_refused) {
            // A refusal starts and ends only with a change of the handlers: the file is new.
            file = open_again(path, recheck)?;
            signal.store(true, Ordering::Relaxed);
            wake.notify(usize::MAX);
        }
        // kernfs re-arms the notification only once the attribute has been read again.
        let read = file.seek(SeekFrom::Start(0)).and_then(|_| {
            contents.clear();
            file.read_to_end(&mut contents)
        });
        match read {
            Ok(_) => {}
            Err(err) if replaced(&err) => {
                signal.store(true, Ordering::Relaxed);
                wake.notify(usize::MAX);
                file = open_again(path, recheck)?;
                continue;
            }
            Err(err) => return Err(err),
        }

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

/// The kernel replaced the file (`ENODEV` from the old descriptor) or removed it.
fn replaced(err: &io::Error) -> bool {
    err.raw_os_error() == Some(Errno::NODEV.raw_os_error()) || err.kind() == io::ErrorKind::NotFound
}

/// Opens the legacy file again; while it is missing (no handler is left), looks every `recheck`.
fn open_again(path: &Path, recheck: Duration) -> io::Result<File> {
    loop {
        match File::open(path) {
            Ok(file) => return Ok(file),
            Err(err) if err.kind() == io::ErrorKind::NotFound => thread::sleep(recheck),
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use legion_control_core::fake::FakeLaptop;

    use super::*;

    #[test]
    fn a_mode_is_settled_once_it_stays() {
        const STEP: Duration = Duration::from_millis(50);
        // Far more than a step, so that a busy machine does not end the wait between two changes.
        const QUIET: Duration = Duration::from_millis(1500);
        zruntime::block_on(async {
            let runtime = SharedRuntime::current().unwrap();
            let changed = Arc::new(Event::new());
            let (event, timer) = (changed.clone(), runtime.clone());
            let changes = runtime.spawn("changes", async move {
                for _ in 0..3 {
                    timer.sleep(STEP).await;
                    event.notify(usize::MAX);
                }
            });
            let start = Instant::now();
            let next = settled(&runtime, &changed, QUIET).await;
            assert!(start.elapsed() >= QUIET + STEP * 3, "{:?}", start.elapsed());
            changes.await.unwrap();
            // The listener it returned hears the next change, also one made before it is awaited.
            changed.notify(usize::MAX);
            assert!(runtime.timeout(QUIET, next).await.is_ok());
        });
    }

    /// While only the LenovoLegionLinux module's handler would answer, the watcher reads nothing
    /// (each read of the legacy file asks the handlers for the mode); once it may, it reads, and
    /// wakes the loop so that the mode is read again.
    #[test]
    fn the_watcher_reads_nothing_while_only_that_handler_would_answer() {
        // A folder in place of the file: a read of it fails at once (EISDIR).
        let dir = tempfile::TempDir::new().unwrap();
        let looks = AtomicUsize::new(0);
        let refused = || looks.fetch_add(1, Ordering::Relaxed) < 3;
        let (wake, signal) = (Event::new(), AtomicBool::new(false));
        let ended = watch(dir.path(), refused, &wake, &signal, Duration::ZERO);
        assert_eq!(
            looks.load(Ordering::Relaxed),
            4,
            "three looks without a read"
        );
        assert_eq!(
            ended.unwrap_err().raw_os_error(),
            Some(Errno::ISDIR.raw_os_error())
        );
        assert!(signal.load(Ordering::Relaxed));
        // Never refused: the first thing it does is the read.
        let signal = AtomicBool::new(false);
        let ended = watch(dir.path(), || false, &wake, &signal, Duration::ZERO);
        assert!(ended.is_err());
        assert!(!signal.load(Ordering::Relaxed));
    }

    /// A file the kernel replaced or removed is opened again, waiting while it is missing; any
    /// other error still ends the watcher.
    #[test]
    fn a_replaced_file_is_opened_again() {
        let replaced_by_kernel = io::Error::from_raw_os_error(Errno::NODEV.raw_os_error());
        assert!(replaced(&replaced_by_kernel));
        assert!(replaced(&io::Error::from(io::ErrorKind::NotFound)));
        assert!(!replaced(&io::Error::from_raw_os_error(
            Errno::ISDIR.raw_os_error()
        )));

        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("platform_profile");
        let later = {
            let path = path.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                std::fs::write(&path, "balanced\n").unwrap();
            })
        };
        let mut file = open_again(&path, Duration::from_millis(5)).unwrap();
        later.join().unwrap();
        let mut contents = String::new();
        file.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, "balanced\n");
        // Not a missing file: the error is returned.
        let denied = dir.path().join("none").join("platform_profile");
        std::fs::write(dir.path().join("none"), "").unwrap();
        assert!(open_again(&denied, Duration::ZERO).is_err());
    }

    /// What the watcher asks: refused where the LenovoLegionLinux module holds GameZone or is the
    /// only handler, as for `Sysfs::mode_reading`; not where GameZone's handler is there or that
    /// module is not bound.
    #[test]
    fn the_watcher_is_refused_where_the_mode_is_not_read() {
        use legion_control_core::read;
        let code = |laptop: &FakeLaptop| laptop.sysfs().lll_mode_refusal().map(|r| r.code);
        for model in [
            "82rg",
            "lll-0.0.20-7.0-unbound",
            "lll-0.0.20-6.18",
            "lll-0.1.11-7.3-83n2",
        ] {
            let laptop = FakeLaptop::new(model);
            assert_eq!(code(&laptop), None, "{model}");
            assert!(laptop.sysfs().mode_reading().mode.is_some(), "{model}");
        }
        let laptop = FakeLaptop::new("lll-0.1.11-7.0");
        assert_eq!(code(&laptop), Some(read::CODE_GAMEZONE_HELD));
        // Let go, but the kernel's driver did not take it: only the module's handler is left.
        laptop.remove("/sys/bus/wmi/devices/887B54E3-DDDC-4B2C-8B88-68A26A8835D0/driver");
        assert_eq!(code(&laptop), Some(read::CODE_LLL_HANDLER_ONLY));
        assert_eq!(laptop.sysfs().mode_reading().mode, None);
    }
}
