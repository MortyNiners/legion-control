//! The charging mode: the user's choice of it, and keeping the battery in it.
//!
//! The choice is the mode picked through the service, or another one that somebody else set while the
//! system ran (GNOME's battery setting through UPower, another tool, the firmware): that one becomes
//! the choice and is not undone (but for a few seconds in which nobody can tell, see
//! `charging/search.rs`). It is kept on disk with the last mode read and the boot it was read in
//! ([`CHARGING_FILE`]). The firmware has a switch for conservation and one for rapid charge, and three
//! things about them need the service.
//!
//! **Changed while Linux was not running**, by the firmware, BIOS setup or another system. On the
//! 82RG it was Conservation before a restart and Rapid charge right after it, with a stop in BIOS
//! setup in between; rapid charge is what its firmware starts with, and it was reported after a
//! hibernation too. After a start in another boot and after a sleep ([`slept_so_far`]) the choice
//! is written back, through the path of SetBatteryMode, logged and, where boots can be told apart,
//! reported in `State::battery_mode_restore` for the rest of that boot. A write that fails is
//! repeated ([`TRIES`]), then reported as a failure and left for the next start (where only rapid
//! charge is wrong, for the next charger too). A mode that a restart of the service finds in the
//! same boot, or GNOME's "Preserve battery health" put back by UPower at its start, is somebody's
//! change while the system ran, unless rapid charge was only hidden before. When the service stops
//! (at shutdown) and before the system sleeps, the mode is read once more
//! ([`Charging::before_off`]), so that a late change is not taken for one made while the laptop was
//! off.
//!
//! **Rapid charge can be hidden without the laptop's own charger.** The firmware of the 82RG, like that
//! of most Legions, has a flag of its own for whether rapid charge is possible now. While it is off,
//! the firmware does not tell that rapid charge is on (it reads as Normal) and ignores both turning it
//! on and turning it off. On the 82RG it was off after a start on battery, but stayed on when the
//! charger was unplugged later. So Normal instead of Rapid charge is a change only with that charger,
//! which only our kernel module can tell from a weaker one: elsewhere the choice stays, and is shown
//! as waiting (`State::battery_mode_waiting`). It can also be picked for later. After the charger was
//! connected, a difference of rapid charge alone is nobody's doing: the choice is written again,
//! silently, until it is taken ([`TRIES`]). If it is not, that is reported like a choice that could
//! not be set back. Conservation is told and taken always.
//!
//! **Both on at once.** Conservation was turned on while rapid charge was hidden, or the kernel did
//! not know of rapid charge in that boot (ideapad-laptop looks for it once, when it is loaded, and
//! finds none without the charger), or the firmware turned rapid charge on by itself. The kernel then
//! names no mode, which reads as Conservation here ([`ChargeTypes::both_on`]). Rapid charge is turned
//! off underneath it, also when no mode was ever chosen: Conservation is on already, and Linux 7.5
//! does the same at its own start.
//!
//! Nothing else is written, but to take back a pick that failed halfway: not while no mode was
//! chosen, without charging modes on this machine
//! (`Capabilities::battery_modes`: the kernel, the battery's name, the write permission, the support
//! list), when the mode is unknown or cannot be read, or for a mode that is not offered (Normal
//! stands in for a Rapid charge that is not there in this boot). Where one boot cannot be told from
//! another ([`Sysfs::boot_id`]), nothing is set back after a start.
//!
//! An answer that took too long may be wrong ([`ChargeTypes::late`]). It is asked for again, and counts
//! as a read that failed where the firmware is busy for longer.
//!
//! [`ChargeTypes::both_on`]: legion_control_core::read::ChargeTypes::both_on
//! [`ChargeTypes::late`]: legion_control_core::read::ChargeTypes::late
//! [`Sysfs::boot_id`]: legion_control_core::read::Sysfs::boot_id

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use legion_control_core::read::{BOTH_ON_EVERY, CODE_RAPID_AFTER_RESTART, ChargeTypes, Sysfs};
use legion_control_core::{
    BatteryMode, BatteryModeRestore, Capabilities, ControlError, Feature, State, Unavailable,
};
use rustix::time::{ClockId, clock_gettime};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};
use zruntime::Event;

use crate::hooks::{Cause, Change};
use crate::setter::{self, Hw, Outcome, Request};
use crate::store::{CHARGING_FILE, Store};

const VERSION: u32 = 1;

/// When the choice is written until it is taken, counted from the beginning of the [`Window`]: the
/// firmware needs a moment to recognise the charger, and may be too busy for a write.
const TRIES: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(3),
    Duration::from_secs(8),
    Duration::from_secs(16),
];
/// How long a [`Window`] lasts.
const SETTLE: Duration = Duration::from_secs(20);
/// How long another mode than the chosen one has to be read before it is believed, where it may be
/// about to change by itself: right after a sleep, and rapid charge alone while the charger may just
/// be coming or going.
const LASTING: Duration = Duration::from_secs(3);
/// Between two looks while something is waited for ([`Charging::poll_interval`]).
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// The same once the battery could not be read for a while.
const LOOK_LATER: Duration = Duration::from_secs(60);
/// Before both modes on is read once more: it is acted on without a choice too, and some IdeaPads say
/// it by mistake (late, as far as known; https://bugzilla.kernel.org/show_bug.cgi?id=221065).
const BOTH_ON_AGAIN: Duration = Duration::from_millis(250);
/// How often ending it is tried.
const BOTH_ON_TRIES: u32 = 3;
/// More than this between the clocks of [`slept_so_far`] is a sleep.
const A_SLEEP: Duration = Duration::from_millis(500);
/// An announced sleep that has not begun after so much time awake does not come any more, or its end
/// was not told.
const SLEEP_BEGINS: Duration = Duration::from_secs(120);

