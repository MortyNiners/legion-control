//! The few evdev and uinput calls the macro engine needs (`linux/input.h`, `linux/uinput.h`),
//! through `libc` directly. Only the engine thread uses these; tests never open a device.

use std::{
    fs::{File, OpenOptions},
    io,
    mem::size_of,
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
};

use super::model::{KP_CODES, playable};

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;
pub const EV_MSC: u16 = 0x04;
pub const EV_LED: u16 = 0x11;
pub const SYN_REPORT: u16 = 0;
pub const MSC_SCAN: u16 = 4;
pub const LED_NUML: u16 = 0;
pub const LED_CAPSL: u16 = 1;
pub const LED_SCROLLL: u16 = 2;
const KEY_MAX: usize = 0x2ff;
const REL_MAX: usize = 0x0f;
const ABS_MAX: usize = 0x3f;
const REL_X: usize = 0x00;
const REL_Y: usize = 0x01;
const ABS_X: usize = 0x00;
const ABS_Y: usize = 0x01;
const ABS_MT_POSITION_X: usize = 0x35;
const BTN_LEFT: usize = 0x110;
const BTN_TOUCH: usize = 0x14a;
const LED_MAX: usize = 0x0f;
const BUS_VIRTUAL: u16 = 0x06;

/// Name prefix of our own virtual keyboards, which the engine never opens.
pub const OWN_PREFIX: &str = "Legion Control";

const IOC_NONE: u64 = 0;
const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;

const fn ioc(dir: u64, ty: u8, nr: u8, size: usize) -> libc::Ioctl {
    ((dir << 30) | ((size as u64) << 16) | ((ty as u64) << 8) | nr as u64) as libc::Ioctl
}

const fn eviocgbit(ev: u16, len: usize) -> libc::Ioctl {
    ioc(IOC_READ, b'E', 0x20 + ev as u8, len)
}
const EVIOCGNAME: libc::Ioctl = ioc(IOC_READ, b'E', 0x06, 256);
const EVIOCGKEY: libc::Ioctl = ioc(IOC_READ, b'E', 0x18, KEY_MAX / 8 + 1);
const EVIOCGLED: libc::Ioctl = ioc(IOC_READ, b'E', 0x19, LED_MAX / 8 + 1);
const EVIOCGRAB: libc::Ioctl = ioc(IOC_WRITE, b'E', 0x90, size_of::<libc::c_int>());

const UI_DEV_CREATE: libc::Ioctl = ioc(IOC_NONE, b'U', 1, 0);
const UI_DEV_DESTROY: libc::Ioctl = ioc(IOC_NONE, b'U', 2, 0);
const UI_DEV_SETUP: libc::Ioctl = ioc(IOC_WRITE, b'U', 3, size_of::<libc::uinput_setup>());
const UI_SET_EVBIT: libc::Ioctl = ioc(IOC_WRITE, b'U', 100, size_of::<libc::c_int>());
const UI_SET_KEYBIT: libc::Ioctl = ioc(IOC_WRITE, b'U', 101, size_of::<libc::c_int>());
const UI_SET_MSCBIT: libc::Ioctl = ioc(IOC_WRITE, b'U', 104, size_of::<libc::c_int>());
const UI_SET_LEDBIT: libc::Ioctl = ioc(IOC_WRITE, b'U', 105, size_of::<libc::c_int>());

fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

fn ioctl_buf(fd: RawFd, req: libc::Ioctl, buf: &mut [u8]) -> io::Result<()> {
    // SAFETY: `req` encodes `buf.len()` as its size; the kernel writes at most that many bytes.
    check(unsafe { libc::ioctl(fd, req, buf.as_mut_ptr()) }).map(|_| ())
}

fn ioctl_int(fd: RawFd, req: libc::Ioctl, value: libc::c_int) -> io::Result<()> {
    // SAFETY: these requests take an int argument by value.
    check(unsafe { libc::ioctl(fd, req, value) }).map(|_| ())
}

fn bit(bits: &[u8], n: usize) -> bool {
    bits.get(n / 8).is_some_and(|b| b & (1 << (n % 8)) != 0)
}

