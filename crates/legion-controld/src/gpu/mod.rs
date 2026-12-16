//! GPU features:
//! * [`mux`]: the GPU working mode. The MUX (dGPU only) and iGPU only, which the
//!   start-up helper in [`boot`] applies, are pending until the next boot (the daemon stores the
//!   request and reports what the helper did). Hybrid-Auto, which the lock service in [`auto`]
//!   implements, applies at once in a Hybrid boot;
//! * [`overclock`]: GPU clock offsets, applied through the NVIDIA driver ([`nvml`]) when the
//!   policy allows them, re-applied after the events that lose them.
//!
//! Settings persist in [`crate::store::GPU_FILE`], [`crate::store::GPU_BOOT_FILE`] and
//! [`crate::store::GPU_AUTO_FILE`] (state store) and [`crate::store::GPU_PENDING_FILE`] (runtime
//! store, emptied by a reboot).

pub mod auto;
pub mod boot;
mod mux;
mod nvml;
mod overclock;

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use legion_control_core::read::{
    self, CODE_DRIVER_NOT_LOADED, CODE_GPU_BOOT_AFTER_RESTART, CODE_GPU_BOOT_NOT_RUN,
    CODE_GPU_BOOT_REQUEST_UNREAD, Sysfs,
};
use legion_control_core::support::{self, GpuControl};
use legion_control_core::{
    Capabilities, ControlError, DgpuPower, Feature, GpuBootMode, GpuBootReason, GpuBootStatus,
    GpuMode, GpuOcLimits, GpuOverclock, State, ThermalMode, Unavailable, paths,
};
use rustix::time::{ClockId, clock_gettime};
use tracing::{info, warn};

use self::boot::BootRequest;
use self::mux::Pending;
use self::nvml::Nvml;
use self::overclock::{Conditions, Settings, Trigger};
use crate::hooks::{Cause, Change};
use crate::setter::{Hw, Outcome};
use crate::store::{GPU_BOOT_FILE, Store};
use crate::systemd::Verb;

/// How often the monitor reads while offsets are enabled (to see the dGPU wake, the adapter or
/// the mode change).
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Wire names of GPU modes (SetGpuMode, `Unavailable::value`).
const HYBRID: &str = "hybrid";
const IGPU_ONLY: &str = "igpu-only";
const AUTO: &str = "auto";
const GPU_BOOT_NOT_RUN_REASON: &str =
    "the start-up helper legion-control-gpu-boot.service did not run in this start-up";
const GPU_BOOT_REQUEST_UNREAD_REASON: &str = "not applied at this start-up: the start-up helper \
     could not read the stored request (is /var/lib/legion-controld on a file system mounted \
     after it runs?)";

/// PCI vendor ID of NVIDIA: NVML only drives NVIDIA GPUs.
const PCI_VENDOR_NVIDIA: &str = "0x10de";

/// Opens NVML for a sysfs tree (replaced by a fake in the unit tests).
type NvmlOpener = Box<dyn Fn(&Sysfs) -> Result<Arc<dyn Nvml>, String> + Send + Sync>;

/// Owns the GPU settings. Shared through `Arc`; every method is called with the daemon's
/// hardware lock held, so one plain `Mutex` inside is enough.
pub struct Gpu {
    state: Store,
    runtime: Store,
    open_nvml: NvmlOpener,
    /// How the GPU modes are set on this laptop, decided once per daemon run.
    interface: Interface,
    inner: Mutex<Inner>,
}

/// How the GPU modes are set ([`legion_control_core::support`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interface {
    /// Through our kernel module's MUX (`gpu_mux`): a machine type the module knows, whatever its
    /// GPU, as long as the support list allows the modes.
    Mux,
    /// Without a MUX (`GpuControl::WithoutMux`, a machine type of `MAINLINE_TESTED` with its tested
    /// GPU): Hybrid, Hybrid-Auto and iGPU only. `display`: why the display of this boot keeps every
    /// mode off (the start-up helper's display checks, run at the start), if it does.
    WithoutMux { display: Option<GpuBootReason> },
    /// No GPU mode can be set. Nothing of our module is read.
    None,
}