/// [`CHARGING_FILE`], from the first choice on: `{"version":1,"chosen":"conservation",
/// "seen":"conservation","exact":null|true|false,"rapid":true|false,"boot":null|"<32 hex digits>",
/// "restore":null|{"boot":"…","found":"rapid","chosen":"conservation","restored":true,
/// "at_unix_s":…}}`. Its existence is also a condition of `legion-control-power-modes.service`, which
/// starts the service at boot. A version of the service that does not know a field ignores it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Record {
    version: u32,
    /// The user's mode: chosen through the service, or found changed while the system ran.
    chosen: BatteryMode,
    /// The mode the service read last.
    seen: BatteryMode,
    /// That read told about rapid charge ([`Now::exact`]); `None` in the file of a version that did
    /// not ask.
    #[serde(default)]
    exact: Option<bool>,
    /// The laptop has rapid charge: it was offered in this boot or an earlier one.
    #[serde(default)]
    rapid: bool,
    /// The boot it read `seen` in; `None` when that could not be told.
    boot: Option<String>,
    /// The last time the choice was set back, or could not be.
    #[serde(default)]
    restore: Option<Restore>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Restore {
    /// The boot it happened in: reported during that boot only.
    boot: String,
    #[serde(flatten)]
    report: BatteryModeRestore,
}

/// The laptop's own charger input, by which the firmware tells about rapid charge or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Charger {
    /// `State::ac_online`.
    online: Option<bool>,
    /// `State::ac_full_power`: only our kernel module tells the laptop's own charger from a weaker
    /// one, which most firmware reports on the same input.
    full: Option<bool>,
}

impl Charger {
    fn of(state: &State) -> Self {
        Self {
            online: state.ac_online,
            full: state.ac_full_power,
        }
    }

    /// The laptop's own.
    fn is_full(self) -> bool {
        self.full == Some(true) && self.online != Some(false)
    }

    /// What Normal says about rapid charge with it.
    fn rapid(self) -> Rapid {
        // Known not to be the laptop's own: none, or a weaker one.
        let too_weak = self.online == Some(false) || self.full == Some(false);
        match self.is_full() {
            true => Rapid::Off,
            false if too_weak => Rapid::Hidden,
            false => Rapid::Unclear,
        }
    }
}

/// One read of the charging mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reading {
    mode: BatteryMode,
    /// The mode is Conservation, and rapid charge is on underneath it.
    both_on: bool,
    charger: Charger,
}

impl Reading {
    /// `None`: no mode, one this version does not know, or one that may be wrong.
    fn of(state: &State) -> Option<Self> {
        if state.battery_mode_late {
            return None;
        }
        Some(Self {
            mode: state.battery_mode?,
            both_on: state.battery_both_on,
            charger: Charger::of(state),
        })
    }

    fn now(hw: &Hw) -> Option<Self> {
        let types = hw.sysfs.charge_types_in_time()?;
        Self::of(&State {
            battery_mode: (types.active.as_deref()).and_then(BatteryMode::from_charge_type),
            battery_both_on: types.both_on,
            battery_mode_late: types.late,
            ac_online: hw.sysfs.ac_online(),
            ac_full_power: hw.sysfs.ac_full_power(),
            ..State::default()
        })
    }
}

/// What the firmware tells about rapid charge in a read that is not Rapid charge itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rapid {
    /// That it is off.
    Off,
    /// Maybe nothing, and then it takes no change of it: the laptop's own charger is not connected.
    Hidden,
    /// Off or nothing: nobody can tell whether this is the laptop's own charger.
    Unclear,
}

/// What one look does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Everything is as it was read last.
    Nothing,
    /// Remember what was read now, and this boot; the choice stays.
    Note,
    /// Too early to tell ([`LASTING`]): look again.
    Wait,
    /// Changed while the system ran: the mode read now is the user's choice.
    Adopt,
    /// Conservation at the start of a new boot while GNOME's "Preserve battery health" is on:
    /// UPower set it at its own start, in this boot, so it was changed while the system ran. As
    /// [`Step::Adopt`], with its own log line.
    Upower,
    /// Changed while Linux was not running: write the choice back, and tell.
    Restore,
    /// Rapid charge was hidden until now, so the difference is nobody's change: write the choice
    /// again.
    Again,
    /// Never decided, only done: a write is left to a later look. It is not due yet, or the laptop may
    /// be off next.
    Later,
}

/// What a look goes by, next to what was stored.
#[derive(Clone, Copy, Debug)]
struct Now<'a> {
    mode: BatteryMode,
    /// What Normal says about rapid charge.
    rapid: Rapid,
    /// A [`Window`] is open.
    open: bool,
    /// The same mode was read [`LASTING`] ago.
    lasting: bool,
    /// This boot.
    boot: Option<&'a str>,
    /// Nothing was decided yet in this run of the service.
    start: bool,
    /// The system slept since the last decision.
    slept: bool,
    /// The charging modes the service may write.
    offered: &'a [BatteryMode],
    /// GNOME's "Preserve battery health" is on ([`Sysfs::upower_charge_limit_on`]), read at the
    /// start: only then UPower sets the mode by itself.
    upower: bool,
}

impl Now<'_> {
    /// The read told about rapid charge too: it is Rapid charge, or Normal is not a hidden one, now
    /// that the charger was recognised.
    fn exact(&self) -> bool {
        self.mode == BatteryMode::Rapid || (self.rapid == Rapid::Off && !self.open)
    }
}

/// The mode to be in for the choice: without rapid charge in this boot, Normal stands in for it.
fn wanted(chosen: BatteryMode, offered: &[BatteryMode]) -> BatteryMode {
    match chosen {
        BatteryMode::Rapid if !offered.contains(&chosen) => BatteryMode::Normal,
        _ => chosen,
    }
}

