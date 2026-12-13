//! What the tray menu shows, as plain data built from the [`UiModel`] on the GTK thread and
//! handed to the tray thread (so it is `Send` and compares cheaply to skip identical updates).
//!
//! The sensor lines ([`SensorLines`]) change about every second while the rest changes only when
//! something happens; they are kept apart so the GTK side can send them less often (see
//! `Background::push_view`).

use std::sync::Arc;

use legion_control_core::ThermalMode;

use super::strings;
use crate::{
    data::{ServiceStatus, UiModel},
    i18n::language,
    pages::graphics,
};

/// The radio items, in menu order.
pub const MODES: [ThermalMode; 4] = ThermalMode::ALL;

/// PNG of the coloured mode dot shown in front of each radio item, indexed like [`MODES`].
pub type ModeDots = Arc<[Vec<u8>; 4]>;

#[derive(Clone, Debug, PartialEq)]
pub struct ModeEntry {
    pub mode: ThermalMode,
    pub label: String,
    pub enabled: bool,
}

/// Live readings: temperatures and fan speeds in the menu, and the tooltip that repeats them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SensorLines {
    pub temperatures: String,
    pub fans: String,
    pub tooltip: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrayView {
    /// Also the language of the texts that are not here.
    pub language: &'static str,
    pub header: String,
    pub modes: Vec<ModeEntry>,
    /// Index into [`MODES`] of the checked radio item.
    pub selected: Option<usize>,
    /// The service is not running: modes cannot be changed, a note says why.
    pub read_only: bool,
    pub gpu_mode: String,
    /// Current mode, for the coloured overlay on the panel icon.
    pub mode: Option<ThermalMode>,
    pub dots: ModeDots,
    pub sensors: SensorLines,
}

impl TrayView {
    pub fn from_model(m: &UiModel, dots: ModeDots) -> Self {
        let current = m.thermal_mode();
        let modes = MODES
            .into_iter()
            .map(|mode| {
                // The firmware enters Custom only on the full-power adapter (the service checks
                // too); already in Custom it stays checked and enabled. Not while the watchdog
                // holds it either.
                let needs_adapter = mode == ThermalMode::Custom
                    && current != Some(ThermalMode::Custom)
                    && !m.custom_adapter_ok();
                let held = mode == ThermalMode::Custom && m.custom_held().is_some();
                ModeEntry {
                    mode,
                    label: strings::mode_item(mode, needs_adapter),
                    enabled: !needs_adapter
                        && !held
                        && m.can_change()
                        && m.thermal_mode_selectable(mode),
                }
            })
            .collect();
        Self {
            language: language().tag,
            header: strings::header(m.power.ac_online, m.power.battery.percent),
            modes,
            selected: current.and_then(|c| MODES.iter().position(|&x| x == c)),
            read_only: matches!(
                m.service,
                ServiceStatus::NotRunning { .. } | ServiceStatus::Starting
            ),
            gpu_mode: strings::gpu_mode(
                graphics::running_mode(m).map(graphics::mode_name),
                graphics::auto_now(m).and_then(|auto| graphics::auto_short(auto.line)),
            ),
            mode: current,
            dots,
            sensors: SensorLines {
                temperatures: strings::temperatures(m.cpu.temp_c, m.gpu.temp_c),
                fans: strings::fans(m.fans),
                tooltip: strings::tooltip(current, m.cpu.temp_c, m.gpu.temp_c),
            },
        }
    }

