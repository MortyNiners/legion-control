//! New versions of the app, and what is new after an update.
//!
//! * **The question.** At the first start of a version with this feature, the app asks once whether
//!   it may look for new versions ("Check for new versions?"); the answer is stored with the
//!   settings, and the switch "Check for new versions" of the Settings page shows and changes it
//!   (`app.check-new-versions`, [`ACTION`]). A dialog closed without an answer asks again at the
//!   next start; until there is a yes, nothing is asked of the network.
//! * **The check.** With a yes, the app asks GitHub's API for the list of releases ([`check`]): a
//!   plain GET of the public list, with nothing about the laptop, at most once a day (the time of
//!   the last request is stored before it is made), only while the app runs and never from the
//!   system service. The request goes through GIO, which reaches the network with GVfs; without it
//!   the check fails quietly (a debug line in the log). Nothing is downloaded or installed: the app only tells.
//! * **A new version.** The newest release, pre-releases included and drafts left out, is compared
//!   with this build ([`version`]). A newer one shows a notice above the pages ([`view::banner`])
//!   whose "Details" opens its dialog: its release notes as plain text ([`markdown`]), how to
//!   update for the way the app was installed ([`install`]) and "Open the release page". A desktop
//!   notification tells it once per version (the version is stored). The release found is stored
//!   too: its notice comes back at the next start while it is newer than the running version and
//!   the checks are on. It goes away when the checks are turned off, and when a later list holds
//!   nothing newer (the release was withdrawn).
//! * **What's new.** The version that ran last is stored. At the first start of a newer one with
//!   highlights ([`strings::highlights`]), "What's new" shows them once, in the app's language; a
//!   first start ever shows nothing. Versions before this feature stored no version, so the files
//!   they left behind (settings, macros, games, the start at login) count as an update from an
//!   older version.
//!
//! Each start shows at most one of these dialogs at a time, "What's new" first, and only over a
//! window that is shown and has no other dialog ([`plan`], [`next`]). Nothing here runs in the demo
//! or for screenshots, except the dialogs' pictures (`LEGION_CONTROL_DEMO_DIALOG=whats-new`,
//! `check-new-versions`, `new-version`, `new-version-banner`, see [`show_preview`]).

pub mod check;
pub mod install;
mod markdown;
mod releases;
pub mod strings;
pub mod version;
pub mod view;

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    future::Future,
    pin::Pin,
    rc::{Rc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use adw::prelude::*;
use futures_util::future::{Either, select};
use gtk::{gio, glib};

use self::{
    check::{Fetch, Outcome, Schedule},
    install::Source,
    releases::Release,
    version::Version,
};
use crate::{data::Controller, pages::settings::store};

/// `app.check-new-versions`: its state is the user's answer ([`answer_of`]); activated with a
/// boolean, it is the answer.
pub const ACTION: &str = "check-new-versions";
/// `app.show-new-version`: the window with the dialog of the new version (the notification's click).
const SHOW_ACTION: &str = "show-new-version";
const NOTIFICATION_ID: &str = "new-version";
/// The first request of a start waits this long, so that it never competes with the start.
const FIRST_DELAY: Duration = Duration::from_secs(20);
/// A request that has no answer by then is given up.
const TIMEOUT: Duration = Duration::from_secs(60);
/// A dialog waits this long for another one to close.
const WAIT_FOR_DIALOG: Duration = Duration::from_secs(2);

/// The state of [`ACTION`]: "on", "off", or "" while there is no answer. Never an `Option`: GIO
/// shows the app's actions on the session bus, whose format has no "maybe" types, and a state it
/// can't write leaves every later start of the app waiting for this one until it gives up.
fn answer_state(answer: Option<bool>) -> glib::Variant {
    match answer {
        Some(true) => "on",
        Some(false) => "off",
        None => "",
    }
    .to_variant()
}

/// The answer that the state of [`ACTION`] holds.
pub fn answer_of(action: &impl IsA<gio::Action>) -> Option<bool> {
    match action.state()?.str()? {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// A new version, with how this app was installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub release: Release,
    pub source: Source,
}

// ---------------------------------------------------------------------------------------------
// The start's dialogs

/// A dialog of the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// "What's new" for this version.
    WhatsNew,
    /// "Check for new versions?"
    Ask,
}

/// What a start does: the dialogs to show, in this order, and whether this version is stored as
/// the last one now (else once "What's new" was shown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub prompts: Vec<Prompt>,
    pub store_version: bool,
}

