//! The firmware settings kept across reboots in [`crate::store::FIRMWARE_FILE`]
//! (docs/DESIGN.md §4.1, "Persistence"):
//!
//! `{"version":1,"panel_overdrive":null|bool,"custom_selected":bool,
//!   "custom_limits":[{"limit":"cpu-long-term","value":85},…],"fan_curve":null|{"mode":2,"levels":[…]}}`
//!
//! Values are validated again against the capabilities before they reach the hardware, so a
//! hand-edited or outdated file can never write something the setters would refuse.

use legion_control_core::{CustomLimit, FanCurve, LimitValue};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use tracing::warn;

use crate::store::{FIRMWARE_FILE, Store};

/// The only format version this daemon writes and reads.
pub const VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    /// The user's explicit overdrive choice; `None` until they made one (never written at start).
    pub panel_overdrive: Option<bool>,
    /// The user chose Custom and has not left it since.
    pub custom_selected: bool,
    /// The user's Custom limits, at most one per limit.
    #[serde(deserialize_with = "lenient_vec")]
    pub custom_limits: Vec<LimitValue>,
    /// The user's fan curve, written whenever Custom is (re-)applied.
    #[serde(deserialize_with = "lenient_opt")]
    pub fan_curve: Option<FanCurve>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            panel_overdrive: None,
            custom_selected: false,
            custom_limits: Vec::new(),
            fan_curve: None,
        }
    }
}

impl Settings {
    /// The stored settings; defaults when the file is missing, corrupt or of another version.
    pub fn load(store: &Store) -> Self {
        let mut settings: Self = store.load(FIRMWARE_FILE);
        if settings.version != VERSION {
            warn!(
                version = settings.version,
                "ignoring stored firmware settings of an unknown version"
            );
            return Self::default();
        }
        // A hand-edited file may list a limit twice: the last one wins, as with set_limit.
        let limits = std::mem::take(&mut settings.custom_limits);
        for LimitValue { limit, value } in limits {
            settings.set_limit(limit, value);
        }
        settings
    }

    /// Writes the file; a failure is logged (the setting still holds until the daemon stops).
    pub fn save(&self, store: &Store) {
        if let Err(err) = store.save(FIRMWARE_FILE, self) {
            warn!(dir = %store.dir().display(), "cannot store the firmware settings: {err}");
        }
    }

    pub fn limit(&self, limit: CustomLimit) -> Option<u32> {
        self.custom_limits
            .iter()
            .find(|v| v.limit == limit)
            .map(|v| v.value)
    }

    /// Stores `value` for `limit`, keeping the list in [`CustomLimit::ALL`] order.
    pub fn set_limit(&mut self, limit: CustomLimit, value: u32) {
        self.custom_limits.retain(|v| v.limit != limit);
        self.custom_limits.push(LimitValue { limit, value });
        self.custom_limits.sort_by_key(|v| v.limit);
    }
}

/// `Option<T>` that is `None` when the stored value has an unknown shape (e.g. a curve without
/// exactly ten points), instead of discarding the whole file.
fn lenient_opt<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    d: D,
) -> Result<Option<T>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(d)?;
    Ok(value.and_then(|v| serde_json::from_value(v).ok()))
}

/// `Vec<T>` without the elements it cannot understand (e.g. a limit a newer daemon added).
fn lenient_vec<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    let values = Option::<Vec<serde_json::Value>>::deserialize(d)?.unwrap_or_default();
    Ok(values
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn round_trip_in_the_stored_format() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        assert_eq!(Settings::load(&store), Settings::default());

        let mut settings = Settings {
            panel_overdrive: Some(false),
            custom_selected: true,
            fan_curve: Some(FanCurve {
                mode: 2,
                levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            }),
            ..Settings::default()
        };
        settings.set_limit(CustomLimit::GpuTempLimit, 80);
        settings.set_limit(CustomLimit::CpuLongTerm, 70);
        settings.set_limit(CustomLimit::CpuLongTerm, 85);
        settings.save(&store);
        assert_eq!(Settings::load(&store), settings);
        assert_eq!(settings.limit(CustomLimit::CpuLongTerm), Some(85));
        assert_eq!(settings.limit(CustomLimit::CpuPeak), None);

        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join(FIRMWARE_FILE)).unwrap())
                .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "version": 1,
                "panel_overdrive": false,
                "custom_selected": true,
                "custom_limits": [
                    {"limit": "cpu-long-term", "value": 85},
                    {"limit": "gpu-temp-limit", "value": 80},
                ],
                "fan_curve": {"mode": 2, "levels": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]},
            })
        );
    }

    #[test]
    fn unknown_entries_versions_and_corrupt_files() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        let path = dir.path().join(FIRMWARE_FILE);

        fs::write(
            &path,
            r#"{"version":1,"panel_overdrive":true,"custom_selected":true,
                "custom_limits":[{"limit":"npu-power","value":3},{"limit":"cpu-peak","value":90},
                                 {"limit":"cpu-peak","value":80}],
                "fan_curve":{"mode":2,"levels":[1,2]},"future":1}"#,
        )
        .unwrap();
        let settings = Settings::load(&store);
        assert_eq!(settings.panel_overdrive, Some(true));
        assert!(settings.custom_selected);
        assert_eq!(
            settings.custom_limits,
            [LimitValue {
                limit: CustomLimit::CpuPeak,
                value: 80
            }]
        );
        assert_eq!(settings.fan_curve, None, "a curve needs exactly 10 points");

        fs::write(&path, r#"{"version":2,"custom_selected":true}"#).unwrap();
        assert_eq!(Settings::load(&store), Settings::default());
        fs::write(&path, "{broken").unwrap();
        assert_eq!(Settings::load(&store), Settings::default());
        // Missing fields take their defaults, the version included.
        fs::write(&path, r#"{"custom_selected":true}"#).unwrap();
        assert!(Settings::load(&store).custom_selected);
    }
}
