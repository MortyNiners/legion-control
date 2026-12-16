//! The dedicated NVIDIA GPU, through NVML, without ever keeping it awake. The battery's life depends
//! on its sleep, and every NVML call wakes it or starts its idle time over:
//!
//! * It is asked only while its PCI runtime status is `active` (looked up again right before), and
//!   not while Hybrid-Auto keeps programs off it. Reading the status and the other files used here
//!   does not touch the GPU.
//! * Nor while no program has it open: then it has nothing to do and is about to fall asleep, and a
//!   reading would have to start it up and would see the load of that.
//! * After [`IDLE_READINGS`] readings without work it is left alone for [`REST`], longer than the
//!   driver needs to put it to sleep. If something else still keeps it awake then, it gets one
//!   reading and the next rest. One that cannot sleep anyway is asked every time.
//! * Every reading is an NVML session of its own, so no device file stays open in between.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_uint, c_ulonglong, c_void},
    fs,
    path::Path,
    time::{Duration, Instant},
};

use legion_control_core::{DgpuPower, GpuAutoState, PowerSource, paths, read::Sysfs};

use super::{
    super::metrics::{read, read_num},
    Usage,
    readers::dirs,
};

const IDLE_READINGS: u32 = 3;
const REST: Duration = Duration::from_secs(30);
/// Less load than this is no work.
const BUSY_PCT: f64 = 5.0;

/// The dedicated GPU as far as it may be read now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dgpu {
    /// Powered off (iGPU only).
    Off,
    /// Reading it would wake it.
    Asleep,
    /// Awake, but Hybrid-Auto keeps new programs off it on battery, this one too.
    Locked,
    /// Awake, but its driver gives no readings.
    Unreadable,
    /// Whether it is awake cannot be told, so it is not asked.
    Unknown,
    Awake {
        reading: DgpuReading,
        /// So it is read only while it works.
        can_sleep: bool,
    },
    /// Awake without work, and not read for a while so that it can go to sleep. These are the last
    /// values, if there are any.
    Idle(DgpuReading),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DgpuReading {
    pub load_pct: Option<f64>,
    pub core_mhz: Option<u32>,
    pub memory_mhz: Option<u32>,
    pub memory: Option<Usage>,
    pub power_w: Option<f64>,
    /// The limit that applies now (cTGP and Dynamic Boost move it).
    pub power_limit_w: Option<f64>,
    pub temp_c: Option<f64>,
    /// The temperature the driver slows down to keep.
    pub temp_limit_c: Option<f64>,
    pub held_back: HeldBack,
}

/// What keeps the clocks down while the GPU works.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeldBack {
    pub by_power: bool,
    pub by_temperature: bool,
}

/// When an awake GPU may be asked.
#[derive(Debug, Default)]
struct Pace {
    /// Readings without work in a row.
    idle: u32,
    rest_until: Option<Instant>,
}

impl Pace {
    fn may_ask(&self, now: Instant) -> bool {
        self.rest_until.is_none_or(|until| now >= until)
    }

    fn asked(&mut self, now: Instant, busy: bool) {
        self.idle = if busy { 0 } else { self.idle + 1 };
        self.rest_until = (self.idle >= IDLE_READINGS).then(|| now + REST);
    }
}

/// Asks the GPU at a PCI address, in a session of its own.
type Ask = Box<dyn FnMut(&str) -> Option<DgpuReading>>;

/// Lives as long as the thread: closing and opening the tile must not start the readings over.
pub struct DgpuReader {
    sysfs: Sysfs,
    ask: Ask,
    pace: Pace,
    last: Option<DgpuReading>,
    /// The result of the last look.
    told: Option<Dgpu>,
    /// `runtime_suspended_time` at the last look: it grows when the GPU slept, also in between.
    slept_ms: Option<u64>,
}

impl DgpuReader {
    pub fn new(sysfs: Sysfs) -> Self {
        // A fake tree says nothing about the real GPU, which may be asleep.
        let live = sysfs.is_live();
        let mut library = None;
        let gpu = sysfs.clone();
        let ask = move |bus_id: &str| {
            if !live {
                return None;
            }
            let library = library.get_or_insert_with(Library::open).as_ref()?;
            // Loading it took a moment.
            (gpu.dgpu_power() == DgpuPower::Active).then(|| library.read(bus_id))?
        };
        Self::with(sysfs, Box::new(ask))
    }

