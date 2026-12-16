//! Game detection and game-start actions of the user session. Runs in
//! the app/tray process of the logged-in user, never in the root daemon; hardware changes
//! (thermal mode, overclock, Super-key lock) go through the daemon via `Controller::send`.
//!
//! A worker thread reads the launchers' game lists (Steam, Lutris, Heroic; every minute) and
//! the user's processes (every 3 s: Steam's `SteamAppId`, files inside a game folder, the
//! systemd scope of apps the user marked as games, and Feral GameMode's registered clients on
//! the session bus). [`Service`] on the GTK main thread turns "a game runs" / "no game runs"
//! into the actions of the Game tools page ([`session`]) and its GPU overclock ([`overclock`]), and
//! tells the macro engine.

pub mod library;
pub mod model;
pub mod overclock;
pub mod procs;
pub mod session;
pub mod strings;

use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures_channel::mpsc::UnboundedSender;
use futures_util::StreamExt;
use gtk::{gdk, gio, glib, prelude::*};
use legion_control_core::ThermalMode;

use self::{
    model::{Action, Actions, AppRef, Config, Game, GameKey, RunningApp, Source},
    overclock::{Choice, Step},
    procs::RunningGame,
    session::{Effect, Session, Snapshot},
};
use crate::data::{Command, Controller, UiModel, undo};

const POLL: Duration = Duration::from_secs(3);
const LIBRARY_EVERY: Duration = Duration::from_secs(60);
/// How long a game found at start-up waits for the service's first answer.
const SERVICE_WAIT: Duration = Duration::from_secs(10);
const NOTIFICATIONS_SCHEMA: &str = "org.gnome.desktop.notifications";
const SHOW_BANNERS: &str = "show-banners";

thread_local! {
    static SERVICE: OnceCell<Rc<Service>> = const { OnceCell::new() };
}

/// Which list the Add apps dialog fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppList {
    Close,
    Games,
}

enum Update {
    Library(Vec<Game>),
    Running(Vec<RunningGame>),
}

type Listener = Rc<dyn Fn()>;

pub struct Service {
    ctrl: Controller,
    config: RefCell<Config>,
    path: Option<PathBuf>,
    /// The manual games, shared with the worker for matching.
    manual: Option<Arc<Mutex<Vec<Game>>>>,
    library: RefCell<Vec<Game>>,
    running: RefCell<Vec<RunningGame>>,
    /// Whether games run is known.
    detected: Cell<bool>,
    session: RefCell<Option<Session>>,
    /// The app quits. What it does for a game needs it, so that ends like with the game.
    quitting: Cell<bool>,
    /// Since the last start or end of a game the service was asked for the overclock, or had it on
    /// for this game.
    overclock_asked: Cell<bool>,
    /// Tasks that close apps or start them again.
    app_tasks: Cell<usize>,
    banners: Option<gio::Settings>,
    demo_apps: Option<Vec<RunningApp>>,
    listeners: RefCell<Vec<Listener>>,
}

impl Service {
    fn new(ctrl: &Controller, config: Config, path: Option<PathBuf>) -> Self {
        Self {
            ctrl: ctrl.clone(),
            config: RefCell::new(config),
            path,
            manual: None,
            library: RefCell::default(),
            running: RefCell::default(),
            detected: Cell::default(),
            session: RefCell::default(),
            quitting: Cell::default(),
            overclock_asked: Cell::default(),
            app_tasks: Cell::default(),
            banners: None,
            demo_apps: None,
            listeners: RefCell::default(),
        }
    }

