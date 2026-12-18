//! Settings page, built from the app's panels and rows (like the Battery page's "More options"):
//!
//! * **Appearance**: theme through the existing `app.color-scheme` action (saved in `gui.ini`),
//!   language through `app.language`, which makes the window's content again, this page included.
//! * **Start-up and notifications**: the top-bar (tray) icon ([`show_tray_icon`]; what closing the
//!   window does follows from it, see `crate::tray`), start at login (XDG autostart entry) and, while
//!   the icon is on, whether that start opens the window or only the icon ("Start hidden in the top
//!   bar", `--background`, on by default as before). Then the notifications, one switch per kind:
//!   thermal-mode changes ([`notify_mode_changes`]), the NVIDIA GPU awake on battery
//!   ([`notify_gpu_awake`], only on a laptop with one) and the charging mode set back after a start
//!   ([`notify_charging_restore`], where the service sets one back, `battery_mode_restore`; one that
//!   could not be set back is always told), all on by default. GNOME's own settings can still mute the whole app. Last, how
//!   often the sensors are read
//!   ([`sensor_refresh`] at start-up, `Controller::set_sensor_refresh` when it is changed here).
//!   And "Check for new versions", which shows and changes the answer to the question the app asks
//!   once (`app.check-new-versions`, see `crate::updates`); in the demo it changes nothing.
//! * **System service**: whether `legion-controld` runs, with "Start service".
//! * **About**: version, licence, source code, the unofficial / trademark notice, and "Keyboard
//!   shortcuts ›", which opens their list (`app.shortcuts`, Ctrl+?).
//!
//! Preferences live in `$XDG_CONFIG_HOME/legion-control/settings.json` ([`store`]). Every file
//! access (loading, saving, the autostart entry) runs on the GIO thread pool; the loaded values
//! are applied at the controller's next change notification, which the screenshot mode freezes
//! before it paints. The switches stay insensitive until then. With `--demo` nothing is read from
//! or written to disk.

mod autostart;
pub(crate) mod store;
mod strings;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use adw::prelude::*;
use gtk::{gio, glib};

use self::{
    store::{AppSettings, SENSOR_REFRESH_SECONDS},
    strings as s,
};
use super::{Navigate, PageId, page_box, scroller, title_block};
use crate::{
    data::{Command, Controller, ServiceStatus, Toast, ToastTone, UiModel},
    i18n::{self, LANGUAGES, verbatim},
    strings as shared,
    style::{self, ColorPreference, tokens},
    tray::LANGUAGE_ACTION,
    updates,
    widgets::{
        common::{Badge, BadgeTone, Type, app_logo, button, hbox, label, pointer, vbox, wrapping},
        flex::{CrossAlign, FlexWrap},
        icon::Icon,
        segmented::{SegOption, Segmented},
        toggle::Toggle,
    },
};

const THEMES: [ColorPreference; 3] = [
    ColorPreference::System,
    ColorPreference::Light,
    ColorPreference::Dark,
];
const COLOR_SCHEME_ACTION: &str = "color-scheme";
const ACTIONS: &str = "settings";
/// Action of the page that puts the focus on the list of languages.
pub const FOCUS_LANGUAGE: &str = "settings.focus-language";

pub fn build(ctrl: &Controller, _navigate: Navigate) -> (gtk::ScrolledWindow, gtk::Box) {
    let page = page_box();
    page.append(&title_block(PageId::Settings));
    let view = SettingsPage::new(ctrl, &page);
    let v = view.clone();
    ctrl.subscribe(move |m| v.update(m));
    view.start(ctrl);
    let root = scroller(&page);
    let focus = gio::SimpleAction::new("focus-language", None);
    let weak = Rc::downgrade(&view);
    focus.connect_activate(move |_, _| {
        if let Some(v) = weak.upgrade() {
            v.focus_language.set(true);
            v.take_focus();
        }
    });
    let group = gio::SimpleActionGroup::new();
    group.add_action(&focus);
    root.insert_action_group(ACTIONS, Some(&group));
    (root, page)
}