impl Interface {
    fn of(sysfs: &Sysfs) -> Self {
        let support = sysfs.support();
        if support.module {
            return Self::Mux;
        }
        if support.gpu_control != GpuControl::WithoutMux {
            return Self::None;
        }
        // A MUX switched outside the app shows here as it does to the start-up helper: the NVIDIA
        // GPU is the boot display. Cached PCI attributes only.
        let display = sysfs
            .dgpu_device()
            .map_or(Some(GpuBootReason::NoNvidiaGpu), |dgpu| {
                boot::display_guards(sysfs, &dgpu)
            });
        if let Some(reason) = display {
            warn!(
                "GPU modes stay off in this boot: {}",
                boot::reason_text(reason)
            );
        }
        Self::WithoutMux { display }
    }
}

struct Inner {
    settings: Settings,
    pending: Pending,
    /// The GPU mode stored for the next start-ups (iGPU only or Hybrid).
    request: GpuBootMode,
    /// What the start-up helper did in this boot, read once per daemon run; `None` when it did
    /// not run (no status, and no driver block of its own either).
    boot: Option<GpuBootStatus>,
    /// The helper ran in this boot and found no iGPU-only request, though one was stored before
    /// this boot: it could not read the store then. Read once per daemon run.
    request_unread: bool,
    /// Set by `extend_capabilities` when the offsets are offered.
    nvml: Option<Arc<dyn Nvml>>,
    oc_limits: Option<GpuOcLimits>,
    oc: overclock::Runtime,
}

impl Gpu {
    /// `sysfs`: where the start-up helper's status is read; `state`: the persistent store;
    /// `runtime`: the store a reboot empties.
    pub fn load(sysfs: &Sysfs, state: Store, runtime: Store) -> Self {
        Self::with_nvml(sysfs, state, runtime, Box::new(nvml::open_for))
    }