    fn live(ctrl: &Controller) -> Rc<Self> {
        let path = model::default_path();
        let config = model::load(&path);
        let manual = Arc::new(Mutex::new(config.manual_game_list()));
        let service = Rc::new(Self {
            manual: Some(manual.clone()),
            banners: notification_settings(),
            ..Self::new(ctrl, config, Some(path))
        });
        let weak = Rc::downgrade(&service);
        ctrl.follow(move |m| {
            let Some(s) = weak.upgrade() else { return };
            if let Some(session) = s.session.borrow_mut().as_mut() {
                session.see_mode(m.thermal_mode());
            }
            if s.overclock_step(m).is_some() {
                // Not from here: the model may be borrowed.
                let weak = weak.clone();
                glib::idle_add_local_once(move || {
                    if let Some(s) = weak.upgrade() {
                        s.follow_game();
                    }
                });
            }
        });
        let (tx, mut rx) = futures_channel::mpsc::unbounded();
        let spawned = std::thread::Builder::new()
            .name("legion-games".into())
            .spawn(move || worker(&manual, &tx));
        if let Err(e) = spawned {
            tracing::warn!("game detection: {e}");
        }
        let weak = Rc::downgrade(&service);
        glib::spawn_future_local(async move {
            while let Some(update) = rx.next().await {
                let Some(s) = weak.upgrade() else { break };
                match update {
                    Update::Library(games) => {
                        s.library.replace(games);
                        s.notify();
                    }
                    Update::Running(running) => s.on_running(running),
                }
            }
        });
        service
    }

