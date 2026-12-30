//! A battery whose `charge_types` behaves as in a real laptop, for the tests: what ideapad-laptop
//! (Linux 6.19 to 7.4) and the firmware do, taken from the driver's `ideapad_psy_ext_get_prop` and
//! `ideapad_psy_ext_set_prop` and from the ACPI methods GBMD and SBMC. The plain file of a fake tree
//! keeps whatever is written to it; this one can hold both modes on, hide rapid charge and ignore a
//! write, as the 82RG does.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

use legion_control_core::paths;
use legion_control_core::read::{ChargeTypes, Sysfs, parse_charge_types};
use legion_control_core::{BatteryMode, fake};
use rustix::io::Errno;

use crate::setter::testing::put;
use crate::setter::written;

/// What the firmware does with rapid charge while the laptop's own charger is not connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Firmware {
    /// The 82RG and most other Legion tables have a flag for it (QCBX). While that is off, the firmware
    /// does not tell whether rapid charge is on, says that there is none, and ignores both turning it
    /// on and turning it off. Here it goes off with the charger.
    Hides,
    /// The same flag stays on without the charger for some time, as seen on the 82RG.
    Keeps,
    /// The others (QCGS): told and taken always.
    Tells,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Charger {
    None,
    /// USB-C: the laptop's input is online, but it is not the full-power adapter.
    Weak,
    Full,
}

/// What becomes of a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Writes {
    Taken,
    /// The first call into the firmware fails.
    Refused,
    /// The first one works, the second fails.
    HalfDone,
}

/// Everything that decides what the file says. Small and comparable, so that a search can tell a
/// state it has seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Switches {
    pub firmware: Firmware,
    pub charger: Charger,
    /// Steps of time until the firmware has recognised the charger.
    pub recognised_in: u8,
    /// The firmware has recognised a charger that its input does not tell of yet.
    pub recognised_early: bool,
    /// The charger is gone, and the flag is still on ([`Firmware::Keeps`]).
    pub kept: bool,
    /// The firmware's two switches (QCHO, BTSM). They outlive a restart.
    pub rapid: bool,
    pub conservation: bool,
    /// ideapad-laptop found rapid charge when it was loaded: once per boot, never again.
    pub driver_knows_rapid: bool,
    pub writes: Writes,
    /// The file cannot be read now.
    pub silent: bool,
    /// The firmware gave up waiting for its lock: it answers late, with every bit set or with none.
    pub late: Option<bool>,
}

impl Switches {
    /// The driver is just loaded, and rapid charge on, as the 82RG's firmware starts with.
    pub fn new(firmware: Firmware, charger: Charger) -> Self {
        let mut switches = Self {
            firmware,
            charger,
            recognised_in: 0,
            recognised_early: false,
            kept: false,
            rapid: true,
            conservation: false,
            driver_knows_rapid: false,
            writes: Writes::Taken,
            silent: false,
            late: None,
        };
        switches.load_driver();
        switches
    }

    /// The firmware tells about rapid charge now, and takes a change of it.
    pub fn rapid_open(&self) -> bool {
        self.firmware == Firmware::Tells
            || self.recognised_early
            || self.kept
            || (self.charger == Charger::Full && self.recognised_in == 0)
    }

    /// The driver is loaded, at every boot.
    pub fn load_driver(&mut self) {
        self.recognised_in = 0;
        self.driver_knows_rapid = self.rapid_open();
    }

    /// Rapid charge is on as far as the driver can tell.
    fn rapid_seen(&self) -> bool {
        self.driver_knows_rapid && self.rapid_open() && self.rapid
    }

    /// The driver finds both on, and names no mode.
    pub fn both_on(&self) -> bool {
        self.rapid_seen() && self.conservation
    }

    /// The mode the driver names; Conservation for both.
    pub fn mode(&self) -> BatteryMode {
        match (self.conservation, self.rapid_seen()) {
            (true, _) => BatteryMode::Conservation,
            (false, true) => BatteryMode::Rapid,
            (false, false) => BatteryMode::Normal,
        }
    }

    /// What the driver makes of the firmware's answer: whether both are on, and the mode.
    fn answer(&self) -> (bool, BatteryMode) {
        match self.late {
            None => (self.both_on(), self.mode()),
            Some(true) => (self.driver_knows_rapid, BatteryMode::Conservation),
            Some(false) => (false, BatteryMode::Normal),
        }
    }

