//! Every state that the events below lead the charging mode into, searched: from a fresh start, each
//! event is tried in each state, and after each the promises of the module must hold. The real module
//! runs on a simulated battery ([`super::simulated`]), with the time passed by hand.
//!
//! What it promises, once things have settled: as far as the driver can tell, both modes are never on
//! at once; the choice is what the user picked, or what somebody else set while the system ran,
//! whatever the charger, the firmware, sleep and restarts did since; the battery is in it as soon as
//! the firmware takes it; a choice that waits is shown as chosen; nothing is told that did not happen;
//! and nothing is written, or looked at without a client, any more.
//!
//! Known limits, which the search leaves out. What somebody else sets is undone, and told as changed
//! while the laptop was off or asleep:
//! - in another boot before the service's first decision (so a tool that sets the mode at every start
//!   is undone at every start);
//! - between logind's word of a sleep and the sleep, and between a wake and the first decision;
//! - before a sleep that nobody announced, if nothing read it;
//! - before a sleep or a stop, if nothing read it and the firmware is too busy then to answer in time.
//!
//! It is undone silently where it changes rapid charge alone in a [`Window`], where nothing read it
//! before the charger changed, and, if the last read did not tell about rapid charge (without our
//! kernel module none does), where the service was not running then. Normal instead of Rapid charge is
//! believed only with a charger that is surely the laptop's own: on battery, a Rapid charge that was
//! really turned off counts as hidden until the next charger.
//!
//! Taken for a choice is what a sleep changed, if the service is updated in the seconds after the wake,
//! or if the system was first suspended and then hibernated, the mode was read in between, and the
//! clocks miss the hibernation; and a hidden rapid charge, should a firmware begin to tell of it without
//! a change of the charger.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use legion_control_core::BatteryMode::{Conservation, Normal, Rapid};
use tempfile::TempDir;

use super::simulated::{Battery, Charger, Firmware, Switches, Writes};
use super::*;
use crate::hooks::{Cause, Change};
use crate::setter::testing::{fake_laptop, hw};
use crate::setter::written;
use crate::store::Store;

/// Between two reads of the state.
const STEP: Duration = Duration::from_secs(2);

/// What the firmware, BIOS setup or another system does to the two switches while Linux does not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reset {
    No,
    /// Rapid charge on, the firmware's own default, and conservation as it was.
    RapidOn,
    RapidOnly,
    ConservationOnly,
    Neither,
}

const RESETS: [Reset; 5] = [
    Reset::No,
    Reset::RapidOn,
    Reset::RapidOnly,
    Reset::ConservationOnly,
    Reset::Neither,
];
const CHARGERS: [Charger; 3] = [Charger::None, Charger::Weak, Charger::Full];

/// How a sleep begins and ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    /// The mode is read before it, and nothing after that until the wake.
    Plain,
    /// The service reads the state once more before the system is asleep.
    ReadBefore,
    /// Nobody announced it.
    Unannounced,
    /// The clocks do not tell of it, only logind, a while after the wake.
    ClockSetBack,
    /// The firmware takes a while to recognise the charger after the wake.
    Late,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// SetBatteryMode.
    Pick(BatteryMode),
    /// Another charger, or none; how long the firmware takes to recognise it.
    Plug(Charger, u8),
    /// A firmware that still tells about rapid charge without the charger stops doing so. Nothing looks
    /// yet.
    Forget,
    /// The charger is connected, and a read falls between the firmware telling about rapid charge and
    /// the charger being there.
    EarlyPlug,
    /// The charger is unplugged, and a read falls between the firmware hiding rapid charge and the
    /// charger being gone.
    SlowUnplug,
    /// As before, and it is the read before the system sleeps, which it then does.
    UnplugAndSleep,
    /// Another charger, or none, and the read right after that fails.
    PlugUnread(Charger),
    /// Another charger, or none, without an event of the kernel.
    PlugUntold(Charger),
    /// A tool writes the file. Nothing looks yet.
    Tool(BatteryMode),
    /// GNOME's "Preserve battery health", through UPower. Nothing looks yet.
    Gnome(bool),
    /// A sleep, from which the laptop wakes with this charger.
    Sleep(Charger, Reset, How),
    Reboot(Charger, Reset),
    /// The service alone, for an update.
    Restart,
    /// One step of time and a read.
    Step,
    /// The same with a read that fails, or that finds both modes on by mistake.
    Unread,
    Misread,
    /// The same with an answer that comes late and is wrong: every bit of the firmware's set, or none.
    Late(bool),
    /// The last answer before a sleep, or before the laptop is turned off, is one like that.
    LateEnd {
        all: bool,
        off: bool,
    },
    /// So much time that nothing is waited for any more.
    Settle,
    /// An hour without a read, and one after it.
    Hour,
    /// From now on writes fail, or work again.
    Writes(Writes),
}

