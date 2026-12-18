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
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use gtk::glib;
use serde_json::{Map, Value};

use super::autostart;
use crate::{games::model as games, i18n, macros::model as macros};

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

/// The machine types whose experimental fan speeds the user turned on (the dialog "Test my
/// laptop"), each with the BIOS and the firmware code they were turned on for.
const EXPERIMENTAL_FANS: &str = "experimental_fans";

/// The experimental fan speeds turned on for one machine type: shown only while the BIOS and the
/// code of every fan call are still these (`UiModel::experimental_fans`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FansOptIn {
    pub machine_type: String,
    pub bios: String,
    /// The firmware test's key of each fan call (`OTHER.17.04030001`), and the path hash of the
    /// code it runs.
    pub keys: BTreeMap<String, String>,
}

impl FansOptIn {
    fn of(value: &Value) -> Option<Self> {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let keys = value.get("keys")?.as_object()?;
        let keys: Option<BTreeMap<String, String>> = keys
            .iter()
            .map(|(key, path)| Some((key.clone(), path.as_str()?.to_owned())))
            .collect();
        let keys = keys.filter(|keys| !keys.is_empty())?;
        Some(Self {
            machine_type: text("machine_type")?,
            bios: text("bios")?,
            keys,
        })
    }

    fn value(&self) -> Value {
        let keys: Map<String, Value> = self
            .keys
            .iter()
            .map(|(key, path)| (key.clone(), path.clone().into()))
            .collect();
        let mut map = Map::new();
        map.insert("machine_type".into(), self.machine_type.clone().into());
        map.insert("bios".into(), self.bios.clone().into());
        map.insert("keys".into(), keys.into());
        Value::Object(map)
    }
}

/// The experimental fan speeds turned on, one entry per machine type; an entry that can't be read
/// counts as none. Blocks on the filesystem.
pub fn experimental_fans() -> Vec<FansOptIn> {
    experimental_fans_in(&path())
}

fn experimental_fans_in(path: &Path) -> Vec<FansOptIn> {
    let map = read_object(path);
    let list = map.get(EXPERIMENTAL_FANS).and_then(Value::as_array);
    let mut found: Vec<FansOptIn> = Vec::new();
    for entry in list.into_iter().flatten().filter_map(FansOptIn::of) {
        // The first one of a machine type counts.
        if !found.iter().any(|e| e.machine_type == entry.machine_type) {
            found.push(entry);
        }
    }
    found
}

/// Generation of the newest choice of experimental fan speeds written so far
/// ([`set_experimental_fans`]).
static FANS_WRITTEN: AtomicU64 = AtomicU64::new(0);

/// Turns the experimental fan speeds of `machine_type` on (`entry`) or off (`None`), keeping
/// everything else in the file, unless a newer choice (higher `generation`, from
/// [`next_generation`] when the switch moved) is already on disk. Writes run on the thread pool
/// and may finish out of order: an "on" that finishes after a later "off" must not turn the fans
/// on again at the next start. Blocks on the filesystem.
pub fn set_experimental_fans(
    generation: u64,
    machine_type: &str,
    entry: Option<&FansOptIn>,
) -> io::Result<()> {
    // One write at a time with the Settings page's saves.
    let _written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    set_experimental_fans_newest(&FANS_WRITTEN, generation, &path(), machine_type, entry)
}

/// [`set_experimental_fans_in`], unless `written` has a newer generation; then remembers this one.
fn set_experimental_fans_newest(
    written: &AtomicU64,
    generation: u64,
    path: &Path,
    machine_type: &str,
    entry: Option<&FansOptIn>,
) -> io::Result<()> {
    if written.load(Ordering::Relaxed) > generation {
        return Ok(());
    }
    set_experimental_fans_in(path, machine_type, entry)?;
    written.store(generation, Ordering::Relaxed);
    Ok(())
}

