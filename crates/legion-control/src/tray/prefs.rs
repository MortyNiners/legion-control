//! The Settings page's switches the tray obeys, kept in memory: "Show icon in the top bar",
//! "Notify when the thermal mode changes", "Notify when the NVIDIA GPU stays awake on battery" and
//! "Notify when the charging mode is set back".
//!
//! The Settings page saves a switch to `settings.json` the moment it is toggled. The tray reads
//! the file once at start-up on a worker thread (with the page's own readers,
//! [`pages::settings::show_tray_icon`], [`pages::settings::notify_mode_changes`],
//! [`pages::settings::notify_gpu_awake`] and [`pages::settings::notify_charging_restore`]) and then
//! follows it with a `GFileMonitor`, so a toggle takes effect at once and nothing is read from
//! disk when a notification is due. Following the file also covers a second running instance
//! and edits by hand.
//!
//! In demo mode nothing is read (the Settings page writes nothing there either) and the
//! defaults apply.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
    sync::Arc,
};

use gtk::{gio, glib, prelude::*};

use crate::pages;

/// The page's defaults (`pages::settings::store::AppSettings::default`), used until the file was
/// read and in demo mode.
const DEFAULTS: Values = Values {
    show_tray: true,
    notify: true,
    gpu_awake: true,
    charging: true,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Values {
    pub show_tray: bool,
    pub notify: bool,
    pub gpu_awake: bool,
    pub charging: bool,
}

/// Reads the saved values (blocking; runs on a worker thread).
type Loader = Arc<dyn Fn() -> Values + Send + Sync>;
/// Told about "Show icon in the top bar" (GTK thread).
type ShowTrayCallback = Rc<dyn Fn(bool)>;

pub struct TrayPrefs {
    state: Rc<State>,
    /// Kept alive: dropping the monitor stops it.
    _monitor: Option<gio::FileMonitor>,
}

struct State {
    notify: Cell<bool>,
    gpu_awake: Cell<bool>,
    charging: Cell<bool>,
    /// `None` until the first read finished.
    show_tray: Cell<Option<bool>>,
    on_show_tray: RefCell<Option<ShowTrayCallback>>,
    /// Numbers the reads so a slow, older one cannot overwrite a newer answer.
    generation: Cell<u64>,
}

impl TrayPrefs {
    /// The defaults, without reading anything (demo mode).
    pub fn fixed() -> Self {
        Self::with_state(Some(DEFAULTS.show_tray))
    }

    fn with_state(show_tray: Option<bool>) -> Self {
        Self {
            state: Rc::new(State {
                notify: Cell::new(DEFAULTS.notify),
                gpu_awake: Cell::new(DEFAULTS.gpu_awake),
                charging: Cell::new(DEFAULTS.charging),
                show_tray: Cell::new(show_tray),
                on_show_tray: RefCell::default(),
                generation: Cell::new(0),
            }),
            _monitor: None,
        }
    }

    /// Reads the saved values in the background and follows later changes of the file.
    pub fn follow_settings() -> Self {
        Self::follow(
            pages::settings::store::path(),
            Arc::new(|| Values {
                show_tray: pages::settings::show_tray_icon(),
                notify: pages::settings::notify_mode_changes(),
                gpu_awake: pages::settings::notify_gpu_awake(),
                charging: pages::settings::notify_charging_restore(),
            }),
        )
    }

    fn follow(path: PathBuf, load: Loader) -> Self {
        let pref = Self::with_state(None);
        let file = gio::File::for_path(&path);
        let monitor = match file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
            Ok(monitor) => {
                let weak = Rc::downgrade(&pref.state);
                let load = load.clone();
                monitor.connect_changed(move |_, _, _, event| {
                    use gio::FileMonitorEvent as E;
                    // CHANGED is followed by CHANGES_DONE_HINT once the write is complete. The
                    // page writes a temporary file and renames it, which shows up as CREATED.
                    if matches!(
                        event,
                        E::ChangesDoneHint | E::Created | E::Deleted | E::MovedIn | E::Renamed
                    ) {
                        reload(&weak, &load);
                    }
                });
                Some(monitor)
            }
            Err(e) => {
                tracing::warn!("cannot follow {}: {e}", path.display());
                None
            }
        };
        reload(&Rc::downgrade(&pref.state), &load);
        Self {
            _monitor: monitor,
            ..pref
        }
    }

    /// "Notify when the thermal mode changes".
    pub fn notify(&self) -> bool {
        self.state.notify.get()
    }

    /// "Notify when the NVIDIA GPU stays awake on battery".
    pub fn gpu_awake(&self) -> bool {
        self.state.gpu_awake.get()
    }

    /// "Notify when the charging mode is set back".
    pub fn charging(&self) -> bool {
        self.state.charging.get()
    }

    /// The saved values are known (at once in demo mode): before that the switches read as their
    /// defaults.
    pub fn loaded(&self) -> bool {
        self.state.show_tray.get().is_some()
    }

    /// Calls `f` with "Show icon in the top bar" once it is known (at once in demo mode, after
    /// the first read otherwise) and again whenever it changes.
    pub fn connect_show_tray(&self, f: impl Fn(bool) + 'static) {
        let f: ShowTrayCallback = Rc::new(f);
        self.state.on_show_tray.replace(Some(f.clone()));
        if let Some(on) = self.state.show_tray.get() {
            f(on);
        }
    }
}

