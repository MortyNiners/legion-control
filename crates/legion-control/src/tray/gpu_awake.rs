//! When to notify that the NVIDIA GPU stays awake on battery in plain Hybrid, as the Graphics page
//! sees it (`pages::graphics::awake_now`: awake for 2 minutes without a break, no screen on it).
//! Hybrid-Auto has its own messages ([`super::gpu_auto`]).
//!
//! * The programs that use it are named at most once until a charger is known to be back (a sample
//!   that can't tell the power source is no new unplugging), and the message is taken back as soon
//!   as it no longer holds: the GPU slept, another mode runs, the charger is back or not known, or
//!   the Settings switch went off.
//! * Where the GPU's runtime power management is off, it can't sleep at all and a warning would come
//!   with every unplugging (the NVIDIA driver switches it on by default only for RTX 30 and newer
//!   laptop GPUs): one explanation instead, once for good (`gpu_sleep_off_told` in `settings.json`).
//!
//! Both follow the switch "Notify when the NVIDIA GPU stays awake on battery" (on by default).

use crate::pages::graphics::AwakeNow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The GPU stays awake: name the programs that use it.
    Awake,
    /// Its power management is off: explain that, once.
    SleepOff,
    /// The awake message no longer holds.
    Withdraw,
}

#[derive(Debug, Default)]
pub struct AwakeWatch {
    /// The awake message was sent since the cable was pulled.
    sent: bool,
    /// It is still up.
    shown: bool,
    /// The explanation was given before; `None` until that was read.
    explained: Option<bool>,
}

impl AwakeWatch {
    /// What was read from `settings.json`.
    pub fn loaded(&mut self, explained: bool) {
        self.explained.get_or_insert(explained);
    }

    /// Feeds one model update. `awake`: as the Graphics page sees it; `ac_online`: whether a charger
    /// is plugged in, `None` where that is not known; `wanted`: the Settings switch. Only a charger
    /// known to be plugged in ends an unplugging: a sample that can't tell does not.
    pub fn observe(
        &mut self,
        awake: Option<AwakeNow>,
        ac_online: Option<bool>,
        wanted: bool,
    ) -> Option<Notice> {
        if ac_online == Some(true) {
            self.sent = false;
        }
        let on_battery = ac_online == Some(false);
        let awake = awake.filter(|_| on_battery && wanted);
        match awake {
            Some(AwakeNow::Awake { .. }) if !self.sent => {
                self.sent = true;
                self.shown = true;
                return Some(Notice::Awake);
            }
            Some(AwakeNow::SleepOff) if self.explained == Some(false) => {
                self.explained = Some(true);
                return Some(Notice::SleepOff);
            }
            _ => {}
        }
        if self.shown && !matches!(awake, Some(AwakeNow::Awake { .. })) {
            self.shown = false;
            return Some(Notice::Withdraw);
        }
        None
    }