fn set_experimental_fans_in(
    path: &Path,
    machine_type: &str,
    entry: Option<&FansOptIn>,
) -> io::Result<()> {
    let mut map = read_object(path);
    // Entries this version can't read stay, unless they are of this machine type.
    let mut list: Vec<Value> = map
        .get(EXPERIMENTAL_FANS)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    list.retain(|e| e.get("machine_type").and_then(Value::as_str) != Some(machine_type));
    if let Some(entry) = entry {
        list.push(entry.value());
    }
    map.insert(EXPERIMENTAL_FANS.into(), list.into());
    write_object(path, map)
}

// ---- new versions (`crate::updates`) ----

/// The answer to "Check for new versions?"; missing while it was not given.
const CHECK_NEW_VERSIONS: &str = "check_new_versions";
/// When GitHub was last asked for the list of versions, in seconds since 1970.
const NEW_VERSIONS_CHECKED_AT: &str = "new_versions_checked_at";
/// The newest version a desktop notification was given for.
const NEW_VERSION_NOTIFIED: &str = "new_version_notified";
/// The newest version found, for its notice after a restart: `version`, `page` and `notes`.
const NEW_VERSION_FOUND: &str = "new_version_found";
/// The version of the app that ran last, for "What's new".
const LAST_VERSION: &str = "last_version";
/// The files next to [`FILE`] that earlier versions wrote only for something the user set: the
/// colour scheme, the macros, and the games' actions.
const EARLIER_FILES: [&str; 3] = ["gui.ini", macros::FILE_NAME, games::FILE_NAME];

/// A new version found by a check, as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundVersion {
    pub version: String,
    /// Its release page.
    pub page: String,
    /// Its notes as plain text.
    pub notes: String,
}

/// What the store holds for the new versions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionsState {
    pub check: Option<bool>,
    pub checked_at: Option<u64>,
    pub notified: Option<String>,
    pub found: Option<FoundVersion>,
    pub last_version: Option<String>,
    /// No version is stored, but an earlier version of the app ran: it wrote one of its files, or
    /// the entry that starts it at login, before versions were stored. One whose user never set
    /// anything leaves nothing, and looks like a first start.
    pub earlier: bool,
}

/// Blocks on the filesystem.
pub fn versions_state() -> VersionsState {
    versions_state_in(&path(), &autostart::path())
}