/// Something changed the mode since the last read, as far as can be told: rapid charge that may be
/// hidden now, or was then, is no change.
fn is_changed(record: &Record, now: Now<'_>) -> bool {
    use BatteryMode::{Normal, Rapid};
    let hidden =
        (record.seen, now.mode) == (Rapid, Normal) && (now.open || now.rapid != self::Rapid::Off);
    let told_again =
        (record.seen, now.mode) == (Normal, Rapid) && now.open && record.exact == Some(false);
    now.mode != record.seen && !hidden && !told_again
}

fn decide(record: &Record, now: Now<'_>) -> Step {
    use BatteryMode::{Conservation, Normal};
    let (mode, wanted) = (now.mode, wanted(record.chosen, now.offered));
    let same_boot = record.boot.as_deref() == now.boot;
    let known = record.seen == mode && record.exact == Some(now.exact()) && same_boot;
    let note = if known { Step::Nothing } else { Step::Note };
    if mode == wanted {
        return note;
    }
    // Where that cannot be told, the change may have been somebody's while the system ran.
    let boots = (now.boot, record.boot.as_deref());
    let new_boot = now.start && matches!(boots, (Some(now), Some(then)) if now != then);
    let away = now.slept || new_boot;
    let rapid_alone = mode != Conservation && wanted != Conservation;
    if rapid_alone {
        if mode == Normal && now.rapid == Rapid::Hidden {
            return note;
        }
        // Told before and after: changed in between, and that is told.
        let told =
            (mode == BatteryMode::Rapid || now.rapid == Rapid::Off) && record.exact != Some(false);
        if now.open && !(away && told) {
            return match now.offered.contains(&wanted) {
                true => Step::Again,
                false => note,
            };
        }
        if mode == Normal && now.rapid == Rapid::Unclear {
            return note;
        }
    }
    // As it was read last in this boot. It is still not the choice, which could not be set or was not
    // offered then: each boot is another try. And where Conservation could not be set, rapid charge
    // that gets hidden or told changes nothing.
    if (mode == record.seen && same_boot) || !(away || is_changed(record, now)) {
        return note;
    }
    // Rapid charge alone, just where the charger may be coming or going: it is told before the
    // charger is, or hidden while the charger still seems to be there.
    let rapid_alone = rapid_alone || (mode != Conservation && record.seen != Conservation);
    let unsure = rapid_alone && (mode == Normal || now.rapid != Rapid::Off);
    if !now.lasting && (now.slept || unsure) {
        return Step::Wait;
    }
    if !away {
        return Step::Adopt;
    }
    if !now.offered.contains(&wanted) {
        return Step::Note;
    }
    // UPower puts GNOME's switch back at each of its starts, before the service's first look
    // (`After=upower.service`): never fought. Another mode was not UPower's doing.
    if now.upower && mode == Conservation {
        return Step::Upower;
    }
    Step::Restore
}

/// Owns the choice. Every method that writes is called with the daemon's hardware lock held.
pub struct Charging {
    store: Store,
    /// This boot ([`Sysfs::boot_id`]); `None`: a start sets nothing back.
    boot: Option<String>,
    inner: Mutex<Inner>,
    /// Notified when the first choice is stored: from then on the mode is read before a sleep.
    chosen: Event,
}

#[derive(Clone)]
struct Inner {
    /// `None` until a mode is chosen through the service.
    record: Option<Record>,
    /// The record is not on disk: storing it failed.
    unsaved: bool,
    /// The laptop has rapid charge ([`Record::rapid`]).
    rapid: bool,
    /// This run of the service has decided once: what changes now changes while it runs.
    looked: bool,
    /// The system slept since the last decision.
    slept: bool,
    /// How long it had slept at the last read ([`slept_so_far`]).
    asleep: Option<Duration>,
    /// logind told of a sleep then, and nothing of its end yet, nor do the clocks.
    announced: Option<Instant>,
    found: Option<Found>,
    /// The charger at the last look.
    charger: Option<Charger>,
    /// The system started or slept, or the kernel told of a change of the charger, since the last
    /// look: it opens a [`Window`].
    anew: bool,
    /// The last look could not read the mode, in a window: the first one that can is still in it.
    unread: bool,
    window: Option<Window>,
    /// Another mode than the chosen one that nothing was decided about yet, and since when it is
    /// read.
    other: Option<(BatteryMode, Instant)>,
    /// Writes to end both modes on, since something changed.
    both_on_tries: u32,
    /// When both modes on was last read from the kernel.
    both_on_read: Option<Instant>,
}

impl Inner {
    /// The firmware may tell, and take, something else from now on.
    fn start_anew(&mut self) {
        self.anew = true;
        self.both_on_tries = 0;
    }

    /// Before every read, and after it: whether the system slept since the last time.
    fn notice_sleep(&mut self) -> bool {
        let now = slept_so_far();
        let before = self.asleep.unwrap_or(now);
        self.asleep = Some(now.max(before));
        let slept = now > before + A_SLEEP;
        if slept {
            debug!(seconds = (now - before).as_secs(), "the system slept");
            self.wake_up();
        }
        slept
    }

    /// What is read from now on is from after a sleep.
    fn wake_up(&mut self) {
        self.slept = true;
        self.announced = None;
        self.start_anew();
    }

    /// What could not be read of the charger is as it was.
    fn known(&self, charger: Charger) -> Charger {
        self.charger.map_or(charger, |before| Charger {
            online: charger.online.or(before.online),
            full: charger.full.or(before.full),
        })
    }