    fn with_nvml(sysfs: &Sysfs, state: Store, runtime: Store, open_nvml: NvmlOpener) -> Self {
        let settings = Settings::load(&state);
        let pending = Pending::load(&runtime);
        let request = BootRequest::load(&state);
        let boot = sysfs.gpu_boot_status();
        if boot.is_none() && sysfs.path(paths::GPU_BOOT_STATUS).exists() {
            warn!("ignoring an unreadable status file of the GPU start-up helper");
        }
        let request_unread = request == GpuBootMode::IgpuOnly
            && boot
                .as_ref()
                .is_some_and(|s| s.reason == Some(GpuBootReason::NotRequested))
            && stored_before_boot(&state.dir().join(GPU_BOOT_FILE));
        if request_unread {
            warn!("the GPU start-up helper could not read the stored iGPU-only request");
        }
        let oc = overclock::Runtime::after_start(&settings);
        Self {
            state,
            runtime,
            open_nvml,
            interface: Interface::of(sysfs),
            inner: Mutex::new(Inner {
                settings,
                pending,
                request,
                boot,
                request_unread,
                nvml: None,
                oc_limits: None,
                oc,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adjusts the sysfs-derived capabilities once at start-up: the GPU modes (see
    /// [`Self::mode_capabilities`]), and withdraw `gpu_overclock` when the NVIDIA driver is
    /// blocked in this boot or libnvidia-ml.so.1 cannot be loaded (dlopen + symbol lookup only,
    /// no nvmlInit: that must not wake the dGPU). Runs on the blocking pool.
    pub fn extend_capabilities(&self, sysfs: &Sysfs, caps: &mut Capabilities) {
        self.mode_capabilities(sysfs, caps);
        let Some(limits) = caps.gpu_overclock else {
            return;
        };
        if self.running_igpu_only() {
            caps.gpu_overclock = None;
            caps.unavailable.push(Unavailable {
                feature: Feature::GpuOverclock,
                value: None,
                reason: "the NVIDIA driver is not loaded in iGPU-only mode".into(),
                code: CODE_DRIVER_NOT_LOADED.to_owned(),
            });
            return;
        }
        match (self.open_nvml)(sysfs) {
            Ok(nvml) => {
                let mut inner = self.lock();
                inner.nvml = Some(nvml);
                inner.oc_limits = Some(limits);
                let stored = inner.settings.overclock;
                if stored.is_some_and(|oc| overclock::validate(&oc, &limits).is_err()) {
                    warn!("stored GPU clock offsets are outside the firmware ranges; ignored");
                    inner.settings.overclock = None;
                }
            }
            Err(reason) => {
                warn!("GPU clock offsets unavailable: {reason}");
                caps.gpu_overclock = None;
                caps.unavailable.push(Unavailable {
                    feature: Feature::GpuOverclock,
                    value: None,
                    reason: format!("the NVIDIA management library cannot be used: {reason}"),
                    code: CODE_DRIVER_NOT_LOADED.to_owned(),
                });
            }
        }
    }

    /// The GPU modes, all only with the MUX, or, on a machine type of `MAINLINE_TESTED`, with the
    /// Hybrid the core offers there in its place. Hybrid-Auto is offered, after Hybrid, where the
    /// support list allows the modes ([`legion_control_core::support::Support::gpu_modes_refusal`]);
    /// `gpu_auto_lock` tells the app that `auto` is this mode (older services meant the firmware
    /// ejecting the dGPU by it). iGPU only is offered, after those, only there too, in a boot the
    /// start-up helper decided without a guard failing: otherwise the choice
    /// could not be applied, and the reason says why. The display on the NVIDIA GPU is no such
    /// failure: the helper works, and choosing iGPU only moves the MUX back to Hybrid as well.
    /// With the MUX on Hybrid already that may not help (e.g. the laptop started on a monitor
    /// wired to the NVIDIA GPU), so the reason is then reported next to the offer. Without the MUX
    /// nothing can move it back: there a boot whose display fails the helper's checks has no mode
    /// at all, with that reason.
    fn mode_capabilities(&self, sysfs: &Sysfs, caps: &mut Capabilities) {
        caps.gpu_auto_lock = true;
        caps.gpu_modes
            .retain(|m| !matches!(m, GpuMode::Auto | GpuMode::IgpuOnly));
        if !caps.gpu_modes.contains(&GpuMode::Hybrid) {
            // No MUX interface: the whole feature is reported as unavailable already.
            return;
        }
        let unavailable = |value: &str, reason: String, code: &str| Unavailable {
            feature: Feature::GpuMode,
            value: Some(value.to_owned()),
            reason,
            code: code.to_owned(),
        };
        // Hybrid only where the GPU may not be controlled (core's capabilities): the other two
        // modes are left out with the same reason as dGPU only.
        if let Some(refusal) = sysfs.support().gpu_modes_refusal() {
            for mode in [AUTO, IGPU_ONLY] {
                caps.unavailable
                    .push(refusal.unavailable(Feature::GpuMode, Some(mode)));
            }
            return;
        }
        // Without the MUX, a boot whose display is not where the modes need it has none: no mode
        // of this boot can be told, and none could be applied.
        if let Interface::WithoutMux {
            display: Some(reason),
        } = self.interface
        {
            caps.gpu_modes.clear();
            caps.unavailable.push(Unavailable {
                feature: Feature::GpuMode,
                value: None,
                reason: not_applied(reason),
                code: reason.code().to_owned(),
            });
            return;
        }
        let after_hybrid = caps
            .gpu_modes
            .iter()
            .position(|&m| m == GpuMode::Hybrid)
            .map_or(0, |i| i + 1);
        caps.gpu_modes.insert(after_hybrid, GpuMode::Auto);
        let (boot, request, request_unread) = {
            let inner = self.lock();
            (inner.boot, inner.request, inner.request_unread)
        };
        let refusal = match boot {
            // Not a failure unless iGPU only was asked for (masked or failed helper);
            // otherwise, e.g. right after installing, it simply becomes available.
            None if request == GpuBootMode::IgpuOnly => {
                Some((GPU_BOOT_NOT_RUN_REASON.to_owned(), CODE_GPU_BOOT_NOT_RUN))
            }
            None => Some((
                format!("available after a restart: {GPU_BOOT_NOT_RUN_REASON}"),
                CODE_GPU_BOOT_AFTER_RESTART,
            )),
            // It would not apply at the next start-up either.
            Some(_) if request_unread => Some((
                GPU_BOOT_REQUEST_UNREAD_REASON.to_owned(),
                CODE_GPU_BOOT_REQUEST_UNREAD,
            )),
            Some(GpuBootStatus {
                reason: None | Some(GpuBootReason::NotRequested | GpuBootReason::DisplayOnDgpu),
                ..
            }) => None,
            Some(GpuBootStatus {
                reason: Some(reason),
                ..
            }) => Some((not_applied(reason), reason.code())),
        };
        match refusal {
            None => {
                // After Hybrid-Auto.
                caps.gpu_modes.insert(after_hybrid + 1, GpuMode::IgpuOnly);
                let left_out = boot
                    .and_then(|s| s.reason)
                    .filter(|&reason| reason == GpuBootReason::DisplayOnDgpu)
                    .filter(|_| self.interface == Interface::Mux)
                    .filter(|_| mux::running_mux(sysfs) == Ok(GpuMode::Hybrid));
                if let Some(reason) = left_out {
                    caps.unavailable.push(unavailable(
                        IGPU_ONLY,
                        not_applied(reason),
                        reason.code(),
                    ));
                }
            }
            Some((reason, code)) => caps.unavailable.push(unavailable(IGPU_ONLY, reason, code)),
        }
    }

    /// The start-up helper blocked the NVIDIA driver in this boot.
    fn running_igpu_only(&self) -> bool {
        self.lock()
            .boot
            .is_some_and(|s| s.applied == GpuBootMode::IgpuOnly)
    }

    /// What has to happen to the lock service of Hybrid-Auto after the mode named `chosen` was set
    /// in a Hybrid boot. `None` in any other boot, where it has nothing to lock and the choice waits
    /// for the restart, and for the other modes: this boot stays the Hybrid it is until then. Our
    /// module's MUX is read only where the module is used.
    pub fn lock_service(&self, sysfs: &Sysfs, chosen: &str) -> Option<Verb> {
        let (verb, hybrid_boot) = match self.interface {
            Interface::Mux => {
                let mux = mux::running_mux(sysfs);
                match chosen {
                    // Also while the MUX cannot be read ([`mux::leave_auto`]).
                    HYBRID => (Verb::Stop, mux != Ok(GpuMode::Dgpu)),
                    AUTO => (Verb::Start, mux == Ok(GpuMode::Hybrid)),
                    _ => return None,
                }
            }
            // No MUX: every boot is a Hybrid one, unless its display is not where the modes need
            // it (a MUX switched outside the app); stopping is always right.
            Interface::WithoutMux { display } => match chosen {
                HYBRID => (Verb::Stop, true),
                AUTO => (Verb::Start, display.is_none()),
                _ => return None,
            },
            // Only Hybrid-Auto can be left here ([`mux::leave_auto`]), and nothing is read.
            Interface::None => match chosen {
                HYBRID => (Verb::Stop, true),
                _ => return None,
            },
        };
        (hybrid_boot && !self.running_igpu_only()).then_some(verb)
    }

    /// The lock service could not be started: plain Hybrid is what runs, so it is what is stored.
    pub fn withdraw_auto(&self) {
        if let Err(err) = mux::save_auto(&self.state, false) {
            warn!("Hybrid-Auto stays chosen although its service does not run: {err}");
        }
    }

    /// Adds the daemon's own knowledge to a fresh snapshot: `gpu_mode` (the running boot's mode,
    /// iGPU only when the start-up helper applied it, Hybrid-Auto while it is chosen),
    /// `gpu_mode_pending`, `gpu_mode_unconfirmed`, `gpu_overclock`, `gpu_overclock_applied`. Does
    /// not touch the hardware (no NVML).
    pub fn fill_state(&self, _sysfs: &Sysfs, state: &mut State) {
        let inner = self.lock();
        match self.interface {
            Interface::WithoutMux { display } => mux::fill_state_without_mux(
                inner.request,
                auto::Flag::is_set(&self.state),
                inner.boot.as_ref(),
                display,
                state,
            ),
            Interface::Mux | Interface::None => mux::fill_state(
                &inner.pending,
                inner.request,
                auto::Flag::is_set(&self.state),
                inner.boot.as_ref(),
                state,
            ),
        }
        if let Some(limits) = inner.oc_limits {
            let oc = inner.settings.overclock_or_presets(&limits);
            state.gpu_overclock = Some(oc);
            state.gpu_overclock_applied =
                Some(inner.oc.is_applied(&oc, &Conditions::of_state(state)));
        }
    }

    /// `Some(2 s)` while offsets are enabled (or ours may still need a reset), `None` otherwise.
    pub fn poll_interval(&self) -> Option<Duration> {
        self.lock().overclock_in_play().then_some(POLL_INTERVAL)
    }

    /// At start, clears a stored iGPU-only request that must not or cannot apply to the next boot
    /// ([`mux::stale_request`], [`mux::stale_request_without_mux`]) and, where our module is used,
    /// resets a firmware iGPU mode set outside it ([`mux::reset_firmware_igpu_mode`]);
    /// re-applies offsets after resume / dGPU wake / AC or mode change (see [`crate::hooks`]).
    /// Returns true if it wrote anything.
    pub fn on_refresh(&self, hw: &Hw, change: &Change<'_>) -> bool {
        let mut inner = self.lock();
        let mut started = false;
        if change.cause == Cause::Start {
            started |= self.clear_stale_request(&mut inner, hw, change);
            // It reads our module's `igpu_mode`: only where the module is used.
            if self.interface == Interface::Mux {
                let mut pending = inner.pending.clone();
                started |= mux::reset_firmware_igpu_mode(hw, &mut pending);
                self.keep_pending(&mut inner, pending);
            }
        }
        let conditions = Conditions::of_state(change.after);
        let trigger = Trigger::of_change(change);
        // A failure is logged by the writer; the attempt changed what the state reports.
        let overclocked = reconcile(&mut inner, &hw.sysfs, &conditions, trigger).unwrap_or(true);
        started || overclocked
    }

    fn clear_stale_request(&self, inner: &mut Inner, hw: &Hw, change: &Change<'_>) -> bool {
        let Some(why) = self.stale_reason(inner, hw, change) else {
            return false;
        };
        match mux::save_request(&self.state, &mut inner.request, GpuBootMode::Hybrid) {
            Ok(()) => {
                info!("iGPU only request cleared, Hybrid stored for the next start-ups: {why}");
                true
            }
            Err(err) => {
                warn!("cannot clear the iGPU only request ({why}): {err}");
                false
            }
        }
    }

    /// Why a stored iGPU-only request has to be cleared at the start, if it has to: for the log.
    fn stale_reason(&self, inner: &Inner, hw: &Hw, change: &Change<'_>) -> Option<String> {
        // The LenovoLegionLinux module bound at the start keeps every mode off, also Hybrid (it
        // can move the MUX too): the request could not be taken back in the app. The start-up
        // helper runs before udev, so it sees that module only where the initramfs loaded it.
        let lll = hw.caps.unavailable.iter().find(|u| {
            u.feature == Feature::GpuMode
                && u.value.is_none()
                && u.code == support::CODE_CONFLICTING_MODULE
        });
        if let Some(refusal) = lll.filter(|_| inner.request == GpuBootMode::IgpuOnly) {
            return Some(format!(
                "{}, so no GPU mode can be chosen in the app",
                refusal.reason
            ));
        }
        let why = match self.interface {
            Interface::WithoutMux { display } => {
                mux::stale_request_without_mux(inner.request, inner.boot.as_ref(), display)
            }
            Interface::Mux | Interface::None => {
                // Hybrid can be chosen again only through the MUX interface (SetGpuMode needs it).
                let mux = hw.caps.gpu_modes.contains(&GpuMode::Hybrid);
                mux::stale_request(
                    inner.request,
                    &inner.pending,
                    inner.boot.as_ref(),
                    change.after,
                    mux,
                )
            }
        };
        // The helper could not read it in this boot, and will not in the next: a pending change
        // that no restart brings, as when a guard skips it.
        why.or_else(|| {
            (inner.request_unread && inner.request == GpuBootMode::IgpuOnly)
                .then(|| "the start-up helper could not read it at this start-up".to_owned())
        })
    }

    /// After a successful write of a stock thermal mode: Quiet resets the offsets to 0, the
    /// other modes apply them again if enabled. Never wakes the dGPU.
    pub fn after_thermal_mode(&self, hw: &Hw, mode: ThermalMode) {
        let mut inner = self.lock();
        if !inner.overclock_in_play() {
            return;
        }
        let conditions = Conditions::read(&hw.sysfs, Some(mode));
        // A failure is logged by the writer; the thermal mode itself was set.
        let _ = reconcile(&mut inner, &hw.sysfs, &conditions, Trigger::THERMAL_MODE);
    }

    /// Any of the offered modes, and Hybrid from Hybrid-Auto even when no mode is offered because
    /// the kernel module is missing ([`mux::leave_auto`]). Without the MUX only the request and
    /// the choice of Hybrid-Auto are written ([`mux::set_mode_without_mux`]).
    pub fn set_gpu_mode(&self, hw: &Hw, mode: GpuMode) -> Result<Outcome, ControlError> {
        let mut inner = self.lock();
        // Asked again: the LenovoLegionLinux module, bound after the start, can move the
        // MUX too. Then Hybrid-Auto can still be left, which writes no firmware setting.
        let lll = hw.sysfs.support().lll_refusal();
        if mode == GpuMode::Hybrid {
            let mux_usable = hw.caps.gpu_modes.contains(&GpuMode::Hybrid) && lll.is_none();
            let left = mux::leave_auto(
                &hw.sysfs,
                mux_usable,
                &inner.pending,
                inner.request,
                &self.state,
            );
            if let Some(result) = left {
                return result;
            }
        }
        if !hw.caps.gpu_modes.contains(&mode) {
            let name = serde_json::to_string(&mode).unwrap_or_default();
            return Err(ControlError::NotSupported(format!(
                "GPU mode {name} on this machine"
            )));
        }
        if let Some(refusal) = lll {
            return Err(ControlError::NotSupported(format!(
                "GPU modes: {}",
                refusal.reason
            )));
        }
        let mut request = inner.request;
        if let Interface::WithoutMux { .. } = self.interface {
            let result = mux::set_mode_without_mux(&self.state, &mut request, mode);
            inner.request = request;
            return result;
        }
        let mut pending = inner.pending.clone();
        let result = mux::set_mode(hw, &mut pending, &mut request, &self.state, mode);
        inner.request = request;
        self.keep_pending(&mut inner, pending);
        result
    }

    pub fn set_overclock(&self, hw: &Hw, oc: GpuOverclock) -> Result<Outcome, ControlError> {
        let limits = hw.caps.gpu_overclock.ok_or_else(|| {
            ControlError::NotSupported("GPU clock offsets on this machine".into())
        })?;
        overclock::validate(&oc, &limits)?;
        let mut inner = self.lock();
        if inner.nvml.is_none() {
            return Err(ControlError::NotSupported(
                "GPU clock offsets: the NVIDIA management library is not loaded".into(),
            ));
        }
        let changed = inner.settings.overclock != Some(oc);
        if changed {
            let settings = inner.settings.with(oc);
            settings.save(&self.state)?;
            inner.settings = settings;
        }
        inner.oc.clear_failure();
        let conditions = Conditions::read(&hw.sysfs, None);
        let wrote = reconcile(&mut inner, &hw.sysfs, &conditions, Trigger::USER)?;
        Ok(if changed || wrote {
            Outcome::Written
        } else {
            Outcome::Unchanged
        })
    }

    fn keep_pending(&self, inner: &mut Inner, pending: Pending) {
        if pending != inner.pending {
            pending.save(&self.runtime);
            inner.pending = pending;
        }
    }
}

impl Inner {
    /// Offsets are enabled, or ours may still be in the driver.
    fn overclock_in_play(&self) -> bool {
        self.nvml.is_some() && (self.settings.enabled() || self.oc.may_hold_ours())
    }
}

/// `file` was last written before this boot began: now less the time since then. Not a time the
/// start-up helper wrote at start-up: the clock may be stepped back after it (a clock kept in
/// local time, as another system on the laptop may keep it, set right later), and a request of
/// this boot would then look older.
fn stored_before_boot(file: &Path) -> bool {
    let Ok(since_boot) = Duration::try_from(clock_gettime(ClockId::Boottime)) else {
        return false;
    };
    let boot = SystemTime::now().checked_sub(since_boot);
    let modified = fs::metadata(file).and_then(|m| m.modified()).ok();
    matches!((modified, boot), (Some(modified), Some(boot)) if modified < boot)
}

fn not_applied(reason: GpuBootReason) -> String {
    format!(
        "not applied at this start-up: {}",
        boot::reason_text(reason)
    )
}

/// Brings the driver's offsets in line with the policy for `conditions`. `Ok(true)` when it
/// wrote; an error after a failed (and reverted) write.
fn reconcile(
    inner: &mut Inner,
    sysfs: &Sysfs,
    conditions: &Conditions,
    trigger: Trigger,
) -> Result<bool, ControlError> {
    let (Some(nvml), Some(limits)) = (inner.nvml.clone(), inner.oc_limits) else {
        return Ok(false);
    };
    if conditions.locked {
        // The lock refuses this process too. What was applied is remembered: it is written again
        // when the lock is released ([`Trigger::of_change`]).
        return Ok(false);
    }
    if conditions.dgpu == DgpuPower::Off {
        inner.oc.forget();
        return Ok(false);
    }
    let user = inner.settings.overclock.unwrap_or_default();
    let want = overclock::wanted(&user, conditions);
    let Some(target) = inner.oc.plan(want, conditions.dgpu, trigger) else {
        return Ok(false);
    };
    let Some(bus_id) = nvidia_bus_id(sysfs) else {
        return Ok(false);
    };
    inner.oc.write(nvml.as_ref(), &bus_id, target, &limits)?;
    Ok(true)
}

/// The PCI address of the NVIDIA dGPU (e.g. `0000:01:00.0`), as NVML accepts it.
fn nvidia_bus_id(sysfs: &Sysfs) -> Option<String> {
    let device = sysfs.dgpu_device()?;
    if read::read_trimmed(&device.join("vendor")).as_deref() != Some(PCI_VENDOR_NVIDIA) {
        return None;
    }
    let name = device.file_name()?.to_str()?;
    let well_formed = name.len() <= 16
        && name
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
    well_formed.then(|| name.to_owned())
}

#[cfg(test)]
mod tests;
