//! The app's own preferences in `$XDG_CONFIG_HOME/legion-control/settings.json`.
//!
//! The colour scheme stays where the `app.color-scheme` action keeps it (`gui.ini`, see
//! `style::prefs`); "start at login" is mirrored here but the autostart file itself is the
//! source of truth (see [`super::autostart`]). Unknown keys are kept when saving, so a newer
//! version's settings survive a run of an older one; unreadable files fall back to defaults.
//!
//! Everything here blocks on the filesystem: call it from a worker thread
//! (`gio::spawn_blocking`), never from the GTK main loop.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use gtk::glib;
use serde_json::{Map, Value};

use crate::i18n;

const FILE: &str = "settings.json";
/// 1 wrote "en" as the language without asking. Any other it only kept: somebody chose it in a newer
/// version.
const VERSION: u64 = 2;

/// The choices for [`AppSettings::sensor_refresh_seconds`].
pub const SENSOR_REFRESH_SECONDS: [u64; 3] = [1, 2, 5];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppSettings {
    pub start_at_login: bool,
    /// At login, only the tray icon (`--background`) rather than the window; only while the icon is
    /// shown. On by default, as before there was a choice.
    pub start_hidden: bool,
    /// Tray icon in the top bar; while it is shown, closing the window hides it there.
    pub show_tray_icon: bool,
    pub notify_mode_change: bool,
    /// A notification when the NVIDIA GPU stays awake on battery in plain Hybrid (`tray::gpu_awake`).
    pub notify_gpu_awake: bool,
    /// A notification when the service set the charging mode back after a start (`tray::charging`);
    /// one that it could not is always given.
    pub notify_charging_restore: bool,
    /// How often the sensors are read, one of [`SENSOR_REFRESH_SECONDS`].
    pub sensor_refresh_seconds: u64,
    /// The tag of a language ([`i18n::LANGUAGES`]) or [`i18n::SYSTEM`].
    pub language: String,
}

impl AppSettings {
    /// The start at login is with the tray icon only (`--background`): the icon is shown and "Start
    /// hidden in the top bar" is on. Without the icon there would be nothing to see, so the window
    /// opens.
    pub fn background(&self) -> bool {
        self.show_tray_icon && self.start_hidden
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            start_at_login: false,
            start_hidden: true,
            show_tray_icon: true,
            notify_mode_change: true,
            notify_gpu_awake: true,
            notify_charging_restore: true,
            sensor_refresh_seconds: SENSOR_REFRESH_SECONDS[0],
            language: i18n::SYSTEM.to_owned(),
        }
    }
}

pub fn path() -> PathBuf {
    glib::user_config_dir().join("legion-control").join(FILE)
}

pub fn load() -> AppSettings {
    load_from(&path())
}

/// Numbers the states to save, over every Settings page there has been.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Generation of the newest state written so far (see [`save_newest`]).
static WRITTEN: Mutex<u64> = Mutex::new(0);

/// The number for the next state, taken when it is made.
pub fn next_generation() -> u64 {
    GENERATION.fetch_add(1, Ordering::Relaxed) + 1
}

/// Saves `settings` unless a newer state (higher `generation`) is already on disk. Saves run on
/// the thread pool and may finish out of order; this keeps the newest one last, and one write at
/// a time.
pub fn save_newest(generation: u64, settings: &AppSettings) -> io::Result<()> {
    let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if *written > generation {
        return Ok(());
    }
    save_to(&path(), settings)?;
    *written = generation;
    Ok(())
}