    /// Before every look: what happened since the last one opens a window.
    fn catch_up(&mut self, charger: Charger, at: Instant) {
        let now = self.known(charger);
        let before = self.charger.replace(now);
        if before.is_some_and(|before| before != now) {
            self.start_anew();
        }
        if std::mem::take(&mut self.anew) {
            self.window = Some(Window::new(at));
        }
    }

    /// Before something is decided by a mode that was read.
    fn mode_read(&mut self, at: Instant) {
        let unread = std::mem::take(&mut self.unread);
        let over = (self.window).is_some_and(|window| window.is_over(at) && window.tries == 0);
        if over && !unread {
            // Nothing had to be written all the time: from now on a difference is somebody's change.
            self.window = None;
        }
    }

    /// A look that could read no mode: what it was for is looked at again.
    fn missed(&mut self, at: Instant) {
        self.unread |= self.window.is_some();
        if self.window.is_none_or(|window| window.is_over(at)) {
            self.other = None;
            self.both_on_tries = 0;
        }
    }

    /// Both modes on could not be ended.
    fn gave_up(&self) -> bool {
        self.both_on_tries >= BOTH_ON_TRIES
    }
}

/// What a look found that nothing could be decided about yet, as after a start or a sleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Found {
    /// Before the service wrote anything.
    mode: BatteryMode,
    /// Something changed it, and that is told: the battery was in the chosen mode at the last read, or
    /// conservation was turned on or off since.
    changed: bool,
    /// The same mode, or the one that a write that failed left behind.
    now: BatteryMode,
}

/// The time after a start, a sleep, a change of the charger or a pick. The firmware may tell about
/// rapid charge, or hide it, only now: a difference of rapid charge alone is nobody's change, and the
/// choice is written again.
#[derive(Clone, Copy, Debug)]
struct Window {
    since: Instant,
    /// Writes of the choice in it.
    tries: usize,
}

impl Window {
    fn new(since: Instant) -> Self {
        Self { since, tries: 0 }
    }

    /// It is time for the next of [`TRIES`].
    fn is_due(&self, now: Instant) -> bool {
        let since = now.duration_since(self.since);
        TRIES.get(self.tries).is_some_and(|&due| since >= due)
    }

    /// There is no next one.
    fn is_spent(&self) -> bool {
        self.tries >= TRIES.len()
    }

    fn is_over(&self, now: Instant) -> bool {
        now.duration_since(self.since) >= SETTLE
    }
}

impl Charging {
    /// `store`: the state store; `boot`: this boot's ID.
    pub fn load(store: Store, boot: Option<String>) -> Self {
        let record = store
            .load::<Option<Record>>(CHARGING_FILE)
            .filter(|record| {
                let known = record.version == VERSION;
                if !known {
                    warn!(
                        version = record.version,
                        "ignoring the stored charging mode of an unknown version"
                    );
                }
                known
            });
        // Not after a mere restart of the service, unless the last read did not tell about rapid
        // charge.
        let anew = (record.as_ref())
            .is_none_or(|record| record.boot != boot || record.exact == Some(false));
        Self {
            store,
            boot,
            inner: Mutex::new(Inner {
                rapid: record.as_ref().is_some_and(|record| record.rapid),
                record,
                unsaved: false,
                looked: false,
                slept: false,
                asleep: None,
                announced: None,
                found: None,
                charger: None,
                anew,
                unread: false,
                window: None,
                other: None,
                both_on_tries: 0,
                both_on_read: None,
            }),
            chosen: Event::new(),
        }
    }

    /// The mode is to be read before the system sleeps ([`Charging::before_off`]): a choice is
    /// stored and could be set back (`caps`: the service's).
    pub fn looks_before_sleep(&self, caps: &Capabilities) -> bool {
        caps.battery_mode_restore && self.inner().record.is_some()
    }

    /// Notified when the first choice is stored ([`Charging::looks_before_sleep`] may change).
    pub fn chosen(&self) -> &Event {
        &self.chosen
    }

    /// The kernel is to tell when the charger changes ([`Charging::charger_moved`]): a choice is
    /// stored, and rapid charge may be hidden without the charger.
    pub fn watches_charger(&self, caps: &Capabilities) -> bool {
        caps.battery_modes.contains(&BatteryMode::Rapid) && self.inner().record.is_some()
    }

    /// The kernel told of a change of the laptop's charger input. A look is to follow.
    pub fn charger_moved(&self) {
        self.inner().start_anew();
    }

    /// How soon to look again, without a client too. `None`: nothing is waited for.
    pub fn poll_interval(&self, caps: &Capabilities) -> Option<Duration> {
        let watches = self.watches_charger(caps);
        let inner = self.inner();
        // A start or a sleep is looked at until something is decided, also where no charger matters.
        let undecided = inner.slept || !inner.looked;
        let now = clock();
        let open = (inner.window)
            .is_some_and(|window| !window.is_over(now) || (window.tries > 0 && !inner.unread));
        let soon = ((watches || undecided) && (inner.anew || open))
            || inner.other.is_some()
            || (1..BOTH_ON_TRIES).contains(&inner.both_on_tries);
        // Where nothing could be read all that time, now and then.
        let later =
            (undecided || inner.unread) && inner.record.is_some() && !caps.battery_modes.is_empty();
        match soon {
            true => Some(LOOK_AGAIN),
            false => later.then_some(LOOK_LATER),
        }
    }

