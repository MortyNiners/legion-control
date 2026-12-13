//! The thermal modes as the kernel's platform-profile interface names them, and which file a
//! name is written to (docs/ARCHITECTURE.md, safety rule 12).
//!
//! The kernel has the legacy files ([`paths::PLATFORM_PROFILE`] and its `_choices`) and one
//! class device per driver that offers profiles (a *handler*, [`paths::PLATFORM_PROFILE_CLASS`]).
//! The legacy list holds only the names every handler has, a legacy write goes to every handler,
//! and the legacy file reads `custom` while two handlers disagree (`drivers/acpi/platform_profile.c`).
//!
//! The names do not mean the same everywhere. Lenovo's GameZone driver
//! (`drivers/platform/x86/lenovo/wmi-gamezone.c`) gives Extreme, where the firmware has it, a name
//! of the generic list: on Linux 6.17 and 6.18 `performance` is Extreme and `balanced-performance`
//! the normal Performance; from 6.19 on Extreme is `max-power`. So with the GameZone handler, its
//! own `choices` decide what a name means and its own `profile` tells the mode. Extreme is never
//! a [`ThermalMode`]: this app never selects it.
//!
//! Nothing here calls the firmware: `name` and `choices` are fixed when a handler registers.
//! Reading a `profile` file does call it, so [`Sysfs::mode_reading`] is the one that does.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::model::{State, ThermalMode};
use crate::paths;
use crate::read::{Sysfs, read_trimmed};

/// How often the thermal mode is read where our kernel module is not bound and nothing tells of a
/// change: each read is a firmware call, which is reported to wake the NVIDIA GPU on some models
/// (docs/ARCHITECTURE.md, safety rule 12).
pub const MODE_INTERVAL: Duration = Duration::from_secs(30);

/// The handler of AMD's PMF driver (`drivers/platform/x86/amd/pmf/sps.c`), which takes
/// `balanced-performance` as Performance.
pub const AMD_PMF_HANDLER: &str = "amd-pmf";

/// Generic profile names that the GameZone driver gives a meaning of its own.
pub const BALANCED_PERFORMANCE: &str = "balanced-performance";
pub const PERFORMANCE: &str = "performance";
pub const MAX_POWER: &str = "max-power";
pub const CUSTOM: &str = "custom";

/// What a profile name stands for on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meaning {
    Mode(ThermalMode),
    /// The firmware's Extreme mode: read, never written.
    Extreme,
    /// Nothing this app knows (or the list of names cannot be read).
    Unknown,
}

/// The thermal mode as read from the kernel ([`Sysfs::mode_reading`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeReading {
    /// `None`: no profile interface, the file cannot be read, or the mode is Extreme or unknown.
    pub mode: Option<ThermalMode>,
    /// The firmware runs Extreme (turned on outside this app).
    pub extreme: bool,
}

impl ModeReading {
    /// The mode a state was read with.
    pub fn of(state: &State) -> Self {
        Self {
            mode: state.thermal_mode,
            extreme: state.extreme_active,
        }
    }
}

/// Whether the names of the thermal modes can be known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// No platform-profile interface at all.
    Missing,
    /// The GameZone handler is registered but its `choices` cannot be read, or a handler's name
    /// cannot be read (it may be GameZone): nothing is offered and nothing is written, also not
    /// through the legacy list (it may hide Extreme's name).
    Unreadable,
    Ready,
}

/// The platform-profile interface at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profiles {
    legacy: PathBuf,
    /// The legacy list; `None` when it is missing or cannot be read.
    legacy_choices: Option<Vec<String>>,
    gamezone: Option<GameZone>,
    /// Every other handler is AMD's PMF (also when there is none).
    others_amd_pmf: bool,
    /// A handler whose name cannot be read, or a class that cannot be listed: it may be GameZone.
    unknown_handler: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GameZone {
    profile: PathBuf,
    /// `None` when its `choices` cannot be read.
    choices: Option<Vec<String>>,
}