fn events() -> Vec<Event> {
    let mut events = vec![
        Event::Restart,
        Event::Step,
        Event::Unread,
        Event::Misread,
        Event::Late(true),
        Event::Late(false),
        Event::Settle,
        Event::Hour,
        Event::Gnome(true),
        Event::Gnome(false),
        Event::Forget,
        Event::EarlyPlug,
        Event::SlowUnplug,
        Event::UnplugAndSleep,
        Event::Plug(Charger::None, 0),
        Event::Plug(Charger::Weak, 0),
        Event::Plug(Charger::Full, 0),
        Event::Plug(Charger::Full, 3),
        Event::PlugUnread(Charger::None),
        Event::PlugUnread(Charger::Full),
        Event::PlugUntold(Charger::None),
        Event::PlugUntold(Charger::Full),
    ];
    for (all, off) in [(true, false), (false, false), (true, true), (false, true)] {
        events.push(Event::LateEnd { all, off });
    }
    events.extend(BatteryMode::ALL.map(Event::Pick));
    events.extend(BatteryMode::ALL.map(Event::Tool));
    for reset in RESETS {
        for charger in CHARGERS {
            events.extend([
                Event::Sleep(charger, reset, How::Plain),
                Event::Reboot(charger, reset),
            ]);
        }
        events.extend([
            Event::Sleep(Charger::Full, reset, How::ReadBefore),
            Event::Sleep(Charger::None, reset, How::Unannounced),
            Event::Sleep(Charger::Full, reset, How::ClockSetBack),
            Event::Sleep(Charger::Full, reset, How::Late),
        ]);
    }
    events
}

/// With a driver whose writes fail at times.
fn troubled_events() -> Vec<Event> {
    let mut events = vec![
        Event::Writes(Writes::Taken),
        Event::Writes(Writes::Refused),
        Event::Writes(Writes::HalfDone),
        Event::Restart,
        Event::Step,
        Event::Unread,
        Event::Late(true),
        Event::Settle,
        Event::Hour,
        Event::Plug(Charger::None, 0),
        Event::Plug(Charger::Full, 3),
        Event::EarlyPlug,
        Event::SlowUnplug,
        Event::UnplugAndSleep,
        Event::Forget,
        Event::Sleep(Charger::Full, Reset::No, How::Plain),
        Event::Sleep(Charger::None, Reset::RapidOnly, How::ReadBefore),
        Event::Sleep(Charger::Full, Reset::RapidOn, How::Plain),
        Event::Sleep(Charger::Full, Reset::RapidOn, How::Late),
        Event::Sleep(Charger::Full, Reset::Neither, How::Plain),
        Event::Sleep(Charger::None, Reset::ConservationOnly, How::Plain),
    ];
    events.extend(BatteryMode::ALL.map(Event::Pick));
    for reset in RESETS {
        events.extend([
            Event::Reboot(Charger::Full, reset),
            Event::Reboot(Charger::None, reset),
        ]);
    }
    events
}

/// What the choice has to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Want {
    mode: BatteryMode,
    /// It may be this one as well: conservation was turned off where nobody can tell whether for
    /// Normal or for Rapid charge.
    or: Option<BatteryMode>,
}

impl Want {
    fn only(mode: BatteryMode) -> Self {
        Self { mode, or: None }
    }

    /// Without conservation, and nobody can tell which of the two.
    fn either() -> Self {
        Self {
            mode: Normal,
            or: Some(Rapid),
        }
    }

    fn fits(self, chosen: BatteryMode) -> bool {
        chosen == self.mode || Some(chosen) == self.or
    }
}

/// Everything there is, between two events.
#[derive(Clone)]
struct World {
    switches: Switches,
    /// GNOME's switch, as UPower stores it.
    gnome: bool,
    /// How many times the laptop started.
    boot: u32,
    inner: Inner,
    caps: Arc<Capabilities>,
    now: Instant,
    /// How long the system slept in all ([`slept_so_far`]).
    slept: Duration,
    want: Option<Want>,
    /// The firmware changed something while Linux did not run, in this boot or before it.
    changed_away: bool,
    /// A write failed in this boot: until the next one the battery may be in another mode.
    failed: bool,
}

/// What tells one [`World`] from another: ages in steps, up to where they stop to matter.
type Key = (
    (Switches, bool, Option<Want>, bool, bool),
    Option<(BatteryMode, BatteryMode, Option<bool>, bool, bool)>,
    Option<(BatteryMode, BatteryMode, bool)>,
    (bool, Option<Found>, bool, bool),
    (Option<Charger>, u32, bool, bool),
    (
        Option<(u64, usize)>,
        Option<(BatteryMode, u64)>,
        Option<u64>,
    ),
);