    /// Equal apart from the sensor lines: nothing changed that has to reach the shell at once.
    pub fn same_apart_from_sensors(&self, other: &Self) -> bool {
        self.language == other.language
            && self.header == other.header
            && self.modes == other.modes
            && self.selected == other.selected
            && self.read_only == other.read_only
            && self.gpu_mode == other.gpu_mode
            && self.mode == other.mode
            && self.dots == other.dots
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::demo;

    fn m_full_power() -> bool {
        demo::model(false).settings.ac_full_power == Some(true)
    }

    #[test]
    fn custom_needs_the_full_power_adapter() {
        let mut m = demo::model(false);
        m.settings.ac_full_power = Some(false);
        let custom = view(&m).modes[3].clone();
        assert!(!custom.enabled);
        assert_eq!(custom.label, "Custom · needs the full-power adapter");
        m.settings.ac_full_power = Some(true);
        assert_eq!(
            view(&m).modes[3].enabled,
            m.thermal_mode_selectable(ThermalMode::Custom)
        );
        // Through lenovo-wmi-other the laptop's own adapter input counts, as for the service.
        m.settings.ac_full_power = None;
        m.caps.mainline_custom = true;
        for (online, enabled) in [(Some(true), true), (Some(false), false), (None, false)] {
            m.settings.ac_online = online;
            assert_eq!(view(&m).modes[3].enabled, enabled, "{online:?}");
        }
        // Not while the watchdog that left it holds it.
        m.settings.ac_online = Some(true);
        m.settings.thermal_warning = Some(legion_control_core::ThermalWarning {
            sensor: "cpu".into(),
            celsius: 105.0,
            since_unix_s: 0,
            action: legion_control_core::WatchdogAction::LeftCustom,
        });
        let custom = view(&m).modes[3].clone();
        assert!(!custom.enabled);
        assert_eq!(custom.label, "Custom");
    }

    fn view(m: &UiModel) -> TrayView {
        TrayView::from_model(m, Arc::default())
    }

    #[test]
    fn demo_matches_the_tray_sample() {
        let v = view(&demo::model(false));
        assert_eq!(v.header, "Legion Control · Plugged in · 87 %");
        assert_eq!(v.selected, Some(2), "Performance is checked");
        assert_eq!(v.sensors.temperatures, "CPU 54 °C · GPU 61 °C");
        assert_eq!(v.sensors.fans, "Fans 2 900 · 3 100 RPM");
        assert_eq!(v.gpu_mode, "GPU mode · Hybrid");
        assert!(!v.read_only);
        let enabled: Vec<bool> = v.modes.iter().map(|e| e.enabled).collect();
        // Custom needs the full-power adapter, which the demo has.
        let custom_ok = m_full_power();
        assert_eq!(enabled, [true, true, true, custom_ok]);
    }

    #[test]
    fn the_gpu_line_follows_hybrid_auto() {
        use demo::LockService::{NotRunning, Reports};
        use legion_control_core::{GpuAutoState::*, GpuMode};
        let mut m = demo::model(false);
        demo::run_gpu_mode(&mut m, GpuMode::Auto);
        assert_eq!(view(&m).gpu_mode, "GPU mode · Hybrid-Auto");
        for (lock, line) in [
            (Reports(Asleep, None), "GPU mode · Hybrid-Auto · GPU asleep"),
            (
                Reports(InUse, None),
                "GPU mode · Hybrid-Auto · GPU still in use",
            ),
            (
                NotRunning,
                "GPU mode · Hybrid-Auto · the lock isn’t running",
            ),
        ] {
            demo::run_lock_service(&mut m, lock);
            assert_eq!(view(&m).gpu_mode, line);
        }
        demo::run_gpu_mode(&mut m, GpuMode::Dgpu);
        assert_eq!(view(&m).gpu_mode, "GPU mode · dGPU only");
    }

    #[test]
    fn read_only_without_the_service() {
        let v = view(&demo::model(true));
        assert!(v.read_only);
        assert!(v.modes.iter().all(|e| !e.enabled));
        assert_eq!(v.selected, Some(2), "the current mode is still shown");
    }

    #[test]
    fn sleeping_gpu_and_missing_sensors_read_as_dashes() {
        let mut m = demo::model(false);
        m.gpu.temp_c = None;
        m.fans = None;
        m.settings.thermal_mode = None;
        let v = view(&m);
        assert_eq!(v.sensors.temperatures, "CPU 54 °C · GPU —");
        assert_eq!(v.sensors.fans, "Fans —");
        assert_eq!(v.selected, None);
        assert_eq!(v.mode, None);
    }

    /// The tray keeps our kernel module's fans: on a model whose owner tested the fans of the
    /// firmware it has none.
    #[test]
    fn the_fans_of_the_firmware_stay_out_of_the_tray() {
        use crate::data::firmware_fans::FirmwareFan;
        let mut m = demo::model(false);
        m.fans = None;
        m.firmware_fans = Some(vec![FirmwareFan {
            number: 1,
            rpm: Some(2400),
            max: Some(5000),
        }]);
        assert_eq!(view(&m).sensors.fans, "Fans —");
    }

    #[test]
    fn sensor_changes_are_told_apart() {
        let m = demo::model(false);
        let dots = ModeDots::default();
        let a = TrayView::from_model(&m, dots.clone());
        let mut warmer = m.clone();
        warmer.cpu.temp_c = Some(71.0);
        let b = TrayView::from_model(&warmer, dots.clone());
        assert_ne!(a, b);
        assert!(a.same_apart_from_sensors(&b), "only a temperature changed");
        let mut quiet = m.clone();
        quiet.settings.thermal_mode = Some(ThermalMode::Quiet);
        assert!(!a.same_apart_from_sensors(&TrayView::from_model(&quiet, dots)));
        let dark_dots: ModeDots = Arc::new([vec![1], vec![2], vec![3], vec![4]]);
        assert!(
            !a.same_apart_from_sensors(&TrayView::from_model(&m, dark_dots)),
            "new menu dots (theme change) go out at once"
        );
    }
}
