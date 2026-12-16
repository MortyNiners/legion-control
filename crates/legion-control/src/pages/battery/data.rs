//! What the page shows, before it is turned into text ([`super::present`]).
//!
//! Most values come from the shared [`UiModel`] (sampled by the metrics thread).
//! The capacities in Wh and the voltage are not in the model; they are read here from the
//! world-readable attributes of the battery (BAT0 or BAT1) on a GIO worker thread, never on the
//! GTK main loop (battery attributes are ACPI-backed and can be slow): once when the page is
//! built, again whenever it is shown, and every few seconds while it stays on screen. A page
//! that was never opened, or a window hidden in the tray, reads nothing. Demo mode uses the
//! demo's numbers instead and does no I/O.

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

use gtk::{gio, glib, prelude::*};
use legion_control_core::{BatteryMode, read::Sysfs};

use crate::data::{
    Adapter, Controller, UiModel, demo,
    details::{self, PowerDetail},
};

/// How often the battery details are re-read while the page is on screen (the voltage moves
/// slowly).
const REFRESH: Duration = Duration::from_secs(5);

/// Battery facts the shared model does not carry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Details {
    /// Energy the battery holds when full now (`energy_full`), Wh.
    pub full_wh: Option<f64>,
    /// Energy it held when new (`energy_full_design`), Wh.
    pub design_wh: Option<f64>,
    /// `voltage_now`, V.
    pub voltage_v: Option<f64>,
    /// The machine has a hardware profile, i.e. its BIOS option to power on with the lid is
    /// documented (it is mentioned only there).
    pub known_model: bool,
}

/// Reads [`Details`] from sysfs. Blocking: call it on a worker thread.
pub fn read_details(sysfs: &Sysfs) -> Details {
    let PowerDetail {
        full_wh,
        design_wh,
        voltage_v,
        ..
    } = details::read_power(sysfs);
    Details {
        full_wh,
        design_wh,
        voltage_v,
        known_model: sysfs.support().profile.is_some(),
    }
}

/// Keeps `store` filled with fresh [`Details`] for as long as `page` exists: one reading now,
/// one on every map, and one every [`REFRESH`] while the page is mapped. A reading that differs
/// triggers a repaint through the controller, which keeps the screenshot mode's frozen view
/// untouched.
pub fn watch(
    ctrl: &Controller,
    page: &impl IsA<gtk::Widget>,
    store: Weak<RefCell<Option<Details>>>,
) {
    let reader = Rc::new(Reader {
        ctrl: ctrl.clone(),
        store,
        sysfs: Sysfs::from_env(),
        busy: Cell::new(false),
    });
    reader.request();

    let r = reader.clone();
    page.connect_map(move |_| r.request());

    let weak = page.upcast_ref::<gtk::Widget>().downgrade();
    glib::timeout_add_local(REFRESH, move || {
        let Some(page) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if reader.store.strong_count() == 0 {
            return glib::ControlFlow::Break;
        }
        if page.is_mapped() {
            reader.request();
        }
        glib::ControlFlow::Continue
    });
}

struct Reader {
    ctrl: Controller,
    store: Weak<RefCell<Option<Details>>>,
    sysfs: Sysfs,
    /// A reading is in flight: a map during a slow read does not start a second one.
    busy: Cell<bool>,
}

impl Reader {
    fn request(self: &Rc<Self>) {
        if self.busy.replace(true) {
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let s = this.sysfs.clone();
            let result = gio::spawn_blocking(move || read_details(&s)).await;
            this.busy.set(false);
            let Ok(details) = result else {
                tracing::warn!("battery details: worker failed");
                return;
            };
            let Some(store) = this.store.upgrade() else {
                return;
            };
            let before = store.replace(Some(details.clone()));
            drop(store);
            if before != Some(details) {
                this.ctrl.notify();
            }
        });
    }
}

/// `power_supply` status values the page tells apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Charging,
    Discharging,
    Full,
    NotCharging,
}

impl Status {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "Charging" => Some(Self::Charging),
            "Discharging" => Some(Self::Discharging),
            "Full" => Some(Self::Full),
            "Not charging" => Some(Self::NotCharging),
            _ => None,
        }
    }
}

/// Everything the battery panel shows, as values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inputs {
    pub percent: Option<u32>,
    pub status: Option<Status>,
    /// On a charger, any kind.
    pub ac: Option<bool>,
    pub adapter: Option<Adapter>,
    /// Minutes to full (charging) or to empty (discharging), from energy and power_now.
    pub minutes: Option<u32>,
    /// How long the laptop has been on battery, time asleep included; `None` on a charger and when
    /// the app did not see the charger go ([`UiModel::on_battery_minutes`]).
    pub on_battery_minutes: Option<u32>,
    pub power_w: Option<f64>,
    pub mode: Option<BatteryMode>,
    pub cycles: Option<u32>,
    pub full_wh: Option<f64>,
    pub design_wh: Option<f64>,
    /// Health from the model, used when the capacities are not known (yet).
    pub health_pct: Option<f64>,
    pub voltage_v: Option<f64>,
}

