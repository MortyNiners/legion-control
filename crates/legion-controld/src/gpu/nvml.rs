//! The NVIDIA management library (NVML), for the GPU clock offsets (docs/DESIGN.md 4.2): the
//! firmware only reports the allowed ranges, the offsets themselves go through the NVIDIA
//! driver.
//!
//! Nothing is linked: `libnvidia-ml.so.1` is opened with `dlopen` at start-up and only its
//! symbols are looked up then. `nvmlInit` runs only inside [`Nvml::set_offsets`], and every call
//! closes its session again: NVML initialises every GPU it finds, and an open session would keep
//! the dGPU out of D3cold.
//!
//! The rest of the daemon sees only the [`Nvml`] trait, so the unit tests use a fake and a
//! development daemon on a fake sysfs tree never reaches the real GPU ([`open_for`]).

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::fmt;
use std::sync::Arc;

use legion_control_core::read::Sysfs;
use tracing::{info, warn};

/// Graphics (core) and memory clock offsets in MHz, as NVML takes and reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offsets {
    pub core_mhz: i32,
    pub memory_mhz: i32,
}

impl Offsets {
    pub const ZERO: Self = Self {
        core_mhz: 0,
        memory_mhz: 0,
    };

    pub fn is_zero(self) -> bool {
        self == Self::ZERO
    }
}

impl fmt::Display for Offsets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "core {:+} MHz, memory {:+} MHz",
            self.core_mhz, self.memory_mhz
        )
    }
}

/// What the daemon needs from NVML.
pub trait Nvml: Send + Sync {
    /// Sets the graphics and memory clock offsets (P0) of the GPU at PCI address `bus_id` and
    /// returns what the driver reports afterwards. Opens and closes its own NVML session.
    fn set_offsets(&self, bus_id: &str, offsets: Offsets) -> Result<Offsets, String>;
}

/// The NVML to use with `sysfs`: the real library on the live system; on a fake tree
/// (development mode) a stand-in that only logs, so a development daemon never touches the GPU.
pub fn open_for(sysfs: &Sysfs) -> Result<Arc<dyn Nvml>, String> {
    if sysfs.is_live() {
        Ok(Arc::new(Library::open()?))
    } else {
        Ok(Arc::new(FakeTree))
    }
}

/// Development mode: accepts every offset and reports it back.
struct FakeTree;

impl Nvml for FakeTree {
    fn set_offsets(&self, bus_id: &str, offsets: Offsets) -> Result<Offsets, String> {
        info!(bus_id, %offsets, "fake sysfs tree: GPU clock offsets not sent to any driver");
        Ok(offsets)
    }
}

// ---- The library (public NVML API, nvml.h) ----

const LIBRARY: &CStr = c"libnvidia-ml.so.1";

/// `nvmlReturn_t` values the daemon reacts to.
const NVML_SUCCESS: c_int = 0;
const NVML_ERROR_NOT_SUPPORTED: c_int = 3;
const NVML_ERROR_FUNCTION_NOT_FOUND: c_int = 13;

/// `nvmlClockType_t`.
const NVML_CLOCK_GRAPHICS: c_int = 0;
const NVML_CLOCK_MEM: c_int = 2;
/// `nvmlPstates_t`: the offsets apply to the highest performance state.
const NVML_PSTATE_0: c_int = 0;

/// `nvmlDevice_t`: an opaque handle, valid inside one NVML session.
type Device = *mut c_void;
type PlainFn = unsafe extern "C" fn() -> c_int;
type HandleByBusIdFn = unsafe extern "C" fn(*const c_char, *mut Device) -> c_int;
type ClockOffsetsFn = unsafe extern "C" fn(Device, *mut ClockOffset) -> c_int;
type SetVfOffsetFn = unsafe extern "C" fn(Device, c_int) -> c_int;
type GetVfOffsetFn = unsafe extern "C" fn(Device, *mut c_int) -> c_int;

/// `nvmlClockOffset_v1_t`.
#[repr(C)]
#[derive(Debug, Default)]
struct ClockOffset {
    version: c_uint,
    clock_type: c_int,
    pstate: c_int,
    clock_offset_mhz: c_int,
    min_clock_offset_mhz: c_int,
    max_clock_offset_mhz: c_int,
}