impl World {
    fn boot_id(&self) -> String {
        format!("{:032x}", self.boot)
    }

    fn key(&self) -> Key {
        let age_in = |step: Duration, since: Instant, most: Duration| {
            let age = self.now.duration_since(since).min(most);
            age.as_secs().div_ceil(step.as_secs())
        };
        let age = |since, most| age_in(STEP, since, most);
        // Of what takes a minute, larger ones are enough.
        let long_age = |since, most| age_in(5 * STEP, since, most);
        let inner = &self.inner;
        let boot = self.boot_id();
        let record = inner.record.as_ref().map(|r| {
            let same_boot = r.boot.as_deref() == Some(&boot);
            (r.chosen, r.seen, r.exact, r.rapid, same_boot)
        });
        let told = (inner.record.as_ref())
            .and_then(|r| r.restore.as_ref())
            .filter(|r| r.boot == boot)
            .map(|r| (r.report.found, r.report.chosen, r.report.restored));
        let charger = inner.charger.map(|c| match (c.online, c.full) {
            (Some(false), _) => Charger::None,
            (_, Some(false)) => Charger::Weak,
            _ => Charger::Full,
        });
        (
            (
                self.switches,
                self.gnome,
                self.want,
                self.changed_away,
                self.failed,
            ),
            record,
            told,
            (inner.looked, inner.found, inner.slept, inner.anew),
            (charger, inner.both_on_tries, inner.unsaved, inner.unread),
            (
                inner.window.map(|w| (age(w.since, SETTLE), w.tries)),
                inner.other.map(|(mode, since)| (mode, age(since, LASTING))),
                (inner.both_on_read)
                    .filter(|_| inner.gave_up())
                    .map(|at| long_age(at, BOTH_ON_EVERY)),
            ),
        )
    }

    fn chosen(&self) -> Option<BatteryMode> {
        self.inner.record.as_ref().map(|record| record.chosen)
    }

    /// What somebody else set is not the choice yet: nothing read it, or not for long enough.
    fn is_behind(&self) -> bool {
        self.want
            .zip(self.chosen())
            .is_some_and(|(want, chosen)| !want.fits(chosen))
    }
}

/// The laptop that the worlds take turns on.
struct Bench {
    battery: Battery,
    hw: Hw,
    /// GNOME's switch: UPower's file, and what it says.
    gnome: (PathBuf, Cell<Option<bool>>),
    state: PathBuf,
    /// The start-up capabilities without the service's own, by what the driver knows.
    caps: [Capabilities; 2],
    /// Our kernel module is there, which tells the laptop's own charger from a weaker one.
    module: bool,
    _dir: TempDir,
}

impl Bench {
    fn new(model: &str, firmware: Firmware) -> Self {
        // In memory where there is such a place: the store syncs every file to disk.
        let dir = TempDir::new_in("/dev/shm")
            .or_else(|_| TempDir::new())
            .unwrap();
        let sysfs = fake_laptop(model, &dir.path().join("sys"));
        let start = Switches::new(firmware, Charger::Full);
        let battery = Battery::install(&sysfs, start);
        let caps = [false, true].map(|knows| {
            battery.change(|s| s.driver_knows_rapid = knows);
            sysfs.capabilities()
        });
        assert_eq!(caps[0].battery_modes, [Normal, Conservation]);
        assert_eq!(caps[1].battery_modes, BatteryMode::ALL);
        // Both modes on: the service offers all three.
        battery.change(|s| s.conservation = true);
        assert!(battery.switches().both_on());
        assert_eq!(sysfs.capabilities().battery_modes, BatteryMode::ALL);
        battery.set(start);
        let gnome = sysfs.path(legion_control_core::paths::UPOWER_CHARGE_LIMIT);
        std::fs::create_dir_all(gnome.parent().unwrap()).unwrap();
        let module = sysfs.ac_full_power().is_some();
        let hw = hw(sysfs, dir.path());
        Self {
            battery,
            hw,
            gnome: (gnome, Cell::new(None)),
            state: dir.path().join("state"),
            caps,
            module,
            _dir: dir,
        }
    }

    fn set_gnome(&self, on: bool) {
        let (file, now) = &self.gnome;
        if now.replace(Some(on)) != Some(on) {
            std::fs::write(file, ["0", "1"][usize::from(on)]).unwrap();
        }
    }

    /// The service starts, with what is on disk.
    fn load(&self, boot: String) -> (Charging, Arc<Capabilities>) {
        let charging = Charging::load(Store::new(&self.state), Some(boot));
        let knows = self.battery.switches().driver_knows_rapid;
        let mut caps = self.caps[usize::from(knows)].clone();
        charging.extend_capabilities(&self.hw.sysfs, &mut caps);
        (charging, Arc::new(caps))
    }