impl Inputs {
    pub fn live(m: &UiModel, details: Option<&Details>, mode: Option<BatteryMode>) -> Self {
        let b = &m.power.battery;
        let status = b.status.as_deref().and_then(Status::parse);
        let adapter = m.adapter();
        // Without an adapter attribute, the firmware or the charging status still tells it.
        let ac = m.power.ac_online.or(match status {
            _ if adapter == Some(Adapter::Full) => Some(true),
            Some(Status::Discharging) => Some(false),
            Some(_) => Some(true),
            None => None,
        });
        Self {
            percent: b.percent,
            status,
            ac,
            adapter,
            minutes: m.power.minutes,
            on_battery_minutes: m.on_battery_minutes(),
            power_w: b.power_watts,
            mode,
            cycles: b.cycle_count,
            full_wh: details.and_then(|d| d.full_wh),
            design_wh: details.and_then(|d| d.design_wh),
            health_pct: b.health_percent,
            voltage_v: details.and_then(|d| d.voltage_v),
        }
    }

    /// The demo's numbers. Status and time follow the selected mode: charging (25 min to full),
    /// conservation (holding, discharging slowly to the limit) or rapid charge (12 min to full).
    /// Unplugged, they are the demo model's.
    pub fn demo(m: &UiModel, mode: Option<BatteryMode>) -> Self {
        let (status, minutes, power_w) = match mode {
            _ if m.power.ac_online == Some(false) => (Status::Discharging, m.power.minutes, 41.0),
            Some(BatteryMode::Conservation) => (Status::Discharging, None, 1.2),
            Some(BatteryMode::Rapid) => (Status::Charging, Some(12), 46.5),
            _ => (Status::Charging, Some(25), 22.3),
        };
        let d = demo_details();
        Self {
            percent: m.power.battery.percent,
            status: Some(status),
            ac: m.power.ac_online,
            adapter: m.adapter(),
            minutes,
            on_battery_minutes: m.on_battery_minutes(),
            power_w: Some(power_w),
            mode,
            cycles: Some(214),
            full_wh: d.full_wh,
            design_wh: d.design_wh,
            health_pct: None,
            voltage_v: d.voltage_v,
        }
    }
}

/// The demo model's battery. The voltage takes the place of a battery temperature, which this
/// firmware does not expose.
pub fn demo_details() -> Details {
    let PowerDetail {
        full_wh,
        design_wh,
        voltage_v,
        ..
    } = demo::BATTERY;
    Details {
        full_wh,
        design_wh,
        voltage_v,
        known_model: true,
    }
}

/// Demo only. The Battery demo has Conservation selected, while the shared demo model says
/// Normal. The page shows Conservation until the mode is changed here
/// or on another page.
pub struct DemoMode {
    baseline: Option<BatteryMode>,
    shown: Cell<Option<BatteryMode>>,
}

impl DemoMode {
    pub fn new(m: &UiModel) -> Self {
        Self {
            baseline: m.battery_mode(),
            shown: Cell::new(m.demo.then_some(BatteryMode::Conservation)),
        }
    }

    /// The mode to show: the model's, unless the demo override still applies.
    pub fn resolve(&self, m: &UiModel) -> Option<BatteryMode> {
        let current = m.battery_mode();
        match self.shown.get() {
            Some(shown) if current == self.baseline => Some(shown),
            _ => {
                self.shown.set(None);
                current
            }
        }
    }

    /// The user picked a mode: from now on the model decides.
    pub fn release(&self) {
        self.shown.set(None);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use legion_control_core::paths;

    use super::*;

    #[test]
    fn reads_energy_or_converts_charge() {
        let root = std::env::temp_dir().join(format!("lc-battery-{}", std::process::id()));
        let bat = root.join(paths::BAT_DIR.trim_start_matches('/'));
        fs::create_dir_all(&bat).unwrap();
        let put = |name: &str, v: &str| fs::write(bat.join(name), v).unwrap();
        put("type", "Battery\n");
        put("energy_full", "69890000\n");
        put("energy_full_design", "80000000\n");
        put("voltage_now", "17389000\n");
        let d = read_details(&Sysfs::new(&root));
        assert_eq!(d.full_wh, Some(69.89));
        assert_eq!(d.design_wh, Some(80.0));
        assert_eq!(d.voltage_v, Some(17.389));
        assert!(!d.known_model);

        fs::remove_file(bat.join("energy_full")).unwrap();
        fs::remove_file(bat.join("energy_full_design")).unwrap();
        put("charge_full", "4000000\n");
        put("charge_full_design", "5000000\n");
        put("voltage_min_design", "15000000\n");
        let d = read_details(&Sysfs::new(&root));
        assert_eq!(d.full_wh, Some(60.0));
        assert_eq!(d.design_wh, Some(75.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_power_supply_status() {
        assert_eq!(Status::parse("Not charging"), Some(Status::NotCharging));
        assert_eq!(Status::parse("Unknown"), None);
    }
}
