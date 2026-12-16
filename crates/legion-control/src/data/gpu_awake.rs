//! How long the NVIDIA GPU has been awake without a break on battery, for the warning in plain
//! Hybrid (the Graphics page's line and the tray's notification, `pages::graphics::awake_now`).
//!
//! The metrics thread reads it with every sample, but only on battery and while the GPU's runtime
//! status is already `active`: the PCI device's `power/runtime_active_time` and
//! `runtime_suspended_time` (milliseconds the kernel counts itself), `power/control` and the cached
//! `enabled` of its DRM connectors. All of them are world-readable and kept by the kernel, so
//! reading them never wakes the GPU or keeps it awake; NVML is never asked.
//!
//! The time is a difference of `runtime_active_time`, from the first sample on battery in which the
//! GPU was awake. It starts again when the GPU slept in between (its `runtime_suspended_time` grew,
//! also between two samples), when it is seen asleep, and on a charger.
//!
//! Its runtime power management is known to work only once the app has seen the GPU asleep (its
//! runtime status `suspended`, which every sample reads anyway, or its `runtime_suspended_time`
//! grown between two looks). The NVIDIA driver switches runtime D3 on by default only for RTX 30 and
//! newer laptop GPUs; on older ones `power/control` can read `auto` while the driver keeps the GPU
//! awake, which would warn at every unplugging. So a GPU never seen asleep gets no warning.

use std::path::Path;

use legion_control_core::{DgpuPower, read::Sysfs, read::read_trimmed};

use super::{details::has_screen, metrics::read_num};

/// NVIDIA's PCI vendor id, as sysfs writes it.
const NVIDIA: &str = "0x10de";

/// The NVIDIA GPU, awake on battery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DgpuAwake {
    /// Milliseconds it has been awake without a break, since the first look on battery.
    pub ms: u64,
    /// Its runtime power management is off (`power/control` is `on`): it never sleeps.
    pub sleep_off: bool,
    /// A screen is on one of its outputs, which keeps it awake.
    pub screen: bool,
    /// The app has seen it asleep since it started: its runtime power management works.
    pub seen_asleep: bool,
}

/// One look at the files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    active_ms: u64,
    suspended_ms: Option<u64>,
    sleep_off: bool,
    screen: bool,
}

/// Reads the NVIDIA GPU's runtime PM files. Call it only while its runtime status is `active`.
/// `None` without an NVIDIA GPU or without its awake time.
pub fn look(sysfs: &Sysfs) -> Option<Look> {
    let dev = sysfs.dgpu_device()?;
    if !is_nvidia(&dev) {
        return None;
    }
    look_at(&dev)
}

/// The PCI device `dev` is NVIDIA's (its world-readable `vendor`, from the PCI core's cache).
pub fn is_nvidia(dev: &Path) -> bool {
    read_trimmed(&dev.join("vendor")).as_deref() == Some(NVIDIA)
}

fn look_at(dev: &Path) -> Option<Look> {
    let power = dev.join("power");
    Some(Look {
        active_ms: read_num(power.join("runtime_active_time"))?,
        suspended_ms: read_num(power.join("runtime_suspended_time")),
        sleep_off: read_trimmed(&power.join("control")).as_deref() == Some("on"),
        screen: has_screen(dev),
    })
}

/// Counts the time awake from one look to the next.
#[derive(Debug, Default)]
pub struct AwakeClock {
    /// `runtime_active_time` and `runtime_suspended_time` at the start.
    since: Option<(u64, Option<u64>)>,
    /// The GPU was seen asleep since the app started.
    seen_asleep: bool,
    /// `runtime_suspended_time` at the last look.
    last_suspended: Option<u64>,
}

impl AwakeClock {
    /// With every sample: the GPU's runtime status, which the sample reads anyway.
    pub fn saw(&mut self, dgpu: DgpuPower) {
        if dgpu == DgpuPower::Suspended {
            self.seen_asleep = true;
        }
    }

    /// `look`: `None` on a charger, while the GPU is not awake, or without its files.
    pub fn feed(&mut self, look: Option<Look>) -> Option<DgpuAwake> {
        let Some(look) = look else {
            self.since = None;
            return None;
        };
        if let (Some(before), Some(now)) = (self.last_suspended, look.suspended_ms)
            && now > before
        {
            self.seen_asleep = true;
        }
        if look.suspended_ms.is_some() {
            self.last_suspended = look.suspended_ms;
        }
        let start = match self.since {
            Some((active, slept)) if slept == look.suspended_ms && active <= look.active_ms => {
                active
            }
            _ => {
                self.since = Some((look.active_ms, look.suspended_ms));
                look.active_ms
            }
        };
        Some(DgpuAwake {
            ms: look.active_ms - start,
            sleep_off: look.sleep_off,
            screen: look.screen,
            seen_asleep: self.seen_asleep,
        })
    }
}