    fn start(&self) -> World {
        let _ = std::fs::remove_file(self.state.join(CHARGING_FILE));
        let (charging, caps) = self.load(format!("{:032x}", 0));
        // The service reads the state once before it looks at it.
        let mut inner = charging.inner.into_inner().unwrap();
        inner.asleep = Some(Duration::ZERO);
        World {
            switches: self.battery.switches(),
            gnome: false,
            boot: 0,
            inner,
            caps,
            now: Instant::now(),
            slept: Duration::ZERO,
            want: None,
            changed_away: false,
            failed: false,
        }
    }
}

/// One event in one world.
struct Run<'a> {
    bench: &'a Bench,
    hw: Hw,
    world: World,
    /// What clients were told last: the reading and the mode that waits.
    shown: (Option<BatteryMode>, Option<BatteryMode>),
    writes: usize,
    /// The next read before an end is late and wrong ([`Event::LateEnd`]).
    late_end: Option<bool>,
}

impl<'a> Run<'a> {
    fn new(bench: &'a Bench, world: &World) -> Self {
        bench.battery.set(world.switches);
        bench.set_gnome(world.gnome);
        let mut run = Self {
            bench,
            hw: bench.hw.clone(),
            world: world.clone(),
            shown: (None, None),
            writes: 0,
            late_end: None,
        };
        run.serve(Charging {
            store: Store::new(&bench.state),
            boot: Some(world.boot_id()),
            inner: Mutex::new(world.inner.clone()),
            chosen: zruntime::Event::new(),
        });
        written::take();
        TEST_MEANWHILE.take();
        run.pass(Duration::ZERO);
        run.sleep(Duration::ZERO);
        run
    }

    fn serve(&mut self, charging: Charging) {
        self.hw.caps = self.world.caps.clone();
        self.hw.charging = Arc::new(charging);
    }

    fn charging(&self) -> &Charging {
        &self.hw.charging
    }

    fn switches(&self) -> Switches {
        self.bench.battery.switches()
    }

    fn change(&self, change: impl FnOnce(&mut Switches)) {
        self.bench.battery.change(change);
    }

    /// So much later.
    fn pass(&mut self, time: Duration) {
        self.world.now += time;
        TEST_CLOCK.set(Some(self.world.now));
    }

    fn sleep(&mut self, time: Duration) {
        self.world.slept += time;
        TEST_SLEPT.set(self.world.slept);
    }

    /// What the kernel tells now. Not from the files, of which there would be too many reads; that
    /// they say the same is checked in every state ([`Run::check`]).
    fn state(&self, types: ChargeTypes) -> State {
        let charger = self.switches().charger;
        State {
            battery_mode: (types.active.as_deref()).and_then(BatteryMode::from_charge_type),
            battery_both_on: types.both_on,
            battery_mode_late: types.late,
            ac_online: Some(charger != Charger::None),
            ac_full_power: self.bench.module.then_some(charger == Charger::Full),
            ..State::default()
        }
    }

    /// `service::refresh_locked`, as far as the charging mode goes. `wrong`: the driver finds both
    /// modes on by mistake.
    fn read_as(&mut self, cause: Cause, wrong: bool) {
        let state = |run: &Self, wrong: bool| {
            let kept = run.charging().before_read();
            let mut state = run.state(match wrong {
                true => ChargeTypes::both_on(),
                false => kept.unwrap_or_else(|| run.switches().types()),
            });
            run.charging().fill_state(&run.hw.caps, &mut state);
            state
        };
        let mut read = state(self, wrong);
        let change = Change {
            cause,
            before: &read,
            after: &read,
        };
        match self.charging().on_refresh(&self.hw, &change) {
            true => read = state(self, false),
            false => self.charging().fill_state(&self.hw.caps, &mut read),
        }
        self.shown = (read.battery_mode, read.battery_mode_waiting);
        self.note_writes();
        if let Some(report) = read.battery_mode_restore {
            assert!(
                report.restored || self.world.failed,
                "told of a failure that was none: {report:?}"
            );
            assert!(
                self.world.changed_away || !report.restored,
                "told of a change that was none: {report:?}"
            );
        }
    }

    fn read(&mut self) {
        self.read_as(Cause::Poll, false);
    }

    fn note_writes(&mut self) {
        let writes = written::take().len();
        self.writes += writes;
        self.world.failed |= writes > 0 && self.switches().writes != Writes::Taken;
    }

    fn step(&mut self) {
        self.step_as(false);
    }

    fn step_as(&mut self, wrong: bool) {
        self.pass(STEP);
        self.change(|s| s.recognised_in = s.recognised_in.saturating_sub(1));
        self.read_as(Cause::Poll, wrong);
    }

