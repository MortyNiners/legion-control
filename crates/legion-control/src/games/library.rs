//! Installed games of Steam, Lutris and Heroic, read from their own files (no launcher is
//! started). The parsers are pure and take the file text; [`scan`] does the reading and runs on
//! the games worker thread.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{
    model::{Game, GameKey, Source},
    strings,
};

/// Steam tools that are not games.
const STEAM_TOOLS: &[&str] = &[
    "Proton",
    "Steam Linux Runtime",
    "Steamworks Common Redistributables",
];

// ---- Valve KeyValues (libraryfolders.vdf, appmanifest_*.acf) --------------------------------

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Str(String),
    Open,
    Close,
}

fn vdf_tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => out.push(Token::Open),
            '}' => out.push(Token::Close),
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(other) => s.push(other),
                            None => break,
                        },
                        other => s.push(other),
                    }
                }
                out.push(Token::Str(s));
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Every `"key" "value"` pair at any depth, in file order (keys compared case-insensitively by
/// the callers, as Steam does).
fn vdf_pairs(text: &str) -> Vec<(String, String)> {
    let tokens = vdf_tokens(text);
    let mut pairs = Vec::new();
    let mut i = 0;
    while i + 1 < tokens.len() {
        if let (Token::Str(k), Token::Str(v)) = (&tokens[i], &tokens[i + 1]) {
            pairs.push((k.to_ascii_lowercase(), v.clone()));
            i += 2;
        } else {
            i += 1;
        }
    }
    pairs
}

/// Library folders listed in `libraryfolders.vdf`.
pub fn steam_library_paths(vdf: &str) -> Vec<PathBuf> {
    vdf_pairs(vdf)
        .into_iter()
        .filter(|(k, _)| k == "path")
        .map(|(_, v)| PathBuf::from(v))
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub struct SteamApp {
    pub appid: u32,
    pub name: String,
}

/// `appmanifest_<id>.acf`: the app id and its name; `None` for tools and broken files.
pub fn steam_manifest(acf: &str) -> Option<SteamApp> {
    let pairs = vdf_pairs(acf);
    let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let appid = get("appid")?.parse().ok()?;
    let name = get("name").filter(|n| !n.trim().is_empty())?;
    if STEAM_TOOLS.iter().any(|t| name.starts_with(t)) {
        return None;
    }
    Some(SteamApp { appid, name })
}

// ---- Heroic ---------------------------------------------------------------------------------

/// `legendaryConfig/legendary/installed.json`: `{ app_name: { title, install_path, … } }`.
pub fn heroic_epic(json: &str) -> Vec<(String, PathBuf)> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    map.values()
        .filter_map(|g| {
            let title = g.get("title")?.as_str()?.to_owned();
            let path = g.get("install_path")?.as_str()?;
            Some((title, PathBuf::from(path)))
        })
        .collect()
}

/// `gog_store/installed.json` (`{installed: [{appName, install_path}]}`) with titles from
/// `store_cache/gog_library.json` (`{games: [{app_name, title}]}`); the folder name otherwise.
pub fn heroic_gog(installed: &str, library: Option<&str>) -> Vec<(String, PathBuf)> {
    let titles: Vec<(String, String)> = library
        .and_then(|l| serde_json::from_str::<Value>(l).ok())
        .and_then(|v| v.get("games")?.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|g| {
            Some((
                g.get("app_name")?.as_str()?.to_owned(),
                g.get("title")?.as_str()?.to_owned(),
            ))
        })
        .collect();
    let Ok(v) = serde_json::from_str::<Value>(installed) else {
        return Vec::new();
    };
    v.get("installed")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|g| {
            let path = PathBuf::from(g.get("install_path")?.as_str()?);
            let id = g.get("appName").and_then(Value::as_str).unwrap_or_default();
            let title = titles
                .iter()
                .find(|(a, _)| a == id)
                .map(|(_, t)| t.clone())
                .or_else(|| Some(path.file_name()?.to_string_lossy().into_owned()))?;
            Some((title, path))
        })
        .collect()
}

