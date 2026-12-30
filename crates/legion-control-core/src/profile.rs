//! Static hardware profiles: per-model facts that the firmware exposes but that we do not yet
//! read live (or that must never be probed at runtime). Values for the 82RG were read on that
//! laptop (read only) and from its firmware tables.
//!
//! Pages use these for ranges, labels and "not on this model" decisions. Anything that changes
//! at runtime (current mode, sensors) comes from [`crate::model::State`] instead. A profile is
//! used only on the configuration it was measured on: [`crate::support::Support::profile`].

use serde::Serialize;

/// One slider of the Custom thermal mode.
#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct SliderSpec {
    /// Stable key, e.g. "cpu-long-term".
    pub key: &'static str,
    pub unit: &'static str,
    pub min: i32,
    pub max: i32,
    pub step: i32,
    /// What entering Custom applies (the firmware's Performance row).
    pub custom_default: i32,
    /// Firmware defaults of the stock modes, for secondary ticks: [quiet, balanced, performance].
    pub mode_values: [i32; 3],
    /// True when the value is an offset above a base (GPU cTGP).
    pub is_offset: bool,
    /// Only meaningful under combined CPU+GPU load (EC cross-load state).
    pub cross_load_only: bool,
}

/// The single fan curve of the firmware: 10 discrete levels, fixed temperature thresholds.
#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct FanCurveSpec {
    pub levels: u8,
    /// Target RPM per level, per fan (fan 1 = CPU side, fan 2 = GPU side).
    pub fan1_rpm: [u32; 10],
    pub fan2_rpm: [u32; 10],
    /// Read-only temperature thresholds (°C) per point, per sensor.
    pub cpu_thresholds_c: [u32; 10],
    pub gpu_thresholds_c: [u32; 10],
    /// Lowest allowed level per point (firmware rule min(i+1, DMFS)).
    pub min_levels: [u8; 10],
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct GpuOcSpec {
    pub core_max_mhz: u32,
    pub core_preset_mhz: u32,
    pub memory_max_mhz: u32,
    pub memory_preset_mhz: u32,
    /// Needs the full-power adapter (firmware IsACFitForOC).
    pub needs_full_adapter: bool,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct HardwareProfile {
    /// DMI product_name values (machine types) this profile covers.
    pub machine_types: &'static [&'static str],
    pub cpu_max_boost_mhz: u32,
    /// The BIOS reports its CPU overclock (PBO / boost override) as on (read on the 82RG).
    pub bios_reports_cpu_oc: bool,
    /// Nominal dGPU base TGP; cTGP is an offset on top (RTX 3070 Ti Laptop on 82RG).
    pub dgpu_base_tgp_w: u32,
    pub custom_sliders: &'static [SliderSpec],
    pub fan_curve: FanCurveSpec,
    /// What the two fans reach at full speed (measured), above the curve's highest level.
    pub fan_full_speed_rpm: [u32; 2],
    pub gpu_oc: Option<GpuOcSpec>,
    /// White keyboard backlight levels including Off (0..=levels-1).
    pub keyboard_backlight_levels: u8,
    pub has_rgb_keyboard: bool,
    pub has_extreme_mode: bool,
    pub has_panel_esport_modes: bool,
    pub has_dust_cleaning: bool,
    /// Firmware can switch the panel MUX (dGPU-only) — needs a reboot and a recovery plan.
    pub has_mux: bool,
    /// Hybrid / iGPU-only / auto modes exist in firmware.
    pub has_igpu_modes: bool,
    pub has_overdrive: bool,
    pub has_win_key_lock: bool,
    pub has_touchpad_lock: bool,
    /// Rapid charge, which the firmware may hide without the laptop's own charger.
    pub has_rapid_charge: bool,
}

