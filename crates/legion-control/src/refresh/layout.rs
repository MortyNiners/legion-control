//! What to ask Mutter for: the layout it reports, with nothing changed but the refresh rate of the
//! built-in panel. Pure functions on the answer of `GetCurrentState`.
//!
//! `ApplyMonitorsConfig` replaces the whole layout and takes a default for everything it is not
//! told, so every other monitor, and every setting of each, goes back as it was reported. What
//! cannot be given back is a reason to change nothing ([`Blocked::Layout`]).

use std::collections::HashMap;

use legion_control_core::PowerSource;
use zbus::OwnedVariant;

pub type Properties = HashMap<String, OwnedVariant>;
/// Connector, vendor, product, serial number.
pub type Spec = (String, String, String, String);
/// ID, width, height, refresh rate, preferred scale, supported scales, properties.
pub type Mode = (String, i32, i32, f64, f64, Vec<f64>, Properties);
pub type Monitor = (Spec, Vec<Mode>, Properties);
/// Position, scale, transform, primary, the monitors that show it, properties.
pub type Logical = (i32, i32, f64, u32, bool, Vec<Spec>, Properties);
/// `GetCurrentState`: serial, monitors, logical monitors, properties.
pub type State = (u32, Vec<Monitor>, Vec<Logical>, Properties);
/// A logical monitor for `ApplyMonitorsConfig`: each monitor is connector, mode and settings.
pub type Placed = (i32, i32, f64, u32, bool, Vec<(String, String, Properties)>);

/// The rate on battery is the lowest one from here up: "60 Hz" can be 59.94. Below it a desktop is
/// no fun.
const LOWEST: f64 = 59.0;

/// Monitor properties that only inform. Every other one is a setting and goes back as it is, also
/// one that a later Mutter adds (it ignores names it does not take).
const INFORMATION: [&str; 9] = [
    "width-mm",
    "height-mm",
    "max-screen-size",
    "is-builtin",
    "display-name",
    "privacy-screen-state",
    "min-refresh-rate",
    "is-for-lease",
    "supported-color-modes",
];

/// Why the rate cannot be switched in this layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    NoPanel,
    PanelOff,
    /// Another monitor shows the same picture.
    Mirrored,
    /// At this resolution.
    OneRate,
    /// Something in it could not be given back as it is.
    Layout,
}

/// The panel's rates, in Hz.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rates {
    pub plugged_in: f64,
    pub on_battery: f64,
}

#[derive(Debug)]
pub enum Plan {
    /// The panel runs at the right rate, in this mode.
    Done(String),
    Apply(Change),
}

/// The arguments of `ApplyMonitorsConfig`, and the panel's mode in them.
#[derive(Debug)]
pub struct Change {
    pub serial: u32,
    pub mode: String,
    pub logical: Vec<Placed>,
    pub properties: Properties,
}

/// How to bring the panel to its rate for `source`.
pub fn plan(state: &State, source: PowerSource) -> Result<Plan, Blocked> {
    let (serial, monitors, logical, properties) = state;
    let (spec, modes, _) = active_panel(state)?;
    let now = current(modes).ok_or(Blocked::Layout)?;
    let (high, low) = choices(modes, now).ok_or(Blocked::OneRate)?;
    let wanted = match source {
        PowerSource::PluggedIn => high,
        PowerSource::Battery => low,
    };
    if wanted.0 == now.0 {
        return Ok(Plan::Done(now.0.clone()));
    }

    let mut placed = Vec::new();
    for (x, y, scale, transform, primary, shown_on, other) in logical {
        // There is no way to send these back.
        if !other.is_empty() {
            return Err(Blocked::Layout);
        }
        let mut screens = Vec::new();
        for shown in shown_on {
            let (_, modes, settings) = find(monitors, shown).ok_or(Blocked::Layout)?;
            let mode = if shown == spec {
                if !wanted.5.iter().any(|s| (s - scale).abs() < 1e-3) {
                    return Err(Blocked::Layout);
                }
                wanted
            } else {
                current(modes).ok_or(Blocked::Layout)?
            };
            screens.push((shown.0.clone(), mode.0.clone(), kept(settings)));
        }
        placed.push((*x, *y, *scale, *transform, *primary, screens));
    }
    Ok(Plan::Apply(Change {
        serial: *serial,
        mode: wanted.0.clone(),
        logical: placed,
        properties: global(monitors, properties)?,
    }))
}