/// Reads the file on a worker thread; the answer lands on the GTK thread.
fn reload(state: &Weak<State>, load: &Loader) {
    let Some(s) = state.upgrade() else { return };
    let generation = s.generation.get() + 1;
    s.generation.set(generation);
    let state = state.clone();
    let load = load.clone();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || load()).await;
        let Some(s) = state.upgrade() else { return };
        if s.generation.get() != generation {
            return;
        }
        // The reader panicked: keep what is known, but never leave the tray undecided (a
        // `--background` start would stay without icon and window).
        let values = match result {
            Ok(values) => values,
            Err(_) if s.show_tray.get().is_none() => DEFAULTS,
            Err(_) => return,
        };
        s.notify.set(values.notify);
        s.gpu_awake.set(values.gpu_awake);
        s.charging.set(values.charging);
        if s.show_tray.replace(Some(values.show_tray)) != Some(values.show_tray) {
            let callback = s.on_show_tray.borrow().clone();
            if let Some(f) = callback {
                f(values.show_tray);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::Path,
        time::{Duration, Instant},
    };

    use super::*;

    fn read(path: &Path) -> Values {
        let map = fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
        let flag = |key: &str, default: bool| {
            map.as_ref()
                .and_then(|m| m.get(key)?.as_bool())
                .unwrap_or(default)
        };
        Values {
            show_tray: flag("show_tray_icon", DEFAULTS.show_tray),
            notify: flag("notify_mode_change", DEFAULTS.notify),
            gpu_awake: flag("notify_gpu_awake", DEFAULTS.gpu_awake),
            charging: flag("notify_charging_restore", DEFAULTS.charging),
        }
    }

    #[test]
    fn follows_the_settings_file() {
        let dir = std::env::temp_dir().join(format!("lc-tray-prefs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        fs::write(
            &file,
            r#"{"notify_mode_change": false, "show_tray_icon": false}"#,
        )
        .unwrap();

        let ctx = glib::MainContext::new();
        ctx.with_thread_default(|| {
            let path = file.clone();
            let prefs = TrayPrefs::follow(file.clone(), Arc::new(move || read(&path)));
            assert!(!prefs.loaded(), "read on a worker thread");
            let seen = Rc::new(RefCell::new(Vec::new()));
            let s = seen.clone();
            prefs.connect_show_tray(move |on| s.borrow_mut().push(on));
            let wait_for = |done: &dyn Fn() -> bool, what: &str| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !done() {
                    assert!(Instant::now() < deadline, "timed out: {what}");
                    while ctx.iteration(false) {}
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            wait_for(&|| *seen.borrow() == [false], "first read");
            assert!(prefs.loaded());
            assert!(!prefs.notify());
            assert!(prefs.gpu_awake(), "on unless switched off");
            assert!(prefs.charging(), "on unless switched off");

            // The Settings page writes a temporary file and renames it over the old one.
            let tmp = dir.join("settings.json.tmp");
            fs::write(
                &tmp,
                r#"{"notify_mode_change": true, "show_tray_icon": false}"#,
            )
            .unwrap();
            fs::rename(&tmp, &file).unwrap();
            wait_for(&|| prefs.notify(), "replaced file");
            assert_eq!(
                *seen.borrow(),
                [false],
                "unchanged switch is not reported again"
            );

            fs::write(
                &file,
                r#"{"notify_mode_change": false, "show_tray_icon": true, "notify_gpu_awake": false,
                    "notify_charging_restore": false}"#,
            )
            .unwrap();
            wait_for(&|| !prefs.notify(), "edited in place");
            wait_for(&|| *seen.borrow() == [false, true], "icon switched on");
            wait_for(&|| !prefs.gpu_awake(), "GPU warning switched off");
            wait_for(&|| !prefs.charging(), "charging message switched off");

            fs::remove_file(&file).unwrap();
            wait_for(&|| prefs.notify() == DEFAULTS.notify, "deleted file");
            assert!(prefs.gpu_awake() && prefs.charging());
        })
        .unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn demo_uses_the_defaults_at_once() {
        let prefs = TrayPrefs::fixed();
        let seen = Rc::new(Cell::new(None));
        let s = seen.clone();
        prefs.connect_show_tray(move |on| s.set(Some(on)));
        assert_eq!(seen.get(), Some(true));
        assert!(prefs.loaded());
        assert!(prefs.notify() && prefs.gpu_awake() && prefs.charging());
    }
}