/// Whether the user wants a notification when the thermal mode changes outside the app (read by
/// the tray module). Defaults to on.
///
/// Reads `settings.json`: blocks on the filesystem, so call it from a worker thread.
pub fn notify_mode_changes() -> bool {
    store::load().notify_mode_change
}

/// Whether the user wants a notification when the NVIDIA GPU stays awake on battery in plain Hybrid
/// (read by the tray module). Defaults to on.
///
/// Reads `settings.json`: blocks on the filesystem, so call it from a worker thread.
pub fn notify_gpu_awake() -> bool {
    store::load().notify_gpu_awake
}

/// Whether the user wants a notification when the service set the charging mode back after a start
/// (read by the tray module). Defaults to on.
///
/// Reads `settings.json`: blocks on the filesystem, so call it from a worker thread.
pub fn notify_charging_restore() -> bool {
    store::load().notify_charging_restore
}

/// Whether the user wants the tray icon in the top bar, and closing the window to hide it there.
/// Defaults to on. For the tray module, to use like [`notify_mode_changes`] (read on a worker
/// thread at start-up and again when `settings.json` changes).
///
/// Reads `settings.json`: blocks on the filesystem, so call it from a worker thread.
pub fn show_tray_icon() -> bool {
    store::load().show_tray_icon
}

/// The language to start with, for [`i18n::start`].
///
/// Reads `settings.json`: blocks on the filesystem, so call it before the main loop runs.
pub fn language() -> String {
    store::load().language
}

/// How often the sensors are read, for the sampler's start.
///
/// Reads `settings.json`: blocks on the filesystem, so call it from a worker thread.
pub fn sensor_refresh() -> Duration {
    Duration::from_secs(store::load().sensor_refresh_seconds)
}

/// What the initial read found (applied at the next model notification).
struct Loaded {
    settings: AppSettings,
    /// The autostart entry is the source of truth (other tools can remove or disable it).
    start_at_login: bool,
}

struct SettingsPage {
    demo: bool,
    settings: RefCell<AppSettings>,
    /// The saved values have been applied; the switches only work from then on.
    loaded: Cell<bool>,
    pending: RefCell<Option<Loaded>>,
    theme: Segmented,
    language: gtk::DropDown,
    /// The list of languages wants the focus.
    focus_language: Cell<bool>,
    tray: Toggle,
    tray_caption: gtk::Label,
    login: Toggle,
    login_caption: gtk::Label,
    /// An autostart write is running.
    login_busy: Cell<bool>,
    /// "Start hidden in the top bar": only while the icon is on.
    hidden_row: gtk::Box,
    hidden: Toggle,
    hidden_caption: gtk::Label,
    notify: Toggle,
    notify_caption: gtk::Label,
    /// Its row: only on a laptop with an NVIDIA GPU.
    gpu_awake_row: gtk::Box,
    gpu_awake: Toggle,
    gpu_awake_caption: gtk::Label,
    /// Its row: only where the service sets a charging mode back.
    charging_row: gtk::Box,
    charging: Toggle,
    charging_caption: gtk::Label,
    refresh: Segmented,
    refresh_caption: gtk::Label,
    /// "Check for new versions": it follows `app.check-new-versions`.
    versions: Toggle,
    service_badge: Badge,
    service_start: gtk::Button,
}