/// The two rates the panel would get; while it is off, at its preferred resolution.
pub fn rates(state: &State) -> Result<Rates, Blocked> {
    let (_, modes, _) = active_panel(state).or_else(|blocked| {
        let mut panels = state.1.iter().filter(|m| flag(&m.2, "is-builtin"));
        panels.next().ok_or(blocked)
    })?;
    let mode = current(modes)
        .or_else(|| modes.iter().find(|m| flag(&m.6, "is-preferred")))
        .ok_or(Blocked::Layout)?;
    let (high, low) = choices(modes, mode).ok_or(Blocked::OneRate)?;
    Ok(Rates {
        plugged_in: high.3,
        on_battery: low.3,
    })
}

/// The mode the panel runs in.
pub fn panel_mode(state: &State) -> Result<&str, Blocked> {
    let (_, modes, _) = active_panel(state)?;
    Ok(&current(modes).ok_or(Blocked::Layout)?.0)
}

/// The connected monitors, for comparing.
pub fn connected(state: &State) -> Vec<Spec> {
    let mut specs: Vec<Spec> = state.1.iter().map(|m| m.0.clone()).collect();
    specs.sort();
    specs
}

/// The built-in panel, if it shows a picture of its own.
pub(super) fn active_panel(state: &State) -> Result<&Monitor, Blocked> {
    let (_, monitors, logical, _) = state;
    let mut result = Err(Blocked::NoPanel);
    for panel in monitors.iter().filter(|m| flag(&m.2, "is-builtin")) {
        match logical.iter().find(|l| l.5.contains(&panel.0)) {
            None if result.is_err() => result = Err(Blocked::PanelOff),
            None => {}
            Some(l) if l.5.len() > 1 => return Err(Blocked::Mirrored),
            // Two built-in screens: not known what is right for them.
            Some(_) if result.is_ok() => return Err(Blocked::Layout),
            Some(_) => result = Ok(panel),
        }
    }
    result
}

/// The modes with the highest and the lowest rate that differ from `mode` in nothing else: the same
/// resolution, variable refresh rate on or off as it is.
fn choices<'a>(modes: &'a [Mode], mode: &Mode) -> Option<(&'a Mode, &'a Mode)> {
    let alike = |m: &&Mode| {
        (m.1, m.2) == (mode.1, mode.2)
            && is_variable(m) == is_variable(mode)
            && flag(&m.6, "is-interlaced") == flag(&mode.6, "is-interlaced")
    };
    let by_rate = |a: &&Mode, b: &&Mode| a.3.total_cmp(&b.3);
    let high = modes.iter().filter(alike).max_by(by_rate)?;
    let low = modes
        .iter()
        .filter(alike)
        .filter(|m| m.3 >= LOWEST)
        .min_by(by_rate)?;
    // 59.94 and 60 Hz are one rate.
    (high.3 - low.3 >= 1.0).then_some((high, low))
}

pub(super) fn is_variable(mode: &Mode) -> bool {
    let kind = mode.6.get("refresh-rate-mode");
    kind.and_then(|v| <&str>::try_from(v).ok()) == Some("variable")
}

fn current(modes: &[Mode]) -> Option<&Mode> {
    modes.iter().find(|m| flag(&m.6, "is-current"))
}

fn find<'a>(monitors: &'a [Monitor], spec: &Spec) -> Option<&'a Monitor> {
    monitors.iter().find(|m| m.0 == *spec)
}

pub(super) fn flag(properties: &Properties, name: &str) -> bool {
    properties
        .get(name)
        .is_some_and(|v| bool::try_from(v) == Ok(true))
}

/// A monitor's settings, under the names `ApplyMonitorsConfig` takes.
fn kept(reported: &Properties) -> Properties {
    reported
        .iter()
        .filter(|(name, _)| !INFORMATION.contains(&name.as_str()))
        .map(|(name, value)| {
            let name = match name.as_str() {
                "is-underscanning" => "underscanning",
                name => name,
            };
            (name.to_owned(), value.clone())
        })
        .collect()
}

/// The settings of the layout as a whole.
fn global(monitors: &[Monitor], reported: &Properties) -> Result<Properties, Blocked> {
    let mut properties = Properties::new();
    // Refused where it cannot be changed; there is only one then.
    if flag(reported, "supports-changing-layout-mode") {
        let mode = reported.get("layout-mode").ok_or(Blocked::Layout)?;
        properties.insert("layout-mode".into(), mode.clone());
    }
    // Handed to a VR headset's software, say; forgotten unless they are named again.
    let leased: Vec<&Spec> = monitors
        .iter()
        .filter(|m| flag(&m.2, "is-for-lease"))
        .map(|m| &m.0)
        .collect();
    if !leased.is_empty() {
        let leased = zbus::Variant::from(leased.into_iter().cloned().collect::<Vec<Spec>>());
        let leased = OwnedVariant::try_from(leased).map_err(|_| Blocked::Layout)?;
        properties.insert("monitors-for-lease".into(), leased);
    }
    Ok(properties)
}

