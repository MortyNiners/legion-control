//! Tray menu, running in the background, and the thermal-mode notification.
//!
//! [`Background`] owns the main window's lifecycle once the app is up:
//! * a StatusNotifierItem ([`sni`], its own thread) shows the current mode with Quiet / Balanced /
//!   Performance / Custom radio items (Custom only on the full-power adapter), temperatures and
//!   fan speeds, "Open Legion Control" and "Quit". Mode changes go through the same [`Controller`] as the
//!   pages, so they use the daemon's safe setter and show up everywhere at once. Settings ›
//!   "Show icon in the top bar" turns the icon on and off, also while the app runs ([`prefs`]).
//! * while a tray host is there, closing the window hides it; `--background` starts with the
//!   tray only and builds the window on first use. Without a host (or with the icon switched
//!   off) closing quits, unless macros or game actions are on, which stop with the app: then the
//!   window only hides too, and starting the app again shows it. A window that was hidden in the
//!   tray is shown when the icon goes away. Ctrl+Q (`app.quit`, also the dock's "Quit") always
//!   quits. What was done for a running game is undone first, with the window hidden: usually in
//!   a moment, at most [`QUIT_WAIT`]. Starting the app again meanwhile keeps it. The other
//!   keyboard shortcuts' actions are here too (`app.show-page`, `app.shortcuts`; [`shortcuts`]).
//! * while the window is hidden or not focused, a thermal-mode change raises a desktop
//!   notification with the mode's name, its coloured icon and what it does: after Fn+Q, the
//!   firmware reacting to the charger or another tool, and as confirmation of a mode picked in
//!   the tray menu. Changes made in the focused window need none (the window shows them). The
//!   Settings switch "Notify when the thermal mode changes" turns this off. A mode picked in the
//!   tray that does not take effect is always reported.
//! * on battery in Hybrid-Auto, a notification names the programs that keep the NVIDIA GPU awake,
//!   or says that the lock does not work ([`gpu_auto`]). It has its own ID and stays until it no
//!   longer holds: the GPU sleeps, or the cable is back.
//! * on battery in plain Hybrid, once the NVIDIA GPU has been awake for 2 minutes, a notification
//!   names the user's programs that use it ([`gpu_awake`]); a click opens the Graphics page, and
//!   where Hybrid-Auto can be chosen now, "Use Hybrid-Auto" switches to it there. Once per
//!   unplugging, withdrawn when it no longer holds; where the GPU's power management is off, one
//!   explanation instead, once for good. Settings › "Notify when the NVIDIA GPU stays awake on
//!   battery" turns both off.
//! * after a start in which the service set the charging mode back (something had changed it while
//!   the laptop was off), or could not, a notification says so, once ([`charging`]), with an ID of
//!   its own; it stays in the desktop's list. Settings › "Notify when the charging mode is set back"
//!   keeps back the one that it worked, never a failure.
//!
//! **Why a notification instead of an on-screen display (OSD):** GNOME on Wayland gives ordinary
//! clients no way to place an always-on-top, non-focusable overlay at the bottom centre of the
//! screen (no layer-shell, no global positioning; a regular window would steal focus or open
//! wherever the compositor puts it). The shell's own OSDs are internal to the shell. A
//! notification is the closest supported equivalent; the mode's share one ID, so each replaces
//! the last, and a mode change is withdrawn after about 2 s so it behaves like a 1.5 s OSD
//! instead of piling up in the notification list.

mod charging;
mod gpu_auto;
mod gpu_awake;
mod icons;
mod prefs;
mod sni;
mod strings;
mod view;
mod watch;

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use adw::prelude::*;
use futures_util::StreamExt;
use gtk::{gio, glib};
use legion_control_core::{BatteryModeRestore, GpuAutoHolder, GpuMode, ThermalMode};

use crate::{
    data::{Command, Controller, UiModel},
    games,
    i18n::{self, verbatim},
    macros,
    pages::{self, PageId, Place, graphics},
    shortcuts, style, updates,
    window::{self, MainView},
};
use charging::RestoreWatch;
use gpu_auto::{AutoWatch, Notice};
use gpu_awake::AwakeWatch;
use prefs::TrayPrefs;
use sni::{FromTray, LatestSensors, ToTray};
use view::{ModeDots, TrayView};
use watch::{Change, ModeWatch, OWN_REQUEST_GRACE};

/// `app.language`: uses a language's tag or [`i18n::SYSTEM`] at once. Saving it is the Settings page's
/// part, and so is showing the choice: nothing is made again when the texts stay the same.
pub const LANGUAGE_ACTION: &str = "language";

