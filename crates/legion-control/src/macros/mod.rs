//! Numpad macro engine of the user session (docs/DESIGN.md §6): records key sequences and
//! plays them back through a uinput device when a numpad key is pressed with NumLock on. Runs in
//! the app/tray process of the logged-in user, never in the root daemon; `/dev/uinput` and
//! keyboard access come from `data/70-legion-control.rules` (uaccess), which is installed only on
//! request ([`Install::set_up_command`]): it lets every program of that user read the keyboards.
//!
//! [`Service`] lives on the GTK main thread: it owns the macros (saved to
//! `$XDG_CONFIG_HOME/legion-control/macros.json` on every change), decides whether macros are
//! active (mode on, or "only while a game runs" with a game reported by `crate::games`) and
//! drives the device thread in [`engine`]. The Macros page and the Game tools page use it; in
//! `--demo` it holds the demo's macros and never starts the engine.

mod engine;
mod evdev;
pub mod model;
mod player;
mod recorder;
mod router;

use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use gtk::glib;
use legion_control_core::read::Sysfs;

pub use self::engine::Status;
use self::model::{Action, MAX_REPEAT, Macro, MacroSet, Mode};
use crate::{data::Controller, i18n::verbatim};

/// The Debian package's command that links and removes the rule (`packaging/deb`).
const PACKAGE_COMMAND: &str = "/usr/sbin/legion-control-keyboard-access";

/// How Legion Control was installed, which decides the commands that set up keyboard access and
/// remove it: the Debian package's own command, or `scripts/install.sh` in the folder of the
/// source code. Neither is run by the app: it is the user's choice (docs/ARCHITECTURE.md, rule 14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Install {
    /// The Debian package: its command is installed.
    Package,
    /// From the source code (`scripts/install.sh`, or a build that runs from the folder).
    Source,
}

impl Install {
    /// The package's command is there exactly while the package is installed, and the package
    /// does not install next to `scripts/install.sh`.
    pub fn detect(sysfs: &Sysfs) -> Self {
        if sysfs.path(PACKAGE_COMMAND).exists() {
            Self::Package
        } else {
            Self::Source
        }
    }

    /// Installs the udev rule that gives the logged-in user `/dev/uinput` and the keyboards (not
    /// done by default).
    pub fn set_up_command(self) -> &'static str {
        match self {
            Self::Package => verbatim!("sudo legion-control-keyboard-access enable"),
            Self::Source => verbatim!("./scripts/install.sh --macros"),
        }
    }

    /// Removes it again; the access ends with the next restart.
    pub fn undo_command(self) -> &'static str {
        match self {
            Self::Package => verbatim!("sudo legion-control-keyboard-access disable"),
            Self::Source => verbatim!("./scripts/install.sh --no-macros"),
        }
    }
}

/// Where `scripts/install.sh` puts the rule, where the package's command links it (the last), and
/// where the administrator may.
const RULE_PATHS: [&str; 3] = [
    "/usr/lib/udev/rules.d/70-legion-control.rules",
    "/lib/udev/rules.d/70-legion-control.rules",
    "/etc/udev/rules.d/70-legion-control.rules",
];

/// The udev rule for keyboard access is installed (whether this session got the access is
/// [`Status`]).
pub fn rule_installed(sysfs: &Sysfs) -> bool {
    RULE_PATHS.iter().any(|path| sysfs.path(path).exists())
}

thread_local! {
    static SERVICE: OnceCell<Rc<Service>> = const { OnceCell::new() };
}

/// A recording in progress (the page shows its clock and the actions so far).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub digit: u8,
    started: Instant,
    /// Demo: a frozen clock.
    fixed: Option<Duration>,
    pub actions: Vec<Action>,
}

impl Recording {
    pub fn elapsed(&self) -> Duration {
        self.fixed.unwrap_or_else(|| self.started.elapsed())
    }