    /// The demo's games and apps.
    fn demo(ctrl: &Controller) -> Rc<Self> {
        let service = Rc::new(Self {
            demo_apps: Some(demo_running_apps()),
            ..Self::new(ctrl, demo_config(), None)
        });
        let library = demo_library();
        service.running.replace(vec![RunningGame {
            name: library[0].name.clone(),
            key: Some(library[0].key.clone()),
        }]);
        service.library.replace(library);
        service.session.replace(Some(Session::default()));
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

    pub fn config(&self) -> Config {
        self.config.borrow().clone()
    }

    pub fn library(&self) -> Vec<Game> {
        self.library.borrow().clone()
    }

    pub fn running(&self) -> Vec<RunningGame> {
        self.running.borrow().clone()
    }

    pub fn game_runs(&self) -> bool {
        !self.running.borrow().is_empty()
    }

    /// A game runs, and the app goes on to look after it.
    fn in_game(&self) -> bool {
        self.game_runs() && !self.quitting.get()
    }

    /// Whether the Do Not Disturb switch can work (GNOME's notification settings exist).
    pub fn dnd_available(&self) -> bool {
        self.banners.is_some() || self.demo_apps.is_some()
    }

    pub fn detected_count(&self) -> usize {
        self.library.borrow().len() + self.config.borrow().manual_games.len()
    }

    /// Switches an action on or off. While a game runs it is carried out or undone at once.
    pub fn set_action(self: &Rc<Self>, action: Action, on: bool) {
        self.change(|c| c.actions.set(action, on));
        let now = self.snapshot();
        let effect = self.session.borrow_mut().as_mut().and_then(|session| {
            if on {
                session.carry_out(action, &now)
            } else {
                session.undo(action, &now)
            }
        });
        self.apply(effect);
    }

    /// `None` while the service does not say what it has.
    pub fn overclock(&self, m: &UiModel) -> Option<Choice> {
        let app = self.config.borrow().overclock();
        m.gpu_overclock().map(|oc| overclock::choice(app, oc))
    }

    /// The user's choice. "Always" from another choice can be undone for a while (its toast).
    pub fn set_overclock(&self, choice: Choice) {
        let (oc, before) = self.ctrl.with_model(|m| {
            let oc = m.gpu_overclock().filter(|_| m.can_change());
            (oc, self.overclock(m))
        });
        if let Some(oc) = oc {
            self.overclock_asked.set(true);
            let step = overclock::pick(choice, self.in_game(), oc);
            if let Some(before) = before.filter(|b| choice == Choice::Always && *b != choice) {
                let command = step.send.map(Command::SetGpuOverclock);
                self.ctrl
                    .expect_undo(command, undo::Step::Overclock(before));
            }
            self.take_step(step);
        }
    }

    /// What "Only in games" has to do now.
    fn overclock_step(&self, m: &UiModel) -> Option<Step> {
        if !self.detected.get() && !self.quitting.get() {
            return None;
        }
        let game = self.in_game();
        if !m.can_change() {
            if !game {
                // The next connection is asked to switch it off again.
                self.overclock_asked.set(false);
            }
            return None;
        }
        let busy = |c: &Command| matches!(c, Command::SetGpuOverclock(_));
        if m.pending.iter().any(busy) {
            return None;
        }
        let oc = m.settings.gpu_overclock?;
        if game && oc.enabled {
            self.overclock_asked.set(true);
        }
        let app = self.config.borrow().overclock();
        overclock::follow(app, game, oc, self.overclock_asked.get())
    }

    fn follow_game(&self) {
        let step = self.ctrl.with_model(|m| self.overclock_step(m));
        if let Some(step) = step {
            self.overclock_asked.set(step.send.is_some());
            self.take_step(step);
        }
    }

    fn take_step(&self, step: Step) {
        tracing::info!("game tools: {step:?}");
        // Both halves before anybody looks.
        self.store(|c| c.set_overclock(step.app));
        if let Some(oc) = step.send {
            self.ctrl.send(Command::SetGpuOverclock(oc));
        }
        self.notify();
    }

    pub fn add_apps(&self, list: AppList, apps: Vec<AppRef>) {
        self.change(|c| match list {
            AppList::Close => model::add_apps(&mut c.close_apps, apps),
            AppList::Games => model::add_apps(&mut c.manual_games, apps),
        });
    }

    pub fn remove_app(&self, list: AppList, app_id: &str) {
        self.change(|c| match list {
            AppList::Close => c.close_apps.retain(|a| a.app_id != app_id),
            AppList::Games => c.manual_games.retain(|a| a.app_id != app_id),
        });
    }

    /// The running desktop apps (read on the GIO blocking pool), for the Add apps dialog.
    pub fn running_apps(&self, done: impl FnOnce(Vec<RunningApp>) + 'static) {
        if let Some(apps) = &self.demo_apps {
            return done(apps.clone());
        }
        glib::spawn_future_local(async move {
            let apps = gio::spawn_blocking(procs::running_apps)
                .await
                .unwrap_or_default();
            done(apps);
        });
    }

    fn change(&self, f: impl FnOnce(&mut Config)) {
        self.store(f);
        self.notify();
    }

    fn store(&self, f: impl FnOnce(&mut Config)) {
        f(&mut self.config.borrow_mut());
        let config = self.config.borrow();
        if let Some(path) = &self.path
            && let Err(e) = model::save(path, &config)
        {
            tracing::warn!("saving {}: {e}", path.display());
        }
        if let Some(m) = &self.manual
            && let Ok(mut m) = m.lock()
        {
            *m = config.manual_game_list();
        }
    }

    fn on_running(self: &Rc<Self>, running: Vec<RunningGame>) {
        if !running.is_empty() {
            let names: Vec<&str> = running.iter().map(|g| g.name.as_str()).collect();
            tracing::info!("game tools: running {names:?}");
        }
        let was = self.in_game();
        self.running.replace(running);
        self.detected.set(true);
        self.game_changed(was);
        crate::macros::set_game_running(self.game_runs());
        self.notify();
    }

    fn set_quitting(self: &Rc<Self>, quitting: bool) {
        let was = self.in_game();
        self.quitting.set(quitting);
        self.game_changed(was);
    }

    /// Does what the start or the end of a game asks for. `was`: [`Self::in_game`] before.
    fn game_changed(self: &Rc<Self>, was: bool) {
        let now = self.in_game();
        if was != now {
            self.overclock_asked.set(false);
        }
        match (was, now) {
            (false, true) => {
                let weak = Rc::downgrade(self);
                self.ctrl.on_service_known(SERVICE_WAIT, move || {
                    if let Some(s) = weak.upgrade() {
                        s.game_started();
                    }
                });
            }
            (true, false) => self.game_exited(),
            _ => {}
        }
        self.follow_game();
    }

    fn snapshot(&self) -> Snapshot {
        let banners = self.banners.as_ref().map(|s| s.boolean(SHOW_BANNERS));
        self.ctrl.with_model(|m| snapshot(m, banners))
    }

    fn game_started(self: &Rc<Self>) {
        // The game may be gone, or another one there, after the wait for the service.
        if !self.in_game() || self.session.borrow().is_some() {
            return;
        }
        let config = self.config();
        let (session, effects) =
            Session::start(&config.actions, &config.close_apps, &self.snapshot());
        self.session.replace(Some(session));
        self.apply(effects);
    }

    fn game_exited(self: &Rc<Self>) {
        if let Some(session) = self.session.take() {
            self.apply(session.exit(&self.snapshot()));
        }
    }

    fn apply(self: &Rc<Self>, effects: impl IntoIterator<Item = Effect>) {
        for effect in effects {
            tracing::info!("game tools: {effect:?}");
            match effect {
                Effect::Daemon(cmd) => self.ctrl.send(cmd),
                Effect::Banners(on) => {
                    if let Some(s) = &self.banners
                        && let Err(e) = s.set_boolean(SHOW_BANNERS, on)
                    {
                        tracing::warn!("notification banners: {e}");
                    }
                }
                Effect::CloseApps(ids) => {
                    let weak = Rc::downgrade(self);
                    self.app_tasks.set(self.app_tasks.get() + 1);
                    glib::spawn_future_local(async move {
                        let closed = gio::spawn_blocking(move || procs::close_apps(&ids))
                            .await
                            .unwrap_or_default();
                        let Some(s) = weak.upgrade() else { return };
                        s.app_tasks.set(s.app_tasks.get() - 1);
                        if let Some(session) = s.session.borrow_mut().as_mut() {
                            session.closed = closed;
                            return;
                        }
                        // The game ended while the apps were still closing.
                        launch(&closed);
                    });
                }
                Effect::LaunchApps(ids) => {
                    let weak = Rc::downgrade(self);
                    self.app_tasks.set(self.app_tasks.get() + 1);
                    glib::spawn_future_local(async move {
                        // Not the ones the user started again during the game.
                        let ids = gio::spawn_blocking(move || procs::not_running(ids))
                            .await
                            .unwrap_or_default();
                        launch(&ids);
                        if let Some(s) = weak.upgrade() {
                            s.app_tasks.set(s.app_tasks.get() - 1);
                        }
                    });
                }
            }
        }
    }
}

fn snapshot(m: &UiModel, banners: Option<bool>) -> Snapshot {
    Snapshot {
        can_change: m.can_change(),
        thermal_mode: m.thermal_mode(),
        performance_offered: m.thermal_mode_selectable(ThermalMode::Performance),
        power_source: m.settings.power_source,
        mode_follows_charger: m.power_source_modes().is_some_and(|modes| modes.enabled),
        win_key_lock: if m.caps.win_key_lock {
            m.win_key_lock()
        } else {
            None
        },
        banners,
    }
}

fn notification_settings() -> Option<gio::Settings> {
    let schema = gio::SettingsSchemaSource::default()?.lookup(NOTIFICATIONS_SCHEMA, true)?;
    schema
        .has_key(SHOW_BANNERS)
        .then(|| gio::Settings::new(NOTIFICATIONS_SCHEMA))
}

fn launch(ids: &[String]) {
    let context = gdk::Display::default().map(|d| d.app_launch_context());
    let installed = gio::AppInfo::all();
    for id in ids {
        let file = format!("{id}.desktop");
        let Some(info) = installed
            .iter()
            .find(|i| i.id().is_some_and(|i| i == file.as_str()))
        else {
            continue;
        };
        if let Err(e) = info.launch(&[], context.as_ref()) {
            tracing::warn!("game tools: starting {id} again: {e}");
        }
    }
}

/// The worker thread: launcher lists every minute, processes and GameMode every [`POLL`].
/// Sends only changes; ends when the GTK side is gone.
fn worker(manual: &Mutex<Vec<Game>>, tx: &UnboundedSender<Update>) {
    let home = glib::home_dir();
    let mut gamemode = GameMode::default();
    let mut library: Vec<Game> = Vec::new();
    let mut scanned: Option<Instant> = None;
    let mut last: Option<Vec<RunningGame>> = None;
    loop {
        if scanned.is_none_or(|t| t.elapsed() >= LIBRARY_EVERY) {
            let games = library::scan(&home);
            if games != library || scanned.is_none() {
                library = games;
                if tx.unbounded_send(Update::Library(library.clone())).is_err() {
                    return;
                }
            }
            scanned = Some(Instant::now());
        }
        let mut all = library.clone();
        all.extend(manual.lock().map(|m| m.clone()).unwrap_or_default());
        let procs = procs::processes();
        let running = procs::running_games(&all, &procs, &gamemode.pids());
        if last.as_ref() != Some(&running) {
            if tx.unbounded_send(Update::Running(running.clone())).is_err() {
                return;
            }
            last = Some(running);
        }
        if tx.is_closed() {
            return;
        }
        std::thread::sleep(POLL);
    }
}

/// Feral GameMode on the session bus: the processes registered as games. Not started if it
/// does not run (no D-Bus activation).
#[derive(Default)]
struct GameMode {
    conn: Option<zbus::Connection>,
}

impl GameMode {
    const NAME: &'static str = "com.feralinteractive.GameMode";
    const PATH: &'static str = "/com/feralinteractive/GameMode";

