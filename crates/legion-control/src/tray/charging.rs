//! When to tell that the service set the charging mode back after a start, or could not
//! (docs/ARCHITECTURE.md, rule 15): once per restore, also when the app starts later in the same
//! boot. The service reports the restore for the whole boot; the one told last is kept in
//! `settings.json` (`charging_restore_told`, by the service's time stamp), so neither a restart of
//! the app nor another report of the same restore tells it again.
//!
//! Not bound to "Notify when the thermal mode changes": that switch is about the thermal mode, while
//! this happens at most once per boot, says what the user could not see happen, and after a failure
//! the battery charges in a mode they did not choose. Like the notifications of Hybrid-Auto, only
//! the desktop's own setting for the app turns it off. It is not withdrawn: it stays in the
//! desktop's list until it is dismissed.

use legion_control_core::BatteryModeRestore;

#[derive(Debug, Default)]
pub struct RestoreWatch {
    /// The time stamp of the restore told last; `None` until it was read from disk, and nothing is
    /// told before.
    told: Option<Option<u64>>,
}

impl RestoreWatch {
    /// What was told before this start of the app (read on a worker thread).
    pub fn loaded(&mut self, told: Option<u64>) {
        self.told.get_or_insert(told);
    }

    /// Feeds one model update; the restore to tell now. From then on it counts as told: the caller
    /// keeps that on disk.
    pub fn observe(&mut self, restore: Option<&BatteryModeRestore>) -> Option<BatteryModeRestore> {
        let told = self.told.as_mut()?;
        let restore = restore?;
        if *told == Some(restore.at_unix_s) {
            return None;
        }
        *told = Some(restore.at_unix_s);
        Some(*restore)
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::BatteryMode::{Conservation, Normal, Rapid};

    use super::*;
    use crate::{i18n, tray::strings};

    const RESTORED: BatteryModeRestore = BatteryModeRestore {
        found: Rapid,
        chosen: Conservation,
        restored: true,
        at_unix_s: 1_797_000_000,
    };

    #[test]
    fn tells_each_restore_once() {
        let mut watch = RestoreWatch::default();
        // Not before it is known what was told already.
        assert_eq!(watch.observe(Some(&RESTORED)), None);
        watch.loaded(None);
        assert_eq!(
            watch.observe(None),
            None,
            "the service had nothing to set back"
        );
        assert_eq!(watch.observe(Some(&RESTORED)), Some(RESTORED));
        // Every later report of the same restore, the service gone and back.
        for report in [Some(&RESTORED), None, Some(&RESTORED)] {
            assert_eq!(watch.observe(report), None);
        }
        // A late read from disk changes nothing.
        watch.loaded(Some(1));
        assert_eq!(watch.observe(Some(&RESTORED)), None);

        // The app starts again in the same boot: told already.
        let mut again = RestoreWatch::default();
        again.loaded(Some(RESTORED.at_unix_s));
        assert_eq!(again.observe(Some(&RESTORED)), None);
        // The next boot's restore, a failed one this time.
        let failed = BatteryModeRestore {
            found: Normal,
            restored: false,
            at_unix_s: RESTORED.at_unix_s + 86_400,
            ..RESTORED
        };
        assert_eq!(again.observe(Some(&failed)), Some(failed));
        assert_eq!(again.observe(Some(&failed)), None);
    }

    #[test]
    fn the_texts() {
        i18n::in_english(|| {
            assert_eq!(
                strings::charging_restored_title(Conservation),
                "Charging mode set back to Conservation"
            );
            assert_eq!(
                strings::charging_restored_body(Rapid),
                "It had been changed to Rapid charge while the laptop was off."
            );
            assert_eq!(
                strings::charging_not_restored_title(Conservation),
                "Couldn’t set the charging mode back to Conservation"
            );
            assert_eq!(
                strings::charging_not_restored_body(Normal),
                "It was changed to Normal while the laptop was off. Choose a mode on the \
                 Battery & power page."
            );
        });
    }
}