    #[cfg(test)]
    pub fn fixed_for_tests(digit: u8, elapsed: Duration, actions: Vec<Action>) -> Self {
        Self {
            digit,
            started: Instant::now(),
            fixed: Some(elapsed),
            actions,
        }
    }
}

type Listener = Rc<dyn Fn()>;

pub struct Service {
    set: RefCell<MacroSet>,
    /// Where the macros are saved; `None` in demo mode.
    path: Option<PathBuf>,
    engine: Option<engine::Handle>,
    status: RefCell<Status>,
    recording: RefCell<Option<Recording>>,
    /// The key whose last recording ended without a single key press, until the next one.
    nothing_recorded: Cell<Option<u8>>,
    game_running: Cell<bool>,
    /// The udev rule for keyboard access is installed; `None` in demo mode.
    rule_installed: Cell<Option<bool>>,
    listeners: RefCell<Vec<Listener>>,
}

impl Service {
    fn new(set: MacroSet, path: Option<PathBuf>, status: Status) -> Self {
        Self {
            set: RefCell::new(set),
            path,
            engine: None,
            status: RefCell::new(status),
            recording: RefCell::new(None),
            nothing_recorded: Cell::new(None),
            game_running: Cell::new(false),
            rule_installed: Cell::new(None),
            listeners: RefCell::default(),
        }
    }

    /// The live service with its device thread.
    fn live() -> Rc<Self> {
        let path = model::default_path();
        let set = model::load(&path);
        let (tx, mut rx) = futures_channel::mpsc::unbounded();
        let (engine, status) = match engine::spawn(tx) {
            Ok(h) => (Some(h), Status::Idle),
            Err(e) => (None, Status::Failed(format!(verbatim!("engine: {}"), e))),
        };
        let service = Rc::new(Self {
            engine,
            ..Self::new(set, Some(path), status)
        });
        service.look_for_rule();
        let weak = Rc::downgrade(&service);
        glib::spawn_future_local(async move {
            while let Some(event) = rx.next().await {
                let Some(s) = weak.upgrade() else { break };
                s.on_engine(event);
            }
            if let Some(s) = weak.upgrade() {
                s.status
                    .replace(Status::Failed(verbatim!("the input thread stopped").into()));
                s.recording.replace(None);
                s.notify();
            }
        });
        service.push_config();
        service
    }

    /// The demo's macros: "only while a game runs", NUM 1/2/7 assigned and
    /// NUM 5 being recorded with eight actions at 00:06.
    fn demo() -> Rc<Self> {
        let service = Rc::new(Self::new(demo_set(), None, Status::Running(1)));
        service.recording.replace(Some(Recording {
            digit: 5,
            started: Instant::now(),
            fixed: Some(Duration::from_secs(6)),
            actions: demo_recording(),
        }));
        service.game_running.set(true);
        service
    }

    pub fn subscribe(&self, f: impl Fn() + 'static) {
        self.listeners.borrow_mut().push(Rc::new(f));
    }

    fn notify(&self) {
        let listeners = self.listeners.borrow().clone();
        for l in listeners {
            l();
        }
    }

    pub fn set(&self) -> MacroSet {
        self.set.borrow().clone()
    }

    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    pub fn recording(&self) -> Option<Recording> {
        self.recording.borrow().clone()
    }

    /// The key whose last recording caught nothing, so the page can say so.
    pub fn nothing_recorded(&self) -> Option<u8> {
        self.nothing_recorded.get()
    }

    pub fn game_running(&self) -> bool {
        self.game_running.get()
    }

    /// The udev rule for keyboard access is installed; `None` when not known (demo).
    pub fn rule_installed(&self) -> Option<bool> {
        self.rule_installed.get()
    }

    /// After the user may have set up keyboard access (the page is shown again): looks for the
    /// rule and lets the engine check its access again.
    pub fn check_access(&self) {
        if matches!(*self.status.borrow(), Status::NoAccess(_)) {
            self.look_for_rule();
            self.push_config();
            self.notify();
        }
    }