    /// Setting back is offered with the charging modes, where boots can be told apart. Rapid charge
    /// that the laptop has, but not in this boot, is said to come with another start.
    pub fn extend_capabilities(&self, sysfs: &Sysfs, caps: &mut Capabilities) {
        caps.battery_mode_restore = !caps.battery_modes.is_empty() && self.boot.is_some();
        let mut inner = self.inner();
        if caps.battery_modes.contains(&BatteryMode::Rapid) {
            inner.rapid = true;
        } else if !caps.battery_modes.is_empty() && sysfs.may_miss_rapid_charge(inner.rapid) {
            caps.unavailable.push(Unavailable {
                feature: Feature::BatteryMode,
                value: Some(BatteryMode::Rapid.code().to_owned()),
                reason: "the kernel found no rapid charge at this start, as without the laptop's \
                         own charger"
                    .to_owned(),
                code: CODE_RAPID_AFTER_RESTART.to_owned(),
            });
        }
    }

    /// Before every read of the state: that a sleep came before the read is noted here, where what is
    /// read afterwards is from after it. Returns the charging types to take instead of reading them:
    /// after both modes on could not be ended, they are read only every [`BOTH_ON_EVERY`].
    pub fn before_read(&self) -> Option<ChargeTypes> {
        let mut inner = self.inner();
        inner.notice_sleep();
        let now = clock();
        let kept = inner.gave_up()
            && (inner.both_on_read).is_some_and(|at| now.duration_since(at) < BOTH_ON_EVERY);
        if !kept {
            inner.both_on_read = None;
        }
        kept.then(ChargeTypes::both_on)
    }

    /// Adds what only the service knows: what was done in this boot, for the rest of it, and a choice
    /// that waits for the charger. For a state just read, and once more after the look at it.
    pub fn fill_state(&self, caps: &Capabilities, state: &mut State) {
        let inner = self.inner();
        let Some(record) = &inner.record else { return };
        state.battery_mode_restore = record
            .restore
            .as_ref()
            .filter(|restore| Some(restore.boot.as_str()) == self.boot.as_deref())
            .map(|restore| restore.report);
        let charger = inner.known(Charger::of(state));
        let waits = match caps.battery_modes.contains(&BatteryMode::Rapid) {
            true => {
                charger.rapid() != Rapid::Off
                    || inner.window.is_some()
                    || inner.other.is_some()
                    || inner.charger != Some(charger)
            }
            false => comes_after_a_restart(caps),
        };
        let (rapid, normal) = (BatteryMode::Rapid, BatteryMode::Normal);
        let waits = waits && record.chosen == rapid && state.battery_mode == Some(normal);
        state.battery_mode_waiting = waits.then_some(rapid);
    }

    /// SetBatteryMode: writes the mode `name`, which is the user's choice from then on.
    pub fn pick(&self, hw: &Hw, name: &str) -> Result<Outcome, ControlError> {
        let mode = || Reading::now(hw).map(|reading| reading.mode);
        let before = mode();
        let window = self.inner().window.take();
        let mut result = setter::execute(hw, &Request::BatteryMode(name.to_owned()));
        // A write that failed may have left another mode behind. Where the one before it could not be
        // read, nobody can tell.
        let halfway = match (&result, before) {
            (Err(ControlError::Io(_)), Some(before)) => {
                mode().filter(|&now| now != before).map(|now| (before, now))
            }
            _ => None,
        };
        if halfway.is_some_and(|(_, now)| now.code() == name) {
            // The firmware was only too busy to tell that it took the mode.
            result = Ok(Outcome::Written);
        }
        if result.is_ok() {
            self.picked(name);
        } else {
            self.inner().window = window;
            if let Some((before, _)) = halfway {
                self.take_back(hw, before);
            }
        }
        // Whatever became of it, what was read before it is old.
        self.inner().both_on_tries = 0;
        result
    }

    /// `name` was written: it is the user's choice, as the mode now.
    pub fn picked(&self, name: &str) {
        let Some(mode) = BatteryMode::from_code(name) else {
            return;
        };
        let mut inner = self.inner();
        // Newer than whatever a start or a sleep left to decide.
        inner.notice_sleep();
        inner.slept = false;
        inner.looked = true;
        inner.found = None;
        inner.other = None;
        inner.both_on_tries = 0;
        // The charger may not be recognised yet: what is told once it is, is not newer than this.
        inner.window.get_or_insert(Window::new(clock()));
        let first = inner.record.is_none();
        let record = Record {
            version: VERSION,
            chosen: mode,
            seen: mode,
            // Until the next look says so.
            exact: Some(false),
            rapid: inner.rapid,
            boot: self.boot.clone(),
            // A failure to set the mode back no longer holds.
            restore: (inner.record.as_ref())
                .and_then(|record| record.restore.clone())
                .filter(|restore| restore.report.restored),
        };
        self.keep(&mut inner, record);
        drop(inner);
        if first {
            self.chosen.notify(usize::MAX);
        }
    }

    /// A pick failed halfway: the battery goes back to the mode it was in `before`. Where that fails too,
    /// what is on now is no change made by somebody else: the choice stays, and the next start is another
    /// try.
    fn take_back(&self, hw: &Hw, before: BatteryMode) {
        let result = write(hw, before);
        let after = Reading::now(hw).map(|reading| reading.mode);
        info!(
            ?before,
            ?after,
            ?result,
            "the charging mode was set only halfway; it is taken back"
        );
        if after == Some(before) {
            return;
        }
        let mut inner = self.inner();
        let (Some(record), Some(now)) = (inner.record.clone(), after) else {
            return;
        };
        let record = match &mut inner.found {
            // Something is still to be decided. Of rapid charge, the last read tells nothing any more.
            Some(found) => {
                (found.now, found.changed) = (now, false);
                Record {
                    exact: Some(false),
                    ..record
                }
            }
            None => Record {
                seen: now,
                ..record
            },
        };
        self.keep(&mut inner, record);
    }

    /// The kernel took rapid charge, and it reads as Normal: the firmware takes it once the laptop's
    /// own charger is connected, or was recognised. No failure: it is written again.
    pub fn rapid_ignored(&self) {
        self.inner().window = Some(Window {
            since: clock(),
            tries: 1,
        });
    }