    /// The looks that the service makes by itself, without a client.
    fn own_looks(&mut self) {
        for _ in 0..40 {
            let Some(wait) = self.charging().poll_interval(&self.hw.caps) else {
                return;
            };
            self.pass(wait - STEP);
            if wait > STEP {
                self.change(|s| s.recognised_in = 0);
            }
            self.step();
        }
        panic!("looks for ever");
    }

    /// Reads as often as the service asks for, and a few times more, as with a client.
    fn settle(&mut self) {
        let mut idle = 0;
        for _ in 0..40 {
            self.step();
            let waits = self.charging().poll_interval(&self.hw.caps) == Some(LOOK_AGAIN);
            idle = if waits || self.switches().recognised_in > 0 {
                0
            } else {
                idle + 1
            };
            if idle == 3 {
                return;
            }
        }
        panic!("never settles");
    }

    /// Before the system sleeps (`Ctx::before_sleep`).
    fn before_sleep(&mut self) {
        self.before_off();
        self.charging().going_to_sleep();
    }

    /// Before the system stops or sleeps.
    fn before_off(&mut self) {
        let late = self.late_end.take();
        self.change(|s| s.late = late);
        self.charging().before_off(&self.hw);
        self.change(|s| s.late = None);
        // The module may have waited for a moment.
        self.world.now = TEST_CLOCK.get().unwrap();
        assert!(written::take().is_empty(), "never writes");
    }

    /// Somebody else writes the file while the system runs.
    fn outside(&mut self, value: BatteryMode) {
        let before = self.switches();
        // The kernel refuses Fast that it does not list.
        self.change(|s| drop(s.write(value.as_charge_type())));
        self.changed_since(before);
    }

    /// What the battery is in now is the choice, where that is another mode than `before`.
    fn changed_since(&mut self, before: Switches) {
        let after = self.switches();
        let Some(want) = &mut self.world.want else {
            return;
        };
        if before.mode() != after.mode() {
            let told = after.driver_knows_rapid && after.rapid_open();
            *want = match before.conservation && !told {
                true => Want::either(),
                false => Want::only(after.mode()),
            };
        }
    }

    /// The firmware while Linux does not run.
    fn away(&mut self, charger: Charger, reset: Reset) {
        let before = self.switches();
        self.change(|s| {
            s.charger = charger;
            s.recognised_in = 0;
            (s.rapid, s.conservation) = match reset {
                Reset::No => (s.rapid, s.conservation),
                Reset::RapidOn => (true, s.conservation),
                Reset::RapidOnly => (true, false),
                Reset::ConservationOnly => (false, true),
                Reset::Neither => (false, false),
            };
        });
        let after = self.switches();
        self.world.changed_away |=
            (before.rapid, before.conservation) != (after.rapid, after.conservation);
    }

    /// The service starts, in this boot or another.
    fn start_service(&mut self) {
        let (charging, caps) = self.bench.load(self.world.boot_id());
        self.world.caps = caps;
        self.serve(charging);
        self.read();
    }

    /// Somebody else is not to write this now: a known limit, or it says nothing new.
    fn is_left_out(&self, mode: BatteryMode) -> bool {
        // Two changes that nothing read in between look like one.
        if self.world.inner.slept || self.world.is_behind() {
            return true;
        }
        let now = self.switches();
        let mut after = now;
        drop(after.write(mode.as_charge_type()));
        let rapid_alone = after.conservation == now.conservation && after.mode() != now.mode();
        let charging = self.charging().inner();
        let charger = super::Charger::of(&self.state(ChargeTypes::default()));
        let unsure = after.mode() == Normal && !charger.is_full();
        let early = charging.window.is_some() || charging.anew || !charging.looked;
        rapid_alone && (early || unsure)
    }

    /// Rapid charge may get hidden now, or told. If nothing read yet what somebody else set, a change of
    /// rapid charge alone gets lost (a known limit: false), and that conservation was turned off is
    /// noticed, but not for which mode.
    fn may_hide(&mut self) -> bool {
        let (behind, chosen) = (self.world.is_behind(), self.world.chosen());
        match &mut self.world.want {
            Some(want) if behind && want.mode != Conservation => {
                *want = Want::either();
                chosen == Some(Conservation)
            }
            _ => true,
        }
    }

