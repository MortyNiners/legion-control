//! The GPU working mode (docs/DESIGN.md 4.2). Every change but
//! Hybrid <-> Hybrid-Auto applies at the next boot; the daemon never reboots.
//!
//! * The MUX (`gpu_mux`): the panel on the iGPU (Hybrid) or on the dGPU (dGPU only). The
//!   firmware switches it at the next boot; `gpu_mux` reads the mode of the running boot, so the
//!   request is remembered here as pending until the reboot (the runtime store is emptied by it).
//! * iGPU only inside Hybrid: the NVIDIA driver is kept from loading at start-up
//!   by the start-up helper ([`super::boot`]), which reads the request stored here
//!   ([`crate::store::GPU_BOOT_FILE`]) and reports what it applied. The firmware's own iGPU
//!   switching (`igpu_mode`, `dgpu_notify`: GZ 65/66) is never used: it ejects the GPU while the
//!   desktop runs, which the NVIDIA driver and its open clients do not survive.
//! * Hybrid-Auto is Hybrid plus a flag file ([`super::auto::Flag`]): while it is
//!   there, the lock service ([`super::auto`]) runs in every Hybrid boot. The flag is the last write
//!   of a change, and a change to iGPU only or dGPU only leaves it, so that taking it back returns
//!   to the same kind of Hybrid. It has no part in the rule below. The lock service does not need
//!   the kernel module, so leaving Hybrid-Auto for Hybrid does not either ([`leave_auto`]).
//!
//! Any mode can be chosen from any other, but the MUX on dGPU only and a stored iGPU-only request
//! must never meet in the next boot: the panel would be wired to a GPU without a driver. [`plan`]
//! orders the writes of a change so that no failed or interrupted one leaves that pair: for dGPU
//! only Hybrid is stored before the MUX moves, for iGPU only the MUX goes to Hybrid before the
//! request is stored. Neither first write is skipped because the daemon believes it was done
//! before: the request in memory can differ from the disk, and the MUX record from the firmware
//! (failed writes, lost files). [`stale_request`] clears such a pair found at start (a MUX
//! switched in the firmware setup), and the gate itself is the backup (it skips unless the NVIDIA
//! GPU says it is not the boot display).
//!
//! Without the MUX (a machine type of `MAINLINE_TESTED` whose owner tested the GPU modes without our
//! kernel module) there is no dGPU only to choose: a change is the request and the flag alone
//! ([`set_mode_without_mux`]). A MUX switched outside the app is then met by the gate's check alone,
//! which the service runs too at its start ([`fill_state_without_mux`],
//! [`stale_request_without_mux`]).

use legion_control_core::read::{self, Sysfs};
use legion_control_core::{
    ControlError, GpuBootMode, GpuBootReason, GpuBootStatus, GpuMode, State, paths,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::auto;
use super::boot::{self, BootRequest};
use crate::setter::{self, Hw, Outcome, Target};
use crate::store::{GPU_PENDING_FILE, Store};

const VERSION: u32 = 1;

/// [`GPU_PENDING_FILE`] in the runtime store: facts valid until the next boot,
/// `{"version":1,"mux_requested":null|"hybrid"|"dgpu","mux_unconfirmed":bool}`. Fields of the older
/// runtime iGPU path (`igpu_mode`, `dgpu_notified_absent`) are ignored.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Pending {
    version: u32,
    /// The MUX mode written for the next boot (Hybrid or Dgpu).
    pub mux_requested: Option<GpuMode>,
    /// Writing another MUX mode than the recorded one failed, maybe only after it reached the
    /// firmware (the kernel module reports a slow call as failed although it ran): the next boot
    /// may have either. The next change writes the MUX whatever its target.
    pub mux_unconfirmed: bool,
}

impl Default for Pending {
    fn default() -> Self {
        Self {
            version: VERSION,
            mux_requested: None,
            mux_unconfirmed: false,
        }
    }
}

