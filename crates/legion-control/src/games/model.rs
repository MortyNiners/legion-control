//! Game tools data: the user's settings (`$XDG_CONFIG_HOME/legion-control/games.json`), the
//! detected games and the running apps of the Add apps dialog. Pure besides `load` / `save`.

use std::{
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::overclock::InGames;

/// Where a game was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Steam,
    Lutris,
    Heroic,
    /// Added by the user from the running apps.
    Manual,
}

/// How a running process is recognised as this game.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GameKey {
    /// Steam sets `SteamAppId` in the environment of everything a game starts.
    Steam(u32),
    /// A process runs a file inside this folder (Heroic, Lutris).
    Folder(PathBuf),
    /// A process runs in the systemd scope of this desktop app (added by the user).
    App(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    pub name: String,
    pub source: Source,
    /// Caption under the name ("Steam · Proton", "Heroic · Epic", "Added by you").
    pub detail: String,
    pub key: GameKey,
}

/// A desktop app the user picked (to close when a game starts, or as a game).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRef {
    /// Desktop file id without `.desktop` (e.g. `org.mozilla.firefox`).
    pub app_id: String,
    pub name: String,
    #[serde(default)]
    pub note: String,
}

/// A desktop app running now (the Add apps dialog).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    pub app_id: String,
    pub name: String,
    /// Short description from the desktop file (kept as the note of a picked app).
    pub note: String,
    pub memory_bytes: Option<u64>,
}

/// One switch of "When a game starts".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Performance,
    SuperKey,
    Dnd,
}

impl Action {
    pub const ALL: [Self; 3] = [Self::Performance, Self::SuperKey, Self::Dnd];
}

/// What the app does when a game starts: the switches, and the GPU overclock of "Only in games".
/// Macros are not here, their mode belongs to the Macros page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Actions {
    pub performance: bool,
    pub overclock: bool,
    pub super_key: bool,
    pub dnd: bool,
}

impl Actions {
    fn switch(&mut self, action: Action) -> &mut bool {
        match action {
            Action::Performance => &mut self.performance,
            Action::SuperKey => &mut self.super_key,
            Action::Dnd => &mut self.dnd,
        }
    }

    pub fn is_on(mut self, action: Action) -> bool {
        *self.switch(action)
    }

    pub fn set(&mut self, action: Action, on: bool) {
        *self.switch(action) = on;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub actions: Actions,
    /// [`InGames::held`].
    pub overclock_held: bool,
    pub close_apps: Vec<AppRef>,
    pub manual_games: Vec<AppRef>,
}

impl Config {
    pub fn overclock(&self) -> InGames {
        InGames {
            chosen: self.actions.overclock,
            held: self.overclock_held,
        }
    }

    pub fn set_overclock(&mut self, app: InGames) {
        self.actions.overclock = app.chosen;
        self.overclock_held = app.held;
    }

    /// Something happens when a game starts.
    pub fn acts(&self) -> bool {
        self.actions != Actions::default() || !self.close_apps.is_empty()
    }

    pub fn manual_game_list(&self) -> Vec<Game> {
        self.manual_games
            .iter()
            .map(|a| Game {
                name: a.name.clone(),
                source: Source::Manual,
                detail: String::new(),
                key: GameKey::App(a.app_id.clone()),
            })
            .collect()
    }
}

/// Adds the apps that are not in `list` yet (by app id), keeping the order.
pub fn add_apps(list: &mut Vec<AppRef>, picked: Vec<AppRef>) {
    for app in picked {
        if !list.iter().any(|a| a.app_id == app.app_id) {
            list.push(app);
        }
    }
}

// ---- file format ----------------------------------------------------------------------------

const FILE_VERSION: u32 = 1;
pub const FILE_NAME: &str = "games.json";

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(default)]
    actions: Actions,
    #[serde(default)]
    overclock_held: bool,
    #[serde(default)]
    close_apps: Vec<AppRef>,
    #[serde(default)]
    manual_games: Vec<AppRef>,
}