/// `nvmlClockOffset_v1`: `NVML_STRUCT_VERSION(ClockOffset, 1)` = size | version << 24.
const CLOCK_OFFSET_V1: c_uint = size_of::<ClockOffset>() as c_uint | (1 << 24);

impl ClockOffset {
    fn new(clock_type: c_int, mhz: c_int) -> Self {
        Self {
            version: CLOCK_OFFSET_V1,
            clock_type,
            pstate: NVML_PSTATE_0,
            clock_offset_mhz: mhz,
            ..Self::default()
        }
    }
}

/// A failed NVML call.
#[derive(Debug, PartialEq, Eq)]
struct Failure {
    call: &'static str,
    code: c_int,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} ({})",
            self.call,
            error_name(self.code),
            self.code
        )
    }
}

fn check(call: &'static str, code: c_int) -> Result<(), Failure> {
    if code == NVML_SUCCESS {
        Ok(())
    } else {
        Err(Failure { call, code })
    }
}

/// Names of the common `nvmlReturn_t` codes (nvml.h), for the log and the D-Bus error.
fn error_name(code: c_int) -> &'static str {
    match code {
        1 => "NVML not initialised",
        2 => "invalid argument",
        3 => "not supported",
        4 => "no permission",
        6 => "not found",
        9 => "driver not loaded",
        10 => "timeout",
        12 => "library not found",
        13 => "function not found",
        15 => "GPU is lost",
        17 => "operating system error",
        18 => "library and driver versions differ",
        19 => "in use",
        25 => "argument version mismatch",
        27 => "not ready",
        28 => "GPU not found",
        29 => "invalid state",
        _ => "error",
    }
}

/// The dlopen handle; closed when dropped.
struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful dlopen and is closed exactly once. Every
        // function pointer looked up through it lives in the same `Library`, which is being
        // dropped as well.
        unsafe { libc::dlclose(self.0) };
    }
}

impl Handle {
    /// The address of `name`, as the function pointer type `T`.
    ///
    /// # Safety
    /// `T` must be the `unsafe extern "C" fn` type nvml.h declares for `name`.
    unsafe fn symbol<T: Copy>(&self, name: &CStr) -> Option<T> {
        // SAFETY: a valid handle and a NUL-terminated name.
        let address = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        if address.is_null() {
            return None;
        }
        assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
        // SAFETY: the caller guarantees that `T` is the symbol's function pointer type, and
        // function pointers have the size of a data pointer on Linux.
        Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&address) })
    }
}