impl Pending {
    pub fn load(store: &Store) -> Self {
        let pending: Self = store.load(GPU_PENDING_FILE);
        let consistent = pending.version == VERSION
            && matches!(
                pending.mux_requested,
                None | Some(GpuMode::Hybrid | GpuMode::Dgpu)
            );
        if !consistent {
            warn!("ignoring an inconsistent pending GPU mode file");
            return Self::default();
        }
        pending
    }

    /// The MUX mode of the next boot, as far as it is recorded: the pending request, else
    /// `running`.
    fn next_mux(&self, running: GpuMode) -> GpuMode {
        self.mux_requested.unwrap_or(running)
    }

    /// `gpu_mux` took `mode` for the next boot.
    pub fn mux_written(&mut self, running: GpuMode, mode: GpuMode) {
        self.mux_requested = (running != mode).then_some(mode);
        self.mux_unconfirmed = false;
    }

    /// Writing `mode` failed, maybe only after it took effect. Nothing new is in doubt when it is
    /// the recorded mode already.
    pub fn mux_failed(&mut self, running: GpuMode, mode: GpuMode) {
        self.mux_unconfirmed |= mode != self.next_mux(running);
    }

    pub fn save(&self, store: &Store) {
        if let Err(err) = store.save(GPU_PENDING_FILE, self) {
            // The in-memory copy stays authoritative for this daemon run.
            warn!("cannot store the pending GPU mode: {err}");
        }
    }
}

/// Sets `gpu_mode` to the mode of the running boot and `gpu_mode_pending` to the recorded mode of
/// the next one when it differs (in doubt while `gpu_mode_unconfirmed`). `state.gpu_mode`, as
/// sysfs shows it, only tells dGPU only from the rest here. `boot`: what the start-up helper did in
/// this boot, read once per daemon run like the capabilities; `request`: the mode stored for the
/// next start-ups; `auto`: the flag of Hybrid-Auto is set, so every Hybrid is one.
pub fn fill_state(
    pending: &Pending,
    request: GpuBootMode,
    auto: bool,
    boot: Option<&GpuBootStatus>,
    state: &mut State,
) {
    let Some(mux) = state.gpu_mode else {
        // No MUX interface: no GPU modes at all.
        return;
    };
    let kind = |mode: GpuBootMode| match mode {
        GpuBootMode::IgpuOnly => GpuMode::IgpuOnly,
        GpuBootMode::Hybrid if auto => GpuMode::Auto,
        GpuBootMode::Hybrid => GpuMode::Hybrid,
    };
    let running = match mux {
        GpuMode::Dgpu => GpuMode::Dgpu,
        _ => kind(boot.map_or(GpuBootMode::Hybrid, |s| s.applied)),
    };
    let next = match pending.next_mux(mux) {
        GpuMode::Dgpu => GpuMode::Dgpu,
        _ => kind(request),
    };
    state.gpu_mode = Some(running);
    state.gpu_mode_pending = (next != running).then_some(next);
    state.gpu_mode_unconfirmed = pending.mux_unconfirmed;
}

/// [`fill_state`] without the MUX (a machine type of `MAINLINE_TESTED`): the running mode is iGPU
/// only where the start-up helper applied it, else Hybrid (Hybrid-Auto while `auto`); none while
/// `display`, the service's check at its start, says the display of this boot is not where the
/// modes need it, since the mode the firmware chose then is not known (it is never reported as
/// dGPU only). The next mode is the request's; nothing is pending without a running mode.
pub fn fill_state_without_mux(
    request: GpuBootMode,
    auto: bool,
    boot: Option<&GpuBootStatus>,
    display: Option<GpuBootReason>,
    state: &mut State,
) {
    let kind = |mode: GpuBootMode| match mode {
        GpuBootMode::IgpuOnly => GpuMode::IgpuOnly,
        GpuBootMode::Hybrid if auto => GpuMode::Auto,
        GpuBootMode::Hybrid => GpuMode::Hybrid,
    };
    let running = match boot.map(|s| s.applied) {
        Some(GpuBootMode::IgpuOnly) => Some(GpuMode::IgpuOnly),
        _ if display.is_some() => None,
        _ => Some(kind(GpuBootMode::Hybrid)),
    };
    let next = kind(request);
    state.gpu_mode = running;
    state.gpu_mode_pending = (running.is_some() && running != Some(next)).then_some(next);
    state.gpu_mode_unconfirmed = false;
}

