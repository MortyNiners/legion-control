//! What the Game tools page and its dialog list (pure, tested without GTK).

use super::strings;
use crate::games::{
    model::{AppRef, Game, GameKey, RunningApp, Source, initial},
    procs::RunningGame,
    strings as launchers,
};

/// Rows shown before "+ N more".
pub const COLLAPSED_ROWS: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tag {
    Running,
    Source(&'static str),
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameRow {
    pub name: String,
    pub initial: String,
    pub detail: String,
    pub tag: Tag,
    /// The app id of a game the user added (it gets a remove button).
    pub removable: Option<String>,
}

fn source_label(s: Source) -> &'static str {
    match s {
        Source::Steam => launchers::STEAM,
        Source::Lutris => launchers::LUTRIS,
        Source::Heroic => launchers::HEROIC,
        Source::Manual => strings::MANUAL(),
    }
}

/// The Detected games list: running games first, then the launchers' games, then the ones the
/// user added (always shown, so they can be removed). Collapsed, at most [`COLLAPSED_ROWS`]
/// rows; the second value is how many are hidden.
pub fn game_rows(
    library: &[Game],
    manual: &[AppRef],
    running: &[RunningGame],
    expanded: bool,
) -> (Vec<GameRow>, usize) {
    let is_running = |key: &GameKey| running.iter().any(|r| r.key.as_ref() == Some(key));
    let manual_keys: Vec<GameKey> = manual
        .iter()
        .map(|a| GameKey::App(a.app_id.clone()))
        .collect();

    let mut first: Vec<GameRow> = Vec::new();
    let mut rest: Vec<GameRow> = Vec::new();
    // Running games no list knows (GameMode clients, Steam apps without a manifest).
    for r in running {
        let known = r
            .key
            .as_ref()
            .is_some_and(|k| library.iter().any(|g| &g.key == k) || manual_keys.contains(k));
        if !known {
            first.push(GameRow {
                name: r.name.clone(),
                initial: initial(&r.name),
                detail: strings::RUNNING_NOW().into(),
                tag: Tag::Running,
                removable: None,
            });
        }
    }
    for g in library {
        let running = is_running(&g.key);
        let row = GameRow {
            name: g.name.clone(),
            initial: initial(&g.name),
            detail: g.detail.clone(),
            tag: if running {
                Tag::Running
            } else {
                Tag::Source(source_label(g.source))
            },
            removable: None,
        };
        if running {
            first.push(row);
        } else {
            rest.push(row);
        }
    }
    first.append(&mut rest);
    let others = first;

    let manual_rows: Vec<GameRow> = manual
        .iter()
        .zip(&manual_keys)
        .map(|(a, key)| GameRow {
            name: a.name.clone(),
            initial: initial(&a.name),
            detail: strings::ADDED_BY_YOU().into(),
            tag: if is_running(key) {
                Tag::Running
            } else {
                Tag::Manual
            },
            removable: Some(a.app_id.clone()),
        })
        .collect();

    let room = if expanded {
        others.len()
    } else {
        COLLAPSED_ROWS
            .saturating_sub(manual_rows.len())
            .min(others.len())
    };
    let hidden = others.len() - room;
    let mut rows: Vec<GameRow> = others.into_iter().take(room).collect();
    rows.extend(manual_rows);
    (rows, hidden)
}

/// Running apps that are not in `taken` yet, for the Add apps dialog.
pub fn pickable(apps: &[RunningApp], taken: &[AppRef]) -> Vec<RunningApp> {
    apps.iter()
        .filter(|a| !taken.iter().any(|t| t.app_id == a.app_id))
        .cloned()
        .collect()
}

/// Whether an app matches the search text (name or id, case-insensitive).
pub fn matches(app: &RunningApp, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || app.name.to_lowercase().contains(&q) || app.app_id.to_lowercase().contains(&q)
}

pub fn to_ref(app: &RunningApp) -> AppRef {
    AppRef {
        app_id: app.app_id.clone(),
        name: app.name.clone(),
        note: app.note.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(name: &str, source: Source, id: u32) -> Game {
        Game {
            name: name.into(),
            source,
            detail: format!("{source:?}"),
            key: GameKey::Steam(id),
        }
    }

    fn app(id: &str, name: &str) -> AppRef {
        AppRef {
            app_id: id.into(),
            name: name.into(),
            note: String::new(),
        }
    }

    fn running(key: GameKey) -> RunningGame {
        RunningGame {
            name: "x".into(),
            key: Some(key),
        }
    }

    fn library(n: u32) -> Vec<Game> {
        (0..n)
            .map(|i| game(&format!("G{i}"), Source::Steam, i))
            .collect()
    }

    #[test]
    fn layout_running_first_manual_last() {
        let lib = library(11);
        let manual = [app("com.obsproject.Studio", "OBS Studio")];
        let (rows, hidden) = game_rows(&lib, &manual, &[running(GameKey::Steam(3))], false);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["G3", "G0", "G1", "G2", "OBS Studio"]);
        assert_eq!(hidden, 7);
        assert_eq!(rows[0].tag, Tag::Running);
        assert_eq!(rows[1].tag, Tag::Source("Steam"));
        assert_eq!(rows[4].tag, Tag::Manual);
        assert_eq!(rows[4].detail, strings::ADDED_BY_YOU());
        assert_eq!(rows[4].removable.as_deref(), Some("com.obsproject.Studio"));
        assert_eq!(rows[4].initial, "O");

        let (all, hidden) = game_rows(&lib, &manual, &[], true);
        assert_eq!(all.len(), 12);
        assert_eq!(hidden, 0);
    }

    #[test]
    fn unknown_running_games_and_running_manual_games() {
        let manual = [app("com.obsproject.Studio", "OBS Studio")];
        let gm = RunningGame {
            name: "supertux2".into(),
            key: None,
        };
        let obs = running(GameKey::App("com.obsproject.Studio".into()));
        let (rows, hidden) = game_rows(&library(2), &manual, &[gm, obs], false);
        let summary: Vec<(&str, &Tag)> = rows.iter().map(|r| (r.name.as_str(), &r.tag)).collect();
        assert_eq!(
            summary,
            [
                ("supertux2", &Tag::Running),
                ("G0", &Tag::Source("Steam")),
                ("G1", &Tag::Source("Steam")),
                ("OBS Studio", &Tag::Running),
            ]
        );
        assert_eq!(rows[0].detail, strings::RUNNING_NOW());
        assert_eq!(hidden, 0);
        assert!(game_rows(&[], &[], &[], false).0.is_empty());
    }

    #[test]
    fn dialog_lists_and_search() {
        let mb = 1024 * 1024;
        let apps = [
            RunningApp {
                app_id: "com.discordapp.Discord".into(),
                name: "Discord".into(),
                note: "Chat".into(),
                memory_bytes: Some(612 * mb),
            },
            RunningApp {
                app_id: "org.mozilla.firefox".into(),
                name: "Firefox".into(),
                note: String::new(),
                memory_bytes: None,
            },
        ];
        let left = pickable(&apps, &[app("org.mozilla.firefox", "Firefox")]);
        assert_eq!(left.len(), 1);
        assert!(matches(&apps[0], ""));
        assert!(matches(&apps[0], " disc"));
        assert!(matches(&apps[0], "discordapp"));
        assert!(!matches(&apps[0], "fire"));
        assert_eq!(to_ref(&apps[0]).note, "Chat");
    }

    #[test]
    fn dialog_texts() {
        assert_eq!(strings::add_button(0, false), "Add");
        assert_eq!(strings::add_button(1, false), "Add 1 app");
        assert_eq!(strings::add_button(3, false), "Add 3 apps");
        assert_eq!(strings::add_button(2, true), "Add 2 games");
        assert_eq!(strings::selected(3, false), "3 selected");
        assert_eq!(strings::selected(1, true), "1 selected");
        let mb = 1024 * 1024;
        assert_eq!(strings::memory(612 * mb), "612 MB memory");
        assert_eq!(strings::memory(1126 * mb), "1.1 GB memory");
        assert_eq!(strings::memory(1843 * mb), "1.8 GB memory");
        assert_eq!(strings::more(7), "+ 7 more");
    }
}
