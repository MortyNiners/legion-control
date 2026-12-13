//! The macro engine thread (docs/DESIGN.md §6). It only touches the
//! keyboards while it is needed (recording, or macros active with at least one macro):
//!
//! 1. Creates two virtual keyboards through `/dev/uinput`: one that forwards everything the
//!    grabbed keyboards type, one that plays macros (never read, so played keys can't trigger).
//! 2. Grabs (`EVIOCGRAB`) every keyboard that has numpad digits and no pointer axes, each only
//!    once none of its keys is held, so the compositor never misses a release.
//! 3. Routes each key event (`router`): forward, swallow + record, or swallow + play a slot.
//!    The lock LEDs the compositor sets on the forwarding keyboard are mirrored to the grabbed
//!    ones; NumLock decides whether numpad digits are macro keys.
//! 4. When no longer needed, waits (up to 5 s) until no key is held, releases what is still
//!    held on the forwarding keyboard, ungrabs and destroys the virtual devices.
//!
//! Any error on the forwarding path releases everything at once (the keyboard must never stay
//! dead). The kernel also drops the grabs when the process ends, however it ends.

use std::{
    collections::HashMap,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use futures_channel::mpsc::UnboundedSender;

use super::{
    evdev::{self, EV_KEY, EV_LED, EV_MSC, EV_SYN, Keyboard, LED_NUML, Uinput},
    model::Macro,
    player,
    recorder::{Progress, Recorder},
    router::{Context, Route, Router},
};

const FORWARD_NAME: &str = "Legion Control forwarding keyboard";
const PLAY_NAME: &str = "Legion Control macro keyboard";
/// The compositor needs a moment to open a new device before keys arrive through it.
const SETTLE: Duration = Duration::from_millis(300);
const RESCAN: Duration = Duration::from_secs(2);
const RELEASE_WAIT: Duration = Duration::from_secs(5);
const RETRY_AFTER_ERROR: Duration = Duration::from_secs(10);
const SHORT_POLL_MS: i32 = 50;
const IDLE_POLL_MS: i32 = 1000;

pub enum Cmd {
    /// `active`: macros may play now. `macros`: index = digit.
    Config {
        active: bool,
        macros: Box<[Option<Macro>; 10]>,
    },
    StartRecording,
    StopRecording,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Keyboards grabbed (n).
    Running(usize),
    /// Not needed right now; keyboards untouched.
    Idle,
    /// The udev rule is missing or the session is not the active local one.
    NoAccess(String),
    /// No keyboard with a numpad could be opened.
    NoKeyboard,
    /// Something failed; the engine released everything and retries later.
    Failed(String),
}

pub enum Event {
    Status(Status),
    /// Actions recorded so far.
    Recording(Vec<super::model::Action>),
    /// Recording ended (stop, full, timeout or failure).
    Recorded(Vec<super::model::Action>),
}

/// The GTK side's end: commands go through a channel, an eventfd wakes the engine's `poll`.
pub struct Handle {
    tx: mpsc::Sender<Cmd>,
    wake: Arc<OwnedFd>,
}

impl Handle {
    pub fn send(&self, cmd: Cmd) {
        if self.tx.send(cmd).is_ok() {
            wake(self.wake.as_raw_fd());
        }
    }
}

fn wake(fd: RawFd) {
    let one: u64 = 1;
    // SAFETY: writing 8 bytes to an eventfd.
    unsafe { libc::write(fd, (&raw const one).cast(), 8) };
}

fn drain_eventfd(fd: RawFd) {
    let mut v: u64 = 0;
    // SAFETY: reading 8 bytes from a non-blocking eventfd.
    unsafe { libc::read(fd, (&raw mut v).cast(), 8) };
}

pub fn spawn(events: UnboundedSender<Event>) -> io::Result<Handle> {
    // SAFETY: plain syscall; the result is checked before use.
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor owned by nobody else.
    let wake_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
    let (tx, rx) = mpsc::channel();
    let engine = Engine::new(rx, wake_fd.clone(), events);
    std::thread::Builder::new()
        .name("legion-macros".into())
        .spawn(move || engine.run())?;
    Ok(Handle { tx, wake: wake_fd })
}

struct Playback {
    cancel: mpsc::Sender<()>,
    done: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

struct Engine {
    rx: mpsc::Receiver<Cmd>,
    wake: Arc<OwnedFd>,
    events: UnboundedSender<Event>,
    t0: Instant,
    active: bool,
    macros: [Option<Macro>; 10],
    recorder: Option<Recorder>,
    keyboards: Vec<Keyboard>,
    /// Event nodes that are not usable keyboards (or grabbed by another program), by device
    /// number, so a rescan does not open them again.
    skipped: HashMap<PathBuf, u64>,
    forward: Option<Uinput>,
    play: Option<Arc<Uinput>>,
    ready_at: Instant,
    playback: Option<Playback>,
    router: Router,
    numlock: bool,
    last_scan: Option<Instant>,
    release_deadline: Option<Instant>,
    retry_at: Option<Instant>,
    status: Option<Status>,
    /// Event nodes the last scan could not open for lack of permission.
    denied: usize,
    /// The idle permission check ran since the last change.
    idle_checked: bool,
}

impl Engine {
    fn new(rx: mpsc::Receiver<Cmd>, wake: Arc<OwnedFd>, events: UnboundedSender<Event>) -> Self {
        Self {
            rx,
            wake,
            events,
            t0: Instant::now(),
            active: false,
            macros: Default::default(),
            recorder: None,
            keyboards: Vec::new(),
            skipped: HashMap::new(),
            forward: None,
            play: None,
            ready_at: Instant::now(),
            playback: None,
            router: Router::default(),
            numlock: false,
            last_scan: None,
            release_deadline: None,
            retry_at: None,
            status: None,
            denied: 0,
            idle_checked: false,
        }
    }

    fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    fn emit(&self, e: Event) {
        let _ = self.events.unbounded_send(e);
    }

    fn set_status(&mut self, s: Status) {
        if self.status.as_ref() != Some(&s) {
            match &s {
                Status::Failed(e) | Status::NoAccess(e) => tracing::warn!("macros: {e}"),
                other => tracing::info!("macros: {other:?}"),
            }
            self.status = Some(s.clone());
            self.emit(Event::Status(s));
        }
    }

    fn wanted(&self) -> bool {
        self.recorder.is_some() || (self.active && self.macros.iter().any(Option::is_some))
    }

    fn run(mut self) {
        loop {
            if !self.drain_commands() {
                break;
            }
            self.reap_playback();
            let now = Instant::now();
            let backing_off = self.retry_at.is_some_and(|t| now < t);
            if self.wanted() && !backing_off {
                self.retry_at = None;
                self.release_deadline = None;
                self.bring_up(now);
            } else {
                self.wind_down(false);
                let released = self.keyboards.is_empty() && self.forward.is_none();
                if released && !backing_off && !self.idle_checked {
                    self.idle_checked = true;
                    self.set_status(idle_status());
                }
            }
            if let Some(rec) = &self.recorder
                && (rec.timed_out(self.now_ms()) || !self.can_record())
            {
                self.stop_recording();
                continue;
            }
            self.wait_and_dispatch();
        }
        self.wind_down(true);
    }

    /// Recording can't work without keyboards: end it instead of waiting forever.
    fn can_record(&self) -> bool {
        !matches!(
            self.status,
            Some(Status::NoAccess(_) | Status::NoKeyboard | Status::Failed(_))
        )
    }

    /// False when the GTK side is gone.
    fn drain_commands(&mut self) -> bool {
        loop {
            let cmd = self.rx.try_recv();
            if cmd.is_ok() {
                self.idle_checked = false;
            }
            match cmd {
                Ok(Cmd::Config { active, macros }) => {
                    self.active = active;
                    self.macros = *macros;
                    // A new configuration is a new attempt.
                    self.retry_at = None;
                }
                Ok(Cmd::StartRecording) => {
                    self.recorder = Some(Recorder::new(self.now_ms()));
                    self.retry_at = None;
                    // Judge access afresh: an old "no keyboard" must not end the recording.
                    self.status = None;
                    self.emit(Event::Recording(Vec::new()));
                }
                Ok(Cmd::StopRecording) => self.stop_recording(),
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => return false,
            }
        }
    }

    fn stop_recording(&mut self) {
        if let Some(rec) = self.recorder.take() {
            self.emit(Event::Recorded(rec.finish()));
        }
    }

    fn bring_up(&mut self, now: Instant) {
        if self.forward.is_none() {
            let created = Uinput::create(FORWARD_NAME, true)
                .and_then(|f| Ok((f, Uinput::create(PLAY_NAME, false)?)));
            match created {
                Ok((forward, play)) => {
                    self.forward = Some(forward);
                    self.play = Some(Arc::new(play));
                    self.ready_at = now + SETTLE;
                    self.router.reset();
                    self.last_scan = None;
                }
                Err(e) => {
                    let status = if e.kind() == io::ErrorKind::PermissionDenied
                        || e.kind() == io::ErrorKind::NotFound
                    {
                        Status::NoAccess(format!("/dev/uinput: {e}"))
                    } else {
                        Status::Failed(format!("virtual keyboard: {e}"))
                    };
                    self.fail(status);
                    return;
                }
            }
        }
        if self
            .last_scan
            .is_none_or(|t| now.duration_since(t) >= RESCAN)
        {
            self.last_scan = Some(now);
            self.scan();
        }
        if now >= self.ready_at {
            for kb in self.keyboards.iter_mut().filter(|k| !k.is_grabbed()) {
                if kb.any_key_down().unwrap_or(true) {
                    continue;
                }
                match kb.grab() {
                    Ok(()) => {
                        // Events queued before the grab already reached the compositor.
                        let _ = kb.read();
                        if let Ok(on) = kb.numlock() {
                            self.numlock = on;
                        }
                        tracing::info!("macros: grabbed {} ({})", kb.name, kb.path.display());
                    }
                    Err(e) => {
                        tracing::info!("macros: {} not grabbed: {e}", kb.path.display());
                        self.skipped.insert(kb.path.clone(), rdev(&kb.path));
                    }
                }
            }
            let skipped = &self.skipped;
            self.keyboards
                .retain(|k| k.is_grabbed() || !skipped.contains_key(&k.path));
        }
        let grabbed = self.keyboards.iter().filter(|k| k.is_grabbed()).count();
        if grabbed > 0 {
            self.set_status(Status::Running(grabbed));
        } else if self.keyboards.is_empty() && now >= self.ready_at {
            let status = self.status_without_keyboards();
            self.set_status(status);
        }
    }

    /// Opens keyboards that appeared since the last scan.
    fn scan(&mut self) {
        let mut denied = 0;
        for node in evdev::event_nodes() {
            if self.keyboards.iter().any(|k| k.path == node) {
                continue;
            }
            let dev = rdev(&node);
            if self.skipped.get(&node) == Some(&dev) {
                continue;
            }
            match Keyboard::open(&node) {
                Ok(Some(kb)) => self.keyboards.push(kb),
                Ok(None) => {
                    self.skipped.insert(node, dev);
                }
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => denied += 1,
                Err(_) => {
                    self.skipped.insert(node, dev);
                }
            }
        }
        self.denied = denied;
    }

    fn status_without_keyboards(&self) -> Status {
        if self.denied > 0 {
            Status::NoAccess("/dev/input/event*: permission denied".into())
        } else {
            Status::NoKeyboard
        }
    }

    /// Releases everything at once and backs off before trying again.
    fn fail(&mut self, status: Status) {
        self.wind_down(true);
        self.retry_at = Some(Instant::now() + RETRY_AFTER_ERROR);
        self.idle_checked = false;
        self.set_status(status);
        self.stop_recording();
    }

    /// Ungrabs and destroys the virtual keyboards once no key is held (or at once if `force`,
    /// or after [`RELEASE_WAIT`]).
    fn wind_down(&mut self, force: bool) {
        if self.keyboards.is_empty() && self.forward.is_none() {
            return;
        }
        let now = Instant::now();
        if !force {
            let held = self
                .keyboards
                .iter()
                .any(|k| k.is_grabbed() && k.any_key_down().unwrap_or(false));
            let deadline = *self.release_deadline.get_or_insert(now + RELEASE_WAIT);
            if held && now < deadline {
                return;
            }
        }
        self.cancel_playback();
        if let Some(f) = &self.forward {
            for key in self.router.held() {
                let _ = f.key(key, false);
            }
        }
        self.router.reset();
        self.keyboards.clear();
        self.forward = None;
        self.play = None;
        self.release_deadline = None;
        self.last_scan = None;
        self.skipped.clear();
        self.idle_checked = false;
        tracing::info!("macros: keyboards released");
    }

    fn cancel_playback(&mut self) {
        if let Some(p) = self.playback.take() {
            let _ = p.cancel.send(());
            let _ = p.thread.join();
        }
    }

    fn reap_playback(&mut self) {
        if self
            .playback
            .as_ref()
            .is_some_and(|p| p.done.load(Ordering::Acquire))
            && let Some(p) = self.playback.take()
        {
            let _ = p.thread.join();
        }
    }

    fn context(&self) -> Context {
        Context {
            active: self.active,
            numlock: self.numlock,
            recording: self.recorder.is_some(),
            playing: self.playback.is_some(),
            slots: std::array::from_fn(|d| self.macros[d].is_some()),
        }
    }

    fn wait_and_dispatch(&mut self) {
        let mut fds = vec![libc::pollfd {
            fd: self.wake.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        if let Some(f) = &self.forward {
            fds.push(libc::pollfd {
                fd: f.fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let grabbed: Vec<usize> = (0..self.keyboards.len())
            .filter(|&i| self.keyboards[i].is_grabbed())
            .collect();
        let first_kb = fds.len();
        for &i in &grabbed {
            fds.push(libc::pollfd {
                fd: self.keyboards[i].fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let waiting = self.release_deadline.is_some()
            || self.playback.is_some()
            || (self.forward.is_some() && grabbed.len() < self.keyboards.len());
        let mut timeout = if waiting { SHORT_POLL_MS } else { IDLE_POLL_MS };
        if let Some(rec) = &self.recorder {
            timeout = timeout.min(rec.ms_until_timeout(self.now_ms()).max(1) as i32);
        }
        // SAFETY: `fds` is a valid array of `fds.len()` pollfd structs.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if n <= 0 {
            return;
        }
        if fds[0].revents != 0 {
            drain_eventfd(self.wake.as_raw_fd());
        }
        if self.forward.is_some() && fds[1].revents != 0 {
            self.on_forward_feedback();
        }
        let mut lost = Vec::new();
        for (k, &i) in grabbed.iter().enumerate() {
            let revents = fds[first_kb + k].revents;
            if revents == 0 {
                continue;
            }
            match self.keyboards[i].read() {
                Ok(events) => {
                    for ev in events {
                        if let Err(e) = self.dispatch(ev) {
                            self.fail(Status::Failed(format!("forwarding keys: {e}")));
                            return;
                        }
                    }
                }
                Err(e) => {
                    tracing::info!("macros: {} gone: {e}", self.keyboards[i].path.display());
                    lost.push(i);
                }
            }
        }
        if !lost.is_empty() {
            // Keys held on the lost keyboard must not stay down on the forwarding one.
            if let Some(f) = &self.forward {
                for key in self.router.held() {
                    let _ = f.key(key, false);
                }
            }
            self.router.reset();
            for i in lost.into_iter().rev() {
                self.keyboards.remove(i);
            }
        }
    }

    fn dispatch(&mut self, ev: evdev::Event) -> io::Result<()> {
        let Some(forward) = &self.forward else {
            return Ok(());
        };
        match ev.kind {
            EV_KEY => {
                let ctx = self.context();
                match self.router.route(&ctx, ev.code, ev.value) {
                    Route::Forward => forward.emit(EV_KEY, ev.code, ev.value)?,
                    Route::Swallow => {}
                    Route::Record => {
                        let now = self.now_ms();
                        if let Some(rec) = &mut self.recorder {
                            let before = rec.len();
                            match rec.on_key(ev.code, ev.value, now) {
                                Progress::Full => self.stop_recording(),
                                Progress::Recording(n) if n != before => {
                                    let so_far = rec.actions().to_vec();
                                    self.emit(Event::Recording(so_far));
                                }
                                Progress::Recording(_) => {}
                            }
                        }
                    }
                    Route::Trigger(d) => self.play_slot(d),
                }
            }
            EV_SYN | EV_MSC => forward.emit(ev.kind, ev.code, ev.value)?,
            _ => {}
        }
        Ok(())
    }

    fn play_slot(&mut self, digit: u8) {
        let (Some(m), Some(play)) = (&self.macros[usize::from(digit)], &self.play) else {
            return;
        };
        let steps = player::plan(m);
        let play = play.clone();
        let (cancel, cancelled) = mpsc::channel();
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        let wake_fd = self.wake.clone();
        let spawned = std::thread::Builder::new()
            .name("legion-macro-play".into())
            .spawn(move || {
                if let Err(e) = player::run(&steps, play.as_ref(), &cancelled) {
                    tracing::warn!("macros: playback failed: {e}");
                }
                flag.store(true, Ordering::Release);
                wake(wake_fd.as_raw_fd());
            });
        match spawned {
            Ok(thread) => {
                self.playback = Some(Playback {
                    cancel,
                    done,
                    thread,
                })
            }
            Err(e) => tracing::warn!("macros: playback thread: {e}"),
        }
    }

    /// LED state the compositor sets on the forwarding keyboard: track NumLock and show the
    /// locks on the grabbed keyboards.
    fn on_forward_feedback(&mut self) {
        let Some(f) = &self.forward else { return };
        let Ok(events) = f.read() else { return };
        for ev in events.into_iter().filter(|e| e.kind == EV_LED) {
            if ev.code == LED_NUML {
                self.numlock = ev.value != 0;
            }
            for kb in self.keyboards.iter().filter(|k| k.is_grabbed()) {
                kb.set_led(ev.code, ev.value != 0);
            }
        }
    }
}

fn rdev(path: &std::path::Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).map(|m| m.rdev()).unwrap_or(0)
}

/// Cheap permission check while the engine is idle, so the page can say what is missing before
/// the user turns macros on.
fn idle_status() -> Status {
    let uinput = std::path::Path::new("/dev/uinput");
    if !evdev::accessible(uinput, true) {
        return Status::NoAccess("/dev/uinput: permission denied".into());
    }
    let nodes = evdev::event_nodes();
    if !nodes.is_empty() && !nodes.iter().any(|n| evdev::accessible(n, false)) {
        return Status::NoAccess("/dev/input/event*: permission denied".into());
    }
    Status::Idle
}