/// A keyboard with numpad digits, judged by its capability bits. Grabbing a device that also
/// moves a pointer would freeze the pointer, so those are left alone. Other axes don't matter:
/// the built-in keyboard of the Legion 5 Pro (82RG) announces a horizontal wheel and a volume
/// axis, as many USB keyboards do.
fn is_numpad_keyboard(keys: &[u8], rel: &[u8], abs: &[u8]) -> bool {
    let pointer = bit(rel, REL_X)
        || bit(rel, REL_Y)
        || bit(abs, ABS_X)
        || bit(abs, ABS_Y)
        || bit(abs, ABS_MT_POSITION_X)
        || bit(keys, BTN_LEFT)
        || bit(keys, BTN_TOUCH);
    !pointer && KP_CODES.iter().any(|&c| bit(keys, usize::from(c)))
}

#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

const EVENT_SIZE: usize = size_of::<libc::input_event>();

fn read_events(fd: RawFd) -> io::Result<Vec<Event>> {
    let mut out = Vec::new();
    let mut buf = [0u8; EVENT_SIZE * 64];
    loop {
        // SAFETY: reading into a local buffer of the given length.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return match e.kind() {
                io::ErrorKind::WouldBlock => Ok(out),
                io::ErrorKind::Interrupted => continue,
                _ if out.is_empty() => Err(e),
                _ => Ok(out),
            };
        }
        if n == 0 {
            return if out.is_empty() {
                Err(io::Error::from(io::ErrorKind::UnexpectedEof))
            } else {
                Ok(out)
            };
        }
        for chunk in buf[..n as usize].as_chunks::<EVENT_SIZE>().0 {
            // SAFETY: `input_event` is plain old data and the chunk has its exact size.
            let ev: libc::input_event = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast()) };
            out.push(Event {
                kind: ev.type_,
                code: ev.code,
                value: ev.value,
            });
        }
        if (n as usize) < buf.len() {
            return Ok(out);
        }
    }
}

