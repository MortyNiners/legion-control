//! The user's processes: which games run, which desktop apps run (from the systemd scope the
//! desktop puts every launched app in, e.g. `app-gnome-org.mozilla.firefox-4242.scope`), and
//! closing apps with SIGTERM; also the app names for the Dashboard's CPU and memory use. Only the
//! user's own processes are looked at or signalled. Runs on worker threads (it reads `/proc`), never
//! on the GTK main loop.

use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{
    library,
    model::{Game, GameKey, RunningApp, valid_app_id},
    strings,
};

/// How long an app may take to end after SIGTERM before it counts as still open.
const CLOSE_WAIT: Duration = Duration::from_secs(8);

/// Our own desktop id: never listed, never closed.
const SELF_ID: &str = legion_control_core::ids::APP_ID;

#[derive(Clone, Debug, Default)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub comm: String,
    pub exe: Option<PathBuf>,
    pub args: Vec<String>,
    /// Last component of the cgroup path (the systemd unit) and the full path.
    pub unit: Option<String>,
    pub cgroup: Option<String>,
    pub steam_app: Option<u32>,
}

/// Desktop file id of a systemd unit an app was launched in, or `None` for other units.
///
/// * `app-<launcher>-<id>-<n>.scope` (GNOME Shell, GLib, Flatpak: `app-flatpak-<id>-<n>.scope`)
/// * `app-<id>-<n>.scope` (Chromium and Electron apps move themselves into such a scope right
///   after the desktop started them, so the launcher's scope is left without the app)
/// * `app-<launcher>-<id>@<n>.service` or `app-<id>@<n>.service` (D-Bus activation)
/// * `app-<id>@autostart.service` (XDG autostart)
/// * `snap.<snap>.<app>-<uuid>.scope` (snaps; their desktop files are named `<snap>_<app>`)
///
/// systemd escapes `-` inside the id as `\x2d`.
pub fn app_id_of_unit(unit: &str) -> Option<String> {
    if let Some(r) = unit.strip_prefix("snap.") {
        let (snap, r) = r.strip_suffix(".scope")?.split_once('.')?;
        // "-" and the 36 characters of the UUID.
        let app = r.get(..r.len().checked_sub(37)?)?;
        let id = format!("{snap}_{app}");
        return (!app.is_empty() && valid_app_id(&id)).then_some(id);
    }
    let rest = unit.strip_prefix("app-")?;
    let without_launcher = |r: &str| r.split_once('-').map_or(r, |(_, id)| id).to_owned();
    let id = if let Some(r) = rest.strip_suffix("@autostart.service") {
        r.to_owned()
    } else if let Some(r) = rest.strip_suffix(".scope") {
        without_launcher(r.rsplit_once('-')?.0)
    } else {
        without_launcher(rest.strip_suffix(".service")?.rsplit_once('@')?.0)
    };
    let id = unescape(&id);
    valid_app_id(&id).then_some(id)
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("\\x") {
        out.push_str(&rest[..i]);
        let hex = rest
            .get(i + 2..i + 4)
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(char::from(b));
                rest = &rest[i + 4..];
            }
            None => {
                out.push_str("\\x");
                rest = &rest[i + 2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The name of the app behind `cgroup`, a child of the user's `app.slice`; `known`: [`known_apps`].
/// What runs in a terminal counts as the terminal. `None` for the desktop's own services and
/// helpers, and for commands of a snap that is no desktop app.
pub fn app_name(cgroup: &str, known: &[Entry]) -> Option<String> {
    if let Some(game) = steam_game(cgroup) {
        let entry = known.iter().find(|e| e.id == game);
        return Some(entry.map_or_else(|| strings::STEAM_GAME().to_owned(), |e| e.name.clone()));
    }
    let slice = cgroup
        .strip_prefix("app-")
        .and_then(|r| r.strip_suffix(".slice"))
        .map(unescape);
    let id = match slice.as_deref() {
        // Where VTE puts the shells, whichever terminal started them.
        Some("org.gnome.vte") => "org.gnome.Terminal".to_owned(),
        // dbus-broker has a slice for what it starts: "dbus-:1.2-org.gnome.Nautilus".
        Some(id) => id
            .strip_prefix("dbus-:")
            .and_then(|r| r.split_once('-'))
            .map_or(id, |(_, name)| name)
            .to_owned(),
        None if cgroup.starts_with("ptyxis-spawn-") => "org.gnome.Ptyxis".to_owned(),
        None => shown_id(app_id_of_unit(cgroup)?, known),
    };
    match known.iter().find(|e| e.id == id) {
        Some(entry) => entry.shown.then(|| entry.name.clone()),
        None if slice.is_some() || cgroup.starts_with("snap.") => None,
        // Not installed (any more): the last part of "com.example.App".
        None => id.rsplit('.').next().map(str::to_owned),
    }
}

/// The [`Entry::id`] that [`known_apps`] gives the game in `app-steam-app<id>-<pid>.scope`.
fn steam_game(cgroup: &str) -> Option<&str> {
    let scope = cgroup.strip_prefix("app-")?.strip_suffix(".scope")?;
    let (game, _) = scope.rsplit_once('-')?;
    let id = game.strip_prefix("steam-app")?;
    id.parse::<u32>().is_ok().then_some(game)
}

/// The name of the app that a process belongs to which has no cgroup of its own: one that D-Bus
/// started, such as Files, or that was opened from there. `proc` is its directory in `/proc`. `None`
/// for the desktop's own services.
pub fn app_name_of_process(proc: &Path, known: &[Entry]) -> Option<String> {
    // GLib tells a program, and with it its helpers, which entry it was started from.
    let environ = std::fs::read(proc.join("environ")).unwrap_or_default();
    let entry = variable(&environ, "GIO_LAUNCHED_DESKTOP_FILE")
        .and_then(|file| Path::new(file).file_stem()?.to_str())
        .map(|id| shown_id(id.to_owned(), known))
        .and_then(|id| known.iter().find(|e| e.id == id));
    if let Some(entry) = entry {
        return entry.shown.then(|| entry.name.clone());
    }
    let exe = std::fs::read_link(proc.join("exe")).ok()?;
    let program = exe.file_name()?;
    let runs_it = |e: &Entry| {
        let command = e.command.split_whitespace().next();
        command.and_then(|c| Path::new(c).file_name()) == Some(program)
    };
    match known.iter().find(|e| e.shown && runs_it(e)) {
        Some(entry) => Some(entry.name.clone()),
        // Not from a package, so the user put it there: an AppImage, for example.
        None => (!exe.starts_with("/usr") && !exe.starts_with("/snap"))
            .then(|| program.to_string_lossy().into_owned()),
    }
}

/// A Windows path from a Wine command line as a Unix path (`Z:\games\x.exe` → `/games/x.exe`).
fn unix_path(arg: &str) -> PathBuf {
    let a = arg.replace('\\', "/");
    let a = a
        .strip_prefix("Z:")
        .or_else(|| a.strip_prefix("z:"))
        .unwrap_or(&a);
    PathBuf::from(a)
}

/// Which games of `library` (and of the user's manual list in it) `proc` belongs to.
pub fn matches(game: &Game, p: &Proc) -> bool {
    match &game.key {
        GameKey::Steam(id) => p.steam_app == Some(*id),
        GameKey::Folder(dir) => {
            p.exe.as_ref().is_some_and(|e| e.starts_with(dir))
                || p.args.iter().any(|a| unix_path(a).starts_with(dir))
        }
        GameKey::App(id) => p.unit.as_deref().and_then(app_id_of_unit).as_deref() == Some(id),
    }
}

/// The games running now: library and manual games matched against the processes, Steam games
/// that are not in the library (by `SteamAppId`), and the processes registered with GameMode.
pub fn running_games(library: &[Game], procs: &[Proc], gamemode: &[u32]) -> Vec<RunningGame> {
    let mut out: Vec<RunningGame> = Vec::new();
    for g in library {
        if procs.iter().any(|p| matches(g, p)) {
            out.push(RunningGame {
                name: g.name.clone(),
                key: Some(g.key.clone()),
            });
        }
    }
    let known_steam: BTreeSet<u32> = library
        .iter()
        .filter_map(|g| match g.key {
            GameKey::Steam(id) => Some(id),
            _ => None,
        })
        .collect();
    let mut unknown_steam = BTreeSet::new();
    for p in procs {
        if let Some(id) = p.steam_app.filter(|id| !known_steam.contains(id))
            && unknown_steam.insert(id)
        {
            out.push(RunningGame {
                name: strings::steam_app(id),
                key: Some(GameKey::Steam(id)),
            });
        }
    }
    for pid in gamemode {
        let Some(p) = procs.iter().find(|p| p.pid == *pid) else {
            continue;
        };
        if library.iter().any(|g| matches(g, p)) || p.steam_app.is_some() {
            continue;
        }
        out.push(RunningGame {
            name: p.comm.clone(),
            key: None,
        });
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningGame {
    pub name: String,
    pub key: Option<GameKey>,
}

// ---- reading /proc --------------------------------------------------------------------------

pub fn uid() -> u32 {
    // SAFETY: getuid has no failure mode.
    unsafe { libc::getuid() }
}

fn read_string(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn ppid_of(stat: &str) -> Option<u32> {
    // "pid (comm) state ppid …": comm may contain spaces and parentheses.
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(1)?.parse().ok()
}

/// The value of `name` in a process's `environ`.
fn variable<'a>(environ: &'a [u8], name: &str) -> Option<&'a str> {
    let value = environ
        .split(|&c| c == 0)
        .find_map(|kv| kv.strip_prefix(name.as_bytes())?.strip_prefix(b"="))?;
    std::str::from_utf8(value).ok()
}

/// The user's own processes. `environ` is read only to find `SteamAppId`.
pub fn processes() -> Vec<Proc> {
    let me = uid();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in dir.filter_map(|e| e.ok()) {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let base = entry.path();
        if std::fs::metadata(&base).map(|m| m.uid()).ok() != Some(me) {
            continue;
        }
        let Some(stat) = read_string(&base.join("stat")) else {
            continue;
        };
        let comm = read_string(&base.join("comm"))
            .map(|c| c.trim_end().to_owned())
            .unwrap_or_default();
        let args: Vec<String> = std::fs::read(base.join("cmdline"))
            .map(|b| {
                b.split(|&c| c == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect()
            })
            .unwrap_or_default();
        if args.is_empty() {
            continue; // kernel threads and zombies
        }
        let cgroup = read_string(&base.join("cgroup")).and_then(|c| {
            c.lines()
                .find_map(|l| l.strip_prefix("0::"))
                .map(str::to_owned)
        });
        let unit = cgroup
            .as_deref()
            .and_then(|c| c.rsplit('/').next())
            .map(str::to_owned);
        let steam_app = std::fs::read(base.join("environ"))
            .ok()
            .and_then(|env| variable(&env, "SteamAppId")?.parse::<u32>().ok())
            .filter(|&id| id != 0);
        out.push(Proc {
            pid,
            ppid: ppid_of(&stat).unwrap_or(0),
            comm,
            exe: std::fs::read_link(base.join("exe")).ok(),
            args,
            unit,
            cgroup,
            steam_app,
        });
    }
    out
}

/// An installed desktop entry, as far as telling apps apart needs it.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub id: String,
    pub name: String,
    /// `Exec=` without field codes (`%U`).
    pub command: String,
    pub shown: bool,
}

/// The installed desktop entries.
pub fn entries() -> Vec<Entry> {
    use gtk::{gio, prelude::*};
    gio::AppInfo::all()
        .iter()
        .filter_map(|i| {
            Some(Entry {
                id: i.id()?.strip_suffix(".desktop")?.to_owned(),
                name: i.name().to_string(),
                command: command_of(&i.commandline()?.to_string_lossy()),
                shown: i.should_show(),
            })
        })
        .collect()
}

/// What [`app_name`] looks names up in: the installed entries, the helpers that the system starts
/// with the desktop, and the Steam games.
pub fn known_apps() -> Vec<Entry> {
    let mut known = entries();
    let helpers = autostart_ids(&gtk::glib::system_config_dirs());
    for id in helpers {
        if !known.iter().any(|e| e.id == id) {
            known.push(Entry {
                id,
                ..Entry::default()
            });
        }
    }
    let games = library::steam_games(&gtk::glib::home_dir());
    known.extend(games.into_iter().filter_map(|g| match g.key {
        GameKey::Steam(id) => Some(Entry {
            id: format!("steam-app{id}"),
            name: g.name,
            shown: true,
            ..Entry::default()
        }),
        _ => None,
    }));
    known
}

/// The desktop ids in the `autostart` folders of `config_dirs`.
fn autostart_ids(config_dirs: &[PathBuf]) -> Vec<String> {
    config_dirs
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir.join("autostart")).ok())
        .flatten()
        .filter_map(|file| {
            let name = file.ok()?.file_name();
            Some(name.to_str()?.strip_suffix(".desktop")?.to_owned())
        })
        .collect()
}

fn command_of(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|w| !w.starts_with('%'))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The entry the user knows an app by. Some apps run under a second, hidden entry: Chrome is
/// `google-chrome` in the app grid and `com.google.Chrome` in its own scope, both with the same
/// command.
fn shown_id(id: String, entries: &[Entry]) -> String {
    let Some(own) = entries.iter().find(|e| e.id == id).filter(|e| !e.shown) else {
        return id;
    };
    entries
        .iter()
        .find(|e| e.shown && !e.command.is_empty() && e.command == own.command)
        .map_or(id, |e| e.id.clone())
}

/// Groups processes by the desktop app whose scope they run in (ours excluded).
pub fn apps_of<'a>(procs: &'a [Proc], entries: &[Entry]) -> BTreeMap<String, Vec<&'a Proc>> {
    let mut map: BTreeMap<String, Vec<&Proc>> = BTreeMap::new();
    for p in procs {
        if let Some(id) = p.unit.as_deref().and_then(app_id_of_unit) {
            let id = shown_id(id, entries);
            if id != SELF_ID {
                map.entry(id).or_default().push(p);
            }
        }
    }
    map
}