#[cfg(test)]
pub mod testing {
    use super::*;

    pub fn value(v: impl Into<zbus::Variant<'static>>) -> OwnedVariant {
        OwnedVariant::try_from(v.into()).unwrap()
    }

    pub fn props(list: &[(&str, zbus::Variant<'static>)]) -> Properties {
        list.iter()
            .map(|(k, v)| ((*k).to_owned(), value(v.try_clone().unwrap())))
            .collect()
    }

    pub fn spec(connector: &str) -> Spec {
        let vendor = if connector.starts_with("eDP") {
            ("BOE", "0x0a9b", "0x00000000")
        } else {
            ("DEL", "DELL U2723QE", "7Q1XYZ3")
        };
        (
            connector.into(),
            vendor.0.into(),
            vendor.1.into(),
            vendor.2.into(),
        )
    }

    /// Resolution, rate and "+vrr" as in Mutter's mode IDs.
    pub fn mode(id: &str, scales: &[f64]) -> Mode {
        let (size, rate) = id.split_once('@').unwrap();
        let (w, h) = size.split_once('x').unwrap();
        let vrr = rate.ends_with("+vrr");
        let mut properties = Properties::new();
        if vrr {
            properties.insert("refresh-rate-mode".into(), value("variable"));
        }
        (
            id.into(),
            w.parse().unwrap(),
            h.parse().unwrap(),
            rate.trim_end_matches("+vrr").parse().unwrap(),
            scales[0],
            scales.to_vec(),
            properties,
        )
    }

    /// 4/3 as the 82RG's Mutter reports it (a `float` in a `double`).
    pub const SCALE: f64 = 1.333_333_373_069_763_2;

    /// The panel of the 82RG as GNOME Shell 50.1 reports it, running in `current`.
    pub fn panel(current: Option<&str>) -> Monitor {
        let full = [1.0, 1.25, SCALE, 1.666_666_626_930_236_8, 2.0, 2.5];
        let half = [1.0, 1.25, SCALE, 1.5, 2.0];
        let mut modes = vec![
            mode("2560x1600@165.004", &full),
            mode("2560x1600@165.004+vrr", &full),
            mode("2560x1600@60.002", &full),
            mode("2560x1600@60.002+vrr", &full),
            mode("1920x1200@165.004", &half),
            mode("1920x1200@165.004+vrr", &half),
            mode("1920x1080@165.004", &half),
        ];
        modes[0].6.insert("is-preferred".into(), value(true));
        set_current(&mut modes, current);
        let properties = props(&[
            ("is-underscanning", false.into()),
            ("is-builtin", true.into()),
            ("display-name", "Built-in display".into()),
            ("min-refresh-rate", 60i32.into()),
            ("is-for-lease", false.into()),
            ("color-mode", 0u32.into()),
            ("supported-color-modes", vec![0u32, 2, 1].into()),
            ("rgb-range", 1u32.into()),
        ]);
        (spec("eDP-2"), modes, properties)
    }

    pub fn external(connector: &str, current: Option<&str>) -> Monitor {
        let mut modes = vec![
            mode("3840x2160@59.997", &[1.0, 1.5, 2.0]),
            mode("3840x2160@29.981", &[1.0, 1.5, 2.0]),
            mode("2560x1440@59.951", &[1.0, 1.25]),
        ];
        set_current(&mut modes, current);
        let properties = props(&[
            ("is-builtin", false.into()),
            ("display-name", "Dell 27\"".into()),
            ("is-for-lease", false.into()),
            ("color-mode", 1u32.into()),
            ("supported-color-modes", vec![0u32, 1].into()),
            ("rgb-range", 3u32.into()),
        ]);
        (spec(connector), modes, properties)
    }

    pub fn set_current(modes: &mut [Mode], id: Option<&str>) {
        for mode in modes {
            mode.6.remove("is-current");
            if Some(mode.0.as_str()) == id {
                mode.6.insert("is-current".into(), value(true));
            }
        }
    }

    pub fn shown(x: i32, y: i32, scale: f64, primary: bool, on: &[&str]) -> Logical {
        let specs = on.iter().map(|c| spec(c)).collect();
        (x, y, scale, 0, primary, specs, Properties::new())
    }

    pub fn state(monitors: Vec<Monitor>, logical: Vec<Logical>) -> State {
        let properties = props(&[
            ("layout-mode", 1u32.into()),
            ("supports-changing-layout-mode", true.into()),
        ]);
        (7, monitors, logical, properties)
    }

    /// The laptop alone, its panel in `current`.
    pub fn laptop(current: &str) -> State {
        state(
            vec![panel(Some(current))],
            vec![shown(0, 0, SCALE, true, &["eDP-2"])],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{testing::*, *};
    use PowerSource::{Battery, PluggedIn};

    fn change(state: &State, source: PowerSource) -> Change {
        match plan(state, source) {
            Ok(Plan::Apply(change)) => change,
            other => panic!("{other:?}"),
        }
    }

    fn done(state: &State, source: PowerSource) -> String {
        match plan(state, source) {
            Ok(Plan::Done(mode)) => mode,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_the_rate_changes() {
        // (running, plugged in, on battery): variable refresh rate stays as it is.
        let table = [
            ("2560x1600@165.004", None, Some("2560x1600@60.002")),
            ("2560x1600@165.004+vrr", None, Some("2560x1600@60.002+vrr")),
            ("2560x1600@60.002", Some("2560x1600@165.004"), None),
            ("2560x1600@60.002+vrr", Some("2560x1600@165.004+vrr"), None),
        ];
        for (running, plugged_in, on_battery) in table {
            let state = laptop(running);
            for (source, wanted) in [(PluggedIn, plugged_in), (Battery, on_battery)] {
                match wanted {
                    Some(mode) => assert_eq!(change(&state, source).mode, mode),
                    None => assert_eq!(done(&state, source), running),
                }
            }
        }
        // All but the mode, as reported: the settings, the scale to the last bit, the layout mode.
        let asked = change(&laptop("2560x1600@60.002+vrr"), PluggedIn);
        assert_eq!(asked.serial, 7);
        let settings = props(&[
            ("underscanning", false.into()),
            ("color-mode", 0u32.into()),
            ("rgb-range", 1u32.into()),
        ]);
        let screen = ("eDP-2".into(), "2560x1600@165.004+vrr".into(), settings);
        assert_eq!(asked.logical, [(0, 0, SCALE, 0, true, vec![screen])]);
        assert_eq!(asked.properties, props(&[("layout-mode", 1u32.into())]));
    }

    #[test]
    fn other_monitors_stay_as_they_are() {
        let mut laptop = shown(3840, 432, SCALE, false, &["eDP-2"]);
        laptop.3 = 2;
        let mut pair = shown(0, 0, 1.5, true, &["DP-1", "DP-2"]);
        pair.3 = 1;
        let mut leased = external("DP-4", None);
        leased.2.insert("is-for-lease".into(), value(true));
        // A setting of a later Mutter goes back too.
        let mut first = external("DP-1", Some("3840x2160@29.981"));
        first.2.insert("max-bpc".into(), value(10u32));
        let state = state(
            vec![
                first,
                panel(Some("2560x1600@165.004+vrr")),
                external("DP-2", Some("3840x2160@59.997")),
                // Connected but off: not listed, as GNOME Settings does.
                external("HDMI-1", None),
                leased,
            ],
            vec![pair, laptop],
        );
        let asked = change(&state, Battery);
        let external = props(&[("color-mode", 1u32.into()), ("rgb-range", 3u32.into())]);
        let mut first = external.clone();
        first.insert("max-bpc".into(), value(10u32));
        let panel = props(&[
            ("underscanning", false.into()),
            ("color-mode", 0u32.into()),
            ("rgb-range", 1u32.into()),
        ]);
        assert_eq!(
            asked.logical,
            [
                (
                    0,
                    0,
                    1.5,
                    1,
                    true,
                    vec![
                        ("DP-1".into(), "3840x2160@29.981".into(), first),
                        ("DP-2".into(), "3840x2160@59.997".into(), external),
                    ]
                ),
                (
                    3840,
                    432,
                    SCALE,
                    2,
                    false,
                    vec![("eDP-2".into(), "2560x1600@60.002+vrr".into(), panel)]
                ),
            ]
        );
        let named = &asked.properties["monitors-for-lease"];
        assert_eq!(*named.value_signature(), "a(ssss)");
        assert_eq!(asked.properties["layout-mode"], value(1u32));
    }

    #[test]
    fn the_layout_mode_is_sent_only_where_it_can_change() {
        let mut state = laptop("2560x1600@60.002");
        state.3.remove("supports-changing-layout-mode");
        assert!(change(&state, PluggedIn).properties.is_empty());
        state.3 = props(&[("supports-changing-layout-mode", true.into())]);
        assert_eq!(plan(&state, PluggedIn).unwrap_err(), Blocked::Layout);
    }

    #[test]
    fn picks_the_lowest_rate_that_is_about_60_hz() {
        let run = |ids: &[&str], running: &str| {
            let mut state = laptop("2560x1600@60.002");
            state.1[0].1 = ids.iter().map(|id| mode(id, &[SCALE])).collect();
            set_current(&mut state.1[0].1, Some(running));
            rates(&state).map(|r| (r.plugged_in, r.on_battery))
        };
        assert_eq!(
            run(
                &[
                    "9x9@40",
                    "9x9@48",
                    "9x9@59.94",
                    "9x9@60",
                    "9x9@120",
                    "9x9@240"
                ],
                "9x9@60"
            ),
            Ok((240.0, 59.94))
        );
        assert_eq!(run(&["9x9@90", "9x9@144"], "9x9@90"), Ok((144.0, 90.0)));
        for one in [
            &["9x9@60"][..],
            &["9x9@59.94", "9x9@60"],
            &["9x9@40", "9x9@60"],
        ] {
            assert_eq!(run(one, "9x9@60"), Err(Blocked::OneRate), "{one:?}");
        }
        // Another resolution or variable refresh rate is another thing to the user.
        let other = ["9x9@60", "8x8@120", "9x9@120+vrr"];
        assert_eq!(run(&other, "9x9@60"), Err(Blocked::OneRate));
        assert_eq!(run(&["9x9@40", "9x9@48"], "9x9@48"), Err(Blocked::OneRate));
    }

    #[test]
    fn does_nothing_to_a_layout_it_cannot_keep() {
        let blocked = |state: &State| plan(state, PluggedIn).map(|p| format!("{p:?}"));
        let fine = || laptop("2560x1600@60.002");
        assert!(blocked(&fine()).is_ok());

        let mut tv = fine();
        tv.1[0].2.insert("is-builtin".into(), value(false));
        assert_eq!(blocked(&tv), Err(Blocked::NoPanel));
        assert_eq!(rates(&tv), Err(Blocked::NoPanel));

        // The lid is closed or the panel switched off: known rates, nothing to do.
        let docked = state(
            vec![panel(None), external("DP-1", Some("3840x2160@59.997"))],
            vec![shown(0, 0, 1.5, true, &["DP-1"])],
        );
        assert_eq!(blocked(&docked), Err(Blocked::PanelOff));
        assert_eq!(rates(&docked).unwrap().plugged_in, 165.004);

        let mirrored = state(
            vec![
                panel(Some("1920x1080@165.004")),
                external("DP-1", Some("2560x1440@59.951")),
            ],
            vec![shown(0, 0, 1.0, true, &["DP-1", "eDP-2"])],
        );
        assert_eq!(blocked(&mirrored), Err(Blocked::Mirrored));

        let mut lower = fine();
        set_current(&mut lower.1[0].1, Some("1920x1200@165.004"));
        assert_eq!(blocked(&lower), Err(Blocked::OneRate));

        let mut no_mode = fine();
        set_current(&mut no_mode.1[0].1, None);
        assert_eq!(blocked(&no_mode), Err(Blocked::Layout));
        let mut unknown = fine();
        unknown.2[0].6.insert("workspace".into(), value(3u32));
        assert_eq!(blocked(&unknown), Err(Blocked::Layout));
        let mut scaled = fine();
        scaled.2[0].2 = 1.1;
        assert_eq!(blocked(&scaled), Err(Blocked::Layout));
        let mut other = state(
            vec![panel(Some("2560x1600@60.002")), external("DP-1", None)],
            vec![
                shown(0, 0, SCALE, true, &["eDP-2"]),
                shown(1920, 0, 1.0, false, &["DP-1"]),
            ],
        );
        assert_eq!(blocked(&other), Err(Blocked::Layout), "no current mode");
        other.1.pop();
        assert_eq!(blocked(&other), Err(Blocked::Layout), "not listed");
        let mut two = fine();
        let mut second = panel(Some("2560x1600@60.002"));
        second.0 = spec("eDP-1");
        two.1.push(second);
        two.2.push(shown(1920, 0, SCALE, false, &["eDP-1"]));
        assert_eq!(blocked(&two), Err(Blocked::Layout));
    }
}