    /// After every read of the state (`crate::hooks`). True when it is to be read again.
    pub fn on_refresh(&self, hw: &Hw, change: &Change<'_>) -> bool {
        !self.is_about_to_sleep(change.cause) && self.look(hw, change.after)
    }

    /// logind told that the system goes to sleep, seconds before it does: from now on something may
    /// change the mode before anybody can tell that it slept.
    pub fn going_to_sleep(&self) {
        self.inner().announced = Some(clock());
    }

    /// Nothing is decided between logind's word and the sleep. That it ended is told by the clocks
    /// or, where they miss it, by logind: another system may have set the clock chip back meanwhile,
    /// and then the kernel counts no sleep.
    fn is_about_to_sleep(&self, cause: Cause) -> bool {
        let mut inner = self.inner();
        let Some(since) = inner.announced else {
            return false;
        };
        let waits = cause != Cause::Resume && clock().duration_since(since) < SLEEP_BEGINS;
        if !waits {
            inner.wake_up();
        }
        waits
    }

    /// One look at the state just read. True when it is to be read again: the hardware was written, or
    /// what was read was wrong.
    fn look(&self, hw: &Hw, state: &State) -> bool {
        let read = Reading::of(state);
        {
            let (mut inner, at) = (self.inner(), clock());
            if inner.notice_sleep() {
                // The mode was read before it or after it: the next look is surely from after it.
                return true;
            }
            inner.catch_up(Charger::of(state), at);
            if state.battery_both_on && inner.both_on_read.is_some() {
                // Kept, not read: nothing to decide by, but a new charger is a reason to read.
                inner.window = inner.window.filter(|window| !window.is_over(at));
                return !inner.gave_up();
            }
            inner.both_on_read = read.is_some_and(|read| read.both_on).then_some(at);
        }
        // Unknown, unreadable or maybe wrong: nothing to compare.
        let Some(reading) = read.and_then(|reading| self.checked(hw, reading)) else {
            self.inner().missed(clock());
            return read.is_some() || state.battery_mode_late;
        };
        if !reading.both_on {
            self.inner().both_on_tries = 0;
        }
        let step = self.follow(hw, reading, true);
        let wrote = matches!(step, Some(Step::Restore | Step::Again));
        let undecided = matches!(step, Some(Step::Wait | Step::Later));
        wrote || (reading.both_on && !undecided && self.turn_rapid_off(hw)) || read != Some(reading)
    }

    /// The laptop may be off next: the service stops (at shutdown, or for an update), or the system
    /// is about to sleep, from which it may not come back (an empty battery, a hibernation image that
    /// is not resumed). The mode read now is the one this boot ends with, so a change made in it is
    /// not taken for one made while the laptop was off, unless the firmware is too busy to answer in
    /// time ([`ChargeTypes::late`]). Reads the battery only while a choice is
    /// stored, and never writes it. Takes [`LASTING`] when rapid charge alone was changed while nothing
    /// looked, or a moment ago, and that may only be the charger coming or going.
    pub fn before_off(&self, hw: &Hw) {
        let look = || {
            self.inner().notice_sleep();
            let reading = Reading::now(hw)?;
            self.inner().catch_up(reading.charger, clock());
            let reading = self.checked(hw, reading)?;
            self.follow(hw, reading, false)
        };
        let looks = self.inner().record.is_some();
        if looks && look() == Some(Step::Wait) && !self.inner().slept {
            wait(LASTING);
            look();
        }
        let mut inner = self.inner();
        if inner.unsaved
            && let Some(record) = inner.record.clone()
        {
            self.keep(&mut inner, record);
        }
    }

    /// The reading to go by: both modes on is believed once it is read again ([`BOTH_ON_AGAIN`]), or
    /// when it could not be ended. `None`: that read failed.
    fn checked(&self, hw: &Hw, reading: Reading) -> Option<Reading> {
        if !reading.both_on || self.inner().gave_up() {
            return Some(reading);
        }
        if hw.sysfs.is_live() {
            thread::sleep(BOTH_ON_AGAIN);
        }
        Reading::now(hw)
    }