    fn with(sysfs: Sysfs, ask: Ask) -> Self {
        Self {
            sysfs,
            ask,
            pace: Pace::default(),
            last: None,
            told: None,
            slept_ms: None,
        }
    }

    pub fn read(&mut self) -> Option<Dgpu> {
        self.read_at(Instant::now())
    }

    fn read_at(&mut self, now: Instant) -> Option<Dgpu> {
        self.told = self.look(now);
        self.told
    }

    fn look(&mut self, now: Instant) -> Option<Dgpu> {
        let power = self.sysfs.dgpu_power();
        let Some(dev) = self.sysfs.dgpu_device() else {
            return (power == DgpuPower::Off).then_some(Dgpu::Off);
        };
        let slept_ms = read_num(dev.join("power/runtime_suspended_time"));
        if slept_ms != self.slept_ms || power == DgpuPower::Suspended {
            self.slept_ms = slept_ms;
            self.pace = Pace::default();
            self.last = None;
        }
        match power {
            DgpuPower::Off => return Some(Dgpu::Off),
            DgpuPower::Suspended => return Some(Dgpu::Asleep),
            DgpuPower::Unknown => return Some(self.in_between(&dev)),
            DgpuPower::Active => {}
        }
        if driver(&dev).as_deref() != Some("nvidia") {
            return Some(Dgpu::Unreadable);
        }
        if self.locked() {
            return Some(Dgpu::Locked);
        }
        let can_sleep = can_sleep(&dev);
        if can_sleep {
            if !self.pace.may_ask(now) {
                return Some(self.last.map_or(Dgpu::Unreadable, Dgpu::Idle));
            }
            if !self.is_open() {
                return Some(Dgpu::Idle(self.last.unwrap_or_default()));
            }
        }
        let bus_id = dev.file_name()?.to_str()?;
        if self.sysfs.dgpu_power() != DgpuPower::Active {
            return Some(self.in_between(&dev));
        }
        self.last = (self.ask)(bus_id);
        let load = self.last.and_then(|r| r.load_pct);
        // One that does not answer counts as idle: asking on would keep it awake as well.
        self.pace.asked(now, load.is_some_and(|l| l >= BUSY_PCT));
        let awake = |reading| Dgpu::Awake { reading, can_sleep };
        Some(self.last.map_or(Dgpu::Unreadable, awake))
    }

    /// While it falls asleep or wakes up, which takes a moment: what was told last.
    fn in_between(&self, dev: &Path) -> Dgpu {
        let status = read(dev.join("power/runtime_status")).unwrap_or_default();
        match self.told {
            _ if ["", "error", "unsupported"].contains(&&*status) => Dgpu::Unknown,
            Some(Dgpu::Awake { reading, .. }) => Dgpu::Idle(reading),
            told => told.unwrap_or(Dgpu::Unknown),
        }
    }

    /// Some program has a device file of the driver open: its module is in use by more than the
    /// modules on top of it.
    fn is_open(&self) -> bool {
        let module = self.sysfs.path(paths::SYS_MODULE).join("nvidia");
        let users = read_num::<usize>(module.join("refcnt"));
        users.is_none_or(|users| users > dirs(&module.join("holders")).len())
    }

    /// Hybrid-Auto refuses the GPU to new programs, or is about to: on battery, unless its lock
    /// failed.
    fn locked(&self) -> bool {
        self.sysfs
            .gpu_auto_status()
            .is_some_and(|status| match status.state {
                GpuAutoState::Failed => false,
                GpuAutoState::PluggedIn => self.sysfs.power_source() == Some(PowerSource::Battery),
                _ => true,
            })
    }
}

fn driver(dev: &Path) -> Option<String> {
    let link = fs::read_link(dev.join("driver")).ok()?;
    Some(link.file_name()?.to_string_lossy().into_owned())
}

/// False while runtime PM is off or the GPU has a screen on. Only what the kernel has cached:
/// `enabled`, not `status`.
fn can_sleep(dev: &Path) -> bool {
    read(dev.join("power/control")).as_deref() == Some("auto") && !has_screen(dev)
}