const SLIDERS_82RG: &[SliderSpec] = &[
    SliderSpec {
        key: "cpu-long-term",
        unit: "W",
        min: 15,
        max: 90,
        step: 1,
        custom_default: 85,
        mode_values: [25, 50, 85],
        is_offset: false,
        cross_load_only: false,
    },
    SliderSpec {
        key: "cpu-short-term",
        unit: "W",
        min: 30,
        max: 95,
        step: 1,
        custom_default: 90,
        mode_values: [41, 54, 90],
        is_offset: false,
        cross_load_only: false,
    },
    SliderSpec {
        key: "cpu-peak",
        unit: "W",
        min: 35,
        max: 95,
        step: 1,
        custom_default: 90,
        mode_values: [51, 65, 90],
        is_offset: false,
        cross_load_only: false,
    },
    SliderSpec {
        key: "cpu-cross-load",
        unit: "W",
        min: 15,
        max: 60,
        step: 1,
        custom_default: 45,
        mode_values: [25, 45, 45],
        is_offset: false,
        cross_load_only: true,
    },
    SliderSpec {
        key: "cpu-temp-limit",
        unit: "°C",
        min: 85,
        max: 100,
        step: 1,
        custom_default: 100,
        mode_values: [90, 100, 100],
        is_offset: false,
        cross_load_only: false,
    },
    SliderSpec {
        key: "gpu-ctgp",
        unit: "W",
        min: 0,
        max: 10,
        step: 5,
        custom_default: 10,
        mode_values: [0, 0, 10],
        is_offset: true,
        cross_load_only: false,
    },
    SliderSpec {
        key: "gpu-dynamic-boost",
        unit: "W",
        min: 0,
        max: 15,
        step: 5,
        custom_default: 15,
        mode_values: [0, 5, 15],
        is_offset: false,
        cross_load_only: false,
    },
    SliderSpec {
        key: "gpu-temp-limit",
        unit: "°C",
        min: 76,
        max: 87,
        step: 1,
        custom_default: 87,
        mode_values: [75, 87, 87],
        is_offset: false,
        cross_load_only: false,
    },
];

/// Legion 5 Pro 16ARH7H (82RG) with RTX 3070 Ti Laptop GPU, as tested ([`crate::support`]).
pub const PROFILE_82RG: HardwareProfile = HardwareProfile {
    machine_types: &["82RG"],
    cpu_max_boost_mhz: 4925,
    bios_reports_cpu_oc: true,
    dgpu_base_tgp_w: 115,
    custom_sliders: SLIDERS_82RG,
    fan_curve: FanCurveSpec {
        levels: 10,
        fan1_rpm: [1600, 1800, 2000, 2200, 2800, 3400, 3700, 4200, 4400, 4800],
        fan2_rpm: [1600, 1800, 2000, 2200, 2800, 3500, 3700, 4200, 4500, 4800],
        cpu_thresholds_c: [58, 58, 58, 58, 67, 73, 80, 84, 86, 95],
        gpu_thresholds_c: [63, 63, 63, 63, 63, 71, 74, 77, 79, 88],
        min_levels: [1, 2, 3, 4, 5, 6, 7, 8, 9, 9],
    },
    fan_full_speed_rpm: [5600, 5700],
    gpu_oc: Some(GpuOcSpec {
        core_max_mhz: 150,
        core_preset_mhz: 100,
        memory_max_mhz: 300,
        memory_preset_mhz: 200,
        needs_full_adapter: true,
    }),
    keyboard_backlight_levels: 3,
    has_rgb_keyboard: false,
    has_extreme_mode: false,
    has_panel_esport_modes: false,
    has_dust_cleaning: false,
    has_mux: true,
    has_igpu_modes: true,
    has_overdrive: true,
    has_win_key_lock: true,
    has_touchpad_lock: true,
    has_rapid_charge: true,
};

/// Profile of the running machine, when the project tested its configuration
/// ([`crate::support`]), from world-readable DMI and PCI ids (under the `LEGION_CONTROL_SYSFS_ROOT`
/// test root when set). Blocks on sysfs: call it off the main loop.
pub fn current() -> Option<&'static HardwareProfile> {
    crate::support::of(&crate::read::Sysfs::from_env()).profile
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliders_are_consistent() {
        for s in PROFILE_82RG.custom_sliders {
            assert!(
                s.min <= s.custom_default && s.custom_default <= s.max,
                "{}",
                s.key
            );
            assert_eq!((s.custom_default - s.min) % s.step, 0, "{}", s.key);
        }
        let c = PROFILE_82RG.fan_curve;
        assert!(c.fan1_rpm.windows(2).all(|w| w[0] <= w[1]));
        assert!(c.min_levels.iter().all(|&l| l >= 1 && l <= c.levels));
        let top = PROFILE_82RG.fan_full_speed_rpm;
        assert!(top[0] > c.fan1_rpm[9] && top[1] > c.fan2_rpm[9]);
    }
}
