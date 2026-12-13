//! When the rate is set and when it is left alone, against a pretended Mutter.

use std::collections::VecDeque;

use PowerSource::{Battery, PluggedIn};
use legion_control_core::follow::DEBOUNCE;

use super::{
    super::layout::testing::{SCALE, external, laptop, set_current, shown, state},
    *,
};

const HIGH: &str = "2560x1600@165.004+vrr";
const LOW: &str = "2560x1600@60.002+vrr";
/// A pick of the user's that the service never makes.
const ODD: &str = "2560x1600@165.004";

/// Applies what it is asked for, unless it has a refusal ready.
struct Fake {
    layout: Result<State, Reason>,
    refusals: VecDeque<Refusal>,
    /// The panel's modes asked for, each with the serial number given.
    asked: Vec<(String, u32)>,
    /// What the loop will hear, in this order.
    signals: Vec<Wake>,
    /// The panel's modes the saved layout was to get, each with the mode the panel ran in then.
    kept: Vec<(String, String)>,
}

impl Desktop for Fake {
    fn layout(&mut self) -> Result<State, Reason> {
        let state = self.layout.as_mut().map_err(|reason| *reason)?;
        // As if it changed all the time: the number must be a fresh one.
        state.0 += 1;
        Ok(state.clone())
    }

    fn apply(&mut self, change: &Change) -> Result<(), Refusal> {
        self.asked.push((change.mode.clone(), change.serial));
        match self.refusals.pop_front() {
            Some(refusal) => return Err(refusal),
            None => self.run(&change.mode),
        }
        Ok(())
    }

    fn keep_saved(&mut self, state: &State, mode: &str) {
        let running = layout::panel_mode(state).unwrap_or("off").to_owned();
        self.kept.push((mode.to_owned(), running));
    }
}

impl Fake {
    /// The panel gets another mode, and Mutter says so.
    fn run(&mut self, mode: &str) {
        set_current(&mut self.layout.as_mut().unwrap().1[0].1, Some(mode));
        self.signals.push(Wake::Layout);
    }

    /// The same after something that makes Mutter read its saved layout.
    fn restore(&mut self, mode: &str) {
        self.signals.push(Wake::Upset);
        self.run(mode);
    }

    /// Connects an external screen next to the panel.
    fn dock(&mut self) {
        let layout = self.layout.as_mut().unwrap();
        layout.1.push(external("DP-1", Some("3840x2160@59.997")));
        layout.2.push(shown(1920, 0, 1.5, false, &["DP-1"]));
    }
}

struct Rig {
    desktop: Fake,
    machine: Machine,
    now: Instant,
    source: Option<PowerSource>,
}

impl Rig {
    /// Just started in a new session, plugged in, with the saved layout at `mode`.
    fn started(mode: &str) -> Self {
        Self {
            desktop: Fake {
                layout: Ok(laptop(mode)),
                refusals: VecDeque::new(),
                asked: Vec::new(),
                signals: Vec::new(),
                kept: Vec::new(),
            },
            machine: Machine::new(None),
            now: Instant::now(),
            source: Some(PluggedIn),
        }
    }

    /// Running for a while, plugged in, at 165 Hz.
    fn settled() -> Self {
        let mut rig = Self::started(HIGH);
        assert_eq!(rig.later(60_000), [""; 0]);
        rig
    }

    /// Looks now, after every signal and as the machine wants until `ms` have passed, like the
    /// loop; returns the modes asked for.
    fn later(&mut self, ms: u64) -> Vec<String> {
        let end = self.now + Duration::from_millis(ms);
        loop {
            let signals = std::mem::take(&mut self.desktop.signals);
            if !signals.is_empty() {
                self.now += SETTLE;
            }
            self.machine.hear(&signals, self.now);
            let wait = self.machine.look(&mut self.desktop, self.now, self.source);
            match wait {
                _ if !self.desktop.signals.is_empty() => {}
                Some(left) if self.now + left <= end => self.now += left,
                _ => break,
            }
        }
        self.now = self.now.max(end);
        std::mem::take(&mut self.desktop.asked)
            .into_iter()
            .map(|(mode, _)| mode)
            .collect()
    }

    fn on(&mut self, source: Option<PowerSource>) -> Vec<String> {
        self.source = source;
        self.later(60_000)
    }

    fn reason(&self) -> Option<Reason> {
        self.machine.status().reason
    }