impl SettingsPage {
    fn new(ctrl: &Controller, page: &gtk::Box) -> Rc<Self> {
        let demo = ctrl.with_model(|m| m.demo);
        let settings = AppSettings::default();

        // ---- Appearance ----
        let (appearance, list) = panel(s::APPEARANCE());
        let theme = Segmented::new(
            [s::THEME_SYSTEM(), s::THEME_LIGHT(), s::THEME_DARK()]
                .into_iter()
                .map(SegOption::text)
                .collect(),
            96,
        );
        let (row, _) = seg_row(s::THEME(), s::THEME_SUB(), theme.widget().upcast_ref());
        list.append(&row);
        let names: Vec<&str> = std::iter::once(s::LANGUAGE_SYSTEM())
            .chain(LANGUAGES.iter().map(|l| l.name))
            .collect();
        let language = gtk::DropDown::from_strings(&names);
        language.add_css_class("sel");
        pointer(&language);
        let (row, title) = end_row(s::LANGUAGE(), s::LANGUAGE_SUB(), language.upcast_ref());
        language.update_relation(&[gtk::accessible::Relation::LabelledBy(&[title.upcast_ref()])]);
        list.append(&row);
        page.append(&appearance);

        // ---- Start-up and notifications ----
        let (startup, list) = panel(s::STARTUP());
        let (row, tray, tray_caption) = toggle_row(s::TRAY(), tray_sub(true));
        list.append(&row);
        let (row, login, login_caption) = toggle_row(s::START_AT_LOGIN(), login_sub(true));
        list.append(&row);
        let (hidden_row, hidden, hidden_caption) =
            toggle_row(s::START_HIDDEN(), s::START_HIDDEN_SUB());
        list.append(&hidden_row);
        let (row, notify, notify_caption) = toggle_row(s::NOTIFY(), s::NOTIFY_SUB());
        list.append(&row);
        let (gpu_awake_row, gpu_awake, gpu_awake_caption) =
            toggle_row(s::NOTIFY_GPU_AWAKE(), s::NOTIFY_GPU_AWAKE_SUB());
        list.append(&gpu_awake_row);
        let (charging_row, charging, charging_caption) =
            toggle_row(s::NOTIFY_CHARGING(), s::NOTIFY_CHARGING_SUB());
        list.append(&charging_row);
        let refresh = Segmented::new(
            SENSOR_REFRESH_SECONDS
                .into_iter()
                .map(|n| SegOption::text(s::seconds(n)))
                .collect(),
            96,
        );
        let (row, refresh_caption) = seg_row(
            s::REFRESH(),
            s::REFRESH_SUB(),
            refresh.widget().upcast_ref(),
        );
        list.append(&row);
        let (row, versions, _) =
            toggle_row(updates::strings::SWITCH(), updates::strings::SWITCH_SUB());
        list.append(&row);
        page.append(&startup);

        // ---- System service ----
        let (service, list) = panel(s::SERVICE());
        // Wraps: side by side they would make every page wider than a narrow window.
        let end = FlexWrap::new(tokens::SPACE_3).align(CrossAlign::Center);
        end.set_valign(gtk::Align::Center);
        let service_badge = Badge::with_dot("");
        end.push(&service_badge.root);
        let service_start = button(s::SERVICE_START(), &[]);
        let c = ctrl.clone();
        service_start.connect_clicked(move |_| c.send(Command::Reconnect));
        end.push(&service_start);
        let (row, _) = end_row(s::SERVICE_ROW, s::SERVICE_SUB(), end.upcast_ref());
        list.append(&row);
        page.append(&service);

        // ---- About ----
        page.append(&about_panel(demo));

        let view = Rc::new(Self {
            demo,
            settings: RefCell::new(settings),
            loaded: Cell::new(false),
            pending: RefCell::default(),
            theme,
            language,
            focus_language: Cell::default(),
            tray,
            tray_caption,
            login,
            login_caption,
            login_busy: Cell::new(false),
            hidden_row,
            hidden,
            hidden_caption,
            notify,
            notify_caption,
            gpu_awake_row,
            gpu_awake,
            gpu_awake_caption,
            charging_row,
            charging,
            charging_caption,
            refresh,
            refresh_caption,
            versions,
            service_badge,
            service_start,
        });

        view.theme
            .set_selected(THEMES.iter().position(|&t| t == current_theme()));
        let demo_theme = demo;
        view.theme
            .connect_changed(move |i| set_theme(THEMES[i], demo_theme));
        if let Some(action) = color_scheme_action() {
            let weak = Rc::downgrade(&view);
            action.connect_notify_local(Some("state"), move |_, _| {
                if let Some(v) = weak.upgrade() {
                    v.theme
                        .set_selected(THEMES.iter().position(|&t| t == current_theme()));
                }
            });
        }

        let chosen = LANGUAGES.iter().position(|l| l.tag == i18n::choice());
        view.language
            .set_selected(chosen.map_or(0, |i| i as u32 + 1));
        let (weak, c) = (Rc::downgrade(&view), ctrl.clone());
        view.language.connect_selected_notify(move |list| {
            if let Some(v) = weak.upgrade() {
                let chosen = (list.selected() as usize).checked_sub(1);
                let choice = chosen.map_or(i18n::SYSTEM, |i| LANGUAGES[i].tag);
                glib::spawn_future_local(v.set_language(choice, c.clone()));
            }
        });

        let weak = Rc::downgrade(&view);
        view.tray.connect_user_toggled(move |_, on| {
            if let Some(v) = weak.upgrade() {
                v.set_show_tray(on);
            }
        });
        let weak = Rc::downgrade(&view);
        view.login.connect_user_toggled(move |_, on| {
            if let Some(v) = weak.upgrade() {
                glib::spawn_future_local(v.set_start_at_login(on));
            }
        });
        let weak = Rc::downgrade(&view);
        view.hidden.connect_user_toggled(move |_, on| {
            if let Some(v) = weak.upgrade() {
                v.set_start_hidden(on);
            }
        });
        let weak = Rc::downgrade(&view);
        view.notify.connect_user_toggled(move |_, on| {
            if let Some(v) = weak.upgrade() {
                v.settings.borrow_mut().notify_mode_change = on;
                v.persist(&v.notify_caption, s::NOTIFY_SUB());
            }
        });
        let weak = Rc::downgrade(&view);
        view.gpu_awake.connect_user_toggled(move |_, on| {
            if let Some(v) = weak.upgrade() {
                v.settings.borrow_mut().notify_gpu_awake = on;
                v.persist(&v.gpu_awake_caption, s::NOTIFY_GPU_AWAKE_SUB());
            }
        });
        let weak = Rc::downgrade(&view);
        view.charging.connect_user_toggled(move |_, on| {
            if let Some(v) = weak.upgrade() {
                v.settings.borrow_mut().notify_charging_restore = on;
                v.persist(&v.charging_caption, s::NOTIFY_CHARGING_SUB());
            }
        });
        view.follow_versions_action();
        let weak = Rc::downgrade(&view);
        let ctrl = ctrl.clone();
        view.refresh.connect_changed(move |i| {
            if let Some(v) = weak.upgrade() {
                let seconds = SENSOR_REFRESH_SECONDS[i];
                v.settings.borrow_mut().sensor_refresh_seconds = seconds;
                v.persist(&v.refresh_caption, s::REFRESH_SUB());
                ctrl.set_sensor_refresh(Duration::from_secs(seconds));
            }
        });
        view
    }