fn read_object(path: &Path) -> Map<String, Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|v| match v {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn load_from(path: &Path) -> AppSettings {
    let map = read_object(path);
    let defaults = AppSettings::default();
    let flag = |key: &str, default: bool| map.get(key).and_then(Value::as_bool).unwrap_or(default);
    AppSettings {
        start_at_login: flag("start_at_login", defaults.start_at_login),
        start_hidden: flag("start_hidden", defaults.start_hidden),
        show_tray_icon: flag("show_tray_icon", defaults.show_tray_icon),
        notify_mode_change: flag("notify_mode_change", defaults.notify_mode_change),
        notify_gpu_awake: flag("notify_gpu_awake", defaults.notify_gpu_awake),
        notify_charging_restore: flag("notify_charging_restore", defaults.notify_charging_restore),
        sensor_refresh_seconds: map
            .get("sensor_refresh_seconds")
            .and_then(Value::as_u64)
            .filter(|s| SENSOR_REFRESH_SECONDS.contains(s))
            .unwrap_or(defaults.sensor_refresh_seconds),
        language: map
            .get("language")
            .and_then(Value::as_str)
            .filter(|l| !l.is_empty())
            .filter(|l| *l != "en" || map.get("version").and_then(Value::as_u64) != Some(1))
            .map(str::to_owned)
            .unwrap_or(defaults.language),
    }
}

/// Writes atomically (temporary file + rename) so a crash never leaves half a file.
pub fn save_to(path: &Path, settings: &AppSettings) -> io::Result<()> {
    let mut map = read_object(path);
    map.insert("version".into(), VERSION.into());
    map.insert("start_at_login".into(), settings.start_at_login.into());
    map.insert("start_hidden".into(), settings.start_hidden.into());
    map.insert("show_tray_icon".into(), settings.show_tray_icon.into());
    map.insert(
        "notify_mode_change".into(),
        settings.notify_mode_change.into(),
    );
    map.insert("notify_gpu_awake".into(), settings.notify_gpu_awake.into());
    map.insert(
        "notify_charging_restore".into(),
        settings.notify_charging_restore.into(),
    );
    map.insert(
        "sensor_refresh_seconds".into(),
        settings.sensor_refresh_seconds.into(),
    );
    map.insert("language".into(), settings.language.clone().into());
    write_object(path, map)
}

fn write_object(path: &Path, map: Map<String, Value>) -> io::Result<()> {
    let text = serde_json::to_string_pretty(&Value::Object(map)).map_err(io::Error::other)? + "\n";
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

/// The machine types whose notice “Basic functions on this laptop” was closed (the Dashboard's).
const CLOSED_NOTICES: &str = "basic_notice_closed";

/// The machine types whose notice was closed. Blocks on the filesystem.
pub fn closed_notices() -> Vec<String> {
    closed_notices_in(&path())
}

fn closed_notices_in(path: &Path) -> Vec<String> {
    let map = read_object(path);
    let list = map.get(CLOSED_NOTICES).and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// Remembers that the notice of `machine_type` was closed, keeping everything else in the file.
/// Blocks on the filesystem.
pub fn close_notice(machine_type: &str) -> io::Result<()> {
    // One write at a time with the Settings page's saves.
    let _written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    close_notice_in(&path(), machine_type)
}

fn close_notice_in(path: &Path, machine_type: &str) -> io::Result<()> {
    let mut list = closed_notices_in(path);
    if list.iter().any(|m| m == machine_type) {
        return Ok(());
    }
    list.push(machine_type.to_owned());
    let mut map = read_object(path);
    map.insert(CLOSED_NOTICES.into(), list.into());
    write_object(path, map)
}

/// The charging-mode restore the tray told last (the service's `at_unix_s`), so that a restart of
/// the app in the same boot does not tell it again (`tray::charging`).
const RESTORE_TOLD: &str = "charging_restore_told";

/// The time stamp of the restore told last, if any. Blocks on the filesystem.
pub fn restore_told() -> Option<u64> {
    restore_told_in(&path())
}

fn restore_told_in(path: &Path) -> Option<u64> {
    read_object(path).get(RESTORE_TOLD).and_then(Value::as_u64)
}

/// Remembers that the restore of `at_unix_s` was told, keeping everything else in the file. Blocks
/// on the filesystem.
pub fn set_restore_told(at_unix_s: u64) -> io::Result<()> {
    // One write at a time with the Settings page's saves.
    let _written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    set_restore_told_in(&path(), at_unix_s)
}

fn set_restore_told_in(path: &Path, at_unix_s: u64) -> io::Result<()> {
    let mut map = read_object(path);
    map.insert(RESTORE_TOLD.into(), at_unix_s.into());
    write_object(path, map)
}

/// The tray explained once that the NVIDIA GPU's power management is off (`tray::gpu_awake`).
const SLEEP_OFF_TOLD: &str = "gpu_sleep_off_told";

/// Whether that was explained before. Blocks on the filesystem.
pub fn sleep_off_told() -> bool {
    sleep_off_told_in(&path())
}

fn sleep_off_told_in(path: &Path) -> bool {
    read_object(path)
        .get(SLEEP_OFF_TOLD)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Remembers that it was explained, keeping everything else in the file. Blocks on the filesystem.
pub fn set_sleep_off_told() -> io::Result<()> {
    // One write at a time with the Settings page's saves.
    let _written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    set_sleep_off_told_in(&path())
}

fn set_sleep_off_told_in(path: &Path) -> io::Result<()> {
    let mut map = read_object(path);
    map.insert(SLEEP_OFF_TOLD.into(), true.into());
    write_object(path, map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_keeps_unknown_keys() {
        let dir = std::env::temp_dir().join(format!("lc-settings-test-{}", std::process::id()));
        let file = dir.join("settings.json");
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(load_from(&file), AppSettings::default());

        fs::create_dir_all(&dir).unwrap();
        fs::write(&file, r#"{"future_key": 7, "notify_mode_change": "yes"}"#).unwrap();
        // Wrong types fall back to the default.
        assert!(load_from(&file).notify_mode_change);
        // So does an interval that is not offered.
        for seconds in ["0", "3", "-1", "2.5", "\"5\"", "3600"] {
            fs::write(&file, format!(r#"{{"sensor_refresh_seconds": {seconds}}}"#)).unwrap();
            assert_eq!(load_from(&file), AppSettings::default(), "{seconds}");
        }
        fs::write(&file, r#"{"future_key": 7}"#).unwrap();

        let s = AppSettings {
            start_at_login: true,
            start_hidden: false,
            show_tray_icon: false,
            notify_mode_change: false,
            notify_gpu_awake: false,
            notify_charging_restore: false,
            sensor_refresh_seconds: 5,
            language: "pt_BR".into(),
        };
        save_to(&file, &s).unwrap();
        assert_eq!(load_from(&file), s);
        // Each switch on its own key.
        for key in ["start_hidden", "notify_charging_restore"] {
            let raw: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
            assert_eq!(raw[key], false, "{key}");
        }
        let raw: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(raw["future_key"], 7);
        assert_eq!(raw["version"], 2);

        fs::write(&file, r#"{"version": 1, "language": "en"}"#).unwrap();
        assert_eq!(load_from(&file).language, i18n::SYSTEM, "nobody chose it");
        fs::write(&file, r#"{"version": 1, "language": "ro"}"#).unwrap();
        assert_eq!(load_from(&file).language, "ro", "a newer version's choice");

        // A file of an older version: started hidden with the icon, and told the charging mode.
        fs::write(&file, r#"{"start_at_login": true, "show_tray_icon": true}"#).unwrap();
        let older = load_from(&file);
        assert!(older.start_at_login && older.start_hidden && older.notify_charging_restore);
        assert!(older.background());
        // The window opens at login when it is asked for, or when there is no icon to start with.
        let window = AppSettings {
            start_hidden: false,
            ..older.clone()
        };
        assert!(!window.background());
        let no_icon = AppSettings {
            show_tray_icon: false,
            ..older
        };
        assert!(!no_icon.background());

        fs::write(&file, "not json").unwrap();
        assert_eq!(load_from(&file), AppSettings::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remembers_closed_notices_and_keeps_the_settings() {
        let dir = std::env::temp_dir().join(format!("lc-notice-test-{}", std::process::id()));
        let file = dir.join("settings.json");
        let _ = fs::remove_dir_all(&dir);
        assert!(closed_notices_in(&file).is_empty());
        let s = AppSettings {
            sensor_refresh_seconds: 5,
            ..AppSettings::default()
        };
        save_to(&file, &s).unwrap();
        close_notice_in(&file, "82WM").unwrap();
        close_notice_in(&file, "82WM").unwrap();
        close_notice_in(&file, "83DV").unwrap();
        assert_eq!(closed_notices_in(&file), ["82WM", "83DV"]);
        assert_eq!(load_from(&file), s);
        save_to(&file, &AppSettings::default()).unwrap();
        assert_eq!(closed_notices_in(&file), ["82WM", "83DV"], "kept by a save");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remembers_the_restore_told_and_keeps_the_settings() {
        let dir = std::env::temp_dir().join(format!("lc-restore-test-{}", std::process::id()));
        let file = dir.join("settings.json");
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(restore_told_in(&file), None);
        let s = AppSettings {
            notify_mode_change: false,
            ..AppSettings::default()
        };
        save_to(&file, &s).unwrap();
        close_notice_in(&file, "82WM").unwrap();
        set_restore_told_in(&file, 1_797_000_000).unwrap();
        set_restore_told_in(&file, 1_797_100_000).unwrap();
        assert_eq!(restore_told_in(&file), Some(1_797_100_000));
        assert_eq!(
            (load_from(&file), closed_notices_in(&file)),
            (s, vec!["82WM".into()])
        );
        save_to(&file, &AppSettings::default()).unwrap();
        assert_eq!(
            restore_told_in(&file),
            Some(1_797_100_000),
            "kept by a save"
        );
        fs::write(&file, r#"{"charging_restore_told": "yes"}"#).unwrap();
        assert_eq!(restore_told_in(&file), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remembers_the_sleep_off_explanation_and_keeps_the_settings() {
        let dir = std::env::temp_dir().join(format!("lc-sleep-off-test-{}", std::process::id()));
        let file = dir.join("settings.json");
        let _ = fs::remove_dir_all(&dir);
        assert!(!sleep_off_told_in(&file));
        // On by default; a file of an older version has no such key.
        assert!(load_from(&file).notify_gpu_awake);
        fs::create_dir_all(&dir).unwrap();
        fs::write(&file, r#"{"notify_mode_change": false}"#).unwrap();
        assert!(load_from(&file).notify_gpu_awake);
        let s = AppSettings {
            notify_gpu_awake: false,
            ..AppSettings::default()
        };
        save_to(&file, &s).unwrap();
        set_sleep_off_told_in(&file).unwrap();
        assert!(sleep_off_told_in(&file));
        assert_eq!(load_from(&file), s);
        save_to(&file, &AppSettings::default()).unwrap();
        assert!(sleep_off_told_in(&file), "kept by a save");
        assert!(load_from(&file).notify_gpu_awake);
        fs::write(&file, r#"{"gpu_sleep_off_told": "yes"}"#).unwrap();
        assert!(!sleep_off_told_in(&file));
        let _ = fs::remove_dir_all(&dir);
    }
}