/// One write of a GPU mode change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// `gpu_mux` for the next boot: Hybrid or dGPU only.
    Mux(GpuMode),
    /// The request the start-up helper reads in the next boots.
    Request(GpuBootMode),
    /// The flag of Hybrid-Auto.
    Auto(bool),
}

/// The writes that make `mode` the next boot's mode, in the order that keeps every partial result
/// safe (see the module docs); empty when nothing has to change. `running`: the MUX mode of this
/// boot; `request`: the stored one, as far as the daemon knows; `auto`: the flag of Hybrid-Auto.
pub fn plan(
    running: GpuMode,
    pending: &Pending,
    request: GpuBootMode,
    auto: bool,
    mode: GpuMode,
) -> Vec<Step> {
    // Keyed on the running mode too, not only on the record: `gpu_mux` reads the running boot, so
    // a pending change shows only in the runtime record, which a failed save or an uninstall can
    // lose. Writing the same mode again is harmless (the kernel's GZ 65(0) first as well).
    let mux_to_hybrid = pending.mux_unconfirmed
        || running == GpuMode::Dgpu
        || pending.mux_requested == Some(GpuMode::Dgpu);
    let mux_to_dgpu = pending.mux_unconfirmed || pending.next_mux(running) != GpuMode::Dgpu;
    let steps = match mode {
        // Hybrid is stored before every move of the MUX to dGPU only, even when `request` says it
        // is stored: the file can still hold iGPU only (it could not be read at start, or its
        // last save was not synced and a power cut brings the old one back). If the store is
        // broken, this fails and the MUX stays.
        GpuMode::Dgpu => [
            (mux_to_dgpu || request != GpuBootMode::Hybrid)
                .then_some(Step::Request(GpuBootMode::Hybrid)),
            mux_to_dgpu.then_some(Step::Mux(GpuMode::Dgpu)),
            None,
        ],
        // In a Hybrid boot the MUX is written back even without a known dGPU-only request (a
        // lost record), unless iGPU only is stored already: a later dGPU-only request would have
        // replaced it.
        GpuMode::IgpuOnly => [
            (mux_to_hybrid || request != GpuBootMode::IgpuOnly)
                .then_some(Step::Mux(GpuMode::Hybrid)),
            (request != GpuBootMode::IgpuOnly).then_some(Step::Request(GpuBootMode::IgpuOnly)),
            None,
        ],
        // The same boot for both.
        GpuMode::Hybrid | GpuMode::Auto => [
            mux_to_hybrid.then_some(Step::Mux(GpuMode::Hybrid)),
            (request != GpuBootMode::Hybrid).then_some(Step::Request(GpuBootMode::Hybrid)),
            (auto != (mode == GpuMode::Auto)).then_some(Step::Auto(mode == GpuMode::Auto)),
        ],
    };
    steps.into_iter().flatten().collect()
}

/// SetGpuMode, from any running mode to any other; the running one takes a pending change back.
/// `mode` is in the capabilities (checked by `setter::execute`). Stops at the first failed write:
/// `pending` records every MUX write that succeeded and whether one left the firmware in doubt,
/// `request` follows [`crate::store::GPU_BOOT_FILE`] in `state`.
pub fn set_mode(
    hw: &Hw,
    pending: &mut Pending,
    request: &mut GpuBootMode,
    state: &Store,
    mode: GpuMode,
) -> Result<Outcome, ControlError> {
    let running = running_mux(&hw.sysfs)?;
    if mode == GpuMode::Dgpu {
        check_dgpu_only(&hw.sysfs, running)?;
    }
    let steps = plan(running, pending, *request, auto::Flag::is_set(state), mode);
    for step in &steps {
        match *step {
            Step::Mux(mux) => write_mux(hw, pending, running, mux)?,
            Step::Request(next) => save_request(state, request, next)?,
            Step::Auto(on) => save_auto(state, on)?,
        }
    }
    Ok(if steps.is_empty() {
        Outcome::Unchanged
    } else {
        Outcome::Written
    })
}