    /// False: not tried in this world.
    fn does(&mut self, event: Event) -> bool {
        match event {
            Event::Pick(mode) => {
                if !self.hw.caps.battery_modes.contains(&mode) {
                    return false;
                }
                let taken = self.charging().pick(&self.hw, mode.code()).is_ok();
                assert!(taken || self.switches().writes != Writes::Taken);
                if taken {
                    self.world.want = Some(Want::only(mode));
                }
                self.note_writes();
                self.read();
                let chosen = self.shown.1.or(self.shown.0);
                assert!(!taken || chosen == Some(mode), "the pick is shown at once");
            }
            Event::Plug(charger, recognised_in) => {
                if !self.may_hide() || charger == self.switches().charger {
                    return false;
                }
                self.change(|s| (s.charger, s.recognised_in) = (charger, recognised_in));
                self.charging().charger_moved();
                self.read();
            }
            Event::Forget => {
                if !self.may_hide() || !self.switches().kept {
                    return false;
                }
                self.change(|s| s.kept = false);
            }
            Event::PlugUnread(charger) => {
                if !self.may_hide() || charger == self.switches().charger {
                    return false;
                }
                self.change(|s| {
                    (s.charger, s.recognised_in) = (charger, 0);
                    s.silent = true;
                });
                self.charging().charger_moved();
                self.read();
                self.change(|s| s.silent = false);
            }
            Event::PlugUntold(charger) => {
                let input = |run: &Self| super::Charger::of(&run.state(ChargeTypes::default()));
                let before = input(self);
                self.change(|s| (s.charger, s.recognised_in) = (charger, 0));
                // Without our module, a weaker charger looks like the laptop's own.
                if !self.may_hide() || input(self) == before {
                    return false;
                }
                self.step();
            }
            Event::EarlyPlug => {
                if !self.may_hide() || self.switches().charger != Charger::None {
                    return false;
                }
                self.change(|s| s.recognised_early = true);
                self.read();
                self.pass(Duration::from_secs(1));
                self.change(|s| {
                    s.recognised_early = false;
                    (s.charger, s.recognised_in) = (Charger::Full, 0);
                });
                self.charging().charger_moved();
                self.read();
            }
            Event::SlowUnplug => {
                if !self.may_hide() || self.switches().charger != Charger::Full {
                    return false;
                }
                self.change(|s| s.recognised_in = u8::MAX);
                self.read();
                self.pass(STEP);
                self.change(|s| (s.charger, s.recognised_in) = (Charger::None, 0));
                self.charging().charger_moved();
                self.read();
            }
            Event::UnplugAndSleep => {
                if !self.may_hide() || self.switches().charger != Charger::Full {
                    return false;
                }
                self.change(|s| s.recognised_in = u8::MAX);
                let gone = |s: &mut Switches| {
                    (s.charger, s.recognised_in) = (Charger::None, 0);
                };
                let battery = self.bench.battery.clone();
                TEST_MEANWHILE.set(Some(Box::new(move || battery.change(gone))));
                self.before_sleep();
                TEST_MEANWHILE.take();
                self.change(gone);
                self.charging().charger_moved();
                self.sleep(Duration::from_secs(3600));
                self.read();
            }
            Event::Tool(mode) => {
                if self.is_left_out(mode) {
                    return false;
                }
                self.outside(mode);
            }
            Event::Gnome(on) => {
                if on == self.world.gnome {
                    return false;
                }
                let mode = match on {
                    true => Conservation,
                    // UPower 1.91.
                    false if self.switches().driver_knows_rapid => Rapid,
                    false => Normal,
                };
                if self.is_left_out(mode) {
                    return false;
                }
                self.world.gnome = on;
                self.bench.set_gnome(on);
                self.outside(mode);
            }
            Event::Sleep(charger, reset, how) => {
                if how == How::Unannounced && self.world.is_behind() {
                    // Nothing could read it.
                    return false;
                }
                if how != How::Unannounced {
                    self.before_sleep();
                }
                if matches!(how, How::ReadBefore | How::ClockSetBack) {
                    self.pass(Duration::from_secs(1));
                    self.read();
                }
                let moved = charger != self.switches().charger;
                self.away(charger, reset);
                if how == How::Late {
                    self.change(|s| s.recognised_in = 3);
                }
                if how != How::ClockSetBack {
                    self.sleep(Duration::from_secs(3600));
                }
                self.pass(Duration::from_secs(5));
                if moved {
                    self.charging().charger_moved();
                }
                self.read();
                if how == How::ClockSetBack {
                    self.pass(Duration::from_secs(3));
                    self.read_as(Cause::Resume, false);
                }
            }
            Event::Reboot(charger, reset) => {
                self.store();
                self.before_off();
                // What a start or a sleep changed may not have been decided on yet, and what could
                // not be set back is tried again.
                let undecided = {
                    let inner = self.charging().inner();
                    inner.slept || !inner.looked
                };
                self.world.changed_away &= undecided || self.world.failed;
                self.world.failed = false;
                self.away(charger, reset);
                self.world.boot += 1;
                self.sleep(Duration::ZERO);
                self.pass(Duration::from_secs(60));
                self.change(Switches::load_driver);
                // UPower starts first, and puts its switch back if it can read the file.
                if self.world.gnome {
                    if !self.switches().both_on() {
                        self.change(|s| drop(s.write("Long_Life")));
                    }
                    if let Some(want) = &mut self.world.want {
                        *want = Want::only(Conservation);
                    }
                }
                self.start_service();
            }
            Event::Restart => {
                if self.charging().inner().slept {
                    return false;
                }
                self.store();
                self.before_off();
                self.start_service();
            }
            Event::Step => self.step(),
            Event::Unread => {
                self.change(|s| s.silent = true);
                self.step();
                self.change(|s| s.silent = false);
            }
            Event::Misread => {
                if !self.switches().driver_knows_rapid {
                    return false;
                }
                self.step_as(true);
            }
            Event::Late(all) => {
                self.change(|s| s.late = Some(all));
                self.step();
                self.change(|s| s.late = None);
            }
            Event::LateEnd { all, off } => {
                if self.world.is_behind() {
                    // Nothing could read it.
                    return false;
                }
                self.late_end = Some(all);
                let charger = self.switches().charger;
                return self.does(match off {
                    true => Event::Reboot(charger, Reset::No),
                    false => Event::Sleep(charger, Reset::No, How::Plain),
                });
            }
            Event::Settle => self.settle(),
            Event::Hour => {
                // The service looks by itself while it waits for something.
                if self.charging().poll_interval(&self.hw.caps).is_some() {
                    return false;
                }
                self.pass(Duration::from_secs(3600));
                self.change(|s| s.recognised_in = 0);
                self.read();
            }
            Event::Writes(writes) => {
                if writes == self.switches().writes {
                    return false;
                }
                self.change(|s| s.writes = writes);
            }
        }
        true
    }