    /// "Check for new versions" shows the action's state, the stored answer (off while there is
    /// none), and moving it is the answer. Without the action (the demo, screenshots) it is only a
    /// picture.
    fn follow_versions_action(&self) {
        let Some(action) =
            gio::Application::default().and_then(|app| app.lookup_action(updates::ACTION))
        else {
            return;
        };
        let on = |action: &gio::Action| updates::answer_of(action) == Some(true);
        self.versions.set_active(on(&action));
        let toggle = self.versions.downgrade();
        action.connect_notify_local(Some("state"), move |action, _| {
            if let Some(toggle) = toggle.upgrade() {
                toggle.set_active(on(action));
            }
        });
        self.versions.connect_user_toggled(move |_, on| {
            action.activate(Some(&on.to_variant()));
        });
    }

    /// Demo: the defaults right away. Live: switches wait for the saved values, read off the
    /// main loop.
    fn start(self: &Rc<Self>, ctrl: &Controller) {
        if self.demo {
            self.apply_loaded(Loaded {
                settings: AppSettings::default(),
                start_at_login: false,
            });
            return;
        }
        self.set_sensitive(false);
        self.tray.set_active(true);
        let weak = Rc::downgrade(self);
        let ctrl = ctrl.clone();
        glib::spawn_future_local(async move {
            let (settings, start_at_login) =
                gio::spawn_blocking(|| (store::load(), autostart::is_enabled()))
                    .await
                    .unwrap_or_default();
            if let Some(v) = weak.upgrade() {
                v.pending.replace(Some(Loaded {
                    settings,
                    start_at_login,
                }));
                // Applied in `update`; a frozen (screenshot) controller ignores this.
                ctrl.notify();
            }
        });
    }