    /// The modes the saved layout was to get since the last call.
    fn kept(&mut self) -> Vec<String> {
        let kept = std::mem::take(&mut self.desktop.kept);
        kept.into_iter().map(|(mode, _)| mode).collect()
    }

    /// systemd starts the service again in the same session.
    fn restart(&mut self) {
        let status = serde_json::to_string(&self.machine.status()).unwrap();
        self.machine = Machine::new(serde_json::from_str(&status).ok());
    }
}

#[test]
fn sets_the_rate_once_per_change_of_power_source() {
    let mut rig = Rig::settled();
    assert_eq!(rig.on(Some(Battery)), [LOW]);
    assert_eq!(rig.later(600_000), [""; 0]);
    assert_eq!(rig.on(Some(PluggedIn)), [HIGH]);
    assert_eq!(rig.reason(), None);

    // Not before the change has lasted, and not for a loose plug.
    rig.source = Some(Battery);
    assert_eq!(rig.later(DEBOUNCE.as_millis() as u64 - 1), [""; 0]);
    assert_eq!(rig.on(Some(PluggedIn)), [""; 0]);
    // Unknown is no change.
    assert_eq!(rig.on(None), [""; 0]);
    assert_eq!(rig.reason(), Some(Reason::PowerUnknown));
    assert_eq!(rig.on(Some(PluggedIn)), [""; 0]);
    assert_eq!(rig.reason(), None);
}

#[test]
fn a_new_session_gets_its_rate_once() {
    // Login and switching on are the same: there is no status yet.
    for (saved, source, asked) in [
        (LOW, PluggedIn, Some(HIGH)),
        (HIGH, PluggedIn, None),
        (HIGH, Battery, Some(LOW)),
        (LOW, Battery, None),
    ] {
        let mut rig = Rig::started(saved);
        let asked: Vec<&str> = asked.into_iter().collect();
        assert_eq!(rig.on(Some(source)), asked, "{saved} {source:?}");
        assert_eq!(rig.machine.status().acted_on, Some(source));
        assert_eq!(rig.later(60_000), [""; 0]);
    }
    let mut rig = Rig::started(LOW);
    assert_eq!(rig.on(None), [""; 0]);
    assert_eq!(rig.on(Some(PluggedIn)), [HIGH], "once it is known");
}

#[test]
fn a_rate_picked_by_hand_stays_until_the_next_change() {
    let mut rig = Rig::settled();
    rig.desktop.run(LOW);
    assert_eq!(rig.later(60_000), [""; 0]);
    assert!(rig.machine.status().picked);
    // Also when the saved layout, which has the pick, comes back, and over a restart.
    rig.desktop.restore(LOW);
    assert_eq!(rig.later(60_000), [""; 0]);
    rig.restart();
    assert_eq!(rig.later(60_000), [""; 0]);
    assert!(rig.machine.status().picked);
    // The pick happens to be right on battery.
    assert_eq!(rig.on(Some(Battery)), [""; 0]);
    assert!(!rig.machine.status().picked);
    assert_eq!(rig.on(Some(PluggedIn)), [HIGH]);

    // Taken back ("Keep changes?" answered with no).
    rig.desktop.run(ODD);
    rig.later(5000);
    assert!(rig.machine.status().picked);
    rig.desktop.run(HIGH);
    assert_eq!(rig.later(5000), [""; 0]);
    assert!(!rig.machine.status().picked);
    // Variable refresh rate switched off by hand stays off.
    rig.desktop.run(ODD);
    rig.later(5000);
    assert_eq!(rig.on(Some(Battery)), ["2560x1600@60.002"]);
}

#[test]
fn a_restart_of_the_service_is_no_change() {
    let mut rig = Rig::settled();
    rig.restart();
    assert_eq!(rig.later(60_000), [""; 0]);
    // The charger was pulled meanwhile.
    rig.restart();
    assert_eq!(rig.on(Some(Battery)), [LOW]);
}