    fn pids(&mut self) -> Vec<u32> {
        let result = zbus::block_on(async {
            if self.conn.is_none() {
                self.conn = Some(zbus::Connection::session().await?);
            }
            let Some(conn) = &self.conn else {
                return Ok(Vec::new());
            };
            let reply = conn
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "NameHasOwner",
                    &(Self::NAME,),
                )
                .await?;
            if !reply.body().deserialize::<bool>()? {
                return Ok(Vec::new());
            }
            let reply = conn
                .call_method(
                    Some(Self::NAME),
                    Self::PATH,
                    Some(Self::NAME),
                    "ListGames",
                    &(),
                )
                .await?;
            let games: Vec<(i32, zbus::OwnedObjectPath)> = reply.body().deserialize()?;
            Ok::<_, zbus::Error>(
                games
                    .into_iter()
                    .filter_map(|(pid, _)| u32::try_from(pid).ok())
                    .collect(),
            )
        });
        result.unwrap_or_else(|e| {
            tracing::debug!("GameMode: {e}");
            self.conn = None;
            Vec::new()
        })
    }
}

/// Starts game detection for a live (non-demo) app; called once from `main.rs` after the
/// controller exists. Returns at once (the work runs on its own thread).
pub fn start(ctrl: &Controller) {
    SERVICE.with(|s| {
        s.get_or_init(|| Service::live(ctrl));
    });
}