    fn set_sensitive(&self, sensitive: bool) {
        for t in [
            &self.tray,
            &self.login,
            &self.notify,
            &self.gpu_awake,
            &self.charging,
        ] {
            t.set_sensitive(sensitive);
        }
        self.hidden
            .set_sensitive(sensitive && self.settings.borrow().start_at_login);
        self.refresh.widget().set_sensitive(sensitive);
        self.language.set_sensitive(sensitive);
    }

    fn apply_loaded(&self, loaded: Loaded) {
        let mut settings = loaded.settings;
        settings.start_at_login = loaded.start_at_login;
        self.tray.set_active(settings.show_tray_icon);
        self.tray_caption
            .set_text(tray_sub(settings.show_tray_icon));
        self.login.set_active(settings.start_at_login);
        self.login_caption
            .set_text(login_sub(settings.background()));
        self.hidden.set_active(settings.start_hidden);
        self.hidden_row.set_visible(settings.show_tray_icon);
        self.notify.set_active(settings.notify_mode_change);
        self.gpu_awake.set_active(settings.notify_gpu_awake);
        self.charging.set_active(settings.notify_charging_restore);
        self.refresh.set_selected(
            SENSOR_REFRESH_SECONDS
                .iter()
                .position(|&n| n == settings.sensor_refresh_seconds),
        );
        self.settings.replace(settings);
        self.set_sensitive(true);
        self.loaded.set(true);
        self.take_focus();
    }

    fn take_focus(&self) {
        if self.loaded.get() && self.focus_language.take() {
            self.language.grab_focus();
        }
    }

    /// Saved first: the action makes this page again, and the new one reads the file.
    async fn set_language(self: Rc<Self>, choice: &'static str, ctrl: Controller) {
        self.settings.borrow_mut().language = choice.to_owned();
        let saved = self.save().await;
        if let Some(app) = gio::Application::default() {
            app.activate_action(LANGUAGE_ACTION, Some(&choice.to_variant()));
        }
        if let Err(e) = saved {
            ctrl.toast(Toast {
                tone: ToastTone::Negative,
                title: s::could_not_save(&e.to_string()),
                detail: Some(e.to_string()),
                undo: None,
            });
        }
    }

    /// The autostart entry starts with the icon only ([`AppSettings::background`]).
    fn background(&self) -> bool {
        self.settings.borrow().background()
    }

    fn set_show_tray(self: &Rc<Self>, on: bool) {
        let start_at_login = {
            let mut st = self.settings.borrow_mut();
            st.show_tray_icon = on;
            st.start_at_login
        };
        self.hidden_row.set_visible(on);
        self.tray_caption.remove_css_class("set-error");
        self.tray_caption.set_text(tray_sub(on));
        self.persist(&self.tray_caption, tray_sub(on));
        self.background_changed(start_at_login);
    }

    /// "Start hidden in the top bar".
    fn set_start_hidden(self: &Rc<Self>, on: bool) {
        let start_at_login = {
            let mut st = self.settings.borrow_mut();
            st.start_hidden = on;
            st.start_at_login
        };
        self.persist(&self.hidden_caption, s::START_HIDDEN_SUB());
        self.background_changed(start_at_login);
    }

    /// The icon or "Start hidden" changed: the caption of "Start at login", and the autostart
    /// entry, which starts with the icon only while both are on. A write already running picks
    /// the change up when it finishes.
    fn background_changed(self: &Rc<Self>, start_at_login: bool) {
        if !self.login_busy.get() {
            self.login_caption.remove_css_class("set-error");
            self.login_caption.set_text(login_sub(self.background()));
        }
        if start_at_login && !self.demo && !self.login_busy.get() {
            let v = self.clone();
            glib::spawn_future_local(async move {
                let _ = v.write_autostart(true).await;
            });
        }
    }

    async fn set_start_at_login(self: Rc<Self>, on: bool) {
        if self.demo {
            self.settings.borrow_mut().start_at_login = on;
            self.hidden.set_sensitive(on);
            return;
        }
        if self.clone().write_autostart(on).await.is_err() {
            self.login.set_active(!on);
            return;
        }
        self.settings.borrow_mut().start_at_login = on;
        self.hidden.set_sensitive(on);
        self.persist(&self.login_caption, login_sub(self.background()));
    }