    fn look_for_rule(&self) {
        self.rule_installed
            .set(Some(rule_installed(&Sysfs::from_env())));
    }

    /// Macros may play now.
    pub fn active(&self) -> bool {
        match self.set.borrow().mode {
            Mode::On => true,
            Mode::Gaming => self.game_running.get(),
            Mode::Off => false,
        }
    }

    pub fn set_mode(&self, mode: Mode) {
        self.change(|s| s.mode = mode);
    }

    pub fn set_keep_pauses(&self, digit: u8, keep: bool) {
        self.change_slot(digit, |m| m.keep_pauses = keep);
    }

    pub fn set_repeat(&self, digit: u8, repeat: u8) {
        self.change_slot(digit, |m| m.repeat = repeat.clamp(1, MAX_REPEAT));
    }

    pub fn remove_action(&self, digit: u8, index: usize) {
        self.change(|s| {
            if let Some(m) = s.slots[usize::from(digit)].as_mut() {
                if index < m.actions.len() {
                    m.actions.remove(index);
                }
                if let Some(first) = m.actions.first_mut() {
                    first.delay_ms = 0;
                }
            }
        });
    }

    pub fn delete(&self, digit: u8) {
        self.change(|s| s.slots[usize::from(digit)] = None);
    }

    pub fn start_recording(&self, digit: u8) {
        if self.recording.borrow().is_some() {
            return;
        }
        self.nothing_recorded.set(None);
        self.recording.replace(Some(Recording {
            digit,
            started: Instant::now(),
            fixed: None,
            actions: Vec::new(),
        }));
        if let Some(e) = &self.engine {
            e.send(engine::Cmd::StartRecording);
        }
        self.notify();
    }

    pub fn stop_recording(&self) {
        match &self.engine {
            // The engine answers with the recorded actions.
            Some(e) if self.recording.borrow().is_some() => e.send(engine::Cmd::StopRecording),
            _ => self.finish_recording(None),
        }
    }

    /// Ends a recording and throws away what it recorded.
    pub fn cancel_recording(&self) {
        if self.recording.take().is_some() {
            if let Some(e) = &self.engine {
                // Its answer finds no recording and is dropped.
                e.send(engine::Cmd::StopRecording);
            }
            self.notify();
        }
    }

    pub(crate) fn set_game_running(&self, running: bool) {
        if self.game_running.replace(running) != running {
            self.push_config();
            self.notify();
        }
    }

    fn on_engine(&self, event: engine::Event) {
        match event {
            engine::Event::Status(s) => {
                if matches!(s, Status::NoAccess(_)) {
                    self.look_for_rule();
                }
                self.status.replace(s);
            }
            engine::Event::Recording(actions) => {
                if let Some(r) = self.recording.borrow_mut().as_mut() {
                    r.actions = actions;
                }
            }
            engine::Event::Recorded(actions) => return self.finish_recording(Some(actions)),
        }
        self.notify();
    }

    /// Stores what was recorded (an empty recording keeps the slot as it was).
    fn finish_recording(&self, actions: Option<Vec<Action>>) {
        let Some(rec) = self.recording.take() else {
            return;
        };
        let actions = actions.unwrap_or_default();
        if actions.is_empty() {
            self.nothing_recorded.set(Some(rec.digit));
            self.notify();
            return;
        }
        self.change(|s| {
            let slot = &mut s.slots[usize::from(rec.digit)];
            let settings = slot.take().unwrap_or_default();
            *slot = Some(
                Macro {
                    actions,
                    ..settings
                }
                .sanitized(),
            );
        });
    }

    fn change_slot(&self, digit: u8, f: impl FnOnce(&mut Macro)) {
        self.change(|s| {
            if let Some(m) = s.slots.get_mut(usize::from(digit)).and_then(Option::as_mut) {
                f(m);
            }
        });
    }