/// The plan of a start with what the store holds. "What's new" only after an update to a version
/// with highlights; the question while it has no answer. Versions before this feature stored no
/// version: where one of them ran (it left its settings), this start is an update too.
pub fn plan(state: &store::VersionsState, running: &Version, has_highlights: bool) -> Plan {
    let updated = match state.last_version.as_deref().map(Version::parse) {
        Some(Some(last)) => last < *running,
        Some(None) => false,
        None => state.earlier,
    };
    let mut prompts = Vec::new();
    if updated && has_highlights {
        prompts.push(Prompt::WhatsNew);
    }
    if state.check.is_none() {
        prompts.push(Prompt::Ask);
    }
    let same = state.last_version.as_deref() == Some(running.to_string().as_str());
    Plan {
        store_version: !same && !prompts.contains(&Prompt::WhatsNew),
        prompts,
    }
}

/// The next dialog to show: none while one is open, or the window can't take one.
pub fn next(queue: &mut VecDeque<Prompt>, open: bool, window_ready: bool) -> Option<Prompt> {
    if open || !window_ready {
        return None;
    }
    queue.pop_front()
}

/// The question was answered (in its dialog or with the Settings switch): it is not asked again.
pub fn answered(queue: &mut VecDeque<Prompt>) {
    queue.retain(|p| *p != Prompt::Ask);
}

/// Whether a desktop notification tells `found`: once per version.
pub fn should_notify(notified: Option<&str>, found: &Version) -> bool {
    notified != Some(found.to_string().as_str())
}

// ---------------------------------------------------------------------------------------------
// The new version found, for the notices

mod news {
    use std::{cell::RefCell, rc::Rc};

    use super::Found;

    type Listener = Box<dyn Fn(Option<&Rc<Found>>) -> bool>;

    #[derive(Default)]
    struct News {
        found: Option<Rc<Found>>,
        hidden: bool,
        /// Each notice; one that returns false is gone.
        listeners: Vec<Listener>,
    }

    thread_local! {
        static NEWS: RefCell<News> = RefCell::default();
    }

    /// What a notice shows: the version found, unless it was hidden.
    pub fn shown() -> Option<Rc<Found>> {
        NEWS.with_borrow(|n| n.found.clone().filter(|_| !n.hidden))
    }

    /// The version found, also if its notice was hidden.
    pub fn found() -> Option<Rc<Found>> {
        NEWS.with_borrow(|n| n.found.clone())
    }

    fn tell() {
        let shown = shown();
        let listeners = NEWS.with_borrow_mut(|n| std::mem::take(&mut n.listeners));
        let kept: Vec<Listener> = listeners
            .into_iter()
            .filter(|l| l(shown.as_ref()))
            .collect();
        NEWS.with_borrow_mut(|n| n.listeners.extend(kept));
    }

    pub fn set(found: Found) {
        let same = NEWS.with_borrow(|n| n.found.as_deref() == Some(&found));
        if same {
            return;
        }
        NEWS.with_borrow_mut(|n| {
            n.found = Some(Rc::new(found));
            n.hidden = false;
        });
        tell();
    }

    /// No version any more: the checks were turned off, or the release was withdrawn.
    pub fn clear() {
        if found().is_none() {
            return;
        }
        NEWS.with_borrow_mut(|n| {
            n.found = None;
            n.hidden = false;
        });
        tell();
    }

    /// "Hide": until the next start, or a newer version.
    pub fn hide() {
        NEWS.with_borrow_mut(|n| n.hidden = true);
        tell();
    }

    /// Calls `f` now and at every change, for as long as it returns true.
    pub fn listen(f: impl Fn(Option<&Rc<Found>>) -> bool + 'static) {
        if f(shown().as_ref()) {
            NEWS.with_borrow_mut(|n| n.listeners.push(Box::new(f)));
        }
    }
}

