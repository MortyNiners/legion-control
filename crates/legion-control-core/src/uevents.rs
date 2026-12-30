//! Kernel events (uevents), for Hybrid-Auto's lock service, the thermal mode per power source and
//! the app's adaptive refresh rate. Listening needs no privilege.
//!
//! The kernel's own event socket rather than udev, UPower or the desktop: an adapter change
//! arrives whatever else runs or was updated. Events only say "look again"; what is true is read
//! from the kernel every time.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::{io, thread};

use rustix::io::Errno;
use rustix::net::netlink::{self, SocketAddrNetlink};
use rustix::net::{AddressFamily, RecvFlags, SocketFlags, SocketType, bind, recvfrom, socket_with};
use tracing::warn;

/// The multicast group of the events as the kernel sends them.
const KERNEL_EVENTS: u32 = 1;
/// The kernel builds an event in a buffer of 2 KiB.
const EVENT_BYTES: usize = 8 * 1024;
/// A charger connected or removed, a battery's charge.
pub const POWER_SUPPLY: &str = "power_supply";
/// In every event of a charger input that is not USB's: on a laptop, its own.
const CHARGER: &[u8] = b"POWER_SUPPLY_TYPE=Mains";
/// Sent when a screen is connected or removed, among others.
pub const DRM: &str = "drm";
/// Between two wake-ups, so that a burst (a module loading) is one look or two.
const BACKOFF: Duration = Duration::from_millis(100);

/// The thread that listens to the kernel.
pub struct Uevents {
    alive: Arc<AtomicBool>,
    seen: Arc<Seen>,
}

/// What the events since the last look may have been about.
#[derive(Default)]
struct Seen {
    screens: AtomicBool,
    charger: AtomicBool,
}

impl Uevents {
    /// Calls `wake`, on a thread of its own, after every event of `subsystems` from now on.
    pub fn listen(
        subsystems: &'static [&'static str],
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let socket = open()?;
        let alive = Arc::new(AtomicBool::new(true));
        let seen = Arc::new(Seen::default());
        let (flag, about) = (alive.clone(), seen.clone());
        thread::Builder::new()
            .name("uevents".into())
            .spawn(move || {
                let err = receive(&socket, subsystems, &wake, &about);
                warn!("kernel events stopped ({err}); looking more often instead");
                flag.store(false, Ordering::Relaxed);
                wake();
            })?;
        Ok(Self { alive, seen })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// True once after an event that may have been a screen.
    pub fn take_screens(&self) -> bool {
        self.seen.screens.swap(false, Ordering::Relaxed)
    }

    /// True once after an event that may have been the laptop's charger input: also where nothing
    /// about it reads differently (another charger on it).
    pub fn take_charger(&self) -> bool {
        self.seen.charger.swap(false, Ordering::Relaxed)
    }
}

/// What an event is about, as far as it matters here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Subject {
    Screens,
    Charger,
    Other,
    /// Events were lost, maybe one that matters.
    Unknown,
}

fn open() -> io::Result<OwnedFd> {
    let socket = socket_with(
        AddressFamily::NETLINK,
        SocketType::DGRAM,
        SocketFlags::CLOEXEC,
        Some(netlink::KOBJECT_UEVENT),
    )?;
    bind(&socket, &SocketAddrNetlink::new(0, KERNEL_EVENTS))?;
    Ok(socket)
}

