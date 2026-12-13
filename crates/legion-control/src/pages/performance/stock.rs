//! Stock-mode values of the Custom sliders, for the ticks under each slider and their tooltips,
//! and the per-model facts the hardware profile does not carry yet.
//!
//! The profile gives one value per stock mode. Reading the 82RG showed three places where the
//! firmware's own table (WQA5, whose Performance row entering Custom applies) and what the stock
//! mode really runs disagree (they decide what "Reset to defaults" gives). Until
//! `legion_control_core::profile` has fields for them they are listed here by machine type, and
//! the combined-load slider stays hidden until a model's GTYP is confirmed as 5 or 6.

use legion_control_core::{
    ThermalMode,
    profile::{HardwareProfile, SliderSpec},
};

/// Machine types whose GPU type code (GTYP) is confirmed as 5 or 6, the only ones where the
/// "CPU limit under combined CPU+GPU load" slider means anything. 82RG reports GTYP as one of
/// {0, 4, 5, 6, 8, …}, still unconfirmed, so the slider is hidden there.
const GTYP_CONFIRMED: &[&str] = &[];

/// A stock value that differs from the firmware table, or that the profile does not have.
struct Fact {
    machine: &'static str,
    key: &'static str,
    mode: ThermalMode,
    /// The value in the firmware table (WQA5).
    table: i32,
    /// The value the stock mode really applies.
    applied: i32,
    /// `applied` was measured on AC power.
    on_ac: bool,
}

const FACTS: &[Fact] = &[
    // Balanced Tctl: 90 in WQA5, 100 applied (recommended 100).
    Fact {
        machine: "82RG",
        key: "cpu-temp-limit",
        mode: ThermalMode::Balanced,
        table: 90,
        applied: 100,
        on_ac: false,
    },
    // Quiet GPU temperature limit: 87 in WQA5, 75 °C applied on AC.
    Fact {
        machine: "82RG",
        key: "gpu-temp-limit",
        mode: ThermalMode::Quiet,
        table: 87,
        applied: 75,
        on_ac: true,
    },
    // Performance Dynamic Boost: 25 W in WQA5 and in the stock mode, above Custom's 15 W maximum.
    Fact {
        machine: "82RG",
        key: "gpu-dynamic-boost",
        mode: ThermalMode::Performance,
        table: 25,
        applied: 25,
        on_ac: false,
    },
];

const MODES: [ThermalMode; 3] = [
    ThermalMode::Quiet,
    ThermalMode::Balanced,
    ThermalMode::Performance,
];

/// Whether this slider is shown on this model.
pub fn shown(profile: &HardwareProfile, spec: &SliderSpec) -> bool {
    !spec.cross_load_only
        || profile
            .machine_types
            .iter()
            .any(|m| GTYP_CONFIRMED.contains(m))
}

fn facts<'a>(
    profile: &'a HardwareProfile,
    spec: &'a SliderSpec,
) -> impl Iterator<Item = &'static Fact> + 'a {
    FACTS
        .iter()
        .filter(move |f| f.key == spec.key && profile.machine_types.contains(&f.machine))
}

/// One stock mode's value for a slider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StockValue {
    pub mode: ThermalMode,
    /// What the stock mode applies.
    pub value: i32,
    /// The firmware table's value when it differs from `value`.
    pub table: Option<i32>,
    pub on_ac: bool,
}

/// Quiet, Balanced and Performance values of a slider, the profile's corrected by the model facts.
pub fn values(profile: &HardwareProfile, spec: &SliderSpec) -> [StockValue; 3] {
    std::array::from_fn(|i| {
        let mode = MODES[i];
        let fact = facts(profile, spec).find(|f| f.mode == mode);
        StockValue {
            mode,
            value: fact.map_or(spec.mode_values[i], |f| f.applied),
            table: fact.and_then(|f| (f.table != f.applied).then_some(f.table)),
            on_ac: fact.is_some_and(|f| f.on_ac),
        }
    })
}

/// Sliders of this model whose stock values differ from the firmware table or the Custom range.
pub fn differing(profile: &HardwareProfile) -> Vec<&'static str> {
    profile
        .custom_sliders
        .iter()
        .filter(|spec| shown(profile, spec) && facts(profile, spec).next().is_some())
        .map(|spec| spec.key)
        .collect()
}

#[cfg(test)]
mod tests {
    use legion_control_core::profile::PROFILE_82RG;

    use super::*;

    fn spec(key: &str) -> &'static SliderSpec {
        PROFILE_82RG
            .custom_sliders
            .iter()
            .find(|s| s.key == key)
            .unwrap()
    }

    #[test]
    fn hides_the_cross_load_slider_on_82rg() {
        assert!(!shown(&PROFILE_82RG, spec("cpu-cross-load")));
        assert!(shown(&PROFILE_82RG, spec("cpu-long-term")));
    }

    #[test]
    fn corrects_the_82rg_stock_values() {
        let boost = values(&PROFILE_82RG, spec("gpu-dynamic-boost"));
        assert_eq!(boost[2].value, 25);
        assert_eq!(boost[2].table, None);
        let gpu = values(&PROFILE_82RG, spec("gpu-temp-limit"));
        assert_eq!(
            (gpu[0].value, gpu[0].table, gpu[0].on_ac),
            (75, Some(87), true)
        );
        let tctl = values(&PROFILE_82RG, spec("cpu-temp-limit"));
        assert_eq!((tctl[1].value, tctl[1].table), (100, Some(90)));
        let long = values(&PROFILE_82RG, spec("cpu-long-term"));
        assert_eq!(long.map(|v| v.value), [25, 50, 85]);
        assert_eq!(differing(&PROFILE_82RG).len(), 3);
    }
}