impl Profiles {
    /// Reads the handlers' names and lists, never a `profile` file.
    pub fn read(sysfs: &Sysfs) -> Self {
        let (mut dirs, mut unknown_handler) =
            match fs::read_dir(sysfs.path(paths::PLATFORM_PROFILE_CLASS)) {
                Ok(entries) => {
                    let mut unknown = false;
                    let dirs: Vec<PathBuf> = entries
                        .filter_map(|entry| {
                            unknown |= entry.is_err();
                            entry.ok().map(|e| e.path())
                        })
                        .collect();
                    (dirs, unknown)
                }
                // A kernel before 6.14 has no class: the legacy files alone.
                Err(err) => (Vec::new(), err.kind() != std::io::ErrorKind::NotFound),
            };
        dirs.sort();
        let (mut gamezone, mut others_amd_pmf) = (None, true);
        for dir in dirs {
            let name = read_trimmed(&dir.join("name"));
            unknown_handler |= name.is_none();
            let profile = dir.join("profile");
            if gamezone.is_none()
                && name.as_deref() == Some(paths::GAMEZONE_PROFILE_HANDLER)
                && profile.is_file()
            {
                gamezone = Some(GameZone {
                    choices: read_trimmed(&dir.join("choices")).map(|c| words(&c)),
                    profile,
                });
            } else if name.as_deref() != Some(AMD_PMF_HANDLER) {
                others_amd_pmf = false;
            }
        }
        Self {
            legacy: sysfs.platform_profile_path(),
            legacy_choices: read_trimmed(&sysfs.path(paths::PLATFORM_PROFILE_CHOICES))
                .map(|c| words(&c)),
            gamezone,
            others_amd_pmf,
            unknown_handler,
        }
    }

    pub fn status(&self) -> Status {
        match &self.gamezone {
            _ if self.unknown_handler => Status::Unreadable,
            Some(GameZone { choices: None, .. }) => Status::Unreadable,
            Some(_) => Status::Ready,
            None if self.legacy_choices.is_some() => Status::Ready,
            None => Status::Missing,
        }
    }

    /// The GameZone handler is registered.
    pub fn has_gamezone(&self) -> bool {
        self.gamezone.is_some()
    }

    /// The names the deciding list holds (empty when there is none, or it cannot be read).
    pub fn listed(&self) -> &[String] {
        self.choices().unwrap_or_default()
    }

    /// The list that decides the names: GameZone's own, else the legacy one.
    fn choices(&self) -> Option<&[String]> {
        if self.unknown_handler {
            return None;
        }
        match &self.gamezone {
            Some(gamezone) => gamezone.choices.as_deref(),
            None => self.legacy_choices.as_deref(),
        }
    }

    fn lists(&self, name: &str) -> bool {
        self.choices()
            .is_some_and(|choices| choices.iter().any(|c| c == name))
    }