/// The command-line flag (parsed here; `cli.rs` does not know it).
pub const BACKGROUND_FLAG: &str = "--background";
/// Its help line, in the layout of `cli::USAGE` and like that always in English.
const BACKGROUND_OPTION: &str =
    verbatim!("  --background             Start hidden, with only the tray icon (top bar menu)");

/// How long a hidden app waits for a tray host before it shows its window instead.
const HOST_GRACE: Duration = Duration::from_secs(10);
/// The mode notification stands in for a 1.5 s OSD and is withdrawn after this long
/// (a little longer: the shell first slides the banner in).
const MODE_NOTIFICATION_LIFETIME: Duration = Duration::from_secs(2);
/// A mode picked in the tray that did not take effect has more to read.
const FAILURE_NOTIFICATION_LIFETIME: Duration = Duration::from_secs(6);
/// Temperatures, fan speeds and the tooltip reach the shell at most this often (each update is
/// a D-Bus signal to the shell, all day long with "Start at login"). The menu still shows the
/// newest readings when it opens.
const SENSOR_PUSH_INTERVAL: Duration = Duration::from_secs(5);
/// After a mode picked in the tray left `pending`, how long to wait for the daemon's state
/// before calling it failed.
const FAILURE_CHECK_DELAY: Duration = Duration::from_secs(2);
/// How long quitting waits for the service and for apps that open again (a change of the thermal
/// mode alone took 2.3 s on the 82RG).
const QUIT_WAIT: Duration = Duration::from_secs(5);
const QUIT_POLL: Duration = Duration::from_millis(50);
const NOTIFICATION_ID: &str = "thermal-mode";
/// Hybrid-Auto on battery: not withdrawn after a while, but when it no longer holds.
const GPU_NOTIFICATION_ID: &str = "gpu-auto";
/// The charging mode after a start: never withdrawn.
const CHARGING_NOTIFICATION_ID: &str = "charging-mode";
/// Plain Hybrid on battery: withdrawn when it no longer holds.
const AWAKE_NOTIFICATION_ID: &str = "gpu-awake";
/// The NVIDIA GPU's power management is off: once, never withdrawn.
const SLEEP_OFF_NOTIFICATION_ID: &str = "gpu-sleep-off";
/// `app.show-graphics`: the window on the Graphics page.
const SHOW_GRAPHICS_ACTION: &str = "show-graphics";
/// `app.use-hybrid-auto`: the same, switching from Hybrid to Hybrid-Auto where that can be done now.
const USE_AUTO_ACTION: &str = "use-hybrid-auto";

/// Splits `--background` off the command line.
pub fn take_background_flag(args: impl IntoIterator<Item = String>) -> (bool, Vec<String>) {
    let mut background = false;
    let rest = args
        .into_iter()
        .filter(|a| {
            let hit = a == BACKGROUND_FLAG;
            background |= hit;
            !hit
        })
        .collect();
    (background, rest)
}