/// SetGpuMode without the MUX (a machine type of `MAINLINE_TESTED`): the writes of [`plan`] from a
/// Hybrid boot without a MUX change, less the MUX's, so only the request and the flag of
/// Hybrid-Auto, in the same order. dGPU only cannot be chosen. Nothing of the kernel module is read
/// or written. `request` follows [`crate::store::GPU_BOOT_FILE`] in `state`.
pub fn set_mode_without_mux(
    state: &Store,
    request: &mut GpuBootMode,
    mode: GpuMode,
) -> Result<Outcome, ControlError> {
    if mode == GpuMode::Dgpu {
        return Err(ControlError::NotSupported(
            "dGPU only without the kernel module's MUX".into(),
        ));
    }
    let auto = auto::Flag::is_set(state);
    let steps: Vec<Step> = plan(GpuMode::Hybrid, &Pending::default(), *request, auto, mode)
        .into_iter()
        .filter(|step| !matches!(step, Step::Mux(_)))
        .collect();
    for step in &steps {
        match *step {
            Step::Request(next) => save_request(state, request, next)?,
            Step::Auto(on) => save_auto(state, on)?,
            // Left out above: there is no MUX.
            Step::Mux(_) => {}
        }
    }
    Ok(if steps.is_empty() {
        Outcome::Unchanged
    } else {
        Outcome::Written
    })
}

/// Hybrid without the kernel module's MUX interface (not built for a new kernel, say), or where the
/// GPU modes may not be used (`mux_usable` false: an 82RG with another graphics card, whose stored
/// Hybrid-Auto came from another version or another laptop): possible only from Hybrid-Auto,
/// which would otherwise lock the GPU in every boot with no way back. Drops the choice and writes
/// nothing else. `None`: this is not that case.
pub fn leave_auto(
    sysfs: &Sysfs,
    mux_usable: bool,
    pending: &Pending,
    request: GpuBootMode,
    state: &Store,
) -> Option<Result<Outcome, ControlError>> {
    let no_mux = !mux_usable || !sysfs.lcw_path(paths::GPU_MUX).exists();
    // What else would have to change for Hybrid needs the interface (the module was unloaded after
    // another change), or is cleared at the next start (`stale_request`).
    let hybrid = *pending == Pending::default()
        && request == GpuBootMode::Hybrid
        && !auto::drives_the_panel(sysfs);
    (no_mux && hybrid && auto::Flag::is_set(state))
        .then(|| save_auto(state, false).map(|()| Outcome::Written))
}

/// What dGPU only needs so that the panel gets a driver after the restart.
fn check_dgpu_only(sysfs: &Sysfs, running: GpuMode) -> Result<(), ControlError> {
    // Keyed on the device being absent, not on it being driverless: in an iGPU-only boot the GPU
    // is on the bus without a driver, and dGPU only is fine from there.
    if running == GpuMode::Hybrid && sysfs.dgpu_device().is_none() {
        return Err(ControlError::NotSupported(
            "dGPU only while the NVIDIA GPU is missing from the PCI bus: restart in Hybrid first"
                .into(),
        ));
    }
    if prime_select_blocks_nvidia(sysfs) {
        return Err(ControlError::NotSupported(
            "dGPU only while prime-select blocks the NVIDIA driver (intel profile): switch it to \
             on-demand first"
                .into(),
        ));
    }
    Ok(())
}