    fn change(&self, f: impl FnOnce(&mut MacroSet)) {
        f(&mut self.set.borrow_mut());
        if let Some(path) = &self.path
            && let Err(e) = model::save(path, &self.set.borrow())
        {
            tracing::warn!("saving {}: {e}", path.display());
        }
        self.push_config();
        self.notify();
    }

    fn push_config(&self) {
        if let Some(e) = &self.engine {
            e.send(engine::Cmd::Config {
                active: self.active(),
                macros: Box::new(self.set.borrow().playable()),
            });
        }
    }
}

/// Starts the engine for a live (non-demo) app; called once from `main.rs` after the
/// controller exists. Returns at once: the device work runs on its own thread, and it only
/// touches the keyboards while macros are active or a recording runs.
pub fn start(_ctrl: &Controller) {
    SERVICE.with(|s| {
        s.get_or_init(Service::live);
    });
}

/// The service for the pages: the live one, the demo fixture with `--demo`, else (a screenshot
/// without `--demo`) the saved macros without an engine.
pub fn service(ctrl: &Controller) -> Rc<Service> {
    let demo = ctrl.with_model(|m| m.demo);
    SERVICE.with(|s| {
        s.get_or_init(|| {
            if demo {
                Service::demo()
            } else {
                let path = model::default_path();
                Rc::new(Service::new(
                    model::load(&path),
                    None,
                    Status::Failed(verbatim!("not started").into()),
                ))
            }
        })
        .clone()
    })
}

/// Game detection reports whether a game runs ("only while a game runs" mode).
pub fn set_game_running(running: bool) {
    if let Some(s) = SERVICE.with(|s| s.get().cloned()) {
        s.set_game_running(running);
    }
}

/// Macros are on, or wait for a game: they stop with the app.
pub fn needs_app() -> bool {
    SERVICE.with(|s| s.get().is_some_and(|s| s.set.borrow().mode != Mode::Off))
}

/// Caption of the Dashboard's Macros shortcut card (e.g. "4 keys assigned"); `None` hides the
/// card. Called on every model change: keep it cheap (no I/O).
pub fn shortcut_caption() -> Option<String> {
    SERVICE.with(|s| {
        s.get()
            .map(|s| crate::strings::macros_assigned(s.set.borrow().assigned() as u32))
    })
}

// ---- demo fixture ---------------------------------------------------------------------------

fn press(key: u16, delay_ms: u32) -> Action {
    Action {
        key,
        down: true,
        delay_ms,
    }
}

fn release(key: u16, delay_ms: u32) -> Action {
    Action {
        key,
        down: false,
        delay_ms,
    }
}

/// Ctrl+Shift+E, Enter: the eight rows of the demo.
fn demo_recording() -> Vec<Action> {
    const CTRL: u16 = 29;
    const SHIFT: u16 = 42;
    const E: u16 = 18;
    const ENTER: u16 = 28;
    vec![
        press(CTRL, 0),
        press(SHIFT, 42),
        press(E, 31),
        release(E, 88),
        release(SHIFT, 12),
        release(CTRL, 9),
        press(ENTER, 140),
        release(ENTER, 76),
    ]
}

/// A macro with `n` actions (press/release pairs of letters), for the key counts of the demo.
fn demo_macro(n: usize) -> Macro {
    let actions = (0..n)
        .map(|i| {
            let key = 30 + (i / 2) as u16;
            if i % 2 == 0 {
                press(key, if i == 0 { 0 } else { 60 })
            } else {
                release(key, 80)
            }
        })
        .collect();
    Macro {
        actions,
        ..Macro::default()
    }
}

