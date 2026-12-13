//! What happens when a game starts and what is undone when the last game exits (pure). Each
//! action remembers what it changed and is undone only if the setting still has the value the
//! action set (a change the user made meanwhile wins). An action that is switched on or off while a
//! game runs does the same at once. The thermal mode may also belong to the service's switch with the
//! charger (docs/DESIGN.md 4.4): then the old one is not brought back. The GPU overclock has its
//! own rules ([`super::overclock`]).

use legion_control_core::{PowerSource, ThermalMode};

use super::model::{Action, Actions, AppRef};
use crate::data::Command;

/// The settings the actions look at, read when one is carried out or undone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The daemon runs (setters work).
    pub can_change: bool,
    pub thermal_mode: Option<ThermalMode>,
    pub performance_offered: bool,
    pub power_source: Option<PowerSource>,
    /// The service switches the thermal mode with the power source.
    pub mode_follows_charger: bool,
    /// `None` when the firmware Super-key lock is not offered.
    pub win_key_lock: Option<bool>,
    /// GNOME `show-banners`; `None` without that setting.
    pub banners: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Daemon(Command),
    /// Set GNOME's notification banners on or off.
    Banners(bool),
    /// Close these desktop apps (SIGTERM to their main processes).
    CloseApps(Vec<String>),
    /// Start these desktop apps again.
    LaunchApps(Vec<String>),
}

/// The thermal mode to bring back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviousMode {
    mode: ThermalMode,
    /// When it was replaced.
    power_source: Option<PowerSource>,
}

/// What was changed for the game.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    previous_mode: Option<PreviousMode>,
    super_locked: bool,
    banners_hidden: bool,
    /// Apps that were running and got closed (filled in when closing finished).
    pub closed: Vec<String>,
}

impl Session {
    pub fn start(actions: &Actions, close: &[AppRef], s: &Snapshot) -> (Self, Vec<Effect>) {
        let mut session = Self::default();
        let mut effects: Vec<Effect> = Action::ALL
            .into_iter()
            .filter(|a| actions.is_on(*a))
            .filter_map(|a| session.carry_out(a, s))
            .collect();
        if !close.is_empty() {
            effects.push(Effect::CloseApps(
                close.iter().map(|a| a.app_id.clone()).collect(),
            ));
        }
        (session, effects)
    }

    pub fn exit(mut self, s: &Snapshot) -> Vec<Effect> {
        let mut effects: Vec<Effect> = Action::ALL
            .into_iter()
            .filter_map(|a| self.undo(a, s))
            .collect();
        if !self.closed.is_empty() {
            effects.push(Effect::LaunchApps(self.closed));
        }
        effects
    }

    /// Changes the setting of `action`, unless it already is as wanted.
    pub fn carry_out(&mut self, action: Action, s: &Snapshot) -> Option<Effect> {
        match action {
            Action::Performance => {
                let mode = s.thermal_mode.filter(|mode| {
                    // Custom is the user's own tuning.
                    let stock = matches!(mode, ThermalMode::Quiet | ThermalMode::Balanced);
                    s.can_change && s.performance_offered && stock
                })?;
                self.previous_mode = Some(PreviousMode {
                    mode,
                    power_source: s.power_source,
                });
                Some(Effect::Daemon(Command::SetThermalMode(
                    ThermalMode::Performance,
                )))
            }
            Action::SuperKey => (s.can_change && s.win_key_lock == Some(false)).then(|| {
                self.super_locked = true;
                Effect::Daemon(Command::SetWinKeyLock(true))
            }),
            Action::Dnd => (s.banners == Some(true)).then(|| {
                self.banners_hidden = true;
                Effect::Banners(false)
            }),
        }
    }

    /// Takes back what [`Self::carry_out`] changed for `action`, if it still is as it was left.
    pub fn undo(&mut self, action: Action, s: &Snapshot) -> Option<Effect> {
        match action {
            Action::Performance => {
                let before = self.previous_mode.take()?;
                let ours =
                    s.thermal_mode == Some(ThermalMode::Performance) && !before.charger_decides(s);
                (s.can_change && ours)
                    .then_some(Effect::Daemon(Command::SetThermalMode(before.mode)))
            }
            Action::SuperKey => {
                let ours = std::mem::take(&mut self.super_locked);
                (ours && s.can_change && s.win_key_lock == Some(true))
                    .then_some(Effect::Daemon(Command::SetWinKeyLock(false)))
            }
            Action::Dnd => {
                let ours = std::mem::take(&mut self.banners_hidden);
                (ours && s.banners == Some(false)).then_some(Effect::Banners(true))
            }
        }
    }

    /// The thermal mode during the game. Once it was another one, it is no longer the game's, also
    /// when Performance comes back (the charger was away for a while, say).
    pub fn see_mode(&mut self, mode: Option<ThermalMode>) {
        if mode.is_some_and(|mode| mode != ThermalMode::Performance) {
            self.previous_mode = None;
        }
    }