/// At start: why a stored iGPU-only request has to be cleared, if it has to.
/// * The next boot's MUX is dGPU only (`pending`, else the running mode): the two must never
///   meet. A dGPU-only boot with a Hybrid MUX change pending keeps the request: the user chose
///   iGPU only from that boot.
/// * `mux`, the kernel module's MUX interface, is missing: the app cannot choose Hybrid again,
///   while the helper (which does not need the module) would keep blocking the NVIDIA driver in
///   every boot. A module that failed to build or load after a kernel update must not lock the
///   user out of the dGPU.
/// * A guard made the start-up helper skip it in this boot: it would show a pending change that
///   no restart brings. Not for a display on the NVIDIA GPU: that is the MUX, which the request's
///   own change moves, and the request may be newer than this boot.
pub fn stale_request(
    request: GpuBootMode,
    pending: &Pending,
    boot: Option<&GpuBootStatus>,
    after: &State,
    mux: bool,
) -> Option<String> {
    if request != GpuBootMode::IgpuOnly {
        return None;
    }
    if after.gpu_mode.map(|running| pending.next_mux(running)) == Some(GpuMode::Dgpu) {
        return Some("the next boot runs dGPU only".into());
    }
    if !mux {
        return Some(
            "the kernel module's GPU MUX interface is missing, so Hybrid could not be chosen \
             again in the app"
                .into(),
        );
    }
    let skipped =
        boot.filter(|s| s.requested == GpuBootMode::IgpuOnly && s.applied == GpuBootMode::Hybrid)?;
    match skipped.reason.unwrap_or(GpuBootReason::WriteFailed) {
        GpuBootReason::DisplayOnDgpu => None,
        reason => Some(format!(
            "the start-up helper did not apply it: {}",
            boot::reason_text(reason)
        )),
    }
}

/// At start, without the MUX (a machine type of `MAINLINE_TESTED`): why a stored iGPU-only request
/// has to be cleared, if it has to.
/// * `display`, the service's check at its start, says the display of this boot is not where the
///   modes need it (a MUX switched in the firmware setup or by another tool): the app cannot move
///   it back, and no mode is offered.
/// * The start-up helper was asked for it and left this boot in Hybrid, whatever the reason (also
///   a display on the NVIDIA GPU): it would show a pending change that no restart brings.
///
/// A boot the helper did not run in keeps it, as with the MUX.
pub fn stale_request_without_mux(
    request: GpuBootMode,
    boot: Option<&GpuBootStatus>,
    display: Option<GpuBootReason>,
) -> Option<String> {
    if request != GpuBootMode::IgpuOnly {
        return None;
    }
    if let Some(reason) = display {
        return Some(format!(
            "the display of this start-up keeps the GPU modes off: {}",
            boot::reason_text(reason)
        ));
    }
    let skipped =
        boot.filter(|s| s.requested == GpuBootMode::IgpuOnly && s.applied == GpuBootMode::Hybrid)?;
    let reason = skipped.reason.unwrap_or(GpuBootReason::WriteFailed);
    Some(format!(
        "the start-up helper did not apply it: {}",
        boot::reason_text(reason)
    ))
}

/// At start: resets a firmware iGPU mode (`igpu_mode` 1 iGPU only or 2 Auto, GZ 65) that something
/// other than this daemon set in this boot, before the daemon (re)started. Left alone, the
/// firmware would eject the dGPU at the next adapter change while the desktop runs, and nothing
/// here would show or undo it. `igpu_mode` reads the value the kernel module last
/// wrote since it loaded (no firmware call); this daemon never writes it. The reset is a `gpu_mux`
/// `0` write, for which the kernel sends GZ 65(0) before GZ 42(0): only in a Hybrid boot, where
/// GZ 42(0) changes nothing, and never over a pending dGPU-only request. True if it wrote.
pub fn reset_firmware_igpu_mode(hw: &Hw, pending: &mut Pending) -> bool {
    // Only where GPU modes may be used at all (legion_control_core::support).
    if !hw.caps.gpu_modes.contains(&GpuMode::Hybrid) {
        return false;
    }
    let left = read::read_trimmed(&hw.sysfs.lcw_path(paths::IGPU_MODE));
    let Some(left) = left.filter(|v| matches!(v.as_str(), "1" | "2")) else {
        return false;
    };
    if pending.mux_requested == Some(GpuMode::Dgpu)
        || running_mux(&hw.sysfs).ok() != Some(GpuMode::Hybrid)
    {
        warn!(
            igpu_mode = left,
            "a firmware iGPU mode is set but this boot is not plain Hybrid; left alone"
        );
        return false;
    }
    match write_mux(hw, pending, GpuMode::Hybrid, GpuMode::Hybrid) {
        Ok(()) => {
            info!(
                igpu_mode = left,
                "firmware iGPU mode set outside this daemon reset to Hybrid"
            );
            true
        }
        Err(err) => {
            warn!(
                igpu_mode = left,
                "cannot reset the firmware iGPU mode: {err}"
            );
            // The attempt may have reached the firmware.
            true
        }
    }
}