    /// Writes (or removes) the autostart entry on the thread pool, with `--background` while the
    /// tray icon and "Start hidden in the top bar" are on, and shows a failure under the switch. The
    /// switches stay insensitive meanwhile, so writes never overlap.
    async fn write_autostart(self: Rc<Self>, enabled: bool) -> std::io::Result<()> {
        self.login_busy.set(true);
        self.login.set_sensitive(false);
        self.hidden.set_sensitive(false);
        let mut background = self.background();
        let result = loop {
            let r = gio::spawn_blocking(move || autostart::set_enabled(enabled, background))
                .await
                .unwrap_or_else(|_| {
                    Err(std::io::Error::other(verbatim!("the worker thread failed")))
                });
            // The icon or "Start hidden" was switched while writing: write again with the new flag.
            let now = self.background();
            if r.is_err() || !enabled || now == background {
                break r;
            }
            background = now;
        };
        self.login_busy.set(false);
        self.login.set_sensitive(true);
        // `set_start_at_login` sets it again once the switch above is saved.
        self.hidden
            .set_sensitive(self.settings.borrow().start_at_login);
        match &result {
            Ok(()) => {
                self.login_caption.set_text(login_sub(background));
                self.login_caption.remove_css_class("set-error");
            }
            Err(e) => {
                tracing::warn!("autostart: {e}");
                show_error(&self.login_caption, &s::could_not_save(&e.to_string()));
            }
        }
        result
    }

    /// Saves the JSON file on the thread pool (not in demo mode).
    fn save(&self) -> impl Future<Output = std::io::Result<()>> + use<> {
        let wanted = !self.demo && self.loaded.get();
        let state = wanted.then(|| (store::next_generation(), self.settings.borrow().clone()));
        async move {
            let Some((generation, settings)) = state else {
                return Ok(());
            };
            let result = gio::spawn_blocking(move || store::save_newest(generation, &settings))
                .await
                .unwrap_or_else(|_| {
                    Err(std::io::Error::other(verbatim!("the worker thread failed")))
                });
            if let Err(e) = &result {
                tracing::warn!("saving {}: {e}", store::path().display());
            }
            result
        }
    }

    /// [`Self::save`], with a failure under the row that caused it. The new value stays in effect for
    /// this session either way.
    fn persist(&self, caption: &gtk::Label, normal: &'static str) {
        let (save, caption) = (self.save(), caption.clone());
        glib::spawn_future_local(async move {
            match save.await {
                Ok(()) => {
                    caption.set_text(normal);
                    caption.remove_css_class("set-error");
                }
                Err(e) => show_error(&caption, &s::could_not_save(&e.to_string())),
            }
        });
    }

    fn update(&self, m: &UiModel) {
        if let Some(loaded) = self.pending.take() {
            self.apply_loaded(loaded);
        }
        // The warning reads an NVIDIA GPU's files alone (an AMD one has none of it).
        self.gpu_awake_row.set_visible(m.device.nvidia_dgpu);
        // Only where the service sets a charging mode back; unknown while it does not run.
        let running = matches!(m.service, ServiceStatus::Running { .. });
        self.charging_row.set_visible(
            !running || (m.caps.battery_mode_restore && !m.caps.battery_modes.is_empty()),
        );
        let (text, tone) = match &m.service {
            ServiceStatus::Running { version } => {
                (s::service_running(version.as_deref()), BadgeTone::Positive)
            }
            ServiceStatus::NotRunning { .. } => {
                (s::SERVICE_NOT_RUNNING().to_owned(), BadgeTone::Negative)
            }
            ServiceStatus::Starting => (s::SERVICE_STARTING().to_owned(), BadgeTone::Neutral),
            ServiceStatus::Connecting => (s::SERVICE_CONNECTING().to_owned(), BadgeTone::Neutral),
        };
        self.service_badge.set_text(&text);
        self.service_badge.set_tone(tone);
        let down = matches!(
            m.service,
            ServiceStatus::NotRunning { .. } | ServiceStatus::Starting
        );
        self.service_start.set_visible(down);
        self.service_start
            .set_sensitive(!matches!(m.service, ServiceStatus::Starting));
    }
}