fn demo_set() -> MacroSet {
    let mut set = MacroSet {
        mode: Mode::Gaming,
        ..MacroSet::default()
    };
    set.slots[1] = Some(demo_macro(4));
    set.slots[2] = Some(demo_macro(6));
    set.slots[7] = Some(demo_macro(12));
    set.slots[5] = Some(Macro {
        actions: demo_recording(),
        ..Macro::default()
    });
    set
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offline() -> Service {
        Service::new(MacroSet::default(), None, Status::Idle)
    }

    #[test]
    fn finds_the_rule_for_keyboard_access() {
        let laptop = legion_control_core::fake::FakeLaptop::new("82rg");
        let sysfs = laptop.sysfs();
        assert!(!rule_installed(sysfs));
        for path in RULE_PATHS {
            laptop.put(path, "# rule");
            assert!(rule_installed(sysfs), "{path}");
            laptop.remove(path);
        }
        assert!(!rule_installed(sysfs));
    }

    fn repo() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn read(file: &str) -> String {
        std::fs::read_to_string(repo().join(file)).unwrap()
    }

    #[test]
    fn finds_how_it_was_installed() {
        let laptop = legion_control_core::fake::FakeLaptop::new("82rg");
        let sysfs = laptop.sysfs();
        assert_eq!(Install::detect(sysfs), Install::Source);
        laptop.put(PACKAGE_COMMAND, "#!/bin/bash\n");
        assert_eq!(Install::detect(sysfs), Install::Package);
        // The two kinds never show each other's commands.
        for (kind, other) in [
            (Install::Source, Install::Package),
            (Install::Package, Install::Source),
        ] {
            assert_ne!(kind.set_up_command(), other.set_up_command());
            assert_ne!(kind.undo_command(), other.undo_command());
        }
    }

    /// The commands the Macros page shows from the source code are those of `scripts/install.sh`,
    /// which puts the rule where the app looks for it and keeps it on a new install without either
    /// option.
    #[test]
    fn the_install_script_has_the_commands_of_the_page() {
        let script = read("scripts/install.sh");
        for command in [
            Install::Source.set_up_command(),
            Install::Source.undo_command(),
        ] {
            let option = command.strip_prefix("./scripts/install.sh ").unwrap();
            assert!(script.contains(&format!("    {option}) ")), "{option}");
        }
        assert!(script.contains(&format!("UDEV_RULE={}\n", RULE_PATHS[0])));
        assert!(std::fs::metadata(repo().join("data/70-legion-control.rules")).is_ok());
        assert!(read("scripts/uninstall.sh").contains(RULE_PATHS[0]));
    }

    /// From the package they are its own command, which the package installs where the app looks
    /// for it, and which links the rule where the app finds it.
    #[test]
    fn the_package_has_the_commands_of_the_page() {
        let command = read("packaging/deb/legion-control-keyboard-access");
        for shown in [
            Install::Package.set_up_command(),
            Install::Package.undo_command(),
        ] {
            let action = shown
                .strip_prefix("sudo legion-control-keyboard-access ")
                .unwrap();
            assert!(command.contains(&format!("\n  {action})\n")), "{action}");
        }
        assert!(command.contains(&format!("\nRULE={}\n", RULE_PATHS[2])));
        let build = read("packaging/deb/build.sh");
        assert!(build.contains(&format!(
            "packaging/deb/legion-control-keyboard-access \"$ROOT{PACKAGE_COMMAND}\""
        )));
        assert!(build.contains(
            "data/70-legion-control.rules \"$ROOT/usr/share/legion-control/70-legion-control.rules\""
        ));
        // Removing the package removes the link first, with the same command.
        assert!(read("packaging/deb/prerm").contains("legion-control-keyboard-access disable"));
    }

    /// Removing the rule is not enough: udev keeps `uaccess` in the devices' current tags and the
    /// static node of /dev/uinput, and logind gives both to the next user of the seat. The
    /// scripts that remove the rule, and the package's command, end that through the same helper,
    /// which the package installs where its command looks for it.
    #[test]
    fn removing_the_rule_ends_the_access_for_later_sessions() {
        let helper = read("scripts/keyboard-access.sh");
        for needed in [
            "udevadm trigger --action=change --subsystem-match=misc --sysname-match=uinput",
            "udevadm trigger --action=change --subsystem-match=input",
            "--property-match=ID_INPUT_KEYBOARD=1",
            "udevadm settle",
            "/run/udev/static_node-tags/uaccess/uinput",
        ] {
            assert!(helper.contains(needed), "{needed}");
        }
        for script in ["scripts/install.sh", "scripts/uninstall.sh"] {
            let text = read(script);
            assert!(
                text.contains("source scripts/keyboard-access.sh"),
                "{script}"
            );
            assert!(text.contains("  end_keyboard_access\n"), "{script}");
        }
        let command = read("packaging/deb/legion-control-keyboard-access");
        assert!(command.contains("source /usr/share/legion-control/keyboard-access.sh\n"));
        assert!(command.contains("  end_keyboard_access\n"));
        assert!(command.contains("  start_keyboard_access\n"));
        assert!(read("scripts/install.sh").contains("  start_keyboard_access"));
        assert!(read("packaging/deb/build.sh").contains(
            "scripts/keyboard-access.sh \"$ROOT/usr/share/legion-control/keyboard-access.sh\""
        ));
    }

    #[test]
    fn active_follows_mode_and_game() {
        let s = offline();
        assert!(!s.active());
        s.set_mode(Mode::On);
        assert!(s.active());
        s.set_mode(Mode::Gaming);
        assert!(!s.active());
        s.set_game_running(true);
        assert!(s.active());
        s.set_mode(Mode::Off);
        assert!(!s.active());
    }

    #[test]
    fn recording_without_engine_keeps_the_slot() {
        let s = offline();
        s.start_recording(3);
        assert_eq!(s.recording().map(|r| r.digit), Some(3));
        s.stop_recording();
        assert!(s.recording().is_none());
        assert!(s.set().slot(3).is_none());
    }

    #[test]
    fn a_cancelled_recording_is_dropped() {
        let s = offline();
        s.start_recording(2);
        s.cancel_recording();
        s.finish_recording(Some(vec![press(31, 0)]));
        assert!(s.recording().is_none());
        assert!(s.set().slot(2).is_none());
    }

    #[test]
    fn a_finished_recording_replaces_the_actions_and_keeps_the_settings() {
        let s = offline();
        s.set.borrow_mut().slots[4] = Some(Macro {
            actions: vec![press(30, 0)],
            keep_pauses: false,
            repeat: 4,
        });
        s.start_recording(4);
        s.finish_recording(Some(vec![press(31, 0), release(31, 20)]));
        let m = s.set().slot(4).cloned().unwrap();
        assert_eq!(m.actions.len(), 2);
        assert!(!m.keep_pauses);
        assert_eq!(m.repeat, 4);
        // An empty recording changes nothing.
        s.start_recording(4);
        s.finish_recording(Some(Vec::new()));
        assert_eq!(s.set().slot(4), Some(&m));
    }

    #[test]
    fn editing_actions() {
        let s = offline();
        s.set.borrow_mut().slots[5] = Some(Macro {
            actions: demo_recording(),
            ..Macro::default()
        });
        s.remove_action(5, 0);
        let m = s.set().slot(5).cloned().unwrap();
        assert_eq!(m.actions.len(), 7);
        assert_eq!(m.actions[0].delay_ms, 0);
        s.set_repeat(5, 42);
        assert_eq!(s.set().slot(5).unwrap().repeat, MAX_REPEAT);
        s.set_repeat(5, 0);
        assert_eq!(s.set().slot(5).unwrap().repeat, 1);
        s.set_keep_pauses(5, false);
        assert!(!s.set().slot(5).unwrap().keep_pauses);
        // Options of an empty slot are ignored.
        s.set_repeat(6, 3);
        assert!(s.set().slot(6).is_none());
        s.delete(5);
        assert!(s.set().slot(5).is_none());
    }

    #[test]
    fn demo_matches_the_sample() {
        let set = demo_set();
        assert_eq!(set.mode, Mode::Gaming);
        assert_eq!(set.assigned(), 4);
        assert_eq!([1, 2, 7, 5].map(|d| set.action_count(d)), [4, 6, 12, 8]);
    }
}