/// `sideload_apps/library.json`: `{games: [{title, install: {executable}}]}`.
pub fn heroic_sideload(json: &str) -> Vec<(String, PathBuf)> {
    let Ok(v) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    v.get("games")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|g| {
            let title = g.get("title")?.as_str()?.to_owned();
            let exe = g.get("install")?.get("executable")?.as_str()?;
            Some((title, Path::new(exe).parent()?.to_owned()))
        })
        .collect()
}

// ---- Lutris ---------------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct LutrisGame {
    pub name: String,
    /// "Wine", "Linux", … from the runner section of the file.
    pub runner: Option<String>,
    pub folder: Option<PathBuf>,
}

/// A game file `<slug>-<timestamp>.yml`: the name from the slug, the runner from its top-level
/// section and the folder of `game: exe:`.
pub fn lutris_game(file_name: &str, yml: &str) -> Option<LutrisGame> {
    let stem = file_name.strip_suffix(".yml")?;
    let slug = match stem.rsplit_once('-') {
        Some((slug, ts)) if ts.chars().all(|c| c.is_ascii_digit()) => slug,
        _ => stem,
    };
    let name = slug
        .split('-')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ");
    if name.is_empty() {
        return None;
    }
    let mut runner = None;
    let mut folder = None;
    let mut section = "";
    for line in yml.lines() {
        if !line.starts_with(' ') && !line.starts_with('\t') {
            // A top-level key: `wine:` or `wine: {}`.
            if let Some((key, _)) = line.split_once(':') {
                section = key.trim();
                let known = matches!(section, "game" | "system" | "name" | "slug" | "");
                if !known && runner.is_none() && !section.contains(' ') {
                    runner = Some(runner_name(section));
                }
            }
            continue;
        }
        if section == "game"
            && let Some(v) = line.trim().strip_prefix("exe:")
        {
            let v = v.trim().trim_matches(['"', '\'']);
            folder = Path::new(v)
                .parent()
                .filter(|p| p.is_absolute())
                .map(Path::to_owned);
        }
    }
    Some(LutrisGame {
        name,
        runner,
        folder,
    })
}

fn runner_name(key: &str) -> String {
    match key {
        "wine" => "Wine".into(),
        "linux" => "Linux".into(),
        "steam" => "Steam".into(),
        "dosbox" => "DOSBox".into(),
        other => {
            let mut c = other.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        }
    }
}

// ---- scanning -------------------------------------------------------------------------------

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn steam_roots(home: &Path) -> Vec<PathBuf> {
    [
        ".local/share/Steam",
        ".steam/steam",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam",
        "snap/steam/common/.local/share/Steam",
    ]
    .iter()
    .map(|p| home.join(p))
    .collect()
}

/// The installed Steam games, by name.
pub fn steam_games(home: &Path) -> Vec<Game> {
    let mut libraries: Vec<PathBuf> = Vec::new();
    for root in steam_roots(home) {
        let Some(vdf) = read(&root.join("steamapps/libraryfolders.vdf")) else {
            continue;
        };
        for lib in steam_library_paths(&vdf).into_iter().chain([root]) {
            let canonical = lib.canonicalize().unwrap_or(lib);
            if !libraries.contains(&canonical) {
                libraries.push(canonical);
            }
        }
    }
    let mut found: Vec<Game> = Vec::new();
    for lib in libraries {
        let apps = lib.join("steamapps");
        let Ok(dir) = std::fs::read_dir(&apps) else {
            continue;
        };
        for entry in dir.filter_map(|e| e.ok()) {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(name.starts_with("appmanifest_") && name.ends_with(".acf")) {
                continue;
            }
            let Some(app) = read(&entry.path()).as_deref().and_then(steam_manifest) else {
                continue;
            };
            if found.iter().any(|g| g.key == GameKey::Steam(app.appid)) {
                continue;
            }
            let proton = apps.join("compatdata").join(app.appid.to_string()).is_dir();
            found.push(Game {
                name: app.name,
                source: Source::Steam,
                detail: if proton {
                    strings::STEAM_PROTON.into()
                } else {
                    strings::STEAM.into()
                },
                key: GameKey::Steam(app.appid),
            });
        }
    }
    found.sort_by_key(|g| g.name.to_lowercase());
    found
}