/// A screen is on one of the GPU's outputs, which keeps it awake. Reads the cached `enabled` of its
/// DRM connectors, never `status`, which may make the driver probe them.
pub fn has_screen(dev: &Path) -> bool {
    dirs(&dev.join("drm"))
        .iter()
        .flat_map(|card| dirs(card))
        .any(|connector| read(connector.join("enabled")).as_deref() == Some("enabled"))
}

// ---- NVML (public API, nvml.h) ----

const NVML_SUCCESS: c_int = 0;
/// `nvmlClockType_t`.
const CLOCK_GRAPHICS: c_int = 0;
const CLOCK_MEM: c_int = 2;
/// `nvmlTemperatureSensors_t`.
const TEMPERATURE_GPU: c_int = 0;
/// `nvmlTemperatureThresholds_t`: the targets in force (the user's or the vendor's, and the
/// platform's, which is Custom mode's limit), and the highest temperature to work at.
const THRESHOLD_ACOUSTIC_CURR: c_int = 5;
const THRESHOLD_GPS_CURR: c_int = 7;
const THRESHOLD_GPU_MAX: c_int = 3;
/// `nvmlClocksEventReasons*`.
const REASON_SW_POWER_CAP: u64 = 0x04;
const REASON_SW_THERMAL: u64 = 0x20;
const REASON_HW_THERMAL: u64 = 0x40;
const REASON_HW_POWER_BRAKE: u64 = 0x80;

/// `nvmlUtilization_t`, in percent.
#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: c_uint,
    memory: c_uint,
}

/// `nvmlMemory_v2_t`, in bytes; unlike the first version it does not count what the driver reserves
/// as used.
#[repr(C)]
#[derive(Default)]
struct Memory {
    version: c_uint,
    total: c_ulonglong,
    reserved: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

/// `nvmlMemory_v2`: size | version << 24.
const MEMORY_V2: c_uint = size_of::<Memory>() as c_uint | (2 << 24);

/// `nvmlDevice_t`: an opaque handle, valid inside one session.
type Device = *mut c_void;

/// `libnvidia-ml.so.1`. Loading it does not touch the GPU.
struct Library(*mut c_void);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: from a successful dlopen, closed once; no session outlives its library.
        unsafe { libc::dlclose(self.0) };
    }
}

impl Library {
    fn open() -> Option<Self> {
        // SAFETY: a constant soname from the system's library path.
        let handle = unsafe {
            libc::dlopen(
                c"libnvidia-ml.so.1".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            )
        };
        if handle.is_null() {
            tracing::info!("GPU details: libnvidia-ml.so.1 cannot be loaded");
            return None;
        }
        Some(Self(handle))
    }

    /// The address of `name`, as the function pointer type `F`.
    ///
    /// # Safety
    /// `F` must be the `unsafe extern "C" fn` type nvml.h declares for `name`.
    unsafe fn symbol<F: Copy>(&self, name: &CStr) -> Option<F> {
        const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
        // SAFETY: a valid handle and a NUL-terminated name.
        let address = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        // SAFETY: not NULL, and the caller vouches for the type.
        (!address.is_null()).then(|| unsafe { std::mem::transmute_copy(&address) })
    }