/// `autostart`: the entry that starts the app at login, which may not exist.
fn versions_state_in(path: &Path, autostart: &Path) -> VersionsState {
    let map = read_object(path);
    let text = |value: Option<&Value>, key: &str| {
        value
            .and_then(|v| v.get(key))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let root = Value::Object(map);
    let found = root.get(NEW_VERSION_FOUND).and_then(|found| {
        Some(FoundVersion {
            version: text(Some(found), "version")?,
            page: text(Some(found), "page")?,
            notes: found
                .get("notes")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
    });
    let last_version = text(Some(&root), LAST_VERSION);
    let written = root.as_object().is_some_and(|map| !map.is_empty())
        || EARLIER_FILES
            .iter()
            .any(|name| path.with_file_name(name).is_file())
        || autostart.is_file();
    VersionsState {
        check: root.get(CHECK_NEW_VERSIONS).and_then(Value::as_bool),
        checked_at: root.get(NEW_VERSIONS_CHECKED_AT).and_then(Value::as_u64),
        notified: text(Some(&root), NEW_VERSION_NOTIFIED),
        found,
        earlier: last_version.is_none() && written,
        last_version,
    }
}

/// Generation of the newest answer to "Check for new versions?" written so far
/// ([`set_check_new_versions`]).
static CHECK_WRITTEN: AtomicU64 = AtomicU64::new(0);

/// Stores the answer to "Check for new versions?" (or the Settings switch), unless a newer answer
/// (higher `generation`, from [`next_generation`] when it was given) is already on disk. Writes run
/// on the thread pool and may finish out of order: an "on" that finishes after a later "off" must
/// not let the next start ask GitHub. Blocks on the filesystem.
pub fn set_check_new_versions(generation: u64, on: bool) -> io::Result<()> {
    // One write at a time with the Settings page's saves.
    let _written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    set_check_newest(&CHECK_WRITTEN, generation, &path(), on)
}

/// The answer, unless `written` has a newer generation; then remembers this one.
fn set_check_newest(written: &AtomicU64, generation: u64, path: &Path, on: bool) -> io::Result<()> {
    if written.load(Ordering::Relaxed) > generation {
        return Ok(());
    }
    set_value_in(path, CHECK_NEW_VERSIONS, on.into())?;
    written.store(generation, Ordering::Relaxed);
    Ok(())
}

/// Blocks on the filesystem.
pub fn set_new_versions_checked_at(at_unix_s: u64) -> io::Result<()> {
    set_value(NEW_VERSIONS_CHECKED_AT, at_unix_s.into())
}

/// Blocks on the filesystem.
pub fn set_new_version_notified(version: &str) -> io::Result<()> {
    set_value(NEW_VERSION_NOTIFIED, version.into())
}

/// The newest version found; `None` forgets it. Blocks on the filesystem.
pub fn set_new_version_found(found: Option<&FoundVersion>) -> io::Result<()> {
    // One write at a time with the Settings page's saves.
    let _written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    set_found_in(&path(), found)
}

fn set_found_in(path: &Path, found: Option<&FoundVersion>) -> io::Result<()> {
    if let Some(found) = found {
        return set_value_in(path, NEW_VERSION_FOUND, found_value(found));
    }
    let mut map = read_object(path);
    if map.remove(NEW_VERSION_FOUND).is_none() {
        return Ok(());
    }
    write_object(path, map)
}

fn found_value(found: &FoundVersion) -> Value {
    let mut map = Map::new();
    map.insert("version".into(), found.version.clone().into());
    map.insert("page".into(), found.page.clone().into());
    map.insert("notes".into(), found.notes.clone().into());
    Value::Object(map)
}

/// Blocks on the filesystem.
pub fn set_last_version(version: &str) -> io::Result<()> {
    set_value(LAST_VERSION, version.into())
}

/// Sets one key, keeping everything else in the file.
fn set_value(key: &str, value: Value) -> io::Result<()> {
    // One write at a time with the Settings page's saves.
    let _written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    set_value_in(&path(), key, value)
}

fn set_value_in(path: &Path, key: &str, value: Value) -> io::Result<()> {
    let mut map = read_object(path);
    map.insert(key.into(), value);
    write_object(path, map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_the_new_versions_and_keeps_the_settings() {
        let dir = std::env::temp_dir().join(format!("lc-versions-test-{}", std::process::id()));
        let file = dir.join("settings.json");
        let autostart = dir.join("autostart.desktop");
        let _ = fs::remove_dir_all(&dir);
        // Never asked, never run.
        assert_eq!(
            versions_state_in(&file, &autostart),
            VersionsState::default()
        );
        let s = AppSettings {
            sensor_refresh_seconds: 2,
            ..AppSettings::default()
        };
        save_to(&file, &s).unwrap();
        close_notice_in(&file, "82WM").unwrap();
        // Written by an earlier version, which stored no version.
        assert!(versions_state_in(&file, &autostart).earlier);
        let found = FoundVersion {
            version: "0.2.0-beta.4".into(),
            page: "https://github.com/MortyNiners/legion-control/releases/tag/v0.2.0-beta.4".into(),
            notes: "Changes\n• Faster".into(),
        };
        set_value_in(&file, CHECK_NEW_VERSIONS, true.into()).unwrap();
        set_value_in(&file, NEW_VERSIONS_CHECKED_AT, 1_797_000_000u64.into()).unwrap();
        set_value_in(&file, NEW_VERSION_NOTIFIED, "0.2.0-beta.4".into()).unwrap();
        set_found_in(&file, Some(&found)).unwrap();
        set_value_in(&file, LAST_VERSION, "0.2.0-beta.3".into()).unwrap();
        let state = VersionsState {
            check: Some(true),
            checked_at: Some(1_797_000_000),
            notified: Some("0.2.0-beta.4".into()),
            found: Some(found),
            last_version: Some("0.2.0-beta.3".into()),
            earlier: false,
        };
        assert_eq!(versions_state_in(&file, &autostart), state);
        set_value_in(&file, CHECK_NEW_VERSIONS, false.into()).unwrap();
        assert_eq!(versions_state_in(&file, &autostart).check, Some(false));
        // Withdrawn: forgotten, and nothing else; again without effect.
        for _ in 0..2 {
            set_found_in(&file, None).unwrap();
            assert_eq!(versions_state_in(&file, &autostart).found, None);
        }
        assert_eq!(
            versions_state_in(&file, &autostart).notified,
            state.notified
        );
        set_found_in(&file, state.found.as_ref()).unwrap();
        // Everything else is kept, and a save of the settings keeps these.
        assert_eq!(load_from(&file), s);
        assert_eq!(closed_notices_in(&file), ["82WM"]);
        save_to(&file, &AppSettings::default()).unwrap();
        assert_eq!(
            versions_state_in(&file, &autostart),
            VersionsState {
                check: Some(false),
                ..state
            },
            "kept by a save"
        );
        // Values of the wrong type count as none.
        fs::write(
            &file,
            r#"{"check_new_versions": "yes", "new_versions_checked_at": -5,
                "new_version_notified": 3, "last_version": "",
                "new_version_found": {"version": "0.2.0-beta.4", "page": 5}}"#,
        )
        .unwrap();
        assert_eq!(
            versions_state_in(&file, &autostart),
            VersionsState {
                earlier: true,
                ..VersionsState::default()
            }
        );
        // Without settings, another file of an earlier version, or its start at login: it ran too.
        fs::remove_file(&file).unwrap();
        assert!(!versions_state_in(&file, &autostart).earlier);
        for name in EARLIER_FILES
            .map(|name| dir.join(name))
            .iter()
            .chain([&autostart])
        {
            fs::write(name, "x").unwrap();
            assert!(versions_state_in(&file, &autostart).earlier, "{name:?}");
            fs::remove_file(name).unwrap();
        }
        assert!(!versions_state_in(&file, &autostart).earlier);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The switch turned on, then off at once: the two writes may finish in any order, and the
    /// file keeps the last answer, so the next start does not ask GitHub.
    #[test]
    fn the_last_answer_to_check_new_versions_is_kept() {
        let dir = std::env::temp_dir().join(format!("lc-check-order-{}", std::process::id()));
        let file = dir.join("settings.json");
        let autostart = dir.join("autostart.desktop");
        let _ = fs::remove_dir_all(&dir);
        let written = AtomicU64::new(0);
        let write = |generation, on| set_check_newest(&written, generation, &file, on).unwrap();
        // "On" was 1 and "off" 2; "off" finished first.
        write(2, false);
        write(1, true);
        assert_eq!(
            versions_state_in(&file, &autostart).check,
            Some(false),
            "still off"
        );
        // On again later: written.
        write(3, true);
        assert_eq!(versions_state_in(&file, &autostart).check, Some(true));
        write(4, false);
        assert_eq!(versions_state_in(&file, &autostart).check, Some(false));
        let _ = fs::remove_dir_all(&dir);
    }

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

    #[test]
    fn remembers_the_experimental_fans_and_keeps_the_settings() {
        let dir = std::env::temp_dir().join(format!("lc-fans-test-{}", std::process::id()));
        let file = dir.join("settings.json");
        let _ = fs::remove_dir_all(&dir);
        assert!(experimental_fans_in(&file).is_empty());
        let s = AppSettings {
            sensor_refresh_seconds: 2,
            ..AppSettings::default()
        };
        save_to(&file, &s).unwrap();
        close_notice_in(&file, "83F5").unwrap();
        let entry = |machine_type: &str, bios: &str, path: &str| FansOptIn {
            machine_type: machine_type.into(),
            bios: bios.into(),
            keys: [
                ("OTHER.17.04030001".to_owned(), path.to_owned()),
                ("OTHER.17.04030002".to_owned(), path.to_owned()),
            ]
            .into(),
        };
        let a = entry("83F5", "Q7CN90WW", "0123456789abcdef0123456789abcdef");
        let b = entry("83KY", "Q7CN92WW", "fedcba9876543210fedcba9876543210");
        set_experimental_fans_in(&file, "83F5", Some(&a)).unwrap();
        set_experimental_fans_in(&file, "83KY", Some(&b)).unwrap();
        assert_eq!(experimental_fans_in(&file), [a.clone(), b.clone()]);
        // Turned on again for another BIOS: the entry is replaced, not added.
        let newer = entry("83F5", "Q7CN91WW", "00112233445566778899aabbccddeeff");
        set_experimental_fans_in(&file, "83F5", Some(&newer)).unwrap();
        assert_eq!(experimental_fans_in(&file), [b.clone(), newer]);
        // Turned off.
        set_experimental_fans_in(&file, "83F5", None).unwrap();
        assert_eq!(experimental_fans_in(&file), std::slice::from_ref(&b));
        // Everything else is kept, and a save of the settings keeps the entries.
        assert_eq!(load_from(&file), s);
        assert_eq!(closed_notices_in(&file), ["83F5"]);
        save_to(&file, &AppSettings::default()).unwrap();
        assert_eq!(experimental_fans_in(&file), [b], "kept by a save");

        // What can't be read counts as none, and stays in the file.
        fs::write(
            &file,
            r#"{"experimental_fans": [
                {"machine_type": "83F5", "bios": "Q7CN90WW", "keys": {}},
                {"machine_type": "83F5", "bios": "Q7CN90WW", "keys": {"OTHER.17.04030001": 1}},
                {"machine_type": "", "bios": "Q7CN90WW", "keys": {"OTHER.17.04030001": "ab"}},
                {"bios": "Q7CN90WW", "keys": {"OTHER.17.04030001": "ab"}},
                "83F5",
                {"machine_type": "83KY", "bios": "Q7CN92WW", "keys": {"OTHER.17.04030001": "ab"}},
                {"machine_type": "83KY", "bios": "Q7CN93WW", "keys": {"OTHER.17.04030001": "cd"}}
            ]}"#,
        )
        .unwrap();
        let read = experimental_fans_in(&file);
        assert_eq!(read.len(), 1, "{read:?}");
        assert_eq!(read[0].bios, "Q7CN92WW", "the first of a machine type");
        set_experimental_fans_in(&file, "83KY", None).unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(raw[EXPERIMENTAL_FANS].as_array().unwrap().len(), 5);
        fs::write(&file, r#"{"experimental_fans": "yes"}"#).unwrap();
        assert!(experimental_fans_in(&file).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The switch turned on, then off at once: the two writes may finish in any order, and the
    /// file keeps the last choice, so the fans stay off at the next start.
    #[test]
    fn the_last_choice_of_experimental_fans_is_kept() {
        let dir = std::env::temp_dir().join(format!("lc-fans-order-{}", std::process::id()));
        let file = dir.join("settings.json");
        let _ = fs::remove_dir_all(&dir);
        let entry = FansOptIn {
            machine_type: "83F5".into(),
            bios: "Q7CN90WW".into(),
            keys: [(
                "OTHER.17.04030001".to_owned(),
                "0123456789abcdef0123456789abcdef".to_owned(),
            )]
            .into(),
        };
        let written = AtomicU64::new(0);
        let write = |generation, entry: Option<&FansOptIn>| {
            set_experimental_fans_newest(&written, generation, &file, "83F5", entry).unwrap();
        };
        // "On" was 1 and "off" 2; "off" finished first.
        write(2, None);
        write(1, Some(&entry));
        assert!(experimental_fans_in(&file).is_empty(), "still off");
        // On again later: written.
        write(3, Some(&entry));
        assert_eq!(experimental_fans_in(&file), std::slice::from_ref(&entry));
        // In order, each one is written.
        write(4, None);
        assert!(experimental_fans_in(&file).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