fn scan_lutris(home: &Path, games: &mut Vec<Game>) {
    let mut found: Vec<Game> = Vec::new();
    for dir in [".local/share/lutris/games", ".config/lutris/games"] {
        let Ok(entries) = std::fs::read_dir(home.join(dir)) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let file = entry.file_name().to_string_lossy().into_owned();
            let Some(g) = read(&entry.path()).and_then(|t| lutris_game(&file, &t)) else {
                continue;
            };
            let Some(folder) = g.folder else { continue };
            if found
                .iter()
                .any(|f| f.key == GameKey::Folder(folder.clone()))
            {
                continue;
            }
            found.push(Game {
                name: g.name,
                source: Source::Lutris,
                detail: strings::lutris_detail(g.runner.as_deref()),
                key: GameKey::Folder(folder),
            });
        }
    }
    found.sort_by_key(|g| g.name.to_lowercase());
    games.extend(found);
}

fn scan_heroic(home: &Path, games: &mut Vec<Game>) {
    let mut found: Vec<Game> = Vec::new();
    for root in [
        ".config/heroic",
        ".var/app/com.heroicgameslauncher.hgl/config/heroic",
    ] {
        let root = home.join(root);
        let mut add = |list: Vec<(String, PathBuf)>, detail: &str| {
            for (name, folder) in list {
                if !found
                    .iter()
                    .any(|g| g.key == GameKey::Folder(folder.clone()))
                {
                    found.push(Game {
                        name,
                        source: Source::Heroic,
                        detail: detail.into(),
                        key: GameKey::Folder(folder),
                    });
                }
            }
        };
        if let Some(t) = read(&root.join("legendaryConfig/legendary/installed.json")) {
            add(heroic_epic(&t), strings::HEROIC_EPIC);
        }
        if let Some(t) = read(&root.join("gog_store/installed.json")) {
            let lib = read(&root.join("store_cache/gog_library.json"));
            add(heroic_gog(&t, lib.as_deref()), strings::HEROIC_GOG);
        }
        if let Some(t) = read(&root.join("sideload_apps/library.json")) {
            add(heroic_sideload(&t), strings::HEROIC);
        }
    }
    found.sort_by_key(|g| g.name.to_lowercase());
    games.extend(found);
}

/// Every installed game the launchers know about, Steam first, then Lutris and Heroic. A game
/// whose folder is the home folder (or above it) is left out: every process would match it.
pub fn scan(home: &Path) -> Vec<Game> {
    let mut games = steam_games(home);
    scan_lutris(home, &mut games);
    scan_heroic(home, &mut games);
    games.retain(|g| !matches!(&g.key, GameKey::Folder(f) if home.starts_with(f)));
    games
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBRARYFOLDERS: &str = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"/home/u/.local/share/Steam"
		"label"		""
		"apps"
		{
			"228980"		"0"
			"1091500"		"70000"
		}
	}
	"1"
	{
		"path"		"/games/Steam Library"
	}
}"#;

    const MANIFEST: &str = r#"