/// Stores `mode` for the next start-ups. A failed save is an error: the start-up helper only sees
/// what is on disk, so `request` is then read back from there. That is the best guess, not proof:
/// a renamed file whose directory was not synced reads as stored (see [`plan`]).
pub fn save_request(
    state: &Store,
    request: &mut GpuBootMode,
    mode: GpuBootMode,
) -> Result<(), ControlError> {
    if let Err(err) = BootRequest::save(state, mode) {
        *request = BootRequest::load(state);
        return Err(ControlError::Io(format!(
            "cannot store the GPU mode for the next start-up: {err}"
        )));
    }
    *request = mode;
    info!(?mode, "GPU mode for the next start-ups stored");
    Ok(())
}

/// Chooses Hybrid-Auto, or plain Hybrid. The lock service only sees whether the file is there, and
/// so does everything here: after a failure the mode is what is on disk.
pub fn save_auto(state: &Store, on: bool) -> Result<(), ControlError> {
    let saved = if on {
        // A file that may not last is no choice.
        auto::Flag::set(state).inspect_err(|_| drop(auto::Flag::clear(state)))
    } else {
        auto::Flag::clear(state)
    };
    saved.map_err(|err| ControlError::Io(format!("cannot store the GPU mode: {err}")))?;
    info!(on, "Hybrid-Auto");
    Ok(())
}

/// Writes the MUX for the next boot and records it as pending unless it is the running mode. A
/// failure leaves the record, marked as unconfirmed if the firmware may hold the other mode.
fn write_mux(
    hw: &Hw,
    pending: &mut Pending,
    running: GpuMode,
    mode: GpuMode,
) -> Result<(), ControlError> {
    let value = if mode == GpuMode::Dgpu { "1" } else { "0" };
    if let Err(err) = setter::write_value(&hw.sysfs, Target::GpuMux, value) {
        // Any other error is the kernel module refusing the write before a firmware call.
        if matches!(err, ControlError::Io(_)) {
            pending.mux_failed(running, mode);
        }
        return Err(err);
    }
    pending.mux_written(running, mode);
    info!(
        ?mode,
        pending = pending.mux_requested.is_some(),
        "GPU MUX set (applies at the next boot)"
    );
    Ok(())
}

/// Ubuntu's `prime-select intel` blacklists the NVIDIA driver; a dGPU-only boot would leave the
/// panel without one. A missing file is no objection.
fn prime_select_blocks_nvidia(sysfs: &Sysfs) -> bool {
    read::read_trimmed(&sysfs.path(paths::PRIME_DISCRETE)).as_deref() == Some("off")
}

/// The MUX mode of the running boot.
pub fn running_mux(sysfs: &Sysfs) -> Result<GpuMode, ControlError> {
    match setter::read_value(sysfs, Target::GpuMux)?.as_str() {
        "0" => Ok(GpuMode::Hybrid),
        "1" => Ok(GpuMode::Dgpu),
        _ => Err(ControlError::Io("gpu_mux reads an unknown value".into())),
    }
}