/// What closing the window does, which is what the icon decides.
fn tray_sub(show_tray: bool) -> &'static str {
    if show_tray {
        s::TRAY_ON_SUB()
    } else {
        s::TRAY_OFF_SUB()
    }
}

/// "Start at login" caption: with the icon on and "Start hidden", the app starts in the background.
fn login_sub(background: bool) -> &'static str {
    if background {
        s::START_AT_LOGIN_BACKGROUND_SUB()
    } else {
        s::START_AT_LOGIN_SUB()
    }
}

fn show_error(caption: &gtk::Label, text: &str) {
    caption.set_text(text);
    caption.add_css_class("set-error");
}

// ---------------------------------------------------------------------------------------------
// Theme

fn color_scheme_action() -> Option<gio::Action> {
    gio::Application::default()?.lookup_action(COLOR_SCHEME_ACTION)
}

/// The action's state when the app installed it (normal runs); the style manager's scheme
/// otherwise (screenshots set the theme directly).
fn current_theme() -> ColorPreference {
    if let Some(pref) = color_scheme_action()
        .and_then(|a| a.state())
        .and_then(|v| v.str().and_then(ColorPreference::parse))
    {
        return pref;
    }
    match adw::StyleManager::default().color_scheme() {
        adw::ColorScheme::ForceDark | adw::ColorScheme::PreferDark => ColorPreference::Dark,
        adw::ColorScheme::ForceLight | adw::ColorScheme::PreferLight => ColorPreference::Light,
        _ => ColorPreference::System,
    }
}

fn set_theme(pref: ColorPreference, demo: bool) {
    match (demo, gio::Application::default()) {
        (false, Some(app)) if app.lookup_action(COLOR_SCHEME_ACTION).is_some() => {
            app.activate_action(COLOR_SCHEME_ACTION, Some(&pref.as_str().to_variant()));
        }
        // Demo data must not change the saved preference.
        _ => style::set_preference(pref),
    }
}

// ---------------------------------------------------------------------------------------------
// Rows

/// `.panel` with a title and a row list, like "More options" on the Battery page.
fn panel(title: &str) -> (gtk::Box, gtk::Box) {
    let p = vbox(tokens::SPACE_2);
    p.add_css_class("panel");
    let t = wrapping(title, Type::Title);
    t.set_accessible_role(gtk::AccessibleRole::Heading);
    p.append(&t);
    let list = vbox(0);
    list.add_css_class("set-list");
    p.append(&list);
    (p, list)
}

fn row_text(title: &str, caption: &str) -> (gtk::Box, gtk::Label, gtk::Label) {
    let col = vbox(0);
    let t = wrapping(title, Type::Label);
    col.append(&t);
    let c = wrapping(caption, Type::Caption);
    col.append(&c);
    (col, t, c)
}

fn toggle_row(title: &str, caption: &str) -> (gtk::Box, Toggle, gtk::Label) {
    let row = hbox(tokens::SPACE_4);
    row.add_css_class("set-row");
    let (text, t, c) = row_text(title, caption);
    text.set_hexpand(true);
    row.append(&text);
    let toggle = Toggle::default();
    toggle.update_relation(&[gtk::accessible::Relation::LabelledBy(&[t.upcast_ref()])]);
    row.append(&toggle);
    (row, toggle, c)
}

fn seg_row(title: &str, caption: &str, control: &gtk::Widget) -> (FlexWrap, gtk::Label) {
    let row = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
    row.add_css_class("set-row");
    let (text, _, caption) = row_text(title, caption);
    row.push_flex(&text, Some(160), 1.0);
    // Same basis as the dashboard's segmented rows (280 px + the track's 3 px padding).
    row.push_flex(control, Some(286), 1.0);
    (row, caption)
}

fn end_row(title: &str, caption: &str, end: &gtk::Widget) -> (FlexWrap, gtk::Label) {
    let row = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
    row.add_css_class("set-row");
    let (text, title, _) = row_text(title, caption);
    row.push_flex(&text, Some(200), 1.0);
    row.push(end);
    (row, title)
}