/// `cli::USAGE` with the `--background` line added before `-h, --help`.
pub fn usage(base: &str) -> String {
    match base.find("  -h, --help") {
        Some(i) => format!("{}{}\n{}", &base[..i], BACKGROUND_OPTION, &base[i..]),
        None => format!("{base}\n\n{BACKGROUND_OPTION}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Host {
    /// The tray thread has not reported yet.
    Unknown,
    Available,
    Unavailable,
}

pub struct Background {
    /// Handle for timeouts and signal handlers.
    me: Weak<Self>,
    app: glib::WeakRef<adw::Application>,
    ctrl: Controller,
    place: Place,
    window: RefCell<Option<adw::ApplicationWindow>>,
    view: RefCell<Option<Rc<MainView>>>,
    /// Keeps the app alive while it runs with no window at all (`--background`).
    hold: RefCell<Option<gio::ApplicationHoldGuard>>,
    tray: RefCell<Option<mpsc::Sender<ToTray>>>,
    /// Counts tray threads, so events of one that was stopped are ignored.
    tray_generation: Cell<u64>,
    host: Cell<Host>,
    /// The view the tray thread has, and when it got it.
    last_view: RefCell<Option<TrayView>>,
    sensors_sent: Cell<Option<Instant>>,
    /// Newest sensor lines, read by the tray thread when the menu opens.
    latest_sensors: LatestSensors,
    /// Sends readings held back by [`SENSOR_PUSH_INTERVAL`].
    sensor_push: RefCell<Option<glib::SourceId>>,
    dots: RefCell<ModeDots>,
    watch: RefCell<ModeWatch>,
    auto_watch: RefCell<AutoWatch>,
    awake_watch: RefCell<AwakeWatch>,
    restore_watch: RefCell<RestoreWatch>,
    prefs: TrayPrefs,
    /// A mode picked in the tray menu, until the daemon has answered.
    tray_request: Cell<Option<ThermalMode>>,
    /// The same pick, until its change shows up (it is confirmed with a notification).
    tray_pick: Cell<Option<(ThermalMode, Instant)>>,
    withdraw: RefCell<Option<glib::SourceId>>,
    grace: RefCell<Option<glib::SourceId>>,
    quitting: Cell<bool>,
    /// New versions and "What's new" (not in the demo).
    updates: Option<Rc<updates::Updates>>,
}

impl Background {
    /// Takes over after the controller exists. `hidden`: start with the tray only.
    pub fn start(app: &adw::Application, ctrl: Controller, place: Place, hidden: bool) -> Rc<Self> {
        let demo = ctrl.with_model(|m| m.demo);
        let prefs = if demo {
            TrayPrefs::fixed()
        } else {
            TrayPrefs::follow_settings()
        };
        // Before the window: its Settings page follows the action.
        let updates = (!demo).then(|| updates::Updates::start(app));
        let bg = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            app: app.downgrade(),
            ctrl,
            place,
            window: RefCell::default(),
            view: RefCell::default(),
            hold: RefCell::default(),
            tray: RefCell::default(),
            tray_generation: Cell::default(),
            host: Cell::new(Host::Unknown),
            last_view: RefCell::default(),
            sensors_sent: Cell::default(),
            latest_sensors: LatestSensors::default(),
            sensor_push: RefCell::default(),
            dots: RefCell::new(Arc::new(icons::menu_dots(style::palette()))),
            watch: RefCell::default(),
            auto_watch: RefCell::default(),
            awake_watch: RefCell::default(),
            restore_watch: RefCell::default(),
            prefs,
            tray_request: Cell::default(),
            tray_pick: Cell::default(),
            withdraw: RefCell::default(),
            grace: RefCell::default(),
            quitting: Cell::default(),
            updates,
        });
        if hidden {
            bg.hold.replace(Some(app.hold()));
        } else if let Some(window) = bg.window() {
            // Wait briefly for the service's first answer so the "not running" banner is part
            // of the first frame rather than pushing the page down after it appeared.
            bg.ctrl
                .on_service_known(Duration::from_millis(500), move || window.present());
        }
        bg.subscribe();
        bg.load_restore_told();
        bg.load_sleep_off_told();
        let quit = gio::SimpleAction::new("quit", None);
        let weak = bg.me.clone();
        quit.connect_activate(move |_, _| {
            if let Some(bg) = weak.upgrade() {
                bg.quit();
            }
        });
        app.add_action(&quit);
        // Alt+1 … Alt+9 and Ctrl+, (`shortcuts`).
        let page = gio::SimpleAction::new(shortcuts::PAGE_ACTION, Some(glib::VariantTy::STRING));
        let weak = bg.me.clone();
        page.connect_activate(move |_, id| {
            let page = id.and_then(|id| id.str()).and_then(PageId::from_id);
            if let (Some(bg), Some(page)) = (weak.upgrade(), page) {
                bg.show_page(page);
            }
        });
        app.add_action(&page);
        let list = gio::SimpleAction::new(shortcuts::DIALOG_ACTION, None);
        let weak = bg.me.clone();
        list.connect_activate(move |_, _| {
            if let Some(bg) = weak.upgrade() {
                bg.show_shortcuts();
            }
        });
        app.add_action(&list);
        shortcuts::install(app);
        // The notification that the NVIDIA GPU stays awake: its click and its button.
        let show = gio::SimpleAction::new(SHOW_GRAPHICS_ACTION, None);
        let weak = bg.me.clone();
        show.connect_activate(move |_, _| {
            if let Some(bg) = weak.upgrade() {
                bg.show_page(PageId::Graphics);
            }
        });
        app.add_action(&show);
        let use_auto = gio::SimpleAction::new(USE_AUTO_ACTION, None);
        let weak = bg.me.clone();
        use_auto.connect_activate(move |_, _| {
            if let Some(bg) = weak.upgrade() {
                bg.show_page(PageId::Graphics);
                // Asked again: the notification may be older than a change since.
                if bg.ctrl.with_model(graphics::can_use_auto) {
                    bg.ctrl.send(Command::SetGpuMode(GpuMode::Auto));
                }
            }
        });
        app.add_action(&use_auto);
        let language = gio::SimpleAction::new(LANGUAGE_ACTION, Some(glib::VariantTy::STRING));
        let weak = bg.me.clone();
        language.connect_activate(move |_, choice| {
            if let (Some(bg), Some(choice)) = (weak.upgrade(), choice.and_then(|c| c.str())) {
                let before = i18n::language().tag;
                i18n::choose(choice);
                if i18n::language().tag != before {
                    bg.translate();
                }
            }
        });
        app.add_action(&language);
        // Menu dots follow the light/dark style of the shell's menus.
        let weak = bg.me.clone();
        adw::StyleManager::default().connect_dark_notify(move |_| {
            if let Some(bg) = weak.upgrade() {
                bg.dots
                    .replace(Arc::new(icons::menu_dots(style::palette())));
                let view = bg.view_of_model();
                bg.push_view(view);
            }
        });
        // The icon as the Settings switch says, once it is known (the first read takes a few
        // milliseconds; until then a hidden start is held by `hold`).
        let weak = bg.me.clone();
        bg.prefs.connect_show_tray(move |on| {
            if let Some(bg) = weak.upgrade() {
                bg.set_tray_wanted(on);
                // The switches are known now: a restore that waited for them.
                bg.ctrl.with_model(|m| bg.tell_restore(m));
            }
        });
        bg
    }

    /// Shows the window, building it on first use.
    pub fn present(&self, token: Option<&str>) {
        if self.quitting.replace(false) {
            games::set_quitting(false);
        }
        if let Some(window) = self.window() {
            if let Some(token) = token {
                window.set_startup_id(token);
            }
            window.present();
        }
    }

    /// Shows the window on `page`.
    fn show_page(&self, page: PageId) {
        self.present(None);
        let view = self.view.borrow().clone();
        if let Some(view) = view {
            view.show(Place::Page(page));
        }
    }

    /// The list of keyboard shortcuts, over the window.
    fn show_shortcuts(&self) {
        let view = self.view.borrow().clone();
        if let Some(view) = view.filter(|_| self.window_visible()) {
            shortcuts::present(&view.root);
        }
    }

    fn window(&self) -> Option<adw::ApplicationWindow> {
        if let Some(window) = self.window.borrow().as_ref() {
            return Some(window.clone());
        }
        let app = self.app.upgrade()?;
        let (window, view) = window::build(&app, &self.ctrl, self.place);
        self.view.replace(Some(view));
        let weak = self.me.clone();
        window.connect_close_request(move |window| {
            if let Some(bg) = weak.upgrade() {
                window.set_hide_on_close(bg.stays_open());
                // Hidden by the user: not brought back for want of an icon.
                if let Some(id) = bg.grace.take() {
                    id.remove();
                }
            }
            glib::Propagation::Proceed
        });
        self.window.replace(Some(window.clone()));
        if let Some(updates) = &self.updates {
            updates.attach(&window);
        }
        // From here on the window keeps the application alive (hidden or not).
        self.hold.take();
        Some(window)
    }

    /// Puts the window and the tray menu into the app's language.
    fn translate(&self) {
        let window = self.window.borrow().clone();
        let old = self.view.take();
        if let (Some(window), Some(old)) = (window, old) {
            let new = window::translate(&window, &self.ctrl, &old);
            self.view.replace(Some(new));
        }
        self.ctrl.notify();
    }

    /// Closing the window hides it instead of quitting: the icon brings it back, or macros or game
    /// actions need the app and starting it again does.
    fn stays_open(&self) -> bool {
        let needed = || macros::needs_app() || games::needs_app();
        // Demo macros and games are only pictures.
        self.host.get() == Host::Available || (!self.ctrl.with_model(|m| m.demo) && needed())
    }

    fn window_visible(&self) -> bool {
        self.window
            .borrow()
            .as_ref()
            .is_some_and(|w| w.is_visible())
    }

    fn window_focused(&self) -> bool {
        self.window
            .borrow()
            .as_ref()
            .is_some_and(|w| w.is_visible() && w.is_active())
    }

    fn set_tray_wanted(&self, on: bool) {
        let running = self.tray.borrow().is_some();
        if on && !running {
            self.start_tray();
        } else if !on {
            if let Some(tx) = self.tray.take() {
                let _ = tx.send(ToTray::Shutdown);
            }
            // Whatever the stopped thread still reports is ignored.
            self.tray_generation.set(self.tray_generation.get() + 1);
            self.last_view.take();
            if let Some(id) = self.sensor_push.take() {
                id.remove();
            }
            self.set_host(false);
            // Started hidden (`--background`) with the icon switched off: show the window now
            // rather than after the wait for a tray host. A window that exists is shown by its
            // own start-up, or after that wait if it was hidden.
            if self.hold.borrow().is_some() {
                self.present(None);
            }
        }
    }

    fn start_tray(&self) {
        let generation = self.tray_generation.get() + 1;
        self.tray_generation.set(generation);
        let (events, mut rx) = futures_channel::mpsc::unbounded();
        let view = self.view_of_model();
        if let Ok(mut latest) = self.latest_sensors.lock() {
            *latest = view.sensors.clone();
        }
        match sni::spawn(view.clone(), self.latest_sensors.clone(), events) {
            Ok(tx) => {
                self.tray.replace(Some(tx));
                self.last_view.replace(Some(view));
                self.sensors_sent.set(Some(Instant::now()));
            }
            Err(e) => {
                tracing::warn!("cannot start the tray thread: {e}");
                self.set_host(false);
                return;
            }
        }
        let weak = self.me.clone();
        glib::spawn_future_local(async move {
            while let Some(event) = rx.next().await {
                let Some(bg) = weak.upgrade() else { break };
                if bg.tray_generation.get() != generation {
                    break;
                }
                bg.on_tray_event(event);
            }
        });
    }

    fn on_tray_event(&self, event: FromTray) {
        match event {
            FromTray::SetMode(mode) => self.set_mode(mode),
            FromTray::Open(token) => self.present(token.as_deref()),
            FromTray::Quit => self.quit(),
            FromTray::Available(ok) => self.set_host(ok),
            FromTray::Failed(e) => {
                tracing::warn!("tray icon unavailable: {e}");
                self.tray.take();
                self.set_host(false);
                if !self.window_visible() {
                    self.present(None);
                }
            }
        }
    }

    fn set_host(&self, available: bool) {
        let host = if available {
            Host::Available
        } else {
            Host::Unavailable
        };
        self.host.set(host);
        if let Some(id) = self.grace.take() {
            id.remove();
        }
        if !available && !self.window_visible() {
            let weak = self.me.clone();
            let id = glib::timeout_add_local_once(HOST_GRACE, move || {
                let Some(bg) = weak.upgrade() else { return };
                bg.grace.take();
                if bg.host.get() != Host::Available && !bg.window_visible() {
                    bg.present(None);
                }
            });
            self.grace.replace(Some(id));
        }
    }

    /// Quits once what was done for a game is undone: nobody else does it later.
    fn quit(&self) {
        if self.quitting.replace(true) {
            return;
        }
        // Nothing shows the window again but the user.
        if let Some(id) = self.grace.take() {
            id.remove();
        }
        let window = self.window.borrow().clone();
        if let Some(window) = window {
            window.set_visible(false);
        }
        games::set_quitting(true);
        let weak = self.me.clone();
        glib::spawn_future_local(async move {
            let started = Instant::now();
            loop {
                let Some(bg) = weak.upgrade().filter(|bg| bg.quitting.get()) else {
                    return;
                };
                if bg.settled() || started.elapsed() >= QUIT_WAIT {
                    return bg.end();
                }
                drop(bg);
                glib::timeout_future(QUIT_POLL).await;
            }
        });
    }

    /// The service has answered everything, and no game needs the app. (A demo may show an answer
    /// that never comes.)
    fn settled(&self) -> bool {
        self.ctrl.with_model(|m| m.demo || m.pending.is_empty()) && games::settled()
    }

    fn end(&self) {
        if let Some(tx) = self.tray.take() {
            let _ = tx.send(ToTray::Shutdown);
        }
        self.hold.take();
        if let Some(app) = self.app.upgrade() {
            app.withdraw_notification(NOTIFICATION_ID);
            app.withdraw_notification(GPU_NOTIFICATION_ID);
            app.withdraw_notification(AWAKE_NOTIFICATION_ID);
            app.quit();
        }
    }

    fn set_mode(&self, mode: ThermalMode) {
        let allowed = self.ctrl.with_model(|m| {
            (mode != ThermalMode::Custom || (m.custom_adapter_ok() && m.custom_held().is_none()))
                && m.can_change()
                && m.thermal_mode_selectable(mode)
                && m.thermal_mode() != Some(mode)
        });
        if !allowed {
            return;
        }
        // Noted before sending: demo setters apply (and notify) inside `send`.
        let now = Instant::now();
        self.watch.borrow_mut().note_request(mode, now);
        self.tray_pick.set(Some((mode, now)));
        self.tray_request.set(Some(mode));
        self.ctrl.send(Command::SetThermalMode(mode));
    }

    /// Whether `mode` was picked in the tray menu lately; forgets the pick once it is used.
    fn take_tray_pick(&self, mode: ThermalMode, now: Instant) -> bool {
        match self.tray_pick.get() {
            Some((_, at)) if now.saturating_duration_since(at) > OWN_REQUEST_GRACE => {
                self.tray_pick.set(None);
                false
            }
            Some((picked, _)) if picked == mode => {
                self.tray_pick.set(None);
                true
            }
            _ => false,
        }
    }

    fn subscribe(&self) {
        let weak = self.me.clone();
        self.ctrl.follow(move |m| {
            if let Some(bg) = weak.upgrade() {
                bg.on_model(m);
            }
        });
    }

    fn view_of_model(&self) -> TrayView {
        let dots = self.dots.borrow().clone();
        self.ctrl.with_model(|m| TrayView::from_model(m, dots))
    }

    /// Hands the view to the tray thread when the shell has to see it: at once when anything
    /// but the sensor lines changed (mode, power source, service, theme), otherwise at most
    /// every [`SENSOR_PUSH_INTERVAL`], with a timer sending the readings held back. The newest
    /// readings always wait in `latest_sensors` for the menu to open.
    fn push_view(&self, view: TrayView) {
        if self.tray.borrow().is_none() {
            return;
        }
        if let Ok(mut latest) = self.latest_sensors.lock()
            && *latest != view.sensors
        {
            *latest = view.sensors.clone();
        }
        let urgent = match self.last_view.borrow().as_ref() {
            Some(last) if *last == view => return,
            Some(last) => !last.same_apart_from_sensors(&view),
            None => true,
        };
        if !urgent {
            let since = self.sensors_sent.get().map(|at| at.elapsed());
            if let Some(since) = since.filter(|s| *s < SENSOR_PUSH_INTERVAL) {
                self.schedule_sensor_push(SENSOR_PUSH_INTERVAL - since);
                return;
            }
        }
        self.send_view(view);
    }

    fn send_view(&self, view: TrayView) {
        let sent = self
            .tray
            .borrow()
            .as_ref()
            .is_some_and(|tx| tx.send(ToTray::View(Box::new(view.clone()))).is_ok());
        if sent {
            self.last_view.replace(Some(view));
            self.sensors_sent.set(Some(Instant::now()));
            if let Some(id) = self.sensor_push.take() {
                id.remove();
            }
        }
    }

    fn schedule_sensor_push(&self, delay: Duration) {
        if self.sensor_push.borrow().is_some() {
            return;
        }
        let weak = self.me.clone();
        let id = glib::timeout_add_local_once(delay, move || {
            let Some(bg) = weak.upgrade() else { return };
            bg.sensor_push.take();
            let view = bg.view_of_model();
            if bg.last_view.borrow().as_ref() != Some(&view) {
                bg.send_view(view);
            }
        });
        self.sensor_push.replace(Some(id));
    }

    /// Runs on every model change. Must not change the model (it may be borrowed).
    fn on_model(&self, m: &UiModel) {
        self.push_view(TrayView::from_model(m, self.dots.borrow().clone()));

        let pending: Vec<ThermalMode> = m
            .pending
            .iter()
            .filter_map(|c| match c {
                Command::SetThermalMode(mode) => Some(*mode),
                _ => None,
            })
            .collect();
        let now = Instant::now();
        let change = self
            .watch
            .borrow_mut()
            .observe(m.settings.thermal_mode, &pending, now);
        let to_announce = match change {
            // Demo setters apply at once, without `pending`, and demo data never changes on its
            // own: a change there is always the user's.
            Some(Change::Outside(mode)) => (!m.demo).then_some(mode),
            // The user's own change is confirmed only when it was picked in the tray menu.
            Some(Change::Own(mode)) => self.take_tray_pick(mode, now).then_some(mode),
            None => None,
        };
        if let Some(mode) = to_announce
            && self.prefs.notify()
            && !self.window_focused()
        {
            self.announce(mode);
        }

        if let Some(requested) = self.tray_request.get()
            && !pending.contains(&requested)
        {
            self.tray_request.set(None);
            self.check_tray_request(requested);
        }

        // Demo data never changes on its own, and its programs do not exist.
        if !m.demo {
            self.tell_restore(m);
            let auto = graphics::auto_now(m);
            let notice =
                self.auto_watch
                    .borrow_mut()
                    .observe(auto.as_ref(), m.power.ac_online, now);
            match notice {
                Some(Notice::StillInUse(programs)) => self.announce_still_in_use(programs),
                Some(Notice::NotWorking) => self.send_gpu_notification(
                    strings::AUTO_NOT_WORKING_TITLE(),
                    strings::AUTO_NOT_WORKING_BODY(),
                ),
                Some(Notice::Withdraw) => {
                    if let Some(app) = self.app.upgrade() {
                        app.withdraw_notification(GPU_NOTIFICATION_ID);
                    }
                }
                None => {}
            }
            let notice = self.awake_watch.borrow_mut().observe(
                graphics::awake_now(m),
                m.power.ac_online,
                self.prefs.gpu_awake(),
            );
            match notice {
                Some(gpu_awake::Notice::Awake) => self.announce_awake(),
                Some(gpu_awake::Notice::SleepOff) => self.explain_sleep_off(),
                Some(gpu_awake::Notice::Withdraw) => {
                    if let Some(app) = self.app.upgrade() {
                        app.withdraw_notification(AWAKE_NOTIFICATION_ID);
                    }
                }
                None => {}
            }
        }
    }

    /// Reads whether the GPU's power management was explained before (a worker thread). The demo
    /// explains nothing.
    fn load_sleep_off_told(&self) {
        if self.ctrl.with_model(|m| m.demo) {
            return;
        }
        let weak = self.me.clone();
        glib::spawn_future_local(async move {
            let told = gio::spawn_blocking(pages::settings::store::sleep_off_told).await;
            if let Some(bg) = weak.upgrade() {
                // Unreadable: as told, rather than at every start. Used with the next model update.
                bg.awake_watch.borrow_mut().loaded(told.unwrap_or(true));
            }
        });
    }

    /// The NVIDIA GPU stays awake on battery in plain Hybrid: names the user's programs that use it,
    /// as the Graphics page does. Looking for them reads procfs, so on a worker thread.
    fn announce_awake(&self) {
        let weak = self.me.clone();
        let own_pid = std::process::id();
        glib::spawn_future_local(async move {
            let apps = gio::spawn_blocking(move || {
                let apps = graphics::user_apps(own_pid);
                let names = graphics::closable(&apps).into_iter().map(str::to_owned);
                names.collect::<Vec<String>>()
            })
            .await;
            let (Some(bg), Ok(names)) = (weak.upgrade(), apps) else {
                return;
            };
            if !bg.awake_watch.borrow().still_awake() {
                return;
            }
            let Some(app) = bg.app.upgrade() else {
                return;
            };
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let body = match names.as_slice() {
                [] => graphics::APPS_NONE_ACTIVE().to_owned(),
                names => graphics::programs_using_it(names),
            };
            let n = gio::Notification::new(strings::GPU_AWAKE_TITLE());
            n.set_body(Some(&body));
            n.set_default_action(&format!("app.{SHOW_GRAPHICS_ACTION}"));
            if bg.ctrl.with_model(graphics::can_use_auto) {
                n.add_button(graphics::USE_AUTO(), &format!("app.{USE_AUTO_ACTION}"));
            }
            app.send_notification(Some(AWAKE_NOTIFICATION_ID), &n);
        });
    }

    /// The NVIDIA GPU's power management is off, so it never sleeps: said once, and remembered on
    /// disk so that it is not said again.
    fn explain_sleep_off(&self) {
        if let Some(app) = self.app.upgrade() {
            let n = gio::Notification::new(strings::GPU_SLEEP_OFF_TITLE());
            n.set_body(Some(strings::GPU_SLEEP_OFF_BODY()));
            n.set_default_action(&format!("app.{SHOW_GRAPHICS_ACTION}"));
            app.send_notification(Some(SLEEP_OFF_NOTIFICATION_ID), &n);
        }
        gio::spawn_blocking(|| {
            if let Err(e) = pages::settings::store::set_sleep_off_told() {
                tracing::warn!("cannot remember the GPU power-management notification: {e}");
            }
        });
    }

    /// Reads which charging-mode restore was told before (a worker thread), then tells one that
    /// was not ([`charging`]). The demo has none.
    fn load_restore_told(&self) {
        if self.ctrl.with_model(|m| m.demo) {
            return;
        }
        let weak = self.me.clone();
        glib::spawn_future_local(async move {
            let told = gio::spawn_blocking(pages::settings::store::restore_told).await;
            let Some(bg) = weak.upgrade() else { return };
            bg.restore_watch
                .borrow_mut()
                .loaded(told.unwrap_or_default());
            bg.ctrl.with_model(|m| bg.tell_restore(m));
        });
    }

    /// The service set the charging mode back after this boot's start, or could not: told once,
    /// and remembered on disk so that the next start of the app does not tell it again. Not before
    /// the Settings switch that may keep it back is known; a failure is always told.
    fn tell_restore(&self, m: &UiModel) {
        if !self.prefs.loaded() {
            return;
        }
        let restore = m.settings.battery_mode_restore.as_ref();
        let Some(restore) = self.restore_watch.borrow_mut().observe(restore) else {
            return;
        };
        if charging::told_now(&restore, self.prefs.charging()) {
            self.announce_restore(&restore);
        }
        gio::spawn_blocking(move || {
            if let Err(e) = pages::settings::store::set_restore_told(restore.at_unix_s) {
                tracing::warn!("cannot remember the charging-mode notification: {e}");
            }
        });
    }

    fn announce_restore(&self, restore: &BatteryModeRestore) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let (title, body) = match restore.restored {
            true => (
                strings::charging_restored_title(restore.chosen),
                strings::charging_restored_body(restore.found),
            ),
            false => (
                strings::charging_not_restored_title(restore.chosen),
                strings::charging_not_restored_body(restore.found),
            ),
        };
        let n = gio::Notification::new(&title);
        n.set_body(Some(&body));
        // No default action: clicking activates the app, which shows the window.
        app.send_notification(Some(CHARGING_NOTIFICATION_ID), &n);
    }

    /// Names the programs like the Graphics page does; that reads files, so on a worker thread.
    fn announce_still_in_use(&self, programs: Vec<GpuAutoHolder>) {
        let weak = self.me.clone();
        glib::spawn_future_local(async move {
            let apps = gio::spawn_blocking(move || {
                let names = graphics::program_names(&programs);
                graphics::program_apps(&programs, &names)
            })
            .await;
            let (Some(bg), Ok(apps)) = (weak.upgrade(), apps) else {
                return;
            };
            if bg.auto_watch.borrow().still_in_use() {
                let names: Vec<&str> = apps.iter().map(|app| app.name.as_str()).collect();
                bg.send_gpu_notification(
                    strings::GPU_IN_USE_TITLE(),
                    &strings::gpu_in_use_body(&names),
                );
            }
        });
    }

    fn send_gpu_notification(&self, title: &str, body: &str) {
        if let Some(app) = self.app.upgrade() {
            let n = gio::Notification::new(title);
            n.set_body(Some(body));
            app.send_notification(Some(GPU_NOTIFICATION_ID), &n);
        }
    }

    /// The window shows failures as toasts; with the window hidden (or never built) a mode
    /// picked in the tray that did not take effect is reported as a notification.
    fn check_tray_request(&self, requested: ThermalMode) {
        let weak = self.me.clone();
        glib::timeout_add_local_once(FAILURE_CHECK_DELAY, move || {
            let Some(bg) = weak.upgrade() else { return };
            let current = bg.ctrl.with_model(|m| m.settings.thermal_mode);
            if current != Some(requested) && !bg.window_focused() {
                let n = gio::Notification::new(strings::change_failed_title(requested));
                n.set_body(Some(&strings::change_failed_body(current)));
                bg.send_notification(&n, FAILURE_NOTIFICATION_LIFETIME);
            }
        });
    }

    fn announce(&self, mode: ThermalMode) {
        let n = gio::Notification::new(strings::mode_changed_title(mode));
        n.set_body(Some(strings::mode_changed_body(mode)));
        n.set_icon(&icons::notification_icon(mode));
        // No default action: clicking activates the app, which shows the window.
        self.send_notification(&n, MODE_NOTIFICATION_LIFETIME);
    }

    /// Sends (replacing the previous one, whatever it was) and withdraws after `lifetime`.
    fn send_notification(&self, n: &gio::Notification, lifetime: Duration) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        app.send_notification(Some(NOTIFICATION_ID), n);
        if let Some(id) = self.withdraw.take() {
            id.remove();
        }
        let weak_app = app.downgrade();
        let weak = self.me.clone();
        let id = glib::timeout_add_local_once(lifetime, move || {
            if let Some(bg) = weak.upgrade() {
                bg.withdraw.take();
            }
            if let Some(app) = weak_app.upgrade() {
                app.withdraw_notification(NOTIFICATION_ID);
            }
        });
        self.withdraw.replace(Some(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_flag_is_split_off() {
        let (bg, rest) = take_background_flag(
            ["--demo", "--background", "--page", "battery"]
                .into_iter()
                .map(String::from),
        );
        assert!(bg);
        assert_eq!(rest, ["--demo", "--page", "battery"]);
        let (bg, _) = take_background_flag(["--demo".to_owned()]);
        assert!(!bg);
    }

    #[test]
    fn usage_lists_the_flag_before_help() {
        let text = usage("Options:\n  --demo   x\n  -h, --help   Show this help\n");
        let bg = text.find("--background").unwrap();
        assert!(bg < text.find("-h, --help").unwrap());
    }
}