"AppState"
{
	"appid"		"1086940"
	"Universe"		"1"
	"name"		"Baldur's Gate 3"
	"installdir"		"Baldurs Gate 3"
	"UserConfig"
	{
		"language"		"english"
	}
}"#;

    #[test]
    fn steam_library_folders() {
        assert_eq!(
            steam_library_paths(LIBRARYFOLDERS),
            [
                PathBuf::from("/home/u/.local/share/Steam"),
                PathBuf::from("/games/Steam Library")
            ]
        );
    }

    #[test]
    fn steam_manifests() {
        assert_eq!(
            steam_manifest(MANIFEST),
            Some(SteamApp {
                appid: 1_086_940,
                name: "Baldur's Gate 3".into()
            })
        );
        let tool = r#""AppState" { "appid" "1493710" "name" "Proton Experimental" }"#;
        assert_eq!(steam_manifest(tool), None);
        assert_eq!(steam_manifest(r#""AppState" { "name" "x" }"#), None);
        let escaped = r#""AppState" { "appid" "5" "name" "Say \"Hi\"" // comment
        }"#;
        assert_eq!(steam_manifest(escaped).unwrap().name, "Say \"Hi\"");
    }

    #[test]
    fn heroic_files() {
        let epic = r#"{"Fortnite":{"title":"Alan Wake 2","install_path":"/g/AlanWake2"}}"#;
        assert_eq!(
            heroic_epic(epic),
            [("Alan Wake 2".into(), PathBuf::from("/g/AlanWake2"))]
        );
        let gog = r#"{"installed":[{"appName":"1","install_path":"/g/Witcher 3"},
            {"appName":"2","install_path":"/g/Other"}]}"#;
        let lib = r#"{"games":[{"app_name":"1","title":"The Witcher 3"}]}"#;
        assert_eq!(
            heroic_gog(gog, Some(lib)),
            [
                ("The Witcher 3".into(), PathBuf::from("/g/Witcher 3")),
                ("Other".into(), PathBuf::from("/g/Other"))
            ]
        );
        let side = r#"{"games":[{"title":"Tool","install":{"executable":"/opt/tool/run.sh"}}]}"#;
        assert_eq!(
            heroic_sideload(side),
            [("Tool".into(), PathBuf::from("/opt/tool"))]
        );
        assert!(heroic_epic("[]").is_empty());
        assert!(heroic_gog("nope", None).is_empty());
    }

    #[test]
    fn lutris_files() {
        let yml = "game:\n  exe: /home/u/Games/diablo/drive_c/Diablo IV.exe\n  prefix: /x\n\
                   system: {}\nwine:\n  version: lutris-GE\n";
        assert_eq!(
            lutris_game("diablo-iv-1700000000.yml", yml),
            Some(LutrisGame {
                name: "Diablo Iv".into(),
                runner: Some("Wine".into()),
                folder: Some(PathBuf::from("/home/u/Games/diablo/drive_c")),
            })
        );
        let relative = "game:\n  exe: game.sh\nlinux: {}\n";
        let g = lutris_game("my-game.yml", relative).unwrap();
        assert_eq!(g.name, "My Game");
        assert_eq!(g.folder, None);
        assert_eq!(lutris_game("notes.txt", ""), None);
    }

    #[test]
    fn scan_reads_a_fake_home() {
        let home = std::env::temp_dir().join(format!("lc-games-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let steam = home.join(".local/share/Steam/steamapps");
        std::fs::create_dir_all(steam.join("compatdata/1086940")).unwrap();
        std::fs::write(
            steam.join("libraryfolders.vdf"),
            LIBRARYFOLDERS.replace("/home/u/.local/share/Steam", "/nonexistent"),
        )
        .unwrap();
        std::fs::write(steam.join("appmanifest_1086940.acf"), MANIFEST).unwrap();
        std::fs::write(
            steam.join("appmanifest_1493710.acf"),
            r#""AppState" { "appid" "1493710" "name" "Proton 9.0" }"#,
        )
        .unwrap();
        let lutris = home.join(".local/share/lutris/games");
        std::fs::create_dir_all(&lutris).unwrap();
        std::fs::write(
            lutris.join("diablo-iv-1.yml"),
            "game:\n  exe: /g/diablo/d4.exe\nwine: {}\n",
        )
        .unwrap();
        let heroic = home.join(".config/heroic/legendaryConfig/legendary");
        std::fs::create_dir_all(&heroic).unwrap();
        std::fs::write(
            heroic.join("installed.json"),
            format!(
                r#"{{"a":{{"title":"Alan Wake 2","install_path":"/g/aw2"}},
                    "b":{{"title":"Too broad","install_path":"{}"}}}}"#,
                home.display()
            ),
        )
        .unwrap();

        let games = scan(&home);
        let summary: Vec<(&str, Source, &str)> = games
            .iter()
            .map(|g| (g.name.as_str(), g.source, g.detail.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("Baldur's Gate 3", Source::Steam, strings::STEAM_PROTON),
                ("Diablo Iv", Source::Lutris, "Lutris · Wine"),
                ("Alan Wake 2", Source::Heroic, strings::HEROIC_EPIC),
            ]
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