    /// There is something to undo when the game exits.
    pub fn changed_something(&self) -> bool {
        self.previous_mode.is_some()
            || self.super_locked
            || self.banners_hidden
            || !self.closed.is_empty()
    }
}

impl PreviousMode {
    /// The charger was connected or removed since then, and the service switches the mode for that:
    /// it has chosen the one of now, or is about to.
    fn charger_decides(&self, s: &Snapshot) -> bool {
        let changed = match (self.power_source, s.power_source) {
            (Some(then), Some(now)) => then != now,
            _ => false,
        };
        s.mode_follows_charger && changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Actions {
        Actions {
            performance: true,
            super_key: true,
            dnd: true,
            ..Actions::default()
        }
    }

    fn before() -> Snapshot {
        Snapshot {
            can_change: true,
            thermal_mode: Some(ThermalMode::Balanced),
            performance_offered: true,
            power_source: Some(PowerSource::PluggedIn),
            mode_follows_charger: false,
            win_key_lock: Some(false),
            banners: Some(true),
        }
    }

    /// The state after the start effects were applied.
    fn during() -> Snapshot {
        Snapshot {
            thermal_mode: Some(ThermalMode::Performance),
            win_key_lock: Some(true),
            banners: Some(false),
            ..before()
        }
    }

    fn firefox() -> AppRef {
        AppRef {
            app_id: "org.mozilla.firefox".into(),
            name: "Firefox".into(),
            note: String::new(),
        }
    }

    #[test]
    fn start_and_exit_undo_everything() {
        let (mut session, effects) = Session::start(&all(), &[firefox()], &before());
        assert_eq!(
            effects,
            [
                Effect::Daemon(Command::SetThermalMode(ThermalMode::Performance)),
                Effect::Daemon(Command::SetWinKeyLock(true)),
                Effect::Banners(false),
                Effect::CloseApps(vec!["org.mozilla.firefox".into()]),
            ]
        );
        session.closed = vec!["org.mozilla.firefox".into()];
        assert_eq!(
            session.exit(&during()),
            [
                Effect::Daemon(Command::SetThermalMode(ThermalMode::Balanced)),
                Effect::Daemon(Command::SetWinKeyLock(false)),
                Effect::Banners(true),
                Effect::LaunchApps(vec!["org.mozilla.firefox".into()]),
            ]
        );
    }

    #[test]
    fn nothing_switched_off_does_nothing() {
        let (session, effects) = Session::start(&Actions::default(), &[], &before());
        assert!(effects.is_empty());
        assert!(session.exit(&during()).is_empty());
    }

    #[test]
    fn settings_already_in_place_are_left_alone() {
        let (session, effects) = Session::start(&all(), &[], &during());
        assert!(effects.is_empty());
        // Nothing was changed, so nothing is undone either.
        assert!(session.exit(&before()).is_empty());
        // Custom is the user's own tuning: not replaced by Performance.
        let custom = Snapshot {
            thermal_mode: Some(ThermalMode::Custom),
            ..before()
        };
        let (_, effects) = Session::start(&all(), &[], &custom);
        assert!(!effects.contains(&Effect::Daemon(Command::SetThermalMode(
            ThermalMode::Performance
        ))));
    }

    #[test]
    fn user_changes_during_the_game_win() {
        let (session, _) = Session::start(&all(), &[], &before());
        let changed = Snapshot {
            thermal_mode: Some(ThermalMode::Quiet),
            win_key_lock: Some(false),
            banners: Some(true),
            ..before()
        };
        assert!(session.exit(&changed).is_empty());
    }

    #[test]
    fn switching_an_action_during_a_game_takes_effect_at_once() {
        let effect = |action, on| match action {
            Action::Performance => Effect::Daemon(Command::SetThermalMode(if on {
                ThermalMode::Performance
            } else {
                ThermalMode::Balanced
            })),
            Action::SuperKey => Effect::Daemon(Command::SetWinKeyLock(on)),
            Action::Dnd => Effect::Banners(!on),
        };
        for action in Action::ALL {
            // On during the game, undone at its end.
            let (mut session, effects) = Session::start(&Actions::default(), &[], &before());
            assert!(effects.is_empty());
            assert_eq!(
                session.carry_out(action, &before()),
                Some(effect(action, true))
            );
            assert!(session.changed_something());
            assert_eq!(session.clone().exit(&during()), [effect(action, false)]);
            // Off again: undone at once, and only once.
            assert_eq!(session.undo(action, &during()), Some(effect(action, false)));
            assert!(!session.changed_something());
            assert_eq!(session.undo(action, &during()), None);
            assert!(session.exit(&during()).is_empty());

            // On since the start: the other actions stay when one is switched off.
            let (mut session, _) = Session::start(&all(), &[], &before());
            assert_eq!(session.undo(action, &during()), Some(effect(action, false)));
            let rest: Vec<Effect> = Action::ALL
                .into_iter()
                .filter(|a| *a != action)
                .map(|a| effect(a, false))
                .collect();
            assert_eq!(session.exit(&during()), rest);

            // What was in place already is nobody's to undo.
            let (mut session, _) = Session::start(&Actions::default(), &[], &during());
            assert_eq!(session.carry_out(action, &during()), None);
            assert_eq!(session.undo(action, &during()), None);
        }
    }

    #[test]
    fn the_mode_switched_on_during_a_game_belongs_to_the_charger_of_then() {
        let source = |source, mode| Snapshot {
            power_source: Some(source),
            mode_follows_charger: true,
            thermal_mode: Some(mode),
            ..before()
        };
        use PowerSource::{Battery, PluggedIn};
        use ThermalMode::{Performance, Quiet};
        // Started plugged in; the switch came on battery, so plugging in again decides.
        let (mut session, _) = Session::start(
            &Actions::default(),
            &[],
            &source(PluggedIn, ThermalMode::Balanced),
        );
        assert!(
            session
                .carry_out(Action::Performance, &source(Battery, Quiet))
                .is_some()
        );
        let mut later = session.clone();
        assert_eq!(
            session.undo(Action::Performance, &source(Battery, Performance)),
            Some(Effect::Daemon(Command::SetThermalMode(Quiet)))
        );
        assert_eq!(
            later.undo(Action::Performance, &source(PluggedIn, Performance)),
            None
        );
    }

    #[test]
    fn the_mode_for_the_charger_is_not_undone() {
        use PowerSource::{Battery, PluggedIn};
        use ThermalMode::{Balanced, Performance, Quiet};
        let performance = Actions {
            performance: true,
            ..Actions::default()
        };
        // The modes during the game, the power source at its start and end, whether the service
        // follows the charger, and the mode brought back.
        #[rustfmt::skip]
        let table = [
            ("no change", Quiet, &[Performance][..], Battery, Battery, true, Some(Quiet)),
            // Performance is now the mode for the charger.
            ("connected", Quiet, &[Performance], Battery, PluggedIn, true, None),
            ("connected, switch off", Quiet, &[Performance], Battery, PluggedIn, false, Some(Quiet)),
            // The service has switched to Quiet, or does so in a moment.
            ("removed", Balanced, &[Performance, Quiet], PluggedIn, Battery, true, None),
            ("just removed", Balanced, &[Performance], PluggedIn, Battery, true, None),
            // Performance again, but the service's.
            ("away for a while", Quiet, &[Performance, Quiet, Performance], PluggedIn, PluggedIn, true, None),
            // A loose plug is nothing to the service.
            ("away for a moment", Quiet, &[Performance], PluggedIn, PluggedIn, true, Some(Quiet)),
        ];
        for (name, before, during, then, now, follows, restored) in table {
            let at = |mode, source| Snapshot {
                can_change: true,
                thermal_mode: Some(mode),
                performance_offered: true,
                power_source: Some(source),
                mode_follows_charger: follows,
                ..Snapshot::default()
            };
            let (mut session, effects) = Session::start(&performance, &[], &at(before, then));
            assert_eq!(effects.len(), 1, "{name}");
            let mut last = before;
            for &mode in during {
                session.see_mode(None);
                session.see_mode(Some(mode));
                last = mode;
            }
            let restored: Vec<Effect> = restored
                .map(|mode| Effect::Daemon(Command::SetThermalMode(mode)))
                .into_iter()
                .collect();
            assert_eq!(session.exit(&at(last, now)), restored, "{name}");
        }
        // An unknown power source is no change, like for the service.
        let before = Snapshot {
            mode_follows_charger: true,
            ..before()
        };
        let (session, _) = Session::start(&performance, &[], &before);
        let unknown = Snapshot {
            power_source: None,
            mode_follows_charger: true,
            ..during()
        };
        assert_eq!(session.exit(&unknown).len(), 1);
    }

    #[test]
    fn without_the_daemon_only_session_actions_run() {
        let offline = Snapshot {
            can_change: false,
            ..before()
        };
        let (session, effects) = Session::start(&all(), &[firefox()], &offline);
        assert_eq!(
            effects,
            [
                Effect::Banners(false),
                Effect::CloseApps(vec!["org.mozilla.firefox".into()])
            ]
        );
        assert_eq!(session.exit(&during()), [Effect::Banners(true)]);
    }

    #[test]
    fn features_not_offered_are_skipped() {
        let bare = Snapshot {
            performance_offered: false,
            win_key_lock: None,
            banners: None,
            ..before()
        };
        assert!(Session::start(&all(), &[], &bare).1.is_empty());
    }
}