#[test]
fn the_rate_comes_back_after_mutter_restored_its_saved_layout() {
    // The lid was closed and opened, or the laptop slept, on the same power source.
    let mut rig = Rig::settled();
    rig.desktop.restore(LOW);
    assert_eq!(rig.later(1000), [HIGH]);
    // As often as it happens, also when Mutter takes its time.
    rig.desktop.signals.push(Wake::Upset);
    assert_eq!(rig.later(3000), [""; 0]);
    rig.desktop.run(LOW);
    assert_eq!(rig.later(1000), [HIGH]);

    // Longer behind a closed lid or blanked, unnoticed otherwise.
    let open = std::mem::replace(&mut rig.desktop.layout, Err(Reason::PanelOff));
    rig.desktop.signals.push(Wake::Desktop);
    assert_eq!(rig.later(60_000), [""; 0]);
    assert_eq!(rig.reason(), None, "nothing is waiting");
    rig.desktop.layout = open;
    rig.desktop.restore(LOW);
    assert_eq!(rig.later(1000), [HIGH]);

    // A monitor is connected, and Mutter takes what it knows about the two.
    rig.desktop.dock();
    rig.desktop.restore(LOW);
    assert_eq!(rig.later(1000), [HIGH]);

    // Long after, the same is a pick.
    rig.later(60_000);
    rig.desktop.run(LOW);
    assert_eq!(rig.later(60_000), [""; 0]);
    assert!(rig.machine.status().picked);
}

#[test]
fn a_screen_that_drops_out_for_a_moment_is_no_pick() {
    let mut rig = Rig::settled();
    rig.desktop.dock();
    rig.desktop.restore(HIGH);
    assert_eq!(rig.later(60_000), [""; 0]);
    // Gone and back before anybody looks: the same screens, and the saved rate.
    rig.desktop.signals.push(Wake::Upset);
    rig.desktop.restore(LOW);
    rig.desktop.run(LOW);
    assert_eq!(rig.later(1000), [HIGH]);
    assert!(!rig.machine.status().picked);
    // Back just before the look, and Mutter's answer to that just after it.
    rig.desktop.restore(HIGH);
    rig.desktop.signals.push(Wake::Upset);
    assert_eq!(rig.later(1000), [""; 0]);
    rig.desktop.run(LOW);
    assert_eq!(rig.later(1000), [HIGH]);
    assert!(!rig.machine.status().picked);
    // Right after a change of the service's own, whose signal comes first.
    rig.source = Some(Battery);
    rig.machine.look(&mut rig.desktop, rig.now, rig.source);
    rig.now += DEBOUNCE;
    rig.machine.look(&mut rig.desktop, rig.now, rig.source);
    assert_eq!(rig.desktop.signals, [Wake::Layout]);
    rig.desktop.restore(HIGH);
    assert_eq!(rig.later(1000), [LOW, LOW]);
    assert!(!rig.machine.status().picked);
}

#[test]
fn a_pick_soon_after_a_resume_stays() {
    // Mutter restored nothing, the right rate, or the saved one, which was set right again.
    for (restored, until_pick) in [(None, 6000), (Some(HIGH), 2000), (Some(LOW), 2000)] {
        let mut rig = Rig::settled();
        match restored {
            Some(mode) => rig.desktop.restore(mode),
            None => rig.desktop.signals.push(Wake::Upset),
        }
        let asked: &[&str] = if restored == Some(LOW) { &[HIGH] } else { &[] };
        assert_eq!(rig.later(until_pick), asked);
        rig.desktop.run(LOW);
        assert_eq!(rig.later(60_000), [""; 0], "{restored:?}");
        assert!(rig.machine.status().picked, "{restored:?}");
    }
    // A screen that blinks because of the pick does not make it Mutter's.
    let mut rig = Rig::settled();
    rig.desktop.run(LOW);
    rig.desktop.signals.push(Wake::Upset);
    assert_eq!(rig.later(60_000), [""; 0]);
    assert!(rig.machine.status().picked);
}