fn dl_error() -> String {
    // SAFETY: dlerror returns NULL or a NUL-terminated message that stays valid until the next
    // dl* call on this thread; it is copied at once.
    let message = unsafe { libc::dlerror() };
    if message.is_null() {
        return "unknown error".to_owned();
    }
    // SAFETY: see above.
    unsafe { CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned()
}

/// `nvmlDeviceSetClockOffsets` / `nvmlDeviceGetClockOffsets` (driver 555 and newer).
struct ClockOffsetsApi {
    set: ClockOffsetsFn,
    get: ClockOffsetsFn,
}

/// `nvmlDevice{Set,Get}{Gpc,Mem}ClkVfOffset` (older drivers).
struct VfOffsetsApi {
    set_gpc: SetVfOffsetFn,
    get_gpc: GetVfOffsetFn,
    set_mem: SetVfOffsetFn,
    get_mem: GetVfOffsetFn,
}

/// The loaded library.
pub struct Library {
    init: PlainFn,
    shutdown: PlainFn,
    handle_by_bus_id: HandleByBusIdFn,
    clock_offsets: Option<ClockOffsetsApi>,
    vf_offsets: Option<VfOffsetsApi>,
    /// Last field: dropped (dlclose) after nothing can use the pointers above any more.
    _handle: Handle,
}

// SAFETY: the struct holds plain function pointers into a library that stays loaded as long as
// the struct lives. NVML's entry points are thread-safe, and the daemon calls them only with its
// hardware lock held.
unsafe impl Send for Library {}
// SAFETY: as above; nothing is mutated through `&self`.
unsafe impl Sync for Library {}

impl Library {
    /// `dlopen` + symbol lookup. Does not call into NVML (no `nvmlInit`: it would wake the dGPU).
    pub fn open() -> Result<Self, String> {
        // SAFETY: a constant soname; the library comes from the system's library path (the
        // daemon runs as root with a fixed environment, see the systemd unit).
        let raw = unsafe { libc::dlopen(LIBRARY.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if raw.is_null() {
            return Err(format!(
                "cannot load {}: {}",
                LIBRARY.to_string_lossy(),
                dl_error()
            ));
        }
        let handle = Handle(raw);
        let missing = |name: &CStr| {
            format!(
                "{} has no {}",
                LIBRARY.to_string_lossy(),
                name.to_string_lossy()
            )
        };
        // SAFETY (every `symbol` call): the types are the nvml.h prototypes of these names.
        let init = unsafe { handle.symbol::<PlainFn>(c"nvmlInit_v2") }
            .ok_or_else(|| missing(c"nvmlInit_v2"))?;
        let shutdown = unsafe { handle.symbol::<PlainFn>(c"nvmlShutdown") }
            .ok_or_else(|| missing(c"nvmlShutdown"))?;
        let handle_by_bus_id =
            unsafe { handle.symbol::<HandleByBusIdFn>(c"nvmlDeviceGetHandleByPciBusId_v2") }
                .ok_or_else(|| missing(c"nvmlDeviceGetHandleByPciBusId_v2"))?;
        let clock_offsets = ClockOffsetsApi::load(&handle);
        let vf_offsets = VfOffsetsApi::load(&handle);
        if clock_offsets.is_none() && vf_offsets.is_none() {
            return Err(format!(
                "{} has no clock offset functions (NVIDIA driver too old)",
                LIBRARY.to_string_lossy()
            ));
        }
        Ok(Self {
            init,
            shutdown,
            handle_by_bus_id,
            clock_offsets,
            vf_offsets,
            _handle: handle,
        })
    }
}

/// Closes an NVML session when dropped.
struct Session(PlainFn);

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: called once per successful nvmlInit_v2.
        let code = unsafe { (self.0)() };
        if let Err(failure) = check("nvmlShutdown", code) {
            warn!("{failure}");
        }
    }
}

impl Nvml for Library {
    fn set_offsets(&self, bus_id: &str, offsets: Offsets) -> Result<Offsets, String> {
        let bus_id = CString::new(bus_id).map_err(|_| "invalid PCI bus id".to_owned())?;
        // SAFETY: no arguments.
        check("nvmlInit_v2", unsafe { (self.init)() }).map_err(|f| f.to_string())?;
        let _session = Session(self.shutdown);
        let mut device: Device = std::ptr::null_mut();
        // SAFETY: a NUL-terminated string that outlives the call and a valid out pointer.
        let code = unsafe { (self.handle_by_bus_id)(bus_id.as_ptr(), &mut device) };
        check("nvmlDeviceGetHandleByPciBusId_v2", code).map_err(|f| f.to_string())?;

        if let Some(api) = &self.clock_offsets {
            // SAFETY: `device` belongs to the open session.
            match unsafe { api.apply(device, offsets) } {
                Err(failure)
                    if matches!(
                        failure.code,
                        NVML_ERROR_NOT_SUPPORTED | NVML_ERROR_FUNCTION_NOT_FOUND
                    ) && self.vf_offsets.is_some() =>
                {
                    info!("{failure}; using the older VF offset functions");
                }
                result => return result.map_err(|f| f.to_string()),
            }
        }
        match &self.vf_offsets {
            // SAFETY: `device` belongs to the open session.
            Some(api) => unsafe { api.apply(device, offsets) }.map_err(|f| f.to_string()),
            None => Err("no usable clock offset function".to_owned()),
        }
    }
}

impl ClockOffsetsApi {
    fn load(handle: &Handle) -> Option<Self> {
        // SAFETY: the field types are the nvml.h prototypes of these names.
        unsafe {
            Some(Self {
                set: handle.symbol(c"nvmlDeviceSetClockOffsets")?,
                get: handle.symbol(c"nvmlDeviceGetClockOffsets")?,
            })
        }
    }

    /// # Safety
    /// `device` must come from the NVML session that is open.
    unsafe fn apply(&self, device: Device, offsets: Offsets) -> Result<Offsets, Failure> {
        for (clock, mhz) in [
            (NVML_CLOCK_GRAPHICS, offsets.core_mhz),
            (NVML_CLOCK_MEM, offsets.memory_mhz),
        ] {
            let mut info = ClockOffset::new(clock, mhz);
            // SAFETY: a valid device and a versioned nvmlClockOffset_v1_t.
            check("nvmlDeviceSetClockOffsets", unsafe {
                (self.set)(device, &mut info)
            })?;
        }
        let read = |clock| {
            let mut info = ClockOffset::new(clock, 0);
            // SAFETY: as above; the getter fills `clock_offset_mhz` and the range.
            check("nvmlDeviceGetClockOffsets", unsafe {
                (self.get)(device, &mut info)
            })
            .map(|()| info.clock_offset_mhz)
        };
        Ok(Offsets {
            core_mhz: read(NVML_CLOCK_GRAPHICS)?,
            memory_mhz: read(NVML_CLOCK_MEM)?,
        })
    }
}

impl VfOffsetsApi {
    fn load(handle: &Handle) -> Option<Self> {
        // SAFETY: the field types are the nvml.h prototypes of these names.
        unsafe {
            Some(Self {
                set_gpc: handle.symbol(c"nvmlDeviceSetGpcClkVfOffset")?,
                get_gpc: handle.symbol(c"nvmlDeviceGetGpcClkVfOffset")?,
                set_mem: handle.symbol(c"nvmlDeviceSetMemClkVfOffset")?,
                get_mem: handle.symbol(c"nvmlDeviceGetMemClkVfOffset")?,
            })
        }
    }

    /// # Safety
    /// `device` must come from the NVML session that is open.
    unsafe fn apply(&self, device: Device, offsets: Offsets) -> Result<Offsets, Failure> {
        // SAFETY (all four calls): a valid device; the getters write one int.
        check("nvmlDeviceSetGpcClkVfOffset", unsafe {
            (self.set_gpc)(device, offsets.core_mhz)
        })?;
        check("nvmlDeviceSetMemClkVfOffset", unsafe {
            (self.set_mem)(device, offsets.memory_mhz)
        })?;
        let (mut core, mut memory) = (0, 0);
        check("nvmlDeviceGetGpcClkVfOffset", unsafe {
            (self.get_gpc)(device, &mut core)
        })?;
        check("nvmlDeviceGetMemClkVfOffset", unsafe {
            (self.get_mem)(device, &mut memory)
        })?;
        Ok(Offsets {
            core_mhz: core,
            memory_mhz: memory,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_offset_struct_matches_nvml_h() {
        // Six 32-bit fields; version 1 in the top byte.
        assert_eq!(size_of::<ClockOffset>(), 24);
        assert_eq!(CLOCK_OFFSET_V1, 0x0100_0018);
        let info = ClockOffset::new(NVML_CLOCK_MEM, 200);
        assert_eq!(
            (info.clock_type, info.pstate, info.clock_offset_mhz),
            (2, 0, 200)
        );
    }

    #[test]
    fn failures_name_the_call_and_the_code() {
        assert_eq!(check("x", NVML_SUCCESS), Ok(()));
        let failure = check("nvmlInit_v2", 4).unwrap_err();
        assert_eq!(failure.to_string(), "nvmlInit_v2: no permission (4)");
        assert_eq!(error_name(12345), "error");
    }

    #[test]
    fn a_fake_tree_never_loads_the_real_library() {
        let dir = tempfile::TempDir::new().unwrap();
        let nvml = open_for(&Sysfs::new(dir.path())).unwrap();
        let offsets = Offsets {
            core_mhz: 100,
            memory_mhz: 200,
        };
        assert_eq!(nvml.set_offsets("0000:01:00.0", offsets), Ok(offsets));
        assert_eq!(offsets.to_string(), "core +100 MHz, memory +200 MHz");
    }
}