    /// Puts the record on disk, as the service had it there.
    fn store(&self) {
        let mut inner = self.charging().inner();
        match inner.record.clone() {
            Some(record) => {
                inner.unsaved = true;
                self.charging().keep(&mut inner, record);
            }
            None => drop(std::fs::remove_file(self.bench.state.join(CHARGING_FILE))),
        }
    }

    fn end(mut self) -> World {
        self.world.switches = self.switches();
        let inner = self.charging().inner().clone();
        self.world.inner = inner;
        self.world
    }

    /// The promises once everything has settled: first without a client, then with one.
    fn check(&mut self) {
        // Of what somebody else wrote, the service does not hear before it looks.
        if self.world.want.is_some() && !self.world.is_behind() {
            self.own_looks();
            self.promises();
        }
        self.settle();
        // A window has its tries, and a pick or an end of both modes one more, or its own tries where
        // writes fail.
        let failing = match self.world.failed {
            true => BOTH_ON_TRIES as usize,
            false => 0,
        };
        let most = TRIES.len() + 1 + failing;
        assert!(self.writes <= most, "{} writes", self.writes);
        self.writes = 0;
        self.step();
        assert_eq!(self.writes, 0, "still writes");
        let told = Reading::of(&self.state(self.switches().types()));
        assert_eq!(told, Reading::now(&self.hw), "the files say the same");
        // Shown as chosen, and as waiting only while it does.
        if let Some((chosen, waits)) = self.promises() {
            assert_eq!(self.shown.1.or(self.shown.0), Some(chosen));
            assert_eq!(self.shown.1.is_some(), waits);
        }
    }

    /// What is chosen, and what the battery is in. Returns the choice and whether it waits, where
    /// writes work.
    fn promises(&self) -> Option<(BatteryMode, bool)> {
        let switches = self.switches();
        let works = !self.world.failed && switches.writes == Writes::Taken;
        assert!(!works || !switches.both_on(), "both modes are on");
        let want = self.world.want?;
        let chosen = self.charging().inner().record.as_ref().unwrap().chosen;
        assert!(want.fits(chosen), "the choice is {chosen:?}");
        if !works {
            return None;
        }
        assert_eq!(switches.conservation, chosen == Conservation);
        // Where the firmware tells about rapid charge without the charger too, the service does not
        // know that: once a sleep or another system turned it off, it counts as hidden, and is
        // written with the next charger.
        let mistaken = switches.charger != Charger::Full && chosen == Rapid && !switches.rapid;
        let open = switches.driver_knows_rapid && switches.rapid_open() && !mistaken;
        if open {
            assert_eq!(switches.rapid, chosen == Rapid);
        }
        Some((chosen, chosen == Rapid && !open))
    }
}

/// A world, and the events that led to it.
type Reached = (World, Vec<Event>);