fn write_event(fd: RawFd, kind: u16, code: u16, value: i32) -> io::Result<()> {
    // SAFETY: all-zero is a valid `input_event` (the kernel stamps the time).
    let mut ev: libc::input_event = unsafe { std::mem::zeroed() };
    ev.type_ = kind;
    ev.code = code;
    ev.value = value;
    // SAFETY: writing one complete event from a local value.
    let n = unsafe { libc::write(fd, (&raw const ev).cast(), EVENT_SIZE) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else if n as usize != EVENT_SIZE {
        Err(io::Error::other("short write"))
    } else {
        Ok(())
    }
}

/// A keyboard event node (`/dev/input/eventN`), opened read-write non-blocking. The grab is
/// released when the value is dropped (and by the kernel when the file closes).
pub struct Keyboard {
    file: File,
    pub path: PathBuf,
    pub name: String,
    grabbed: bool,
}

impl Keyboard {
    /// Opens `path` if it is a keyboard with numpad digits that does not also move a pointer,
    /// and not one of our own virtual devices. `Ok(None)` for other devices.
    pub fn open(path: &Path) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .or_else(|_| {
                // Read-only still works; the NumLock LED can't be mirrored then.
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                    .open(path)
            })?;
        let fd = file.as_raw_fd();
        let mut name = [0u8; 256];
        ioctl_buf(fd, EVIOCGNAME, &mut name)?;
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let name = String::from_utf8_lossy(&name[..end]).into_owned();
        if name.starts_with(OWN_PREFIX) {
            return Ok(None);
        }
        let mut types = [0u8; 4];
        ioctl_buf(fd, eviocgbit(0, types.len()), &mut types)?;
        let mut keys = [0u8; KEY_MAX / 8 + 1];
        let mut rel = [0u8; REL_MAX / 8 + 1];
        let mut abs = [0u8; ABS_MAX / 8 + 1];
        for (kind, bits) in [
            (EV_KEY, &mut keys[..]),
            (EV_REL, &mut rel[..]),
            (EV_ABS, &mut abs[..]),
        ] {
            if bit(&types, usize::from(kind)) {
                ioctl_buf(fd, eviocgbit(kind, bits.len()), bits)?;
            }
        }
        if !is_numpad_keyboard(&keys, &rel, &abs) {
            return Ok(None);
        }
        Ok(Some(Self {
            file,
            path: path.to_owned(),
            name,
            grabbed: false,
        }))
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    pub fn is_grabbed(&self) -> bool {
        self.grabbed
    }

    /// Any key currently held on this keyboard.
    pub fn any_key_down(&self) -> io::Result<bool> {
        let mut keys = [0u8; KEY_MAX / 8 + 1];
        ioctl_buf(self.fd(), EVIOCGKEY, &mut keys)?;
        Ok(keys.iter().any(|&b| b != 0))
    }

    pub fn numlock(&self) -> io::Result<bool> {
        let mut leds = [0u8; LED_MAX / 8 + 1];
        ioctl_buf(self.fd(), EVIOCGLED, &mut leds)?;
        Ok(bit(&leds, usize::from(LED_NUML)))
    }

    pub fn grab(&mut self) -> io::Result<()> {
        ioctl_int(self.fd(), EVIOCGRAB, 1)?;
        self.grabbed = true;
        Ok(())
    }

    pub fn ungrab(&mut self) {
        if self.grabbed {
            let _ = ioctl_int(self.fd(), EVIOCGRAB, 0);
            self.grabbed = false;
        }
    }

    pub fn read(&self) -> io::Result<Vec<Event>> {
        read_events(self.fd())
    }

    /// Sets an LED of the physical keyboard (only the grabbing file may while it is grabbed).
    pub fn set_led(&self, led: u16, on: bool) {
        let _ = write_event(self.fd(), EV_LED, led, i32::from(on))
            .and_then(|_| write_event(self.fd(), EV_SYN, SYN_REPORT, 0));
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        self.ungrab();
    }
}

/// A virtual keyboard created through `/dev/uinput`; destroyed when dropped.
pub struct Uinput {
    file: File,
}

impl Uinput {
    /// `leds`: also announce NumLock / CapsLock / ScrollLock LEDs, so the compositor sends the
    /// lock state to this device (the forwarding keyboard; its LED events are read back).
    pub fn create(name: &str, leds: bool) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        ioctl_int(fd, UI_SET_EVBIT, libc::c_int::from(EV_KEY))?;
        ioctl_int(fd, UI_SET_EVBIT, libc::c_int::from(EV_SYN))?;
        for code in (1..=KEY_MAX as u16).filter(|&c| playable(c)) {
            ioctl_int(fd, UI_SET_KEYBIT, libc::c_int::from(code))?;
        }
        if leds {
            ioctl_int(fd, UI_SET_EVBIT, libc::c_int::from(EV_MSC))?;
            ioctl_int(fd, UI_SET_MSCBIT, libc::c_int::from(MSC_SCAN))?;
            ioctl_int(fd, UI_SET_EVBIT, libc::c_int::from(EV_LED))?;
            for led in [LED_NUML, LED_CAPSL, LED_SCROLLL] {
                ioctl_int(fd, UI_SET_LEDBIT, libc::c_int::from(led))?;
            }
        }
        // SAFETY: all-zero is a valid `uinput_setup`.
        let mut setup: libc::uinput_setup = unsafe { std::mem::zeroed() };
        setup.id.bustype = BUS_VIRTUAL;
        setup.id.version = 1;
        for (dst, src) in setup.name.iter_mut().zip(name.bytes().take(79)) {
            *dst = src as libc::c_char;
        }
        // SAFETY: the request's size is that of `uinput_setup`.
        check(unsafe { libc::ioctl(fd, UI_DEV_SETUP, &raw const setup) })?;
        // SAFETY: no argument.
        check(unsafe { libc::ioctl(fd, UI_DEV_CREATE) })?;
        Ok(Self { file })
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    pub fn emit(&self, kind: u16, code: u16, value: i32) -> io::Result<()> {
        write_event(self.fd(), kind, code, value)
    }

    pub fn key(&self, code: u16, down: bool) -> io::Result<()> {
        self.emit(EV_KEY, code, i32::from(down))?;
        self.emit(EV_SYN, SYN_REPORT, 0)
    }

    /// Events the kernel sends back to the device (LED changes from the compositor).
    pub fn read(&self) -> io::Result<Vec<Event>> {
        read_events(self.fd())
    }
}

impl Drop for Uinput {
    fn drop(&mut self) {
        // SAFETY: no argument; the file closes right after.
        unsafe { libc::ioctl(self.fd(), UI_DEV_DESTROY) };
    }
}

impl super::player::KeySink for Uinput {
    fn key(&self, code: u16, down: bool) -> io::Result<()> {
        Uinput::key(self, code, down)
    }
}

/// `access(2)` check: can this user open `path` for reading (and writing)?
pub fn accessible(path: &Path, write: bool) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mode = if write {
        libc::R_OK | libc::W_OK
    } else {
        libc::R_OK
    };
    // SAFETY: a valid NUL-terminated path.
    unsafe { libc::access(c.as_ptr(), mode) == 0 }
}