/// The processes of an app that were not started by another process of the same app (its
/// main processes): those get SIGTERM, and they end their own children.
pub fn roots<'a>(procs: &[&'a Proc]) -> Vec<&'a Proc> {
    let pids: BTreeSet<u32> = procs.iter().map(|p| p.pid).collect();
    procs
        .iter()
        .copied()
        .filter(|p| !pids.contains(&p.ppid))
        .collect()
}

fn memory_of(cgroups: &BTreeSet<&str>) -> Option<u64> {
    let mut total = None;
    for cg in cgroups {
        let path = format!("/sys/fs/cgroup{cg}/memory.current");
        if let Some(v) = read_string(Path::new(&path)).and_then(|s| s.trim().parse::<u64>().ok()) {
            *total.get_or_insert(0) += v;
        }
    }
    total
}

/// Desktop apps running now, with name, description and memory, sorted by name.
pub fn running_apps() -> Vec<RunningApp> {
    use gtk::{gio, prelude::*};
    let procs = processes();
    let installed = gio::AppInfo::all();
    let mut apps: Vec<RunningApp> = apps_of(&procs, &entries())
        .into_iter()
        .filter_map(|(id, ps)| {
            let file = format!("{id}.desktop");
            let info = installed
                .iter()
                .find(|i| i.id().is_some_and(|i| i == file.as_str()))?;
            if !info.should_show() {
                return None;
            }
            let note = info
                .description()
                .map(|d| d.to_string())
                .unwrap_or_default();
            let cgroups: BTreeSet<&str> = ps.iter().filter_map(|p| p.cgroup.as_deref()).collect();
            Some(RunningApp {
                app_id: id,
                name: info.name().to_string(),
                note,
                memory_bytes: memory_of(&cgroups),
            })
        })
        .collect();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// Sends SIGTERM to the main processes of each app in `app_ids` that runs and waits up to
/// [`CLOSE_WAIT`] for them; returns the ids that really ended (those are started again later).
/// An app that stays open, e.g. to ask about unsaved work, is left alone. Never signals our own
/// process or another user's.
pub fn close_apps(app_ids: &[String]) -> Vec<String> {
    let procs = processes();
    let me = std::process::id();
    let mut closing: Vec<(String, Vec<libc::pid_t>)> = Vec::new();
    for (id, ps) in apps_of(&procs, &entries()) {
        if !app_ids.contains(&id) || ps.iter().any(|p| p.pid == me) {
            continue;
        }
        let mut pids = Vec::new();
        for p in roots(&ps) {
            let Ok(pid) = libc::pid_t::try_from(p.pid) else {
                continue;
            };
            // SAFETY: plain signal to a process of this user.
            if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
                tracing::info!("game tools: closing {id} (pid {pid})");
                pids.push(pid);
            }
        }
        if !pids.is_empty() {
            closing.push((id, pids));
        }
    }
    // SAFETY: signal 0 only checks that the process exists.
    let alive = |pid: &libc::pid_t| unsafe { libc::kill(*pid, 0) } == 0;
    let deadline = Instant::now() + CLOSE_WAIT;
    while closing.iter().any(|(_, p)| p.iter().any(alive)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    closing
        .into_iter()
        .filter_map(|(id, pids)| {
            if pids.iter().any(alive) {
                tracing::info!("game tools: {id} is still open");
                return None;
            }
            Some(id)
        })
        .collect()
}

/// The apps of `app_ids` that don't run now.
pub fn not_running(app_ids: Vec<String>) -> Vec<String> {
    let procs = processes();
    let running = apps_of(&procs, &entries());
    app_ids
        .into_iter()
        .filter(|id| !running.contains_key(id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::model::Source;

    #[test]
    fn units_to_app_ids() {
        let cases = [
            (
                "app-gnome-org.mozilla.firefox-4242.scope",
                Some("org.mozilla.firefox"),
            ),
            (
                "app-flatpak-com.discordapp.Discord-12345.scope",
                Some("com.discordapp.Discord"),
            ),
            ("app-gnome-code-99.scope", Some("code")),
            (
                "app-gnome-docker\\x2ddesktop-7.scope",
                Some("docker-desktop"),
            ),
            ("app-nextcloud@autostart.service", Some("nextcloud")),
            ("app-dbus\\x2d:1.2\\x2dorg.gnome.Nautilus@123.service", None),
            (
                "app-gnome-org.gnome.Nautilus@3.service",
                Some("org.gnome.Nautilus"),
            ),
            ("vte-spawn-1f2e.scope", None),
            ("session-2.scope", None),
            ("app-.scope", None),
            // Chromium and Electron apps name their own scope.
            (
                "app-com.google.Chrome-285548.scope",
                Some("com.google.Chrome"),
            ),
            (
                "snap.telegram-desktop.telegram-desktop-a37d7788-942b-4d80-8058-44474b974045.scope",
                Some("telegram-desktop_telegram-desktop"),
            ),
            ("snap.snapd-desktop-integration.x.service", None),
            ("snap.short.scope", None),
        ];
        for (unit, id) in cases {
            assert_eq!(app_id_of_unit(unit).as_deref(), id, "{unit}");
        }
    }

    #[test]
    fn ppid_from_stat() {
        assert_eq!(ppid_of("42 (my (odd) prog) S 7 42 42 0"), Some(7));
        assert_eq!(ppid_of("garbage"), None);
    }

    fn proc(pid: u32, ppid: u32, unit: &str) -> Proc {
        Proc {
            pid,
            ppid,
            comm: format!("p{pid}"),
            unit: Some(unit.into()),
            args: vec!["x".into()],
            ..Proc::default()
        }
    }

    #[test]
    fn an_app_under_a_hidden_entry_is_known_by_the_shown_one() {
        let entry = |id: &str, exec: &str, shown| Entry {
            id: id.into(),
            name: format!("{id}'s name"),
            command: command_of(exec),
            shown,
        };
        let entries = [
            entry(
                "com.google.Chrome",
                "/usr/bin/google-chrome-stable %U",
                false,
            ),
            entry(
                "chrome-mail",
                "/usr/bin/google-chrome-stable --app-id=x",
                true,
            ),
            entry("google-chrome", "/usr/bin/google-chrome-stable %U", true),
            entry("hidden-helper", "/usr/bin/helper", false),
        ];
        let id = |id: &str| shown_id(id.into(), &entries);
        assert_eq!(id("com.google.Chrome"), "google-chrome");
        assert_eq!(id("google-chrome"), "google-chrome");
        assert_eq!(id("chrome-mail"), "chrome-mail");
        assert_eq!(id("hidden-helper"), "hidden-helper");
        assert_eq!(id("not-installed"), "not-installed");

        // The launcher's scope keeps only helpers; the browser runs in its own.
        let procs = [
            proc(7, 1, "app-gnome-google\\x2dchrome-5.scope"),
            proc(5, 1, "app-com.google.Chrome-5.scope"),
            proc(6, 5, "app-com.google.Chrome-5.scope"),
        ];
        let apps = apps_of(&procs, &entries);
        assert_eq!(apps.keys().collect::<Vec<_>>(), ["google-chrome"]);
        let main: Vec<u32> = roots(&apps["google-chrome"])
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(main, [7, 5]);
    }

    #[test]
    fn names_the_apps_of_cgroups() {
        let entry = |id: &str, name: &str, command: &str, shown| Entry {
            id: id.into(),
            name: name.into(),
            command: command.into(),
            shown,
        };
        let entries = [
            entry("com.google.Chrome", "Chrome (hidden)", "chrome", false),
            entry("google-chrome", "Google Chrome", "chrome", true),
            entry("org.gnome.Ptyxis", "Terminal", "ptyxis", true),
            entry(
                "org.gnome.Terminal",
                "GNOME Terminal",
                "gnome-terminal",
                true,
            ),
            entry("telegram-desktop_telegram-desktop", "Telegram", "t", true),
            entry("org.gnome.Nautilus", "Files", "nautilus", true),
            entry("org.gnome.Zenity", "Zenity", "zenity", false),
            entry("steam-app2638890", "Hades II", "", true),
            // Only in /etc/xdg/autostart.
            entry("update-notifier", "", "", false),
        ];
        for (cgroup, name) in [
            ("app-com.google.Chrome-562139.scope", Some("Google Chrome")),
            (
                "app-gnome-google\\x2dchrome-562139.scope",
                Some("Google Chrome"),
            ),
            (
                "snap.telegram-desktop.telegram-desktop-03d195bf-f41d-484c-b579-2a9475929aba.scope",
                Some("Telegram"),
            ),
            // The shells, and everything started in them.
            (
                "ptyxis-spawn-6b6b0960-b7b0-48f0-a6c1-fdcb73e24623.scope",
                Some("Terminal"),
            ),
            ("app-org.gnome.Terminal.slice", Some("GNOME Terminal")),
            ("app-org.gnome.vte.slice", Some("GNOME Terminal")),
            (
                "app-dbus\\x2d:1.2\\x2dorg.gnome.Nautilus.slice",
                Some("Files"),
            ),
            // Started, then uninstalled.
            ("app-gnome-com.example.Player-7.scope", Some("Player")),
            // Steam's games; a program that was added to Steam has an id of its own making.
            ("app-steam-app2638890-785182.scope", Some("Hades II")),
            (
                "app-steam-app3248810358-785182.scope",
                Some(strings::STEAM_GAME()),
            ),
            ("app-gnome-steam-37007.scope", Some("steam")),
            // The desktop itself.
            ("app-gnome-update\\x2dnotifier-6739.scope", None),
            ("app-gnome-org.gnome.Zenity-8.scope", None),
            ("app-dbus\\x2d:1.2\\x2dorg.a11y.atspi.Registry.slice", None),
            // A command, not an app.
            (
                "snap.canonical-livepatch.canonical-livepatch-\
                 faf163c4-211e-4817-af75-2a9475929aba.scope",
                None,
            ),
            ("app-gnome\\x2dsession\\x2dmanager.slice", None),
            ("evolution-calendar-factory.service", None),
            ("ssh-agent.socket", None),
        ] {
            assert_eq!(app_name(cgroup, &entries).as_deref(), name, "{cgroup}");
        }
    }

    #[test]
    fn helpers_come_from_the_autostart_folders() {
        let dir = std::env::temp_dir().join(format!("legion-control-xdg-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("autostart")).unwrap();
        for file in ["update-notifier.desktop", "README"] {
            std::fs::write(dir.join("autostart").join(file), "").unwrap();
        }
        let ids = autostart_ids(&["/nowhere".into(), dir.clone()]);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(ids, ["update-notifier"]);
    }

    #[test]
    fn names_the_apps_that_d_bus_started() {
        let root = std::env::temp_dir().join(format!("legion-control-bus-{}", std::process::id()));
        let entry = |id: &str, name: &str, exec: &str, shown| Entry {
            id: id.into(),
            name: name.into(),
            command: command_of(exec),
            shown,
        };
        let known = [
            entry("org.gnome.Nautilus", "Files", "nautilus -w %U", true),
            entry("vlc", "VLC", "/usr/bin/vlc %U", true),
            entry("libreoffice-calc", "Calc", "libreoffice --calc %U", true),
            entry("org.gnome.Helper", "Helper", "helper", false),
        ];
        let launched = "A=1\0GIO_LAUNCHED_DESKTOP_FILE=/usr/share/applications/";
        for (i, (exe, from, name)) in [
            ("/usr/bin/nautilus", None, Some("Files")),
            // Opened from Files, with what it runs itself.
            ("/usr/bin/vlc", Some("vlc"), Some("VLC")),
            (
                "/usr/lib/libreoffice/program/soffice.bin",
                Some("libreoffice-calc"),
                Some("Calc"),
            ),
            ("/usr/bin/vlc", Some("gone"), Some("VLC")),
            (
                "/tmp/.mount_PrintX/bin/PrintStudio",
                None,
                Some("PrintStudio"),
            ),
            // The desktop itself.
            ("/usr/bin/dbus-daemon", None, None),
            ("/usr/libexec/goa-daemon", None, None),
            ("/usr/bin/helper", Some("org.gnome.Helper"), None),
        ]
        .into_iter()
        .enumerate()
        {
            let proc = root.join(i.to_string());
            std::fs::create_dir_all(&proc).unwrap();
            std::os::unix::fs::symlink(exe, proc.join("exe")).unwrap();
            let environ = from.map_or_else(String::new, |id| format!("{launched}{id}.desktop\0B="));
            std::fs::write(proc.join("environ"), environ).unwrap();
            assert_eq!(app_name_of_process(&proc, &known).as_deref(), name, "{exe}");
        }
        assert_eq!(app_name_of_process(&root.join("gone"), &known), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Read-only, on a real desktop: lists the running apps as the Add dialog shows them.
    #[test]
    #[ignore = "reads this session's processes"]
    fn live_apps() {
        for a in running_apps() {
            println!("app {} = {}", a.app_id, a.name);
        }
    }

    #[test]
    fn apps_and_their_main_processes() {
        let ff = "app-gnome-org.mozilla.firefox-1.scope";
        let procs = [
            proc(10, 1, ff),
            proc(11, 10, ff),
            proc(12, 10, ff),
            proc(
                20,
                1,
                "app-gnome-io.github.legioncontrol.LegionControl-3.scope",
            ),
            proc(30, 1, "session-2.scope"),
        ];
        let apps = apps_of(&procs, &[]);
        assert_eq!(apps.keys().collect::<Vec<_>>(), ["org.mozilla.firefox"]);
        let roots: Vec<u32> = roots(&apps["org.mozilla.firefox"])
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(roots, [10]);
    }

    fn game(name: &str, key: GameKey) -> Game {
        Game {
            name: name.into(),
            source: Source::Steam,
            detail: String::new(),
            key,
        }
    }

    #[test]
    fn running_games_from_steam_folders_apps_and_gamemode() {
        let library = [
            game("Cyberpunk 2077", GameKey::Steam(1_091_500)),
            game("Diablo", GameKey::Folder("/g/diablo".into())),
            game("OBS", GameKey::App("com.obsproject.Studio".into())),
            game("Idle", GameKey::Steam(1)),
        ];
        let mut steam = proc(100, 1, "app-gnome-steam-5.scope");
        steam.steam_app = Some(1_091_500);
        let mut other_steam = proc(101, 1, "app-gnome-steam-5.scope");
        other_steam.steam_app = Some(570);
        let mut wine = proc(200, 1, "app-gnome-net.lutris.Lutris-9.scope");
        wine.args = vec!["wine".into(), "Z:\\g\\diablo\\d4.exe".into()];
        let obs = proc(300, 1, "app-flatpak-com.obsproject.Studio-4.scope");
        let mut gm = proc(400, 1, "vte-spawn-1.scope");
        gm.comm = "supertux2".into();
        let procs = [steam, other_steam, wine, obs, gm];

        let names: Vec<String> = running_games(&library, &procs, &[400, 100])
            .into_iter()
            .map(|g| g.name)
            .collect();
        assert_eq!(
            names,
            [
                "Cyberpunk 2077",
                "Diablo",
                "OBS",
                "Steam app 570",
                "supertux2"
            ]
        );
        assert!(running_games(&library, &[], &[400]).is_empty());
    }

    #[test]
    fn wine_paths() {
        assert_eq!(unix_path("Z:\\games\\x.exe"), PathBuf::from("/games/x.exe"));
        assert_eq!(unix_path("/opt/a"), PathBuf::from("/opt/a"));
    }
}
