//! The GPU overclock of the Game tools page: off, only in games or always (pure).
//!
//! The service has one switch, stored with the offsets: Always is that switch on. Only in games is
//! the app's part ([`InGames`], saved in `games.json`): it turns the switch on when a game starts and
//! off when the last one ends or the app quits. While the switch is on for a game, `held` says so. It is
//! saved too, and stays until the service reports the switch off, so a game that ends while the app is
//! closed or the service is away does not turn "Only in games" into "Always".

use legion_control_core::GpuOverclock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Off,
    InGames,
    Always,
}

impl Choice {
    /// In the order of the page.
    pub const ALL: [Self; 3] = [Self::Off, Self::InGames, Self::Always];
}

/// The app's part of the choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InGames {
    pub chosen: bool,
    /// The service's switch is on because of a game.
    pub held: bool,
}

/// A new [`InGames`], and what the service has to be told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub app: InGames,
    pub send: Option<GpuOverclock>,
}

impl Step {
    fn new(app: InGames, oc: GpuOverclock, on: bool) -> Self {
        let send = (oc.enabled != on).then_some(GpuOverclock { enabled: on, ..oc });
        Self { app, send }
    }
}

/// The choice that the service's switch and the app's part amount to. Both on without a game
/// behind it is Always: nothing turns the switch off.
pub fn choice(app: InGames, oc: GpuOverclock) -> Choice {
    match (oc.enabled, app.chosen) {
        (true, true) if app.held => Choice::InGames,
        (true, _) => Choice::Always,
        (false, true) => Choice::InGames,
        (false, false) => Choice::Off,
    }
}

/// The user picked `to`; it holds at once, also while a game runs (`game`).
pub fn pick(to: Choice, game: bool, oc: GpuOverclock) -> Step {
    let chosen = to == Choice::InGames;
    let held = chosen && game;
    Step::new(InGames { chosen, held }, oc, held || to == Choice::Always)
}

/// What "Only in games" has to do now, if anything. `oc` is what the service reports, with no
/// request under way. `asked`: since the last start or end of a game it was asked already, or had it
/// on for this game.
pub fn follow(app: InGames, game: bool, oc: GpuOverclock, asked: bool) -> Option<Step> {
    let held = |held| InGames { held, ..app };
    if game {
        // Once per game: somebody else's switch-off during it is left alone. It may still be held from
        // the last game, whose switch-off came through only now.
        (app.chosen && !asked && !oc.enabled).then(|| Step::new(held(true), oc, true))
    } else if app.held {
        match oc.enabled {
            true => (!asked).then(|| Step::new(app, oc, false)),
            false => Some(Step::new(held(false), oc, false)),
        }
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oc(enabled: bool) -> GpuOverclock {
        GpuOverclock {
            enabled,
            core_mhz: 28,
            memory_mhz: 223,
        }
    }

    fn app(chosen: bool, held: bool) -> InGames {
        InGames { chosen, held }
    }

    #[test]
    fn the_choice_of_existing_files() {
        use Choice::*;
        // The service's switch, the saved game action, and what the page shows.
        for (on, action, shown) in [
            (false, false, Off),
            (false, true, InGames),
            (true, false, Always),
            (true, true, Always),
        ] {
            assert_eq!(choice(app(action, false), oc(on)), shown, "{on} {action}");
        }
        // Turned on for a game, whether it still runs or not.
        assert_eq!(choice(app(true, true), oc(true)), InGames);
        assert_eq!(choice(app(true, true), oc(false)), InGames);
    }

    #[test]
    fn a_pick_holds_at_once() {
        use Choice::*;
        // The pick, a game running, and then: the switch, the action, held for the game.
        for (to, game, on, chosen, held) in [
            (Off, false, false, false, false),
            (Off, true, false, false, false),
            (InGames, false, false, true, false),
            (InGames, true, true, true, true),
            (Always, false, true, false, false),
            (Always, true, true, false, false),
        ] {
            for before in [false, true] {
                let step = pick(to, game, oc(before));
                assert_eq!(step.app, app(chosen, held), "{to:?} {game}");
                // Only a change is sent, with the user's offsets.
                assert_eq!(step.send, (before != on).then(|| oc(on)), "{to:?} {game}");
                assert_eq!(choice(step.app, oc(on)), to);
            }
        }
    }

    #[test]
    fn only_in_games_follows_the_games() {
        let on = follow(app(true, false), true, oc(false), false).unwrap();
        assert_eq!((on.app, on.send), (app(true, true), Some(oc(true))));
        // Nothing more, also when somebody switched it off during the game.
        assert_eq!(follow(on.app, true, oc(true), true), None);
        assert_eq!(follow(on.app, true, oc(false), true), None);
        // The end: asked once, and held until the service reports it off.
        let off = follow(on.app, false, oc(true), false).unwrap();
        assert_eq!((off.app, off.send), (app(true, true), Some(oc(false))));
        assert_eq!(follow(off.app, false, oc(true), true), None);
        // The next game is there before that: on again.
        let again = follow(off.app, true, oc(false), false).unwrap();
        assert_eq!((again.app, again.send), (app(true, true), Some(oc(true))));
        assert_eq!(follow(off.app, true, oc(true), false), None);
        let done = follow(off.app, false, oc(false), true).unwrap();
        assert_eq!((done.app, done.send), (app(true, false), None));
        assert_eq!(follow(done.app, false, oc(false), false), None);
    }

    #[test]
    fn off_and_always_do_not_follow_games() {
        for game in [false, true] {
            for on in [false, true] {
                assert_eq!(follow(app(false, false), game, oc(on), false), None);
            }
            // Both on in an older file: Always.
            assert_eq!(follow(app(true, false), game, oc(true), false), None);
        }
    }
}