/// `/dev/input/event*`, sorted.
pub fn event_nodes() -> Vec<PathBuf> {
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/input")
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("event"))
                })
                .collect()
        })
        .unwrap_or_default();
    nodes.sort();
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        // Values from linux/input.h and linux/uinput.h on x86_64.
        assert_eq!(EVIOCGRAB, 0x4004_4590);
        assert_eq!(EVIOCGKEY, 0x8060_4518);
        assert_eq!(EVIOCGLED, 0x8002_4519);
        assert_eq!(EVIOCGNAME, 0x8100_4506);
        assert_eq!(eviocgbit(0, 4), 0x8004_4520);
        assert_eq!(eviocgbit(EV_KEY, 96), 0x8060_4521);
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(UI_DEV_DESTROY, 0x5502);
        assert_eq!(UI_DEV_SETUP, 0x405c_5503);
        assert_eq!(UI_SET_EVBIT, 0x4004_5564);
        assert_eq!(UI_SET_KEYBIT, 0x4004_5565);
        assert_eq!(UI_SET_LEDBIT, 0x4004_5569);
        assert_eq!(EVENT_SIZE, 24);
    }

    fn bits_of(codes: &[usize], max: usize) -> Vec<u8> {
        let mut b = vec![0u8; max / 8 + 1];
        for c in codes {
            b[c / 8] |= 1 << (c % 8);
        }
        b
    }

    #[test]
    fn keyboards_are_told_from_pointers_by_their_axes() {
        let numpad: Vec<usize> = KP_CODES.iter().map(|&c| usize::from(c)).collect();
        let with = |extra: &[usize]| bits_of(&[&numpad[..], extra].concat(), KEY_MAX);
        let (keys, none) = (with(&[30, 31]), vec![0u8; 8]);
        let rel = |c: &[usize]| bits_of(c, REL_MAX);
        let abs = |c: &[usize]| bits_of(c, ABS_MAX);
        assert!(is_numpad_keyboard(&keys, &none, &none));
        // 82RG built-in keyboard ("ITE Device(8910) Keyboard"): REL_HWHEEL, REL_HWHEEL_HI_RES,
        // ABS_VOLUME and BTN_0, but no pointer.
        assert!(is_numpad_keyboard(
            &with(&[30, 0x100]),
            &rel(&[6, 12]),
            &abs(&[32])
        ));
        // Keyboard and mouse behind one node, a touchpad, a tablet.
        assert!(!is_numpad_keyboard(&keys, &rel(&[REL_X, REL_Y]), &none));
        assert!(!is_numpad_keyboard(&keys, &none, &abs(&[ABS_X, ABS_Y])));
        assert!(!is_numpad_keyboard(
            &keys,
            &none,
            &abs(&[ABS_MT_POSITION_X])
        ));
        assert!(!is_numpad_keyboard(&with(&[BTN_LEFT]), &none, &none));
        assert!(!is_numpad_keyboard(&with(&[BTN_TOUCH]), &none, &none));
        // No numpad.
        assert!(!is_numpad_keyboard(
            &bits_of(&[30, 31], KEY_MAX),
            &none,
            &none
        ));
    }

    /// Read-only, on a real laptop: `cargo test -p legion-control live_keyboards -- --ignored
    /// --nocapture`. Opens the nodes, never grabs or reads keys.
    #[test]
    #[ignore = "reads the machine's input devices"]
    fn live_keyboards() {
        for node in event_nodes() {
            match Keyboard::open(&node) {
                Ok(Some(k)) => println!("{}: {}", node.display(), k.name),
                Ok(None) => println!("{}: not a numpad keyboard", node.display()),
                Err(e) => println!("{}: {e}", node.display()),
            }
        }
    }

    #[test]
    fn bits() {
        let b = [0b0000_0010u8, 0b1000_0000];
        assert!(bit(&b, 1));
        assert!(bit(&b, 15));
        assert!(!bit(&b, 0));
        assert!(!bit(&b, 99));
    }
}