pub use view::banner;

// ---------------------------------------------------------------------------------------------
// The running app

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Fetches through GIO: over the network with GVfs, else not at all.
struct GioFetch;

impl Fetch for GioFetch {
    fn get(&self, url: &str) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + '_>> {
        let file = gio::File::for_uri(url);
        Box::pin(async move {
            let load = file.load_contents_future();
            match select(load, glib::timeout_future(TIMEOUT)).await {
                Either::Left((Ok((body, _)), _)) => Some(body.to_vec()),
                Either::Left((Err(e), _)) => {
                    tracing::debug!("new versions: {e}");
                    None
                }
                // Dropped, the request is cancelled.
                Either::Right(_) => {
                    tracing::debug!("new versions: no answer");
                    None
                }
            }
        })
    }
}

/// The new versions while the app runs (not in the demo).
pub struct Updates {
    me: Weak<Self>,
    app: glib::WeakRef<adw::Application>,
    action: gio::SimpleAction,
    running: Version,
    /// The store was read.
    loaded: Cell<bool>,
    schedule: RefCell<Schedule>,
    notified: RefCell<Option<String>>,
    /// The newer release that the last check, or the store, has; shown only while the checks are on.
    release: RefCell<Option<Release>>,
    prompts: RefCell<VecDeque<Prompt>>,
    /// A dialog of [`Self::prompts`] is open.
    open: Cell<bool>,
    window: RefCell<glib::WeakRef<adw::ApplicationWindow>>,
    timer: RefCell<Option<glib::SourceId>>,
    checking: Cell<bool>,
}

