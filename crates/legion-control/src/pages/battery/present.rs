//! Turns [`Inputs`] into the texts and tones of the battery panel. Pure, so the rules can be
//! tested without GTK.

use legion_control_core::BatteryMode;

use super::{
    data::{Inputs, Status},
    strings as s,
};
use crate::{
    data::Adapter,
    strings::{self as app, NO_VALUE},
    widgets::{common::BadgeTone, meter::MeterTone},
};

/// Below this charge, on battery, the bar turns red (same rule as the Dashboard's Power card).
const LOW_PERCENT: u32 = 15;
/// From this charge on, a battery that still reports "Charging" but takes in (almost) nothing is
/// treated as full: the EC keeps "Charging" for a while at the top.
const TOPPED_UP_PERCENT: u32 = 99;
/// Below this charge power nothing really flows into the battery (W).
const TRICKLE_W: f64 = 0.5;

#[derive(Clone, Debug, PartialEq)]
pub struct Presentation {
    pub percent: String,
    pub fraction: f64,
    pub meter_tone: MeterTone,
    pub badge: Option<(&'static str, BadgeTone)>,
    pub eta: String,
    /// Under it, while power flows: how fast the battery charges, or how long the laptop has been
    /// on battery.
    pub power_line: Option<String>,
    pub power_line_tip: Option<&'static str>,
    pub health: String,
    pub capacity: String,
    pub cycles: String,
    pub voltage: String,
    pub adapter: &'static str,
    pub adapter_caption: String,
    /// What a weaker charger means, or why the adapter's class is not known.
    pub adapter_tooltip: Option<&'static str>,
    pub adapter_connected: Option<bool>,
}

pub fn present(i: &Inputs) -> Presentation {
    let conservation = i.mode == Some(BatteryMode::Conservation);
    let on_battery = i.ac == Some(false);

    // Health from the capacities shown next to it, rounded down so it never looks better than
    // the numbers below it ("71.6 of 80 Wh" is 89.5 %, shown as 89 %).
    let health = match (i.full_wh, i.design_wh) {
        (Some(full), Some(design)) if design > 0.0 => Some(full / design * 100.0),
        _ => i.health_pct,
    };

    // "Charging" at the top with no charge flowing in (or a 0 min estimate) is a full battery:
    // a "Rapid charging" badge next to a full bar would contradict itself.
    let topped_up = i.status == Some(Status::Charging)
        && i.percent.is_some_and(|p| p >= TOPPED_UP_PERCENT)
        && (i.minutes == Some(0) || i.power_w.is_some_and(|w| w.abs() < TRICKLE_W));
    let status = if topped_up {
        Some(Status::Full)
    } else {
        i.status
    };

    let badge = match (i.ac, status) {
        (Some(false), _) => Some((app::ON_BATTERY(), BadgeTone::Neutral)),
        (Some(true), Some(_)) if conservation => Some((
            s::mode_title(BatteryMode::Conservation),
            BadgeTone::Positive,
        )),
        (_, Some(Status::Charging)) if i.mode == Some(BatteryMode::Rapid) => {
            Some((s::BADGE_RAPID_CHARGING(), BadgeTone::Positive))
        }
        (_, Some(Status::Charging)) => Some((app::BADGE_CHARGING(), BadgeTone::Positive)),
        (_, Some(Status::Full)) => Some((app::BADGE_FULL(), BadgeTone::Positive)),
        (_, Some(Status::NotCharging)) => Some((app::BADGE_NOT_CHARGING(), BadgeTone::Warning)),
        (Some(true), Some(Status::Discharging)) => {
            Some((app::BADGE_DISCHARGING(), BadgeTone::Warning))
        }
        (None, Some(Status::Discharging)) => Some((app::ON_BATTERY(), BadgeTone::Neutral)),
        _ => None,
    };

    let eta = match (i.ac, status) {
        (Some(false), _) => s::eta_on_battery(i.minutes),
        (Some(true), Some(Status::Charging)) if conservation => s::ETA_CHARGING_TO_LIMIT().into(),
        (Some(true), Some(Status::Discharging)) if conservation => {
            s::ETA_HOLDING_DISCHARGING().into()
        }
        (Some(true), Some(_)) if conservation => s::ETA_HOLDING().into(),
        // The estimate rounds to 0 min, and the EC keeps "Charging" for a while at 100 %.
        (Some(true), Some(Status::Charging)) => match i.minutes {
            _ if i.percent.is_some_and(|p| p >= 100) => s::ETA_ALMOST_FULL().into(),
            Some(0) => s::ETA_ALMOST_FULL().into(),
            Some(m) => s::eta_full_in(m),
            None => s::ETA_CHARGING().into(),
        },
        (Some(true), Some(Status::Full)) => s::ETA_FULL().into(),
        (Some(true), Some(Status::NotCharging)) => s::ETA_NOT_CHARGING().into(),
        (Some(true), Some(Status::Discharging)) => s::eta_plugged_discharging(i.minutes),
        (Some(true), None) => app::PLUGGED_IN().into(),
        (None, _) => s::ETA_UNKNOWN().into(),
    };

    // On battery the adapter's card says what the laptop draws, so this line says for how long.
    let power_line = match (i.ac, status) {
        (Some(false), _) => i.on_battery_minutes.map(s::on_battery_for),
        (_, Some(Status::Charging)) => i.power_w.filter(|w| *w >= TRICKLE_W).map(s::charging_at),
        _ => None,
    };
    let power_line_tip = (i.ac == Some(false) && power_line.is_some()).then(s::ON_BATTERY_FOR_TIP);

    let (adapter, adapter_caption) = match i.ac {
        Some(true) => (
            app::PLUGGED_IN(),
            match i.adapter {
                Some(Adapter::Full) => s::ADAPTER_FULL(),
                Some(Adapter::Limited) => s::ADAPTER_LIMITED(),
                _ => s::ADAPTER_CONNECTED(),
            }
            .to_owned(),
        ),
        Some(false) => (
            app::ON_BATTERY(),
            match i.power_w.filter(|w| *w > 0.05) {
                Some(w) => s::adapter_drawing(w),
                None => s::ADAPTER_NOT_CONNECTED().to_owned(),
            },
        ),
        None => (NO_VALUE, s::ADAPTER_UNKNOWN().to_owned()),
    };

    let percent = i.percent.map(|p| p.min(100));
    Presentation {
        percent: percent.map_or_else(|| NO_VALUE.to_owned(), |p| app::percent(p.into())),
        fraction: f64::from(percent.unwrap_or(0)) / 100.0,
        meter_tone: if on_battery && percent.is_some_and(|p| p < LOW_PERCENT) {
            MeterTone::Negative
        } else {
            MeterTone::Positive
        },
        badge,
        eta,
        power_line,
        power_line_tip,
        health: health.map_or_else(|| NO_VALUE.to_owned(), |h| app::percent(h.max(0.0).floor())),
        capacity: s::capacity(i.full_wh, i.design_wh),
        cycles: i
            .cycles
            .map_or_else(|| NO_VALUE.to_owned(), |c| app::thousands(c.into())),
        voltage: s::voltage(i.voltage_v),
        adapter,
        adapter_caption,
        adapter_tooltip: match i.adapter {
            _ if i.ac != Some(true) => None,
            Some(Adapter::Full) => None,
            Some(Adapter::Limited) => Some(s::ADAPTER_LIMITED_TOOLTIP()),
            _ => Some(s::ADAPTER_CONNECTED_TOOLTIP()),
        },
        adapter_connected: i.ac,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{UiModel, demo};

    #[test]
    fn reproduces_the_demo() {
        let m = demo::model(false);
        let p = present(&Inputs::demo(&m, Some(BatteryMode::Conservation)));
        assert_eq!(p.percent, "87 %");
        assert_eq!(
            p.badge,
            Some((
                s::mode_title(BatteryMode::Conservation),
                BadgeTone::Positive
            ))
        );
        assert_eq!(p.eta, s::ETA_HOLDING_DISCHARGING());
        assert_eq!(p.health, "89 %");
        assert_eq!(p.capacity, "71.6 of 80\u{a0}Wh design capacity");
        assert_eq!(p.cycles, "214");
        assert_eq!(p.adapter, "Plugged in");
        // Same adapter story as the GPU overclock of the demo: applied.
        assert_eq!(p.adapter_caption, s::ADAPTER_FULL());
        assert_eq!(p.adapter_tooltip, None);

        // The demo's other two states.
        let normal = present(&Inputs::demo(&m, Some(BatteryMode::Normal)));
        assert_eq!(
            normal.badge,
            Some((app::BADGE_CHARGING(), BadgeTone::Positive))
        );
        assert_eq!(normal.eta, "Plugged in · full in about 25 min");
        let rapid = present(&Inputs::demo(&m, Some(BatteryMode::Rapid)));
        assert_eq!(
            rapid.badge,
            Some((s::BADGE_RAPID_CHARGING(), BadgeTone::Positive))
        );
        assert_eq!(rapid.eta, "Plugged in · full in about 12 min");
        assert_eq!(p.power_line, None, "holding below full");
        assert_eq!(normal.power_line.as_deref(), Some("Charging at 22.3 W"));
        assert_eq!(rapid.power_line.as_deref(), Some("Charging at 46.5 W"));
        // Unplugged: since when.
        let mut m = m;
        demo::unplug(&mut m);
        let unplugged = present(&Inputs::demo(&m, Some(BatteryMode::Conservation)));
        assert_eq!(
            unplugged.power_line.as_deref(),
            Some("On battery for 38 min")
        );
    }

    #[test]
    fn the_adapter_tile_says_what_is_plugged_in() {
        let tile = |change: &dyn Fn(&mut UiModel)| {
            let mut m = demo::model(false);
            change(&mut m);
            let p = present(&Inputs::live(&m, None, None));
            (p.adapter, p.adapter_caption, p.adapter_tooltip)
        };
        let is = |title, caption: &str, tooltip| (title, caption.to_owned(), tooltip);
        assert_eq!(
            tile(&|_| {}),
            is("Plugged in", "Connected · full-power adapter", None)
        );
        assert_eq!(
            tile(&|m| m.settings.ac_full_power = Some(false)),
            is(
                "Plugged in",
                "Connected · weaker charger, such as USB-C",
                Some(s::ADAPTER_LIMITED_TOOLTIP())
            )
        );
        assert_eq!(
            tile(&|m| m.settings.ac_full_power = None),
            is(
                "Plugged in",
                "Connected · type unknown",
                Some(s::ADAPTER_CONNECTED_TOOLTIP())
            )
        );
        assert_eq!(
            tile(&|m| m.power.ac_online = Some(false)),
            is("On battery", "Not connected · drawing 41.0 W", None)
        );
        assert_eq!(
            tile(&|m| {
                m.power.ac_online = None;
                m.power.battery.status = None;
                m.settings.ac_full_power = None;
            }),
            is(NO_VALUE, s::ADAPTER_UNKNOWN(), None)
        );
    }

    #[test]
    fn this_laptop_on_rapid_charge() {
        // Values read on the 82RG: [Fast], Charging, 99 %, 69.89 / 80 Wh, 367 cycles.
        let p = present(&Inputs {
            percent: Some(99),
            status: Some(Status::Charging),
            ac: Some(true),
            adapter: Some(Adapter::Full),
            minutes: Some(5),
            on_battery_minutes: None,
            power_w: Some(8.7),
            mode: Some(BatteryMode::Rapid),
            cycles: Some(367),
            full_wh: Some(69.89),
            design_wh: Some(80.0),
            health_pct: Some(87.4),
            voltage_v: Some(17.389),
        });
        assert_eq!(p.badge.map(|b| b.0), Some(s::BADGE_RAPID_CHARGING()));
        assert_eq!(p.eta, "Plugged in · full in about 5 min");
        assert_eq!(p.health, "87 %");
        assert_eq!(p.capacity, "69.9 of 80\u{a0}Wh design capacity");
        assert_eq!(p.voltage, "Voltage 17.4\u{a0}V");
        assert_eq!(p.adapter_caption, s::ADAPTER_FULL());
        assert_eq!(p.power_line.as_deref(), Some("Charging at 8.7 W"));
        assert_eq!(p.power_line_tip, None);

        // Topped up: the kernel still says Charging and the estimate is 0 min.
        let full = present(&Inputs {
            percent: Some(100),
            status: Some(Status::Charging),
            ac: Some(true),
            minutes: Some(0),
            mode: Some(BatteryMode::Rapid),
            ..Inputs::default()
        });
        assert_eq!(full.badge, Some((app::BADGE_FULL(), BadgeTone::Positive)));
        assert_eq!(full.eta, s::ETA_FULL());

        // Same at 100 % with no charge power and no estimate (the live render's case).
        let full = present(&Inputs {
            percent: Some(100),
            status: Some(Status::Charging),
            ac: Some(true),
            power_w: Some(0.0),
            mode: Some(BatteryMode::Rapid),
            ..Inputs::default()
        });
        assert_eq!(full.badge.map(|b| b.0), Some(app::BADGE_FULL()));
        assert_eq!(full.eta, s::ETA_FULL());
        assert_eq!(full.power_line, None, "nothing flows");

        // Still taking charge at 100 %: charging, almost full.
        let topping = present(&Inputs {
            percent: Some(100),
            status: Some(Status::Charging),
            ac: Some(true),
            power_w: Some(4.2),
            mode: Some(BatteryMode::Rapid),
            ..Inputs::default()
        });
        assert_eq!(topping.badge.map(|b| b.0), Some(s::BADGE_RAPID_CHARGING()));
        assert_eq!(topping.eta, s::ETA_ALMOST_FULL());
    }

    /// The power line: the charging rate while the battery takes in energy, and how long the
    /// laptop has been on battery once the app saw the charger go.
    #[test]
    fn the_power_line() {
        let line = |inputs: Inputs| {
            let p = present(&inputs);
            (p.power_line, p.power_line_tip)
        };
        let charging = Inputs {
            percent: Some(60),
            status: Some(Status::Charging),
            ac: Some(true),
            power_w: Some(22.34),
            mode: Some(BatteryMode::Normal),
            ..Inputs::default()
        };
        assert_eq!(
            line(charging.clone()),
            (Some("Charging at 22.3 W".into()), None)
        );
        // Conservation charging up to its limit: still a rate.
        let to_limit = Inputs {
            mode: Some(BatteryMode::Conservation),
            power_w: Some(3.0),
            ..charging.clone()
        };
        assert_eq!(line(to_limit).0.as_deref(), Some("Charging at 3.0 W"));
        // A trickle, nothing flowing, no reading, not charging, a weaker charger that drains it.
        for (power_w, status) in [
            (Some(0.3), Status::Charging),
            (None, Status::Charging),
            (Some(5.0), Status::NotCharging),
            (Some(5.0), Status::Full),
            (Some(5.0), Status::Discharging),
        ] {
            let inputs = Inputs {
                power_w,
                status: Some(status),
                ..charging.clone()
            };
            assert_eq!(line(inputs), (None, None), "{power_w:?} {status:?}");
        }

        let on_battery = Inputs {
            percent: Some(64),
            status: Some(Status::Discharging),
            ac: Some(false),
            power_w: Some(12.3),
            on_battery_minutes: Some(70),
            ..Inputs::default()
        };
        let tip = Some(s::ON_BATTERY_FOR_TIP());
        assert_eq!(
            line(on_battery.clone()),
            (Some("On battery for 1 h 10 min".into()), tip)
        );
        let just_now = Inputs {
            on_battery_minutes: Some(0),
            ..on_battery.clone()
        };
        assert_eq!(
            line(just_now),
            (Some("On battery for less than a minute".into()), tip)
        );
        // The app started on battery: since when is not known.
        let unknown = Inputs {
            on_battery_minutes: None,
            ..on_battery
        };
        assert_eq!(line(unknown), (None, None));
    }

    #[test]
    fn on_battery_and_unknown() {
        let p = present(&Inputs {
            percent: Some(9),
            status: Some(Status::Discharging),
            ac: Some(false),
            minutes: Some(70),
            power_w: Some(12.34),
            mode: Some(BatteryMode::Conservation),
            ..Inputs::default()
        });
        assert_eq!(p.badge, Some((app::ON_BATTERY(), BadgeTone::Neutral)));
        assert_eq!(p.eta, "On battery · about 1 h 10 min left");
        assert_eq!(p.meter_tone, MeterTone::Negative);
        assert_eq!(p.adapter_caption, "Not connected · drawing 12.3 W");

        let empty = present(&Inputs::default());
        assert_eq!(empty.percent, NO_VALUE);
        assert_eq!(empty.badge, None);
        assert_eq!(empty.eta, s::ETA_UNKNOWN());
        assert_eq!(empty.health, NO_VALUE);
        assert_eq!(empty.adapter, NO_VALUE);

        // Capacities not read yet: the model's health is used.
        let fallback = present(&Inputs {
            health_pct: Some(87.4),
            ..Inputs::default()
        });
        assert_eq!(fallback.health, "87 %");
    }
}