    /// One reading, with a session around it. The GPU must be awake.
    fn read(&self, bus_id: &str) -> Option<DgpuReading> {
        let session = Session::open(self, bus_id)?;
        // SAFETY (every getter below): the types nvml.h declares for these names.
        let used = unsafe { session.get(c"nvmlDeviceGetUtilizationRates", Utilization::default()) };
        let load_pct = used.map(|u| f64::from(u.gpu));
        let empty = Memory {
            version: MEMORY_V2,
            ..Memory::default()
        };
        let memory = unsafe { session.get(c"nvmlDeviceGetMemoryInfo_v2", empty) };
        let watts = |name| {
            let milliwatts: Option<c_uint> = unsafe { session.get(name, 0) };
            milliwatts.map(|mw| f64::from(mw) / 1000.0)
        };
        let clock = |which| unsafe { session.get_of(c"nvmlDeviceGetClockInfo", which) };
        let temperature = |name, which| {
            let celsius = unsafe { session.get_of(name, which) };
            celsius.filter(|c| *c > 0).map(f64::from)
        };
        let threshold = |which| temperature(c"nvmlDeviceGetTemperatureThreshold", which);
        // The name since driver 535, and the one before.
        let reasons: Option<c_ulonglong> = [
            c"nvmlDeviceGetCurrentClocksEventReasons",
            c"nvmlDeviceGetCurrentClocksThrottleReasons",
        ]
        .into_iter()
        .find_map(|name| unsafe { session.get(name, 0) });
        Some(DgpuReading {
            load_pct,
            core_mhz: clock(CLOCK_GRAPHICS),
            memory_mhz: clock(CLOCK_MEM),
            memory: memory.map(|m| Usage {
                used: m.used,
                total: m.total,
            }),
            power_w: watts(c"nvmlDeviceGetPowerUsage"),
            power_limit_w: watts(c"nvmlDeviceGetEnforcedPowerLimit"),
            temp_c: temperature(c"nvmlDeviceGetTemperature", TEMPERATURE_GPU),
            temp_limit_c: [THRESHOLD_ACOUSTIC_CURR, THRESHOLD_GPS_CURR]
                .into_iter()
                .filter_map(threshold)
                .reduce(f64::min)
                .or_else(|| threshold(THRESHOLD_GPU_MAX)),
            held_back: held_back(reasons.unwrap_or(0), load_pct),
        })
    }
}

/// Only while it works: what limits an idle GPU holds nothing back.
fn held_back(reasons: u64, load_pct: Option<f64>) -> HeldBack {
    let works = load_pct.is_some_and(|l| l >= BUSY_PCT);
    let any = |bits| works && reasons & bits != 0;
    HeldBack {
        by_power: any(REASON_SW_POWER_CAP | REASON_HW_POWER_BRAKE),
        by_temperature: any(REASON_SW_THERMAL | REASON_HW_THERMAL),
    }
}

/// An NVML session with the one GPU. Closed when dropped, and with it every device file.
struct Session<'a> {
    library: &'a Library,
    device: Device,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // SAFETY: the nvml.h type; called once per successful nvmlInit_v2.
        unsafe {
            if let Some(shutdown) = self
                .library
                .symbol::<unsafe extern "C" fn() -> c_int>(c"nvmlShutdown")
            {
                shutdown();
            }
        }
    }
}

impl<'a> Session<'a> {
    fn open(library: &'a Library, bus_id: &str) -> Option<Self> {
        let bus_id = CString::new(bus_id).ok()?;
        // SAFETY: the nvml.h types of these names; `bus_id` outlives the call and `device` is a
        // valid out pointer. `session` exists once nvmlInit_v2 succeeded, so every way out of here
        // closes it again.
        unsafe {
            let init: unsafe extern "C" fn() -> c_int = library.symbol(c"nvmlInit_v2")?;
            let by_bus_id: unsafe extern "C" fn(*const c_char, *mut Device) -> c_int =
                library.symbol(c"nvmlDeviceGetHandleByPciBusId_v2")?;
            let code = init();
            if code != NVML_SUCCESS {
                tracing::debug!("GPU details: nvmlInit_v2 failed ({code})");
                return None;
            }
            let mut session = Self {
                library,
                device: std::ptr::null_mut(),
            };
            let code = by_bus_id(bus_id.as_ptr(), &mut session.device);
            if code != NVML_SUCCESS {
                tracing::debug!("GPU details: no NVML device ({code})");
                return None;
            }
            Some(session)
        }
    }

    /// Calls a getter that takes the device and fills `value`. `None` when this GPU or driver does
    /// not have it.
    ///
    /// # Safety
    /// nvml.h must declare `name` as `nvmlReturn_t name(nvmlDevice_t, T *)`.
    unsafe fn get<T>(&self, name: &CStr, mut value: T) -> Option<T> {
        // SAFETY: the caller's type, the open session's device and a valid out pointer.
        let code = unsafe {
            let get: unsafe extern "C" fn(Device, *mut T) -> c_int = self.library.symbol(name)?;
            get(self.device, &mut value)
        };
        (code == NVML_SUCCESS).then_some(value)
    }