/// GNOME's countdown ends with any change, so none is made while it may run.
#[test]
fn leaves_new_display_settings_alone_until_they_are_kept_or_taken_back() {
    const COUNTDOWN: u64 = 20_000;
    // Somebody tries a mode out on the external screen, which goes black.
    let tried = || {
        let mut rig = Rig::settled();
        rig.desktop.dock();
        rig.desktop.restore(HIGH);
        assert_eq!(rig.later(60_000), [""; 0]);
        rig.desktop.signals.push(Wake::Layout);
        rig
    };
    // Unplugged meanwhile: it waits, says so, and makes up for it, once.
    let mut rig = tried();
    rig.source = Some(Battery);
    assert_eq!(rig.later(COUNTDOWN), [""; 0]);
    assert_eq!(rig.reason(), Some(Reason::JustChanged));
    assert_eq!(rig.later(6000), [LOW]);
    assert_eq!(rig.reason(), None);
    assert_eq!(rig.later(60_000), [""; 0]);

    // Taken back by GNOME: that is a change like any other.
    let mut rig = tried();
    rig.source = Some(Battery);
    assert_eq!(rig.later(COUNTDOWN), [""; 0]);
    rig.desktop.signals.push(Wake::Layout);
    assert_eq!(rig.later(COUNTDOWN), [""; 0]);
    assert_eq!(rig.later(10_000), [LOW]);

    // Plugged in again before it was over: nothing is due any more.
    let mut rig = tried();
    rig.source = Some(Battery);
    rig.later(10_000);
    assert_eq!(rig.on(Some(PluggedIn)), [""; 0]);
    assert_eq!(rig.reason(), None);

    // The saved layout comes back meanwhile: the same wait.
    let mut rig = tried();
    rig.later(5000);
    rig.desktop.restore(LOW);
    assert_eq!(rig.later(COUNTDOWN - 5000), [""; 0]);
    assert_eq!(rig.reason(), Some(Reason::JustChanged));
    assert_eq!(rig.later(10_000), [HIGH]);
    assert!(!rig.machine.status().picked);
}

#[test]
fn a_rate_tried_out_around_a_change_of_power_source() {
    // Picked before the change: that ends the pick, once the countdown is over.
    let mut rig = Rig::settled();
    rig.desktop.run(ODD);
    assert_eq!(rig.later(5000), [""; 0]);
    assert!(rig.machine.status().picked);
    rig.source = Some(Battery);
    assert_eq!(rig.later(15_000), [""; 0]);
    assert_eq!(rig.later(60_000), ["2560x1600@60.002"]);
    assert!(!rig.machine.status().picked);

    // Picked when the power source had changed already: it stays until the next change.
    let mut rig = Rig::settled();
    rig.source = Some(Battery);
    assert_eq!(rig.later(1000), [""; 0]);
    rig.desktop.run(ODD);
    assert_eq!(rig.later(60_000), [""; 0]);
    let status = rig.machine.status();
    assert!(status.picked);
    assert_eq!((status.acted_on, status.reason), (Some(Battery), None));
    assert_eq!(rig.on(Some(PluggedIn)), [""; 0], "the highest rate it is");

    // The same, but taken back: no pick.
    let mut rig = Rig::settled();
    rig.source = Some(Battery);
    rig.later(1000);
    rig.desktop.run(ODD);
    assert_eq!(rig.later(20_000), [""; 0]);
    rig.desktop.run(HIGH);
    assert_eq!(rig.later(60_000), [LOW]);
    assert!(!rig.machine.status().picked);
}

#[test]
fn waits_while_the_panel_is_not_there_to_switch() {
    let docked = state(
        vec![
            laptop("none").1.remove(0),
            external("DP-1", Some("3840x2160@59.997")),
        ],
        vec![shown(0, 0, 1.5, true, &["DP-1"])],
    );
    let mirrored = state(
        vec![
            laptop("1920x1080@165.004").1.remove(0),
            external("DP-1", Some("2560x1440@59.951")),
        ],
        vec![shown(0, 0, 1.0, true, &["eDP-2", "DP-1"])],
    );
    for (layout, reason) in [
        (Ok(docked), Reason::PanelOff),
        (Ok(mirrored), Reason::Mirrored),
        (Err(Reason::PanelOff), Reason::PanelOff),
        (Err(Reason::NoDesktop), Reason::NoDesktop),
    ] {
        let mut rig = Rig::settled();
        let usual = std::mem::replace(&mut rig.desktop.layout, layout);
        assert_eq!(rig.on(Some(Battery)), [""; 0], "{reason:?}");
        assert_eq!(rig.reason(), Some(reason));
        // The change is made up for, once, also by a restarted service.
        rig.restart();
        assert_eq!(rig.later(60_000), [""; 0], "{reason:?}");
        rig.desktop.layout = usual;
        assert_eq!(rig.later(60_000), [LOW], "{reason:?}");
        assert_eq!(rig.reason(), None);
        assert_eq!(rig.later(60_000), [""; 0]);
    }
}