    /// Does what [`decide`] says about `reading`, and returns what was done; `None` while no mode was
    /// chosen. `write`: false before the laptop may go off, where a write that is due is left to the
    /// next look.
    fn follow(&self, hw: &Hw, reading: Reading, write: bool) -> Option<Step> {
        let at = clock();
        let mode = reading.mode;
        let offered = &hw.caps.battery_modes;
        let conserves = |mode| mode == BatteryMode::Conservation;
        let (record, now, window, found) = {
            let mut inner = self.inner();
            inner.mode_read(at);
            let Some(record) = inner.record.clone() else {
                inner.looked = true;
                inner.slept = false;
                return None;
            };
            if (inner.found).is_some_and(|found| conserves(found.now) != conserves(mode)) {
                // Changed since the start, before anything was decided about it: the system runs.
                inner.looked = true;
            }
            let start = !inner.looked;
            let differs = mode != wanted(record.chosen, offered);
            if !differs {
                // Nothing is left to write in it.
                inner.window = inner.window.filter(|window| !window.is_over(at));
            }
            inner.other = match (differs, inner.other) {
                (false, _) => None,
                (true, Some((before, since))) if before == mode => Some((before, since)),
                (true, _) => Some((mode, at)),
            };
            let lasting = |(_, since)| at.duration_since(since) >= LASTING;
            let now = Now {
                mode,
                rapid: match offered.contains(&BatteryMode::Rapid) {
                    true => inner.known(reading.charger).rapid(),
                    // The kernel does not know of it in this boot.
                    false => Rapid::Hidden,
                },
                open: inner.window.is_some(),
                lasting: inner.other.is_some_and(lasting),
                boot: self.boot.as_deref(),
                start,
                slept: inner.slept,
                offered,
                upower: start && hw.sysfs.upower_charge_limit_on(),
            };
            let found = inner.found.filter(|found| found.now == mode);
            let found = found.unwrap_or(Found {
                mode,
                changed: record.seen == record.chosen || conserves(record.seen) != conserves(mode),
                now: mode,
            });
            inner.found = Some(found);
            (record, now, inner.window, found)
        };
        let step = decide(&record, now);
        let is_due = window.is_none_or(|window| window.is_due(at));
        let is_spent = window.is_some_and(|window| window.is_spent());
        let mut next = Record {
            seen: mode,
            exact: Some(now.exact() || reading.both_on),
            boot: self.boot.clone(),
            ..record.clone()
        };
        match step {
            Step::Wait | Step::Later => return Some(step),
            Step::Restore | Step::Again if !write => return Some(Step::Later),
            // Only what lasts after the last try is a failure.
            Step::Again if is_spent && now.lasting => self.give_up(&mut next, now),
            Step::Restore | Step::Again if !is_due => return Some(Step::Later),
            Step::Restore => {
                if !self.restore(hw, &mut next, found) {
                    return Some(step);
                }
            }
            Step::Again => self.write_again(hw, &mut next, reading),
            Step::Nothing => {}
            Step::Note => {
                if mode == record.chosen {
                    // A failure to set the mode back no longer holds, unless this Normal may be a
                    // hidden Rapid charge.
                    let unsure = mode == BatteryMode::Normal && !now.exact();
                    next.restore = next.restore.filter(|r| unsure || r.report.restored);
                    debug!(?mode, "charging mode noted for this boot");
                } else if !offered.contains(&wanted(record.chosen, offered)) {
                    info!(
                        found = ?mode,
                        chosen = ?record.chosen,
                        "the chosen charging mode is not offered now; the mode is left as it is"
                    );
                } else {
                    debug!(
                        ?reading,
                        chosen = ?record.chosen,
                        "the charging mode is not the chosen one; it is left as it is"
                    );
                }
            }
            Step::Adopt => {
                let when = match now.start {
                    false => "while the service ran",
                    true if self.boot.is_none() || record.boot.is_none() => {
                        "at a time that cannot be told (boots cannot be told apart)"
                    }
                    true => "in this boot, before the service started again",
                };
                info!(
                    from = ?record.chosen,
                    to = ?mode,
                    "the charging mode was changed {when}; it is the choice now"
                );
                next.chosen = mode;
                next.restore = next.restore.filter(|r| r.report.restored);
            }
            Step::Upower => {
                info!(
                    from = ?record.chosen,
                    to = ?mode,
                    "GNOME's \"Preserve battery health\" is on: UPower set the charging mode at its \
                     start in this boot; it is the choice now, not set back"
                );
                next.chosen = mode;
                next.restore = next.restore.filter(|r| r.report.restored);
            }
        }
        let mut inner = self.inner();
        inner.looked = true;
        inner.slept = false;
        inner.found = None;
        inner.other = None;
        // Rapid charge alone that a start or a sleep left as it was is not written later either.
        let wanted = wanted(record.chosen, offered);
        let left = (now.start || now.slept)
            && matches!(step, Step::Nothing | Step::Note)
            && mode != wanted
            && !conserves(mode)
            && !conserves(wanted);
        let is_over = inner.window.is_some_and(|window| window.is_over(at));
        if left || (is_over && step != Step::Again) {
            inner.window = None;
        }
        next.rapid = inner.rapid;
        self.keep(&mut inner, next);
        Some(step)
    }

    /// Writes the choice back, the way SetBatteryMode does (validated and read back). False when the
    /// write failed and is to be tried again.
    fn restore(&self, hw: &Hw, record: &mut Record, found: Found) -> bool {
        let chosen = record.chosen;
        let mode = wanted(chosen, &hw.caps.battery_modes);
        let result = write(hw, mode);
        let after = Reading::now(hw).map(|reading| reading.mode);
        let result = match result {
            // The firmware was too busy to tell before.
            Err(_) if after == Some(mode) => Ok(Outcome::Written),
            result => result,
        };
        match &result {
            Ok(outcome) => info!(
                ?found,
                ?chosen,
                ?outcome,
                "the charging mode was not the chosen one after the laptop was off; set back"
            ),
            Err(err) => {
                let mut inner = self.inner();
                if let Some(window) = &mut inner.window {
                    window.tries += 1;
                    if !window.is_spent() {
                        debug!(?after, "the charging mode cannot be set back yet: {err}");
                        // It may have worked halfway: that is no change made by somebody else.
                        inner.found = Some(Found {
                            now: after.unwrap_or(found.now),
                            ..found
                        });
                        return false;
                    }
                }
                inner.window = None;
                warn!(
                    ?found,
                    ?chosen,
                    "the charging mode is not the chosen one after the laptop was off and cannot be \
                     set back: {err}; tried again at the next start"
                );
            }
        }
        let restored = result.is_ok();
        record.seen = after.unwrap_or(if restored { mode } else { found.now });
        // Not told as done: Rapid charge that waits for the charger, or for another start, which is
        // shown, and what could not be set before, only now.
        if !restored {
            self.report(record, record.seen, false);
        } else if found.changed && record.seen == chosen {
            self.report(record, found.mode, true);
        }
        true
    }