    /// Reading it.
    fn file(&self) -> String {
        if self.silent {
            return String::new();
        }
        let (both_on, mode) = self.answer();
        if both_on {
            return fake::EINVAL.to_owned();
        }
        let types: &[&str] = match self.driver_knows_rapid {
            true => &["Fast", "Standard", "Long_Life"],
            false => &["Standard", "Long_Life"],
        };
        let active = mode.as_charge_type();
        let list: Vec<String> = types
            .iter()
            .map(|t| match *t == active {
                true => format!("[{t}]"),
                false => (*t).to_owned(),
            })
            .collect();
        format!("{}\n", list.join(" "))
    }

    /// What the file reads as.
    pub fn types(&self) -> ChargeTypes {
        let types = match self.answer().0 && !self.silent {
            true => ChargeTypes::both_on(),
            false => parse_charge_types(&self.file()),
        };
        ChargeTypes {
            late: self.late.is_some(),
            ..types
        }
    }

    /// SBMC 7 and 8.
    fn set_rapid(&mut self, on: bool) {
        if self.rapid_open() {
            self.rapid = on;
        }
    }

    /// Writing it.
    pub fn write(&mut self, value: &str) -> io::Result<()> {
        let refused = || Err(Errno::IO.into());
        match (value, self.writes) {
            ("Fast", _) if !self.driver_knows_rapid => return Err(Errno::INVAL.into()),
            ("Fast" | "Long_Life" | "Standard", Writes::Refused) => return refused(),
            ("Fast", writes) => {
                self.conservation = false;
                if writes == Writes::HalfDone {
                    return refused();
                }
                self.set_rapid(true);
            }
            ("Long_Life" | "Standard", writes) => {
                if self.driver_knows_rapid {
                    self.set_rapid(false);
                    if writes == Writes::HalfDone {
                        return refused();
                    }
                }
                self.conservation = value == "Long_Life";
            }
            _ => return Err(Errno::INVAL.into()),
        }
        Ok(())
    }
}

/// The battery and the charger in a fake tree.
#[derive(Clone)]
pub struct Battery {
    file: PathBuf,
    online: PathBuf,
    /// Read only on the machine types of our kernel module.
    full: PathBuf,
    switches: Rc<RefCell<Switches>>,
}

impl Battery {
    /// Puts the simulated battery in place of the tree's: from now on every write of this thread to
    /// its `charge_types` goes through the driver.
    pub fn install(sysfs: &Sysfs, switches: Switches) -> Self {
        let full = format!("{}/{}", paths::LCW_WMI_DIR, paths::AC_FULL_POWER);
        put(sysfs, paths::AC_ONLINE, "1");
        put(sysfs, &full, "1");
        let battery = Self {
            file: sysfs.path(paths::BAT_CHARGE_TYPES),
            online: sysfs.path(paths::AC_ONLINE),
            full: sysfs.path(&full),
            switches: Rc::new(RefCell::new(switches)),
        };
        battery.show(None);
        let driver = battery.clone();
        written::answer(move |path, value| (path == driver.file).then(|| driver.write(value)));
        battery
    }

    /// What a write of the file does.
    pub fn write(&self, value: &str) -> io::Result<()> {
        let before = self.switches();
        let written = self.switches.borrow_mut().write(value);
        self.show(Some(before));
        written
    }

    pub fn switches(&self) -> Switches {
        *self.switches.borrow()
    }

    /// Puts another laptop in its place.
    pub fn set(&self, switches: Switches) {
        let before = self.switches.replace(switches);
        self.show(Some(before));
    }

    /// Changes something past the service: the charger, a restart, another tool.
    pub fn change(&self, change: impl FnOnce(&mut Switches)) {
        let before = self.switches();
        {
            let mut now = self.switches.borrow_mut();
            change(&mut now);
            if before.charger != now.charger {
                now.kept = now.firmware == Firmware::Keeps
                    && now.charger != Charger::Full
                    && before.rapid_open();
            }
        }
        self.show(Some(before));
    }

    /// Writes the files that say something else than before.
    fn show(&self, before: Option<Switches>) {
        let now = self.switches();
        if before.is_none_or(|before| before.file() != now.file()) {
            fs::write(&self.file, now.file()).unwrap();
        }
        if before.is_some_and(|before| before.late.is_some()) != now.late.is_some() {
            let late = self.file.with_file_name(fake::LATE);
            match now.late {
                Some(_) => fs::write(late, "").unwrap(),
                None => fs::remove_file(late).unwrap(),
            }
        }
        if before.is_none_or(|before| before.charger != now.charger) {
            let flag = |on: bool| ["0", "1"][usize::from(on)];
            fs::write(&self.online, flag(now.charger != Charger::None)).unwrap();
            fs::write(&self.full, flag(now.charger == Charger::Full)).unwrap();
        }
    }
}