#[test]
fn a_layout_it_cannot_keep_is_left_alone_until_the_next_change() {
    let mut rig = Rig::settled();
    // The user works at a resolution with one rate.
    rig.desktop.run("1920x1200@165.004+vrr");
    assert_eq!(rig.on(Some(Battery)), [""; 0]);
    assert_eq!(rig.reason(), Some(Reason::OneRate));
    // The full resolution again, at a rate of the user's choice.
    rig.desktop.run(HIGH);
    assert_eq!(rig.later(60_000), [""; 0]);
    assert_eq!(rig.on(Some(PluggedIn)), [""; 0]);
    assert_eq!(rig.reason(), None);

    rig.desktop.layout.as_mut().unwrap().2[0].2 = SCALE / 1.1;
    assert_eq!(rig.on(Some(Battery)), [""; 0]);
    assert_eq!(rig.reason(), Some(Reason::Layout));
    rig.desktop.layout = Err(Reason::NotAllowed);
    assert_eq!(rig.on(Some(PluggedIn)), [""; 0]);
    assert_eq!(rig.reason(), Some(Reason::NotAllowed));
}

#[test]
fn tries_again_once_and_only_with_fresh_information() {
    let mut rig = Rig::settled();
    let refused = || Refusal::Other("no".into());
    // Stale once: asked again with a new serial number.
    rig.desktop.refusals.push_back(Refusal::Stale);
    rig.source = Some(Battery);
    rig.machine.look(&mut rig.desktop, rig.now, rig.source);
    rig.now += DEBOUNCE;
    rig.machine.look(&mut rig.desktop, rig.now, rig.source);
    let serials: Vec<u32> = rig.desktop.asked.iter().map(|a| a.1).collect();
    assert_eq!(serials.len(), 2);
    assert_eq!(serials[1], serials[0] + 1);
    assert_eq!(rig.reason(), None);
    rig.desktop.asked.clear();

    // Refused, or stale twice: not again before the next change.
    for refusals in [vec![refused()], vec![Refusal::Stale, Refusal::Stale]] {
        let tries = refusals.len();
        rig.desktop.refusals = refusals.into();
        let (source, other) = match rig.source {
            Some(Battery) => (PluggedIn, LOW),
            _ => (Battery, HIGH),
        };
        rig.desktop.run(other);
        assert_eq!(rig.on(Some(source)).len(), tries);
        assert_eq!(rig.reason(), Some(Reason::Refused));
        assert_eq!(rig.later(600_000), [""; 0]);
        rig.restart();
        assert_eq!(rig.later(600_000), [""; 0]);
    }
}

#[test]
fn a_login_on_the_charger_at_the_saved_rate_changes_nothing() {
    // The saved layout has the rate for the charger: Mutter starts the session in it.
    let mut rig = Rig::started(HIGH);
    assert_eq!(rig.later(2900), [""; 0]);
    assert_eq!(
        rig.kept(),
        [""; 0],
        "not before the power source has lasted"
    );
    assert_eq!(rig.later(60_000), [""; 0], "no ApplyMonitorsConfig");
    assert_eq!(
        rig.kept(),
        [HIGH],
        "found right, and seen to in the saved layout"
    );
    assert_eq!(rig.reason(), None);

    // The desktop changes the layout while the service waits for the power source: still nothing.
    let mut rig = Rig::started(HIGH);
    rig.later(1000);
    rig.desktop.signals.push(Wake::Layout);
    rig.desktop.signals.push(Wake::Upset);
    assert_eq!(rig.later(600_000), [""; 0]);
    assert_eq!(rig.kept(), [HIGH]);

    // Saved at 60 Hz: one change, to the rate for the charger and nothing else first.
    let mut rig = Rig::started(LOW);
    rig.later(1000);
    rig.desktop.signals.push(Wake::Layout);
    assert_eq!(rig.later(600_000), [HIGH]);
}