pub fn to_json(c: &Config) -> String {
    serde_json::to_string_pretty(&File {
        version: FILE_VERSION,
        actions: c.actions,
        overclock_held: c.overclock_held,
        close_apps: c.close_apps.clone(),
        manual_games: c.manual_games.clone(),
    })
    .unwrap_or_default()
}

/// Anything unreadable gives the defaults (every action off, no apps).
pub fn from_json(text: &str) -> Config {
    match serde_json::from_str::<File>(text) {
        Ok(f) if f.version == FILE_VERSION => {
            let valid = |a: &AppRef| valid_app_id(&a.app_id);
            Config {
                actions: f.actions,
                overclock_held: f.overclock_held && f.actions.overclock,
                close_apps: f.close_apps.into_iter().filter(valid).collect(),
                manual_games: f.manual_games.into_iter().filter(valid).collect(),
            }
        }
        _ => Config::default(),
    }
}

/// Desktop file ids: letters, digits, `.`, `_`, `-` (no path separators).
pub fn valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub fn default_path() -> PathBuf {
    gtk::glib::user_config_dir()
        .join("legion-control")
        .join(FILE_NAME)
}

pub fn load(path: &Path) -> Config {
    std::fs::read_to_string(path)
        .map(|t| from_json(&t))
        .unwrap_or_default()
}

pub fn save(path: &Path, c: &Config) -> io::Result<()> {
    write_atomic(path, &to_json(c))
}

/// Writes `text` to a temporary file next to `path` and renames it over `path`.
pub fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// First letter or digit of a name, upper-case (the 32 px avatar tile).
pub fn initial(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> AppRef {
        AppRef {
            app_id: id.into(),
            name: name.into(),
            note: String::new(),
        }
    }

    #[test]
    fn json_round_trip_and_defaults() {
        let c = Config {
            actions: Actions {
                performance: true,
                overclock: true,
                ..Actions::default()
            },
            overclock_held: true,
            close_apps: vec![app("org.mozilla.firefox", "Firefox")],
            manual_games: vec![app("com.obsproject.Studio", "OBS Studio")],
        };
        assert_eq!(from_json(&to_json(&c)), c);
        assert_eq!(from_json("{"), Config::default());
        assert_eq!(from_json(r#"{"version":7}"#), Config::default());
        let partial = from_json(r#"{"version":1,"actions":{"dnd":true}}"#);
        assert!(partial.actions.dnd && !partial.actions.performance);
        // A file from before "Only in games".
        let older = from_json(r#"{"version":1,"actions":{"overclock":true}}"#);
        assert_eq!(
            older.overclock(),
            InGames {
                chosen: true,
                held: false
            }
        );
        let odd = from_json(r#"{"version":1,"overclock_held":true}"#);
        assert_eq!(odd.overclock(), InGames::default());
    }

    #[test]
    fn app_ids_are_validated() {
        assert!(valid_app_id("org.mozilla.firefox"));
        assert!(valid_app_id("code"));
        assert!(!valid_app_id(""));
        assert!(!valid_app_id("../evil"));
        assert!(!valid_app_id("a b"));
        let c = from_json(
            r#"{"version":1,"close_apps":[{"app_id":"../x","name":"x"},{"app_id":"ok","name":"Ok"}]}"#,
        );
        assert_eq!(c.close_apps, [app("ok", "Ok")]);
    }

    #[test]
    fn adding_apps_skips_duplicates() {
        let mut list = vec![app("a", "A")];
        add_apps(
            &mut list,
            vec![app("b", "B"), app("a", "A again"), app("b", "B")],
        );
        assert_eq!(list, [app("a", "A"), app("b", "B")]);
    }

    #[test]
    fn initials() {
        assert_eq!(initial("Cyberpunk 2077"), "C");
        assert_eq!(initial("  baldur"), "B");
        assert_eq!(initial("7 Days"), "7");
        assert_eq!(initial(""), "?");
    }
}