    /// The name of `mode` on this machine, if it offers the mode. Quiet prefers the canonical
    /// `low-power` to its alias `quiet`.
    pub fn name(&self, mode: ThermalMode) -> Option<&'static str> {
        let candidates: &[&'static str] = match mode {
            ThermalMode::Quiet => &["low-power", "quiet"],
            ThermalMode::Balanced => &["balanced"],
            ThermalMode::Performance if self.gamezone_lists(BALANCED_PERFORMANCE) => {
                &[BALANCED_PERFORMANCE]
            }
            ThermalMode::Performance => &[PERFORMANCE],
            ThermalMode::Custom => &[CUSTOM],
        };
        candidates.iter().copied().find(|name| self.lists(name))
    }

    fn gamezone_lists(&self, name: &str) -> bool {
        self.gamezone.is_some() && self.lists(name)
    }

    /// Extreme's names on this machine (GameZone only): `performance` where the list has
    /// `balanced-performance` (6.17, 6.18), and `max-power`.
    pub fn is_extreme(&self, name: &str) -> bool {
        match name {
            PERFORMANCE => self.gamezone_lists(BALANCED_PERFORMANCE),
            MAX_POWER => self.gamezone.is_some(),
            _ => false,
        }
    }

    /// What `name` means here. Without any list the generic meaning; with GameZone's list
    /// unreadable nothing, since a name may be Extreme's.
    pub fn meaning(&self, name: &str) -> Meaning {
        if self.choices().is_none() {
            return match self.gamezone {
                _ if self.unknown_handler => Meaning::Unknown,
                Some(_) => Meaning::Unknown,
                None => ThermalMode::from_profile(name).map_or(Meaning::Unknown, Meaning::Mode),
            };
        }
        if self.is_extreme(name) {
            return Meaning::Extreme;
        }
        ThermalMode::ALL
            .into_iter()
            .find(|&mode| self.name(mode) == Some(name))
            .map_or(Meaning::Unknown, Meaning::Mode)
    }

    /// The modes it offers, in [`ThermalMode::ALL`] order.
    pub fn modes(&self) -> Vec<ThermalMode> {
        ThermalMode::ALL
            .into_iter()
            .filter(|&mode| self.name(mode).is_some())
            .collect()
    }

    /// A name that may be written for a mode change: the name of Quiet, Balanced or Performance
    /// on this machine. Never Extreme's, never `custom` (it has its own entry), never one the
    /// lists do not give.
    pub fn may_write(&self, name: &str) -> bool {
        !self.is_extreme(name)
            && [
                ThermalMode::Quiet,
                ThermalMode::Balanced,
                ThermalMode::Performance,
            ]
            .into_iter()
            .any(|mode| self.name(mode) == Some(name))
    }

    /// The file a name is written to: the legacy file when its list has the name, so every
    /// handler follows and their files report the change; else GameZone's own `profile`.
    ///
    /// `balanced-performance` goes to the legacy file only while every other handler is AMD's
    /// PMF: the LenovoLegionLinux module 0.0.20 takes the name as its Custom mode. `custom` goes
    /// to GameZone's own file, the legacy file refuses it.
    pub fn write_path(&self, name: &str) -> Option<PathBuf> {
        let legacy_lists = self
            .legacy_choices
            .as_ref()
            .is_some_and(|choices| choices.iter().any(|c| c == name));
        let legacy_may = match name {
            CUSTOM => self.gamezone.is_none(),
            BALANCED_PERFORMANCE => self.others_amd_pmf,
            _ => true,
        };
        match &self.gamezone {
            _ if legacy_lists && legacy_may => Some(self.legacy.clone()),
            Some(gamezone) => Some(gamezone.profile.clone()),
            None => None,
        }
    }

    /// The file that tells the mode: GameZone's own `profile`, else the legacy file.
    pub fn read_path(&self) -> PathBuf {
        match &self.gamezone {
            Some(gamezone) => gamezone.profile.clone(),
            None => self.legacy.clone(),
        }
    }

    /// Reads the mode from [`Self::read_path`]: one firmware call.
    pub fn reading(&self) -> ModeReading {
        match read_trimmed(&self.read_path()).map(|name| self.meaning(&name)) {
            Some(Meaning::Mode(mode)) => ModeReading {
                mode: Some(mode),
                extreme: false,
            },
            Some(Meaning::Extreme) => ModeReading {
                mode: None,
                extreme: true,
            },
            Some(Meaning::Unknown) | None => ModeReading::default(),
        }
    }
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ThermalMode::{Balanced, Custom, Performance, Quiet};

    fn list(names: &str) -> Option<Vec<String>> {
        Some(words(names))
    }

    /// Without a class device: the legacy files alone.
    fn legacy(choices: &str) -> Profiles {
        Profiles {
            legacy: "/legacy".into(),
            legacy_choices: list(choices),
            gamezone: None,
            others_amd_pmf: true,
            unknown_handler: false,
        }
    }

    fn gamezone(legacy_choices: &str, own: Option<&str>, others_amd_pmf: bool) -> Profiles {
        Profiles {
            legacy: "/legacy".into(),
            legacy_choices: list(legacy_choices),
            gamezone: Some(GameZone {
                profile: "/gz".into(),
                choices: own.and_then(list),
            }),
            others_amd_pmf,
            unknown_handler: false,
        }
    }

    #[test]
    fn the_names_of_each_kernel() {
        // Linux 6.17 and 6.18 with Extreme; 6.19 and later with Extreme; without Extreme.
        let old = "low-power balanced balanced-performance performance custom";
        let new = "low-power balanced performance max-power custom";
        let plain = "low-power balanced performance custom";
        for (own, performance, extreme) in [
            (old, BALANCED_PERFORMANCE, Some(PERFORMANCE)),
            (new, PERFORMANCE, Some(MAX_POWER)),
            (plain, PERFORMANCE, None),
        ] {
            let p = gamezone(own, Some(own), true);
            assert_eq!(p.status(), Status::Ready);
            assert_eq!(p.modes(), [Quiet, Balanced, Performance, Custom], "{own}");
            assert_eq!(p.name(Performance), Some(performance), "{own}");
            assert_eq!(p.meaning(performance), Meaning::Mode(Performance), "{own}");
            assert_eq!(p.name(Quiet), Some("low-power"));
            assert_eq!(p.name(Custom), Some(CUSTOM));
            if let Some(extreme) = extreme {
                assert_eq!(p.meaning(extreme), Meaning::Extreme, "{own}");
                assert!(p.is_extreme(extreme) && !p.may_write(extreme), "{own}");
            }
            assert!(!p.may_write(CUSTOM));
            assert!(p.may_write(performance));
        }
    }

    #[test]
    fn without_gamezone_the_names_are_the_generic_ones() {
        let p = legacy("quiet balanced balanced-performance performance");
        assert_eq!(p.name(Quiet), Some("quiet"));
        assert_eq!(p.name(Performance), Some(PERFORMANCE));
        assert_eq!(p.meaning(BALANCED_PERFORMANCE), Meaning::Unknown);
        assert!(!p.is_extreme(PERFORMANCE) && !p.may_write(BALANCED_PERFORMANCE));
        assert_eq!(p.write_path(PERFORMANCE), Some("/legacy".into()));
        assert_eq!(p.write_path(CUSTOM), None, "not listed");
        assert_eq!(p.read_path(), PathBuf::from("/legacy"));
        let missing = Profiles {
            legacy_choices: None,
            ..legacy("")
        };
        assert_eq!(missing.status(), Status::Missing);
        assert!(missing.modes().is_empty());
        assert!(!missing.may_write(PERFORMANCE));
        // A legacy file without its list still reads with the generic meaning.
        assert_eq!(missing.meaning(PERFORMANCE), Meaning::Mode(Performance));
    }

    #[test]
    fn an_unreadable_gamezone_list_means_nothing_at_all() {
        // Not even through the legacy list, which looks normal with a second handler.
        let p = gamezone("low-power balanced performance", None, false);
        assert_eq!(p.status(), Status::Unreadable);
        assert!(p.modes().is_empty());
        for name in ["low-power", "balanced", "performance", BALANCED_PERFORMANCE] {
            assert!(!p.may_write(name), "{name}");
            assert_eq!(p.meaning(name), Meaning::Unknown, "{name}");
        }
        assert!(p.is_extreme(MAX_POWER), "max-power is never a normal mode");
    }

    #[test]
    fn a_handler_without_a_readable_name_may_be_gamezone() {
        let p = Profiles {
            unknown_handler: true,
            ..legacy("low-power balanced performance")
        };
        assert_eq!(p.status(), Status::Unreadable);
        assert!(p.modes().is_empty() && !p.may_write(PERFORMANCE));
        assert_eq!(p.meaning(PERFORMANCE), Meaning::Unknown);
    }

    #[test]
    fn where_a_name_is_written() {
        // Only GameZone: the legacy file takes every name but `custom`.
        let own = "low-power balanced balanced-performance performance custom";
        let p = gamezone(own, Some(own), true);
        for name in ["low-power", "balanced", BALANCED_PERFORMANCE] {
            assert_eq!(p.write_path(name), Some("/legacy".into()), "{name}");
        }
        assert_eq!(p.write_path(CUSTOM), Some("/gz".into()));
        assert_eq!(p.read_path(), PathBuf::from("/gz"));
        // A second handler that lacks a name: GameZone's own file.
        let p = gamezone("low-power balanced performance", Some(own), false);
        assert_eq!(p.write_path(BALANCED_PERFORMANCE), Some("/gz".into()));
        assert_eq!(p.write_path("low-power"), Some("/legacy".into()));
        // LenovoLegionLinux 0.0.20 lists `balanced-performance` as its Custom mode.
        let p = gamezone(
            "balanced balanced-performance performance",
            Some(own),
            false,
        );
        assert_eq!(p.write_path(BALANCED_PERFORMANCE), Some("/gz".into()));
        assert_eq!(p.write_path("balanced"), Some("/legacy".into()));
        assert_eq!(p.write_path("low-power"), Some("/gz".into()));
        // AMD's PMF takes it as Performance.
        let p = gamezone(
            "low-power balanced balanced-performance performance",
            Some(own),
            true,
        );
        assert_eq!(p.write_path(BALANCED_PERFORMANCE), Some("/legacy".into()));
    }
}