    /// The same for getters that take an enum value and fill an unsigned int.
    ///
    /// # Safety
    /// nvml.h must declare `name` as `nvmlReturn_t name(nvmlDevice_t, <enum>, unsigned int *)`.
    unsafe fn get_of(&self, name: &CStr, which: c_int) -> Option<u32> {
        let mut value: c_uint = 0;
        // SAFETY: as in `get`.
        let code = unsafe {
            let get: unsafe extern "C" fn(Device, c_int, *mut c_uint) -> c_int =
                self.library.symbol(name)?;
            get(self.device, which, &mut value)
        };
        (code == NVML_SUCCESS).then_some(value)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, path::PathBuf, rc::Rc};

    use super::*;

    /// A laptop on paper: the dGPU's files, and a GPU that counts how often it is asked.
    struct Laptop {
        dir: PathBuf,
        sysfs: Sysfs,
        load: Rc<RefCell<Option<f64>>>,
        asked: Rc<RefCell<u32>>,
        start: Instant,
    }

    impl Laptop {
        fn new(name: &str) -> (Self, DgpuReader) {
            let dir = std::env::temp_dir()
                .join(format!("legion-control-dgpu-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let sysfs = Sysfs::new(&dir);
            let dev = sysfs.path(paths::DGPU_PCI);
            fs::create_dir_all(&dev).unwrap();
            std::os::unix::fs::symlink("/sys/bus/pci/drivers/nvidia", dev.join("driver")).unwrap();
            let laptop = Self {
                dir,
                sysfs: sysfs.clone(),
                load: Rc::new(RefCell::new(Some(0.0))),
                asked: Rc::default(),
                start: Instant::now(),
            };
            laptop.put("vendor", "0x10de");
            laptop.put("class", "0x030000");
            laptop.put("power/control", "auto");
            laptop.put("power/runtime_suspended_time", "1000");
            laptop.put("power/runtime_status", "active");
            let (load, asked) = (laptop.load.clone(), laptop.asked.clone());
            let ask = move |bus_id: &str| {
                assert_eq!(bus_id, "0000:01:00.0");
                *asked.borrow_mut() += 1;
                load.borrow().map(|l| DgpuReading {
                    load_pct: Some(l),
                    ..DgpuReading::default()
                })
            };
            (laptop, DgpuReader::with(sysfs, Box::new(ask)))
        }

        fn put(&self, attr: &str, value: &str) {
            let path = self.sysfs.path(paths::DGPU_PCI).join(attr);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, value).unwrap();
        }

        fn put_path(&self, path: &str, value: &str) {
            let path = self.sysfs.path(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, value).unwrap();
        }

        /// Looks once per second from `from` to `to`; the readings taken.
        fn look(&self, gpu: &mut DgpuReader, from: u64, to: u64) -> u32 {
            let before = *self.asked.borrow();
            for s in from..to {
                gpu.read_at(self.start + Duration::from_secs(s));
            }
            *self.asked.borrow() - before
        }

        fn at(&self, gpu: &mut DgpuReader, s: u64) -> Option<Dgpu> {
            gpu.read_at(self.start + Duration::from_secs(s))
        }
    }

    impl Drop for Laptop {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn with_load(load: f64) -> DgpuReading {
        DgpuReading {
            load_pct: Some(load),
            ..DgpuReading::default()
        }
    }

    /// Read just now, and free to sleep.
    fn awake(load: f64) -> Dgpu {
        Dgpu::Awake {
            reading: with_load(load),
            can_sleep: true,
        }
    }

    #[test]
    fn a_sleeping_gpu_is_never_asked() {
        let (laptop, mut gpu) = Laptop::new("asleep");
        laptop.put("power/runtime_status", "suspended");
        assert_eq!(laptop.look(&mut gpu, 0, 600), 0);
        assert_eq!(laptop.at(&mut gpu, 600), Some(Dgpu::Asleep));
        for (status, told) in [
            ("resuming", Dgpu::Asleep),
            ("suspending", Dgpu::Asleep),
            ("error", Dgpu::Unknown),
            ("", Dgpu::Unknown),
        ] {
            laptop.put("power/runtime_status", status);
            assert_eq!(laptop.look(&mut gpu, 600, 700), 0, "{status}");
            assert_eq!(laptop.at(&mut gpu, 700), Some(told), "{status}");
        }
        // Without a driver and power: iGPU only.
        fs::remove_file(laptop.sysfs.path(paths::DGPU_PCI).join("driver")).unwrap();
        laptop.put("power_state", "D3cold");
        assert_eq!(laptop.at(&mut gpu, 701), Some(Dgpu::Off));
        // Awake with a driver that NVML does not know.
        laptop.put("power_state", "D0");
        laptop.put("power/runtime_status", "active");
        assert_eq!(laptop.at(&mut gpu, 702), Some(Dgpu::Unreadable));
        assert_eq!(*laptop.asked.borrow(), 0);
    }