// ---------------------------------------------------------------------------------------------
// About

fn about_panel(demo: bool) -> gtk::Box {
    let (p, list) = panel(s::ABOUT());

    let head = hbox(tokens::SPACE_4);
    head.add_css_class("set-about-head");
    head.append(&app_logo(56));
    let names = vbox(2);
    names.set_valign(gtk::Align::Center);
    names.append(&label(shared::APP_NAME, Type::Heading));
    let version = label(&s::version_line(env!("CARGO_PKG_VERSION")), Type::Caption);
    version.add_css_class("numeric");
    names.append(&version);
    head.append(&names);
    list.append(&head);

    let notice = vbox(2);
    notice.add_css_class("set-row");
    notice.append(&wrapping(s::UNOFFICIAL(), Type::Label));
    notice.append(&wrapping(s::UNOFFICIAL_BODY(), Type::Caption));
    list.append(&notice);

    list.append(&value_row(
        s::LICENCE(),
        s::LICENCE_VALUE,
        Some(s::LICENCE_DETAIL()),
        None,
    ));

    // The address as text, and a button that opens it.
    let repo = env!("CARGO_PKG_REPOSITORY");
    let open = button(s::SOURCE_OPEN(), &[]);
    open.connect_clicked(move |b| {
        let launcher = gtk::UriLauncher::new(repo);
        let parent = b.root().and_downcast::<gtk::Window>();
        launcher.launch(parent.as_ref(), gio::Cancellable::NONE, |r| {
            if let Err(e) = r {
                tracing::warn!("could not open the repository page: {e}");
            }
        });
    });
    let shown = repo.trim_start_matches("https://");
    list.append(&value_row(
        s::SOURCE(),
        shown,
        None,
        Some(open.upcast_ref()),
    ));

    let file = if demo {
        "~/.config/legion-control/settings.json".to_owned()
    } else {
        tilde(&store::path())
    };
    list.append(&value_row(s::SETTINGS_FILE(), &file, None, None));
    list.append(&shortcuts_row());
    p
}

/// "Keyboard shortcuts ›", which opens their list (`app.shortcuts`), with its key at the end.
fn shortcuts_row() -> gtk::Box {
    let row = hbox(tokens::SPACE_4);
    row.add_css_class("set-row");
    let link = gtk::Button::new();
    link.add_css_class("page-link");
    link.set_valign(gtk::Align::Center);
    link.set_halign(gtk::Align::Start);
    link.set_hexpand(true);
    pointer(&link);
    let content = hbox(6);
    content.append(&wrapping(crate::shortcuts::TITLE(), Type::Label));
    content.append(&Icon::new("chevron-right", 16));
    link.set_child(Some(&content));
    link.update_property(&[gtk::accessible::Property::Label(crate::shortcuts::TITLE())]);
    link.set_action_name(Some(&format!("app.{}", crate::shortcuts::DIALOG_ACTION)));
    row.append(&link);
    let keys = label(
        &crate::shortcuts::keys(crate::shortcuts::DIALOG_ACCEL),
        Type::Label,
    );
    keys.add_css_class("dim-label");
    keys.set_valign(gtk::Align::Center);
    link.update_relation(&[gtk::accessible::Relation::DescribedBy(&[keys.upcast_ref()])]);
    row.append(&keys);
    row
}

fn value_row(
    title: &str,
    value: &str,
    detail: Option<&str>,
    end: Option<&gtk::Widget>,
) -> FlexWrap {
    let row = FlexWrap::new(tokens::SPACE_4).align(CrossAlign::Center);
    row.add_css_class("set-row");
    let col = vbox(2);
    col.append(&wrapping(title, Type::Caption));
    let v = wrapping(value, Type::Code);
    v.add_css_class("ink");
    col.append(&v);
    if let Some(d) = detail {
        col.append(&wrapping(d, Type::Caption));
    }
    row.push_flex(&col, Some(200), 1.0);
    if let Some(end) = end {
        row.push(end);
    }
    row
}

/// `/home/u/.config/x` → `~/.config/x`.
fn tilde(path: &std::path::Path) -> String {
    let home = glib::home_dir();
    match path.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}