/// The service for the pages: the live one, the demo fixture with `--demo`, else (a screenshot
/// without `--demo`) the saved settings without detection.
pub fn service(ctrl: &Controller) -> Rc<Service> {
    let demo = ctrl.with_model(|m| m.demo);
    SERVICE.with(|s| {
        s.get_or_init(|| {
            if demo {
                Service::demo(ctrl)
            } else {
                let path = model::default_path();
                Rc::new(Service::new(ctrl, model::load(&path), None))
            }
        })
        .clone()
    })
}

/// Something happens when a game starts, or is still to be undone when one exits: not without the
/// app.
pub fn needs_app() -> bool {
    SERVICE.with(|s| {
        s.get().is_some_and(|s| {
            let game = s.session.borrow();
            s.config.borrow().acts() || game.as_ref().is_some_and(Session::changed_something)
        })
    })
}

/// The app is about to quit: what it did for a game is undone, as when the game exits. `false`: it
/// stays after all.
pub fn set_quitting(quitting: bool) {
    let service = SERVICE.with(|s| s.get().cloned());
    if let Some(s) = service {
        s.set_quitting(quitting);
    }
}

/// Undo of "Always" for the GPU overclock: the choice from before, as if the user picked it. Nothing
/// without the service of the page that offered it.
pub fn undo_overclock(choice: Choice) {
    let service = SERVICE.with(|s| s.get().cloned());
    if let Some(s) = service {
        s.set_overclock(choice);
    }
}

/// Whether nothing of that is left to do. What the service was asked for is in `pending` of the model.
pub fn settled() -> bool {
    SERVICE.with(|s| {
        s.get().is_none_or(|s| {
            let overclock = s.ctrl.with_model(|m| s.overclock_step(m));
            s.app_tasks.get() == 0 && overclock.is_none()
        })
    })
}