/// What each of `events` leads to from each of `worlds`, but for what was `seen`. The promises are
/// checked there. On a laptop of its own: the simulated driver and the clocks are the thread's.
fn explore(
    (model, firmware): (&str, Firmware),
    events: &[Event],
    worlds: &[Reached],
    seen: &HashSet<Key>,
) -> Vec<Reached> {
    let bench = Bench::new(model, firmware);
    let mut found = HashSet::new();
    let mut reached = Vec::new();
    for (world, path) in worlds {
        for &event in events {
            let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut run = Run::new(&bench, world);
                if !run.does(event) {
                    return None;
                }
                let writes = run.writes;
                let next = run.end();
                let key = next.key();
                if seen.contains(&key) || found.contains(&key) {
                    return None;
                }
                let mut run = Run::new(&bench, &next);
                run.writes = writes;
                run.check();
                Some((next, key))
            }));
            let next = went.unwrap_or_else(|_| {
                panic!(
                    "{model}, {firmware:?}: {path:?}, then {event:?}\n{:?}",
                    world.switches
                )
            });
            if let Some((next, key)) = next {
                found.insert(key);
                let path = path.iter().copied().chain([event]).collect();
                reached.push((next, path));
            }
        }
    }
    reached
}

/// Searches from a fresh start, all that one more event leads to at a time, with so many `workers`;
/// at most `most` states.
fn search(laptop: (&str, Firmware), events: &[Event], most: usize, workers: usize) {
    let start = Bench::new(laptop.0, laptop.1).start();
    let mut seen = HashSet::from([start.key()]);
    let mut worlds: Vec<Reached> = vec![(start, Vec::new())];
    let mut depth = 0;
    while !worlds.is_empty() {
        println!("{laptop:?}: {} states after {depth} events", seen.len());
        let reached: Vec<Vec<Reached>> = std::thread::scope(|scope| {
            let parts = worlds.chunks(worlds.len().div_ceil(workers));
            let work: Vec<_> = parts
                .map(|part| scope.spawn(|| explore(laptop, events, part, &seen)))
                .collect();
            work.into_iter()
                .map(|worker| worker.join().expect("a promise is broken"))
                .collect()
        });
        worlds.clear();
        for (world, path) in reached.into_iter().flatten() {
            if seen.len() < most && seen.insert(world.key()) {
                worlds.push((world, path));
            }
        }
        depth += 1;
    }
    println!(
        "{laptop:?}, {} events: {} states in all",
        events.len(),
        seen.len()
    );
}

/// The reference laptop, with our kernel module, which tells its own charger from a weaker one.
const THE_82RG: (&str, Firmware) = ("82rg", Firmware::Keeps);
/// The same, should its firmware hide rapid charge at once.
const HIDES_AT_ONCE: (&str, Firmware) = ("82rg", Firmware::Hides);
/// Laptops without our kernel module.
const OTHER_HIDES: (&str, Firmware) = ("83f5", Firmware::Hides);
const OTHER_KEEPS: (&str, Firmware) = ("83f5", Firmware::Keeps);
const OTHER_TELLS: (&str, Firmware) = ("83f5", Firmware::Tells);

/// So many states in the everyday tests: all that a few events lead to.
const SOME: usize = 300;
/// The long searches use this many threads each.
const WORKERS: usize = 4;

#[test]
fn the_promises_hold_on_the_82rg() {
    search(THE_82RG, &events(), SOME, 1);
}

#[test]
fn the_promises_hold_where_rapid_charge_is_hidden_at_once() {
    search(HIDES_AT_ONCE, &events(), SOME, 1);
}

#[test]
fn the_promises_hold_without_our_module() {
    for laptop in [OTHER_HIDES, OTHER_KEEPS, OTHER_TELLS] {
        search(laptop, &events(), SOME, 1);
    }
}

#[test]
fn the_promises_hold_while_writes_fail() {
    search(THE_82RG, &troubled_events(), SOME, 1);
}

/// Every state there is, many minutes long: `cargo test -p legion-controld charging::search --
/// --ignored --nocapture`.
#[test]
#[ignore = "takes many minutes"]
fn the_promises_hold_in_every_state_of_the_82rg() {
    search(THE_82RG, &events(), usize::MAX, WORKERS);
}

#[test]
#[ignore = "takes many minutes"]
fn the_promises_hold_in_every_state_with_rapid_charge_hidden_at_once() {
    search(HIDES_AT_ONCE, &events(), usize::MAX, WORKERS);
}

#[test]
#[ignore = "takes many minutes"]
fn the_promises_hold_in_every_state_of_others_that_hide() {
    search(OTHER_HIDES, &events(), usize::MAX, WORKERS);
}

#[test]
#[ignore = "takes many minutes"]
fn the_promises_hold_in_every_state_of_others_that_keep() {
    search(OTHER_KEEPS, &events(), usize::MAX, WORKERS);
}

#[test]
#[ignore = "takes many minutes"]
fn the_promises_hold_in_every_state_of_others_that_tell() {
    search(OTHER_TELLS, &events(), usize::MAX, WORKERS);
}

#[test]
#[ignore = "takes many minutes"]
fn the_promises_hold_in_every_state_while_writes_fail() {
    search(THE_82RG, &troubled_events(), usize::MAX, WORKERS);
}