    #[test]
    fn a_change_of_state_keeps_what_was_told() {
        let (laptop, mut gpu) = Laptop::new("change");
        laptop.put("power/runtime_status", "resuming");
        assert_eq!(
            laptop.at(&mut gpu, 0),
            Some(Dgpu::Unknown),
            "the first look"
        );
        laptop.put("power/runtime_status", "active");
        *laptop.load.borrow_mut() = Some(30.0);
        assert_eq!(laptop.at(&mut gpu, 1), Some(awake(30.0)));
        laptop.put("power/runtime_status", "suspending");
        for s in 2..4 {
            let values = Some(Dgpu::Idle(with_load(30.0)));
            assert_eq!(laptop.at(&mut gpu, s), values, "not read any more");
        }
        laptop.put("power/runtime_status", "suspended");
        assert_eq!(laptop.at(&mut gpu, 4), Some(Dgpu::Asleep));
        laptop.put("power/runtime_status", "resuming");
        laptop.put("power/runtime_suspended_time", "2000");
        assert_eq!(laptop.at(&mut gpu, 5), Some(Dgpu::Asleep));
        assert_eq!(*laptop.asked.borrow(), 1);
        // No device, no section.
        fs::remove_dir_all(laptop.sysfs.path(paths::DGPU_PCI)).unwrap();
        assert_eq!(laptop.at(&mut gpu, 6), None);
    }

    #[test]
    fn an_idle_gpu_gets_the_time_to_fall_asleep() {
        let (laptop, mut gpu) = Laptop::new("idle");
        assert_eq!(laptop.at(&mut gpu, 0), Some(awake(0.0)));
        // Three readings in all, then none for the whole rest.
        let rest = REST.as_secs();
        assert_eq!(laptop.look(&mut gpu, 1, 2 + rest), 2);
        assert_eq!(
            laptop.at(&mut gpu, 1 + rest),
            Some(Dgpu::Idle(with_load(0.0)))
        );
        // Something else keeps it awake: one reading per rest.
        assert_eq!(laptop.look(&mut gpu, 2 + rest, 2 + 11 * rest), 10);

        // It slept between two looks, so somebody woke it: worth a look again.
        laptop.put("power/runtime_suspended_time", "2000");
        let t = 2 + 11 * rest;
        assert_eq!(laptop.look(&mut gpu, t, t + rest), 3);

        // Work: every look, also when it pauses for a moment.
        *laptop.load.borrow_mut() = Some(97.0);
        let t = t + 2 * rest;
        assert_eq!(laptop.look(&mut gpu, t, t + 100), 100);
        *laptop.load.borrow_mut() = Some(0.0);
        assert_eq!(laptop.look(&mut gpu, t + 100, t + 102), 2);
        *laptop.load.borrow_mut() = Some(50.0);
        assert_eq!(laptop.look(&mut gpu, t + 102, t + 200), 98);

        // No answer is no reason to go on asking.
        *laptop.load.borrow_mut() = None;
        assert_eq!(laptop.look(&mut gpu, t + 200, t + 200 + rest), 3);
        assert_eq!(laptop.at(&mut gpu, t + 201 + rest), Some(Dgpu::Unreadable));
    }

    #[test]
    fn one_that_cannot_sleep_is_asked_every_time() {
        let (laptop, mut gpu) = Laptop::new("screen");
        laptop.put("drm/card2/card2-HDMI-A-1/enabled", "disabled");
        assert_eq!(laptop.look(&mut gpu, 0, 20), 3);
        laptop.put("drm/card2/card2-HDMI-A-1/enabled", "enabled");
        assert_eq!(laptop.look(&mut gpu, 20, 40), 20);
        let reading = with_load(0.0);
        let always = Dgpu::Awake {
            reading,
            can_sleep: false,
        };
        assert_eq!(laptop.at(&mut gpu, 39), Some(always));
        laptop.put("drm/card2/card2-HDMI-A-1/enabled", "disabled");
        assert_eq!(laptop.look(&mut gpu, 40, 60), 0);
        laptop.put("power/control", "on");
        assert_eq!(laptop.look(&mut gpu, 60, 80), 20);
    }