    /// What clients are told for the rest of this boot; the same failure only once.
    fn report(&self, record: &mut Record, found: BatteryMode, restored: bool) {
        let boot = self.boot.clone().unwrap_or_default();
        let told = record.restore.as_ref().is_some_and(|last| {
            let what = |r: &BatteryModeRestore| (r.found, r.chosen, r.restored);
            last.boot == boot && what(&last.report) == (found, record.chosen, false)
        });
        if told && !restored {
            return;
        }
        record.restore = Some(Restore {
            boot,
            report: BatteryModeRestore {
                found,
                chosen: record.chosen,
                restored,
                at_unix_s: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs()),
            },
        });
    }

    /// Writes the choice again now that the firmware takes a change of rapid charge.
    fn write_again(&self, hw: &Hw, record: &mut Record, found: Reading) {
        let (chosen, window) = (record.chosen, self.inner().window);
        let result = write(hw, chosen);
        let mode = Reading::now(hw).map_or(found.mode, |reading| reading.mode);
        record.seen = mode;
        let taken = mode == chosen;
        // The window is as it was: the write itself may have opened another (`rapid_ignored`).
        self.inner().window = window
            .map(|window| Window {
                tries: window.tries + 1,
                ..window
            })
            .filter(|window| !taken || !window.is_spent());
        if taken {
            // A failure to set the mode back no longer holds.
            record.restore = record.restore.take().filter(|r| r.report.restored);
            info!(
                found = ?found.mode,
                ?chosen,
                "rapid charge could not be told or changed without the charger; the chosen \
                 charging mode is set again"
            );
        } else {
            debug!(
                ?mode,
                ?chosen,
                ?result,
                "the charging mode is not taken yet"
            );
        }
    }

    /// The choice was not taken in all of [`TRIES`].
    fn give_up(&self, record: &mut Record, now: Now<'_>) {
        self.inner().window = None;
        if now.mode == BatteryMode::Normal && now.rapid != Rapid::Off {
            // Maybe a weaker charger: rapid charge waits for the laptop's own.
            return debug!("rapid charge is not taken with this charger");
        }
        warn!(
            mode = ?now.mode,
            chosen = ?record.chosen,
            "the chosen charging mode is not taken with the charger; tried again when the charger \
             changes and at the next start"
        );
        self.report(record, now.mode, false);
    }

    /// Both modes are on, and nothing was written that ends it: Conservation once more, which turns
    /// rapid charge off. True when that was tried.
    fn turn_rapid_off(&self, hw: &Hw) -> bool {
        let tries = {
            let mut inner = self.inner();
            if !(hw.caps.battery_modes).contains(&BatteryMode::Conservation) {
                // Nothing can end it: it is read only now and then.
                inner.both_on_tries = BOTH_ON_TRIES;
            }
            if inner.gave_up() {
                return false;
            }
            inner.both_on_tries += 1;
            inner.both_on_tries
        };
        match write(hw, BatteryMode::Conservation) {
            Ok(_) => {
                self.inner().both_on_tries = 0;
                info!("conservation and rapid charge were both on; rapid charge is off now");
            }
            Err(err) if tries < BOTH_ON_TRIES => {
                debug!("cannot turn rapid charge off underneath conservation yet: {err}");
            }
            Err(err) => warn!(
                "conservation and rapid charge are both on and rapid charge cannot be turned off: \
                 {err}; tried again when the charger changes, after a sleep and at the next start"
            ),
        }
        true
    }

    /// Puts `record` in place, and on disk unless it is there.
    fn keep(&self, inner: &mut Inner, record: Record) {
        if inner.unsaved || inner.record.as_ref() != Some(&record) {
            let saved = self.store.save(CHARGING_FILE, &record);
            if let Err(err) = &saved
                && !inner.unsaved
            {
                warn!("cannot store the charging mode: {err}; tried again at every look");
            }
            inner.unsaved = saved.is_err();
        }
        inner.record = Some(record);
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// How long the system has slept since it started: what CLOCK_BOOTTIME counts and CLOCK_MONOTONIC does
/// not. So a sleep is noticed at the first read after it, whoever asked for it (but for the one that
/// [`Charging::is_about_to_sleep`] tells of).
fn slept_so_far() -> Duration {
    #[cfg(test)]
    if TEST_CLOCK.get().is_some() {
        return TEST_SLEPT.get();
    }
    let read = |clock| Duration::try_from(clock_gettime(clock)).unwrap_or_default();
    // In this order a delay between the two only makes it look shorter.
    let since_start = read(ClockId::Boottime);
    since_start.saturating_sub(read(ClockId::Monotonic))
}

/// The time. Tests pass it by hand.
fn clock() -> Instant {
    #[cfg(test)]
    if let Some(now) = TEST_CLOCK.get() {
        return now;
    }
    Instant::now()
}

fn wait(time: Duration) {
    #[cfg(test)]
    if let Some(now) = TEST_CLOCK.get() {
        TEST_CLOCK.set(Some(now + time));
        return TEST_MEANWHILE
            .take()
            .into_iter()
            .for_each(|change| change());
    }
    thread::sleep(time);
}

#[cfg(test)]
thread_local! {
    static TEST_CLOCK: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static TEST_SLEPT: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    /// What happens while the module waits.
    static TEST_MEANWHILE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// SetBatteryMode without a caller.
fn write(hw: &Hw, mode: BatteryMode) -> Result<Outcome, ControlError> {
    setter::execute(hw, &Request::BatteryMode(mode.code().to_owned()))
}

/// Rapid charge is not offered in this boot, but in one that starts with the charger.
fn comes_after_a_restart(caps: &Capabilities) -> bool {
    caps.unavailable
        .iter()
        .any(|u| u.feature == Feature::BatteryMode && u.code == CODE_RAPID_AFTER_RESTART)
}

#[cfg(test)]
mod search;
#[cfg(test)]
mod simulated;
#[cfg(test)]
mod tests;