#[cfg(test)]
mod tests {
    use legion_control_core::fake::FakeLaptop;

    use super::*;

    const GPU: &str = "/sys/bus/pci/devices/0000:01:00.0";

    fn put(laptop: &FakeLaptop, file: &str, value: &str) {
        laptop.put(&format!("{GPU}/{file}"), value);
    }

    #[test]
    fn reads_the_82rgs_gpu_without_touching_it() {
        let laptop = FakeLaptop::new("82rg");
        let first = look(laptop.sysfs()).unwrap();
        assert_eq!(
            first,
            Look {
                active_ms: 67200,
                suspended_ms: Some(13477289),
                sleep_off: false,
                screen: false,
            }
        );
        put(&laptop, "power/control", "on");
        put(&laptop, "drm/card2/card2-HDMI-A-1/enabled", "enabled");
        put(&laptop, "drm/card2/card2-eDP-1/enabled", "disabled");
        let look = look(laptop.sysfs()).unwrap();
        assert!(look.sleep_off && look.screen);
        // Without its awake time, or another maker's GPU: nothing.
        laptop.remove(&format!("{GPU}/power/runtime_active_time"));
        assert_eq!(super::look(laptop.sysfs()), None);
        let amd = FakeLaptop::new("no-dgpu");
        assert_eq!(super::look(amd.sysfs()), None);
    }

    #[test]
    fn counts_the_time_awake_without_a_break() {
        let at = |active_ms, suspended_ms| {
            Some(Look {
                active_ms,
                suspended_ms: Some(suspended_ms),
                sleep_off: false,
                screen: false,
            })
        };
        let ms = |awake: Option<DgpuAwake>| awake.map(|a| a.ms);
        let mut clock = AwakeClock::default();
        clock.saw(DgpuPower::Suspended);
        assert_eq!(ms(clock.feed(at(5_000, 900_000))), Some(0));
        assert_eq!(ms(clock.feed(at(65_000, 900_000))), Some(60_000));
        assert_eq!(ms(clock.feed(at(125_000, 900_000))), Some(120_000));
        // It slept between two looks: from now on.
        assert_eq!(ms(clock.feed(at(126_000, 901_500))), Some(0));
        assert_eq!(ms(clock.feed(at(130_000, 901_500))), Some(4_000));
        // Seen asleep, or plugged in: from the next look on.
        assert_eq!(clock.feed(None), None);
        assert_eq!(ms(clock.feed(at(130_500, 905_000))), Some(0));
        // A counter that went back (the device was made anew) starts again too.
        assert_eq!(ms(clock.feed(at(1_000, 905_000))), Some(0));
        assert_eq!(ms(clock.feed(at(3_000, 905_000))), Some(2_000));
        // What else it tells comes from the last look.
        let off = Look {
            active_ms: 4_000,
            suspended_ms: Some(905_000),
            sleep_off: true,
            screen: true,
        };
        assert_eq!(
            clock.feed(Some(off)),
            Some(DgpuAwake {
                ms: 3_000,
                sleep_off: true,
                screen: true,
                seen_asleep: true,
            })
        );
    }

    /// A GPU that the app never saw asleep may have its power management off in the driver (RTX 20
    /// and GTX 16 by default) while `control` reads `auto`: it is told apart by having slept once.
    #[test]
    fn knows_whether_it_was_seen_asleep() {
        let at = |active_ms, suspended_ms| {
            Some(Look {
                active_ms,
                suspended_ms,
                sleep_off: false,
                screen: false,
            })
        };
        let seen = |awake: Option<DgpuAwake>| awake.map(|a| a.seen_asleep);
        let mut clock = AwakeClock::default();
        // Awake on battery from the start, never asleep since the driver bound it.
        clock.saw(DgpuPower::Active);
        assert_eq!(seen(clock.feed(at(5_000, Some(0)))), Some(false));
        clock.saw(DgpuPower::Active);
        assert_eq!(seen(clock.feed(at(600_000, Some(0)))), Some(false));
        // Slept before the app started (an unbound device can): not seen, so not known.
        let mut before = AwakeClock::default();
        before.saw(DgpuPower::Active);
        assert_eq!(seen(before.feed(at(5_000, Some(70_000)))), Some(false));
        // Its sleeping time grew between two looks: it slept.
        assert_eq!(seen(before.feed(None)), None);
        assert_eq!(seen(before.feed(at(6_000, Some(80_000)))), Some(true));
        // Seen asleep in a sample.
        clock.saw(DgpuPower::Suspended);
        assert_eq!(seen(clock.feed(at(601_000, Some(0)))), Some(true));
        // Without the file, only a sample can tell.
        let mut unknown = AwakeClock::default();
        assert_eq!(seen(unknown.feed(at(1_000, None))), Some(false));
        unknown.saw(DgpuPower::Off);
        assert_eq!(seen(unknown.feed(at(2_000, None))), Some(false));
    }
}