    #[test]
    fn one_that_nobody_has_open_is_left_to_fall_asleep() {
        let (laptop, mut gpu) = Laptop::new("open");
        let module = format!("{}/nvidia", paths::SYS_MODULE);
        for holder in ["nvidia_modeset", "nvidia_uvm"] {
            laptop.put_path(&format!("{module}/holders/{holder}/refcnt"), "0");
        }
        laptop.put_path(&format!("{module}/refcnt"), "2");
        assert_eq!(laptop.look(&mut gpu, 0, 20), 0);
        let nothing = DgpuReading::default();
        assert_eq!(laptop.at(&mut gpu, 20), Some(Dgpu::Idle(nothing)));
        laptop.put_path(&format!("{module}/refcnt"), "5");
        assert_eq!(laptop.look(&mut gpu, 21, 40), 3);
    }

    #[test]
    fn hybrid_auto_on_battery_keeps_this_app_off_too() {
        let (laptop, mut gpu) = Laptop::new("locked");
        *laptop.load.borrow_mut() = Some(50.0);
        let state = |state: &str| {
            let status = format!(
                r#"{{"version":1,"state":"{state}","reason":null,"holders":[],"awake_ms":0}}"#
            );
            laptop.put_path(paths::GPU_AUTO_STATUS, &status);
        };
        let mains = format!("{}/ADP0", paths::POWER_SUPPLIES);
        laptop.put_path(&format!("{mains}/type"), "Mains");
        laptop.put_path(&format!("{mains}/online"), "1");
        state("plugged-in");
        assert_eq!(laptop.look(&mut gpu, 0, 5), 5);
        // Just unplugged: the service has not said so yet.
        laptop.put_path(&format!("{mains}/online"), "0");
        assert_eq!(laptop.look(&mut gpu, 5, 10), 0);
        for locked in ["waiting", "settling", "asleep", "in-use"] {
            state(locked);
            assert_eq!(laptop.look(&mut gpu, 10, 15), 0, "{locked}");
            assert_eq!(laptop.at(&mut gpu, 15), Some(Dgpu::Locked));
        }
        // Nothing is locked: plain Hybrid.
        state("failed");
        assert_eq!(laptop.look(&mut gpu, 15, 20), 5);
    }

    #[test]
    fn a_fake_tree_never_reaches_the_real_gpu() {
        let (laptop, _) = Laptop::new("fake");
        let mut gpu = DgpuReader::new(laptop.sysfs.clone());
        assert_eq!(gpu.read(), Some(Dgpu::Unreadable));
    }

    /// Reads the real GPU once per second like an open tile, until it sleeps (two minutes at most).
    /// Only looks if it sleeps already.
    #[test]
    #[ignore = "reads this laptop's GPU if it is awake"]
    fn live_pace() {
        let sysfs = Sysfs::default();
        let mut gpu = DgpuReader::new(sysfs.clone());
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(120) {
            let before = Instant::now();
            let now = gpu.read();
            println!("{:?} in {:?}: {now:?}", start.elapsed(), before.elapsed());
            if now == Some(Dgpu::Asleep) {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    #[test]
    fn what_holds_the_clocks_back() {
        let held = |reasons, load| {
            let held = held_back(reasons, Some(load));
            (held.by_power, held.by_temperature)
        };
        assert_eq!(held(0x04, 98.0), (true, false));
        assert_eq!(held(0x80, 98.0), (true, false));
        assert_eq!(held(0x20, 98.0), (false, true));
        assert_eq!(held(0x44, 98.0), (true, true));
        // Idle, or clocks set by an application: nothing is in the way.
        assert_eq!(held(0x05, 0.0), (false, false));
        assert_eq!(held(0x03, 98.0), (false, false));
        assert_eq!(held_back(0x04, None), HeldBack::default());
    }

    #[test]
    fn structs_match_nvml_h() {
        assert_eq!(size_of::<Utilization>(), 8);
        assert_eq!(size_of::<Memory>(), 40);
        assert_eq!(MEMORY_V2, 0x0200_0028);
    }
}