/// Caption of the Dashboard's Game tools shortcut card (e.g. "12 games detected"); `None` hides
/// the card. Called on every model change: keep it cheap (no I/O).
pub fn shortcut_caption() -> Option<String> {
    SERVICE.with(|s| {
        s.get()
            .map(|s| crate::strings::games_detected(s.detected_count() as u32))
    })
}

// ---- demo fixture ---------------------------------------------------------------------------

fn demo_game(name: &str, source: Source, detail: &str, n: u32) -> Game {
    Game {
        name: name.into(),
        source,
        detail: detail.into(),
        key: GameKey::Steam(n),
    }
}

/// Eleven detected games plus OBS Studio added by hand: 12, as on
/// the Dashboard.
fn demo_library() -> Vec<Game> {
    use Source::*;
    let mut games = vec![
        demo_game("Cyberpunk 2077", Steam, strings::STEAM_PROTON, 1),
        demo_game("Baldur’s Gate 3", Steam, strings::STEAM_PROTON, 2),
        demo_game("Diablo IV", Lutris, "Lutris · Battle.net", 3),
        demo_game("Alan Wake 2", Heroic, strings::HEROIC_EPIC, 4),
    ];
    for (i, name) in [
        "Counter-Strike 2",
        "Elden Ring",
        "Factorio",
        "Hades II",
        "Hollow Knight",
        "Stardew Valley",
        "The Witcher 3",
    ]
    .into_iter()
    .enumerate()
    {
        games.push(demo_game(name, Steam, strings::STEAM, 10 + i as u32));
    }
    games
}

fn app_ref(id: &str, name: &str, note: &str) -> AppRef {
    AppRef {
        app_id: id.into(),
        name: name.into(),
        note: note.into(),
    }
}

fn demo_config() -> Config {
    Config {
        actions: Actions {
            performance: true,
            overclock: true,
            super_key: true,
            dnd: true,
        },
        overclock_held: true,
        close_apps: vec![
            app_ref(
                "org.mozilla.firefox",
                "Firefox",
                "Reopens tabs when you start it again",
            ),
            app_ref("org.mozilla.Thunderbird", "Thunderbird", "Mail"),
            app_ref(
                "com.nextcloud.desktopclient.nextcloud",
                "Nextcloud",
                "File sync",
            ),
            app_ref("docker-desktop", "Docker Desktop", "Containers"),
        ],
        manual_games: vec![app_ref("com.obsproject.Studio", "OBS Studio", "")],
    }
}

fn demo_running_apps() -> Vec<RunningApp> {
    const MB: u64 = 1024 * 1024;
    let app = |id: &str, name: &str, mb: u64| RunningApp {
        app_id: id.into(),
        name: name.into(),
        note: String::new(),
        memory_bytes: Some(mb * MB),
    };
    vec![
        app("com.discordapp.Discord", "Discord", 612),
        app("com.spotify.Client", "Spotify", 388),
        app("com.slack.Slack", "Slack", 540),
        app("org.telegram.desktop", "Telegram", 210),
        app("code", "Visual Studio Code", 1126),
        app("md.obsidian.Obsidian", "Obsidian", 296),
        app("org.chromium.Chromium", "Chromium", 1843),
    ]
}

#[cfg(test)]
mod tests {
    use legion_control_core::GpuOverclock;

    use super::*;
    use crate::data::ServiceStatus;

    /// The user's offsets; none of the changes below may touch them.
    fn oc(enabled: bool) -> GpuOverclock {
        GpuOverclock {
            enabled,
            core_mhz: 28,
            memory_mhz: 223,
        }
    }

    /// On the demo's model, whose setters apply at once: Balanced, nothing switched on, no game.
    fn idle() -> Rc<Service> {
        let ctrl = Controller::demo(false);
        ctrl.send(Command::SetThermalMode(ThermalMode::Balanced));
        ctrl.send(Command::SetGpuOverclock(oc(false)));
        let s = Rc::new(Service::new(&ctrl, Config::default(), None));
        game(&s, false);
        s
    }

    /// What detection reports, and the model's next change after it.
    fn game(s: &Rc<Service>, runs: bool) {
        let game = RunningGame {
            name: "Game".into(),
            key: None,
        };
        s.on_running(runs.then_some(game).into_iter().collect());
        s.follow_game();
    }