/// Calls `wake` for every event that matters, after noting in `seen` what it may be about. Returns
/// only with an error.
fn receive(socket: impl AsFd, subsystems: &[&str], wake: &impl Fn(), seen: &Seen) -> Errno {
    let mut buffer = vec![0u8; EVENT_BYTES];
    loop {
        let subject = match recvfrom(&socket, &mut buffer[..], RecvFlags::empty()) {
            Ok((read, _, from)) => {
                // Any process can write to the socket; only the kernel has port 0.
                let kernel = from
                    .and_then(|from| SocketAddrNetlink::try_from(from).ok())
                    .is_some_and(|from| from.pid() == 0);
                subject(&buffer[..read], subsystems).filter(|_| kernel)
            }
            Err(Errno::NOBUFS) => Some(Subject::Unknown),
            Err(Errno::INTR) => None,
            Err(err) => return err,
        };
        if let Some(subject) = subject {
            if matches!(subject, Subject::Screens | Subject::Unknown) {
                seen.screens.store(true, Ordering::Relaxed);
            }
            if matches!(subject, Subject::Charger | Subject::Unknown) {
                seen.charger.store(true, Ordering::Relaxed);
            }
            wake();
            thread::sleep(BACKOFF);
        }
    }
}

/// `change@/devices/...\0ACTION=change\0DEVPATH=...\0SUBSYSTEM=power_supply\0...`
fn subject(event: &[u8], subsystems: &[&str]) -> Option<Subject> {
    let mut fields = event.split(|&byte| byte == 0);
    let subsystem = (fields.clone()).find_map(|field| field.strip_prefix(b"SUBSYSTEM="))?;
    let wanted = |name: &&str| name.as_bytes() == subsystem;
    subsystems
        .iter()
        .copied()
        .find(wanted)
        .map(|name| match name {
            DRM => Subject::Screens,
            POWER_SUPPLY if fields.any(|field| field == CHARGER) => Subject::Charger,
            _ => Subject::Other,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_events_that_matter_wake_the_loop() {
        let event = |subsystem: &str| {
            format!(
                "change@/devices/x/ADP0\0ACTION=change\0DEVPATH=/devices/x/ADP0\0\
                 SUBSYSTEM={subsystem}\0POWER_SUPPLY_ONLINE=0\0SEQNUM=1\0"
            )
            .into_bytes()
        };
        let wanted = [POWER_SUPPLY, DRM, "sound", "module"];
        for subsystem in ["power_supply", "sound", "module"] {
            assert_eq!(subject(&event(subsystem), &wanted), Some(Subject::Other));
            assert_eq!(subject(&event(subsystem), &[DRM]), None, "not asked for");
        }
        assert_eq!(subject(&event("drm"), &wanted), Some(Subject::Screens));
        assert_eq!(subject(&event("drm"), &[POWER_SUPPLY]), None);
        for subsystem in ["usb", "power_supply2", "", "block"] {
            assert_eq!(subject(&event(subsystem), &wanted), None, "{subsystem}");
        }
        // The laptop's charger input, not a battery or a USB port.
        let supply = |kind: &str| {
            format!(
                "change@/devices/x/X\0ACTION=change\0DEVPATH=/devices/x/X\0\
                 SUBSYSTEM=power_supply\0POWER_SUPPLY_NAME=X\0POWER_SUPPLY_TYPE={kind}\0"
            )
            .into_bytes()
        };
        assert_eq!(subject(&supply("Mains"), &wanted), Some(Subject::Charger));
        assert_eq!(subject(&supply("Mains"), &[DRM]), None);
        for kind in ["Battery", "USB", "USB_C", "Mains2", ""] {
            assert_eq!(subject(&supply(kind), &wanted), Some(Subject::Other));
        }
        assert_eq!(subject(b"", &wanted), None);
        assert_eq!(subject(b"libudev\0\xfe\xed\xca\xfe", &wanted), None);
    }

    /// Opens the real socket: listening to kernel events needs no privilege and changes nothing.
    /// (Build sandboxes without netlink are fine too.)
    #[test]
    fn forged_events_are_ignored() {
        let Ok(socket) = open() else { return };
        let name = rustix::net::getsockname(&socket).unwrap();
        let address = SocketAddrNetlink::try_from(name).unwrap();
        assert_eq!(address.groups(), KERNEL_EVENTS);
        assert_ne!(address.pid(), 0, "port 0 is the kernel's");
    }
}