    /// The awake message is still wanted (the programs are looked up in between).
    pub fn still_awake(&self) -> bool {
        self.shown
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::{DgpuPower, GpuMode};

    use super::*;
    use crate::{
        data::{Command, UiModel, demo, gpu_awake::DgpuAwake},
        pages::graphics,
        tray::strings,
    };

    const AWAKE: Option<AwakeNow> = Some(AwakeNow::Awake { minutes: 2 });
    const OFF: Option<AwakeNow> = Some(AwakeNow::SleepOff);
    /// The power source: on battery, plugged in, not known.
    const BATTERY: Option<bool> = Some(false);
    const PLUGGED: Option<bool> = Some(true);
    const UNKNOWN: Option<bool> = None;

    #[test]
    fn names_the_programs_once_per_unplugging() {
        let mut w = AwakeWatch::default();
        w.loaded(false);
        assert_eq!(w.observe(None, BATTERY, true), None);
        assert_eq!(w.observe(AWAKE, BATTERY, true), Some(Notice::Awake));
        assert!(w.still_awake());
        assert_eq!(w.observe(AWAKE, BATTERY, true), None, "said once");
        // It slept: taken back; awake again before the cable is back: not said again.
        assert_eq!(w.observe(None, BATTERY, true), Some(Notice::Withdraw));
        assert!(!w.still_awake());
        assert_eq!(w.observe(AWAKE, BATTERY, true), None);
        // A sample that can't tell the power source takes it back, but is no new unplugging.
        assert_eq!(w.observe(AWAKE, UNKNOWN, true), None);
        assert_eq!(w.observe(AWAKE, BATTERY, true), None, "the same unplugging");
        // Plugged in, unplugged: anew. The charger takes it back.
        assert_eq!(w.observe(None, PLUGGED, true), None);
        assert_eq!(w.observe(AWAKE, BATTERY, true), Some(Notice::Awake));
        assert_eq!(w.observe(AWAKE, UNKNOWN, true), Some(Notice::Withdraw));
        assert_eq!(
            w.observe(AWAKE, BATTERY, true),
            None,
            "still the same unplugging"
        );
        assert_eq!(w.observe(AWAKE, PLUGGED, true), None);
        assert_eq!(w.observe(AWAKE, BATTERY, true), Some(Notice::Awake));
        assert_eq!(w.observe(AWAKE, PLUGGED, true), Some(Notice::Withdraw));
        // The switch: off takes it back and says nothing more.
        assert_eq!(w.observe(AWAKE, BATTERY, true), Some(Notice::Awake));
        assert_eq!(w.observe(AWAKE, BATTERY, false), Some(Notice::Withdraw));
        assert_eq!(w.observe(None, PLUGGED, false), None);
        assert_eq!(w.observe(AWAKE, BATTERY, false), None);
    }

    #[test]
    fn power_management_off_is_explained_once_for_good() {
        let mut w = AwakeWatch::default();
        // Not before it is known whether it was explained.
        assert_eq!(w.observe(OFF, BATTERY, true), None);
        w.loaded(false);
        assert_eq!(w.observe(OFF, BATTERY, false), None, "switched off");
        assert_eq!(w.observe(OFF, BATTERY, true), Some(Notice::SleepOff));
        assert_eq!(w.observe(OFF, BATTERY, true), None);
        assert_eq!(w.observe(None, PLUGGED, true), None);
        assert_eq!(w.observe(OFF, BATTERY, true), None, "next unplugging");
        // A late read of the file does not undo it.
        w.loaded(false);
        assert_eq!(w.observe(OFF, BATTERY, true), None);
        let mut told = AwakeWatch::default();
        told.loaded(true);
        assert_eq!(told.observe(OFF, BATTERY, true), None);
    }

    /// The watch fed with what the Graphics page sees of a model.
    #[test]
    fn follows_what_the_graphics_page_sees() {
        let mut m = demo::model(false);
        m.demo = false;
        let mut w = AwakeWatch::default();
        w.loaded(false);
        let mut look = |m: &UiModel| w.observe(graphics::awake_now(m), m.power.ac_online, true);
        // Plugged in, awake: nothing.
        assert_eq!(look(&m), None);
        // Unplugged in Hybrid, awake for 38 minutes (the demo's).
        demo::unplug(&mut m);
        assert_eq!(look(&m), Some(Notice::Awake));
        // Hybrid-Auto takes over: its own messages.
        demo::apply(&mut m, Command::SetGpuMode(GpuMode::Auto));
        assert_eq!(look(&m), Some(Notice::Withdraw));
        demo::apply(&mut m, Command::SetGpuMode(GpuMode::Hybrid));
        assert_eq!(m.gpu.power, DgpuPower::Suspended);
        assert_eq!(look(&m), None);
        // Awake again in plain Hybrid, on the same unplugging.
        m.gpu.power = DgpuPower::Active;
        m.gpu.awake = Some(DgpuAwake {
            ms: 600_000,
            sleep_off: false,
            screen: false,
            seen_asleep: true,
        });
        assert_eq!(
            graphics::awake_now(&m),
            Some(AwakeNow::Awake { minutes: 10 })
        );
        assert_eq!(look(&m), None, "once per unplugging");
        // A screen on the GPU keeps it awake, and is meant to.
        m.gpu.awake = Some(DgpuAwake {
            ms: 3_600_000,
            sleep_off: false,
            screen: true,
            seen_asleep: true,
        });
        assert_eq!(graphics::awake_now(&m), None);
        // Its power management is off.
        m.gpu.awake = Some(DgpuAwake {
            ms: 3_600_000,
            sleep_off: true,
            screen: false,
            seen_asleep: true,
        });
        assert_eq!(look(&m), Some(Notice::SleepOff));
    }

    #[test]
    fn the_texts() {
        assert_eq!(strings::GPU_AWAKE_TITLE(), "NVIDIA GPU awake on battery");
        assert_eq!(
            graphics::programs_using_it(&["Blender"]),
            "Used by Blender. Closing it may let the GPU sleep."
        );
        assert_eq!(
            graphics::programs_using_it(&["Blender", "Steam"]),
            "Used by Blender and Steam. Closing them may let the GPU sleep."
        );
        assert_eq!(strings::GPU_SLEEP_OFF_TITLE(), "The NVIDIA GPU can’t sleep");
    }
}