    fn choice(s: &Service) -> Option<Choice> {
        s.ctrl.with_model(|m| s.overclock(m))
    }

    fn overclocked(s: &Service) -> bool {
        let now = s.ctrl.with_model(UiModel::gpu_overclock).unwrap();
        assert_eq!(now, oc(now.enabled));
        now.enabled
    }

    #[test]
    fn every_change_of_the_overclock_choice() {
        use Choice::*;
        let on = |choice, game| choice == Always || (choice == InGames && game);
        for from in Choice::ALL {
            for to in Choice::ALL {
                for runs in [false, true] {
                    let what = format!("{from:?} to {to:?}, game {runs}");
                    let s = idle();
                    s.set_overclock(from);
                    game(&s, runs);
                    assert_eq!(overclocked(&s), on(from, runs), "{what}");
                    assert_eq!(choice(&s), Some(from), "{what}");
                    s.set_overclock(to);
                    // At once, and through the end of this game and the next one.
                    for runs in [runs, false, true, true, false, false] {
                        game(&s, runs);
                        assert_eq!(overclocked(&s), on(to, runs), "{what}, then {runs}");
                        assert_eq!(choice(&s), Some(to), "{what}, then {runs}");
                    }
                    let app = s.config().overclock();
                    assert_eq!((app.chosen, app.held), (to == InGames, false), "{what}");
                }
            }
        }
    }

    #[test]
    fn a_game_that_outlives_the_app_still_ends_the_overclock() {
        for still_runs in [false, true] {
            let before = idle();
            before.set_overclock(Choice::InGames);
            game(&before, true);
            // The app ends and starts again with the saved file.
            let saved = model::from_json(&model::to_json(&before.config()));
            let s = Rc::new(Service::new(&before.ctrl, saved, None));
            assert_eq!(choice(&s), Some(Choice::InGames));
            // Nothing before it is known whether the game still runs.
            s.follow_game();
            assert!(overclocked(&s));
            game(&s, still_runs);
            assert_eq!(overclocked(&s), still_runs);
            game(&s, false);
            assert!(!overclocked(&s));
            assert_eq!(choice(&s), Some(Choice::InGames));
        }
    }

    #[test]
    fn the_next_game_is_overclocked_although_the_last_one_is_not_finished() {
        let service = |s: &Service, on: bool, pending: Option<bool>| {
            s.ctrl.update_demo(|m| {
                m.settings.gpu_overclock = Some(oc(on));
                let pending = pending.map(|on| Command::SetGpuOverclock(oc(on)));
                m.pending = pending.into_iter().collect();
            });
            s.follow_game();
        };
        for refused in [false, true] {
            let s = idle();
            s.set_overclock(Choice::InGames);
            game(&s, true);
            // The end of the game; the service still works on it when the next one is seen.
            s.on_running(Vec::new());
            service(&s, true, Some(false));
            game(&s, true);
            assert!(
                s.ctrl
                    .with_model(|m| m.settings.gpu_overclock.unwrap().enabled)
            );
            service(&s, refused, None);
            assert!(overclocked(&s), "{refused}");
            assert!(s.config().overclock_held);
            // Somebody else's switch-off is left alone until the next game.
            service(&s, false, None);
            assert!(!overclocked(&s), "{refused}");
            game(&s, false);
            game(&s, true);
            assert!(overclocked(&s), "{refused}");
        }
    }

    #[test]
    fn a_refused_overclock_is_not_asked_for_again_during_the_game() {
        for picked in [false, true] {
            let s = idle();
            if !picked {
                s.set_overclock(Choice::InGames);
            }
            game(&s, true);
            if picked {
                s.set_overclock(Choice::InGames);
            }
            s.ctrl
                .update_demo(|m| m.settings.gpu_overclock = Some(oc(false)));
            s.follow_game();
            assert!(!overclocked(&s), "{picked}");
        }
    }