impl Updates {
    /// Installs the actions and reads the store, off the main loop.
    pub fn start(app: &adw::Application) -> Rc<Self> {
        let action = gio::SimpleAction::new_stateful(
            ACTION,
            Some(glib::VariantTy::BOOLEAN),
            &answer_state(None),
        );
        let running = version::running();
        let updates = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            app: app.downgrade(),
            action,
            running,
            loaded: Cell::default(),
            schedule: RefCell::default(),
            notified: RefCell::default(),
            release: RefCell::default(),
            prompts: RefCell::default(),
            open: Cell::default(),
            window: RefCell::default(),
            timer: RefCell::default(),
            checking: Cell::default(),
        });
        let weak = updates.me.clone();
        updates.action.connect_activate(move |_, on| {
            if let (Some(u), Some(on)) = (weak.upgrade(), on.and_then(|v| v.get::<bool>())) {
                u.set_allowed(on);
            }
        });
        app.add_action(&updates.action);
        let show = gio::SimpleAction::new(SHOW_ACTION, None);
        let weak = updates.me.clone();
        show.connect_activate(move |_, _| {
            if let Some(u) = weak.upgrade() {
                u.show_release();
            }
        });
        app.add_action(&show);

        let weak = updates.me.clone();
        glib::spawn_future_local(async move {
            let state = gio::spawn_blocking(store::versions_state)
                .await
                .unwrap_or_default();
            if let Some(u) = weak.upgrade() {
                u.loaded_state(state);
            }
        });
        updates
    }

    fn loaded_state(&self, state: store::VersionsState) {
        let version = self.running.to_string();
        let plan = plan(
            &state,
            &self.running,
            !strings::highlights(&version).is_empty(),
        );
        if plan.store_version {
            remember(move || store::set_last_version(&version));
        }
        {
            let mut schedule = self.schedule.borrow_mut();
            schedule.checked_at = state.checked_at;
            // The switch may have been moved already.
            if schedule.allowed.is_none() {
                schedule.allowed = state.check;
            }
        }
        if answer_of(&self.action).is_none() {
            self.action.set_state(&answer_state(state.check));
        }
        self.notified.replace(state.notified);
        let mut prompts: VecDeque<Prompt> = plan.prompts.into();
        if self.schedule.borrow().allowed.is_some() {
            answered(&mut prompts);
        }
        self.prompts.replace(prompts);
        // The version an earlier check found, until the next check.
        self.release.replace(state.found.as_ref().and_then(|found| {
            releases::stored(found, &self.running, env!("CARGO_PKG_REPOSITORY"))
        }));
        self.show_found();
        self.loaded.set(true);
        self.schedule_check();
        self.prompt();
    }

    /// The window was made: the dialogs wait until it is shown.
    pub fn attach(&self, window: &adw::ApplicationWindow) {
        self.window.replace(window.downgrade());
        let weak = self.me.clone();
        window.connect_map(move |_| {
            let weak = weak.clone();
            // After the window's own start.
            glib::idle_add_local_once(move || {
                if let Some(u) = weak.upgrade() {
                    u.prompt();
                }
            });
        });
    }

    fn window(&self) -> Option<adw::ApplicationWindow> {
        self.window.borrow().upgrade()
    }

    /// Shows the next dialog of the start, if the window can take it now.
    fn prompt(&self) {
        if !self.loaded.get() || self.open.get() || self.prompts.borrow().is_empty() {
            return;
        }
        let Some(window) = self.window().filter(|w| w.is_visible() && w.is_mapped()) else {
            return;
        };
        // Another dialog first (one the user opened).
        if window.visible_dialog().is_some() {
            let weak = self.me.clone();
            glib::timeout_add_local_once(WAIT_FOR_DIALOG, move || {
                if let Some(u) = weak.upgrade() {
                    u.prompt();
                }
            });
            return;
        }
        let Some(prompt) = next(&mut self.prompts.borrow_mut(), false, true) else {
            return;
        };
        self.open.set(true);
        let weak = self.me.clone();
        let closed = move || {
            if let Some(u) = weak.upgrade() {
                u.open.set(false);
                let weak = u.me.clone();
                glib::idle_add_local_once(move || {
                    if let Some(u) = weak.upgrade() {
                        u.prompt();
                    }
                });
            }
        };
        let version = self.running.to_string();
        match prompt {
            Prompt::WhatsNew => {
                let lines = strings::highlights(&version);
                view::present_whats_new(&window, &version, &lines, closed);
                // Shown: once.
                remember(move || store::set_last_version(&version));
            }
            Prompt::Ask => {
                let action = self.action.clone();
                let answer = move |on: Option<bool>| {
                    if let Some(on) = on {
                        action.activate(Some(&on.to_variant()));
                    }
                };
                view::present_ask(&window, answer, closed);
            }
        }
    }

    /// The answer to the question, or the Settings switch.
    fn set_allowed(&self, on: bool) {
        self.action.set_state(&answer_state(Some(on)));
        self.schedule.borrow_mut().allowed = Some(on);
        // Answered in Settings: not asked again.
        answered(&mut self.prompts.borrow_mut());
        // Numbered now, in the order of the answers: a write that finishes late never undoes a
        // later answer.
        let generation = store::next_generation();
        remember(move || store::set_check_new_versions(generation, on));
        if on {
            self.show_found();
        } else {
            self.clear_notices();
        }
        self.schedule_check();
    }

    /// The next request, when the schedule allows one.
    fn schedule_check(&self) {
        if let Some(id) = self.timer.take() {
            id.remove();
        }
        if !self.loaded.get() {
            return;
        }
        let Some(due) = self.schedule.borrow().due_in(now()) else {
            return;
        };
        let weak = self.me.clone();
        let id = glib::timeout_add_local_once(due.max(FIRST_DELAY), move || {
            if let Some(u) = weak.upgrade() {
                u.timer.take();
                u.run_check();
            }
        });
        self.timer.replace(Some(id));
    }

    fn run_check(&self) {
        if self.checking.replace(true) {
            return;
        }
        let weak = self.me.clone();
        let mut schedule = self.schedule.borrow().clone();
        let running = self.running.clone();
        glib::spawn_future_local(async move {
            let repository = env!("CARGO_PKG_REPOSITORY");
            // Stored before the request is made, so that the app quitting meanwhile asks no sooner.
            let stored = weak.clone();
            let started = move |at: u64| {
                if let Some(u) = stored.upgrade() {
                    u.schedule.borrow_mut().checked_at = Some(at);
                }
                remember(move || store::set_new_versions_checked_at(at));
            };
            let outcome = check::run(
                &mut schedule,
                now(),
                &GioFetch,
                &running,
                repository,
                started,
            )
            .await;
            let Some(u) = weak.upgrade() else { return };
            u.checking.set(false);
            // Turned off meanwhile: the answer is not used.
            if u.schedule.borrow().allowed == Some(true)
                && let Outcome::Asked(newest) = outcome
            {
                u.asked(newest);
            }
            u.schedule_check();
        });
    }

    /// A list was read: `newest` is the release newer than this build, if it holds one. Without
    /// one, a release found earlier was withdrawn, and is forgotten.
    fn asked(&self, newest: Option<Release>) {
        if let Some(release) = &newest {
            let kept = releases::to_store(release);
            remember(move || store::set_new_version_found(Some(&kept)));
        } else if self.release.borrow().is_some() {
            remember(|| store::set_new_version_found(None));
            self.clear_notices();
        }
        self.release.replace(newest);
        self.show_found();
    }

    /// Takes the notice and the desktop notification away.
    fn clear_notices(&self) {
        news::clear();
        if let Some(app) = self.app.upgrade() {
            app.withdraw_notification(NOTIFICATION_ID);
        }
    }

    /// The notices of the newer version, if there is one and the checks are on, after a look at how
    /// the app was installed.
    fn show_found(&self) {
        if self.schedule.borrow().allowed != Some(true) {
            return;
        }
        let Some(release) = self.release.borrow().clone() else {
            return;
        };
        let weak = self.me.clone();
        glib::spawn_future_local(async move {
            let source = gio::spawn_blocking(Source::of_system)
                .await
                .unwrap_or(Source::Other);
            let Some(u) = weak.upgrade() else { return };
            // Turned off, or withdrawn, meanwhile.
            if u.schedule.borrow().allowed != Some(true)
                || u.release.borrow().as_ref() != Some(&release)
            {
                return;
            }
            let tell = should_notify(u.notified.borrow().as_deref(), &release.version);
            let version = release.version.to_string();
            news::set(Found { release, source });
            if tell {
                u.notify(&version);
            }
        });
    }

    /// One desktop notification per version.
    fn notify(&self, version: &str) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let n = gio::Notification::new(&strings::available(version));
        n.set_body(Some(&strings::notification_body()));
        n.set_default_action(&format!("app.{SHOW_ACTION}"));
        app.send_notification(Some(NOTIFICATION_ID), &n);
        self.notified.replace(Some(version.to_owned()));
        let version = version.to_owned();
        remember(move || store::set_new_version_notified(&version));
    }

    /// The notification's click: the window, with the dialog of the new version (also after its
    /// notice was hidden).
    fn show_release(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        app.activate();
        let weak = self.me.clone();
        glib::idle_add_local_once(move || {
            let Some(u) = weak.upgrade() else { return };
            if let (Some(window), Some(found)) = (u.window(), news::found())
                && window.visible_dialog().is_none()
            {
                view::present_release(&window, &found);
            }
        });
    }
}