#[test]
fn the_saved_layout_gets_the_rate_for_the_charger_once_per_session() {
    let mut rig = Rig::started(LOW);
    assert_eq!(rig.on(Some(PluggedIn)), [HIGH]);
    // Found in the layout the change was made from.
    assert_eq!(rig.desktop.kept, [(HIGH.to_owned(), LOW.to_owned())]);
    rig.kept();
    assert!(rig.machine.status().saved_layout);
    // Not again in this session: not after Mutter's saved layout came back, a change of power source,
    // or a restart of the service.
    rig.desktop.restore(LOW);
    assert_eq!(rig.later(1000), [HIGH]);
    assert_eq!(rig.on(Some(Battery)), [LOW]);
    assert_eq!(rig.on(Some(PluggedIn)), [HIGH]);
    rig.restart();
    assert_eq!(rig.later(60_000), [""; 0]);
    assert_eq!(rig.kept(), [""; 0]);

    // A login on battery: nothing for the saved layout, until it is on the charger.
    let mut rig = Rig::started(HIGH);
    assert_eq!(rig.on(Some(Battery)), [LOW]);
    assert_eq!(rig.later(600_000), [""; 0]);
    rig.desktop.restore(HIGH);
    assert_eq!(rig.later(1000), [LOW]);
    assert_eq!(rig.on(None), [""; 0]);
    assert_eq!(rig.kept(), [""; 0]);
    assert!(!rig.machine.status().saved_layout);
    assert_eq!(rig.on(Some(PluggedIn)), [HIGH]);
    assert_eq!(rig.kept(), [HIGH]);

    // Started again in a session where an earlier build set the rate: seen to at the first look,
    // only while it runs the rate for the charger.
    for (source, kept) in [(PluggedIn, &[HIGH][..]), (Battery, &[])] {
        let mut rig = Rig::settled();
        rig.on(Some(source));
        rig.kept();
        rig.machine.saved = false;
        rig.restart();
        assert_eq!(rig.later(60_000), [""; 0]);
        assert_eq!(rig.kept(), kept, "{source:?}");
    }
}

#[test]
fn only_the_rate_for_the_charger_goes_into_the_saved_layout() {
    // A pick of the user's, made when the charger was plugged in already.
    let mut rig = Rig::started(LOW);
    rig.source = Some(Battery);
    rig.later(60_000);
    rig.source = Some(PluggedIn);
    rig.later(1000);
    rig.desktop.run("2560x1600@60.002");
    assert_eq!(rig.later(600_000), [""; 0]);
    assert!(rig.machine.status().picked);
    rig.restart();
    rig.later(60_000);
    assert_eq!(rig.kept(), [""; 0]);

    // Not while the rate for the charger is not set: it is when that is done.
    let mirrored = state(
        vec![
            laptop("1920x1080@165.004").1.remove(0),
            external("DP-1", Some("2560x1440@59.951")),
        ],
        vec![shown(0, 0, 1.0, true, &["eDP-2", "DP-1"])],
    );
    let mut rig = Rig::started(LOW);
    let usual = std::mem::replace(&mut rig.desktop.layout, Ok(mirrored));
    assert_eq!(rig.on(Some(PluggedIn)), [""; 0]);
    assert_eq!(rig.reason(), Some(Reason::Mirrored));
    assert_eq!(rig.kept(), [""; 0]);
    rig.desktop.layout = usual;
    assert_eq!(rig.later(60_000), [HIGH]);
    assert_eq!(rig.kept(), [HIGH]);

    // Refused by Mutter, or a resolution with one rate.
    let mut rig = Rig::started(LOW);
    rig.desktop.refusals.push_back(Refusal::Other("no".into()));
    assert_eq!(rig.on(Some(PluggedIn)), [HIGH]);
    assert_eq!(rig.reason(), Some(Reason::Refused));
    assert_eq!(rig.kept(), [""; 0]);
    let mut rig = Rig::started("1920x1200@165.004+vrr");
    assert_eq!(rig.on(Some(PluggedIn)), [""; 0]);
    assert_eq!(rig.reason(), Some(Reason::OneRate));
    assert_eq!(rig.kept(), [""; 0]);
}

#[test]
fn several_signals_are_one_look() {
    let (wake, woken) = channel();
    assert!(sleep(&woken, Some(Duration::from_millis(1))).is_empty());
    wake.send(Wake::Power).unwrap();
    wake.send(Wake::Layout).unwrap();
    assert_eq!(sleep(&woken, None), [Wake::Power, Wake::Layout]);
    drop(wake);
    assert_eq!(sleep(&woken, None), [Wake::Lost]);
}

/// Reads the real desktop and changes nothing: `cargo test -p legion-control mutter_answers --
/// --ignored --nocapture`.
#[test]
#[ignore]
fn mutter_answers() {
    let session = zbus::block_on(display::session_bus()).unwrap();
    let system = zbus::block_on(display::system_bus()).unwrap();
    let mut mutter = zbus::block_on(Mutter::new(session, Some(system))).unwrap();
    let state = mutter.layout().unwrap();
    println!(
        "{:?}, {:?}",
        layout::panel_mode(&state),
        layout::rates(&state)
    );
    for source in PowerSource::ALL {
        println!("{source:?}: {:#?}", layout::plan(&state, source));
    }
}