    #[test]
    fn quitting_undoes_what_was_done_for_the_game() {
        let s = idle();
        s.set_overclock(Choice::InGames);
        s.set_action(Action::Performance, true);
        s.set_action(Action::SuperKey, true);
        let check = |on: bool, when: &str| {
            let mode = if on {
                ThermalMode::Performance
            } else {
                ThermalMode::Balanced
            };
            s.ctrl.with_model(|m| {
                assert_eq!(m.thermal_mode(), Some(mode), "{when}");
                assert_eq!(m.win_key_lock(), Some(on), "{when}");
            });
            assert_eq!(overclocked(&s), on, "{when}");
            assert_eq!(s.config().overclock_held, on, "{when}");
            assert_eq!(choice(&s), Some(Choice::InGames), "{when}");
        };
        let quit = |quitting| {
            s.set_quitting(quitting);
            s.follow_game();
        };
        game(&s, true);
        check(true, "game");
        quit(true);
        check(false, "quitting");
        // Games that come and go meanwhile change nothing.
        for runs in [true, false, true] {
            game(&s, runs);
            check(false, "quitting, then a game");
        }
        // Started again before it was gone.
        quit(false);
        check(true, "stays");
        game(&s, false);
        check(false, "game over");
        quit(true);
        check(false, "quitting without a game");
    }

    #[test]
    fn quitting_does_not_wait_for_the_first_look_at_the_games() {
        let before = idle();
        before.set_overclock(Choice::InGames);
        game(&before, true);
        let s = Rc::new(Service::new(&before.ctrl, before.config(), None));
        s.set_quitting(true);
        s.follow_game();
        assert!(!overclocked(&s));
        assert!(!s.config().overclock_held);
    }

    #[test]
    fn the_overclock_waits_for_a_service_that_is_away() {
        let s = idle();
        let service = |up: bool| {
            s.ctrl.update_demo(|m| {
                m.service = if up {
                    ServiceStatus::Running { version: None }
                } else {
                    ServiceStatus::NotRunning { reason: "x".into() }
                }
            });
            s.follow_game();
        };
        s.set_overclock(Choice::InGames);
        // Away when the game starts, then when it ends.
        service(false);
        game(&s, true);
        assert!(!overclocked(&s));
        service(true);
        assert!(overclocked(&s));
        service(false);
        game(&s, false);
        assert!(overclocked(&s));
        // The choice can't be changed meanwhile.
        s.set_overclock(Choice::Always);
        assert_eq!(choice(&s), Some(Choice::InGames));
        service(true);
        assert!(!overclocked(&s));
        assert_eq!(choice(&s), Some(Choice::InGames));
    }

    #[test]
    fn actions_switched_during_a_game_hold_at_once() {
        let set = |s: &Service, action| {
            s.ctrl.with_model(|m| match action {
                Action::Performance => m.thermal_mode() == Some(ThermalMode::Performance),
                _ => m.win_key_lock() == Some(true),
            })
        };
        // Do Not Disturb is a desktop setting: see `session`.
        for action in [Action::Performance, Action::SuperKey] {
            let s = idle();
            // Without a game nothing happens yet.
            s.set_action(action, true);
            assert!(!set(&s, action), "{action:?}");
            game(&s, true);
            assert!(set(&s, action), "{action:?}");
            s.set_action(action, false);
            assert!(!set(&s, action), "{action:?}");
            s.set_action(action, true);
            assert!(set(&s, action), "{action:?}");
            game(&s, false);
            assert!(!set(&s, action), "{action:?}");
            // On from the next game on, off for good once switched off.
            game(&s, true);
            assert!(set(&s, action), "{action:?}");
            s.set_action(action, false);
            game(&s, false);
            game(&s, true);
            assert!(!set(&s, action), "{action:?}");
        }
    }

    #[test]
    fn the_demo_is_overclocked_for_its_game() {
        let s = Service::demo(&Controller::demo(false));
        assert!(s.game_runs());
        assert_eq!(choice(&s), Some(Choice::InGames));
        assert!(s.ctrl.with_model(|m| m.gpu_overclock().unwrap().enabled));
    }

    #[test]
    fn demo_counts_match_the_dashboard() {
        let lib = demo_library();
        let config = demo_config();
        assert_eq!(lib.len() + config.manual_games.len(), 12);
        assert_eq!(demo_running_apps().len(), 7);
    }
}
