//! The texts of the game detection (shown on the Game tools page and the Dashboard).
//!
//! Translators: Detected games

use crate::i18n::{texts, tr, verbatim};

// Where a game comes from: names of launchers and shops.
pub const STEAM: &str = verbatim!("Steam");
pub const STEAM_PROTON: &str = verbatim!("Steam · Proton");
pub const HEROIC: &str = verbatim!("Heroic");
pub const HEROIC_EPIC: &str = verbatim!("Heroic · Epic");
pub const HEROIC_GOG: &str = verbatim!("Heroic · GOG");
pub const LUTRIS: &str = verbatim!("Lutris");

texts! {
    /// In place of a name that is not known, such as that of a program that was added to Steam.
    pub const STEAM_GAME: &str = "Steam game";
}

/// In place of the name of a running game that Steam has no files for. {id} is its number.
pub fn steam_app(id: u32) -> String {
    tr!("Steam app {id}", id)
}

pub fn lutris_detail(runner: Option<&str>) -> String {
    match runner {
        Some(r) => format!("{LUTRIS} · {r}"),
        None => LUTRIS.into(),
    }
}