/// Writes to the store off the main loop; a failure is only logged.
fn remember(write: impl FnOnce() -> std::io::Result<()> + Send + 'static) {
    glib::spawn_future_local(async move {
        if let Ok(Err(e)) = gio::spawn_blocking(write).await {
            tracing::warn!("saving {}: {e}", store::path().display());
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Screenshots

const DIALOG_ENV: &str = "LEGION_CONTROL_DEMO_DIALOG";

/// The version after this one: its last number, one higher (0.2.0-beta.4 gives 0.2.0-beta.5).
fn demo_version() -> Version {
    let running = version::running();
    let text = running.to_string();
    text.rsplit_once('.')
        .and_then(|(start, last)| {
            Version::parse(&format!("{start}.{}", last.parse::<u64>().ok()? + 1))
        })
        .unwrap_or(running)
}

/// The demo's new version.
fn demo_found() -> Found {
    let next = demo_version();
    Found {
        release: Release {
            notes: demo_notes(),
            page: format!("{}/releases/tag/v{next}", env!("CARGO_PKG_REPOSITORY")),
            version: next,
        },
        source: Source::Ppa,
    }
}

fn demo_notes() -> String {
    markdown::to_text(
        "## Changes\n\n- **Faster start** of the window\n- Fan speeds on more models\n\n\
         See the [installation notes](https://example.org) for details.",
    )
}

/// In the demo, with `LEGION_CONTROL_DEMO_DIALOG` naming one of these dialogs: lays it over the
/// window's content (and shows the notice of a new version for `new-version`).
pub fn show_preview(overlay: &gtk::Overlay, ctrl: &Controller) {
    if !ctrl.with_model(|m| m.demo) {
        return;
    }
    let which = match std::env::var(DIALOG_ENV).as_deref() {
        Ok("check-new-versions") => view::Preview::Ask,
        Ok("whats-new") => view::Preview::WhatsNew,
        Ok("new-version") => view::Preview::Release,
        Ok("new-version-banner") => view::Preview::Banner,
        _ => return,
    };
    let found = demo_found();
    if matches!(which, view::Preview::Release | view::Preview::Banner) {
        news::set(found.clone());
    }
    if let Some(stage) = view::preview(which, &found) {
        overlay.add_overlay(&stage);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn state(check: Option<bool>, last: Option<&str>) -> store::VersionsState {
        store::VersionsState {
            check,
            last_version: last.map(str::to_owned),
            ..store::VersionsState::default()
        }
    }

    /// "What's new" only after an update to a version with highlights, and once: shown, the
    /// version is stored, and the next start has nothing to show.
    #[test]
    fn whats_new_only_after_an_update_and_once() {
        let running = v("0.2.0-beta.3");
        // The first start ever: nothing, the version is stored.
        let first = plan(&state(Some(true), None), &running, true);
        assert_eq!(first.prompts, []);
        assert!(first.store_version);
        // After an update: shown, stored once it was.
        let update = plan(&state(Some(true), Some("0.2.0-beta.2")), &running, true);
        assert_eq!(update.prompts, [Prompt::WhatsNew]);
        assert!(!update.store_version);
        // The next start, with that version stored: nothing.
        let again = plan(&state(Some(true), Some("0.2.0-beta.3")), &running, true);
        assert_eq!(again.prompts, []);
        assert!(!again.store_version);
        // A version without highlights, or an older one (a downgrade), or a stored version that
        // can't be read: nothing to show, the version is stored.
        for (last, highlights) in [
            ("0.2.0-beta.2", false),
            ("0.2.0-beta.10", true),
            ("0.3.0", true),
            ("garbage", true),
        ] {
            let p = plan(&state(Some(false), Some(last)), &running, highlights);
            assert_eq!(p.prompts, [], "{last}");
            assert!(p.store_version, "{last}");
        }
    }

    /// Versions before this one stored no version: where one of them ran, its settings are there,
    /// and "What's new" is shown once; without them, it is the first start ever.
    #[test]
    fn whats_new_after_an_update_from_a_version_that_stored_none() {
        let running = v("0.2.0-beta.3");
        let earlier = store::VersionsState {
            earlier: true,
            ..state(None, None)
        };
        let p = plan(&earlier, &running, true);
        assert_eq!(p.prompts, [Prompt::WhatsNew, Prompt::Ask]);
        assert!(!p.store_version, "stored once shown");
        let p = plan(&earlier, &running, false);
        assert_eq!(p.prompts, [Prompt::Ask]);
        assert!(p.store_version);
        let first = plan(&state(None, None), &running, true);
        assert_eq!(first.prompts, [Prompt::Ask]);
        assert!(first.store_version);
    }

    /// An answer, in the dialog or in Settings, takes the question out of the start's dialogs;
    /// "What's new" stays.
    #[test]
    fn an_answer_takes_the_question_out() {
        let running = v("0.2.0-beta.3");
        let mut queue: VecDeque<Prompt> = plan(&state(None, Some("0.2.0-beta.2")), &running, true)
            .prompts
            .into();
        answered(&mut queue);
        assert_eq!(queue, [Prompt::WhatsNew]);
        assert_eq!(next(&mut queue, false, true), Some(Prompt::WhatsNew));
        assert_eq!(next(&mut queue, false, true), None);
        // Answered while "What's new" is open: nothing after it.
        let mut queue: VecDeque<Prompt> = [Prompt::WhatsNew, Prompt::Ask].into();
        assert_eq!(next(&mut queue, false, true), Some(Prompt::WhatsNew));
        answered(&mut queue);
        assert_eq!(next(&mut queue, false, true), None);
    }

    /// One desktop notification per version: not again for the version told, again for a newer one.
    #[test]
    fn one_notification_per_version() {
        assert!(should_notify(None, &v("0.2.0-beta.4")));
        assert!(!should_notify(Some("0.2.0-beta.4"), &v("0.2.0-beta.4")));
        assert!(!should_notify(Some("0.2.0-beta.4"), &v("v0.2.0-beta.4")));
        assert!(should_notify(Some("0.2.0-beta.4"), &v("0.2.0-beta.5")));
        assert!(should_notify(Some("garbage"), &v("0.2.0")));
    }

    /// The question while there is no answer, after "What's new"; never two dialogs at once, and
    /// none before the window is shown.
    #[test]
    fn whats_new_first_then_the_question_one_at_a_time() {
        let running = v("0.2.0-beta.3");
        let both = plan(&state(None, Some("0.2.0-beta.2")), &running, true);
        assert_eq!(both.prompts, [Prompt::WhatsNew, Prompt::Ask]);
        assert_eq!(
            plan(&state(None, None), &running, true).prompts,
            [Prompt::Ask]
        );
        for answer in [Some(true), Some(false)] {
            assert_eq!(plan(&state(answer, None), &running, true).prompts, []);
        }

        let mut queue: VecDeque<Prompt> = both.prompts.into();
        assert_eq!(
            next(&mut queue, false, false),
            None,
            "the window is not shown"
        );
        assert_eq!(next(&mut queue, false, true), Some(Prompt::WhatsNew));
        assert_eq!(next(&mut queue, true, true), None, "one is open");
        assert_eq!(next(&mut queue, false, true), Some(Prompt::Ask));
        assert_eq!(next(&mut queue, false, true), None);
    }

    /// The notices follow the version found, and "Hide" until a newer one.
    #[test]
    fn the_notice_follows_the_version_found() {
        let seen: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
        let log = seen.clone();
        news::listen(move |found| {
            log.borrow_mut()
                .push(found.map(|f| f.release.version.to_string()));
            true
        });
        let mut found = demo_found();
        let first = found.release.version.to_string();
        news::set(found.clone());
        news::set(found.clone());
        news::hide();
        found.release.version = v("9.0.0");
        news::set(found.clone());
        // Withdrawn, or the checks turned off: gone, also for the notification's click. Found
        // again: shown, also after it was hidden.
        news::clear();
        news::clear();
        assert_eq!(news::found(), None);
        news::set(found.clone());
        news::hide();
        news::clear();
        news::set(found);
        assert_eq!(
            seen.borrow().as_slice(),
            [
                None,
                Some(first),
                None,
                Some("9.0.0".into()),
                None,
                Some("9.0.0".into()),
                None,
                None,
                Some("9.0.0".into())
            ]
        );
    }

    /// The demo never announces the version that runs.
    #[test]
    fn the_demos_version_is_a_newer_one() {
        assert!(demo_found().release.version > version::running());
    }

    /// GIO shows the app's actions on the session bus: their state must be of a type D-Bus has.
    /// With a "maybe" (`m`) the app never answers a second start, which then fails after 25 s.
    #[test]
    fn the_answer_fits_on_d_bus() {
        for answer in [None, Some(true), Some(false)] {
            let state = answer_state(answer);
            assert!(!state.type_().as_str().contains('m'), "{}", state.type_());
            let action = gio::SimpleAction::new_stateful(ACTION, None, &state);
            assert_eq!(answer_of(&action), answer);
        }
    }

    /// The demo's notes are plain text.
    #[test]
    fn the_demos_notes_are_plain_text() {
        assert_eq!(
            demo_notes(),
            "Changes\n\n• Faster start of the window\n• Fan speeds on more models\n\n\
             See the installation notes for details."
        );
    }
}
