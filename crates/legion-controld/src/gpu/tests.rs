//! The GPU module against the fake 82RG tree, with a fake NVML (no real NVML call in tests).

use std::collections::VecDeque;
use std::fs;
use std::sync::{Arc, Mutex};

use legion_control_core::support;
use legion_control_core::{
    Capabilities, ControlError, DgpuPower, Feature, GpuAutoState, GpuAutoStatus, GpuBootMode,
    GpuBootReason, GpuBootStatus, GpuMode, GpuOverclock, State, paths, read,
};
use tempfile::TempDir;

use super::nvml::{Nvml, Offsets};
use super::*;
use crate::hooks::{Cause, Change};
use crate::setter::testing::{fake_82rg, fake_laptop, hw, put};
use crate::setter::{self, Request};

#[derive(Default)]
struct FakeNvml {
    calls: Mutex<Vec<(String, Offsets)>>,
    /// Replies for the next calls; an empty queue echoes the request.
    replies: Mutex<VecDeque<Result<Offsets, String>>>,
}

impl FakeNvml {
    /// The offsets of every call since the last `take`.
    fn take(&self) -> Vec<Offsets> {
        let calls = std::mem::take(&mut *self.calls.lock().unwrap());
        for (bus_id, _) in &calls {
            assert_eq!(bus_id, "0000:01:00.0");
        }
        calls.into_iter().map(|(_, offsets)| offsets).collect()
    }

    fn reply(&self, reply: Result<Offsets, String>) {
        self.replies.lock().unwrap().push_back(reply);
    }
}

impl Nvml for FakeNvml {
    fn set_offsets(&self, bus_id: &str, offsets: Offsets) -> Result<Offsets, String> {
        self.calls
            .lock()
            .unwrap()
            .push((bus_id.to_owned(), offsets));
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(offsets))
    }
}

fn offsets(core: i32, memory: i32) -> Offsets {
    Offsets {
        core_mhz: core,
        memory_mhz: memory,
    }
}

const USER_OC: Offsets = Offsets {
    core_mhz: 100,
    memory_mhz: 200,
};

struct Fixture {
    dir: TempDir,
    hw: Hw,
    nvml: Arc<FakeNvml>,
}

impl Fixture {
    fn new() -> Self {
        Self::build(true)
    }

    /// `nvml_loads`: whether the library can be opened. The start-up helper ran in this boot
    /// and Hybrid was asked for (the usual boot once installed).
    fn build(nvml_loads: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let sysfs = fake_82rg(&dir.path().join("sys"));
        Self::over(dir, sysfs, nvml_loads)
    }

    /// Another fake laptop of the core's `tests/models/`, as [`Self::new`] has the 82RG.
    fn of(model: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let sysfs = fake_laptop(model, &dir.path().join("sys"));
        Self::over(dir, sysfs, true)
    }

    fn over(dir: TempDir, sysfs: read::Sysfs, nvml_loads: bool) -> Self {
        put(&sysfs, paths::GPU_BOOT_STATUS, &status(NOT_REQUESTED));
        let mut hw = hw(sysfs, dir.path());
        let nvml = Arc::new(FakeNvml::default());
        let gpu = gpu_over(&dir, &hw.sysfs, &nvml, nvml_loads);
        let mut caps = (*hw.caps).clone();
        gpu.extend_capabilities(&hw.sysfs, &mut caps);
        hw.caps = Arc::new(caps);
        hw.gpu = Arc::new(gpu);
        Self { dir, hw, nvml }
    }

    /// The daemon restarted: a new module over the same stores, capabilities detected again.
    fn restart(&mut self) {
        let gpu = gpu_over(&self.dir, &self.hw.sysfs, &self.nvml, true);
        let mut caps = self.hw.sysfs.capabilities();
        gpu.extend_capabilities(&self.hw.sysfs, &mut caps);
        self.hw.caps = Arc::new(caps);
        self.hw.gpu = Arc::new(gpu);
    }

    /// A new boot: the MUX it runs, what the start-up helper decided (`None`: it did not run),
    /// the runtime store emptied; then the daemon starts.
    fn boot(&mut self, mux: &str, helper: Option<Helper>) {
        self.put_lcw(paths::GPU_MUX, &format!("{mux}\n"));
        self.start_up(helper);
    }

    /// A new boot as [`Self::boot`] has it, without touching the MUX (there may be none).
    fn start_up(&mut self, helper: Option<Helper>) {
        let file = self.hw.sysfs.path(paths::GPU_BOOT_STATUS);
        match helper {
            Some(helper) => put(&self.hw.sysfs, paths::GPU_BOOT_STATUS, &status(helper)),
            None => {
                let _ = fs::remove_file(file);
            }
        }
        let _ = fs::remove_dir_all(self.dir.path().join("run"));
        self.restart();
    }

    /// The user restarts: the firmware applies the last `gpu_mux` write, the display starts on
    /// the GPU it selects, and the real start-up helper decides the boot before the daemon starts.
    fn reboot(&mut self) {
        let mux = self.lcw(paths::GPU_MUX).trim().to_owned();
        let (dgpu_vga, igpu_vga) = if mux == "1" { ("1", "0") } else { ("0", "1") };
        for (dev, vga) in [
            (paths::DGPU_PCI.to_owned(), dgpu_vga),
            (format!("{}/0000:34:00.0", paths::PCI_DEVICES), igpu_vga),
        ] {
            put(
                &self.hw.sysfs,
                &format!("{dev}/boot_vga"),
                &format!("{vga}\n"),
            );
        }
        for file in [paths::GPU_BOOT_STATUS, paths::GPU_BOOT_MODPROBE] {
            let _ = fs::remove_file(self.hw.sysfs.path(file));
        }
        let stored = self
            .dir
            .path()
            .join("state")
            .join(crate::store::GPU_BOOT_FILE);
        if let Ok(text) = fs::read_to_string(stored) {
            let (dir, file) = (crate::store::SYSTEM_STATE_DIR, crate::store::GPU_BOOT_FILE);
            put(&self.hw.sysfs, &format!("{dir}/{file}"), &text);
        }
        let status = boot::Gate::new(self.dir.path().join("sys"))
            .run(|path, text| {
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, text)
            })
            .unwrap()
            .expect("a new boot is not decided yet");
        self.boot(
            &mux,
            Some((status.requested, status.applied, status.reason)),
        );
    }

    /// Puts a MUX change, a request and the flag of Hybrid-Auto in the stores, as an earlier
    /// change left them, and restarts the daemon over them.
    fn arrange(&mut self, mux_requested: Option<GpuMode>, request: GpuBootMode, auto: bool) {
        let mut pending = mux::Pending::default();
        pending.mux_requested = mux_requested;
        pending.save(&Store::new(self.dir.path().join("run")));
        BootRequest::save(&self.store(), request).unwrap();
        mux::save_auto(&self.store(), auto).unwrap();
        self.restart();
    }

    fn store(&self) -> Store {
        Store::new(self.dir.path().join("state"))
    }

    /// Hybrid-Auto is chosen, as the lock service sees it.
    fn auto(&self) -> bool {
        self.dir.path().join("state/gpu-auto.json").exists()
    }

    /// What the lock service reports (`None`: it does not run).
    fn lock_status(&self, state: Option<GpuAutoState>) {
        match state {
            Some(state) => {
                let status = GpuAutoStatus {
                    version: GpuAutoStatus::VERSION,
                    state,
                    reason: None,
                    holders: Vec::new(),
                    awake_ms: 0,
                };
                let json = serde_json::to_string(&status).unwrap();
                put(&self.hw.sysfs, paths::GPU_AUTO_STATUS, &json);
            }
            None => fs::remove_file(self.hw.sysfs.path(paths::GPU_AUTO_STATUS)).unwrap(),
        }
    }

    /// The stored request for the next start-ups, as the start-up helper reads it.
    fn request(&self) -> Option<GpuBootMode> {
        let text = fs::read_to_string(
            self.dir
                .path()
                .join("state")
                .join(crate::store::GPU_BOOT_FILE),
        )
        .ok()?;
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["version"], 1);
        serde_json::from_value(json["mode"].clone()).ok()
    }

    /// (running, pending) as the service reports them.
    fn modes(&self) -> (Option<GpuMode>, Option<GpuMode>) {
        let state = self.state();
        (state.gpu_mode, state.gpu_mode_pending)
    }

    /// The firmware's own iGPU switching is never used.
    fn untouched(&self) {
        assert_eq!(self.lcw(paths::IGPU_MODE), "0\n");
        assert_eq!(self.lcw(paths::DGPU_NOTIFY), "");
    }

    fn lcw(&self, attr: &str) -> String {
        fs::read_to_string(self.hw.sysfs.lcw_path(attr)).unwrap()
    }

    fn put_lcw(&self, attr: &str, value: &str) {
        put(
            &self.hw.sysfs,
            &format!("{}/{attr}", paths::LCW_WMI_DIR),
            value,
        );
    }

    /// Our kernel module bound with `force=1` on a model it does not know: the files of its WMI
    /// device as on the 82RG.
    fn bind_our_module(&self) {
        let reference = TempDir::new().unwrap();
        let from = fake_82rg(reference.path()).path(paths::LCW_WMI_DIR);
        let to = self.hw.sysfs.path(paths::LCW_WMI_DIR);
        fs::create_dir_all(&to).unwrap();
        for entry in fs::read_dir(from).unwrap().flatten() {
            if entry.file_type().unwrap().is_file() {
                fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }

    /// An attribute of our module that cannot be read, also by root: a directory in its place.
    fn unreadable_lcw(&self, attr: &str) {
        let path = self.hw.sysfs.lcw_path(attr);
        let _ = fs::remove_file(&path);
        fs::create_dir_all(path).unwrap();
    }

    /// The dGPU's runtime PM status, or `None`: the device left the PCI bus.
    fn dgpu(&self, status: Option<&str>) {
        let dir = paths::DGPU_PCI;
        match status {
            Some(status) => {
                put(&self.hw.sysfs, &format!("{dir}/class"), "0x030000\n");
                put(&self.hw.sysfs, &format!("{dir}/vendor"), "0x10de\n");
                put(
                    &self.hw.sysfs,
                    &format!("{dir}/power/runtime_status"),
                    &format!("{status}\n"),
                );
            }
            None => fs::remove_dir_all(self.hw.sysfs.path(dir)).unwrap(),
        }
    }

    fn state(&self) -> State {
        let mut state = self.hw.sysfs.state();
        self.hw.gpu.fill_state(&self.hw.sysfs, &mut state);
        state
    }

    /// One monitor read after `before`: returns whether the module wrote, and the new state.
    fn refresh(&self, cause: Cause, before: &State) -> bool {
        let after = self.state();
        let change = Change {
            cause,
            before,
            after: &after,
        };
        self.hw.gpu.on_refresh(&self.hw, &change)
    }

    fn mode(&self, mode: &str) -> Result<Outcome, ControlError> {
        setter::execute(&self.hw, &Request::GpuMode(mode.into()))
    }

    fn oc(&self, enabled: bool, core: u32, memory: u32) -> Result<Outcome, ControlError> {
        let oc = GpuOverclock {
            enabled,
            core_mhz: core,
            memory_mhz: memory,
        };
        setter::execute(&self.hw, &Request::GpuOverclock(oc))
    }

    fn thermal(&self, mode: &str) {
        setter::execute(&self.hw, &Request::ThermalMode(mode.into())).unwrap();
    }

    fn pending_file(&self) -> String {
        fs::read_to_string(
            self.dir
                .path()
                .join("run")
                .join(crate::store::GPU_PENDING_FILE),
        )
        .unwrap()
    }
}

/// (requested, applied, reason) of the start-up helper's status.
type Helper = (GpuBootMode, GpuBootMode, Option<GpuBootReason>);
const NOT_REQUESTED: Helper = (
    GpuBootMode::Hybrid,
    GpuBootMode::Hybrid,
    Some(GpuBootReason::NotRequested),
);
const APPLIED: Helper = (GpuBootMode::IgpuOnly, GpuBootMode::IgpuOnly, None);

fn skipped(reason: GpuBootReason) -> Helper {
    (GpuBootMode::IgpuOnly, GpuBootMode::Hybrid, Some(reason))
}

fn boot_status((requested, applied, reason): Helper) -> GpuBootStatus {
    GpuBootStatus {
        version: GpuBootStatus::VERSION,
        requested,
        applied,
        reason,
    }
}

fn status(helper: Helper) -> String {
    serde_json::to_string(&boot_status(helper)).unwrap()
}

fn igpu_unavailable(caps: &Capabilities) -> Option<&legion_control_core::Unavailable> {
    unavailable(caps, IGPU_ONLY)
}

fn unavailable<'a>(
    caps: &'a Capabilities,
    mode: &str,
) -> Option<&'a legion_control_core::Unavailable> {
    caps.unavailable
        .iter()
        .find(|u| u.feature == Feature::GpuMode && u.value.as_deref() == Some(mode))
}

fn gpu_over(dir: &TempDir, sysfs: &read::Sysfs, nvml: &Arc<FakeNvml>, loads: bool) -> Gpu {
    let nvml = nvml.clone();
    Gpu::with_nvml(
        sysfs,
        Store::new(dir.path().join("state")),
        Store::new(dir.path().join("run")),
        Box::new(move |_| {
            if loads {
                Ok(nvml.clone() as Arc<dyn Nvml>)
            } else {
                Err("cannot load libnvidia-ml.so.1".into())
            }
        }),
    )
}

fn not_supported(result: Result<Outcome, ControlError>) {
    assert!(
        matches!(result, Err(ControlError::NotSupported(_))),
        "{result:?}"
    );
}

// ---- MUX ----

#[test]
fn a_mux_change_is_pending_until_the_reboot_and_can_be_undone() {
    let mut f = Fixture::new();
    assert_eq!(f.mode("dgpu"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "1");
    // The kernel keeps reporting the mode of the running boot.
    f.put_lcw(paths::GPU_MUX, "0\n");
    let state = f.state();
    assert_eq!(state.gpu_mode, Some(GpuMode::Hybrid));
    assert_eq!(state.gpu_mode_pending, Some(GpuMode::Dgpu));
    assert!(f.pending_file().contains(r#""mux_requested": "dgpu""#));
    assert_eq!(
        f.hw.gpu.poll_interval(),
        None,
        "nothing to watch for a MUX change"
    );

    // A daemon restart keeps it (runtime store); a reboot empties that store.
    f.restart();
    assert_eq!(f.state().gpu_mode_pending, Some(GpuMode::Dgpu));

    // Undo: the running mode is written again and nothing is pending any more.
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "0");
    assert_eq!(f.state().gpu_mode_pending, None);
    assert!(f.pending_file().contains(r#""mux_requested": null"#));
    // Nothing left to take back.
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Unchanged));
    assert_eq!(
        f.request(),
        Some(GpuBootMode::Hybrid),
        "stored before the MUX moved to dGPU only"
    );
    f.untouched();
}

#[test]
fn hybrid_from_a_dgpu_only_boot() {
    let mut f = Fixture::new();
    f.boot("1", Some(NOT_REQUESTED));
    assert_eq!(f.modes(), (Some(GpuMode::Dgpu), None));

    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "0");
    f.put_lcw(paths::GPU_MUX, "1\n");
    assert_eq!(f.modes(), (Some(GpuMode::Dgpu), Some(GpuMode::Hybrid)));

    assert_eq!(f.request(), None, "Hybrid is what no request means");

    assert_eq!(f.mode("dgpu"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "1");
    assert_eq!(f.state().gpu_mode_pending, None);
    f.untouched();
}

/// The LenovoLegionLinux module bound after the start, which can move the MUX too: no mode is set
/// any more, also where the start-up capabilities offer it; Hybrid-Auto can still be left, which
/// writes no firmware setting. Bound at the start: no mode is offered.
#[test]
fn no_gpu_mode_while_the_lenovo_legion_linux_module_is_bound() {
    let mut f = Fixture::new();
    assert_eq!(f.mode("auto"), Ok(Outcome::Written));
    assert!(f.auto());
    legion_control_core::fake::bind_lll(&f.hw.sysfs);
    assert!(f.hw.caps.gpu_modes.contains(&GpuMode::Dgpu));
    for mode in ["dgpu", "igpu-only"] {
        match f.mode(mode) {
            Err(ControlError::NotSupported(reason)) => {
                assert!(reason.contains("LenovoLegionLinux"), "{reason}")
            }
            other => panic!("{mode}: {other:?}"),
        }
    }
    assert_eq!(f.lcw(paths::GPU_MUX).trim(), "0");
    // Leaving Hybrid-Auto for Hybrid writes no firmware setting.
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert!(!f.auto());
    assert_eq!(f.lcw(paths::GPU_MUX).trim(), "0");
    not_supported(f.mode("hybrid"));
    // At the next start no mode is offered.
    f.restart();
    assert!(f.hw.caps.gpu_modes.is_empty());
    not_supported(f.mode("auto"));
    assert_eq!(f.lcw(paths::GPU_MUX).trim(), "0");
}

#[test]
fn unknown_and_unoffered_modes_are_refused() {
    let f = Fixture::new();
    let err = f.mode("egpu").unwrap_err();
    assert!(matches!(err, ControlError::InvalidValue(_)), "{err:?}");
    // On a model it is not verified on, Hybrid-Auto is not offered, and cannot be asked for.
    let mut f = f;
    put(&f.hw.sysfs, paths::DMI_PRODUCT_NAME, "83DG\n");
    f.restart();
    assert!(!f.hw.caps.gpu_modes.contains(&GpuMode::Auto));
    not_supported(f.mode("auto"));
    assert!(!f.auto());
    f.untouched();
}

#[test]
fn the_wire_names_of_unavailable_modes() {
    for (mode, name) in [(GpuMode::IgpuOnly, IGPU_ONLY), (GpuMode::Auto, AUTO)] {
        assert_eq!(serde_json::to_value(mode).unwrap().as_str(), Some(name));
    }
}

// ---- iGPU only (start-up helper) ----

#[test]
fn igpu_only_is_offered_only_after_a_start_up_the_helper_decided() {
    use GpuMode::{Auto, Dgpu, Hybrid, IgpuOnly};
    let mut f = Fixture::new();
    // Hybrid was asked for: offered, after Hybrid.
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly, Dgpu]);
    assert_eq!(igpu_unavailable(&f.hw.caps), None);
    // An iGPU-only boot: offered (to keep it, or to come back to it).
    f.boot("0", Some(APPLIED));
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly, Dgpu]);
    // A dGPU-only boot, also when the helper skipped iGPU only because of it (the MUX was
    // switched in the firmware setup): the helper works, and choosing iGPU only moves the MUX.
    for helper in [NOT_REQUESTED, skipped(GpuBootReason::DisplayOnDgpu)] {
        f.boot("1", Some(helper));
        assert_eq!(
            f.hw.caps.gpu_modes,
            [Hybrid, Auto, IgpuOnly, Dgpu],
            "{helper:?}"
        );
        assert_eq!(igpu_unavailable(&f.hw.caps), None);
    }
    // The same with the MUX on Hybrid (say, started on a monitor wired to the NVIDIA GPU): still
    // offered, but the next start-up may leave it out again, so the reason is reported too.
    f.boot("0", Some(skipped(GpuBootReason::DisplayOnDgpu)));
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly, Dgpu]);
    let why = igpu_unavailable(&f.hw.caps).unwrap();
    assert_eq!(why.code, GpuBootReason::DisplayOnDgpu.code());
    assert_eq!(
        why.reason,
        "not applied at this start-up: the display started on the NVIDIA GPU"
    );

    // The helper did not run with nothing asked of it (right after installing): no failure,
    // just available after a restart.
    f.boot("0", None);
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, Dgpu]);
    let missing = igpu_unavailable(&f.hw.caps).unwrap();
    assert_eq!(missing.code, read::CODE_GPU_BOOT_AFTER_RESTART);
    assert!(missing.reason.contains("legion-control-gpu-boot.service"));
    not_supported(f.mode("igpu-only"));
    // It did not run although iGPU only was chosen (masked for this boot, or it failed).
    f.boot("0", Some(NOT_REQUESTED));
    f.mode("igpu-only").unwrap();
    f.boot("0", None);
    let missing = igpu_unavailable(&f.hw.caps).unwrap();
    assert_eq!(missing.code, read::CODE_GPU_BOOT_NOT_RUN);
    assert!(missing.reason.contains("legion-control-gpu-boot.service"));

    // A guard failed at this start-up: its reason is the code.
    for reason in GpuBootReason::ALL.into_iter().filter(|r| {
        !matches!(
            r,
            GpuBootReason::NotRequested | GpuBootReason::DisplayOnDgpu
        )
    }) {
        f.boot("0", Some(skipped(reason)));
        assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, Dgpu], "{reason:?}");
        let why = igpu_unavailable(&f.hw.caps).unwrap();
        assert_eq!(why.code, reason.code());
        assert!(why.reason.starts_with("not applied at this start-up: "));
    }

    // A laptop where the GPU may not be controlled: Hybrid alone, if anything.
    let dgpu = f.hw.sysfs.path(paths::DGPU_PCI);
    let away = f.dir.path().join("dgpu-away");
    fs::rename(&dgpu, &away).unwrap();
    f.boot("0", Some(NOT_REQUESTED));
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid]);
    assert_eq!(
        igpu_unavailable(&f.hw.caps).unwrap().code,
        support::CODE_GPU_NOT_FOUND
    );
    fs::rename(&away, &dgpu).unwrap();
    put(&f.hw.sysfs, paths::DMI_PRODUCT_NAME, "83DG\n");
    f.boot("0", Some(NOT_REQUESTED));
    assert!(f.hw.caps.gpu_modes.is_empty());
    assert_eq!(igpu_unavailable(&f.hw.caps), None);

    // Without the MUX there are no GPU modes, and no per-mode reasons either.
    fs::remove_file(f.hw.sysfs.lcw_path(paths::GPU_MUX)).unwrap();
    f.restart();
    assert!(f.hw.caps.gpu_modes.is_empty());
    assert!(
        f.hw.caps
            .unavailable
            .iter()
            .all(|u| u.feature != Feature::GpuMode || u.value.is_none())
    );
}

/// The start-up helper runs before a `/var` of its own is mounted: it finds no request and runs
/// Hybrid, although iGPU only was stored before this boot. iGPU only is then not offered, with a
/// reason of its own, and the start hook clears the request: no restart would bring it.
#[test]
fn igpu_only_stored_before_a_helper_that_could_not_read_it() {
    use GpuMode::{Auto, Dgpu, Hybrid, IgpuOnly};
    let mut f = Fixture::new();
    // Chosen in this boot: it applies at the next start-up.
    f.arrange(None, GpuBootMode::IgpuOnly, false);
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly, Dgpu]);
    assert_eq!(igpu_unavailable(&f.hw.caps), None);
    let before = f.state();
    assert!(!f.refresh(Cause::Start, &before));
    assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
    // Stored before this boot (long before any computer's last start).
    let request = f.dir.path().join("state").join(crate::store::GPU_BOOT_FILE);
    let long_ago = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(86_400);
    let age = |time| {
        fs::File::options()
            .write(true)
            .open(&request)
            .unwrap()
            .set_modified(time)
            .unwrap()
    };
    age(long_ago);
    f.restart();
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, Dgpu]);
    let why = igpu_unavailable(&f.hw.caps).unwrap();
    assert_eq!(why.code, read::CODE_GPU_BOOT_REQUEST_UNREAD);
    assert!(why.reason.starts_with("not applied at this start-up: "));
    let before = f.state();
    assert!(f.refresh(Cause::Start, &before));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    assert_eq!(f.modes(), (Some(Hybrid), None));
    // A helper that read it and applied it is no such case, however old the request.
    f.arrange(None, GpuBootMode::IgpuOnly, false);
    age(long_ago);
    f.boot("0", Some(APPLIED));
    assert_ne!(
        igpu_unavailable(&f.hw.caps).map(|u| u.code.as_str()),
        Some(read::CODE_GPU_BOOT_REQUEST_UNREAD)
    );
}

#[test]
fn running_and_next_mode_follow_the_mux_the_request_and_the_helper() {
    use GpuBootMode as B;
    use GpuMode::{Dgpu, Hybrid, IgpuOnly};
    let skip = skipped(GpuBootReason::DriverAlreadyLoaded);
    let on_dgpu = skipped(GpuBootReason::DisplayOnDgpu);
    // (gpu_mux, mux_requested, request, helper) -> (gpu_mode, gpu_mode_pending)
    type Row = (
        GpuMode,
        Option<GpuMode>,
        B,
        Option<Helper>,
        GpuMode,
        Option<GpuMode>,
    );
    #[rustfmt::skip]
    let rows: [Row; 16] = [
        (Hybrid, None,         B::Hybrid,   Some(NOT_REQUESTED), Hybrid,   None),
        (Hybrid, None,         B::IgpuOnly, Some(NOT_REQUESTED), Hybrid,   Some(IgpuOnly)),
        (Hybrid, Some(Dgpu),   B::Hybrid,   Some(NOT_REQUESTED), Hybrid,   Some(Dgpu)),
        (Hybrid, Some(Dgpu),   B::IgpuOnly, Some(NOT_REQUESTED), Hybrid,   Some(Dgpu)),
        (Hybrid, None,         B::Hybrid,   None,                Hybrid,   None),
        // The helper was masked for one boot; the choice still waits.
        (Hybrid, None,         B::IgpuOnly, None,                Hybrid,   Some(IgpuOnly)),
        // Skipped by a guard, before the Start hook clears the request.
        (Hybrid, None,         B::IgpuOnly, Some(skip),          Hybrid,   Some(IgpuOnly)),
        (Hybrid, None,         B::Hybrid,   Some(skip),          Hybrid,   None),
        (Hybrid, None,         B::IgpuOnly, Some(APPLIED),       IgpuOnly, None),
        (Hybrid, None,         B::Hybrid,   Some(APPLIED),       IgpuOnly, Some(Hybrid)),
        (Hybrid, Some(Dgpu),   B::Hybrid,   Some(APPLIED),       IgpuOnly, Some(Dgpu)),
        (Dgpu,   None,         B::Hybrid,   Some(NOT_REQUESTED), Dgpu,     None),
        (Dgpu,   Some(Hybrid), B::Hybrid,   Some(NOT_REQUESTED), Dgpu,     Some(Hybrid)),
        (Dgpu,   None,         B::IgpuOnly, Some(on_dgpu),       Dgpu,     None),
        (Dgpu,   Some(Hybrid), B::IgpuOnly, Some(on_dgpu),       Dgpu,     Some(IgpuOnly)),
        (Dgpu,   None,         B::Hybrid,   None,                Dgpu,     None),
    ];
    for (mux, mux_requested, request, helper, running, next) in rows {
        let mut pending = mux::Pending::default();
        pending.mux_requested = mux_requested;
        let boot = helper.map(boot_status);
        let mut state = State {
            gpu_mode: Some(mux),
            ..State::default()
        };
        mux::fill_state(&pending, request, false, boot.as_ref(), &mut state);
        let row = (mux, mux_requested, request, helper);
        assert_eq!(
            (state.gpu_mode, state.gpu_mode_pending),
            (Some(running), next),
            "{row:?}"
        );
        // With the flag of Hybrid-Auto, every Hybrid is one, running or next.
        let auto = |mode| if mode == Hybrid { GpuMode::Auto } else { mode };
        state.gpu_mode = Some(mux);
        mux::fill_state(&pending, request, true, boot.as_ref(), &mut state);
        assert_eq!(
            (state.gpu_mode, state.gpu_mode_pending),
            (Some(auto(running)), next.map(auto)),
            "{row:?}"
        );
    }
    // Without the MUX interface there is no GPU mode at all.
    let mut state = State::default();
    let boot = boot_status(APPLIED);
    mux::fill_state(
        &mux::Pending::default(),
        B::IgpuOnly,
        true,
        Some(&boot),
        &mut state,
    );
    assert_eq!((state.gpu_mode, state.gpu_mode_pending), (None, None));
}

#[test]
fn igpu_only_waits_for_the_restart_and_can_be_undone() {
    let mut f = Fixture::new();
    assert_eq!(f.mode("igpu-only"), Ok(Outcome::Written));
    assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), Some(GpuMode::IgpuOnly)));
    // The MUX is written back to the running Hybrid first (idempotent), nothing else.
    assert_eq!(f.lcw(paths::GPU_MUX), "0");
    f.put_lcw(paths::GPU_MUX, "0\n");
    assert_eq!(f.mode("igpu-only"), Ok(Outcome::Unchanged));
    assert_eq!(
        f.lcw(paths::GPU_MUX),
        "0\n",
        "already stored: nothing written"
    );
    assert_eq!(f.hw.gpu.poll_interval(), None);

    // A choice for the next start-ups: a daemon restart keeps it (state store).
    f.restart();
    assert_eq!(f.state().gpu_mode_pending, Some(GpuMode::IgpuOnly));

    // Undo.
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None));
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Unchanged));
    assert_eq!(f.lcw(paths::GPU_MUX), "0\n");
    f.untouched();
}

/// One situation a change can start from: the running MUX, the recorded MUX change, the stored
/// request, and the writes for Hybrid, iGPU only and dGPU only, in order.
type PlanRow = (
    GpuMode,
    Option<GpuMode>,
    GpuBootMode,
    [&'static [mux::Step]; 3],
);

/// Every situation × every target. Two rows hold the forbidden pair already (marked): no change
/// leaves it, but the firmware setup or a stale record can. Hybrid is stored before every move of
/// the MUX to dGPU only, also when it should be stored already.
#[rustfmt::skip]
const PLANS: [PlanRow; 8] = {
    use GpuBootMode::{Hybrid as RH, IgpuOnly as RI};
    use GpuMode::{Dgpu as D, Hybrid as H};
    use mux::Step::{Mux, Request};
    [
        (H, None,    RH, [&[],                     &[Mux(H), Request(RI)], &[Request(RH), Mux(D)]]),
        (H, None,    RI, [&[Request(RH)],          &[],                    &[Request(RH), Mux(D)]]),
        (H, Some(D), RH, [&[Mux(H)],               &[Mux(H), Request(RI)], &[]]),
        (H, Some(D), RI, [&[Mux(H), Request(RH)],  &[Mux(H)],              &[Request(RH)]]), // pair
        (D, None,    RH, [&[Mux(H)],               &[Mux(H), Request(RI)], &[]]),
        (D, None,    RI, [&[Mux(H), Request(RH)],  &[Mux(H)],              &[Request(RH)]]), // pair
        (D, Some(H), RH, [&[Mux(H)],               &[Mux(H), Request(RI)], &[Request(RH), Mux(D)]]),
        (D, Some(H), RI, [&[Mux(H), Request(RH)],  &[Mux(H)],              &[Request(RH), Mux(D)]]),
    ]
};
const TARGETS: [(GpuMode, &str); 4] = [
    (GpuMode::Hybrid, "hybrid"),
    (GpuMode::Auto, "auto"),
    (GpuMode::IgpuOnly, "igpu-only"),
    (GpuMode::Dgpu, "dgpu"),
];

/// The writes of [`PLANS`] for one target, with the flag of Hybrid-Auto as it is: Hybrid-Auto is
/// Hybrid with the flag as the last write, and the other two leave it alone.
fn expected(plans: [&[mux::Step]; 3], auto: bool, target: GpuMode) -> Vec<mux::Step> {
    let [hybrid, igpu_only, dgpu] = plans;
    let (writes, flag) = match target {
        GpuMode::Hybrid => (hybrid, auto.then_some(false)),
        GpuMode::Auto => (hybrid, (!auto).then_some(true)),
        GpuMode::IgpuOnly => (igpu_only, None),
        GpuMode::Dgpu => (dgpu, None),
    };
    let mut steps = writes.to_vec();
    steps.extend(flag.map(mux::Step::Auto));
    steps
}
const FORBIDDEN: (GpuMode, GpuBootMode) = (GpuMode::Dgpu, GpuBootMode::IgpuOnly);

/// The write that fails in one run of the matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Broken {
    Nothing,
    Mux,
    Store,
}

fn chmod(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Every running mode × pending change, request and flag × target, over real files: exactly the
/// expected writes, in order (a failed one stops the rest), the reported result, and a next boot
/// that never has the MUX on dGPU only with iGPU only stored.
#[test]
fn any_mode_can_be_chosen_from_any_other() {
    let running_modes = [
        (GpuMode::Hybrid, "0", NOT_REQUESTED),
        (GpuMode::IgpuOnly, "0", APPLIED),
        (GpuMode::Dgpu, "1", NOT_REQUESTED),
        (GpuMode::Dgpu, "1", skipped(GpuBootReason::DisplayOnDgpu)),
    ];
    for (running, mux, helper) in running_modes {
        for (running_mux, mux_requested, request, plans) in PLANS {
            if (running_mux == GpuMode::Dgpu) != (running == GpuMode::Dgpu) {
                continue;
            }
            for (target, auto) in TARGETS.into_iter().flat_map(|t| [(t, false), (t, true)]) {
                change(
                    (running, mux, helper),
                    (running_mux, mux_requested, request, auto),
                    target,
                    &expected(plans, auto, target.0),
                );
            }
        }
    }
}

/// One cell of the matrix above, with each kind of write working and failing.
fn change(
    (running, mux, helper): (GpuMode, &str, Helper),
    (running_mux, mux_requested, request, auto): (GpuMode, Option<GpuMode>, GpuBootMode, bool),
    (target, name): (GpuMode, &str),
    steps: &[mux::Step],
) {
    let mut pending = mux::Pending::default();
    pending.mux_requested = mux_requested;
    let planned = mux::plan(running_mux, &pending, request, auto, target);
    assert_eq!(planned, steps, "{mux_requested:?} {request:?} {target:?}");
    // With the firmware's MUX in doubt it is written for every target.
    pending.mux_unconfirmed = true;
    let planned = mux::plan(running_mux, &pending, request, auto, target);
    let next_request = match target {
        GpuMode::IgpuOnly => GpuBootMode::IgpuOnly,
        _ => GpuBootMode::Hybrid,
    };
    let store = mux::Step::Request(next_request);
    let mut repair = match target {
        GpuMode::Dgpu => vec![store, mux::Step::Mux(GpuMode::Dgpu)],
        _ if request == next_request => vec![mux::Step::Mux(GpuMode::Hybrid)],
        _ => vec![mux::Step::Mux(GpuMode::Hybrid), store],
    };
    repair.extend(steps.iter().filter(|s| matches!(s, mux::Step::Auto(_))));
    assert_eq!(planned, repair, "{mux_requested:?} {request:?} {target:?}");
    for broken in [Broken::Nothing, Broken::Mux, Broken::Store] {
        let case = format!(
            "{running:?} {helper:?}, {mux_requested:?}, {request:?} and auto {auto} -> \
             {target:?}, broken: {broken:?}"
        );
        let mut f = Fixture::new();
        f.boot(mux, Some(helper));
        f.arrange(mux_requested, request, auto);
        let mux_file = f.hw.sysfs.lcw_path(paths::GPU_MUX);
        let state_dir = f.dir.path().join("state");
        match broken {
            Broken::Nothing => {}
            Broken::Mux => chmod(&mux_file, 0o444),
            Broken::Store => chmod(&state_dir, 0o555),
        }
        let result = f.mode(name);
        chmod(&mux_file, 0o644);
        chmod(&state_dir, 0o755);

        // What the steps up to the broken one leave.
        let failed = steps.iter().position(|step| match step {
            mux::Step::Mux(_) => broken == Broken::Mux,
            mux::Step::Request(_) | mux::Step::Auto(_) => broken == Broken::Store,
        });
        let (mut written, mut flag) = (None, auto);
        let mut next = (mux_requested.unwrap_or(running_mux), request);
        for step in &steps[..failed.unwrap_or(steps.len())] {
            match *step {
                mux::Step::Mux(mode) => {
                    written = Some(if mode == GpuMode::Dgpu { "1" } else { "0" });
                    next.0 = mode;
                }
                mux::Step::Request(mode) => next.1 = mode,
                mux::Step::Auto(on) => flag = on,
            }
        }
        match (failed, steps.is_empty()) {
            (Some(_), _) => {
                assert!(matches!(result, Err(ControlError::Io(_))), "{case}");
            }
            (None, true) => assert_eq!(result, Ok(Outcome::Unchanged), "{case}"),
            (None, false) => assert_eq!(result, Ok(Outcome::Written), "{case}"),
        }
        // Our writes have no newline; the kernel's reading has one.
        let unwritten = format!("{mux}\n");
        assert_eq!(
            f.lcw(paths::GPU_MUX),
            written.unwrap_or(&unwritten),
            "{case}"
        );
        assert_eq!(f.request(), Some(next.1), "{case}");
        assert_eq!(f.auto(), flag, "{case}");
        let was_safe = (mux_requested.unwrap_or(running_mux), request) != FORBIDDEN;
        if was_safe || failed.is_none() {
            assert_ne!(next, FORBIDDEN, "{case}");
        }
        // A failed MUX write may have reached the firmware all the same.
        let in_doubt = failed.is_some_and(|at| match steps[at] {
            mux::Step::Mux(mode) => {
                if was_safe {
                    assert_ne!((mode, next.1), FORBIDDEN, "{case}");
                }
                mode != next.0
            }
            mux::Step::Request(_) | mux::Step::Auto(_) => false,
        });
        assert_eq!(f.state().gpu_mode_unconfirmed, in_doubt, "{case}");

        // `gpu_mux` keeps reading the running boot; the service reports the next one, the same
        // after it restarted. A running or next Hybrid is Hybrid-Auto while the flag is set.
        f.put_lcw(paths::GPU_MUX, &unwritten);
        let kind = |mode| match mode {
            GpuMode::Hybrid if flag => GpuMode::Auto,
            mode => mode,
        };
        let expected = match next {
            (GpuMode::Dgpu, _) => GpuMode::Dgpu,
            (_, request) => kind(request.gpu_mode()),
        };
        if failed.is_none() {
            assert_eq!(expected, target, "{case}");
        }
        let running = kind(running);
        let modes = (Some(running), (expected != running).then_some(expected));
        assert_eq!(f.modes(), modes, "{case}");
        f.restart();
        assert_eq!(f.modes(), modes, "{case}");
        f.untouched();
    }
}

/// The boot facts a change can leave, explored exhaustively with the real planner, record and
/// start hook. The daemon's knowledge and the truth are separate: either can be wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct World {
    running: GpuMode,
    /// What the firmware really does at the next boot.
    mux: GpuMode,
    /// The daemon's record of it (requested, unconfirmed), in memory and in the runtime store.
    record: (Option<GpuMode>, bool),
    stored_record: (Option<GpuMode>, bool),
    /// The daemon's copy of the request.
    request: GpuBootMode,
    /// The request's file as it reads now, and what a power cut leaves of it (a rename whose
    /// directory was not synced can be lost).
    file: GpuBootMode,
    disk: GpuBootMode,
}

impl World {
    fn boot(running: GpuMode, request: GpuBootMode) -> Self {
        Self {
            running,
            mux: running,
            record: (None, false),
            stored_record: (None, false),
            request,
            file: request,
            disk: request,
        }
    }

    fn pending(&self) -> mux::Pending {
        let mut pending = mux::Pending::default();
        (pending.mux_requested, pending.mux_unconfirmed) = self.record;
        pending
    }

    fn with(self, pending: &mux::Pending) -> Self {
        Self {
            record: (pending.mux_requested, pending.mux_unconfirmed),
            ..self
        }
    }

    /// `mode` is stored: (the world after a save that worked, the ones after a failed save).
    fn save(self, mode: GpuBootMode) -> (Self, Vec<Self>) {
        let done = Self {
            request: mode,
            file: mode,
            disk: mode,
            ..self
        };
        // Failed before the rename, or after it without (or with) the rename reaching the disk;
        // then the file is read back, which can fail as well (and reads as Hybrid).
        let renamed = Self { file: mode, ..self };
        let on_disk = Self {
            disk: mode,
            ..renamed
        };
        let failed = [self, renamed, on_disk]
            .into_iter()
            .flat_map(|w| [w.file, GpuBootMode::Hybrid].map(|request| Self { request, ..w }))
            .collect();
        (done, failed)
    }

    /// `gpu_mux` is written: (the world after a write that worked, the ones after a failed one,
    /// which may have reached the firmware all the same).
    fn write_mux(self, mode: GpuMode) -> (Self, Vec<Self>) {
        let mut written = self.pending();
        written.mux_written(self.running, mode);
        let mut failed = self.pending();
        failed.mux_failed(self.running, mode);
        let reached = Self { mux: mode, ..self };
        (
            reached.with(&written),
            vec![self.with(&failed), reached.with(&failed)],
        )
    }

    /// The daemon starts: the record from the runtime store, the request from its file (Hybrid if
    /// it cannot be read), then the Start hook, whose save may fail.
    fn start(self) -> Vec<Self> {
        let mut worlds = Vec::new();
        for request in [self.file, GpuBootMode::Hybrid] {
            let w = Self {
                record: self.stored_record,
                request,
                ..self
            };
            let state = State {
                gpu_mode: Some(w.running),
                ..State::default()
            };
            worlds.push(w);
            if mux::stale_request(w.request, &w.pending(), None, &state, true).is_some() {
                let (done, failed) = w.save(GpuBootMode::Hybrid);
                worlds.push(done);
                worlds.extend(failed);
            }
        }
        worlds
    }
}

/// No sequence of changes, failed writes (also ones that took effect although they reported an
/// error), a request file that differs from the daemon's copy (not synced, not readable), lost or
/// stale runtime records, daemon restarts, crashes between two writes, reboots and power cuts
/// reaches a next boot with the MUX on dGPU only and iGPU only stored.
#[test]
fn no_sequence_of_failures_reaches_the_forbidden_next_boot() {
    let mut open = vec![
        World::boot(GpuMode::Hybrid, GpuBootMode::Hybrid),
        World::boot(GpuMode::Dgpu, GpuBootMode::Hybrid),
    ];
    let mut seen = std::collections::HashSet::new();
    while let Some(w) = open.pop() {
        if !seen.insert(w) {
            continue;
        }
        assert_ne!((w.mux, w.file), FORBIDDEN, "{w:?}");
        assert_ne!((w.mux, w.disk), FORBIDDEN, "after a power cut: {w:?}");
        // A restart or a power cut, the daemon starting again, the record saved or lost (at any
        // time, so also not saved), the file written out by the kernel.
        for request in [w.file, w.disk] {
            open.extend(World::boot(w.mux, request).start());
        }
        open.extend(w.start());
        for stored_record in [w.record, (None, false)] {
            open.push(World { stored_record, ..w });
        }
        open.push(World { disk: w.file, ..w });
        // The flag of Hybrid-Auto has no part in it, whatever it is and whether it can be written.
        for ((target, _), auto) in TARGETS.into_iter().flat_map(|t| [(t, false), (t, true)]) {
            let mut now = w;
            for step in mux::plan(w.running, &w.pending(), w.request, auto, target) {
                let (done, failed) = match step {
                    mux::Step::Mux(mode) => now.write_mux(mode),
                    mux::Step::Request(mode) => now.save(mode),
                    mux::Step::Auto(_) => continue,
                };
                // A failed write ends the change; a crash can end it after one that worked.
                open.extend(failed);
                open.push(done);
                now = done;
            }
        }
    }
    // Both running modes, every next boot that is allowed, and each way to be wrong about it.
    for running in [GpuMode::Hybrid, GpuMode::Dgpu] {
        for next in [
            (GpuMode::Hybrid, GpuBootMode::Hybrid),
            (GpuMode::Hybrid, GpuBootMode::IgpuOnly),
            (GpuMode::Dgpu, GpuBootMode::Hybrid),
        ] {
            assert!(
                seen.iter()
                    .any(|w| w.running == running && (w.mux, w.file) == next),
                "{running:?} {next:?}"
            );
        }
        let seen = || seen.iter().filter(|w| w.running == running);
        assert!(seen().any(|w| w.request != w.file));
        assert!(seen().any(|w| w.file != w.disk));
        assert!(seen().any(|w| w.record.1 && w.mux != w.record.0.unwrap_or(running)));
    }
}

/// The request's directory cannot be synced, so a power cut can bring the old file back: dGPU only
/// is refused every time, not only the first.
#[test]
fn dgpu_only_waits_for_a_request_that_is_safely_stored() {
    let mut f = Fixture::new();
    f.mode("igpu-only").unwrap();
    f.boot("0", Some(APPLIED));
    let state_dir = f.dir.path().join("state");
    // Files can be renamed in it, but it cannot be opened for the sync.
    chmod(&state_dir, 0o300);
    for attempt in 1..=3 {
        let result = f.mode("dgpu");
        assert!(matches!(result, Err(ControlError::Io(_))), "{attempt}");
        assert_eq!(f.lcw(paths::GPU_MUX), "0\n", "{attempt}");
    }
    // Also after the daemon restarted and read the renamed file as stored.
    f.restart();
    assert!(f.mode("dgpu").is_err());
    assert_eq!(f.lcw(paths::GPU_MUX), "0\n");
    chmod(&state_dir, 0o700);
    assert_eq!(f.mode("dgpu"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "1");
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    f.untouched();
}

#[test]
fn dgpu_only_replaces_a_request_that_could_not_be_read() {
    let mut f = Fixture::new();
    f.mode("igpu-only").unwrap();
    let file = f.dir.path().join("state").join(crate::store::GPU_BOOT_FILE);
    chmod(&file, 0o000);
    // The daemon takes the unreadable request for Hybrid; the file still says iGPU only.
    f.restart();
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None));
    assert_eq!(f.mode("dgpu"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "1");
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
}

/// A `gpu_mux` write can fail after it reached the firmware, so the next boot is in doubt until
/// one works: every mode writes it again, also the one that seems to be set.
#[test]
fn a_failed_mux_write_is_repaired_by_any_choice() {
    // (running MUX, the choice whose write fails)
    for (mux, failing) in [("1", "igpu-only"), ("1", "hybrid"), ("0", "dgpu")] {
        for (target, name) in TARGETS {
            let case = format!("{mux}: {failing} failed, then {name}");
            let mut f = Fixture::new();
            f.boot(mux, Some(NOT_REQUESTED));
            let running = f.state().gpu_mode.unwrap();
            let file = f.hw.sysfs.lcw_path(paths::GPU_MUX);
            chmod(&file, 0o444);
            assert!(matches!(f.mode(failing), Err(ControlError::Io(_))));
            chmod(&file, 0o644);
            // What is recorded stays, marked as in doubt, also after a daemon restart.
            for _ in 0..2 {
                assert_eq!(f.modes(), (Some(running), None), "{case}");
                assert!(f.state().gpu_mode_unconfirmed, "{case}");
                f.restart();
            }

            assert_eq!(f.mode(name), Ok(Outcome::Written), "{case}");
            let written = if target == GpuMode::Dgpu { "1" } else { "0" };
            assert_eq!(f.lcw(paths::GPU_MUX), written, "{case}");
            f.put_lcw(paths::GPU_MUX, &format!("{mux}\n"));
            // Hybrid-Auto runs at once in a Hybrid boot.
            let running = match (running, target) {
                (GpuMode::Hybrid, GpuMode::Auto) => GpuMode::Auto,
                _ => running,
            };
            let next = (target != running).then_some(target);
            assert_eq!(f.modes(), (Some(running), next), "{case}");
            assert!(!f.state().gpu_mode_unconfirmed, "{case}");
            if next.is_none() {
                assert_eq!(f.mode(name), Ok(Outcome::Unchanged), "{case}");
            }
            f.untouched();
        }
    }

    // Writing the mode that is recorded already puts nothing in doubt when it fails...
    let mut f = Fixture::new();
    let file = f.hw.sysfs.lcw_path(paths::GPU_MUX);
    chmod(&file, 0o444);
    assert!(f.mode("igpu-only").is_err());
    assert!(!f.state().gpu_mode_unconfirmed);
    // ...and a reboot settles it.
    assert!(f.mode("dgpu").is_err());
    assert!(f.state().gpu_mode_unconfirmed);
    chmod(&file, 0o644);
    f.boot("1", Some(NOT_REQUESTED));
    assert_eq!(f.modes(), (Some(GpuMode::Dgpu), None));
    assert!(!f.state().gpu_mode_unconfirmed);
}

/// Every directed pair through a restart with the real start-up helper: one choice, one
/// restart, and the chosen mode runs.
#[test]
fn one_restart_brings_any_chosen_mode() {
    for (from, from_name) in TARGETS {
        for (to, to_name) in TARGETS.into_iter().filter(|&(to, _)| to != from) {
            let mut f = Fixture::new();
            if from != GpuMode::Hybrid {
                f.mode(from_name).unwrap();
                f.reboot();
            }
            assert_eq!(f.modes(), (Some(from), None), "{from:?} -> {to:?}");
            assert_eq!(f.mode(to_name), Ok(Outcome::Written), "{from:?} -> {to:?}");
            f.reboot();
            assert_eq!(f.modes(), (Some(to), None), "{from:?} -> {to:?}");
            // The start hook finds nothing to clear.
            assert!(!f.refresh(Cause::Start, &f.state()), "{from:?} -> {to:?}");
            assert_eq!(f.modes(), (Some(to), None), "{from:?} -> {to:?}");
            f.untouched();
        }
    }
}

#[test]
fn igpu_only_takes_back_a_dgpu_request_whose_record_was_lost() {
    let mut f = Fixture::new();
    assert_eq!(f.mode("dgpu"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "1");
    // The runtime record is gone (a failed save, or an uninstall and install in this session)
    // and the daemon restarted: `gpu_mux` still reads the running Hybrid.
    fs::remove_file(
        f.dir
            .path()
            .join("run")
            .join(crate::store::GPU_PENDING_FILE),
    )
    .unwrap();
    f.restart();
    f.put_lcw(paths::GPU_MUX, "0\n");
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None));
    // iGPU only writes the MUX back to Hybrid anyway, before it is stored.
    assert_eq!(f.mode("igpu-only"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "0");
    assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
    f.untouched();
}

#[test]
fn from_an_igpu_only_boot() {
    let mut f = Fixture::new();
    f.mode("igpu-only").unwrap();
    f.boot("0", Some(APPLIED));
    // No driver bound, the root port cut the power.
    put(
        &f.hw.sysfs,
        &format!("{}/power_state", paths::DGPU_PCI),
        "D3cold\n",
    );
    let state = f.state();
    assert_eq!(state.dgpu, DgpuPower::Off);
    assert_eq!(
        (state.gpu_mode, state.gpu_mode_pending),
        (Some(GpuMode::IgpuOnly), None)
    );
    // No NVIDIA driver, so no clock offsets.
    assert_eq!(f.hw.caps.gpu_overclock, None);
    let oc =
        f.hw.caps
            .unavailable
            .iter()
            .find(|u| u.feature == Feature::GpuOverclock)
            .unwrap();
    assert_eq!(oc.code, read::CODE_DRIVER_NOT_LOADED);
    assert_eq!(f.state().gpu_overclock, None);

    // Back to Hybrid: pending until the restart, no MUX write.
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "0\n");
    assert_eq!(f.modes(), (Some(GpuMode::IgpuOnly), Some(GpuMode::Hybrid)));
    assert_eq!(f.mode("igpu-only"), Ok(Outcome::Written));
    f.put_lcw(paths::GPU_MUX, "0\n");
    assert_eq!(f.modes(), (Some(GpuMode::IgpuOnly), None));
    // Straight to dGPU only: the GPU is on the bus, only without a driver. The next boot loads
    // the driver again.
    assert_eq!(f.mode("dgpu"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "1");
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    f.put_lcw(paths::GPU_MUX, "0\n");
    assert_eq!(f.modes(), (Some(GpuMode::IgpuOnly), Some(GpuMode::Dgpu)));
    // The banner's Undo asks for the running mode: the MUX request is taken back too.
    assert_eq!(f.mode("igpu-only"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX), "0");
    assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
    assert_eq!(f.modes(), (Some(GpuMode::IgpuOnly), None));
    f.untouched();
}

#[test]
fn dgpu_only_needs_the_nvidia_gpu_and_its_driver() {
    let f = Fixture::new();
    // Missing from the bus (ejected by the firmware, say): the panel could stay dark.
    f.dgpu(None);
    not_supported(f.mode("dgpu"));
    f.dgpu(Some("suspended"));
    // prime-select intel blocks the driver.
    put(&f.hw.sysfs, paths::PRIME_DISCRETE, "off\n");
    not_supported(f.mode("dgpu"));
    assert_eq!(f.lcw(paths::GPU_MUX), "0\n");
    // Refused before any write: a stored iGPU-only request stays too.
    f.mode("igpu-only").unwrap();
    f.put_lcw(paths::GPU_MUX, "0\n");
    not_supported(f.mode("dgpu"));
    assert_eq!(f.lcw(paths::GPU_MUX), "0\n");
    assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
    put(&f.hw.sysfs, paths::PRIME_DISCRETE, "on-demand\n");
    assert_eq!(f.mode("dgpu"), Ok(Outcome::Written));
}

#[test]
fn the_start_hook_clears_a_request_that_cannot_apply() {
    let mut f = Fixture::new();
    f.mode("igpu-only").unwrap();
    // The MUX was switched to dGPU only in the firmware setup: the helper skipped this boot.
    f.boot("1", Some(skipped(GpuBootReason::DisplayOnDgpu)));
    let before = f.state();
    assert!(f.refresh(Cause::Start, &before));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    assert_eq!(f.modes(), (Some(GpuMode::Dgpu), None));
    // Only once.
    f.restart();
    assert!(!f.refresh(Cause::Start, &f.state()));

    // A guard failed in a Hybrid boot: no pending change that no restart brings.
    f.boot("0", Some(NOT_REQUESTED));
    f.mode("igpu-only").unwrap();
    f.boot("0", Some(skipped(GpuBootReason::DriverAlreadyLoaded)));
    let before = f.state();
    assert_eq!(before.gpu_mode_pending, Some(GpuMode::IgpuOnly));
    // Polls and resumes leave it to the start.
    assert!(!f.refresh(Cause::Poll, &before));
    assert!(f.refresh(Cause::Start, &before));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None));

    // The helper did not run (masked for one boot): the choice stays, still pending.
    f.boot("0", Some(NOT_REQUESTED));
    f.mode("igpu-only").unwrap();
    f.boot("0", None);
    assert!(!f.refresh(Cause::Start, &f.state()));
    assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), Some(GpuMode::IgpuOnly)));
    // Hybrid is always offered, so it can be undone.
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));

    // A dGPU-only boot with a Hybrid request: nothing to clear.
    f.boot("1", Some(NOT_REQUESTED));
    assert!(!f.refresh(Cause::Start, &f.state()));
    f.untouched();
}

#[test]
fn the_start_hook_keeps_igpu_only_chosen_in_a_dgpu_only_boot() {
    for helper in [NOT_REQUESTED, skipped(GpuBootReason::DisplayOnDgpu)] {
        let mut f = Fixture::new();
        f.boot("1", Some(helper));
        assert_eq!(f.mode("igpu-only"), Ok(Outcome::Written));
        f.put_lcw(paths::GPU_MUX, "1\n");
        let chosen = (Some(GpuMode::Dgpu), Some(GpuMode::IgpuOnly));
        assert_eq!(f.modes(), chosen);
        // The daemon restarts in the same boot (an upgrade, a crash): the MUX change is pending,
        // so the next boot can apply the request.
        f.restart();
        assert!(!f.refresh(Cause::Start, &f.state()), "{helper:?}");
        assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
        assert_eq!(f.modes(), chosen);

        // Without the record the next MUX counts as the running dGPU only: cleared.
        fs::remove_file(
            f.dir
                .path()
                .join("run")
                .join(crate::store::GPU_PENDING_FILE),
        )
        .unwrap();
        f.restart();
        assert!(f.refresh(Cause::Start, &f.state()), "{helper:?}");
        assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
        assert_eq!(f.modes(), (Some(GpuMode::Dgpu), None));
    }
}

#[test]
fn what_the_start_hook_clears() {
    use GpuMode::{Dgpu, Hybrid, IgpuOnly};
    let on_dgpu = skipped(GpuBootReason::DisplayOnDgpu);
    let failed = skipped(GpuBootReason::DriverAlreadyLoaded);
    // (running, mux_requested, helper) with iGPU only stored -> cleared
    #[rustfmt::skip]
    let rows = [
        (Dgpu,     None,         Some(NOT_REQUESTED), true),
        (Dgpu,     None,         Some(on_dgpu),       true),
        (Dgpu,     None,         None,                true),
        (Dgpu,     Some(Hybrid), Some(NOT_REQUESTED), false),
        (Dgpu,     Some(Hybrid), Some(on_dgpu),       false),
        (Dgpu,     Some(Hybrid), Some(failed),        true),
        (Hybrid,   None,         Some(NOT_REQUESTED), false),
        (Hybrid,   None,         None,                false),
        (Hybrid,   None,         Some(on_dgpu),       false),
        (Hybrid,   None,         Some(failed),        true),
        (IgpuOnly, None,         Some(APPLIED),       false),
        // Never left by a change; a stale record could show it.
        (Hybrid,   Some(Dgpu),   Some(NOT_REQUESTED), true),
        (IgpuOnly, Some(Dgpu),   Some(APPLIED),       true),
    ];
    for (running, mux_requested, helper, cleared) in rows {
        let mut pending = mux::Pending::default();
        pending.mux_requested = mux_requested;
        let boot = helper.map(boot_status);
        let state = State {
            gpu_mode: Some(running),
            ..State::default()
        };
        let stale = |request, mux| {
            mux::stale_request(request, &pending, boot.as_ref(), &state, mux).is_some()
        };
        let row = (running, mux_requested, helper);
        assert_eq!(stale(GpuBootMode::IgpuOnly, true), cleared, "{row:?}");
        assert!(stale(GpuBootMode::IgpuOnly, false), "no MUX: {row:?}");
        assert!(!stale(GpuBootMode::Hybrid, true), "{row:?}");
    }
}

#[test]
fn without_the_mux_interface_the_start_hook_clears_igpu_only() {
    let mut f = Fixture::new();
    f.mode("igpu-only").unwrap();
    f.boot("0", Some(APPLIED));
    // After a kernel update the module failed to build or load: the helper (which does not
    // need it) blocked the driver again, and the app cannot choose Hybrid.
    fs::remove_dir_all(f.hw.sysfs.path(paths::LCW_WMI_DIR)).unwrap();
    f.restart();
    assert!(f.hw.caps.gpu_modes.is_empty());
    not_supported(f.mode("hybrid"));
    // So the start clears the request: the next boot loads the NVIDIA driver again.
    let before = f.state();
    assert!(f.refresh(Cause::Start, &before));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    assert!(!f.refresh(Cause::Start, &f.state()), "only once");
}

/// The LenovoLegionLinux module bound at the start: udev loaded it after the start-up helper,
/// which runs before udev and so applied iGPU only. No mode can be chosen then, also not Hybrid,
/// so the start clears the request, and the log says why: that module, not a missing MUX. The
/// same without the MUX.
#[test]
fn the_start_clears_igpu_only_while_the_lenovo_legion_linux_module_is_bound() {
    for listed in [false, true] {
        let mut f = if listed {
            Fixture::of(LISTED)
        } else {
            Fixture::new()
        };
        assert_eq!(f.mode("igpu-only"), Ok(Outcome::Written), "{listed}");
        legion_control_core::fake::bind_lll(&f.hw.sysfs);
        f.start_up(Some(APPLIED));
        assert!(f.hw.caps.gpu_modes.is_empty(), "{listed}");
        assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly), "{listed}");
        let before = f.state();
        let why = {
            let change = Change {
                cause: Cause::Start,
                before: &before,
                after: &before,
            };
            let inner = f.hw.gpu.lock();
            f.hw.gpu.stale_reason(&inner, &f.hw, &change)
        };
        let why = why.unwrap();
        assert!(
            why.contains("LenovoLegionLinux") && !why.contains("MUX"),
            "{listed}: {why}"
        );
        assert!(f.refresh(Cause::Start, &before), "{listed}");
        assert_eq!(f.request(), Some(GpuBootMode::Hybrid), "{listed}");
        assert!(!f.refresh(Cause::Start, &f.state()), "{listed}: only once");
    }
    // Hybrid stored: nothing to clear, with that module bound or not.
    let mut f = Fixture::new();
    legion_control_core::fake::bind_lll(&f.hw.sysfs);
    f.start_up(Some(NOT_REQUESTED));
    assert!(!f.refresh(Cause::Start, &f.state()));
    assert_eq!(f.request(), None);
}

#[test]
fn the_start_resets_a_firmware_igpu_mode_an_earlier_version_left() {
    for left in ["1", "2"] {
        let mut f = Fixture::new();
        // The earlier daemon wrote the firmware's iGPU mode in this boot, then an upgrade
        // restarted the daemon (the kernel module stayed loaded).
        f.put_lcw(paths::IGPU_MODE, &format!("{left}\n"));
        f.restart();
        assert!(f.refresh(Cause::Start, &f.state()), "{left}");
        // Reset through the MUX (the kernel sends GZ 65(0) first); igpu_mode itself untouched.
        assert_eq!(f.lcw(paths::GPU_MUX), "0", "{left}");
        assert_eq!(f.lcw(paths::IGPU_MODE), format!("{left}\n"));
        assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None));
        // What the kernel then reports: nothing more to do, and only at the start.
        f.put_lcw(paths::IGPU_MODE, "0\n");
        f.put_lcw(paths::GPU_MUX, "0\n");
        assert!(!f.refresh(Cause::Start, &f.state()));
        f.put_lcw(paths::IGPU_MODE, &format!("{left}\n"));
        assert!(!f.refresh(Cause::Poll, &f.state()));
        assert_eq!(f.lcw(paths::GPU_MUX), "0\n");
    }

    // Never in a dGPU-only boot (GZ 42(0) would switch the MUX), never over a pending dGPU-only
    // request, and not without a value written by the module (ENODATA reads as nothing).
    let mut f = Fixture::new();
    f.boot("1", Some(NOT_REQUESTED));
    f.put_lcw(paths::IGPU_MODE, "2\n");
    assert!(!f.refresh(Cause::Start, &f.state()));
    assert_eq!(f.lcw(paths::GPU_MUX), "1\n");
    let mut f = Fixture::new();
    f.mode("dgpu").unwrap();
    f.put_lcw(paths::GPU_MUX, "0\n");
    f.put_lcw(paths::IGPU_MODE, "1\n");
    f.restart();
    assert!(!f.refresh(Cause::Start, &f.state()));
    assert_eq!(f.lcw(paths::GPU_MUX), "0\n");
    assert_eq!(f.state().gpu_mode_pending, Some(GpuMode::Dgpu));
    fs::remove_file(f.hw.sysfs.lcw_path(paths::IGPU_MODE)).unwrap();
    assert!(!f.refresh(Cause::Start, &f.state()));
}

#[test]
fn a_corrupt_request_means_hybrid() {
    let mut f = Fixture::new();
    let file = f.dir.path().join("state").join(crate::store::GPU_BOOT_FILE);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    for text in [
        "{not json",
        r#"{"version":1,"mode":"dgpu"}"#,
        r#"{"version":2,"mode":"igpu-only"}"#,
    ] {
        fs::write(&file, text).unwrap();
        f.restart();
        assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None), "{text}");
    }
}

#[test]
fn an_inconsistent_pending_file_is_ignored() {
    let mut f = Fixture::new();
    let run = f.dir.path().join("run");
    fs::create_dir_all(&run).unwrap();
    let file = run.join(crate::store::GPU_PENDING_FILE);
    for text in [
        r#"{"version":1,"mux_requested":"auto"}"#,
        r#"{"version":1,"mux_requested":"igpu-only"}"#,
        r#"{"version":2,"mux_requested":"dgpu"}"#,
        "{not json",
    ] {
        fs::write(&file, text).unwrap();
        f.restart();
        let state = f.state();
        assert_eq!(state.gpu_mode_pending, None, "{text}");
        assert_eq!(state.gpu_mode, Some(GpuMode::Hybrid), "{text}");
    }
    // The fields of the old runtime iGPU path are ignored.
    fs::write(
        &file,
        r#"{"version":1,"mux_requested":"dgpu","igpu_mode":"auto","dgpu_notified_absent":true}"#,
    )
    .unwrap();
    f.restart();
    assert_eq!(f.state().gpu_mode_pending, Some(GpuMode::Dgpu));
}

// ---- Hybrid-Auto ----

#[test]
fn hybrid_auto_is_offered_on_verified_models_with_the_mux() {
    let mut f = Fixture::new();
    // Whatever the boot, next to Hybrid, and marked as the lock (not the firmware's eject).
    for (mux, helper) in [
        ("0", Some(NOT_REQUESTED)),
        ("0", Some(APPLIED)),
        ("0", None),
        ("1", Some(NOT_REQUESTED)),
    ] {
        f.boot(mux, helper);
        assert_eq!(f.hw.caps.gpu_modes[..2], [GpuMode::Hybrid, GpuMode::Auto]);
        assert!(f.hw.caps.gpu_auto_lock);
        assert_eq!(unavailable(&f.hw.caps, AUTO), None);
    }
    // The NVIDIA GPU gone from the bus: Hybrid alone, so a chosen Hybrid-Auto can be left.
    let dgpu = f.hw.sysfs.path(paths::DGPU_PCI);
    let away = f.dir.path().join("dgpu-away");
    fs::rename(&dgpu, &away).unwrap();
    f.restart();
    assert_eq!(f.hw.caps.gpu_modes, [GpuMode::Hybrid]);
    assert!(f.hw.caps.gpu_auto_lock, "still not the firmware's eject");
    for mode in [AUTO, IGPU_ONLY, "dgpu"] {
        let why = unavailable(&f.hw.caps, mode).unwrap();
        assert_eq!(why.code, support::CODE_GPU_NOT_FOUND, "{mode}");
    }
    // The last boot above was dGPU only: Hybrid moves the MUX back.
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert_eq!(f.lcw(paths::GPU_MUX).trim(), "0");
    assert!(f.mode("dgpu").is_err());
    fs::rename(&away, &dgpu).unwrap();
    // Another graphics card, or another model: no GPU mode at all.
    for (file, value, code) in [
        (
            format!("{}/device", paths::DGPU_PCI),
            "0x2520\n",
            support::CODE_OTHER_GPU,
        ),
        (
            paths::DMI_PRODUCT_NAME.to_owned(),
            "83DG\n",
            support::CODE_NOT_TESTED,
        ),
    ] {
        put(&f.hw.sysfs, &file, value);
        f.restart();
        assert!(f.hw.caps.gpu_modes.is_empty(), "{value}");
        let why =
            f.hw.caps
                .unavailable
                .iter()
                .find(|u| u.feature == Feature::GpuMode && u.value.is_none());
        assert_eq!(why.unwrap().code, code, "{value}");
        assert_eq!(unavailable(&f.hw.caps, AUTO), None, "{value}");
    }
}

#[test]
fn hybrid_and_hybrid_auto_switch_at_once_and_never_touch_the_mux() {
    let mut f = Fixture::new();
    // A write would fail, and so would the change.
    let mux = f.hw.sysfs.lcw_path(paths::GPU_MUX);
    chmod(&mux, 0o444);
    for _ in 0..2 {
        assert_eq!(f.mode("auto"), Ok(Outcome::Written));
        assert_eq!(f.modes(), (Some(GpuMode::Auto), None));
        assert_eq!(f.mode("auto"), Ok(Outcome::Unchanged));
        // Kept by a daemon restart and a reboot.
        f.restart();
        assert_eq!(f.modes(), (Some(GpuMode::Auto), None));
        chmod(&mux, 0o644);
        f.boot("0", Some(NOT_REQUESTED));
        chmod(&mux, 0o444);
        assert_eq!(f.modes(), (Some(GpuMode::Auto), None));

        assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
        assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None));
        assert!(!f.auto());
        assert_eq!(f.mode("hybrid"), Ok(Outcome::Unchanged));
    }
    assert_eq!(f.request(), None, "the start-up helper has no part in it");
    f.untouched();
}

#[test]
fn the_lock_service_follows_the_choice_only_in_a_hybrid_boot() {
    let mut f = Fixture::new();
    let verbs = |f: &Fixture| TARGETS.map(|(_, name)| f.hw.gpu.lock_service(&f.hw.sysfs, name));
    for helper in [Some(NOT_REQUESTED), None] {
        f.boot("0", helper);
        // Hybrid, Hybrid-Auto, and the two that wait for the restart.
        let expected = [Some(Verb::Stop), Some(Verb::Start), None, None];
        assert_eq!(verbs(&f), expected, "{helper:?}");
    }
    for (mux, helper) in [("0", APPLIED), ("1", NOT_REQUESTED)] {
        f.boot(mux, Some(helper));
        assert_eq!(verbs(&f), [None; 4], "nothing to lock: {mux} {helper:?}");
    }
}

/// The lock service runs without the kernel module, so there has to be a way out without it.
#[test]
fn hybrid_auto_can_be_left_without_the_kernel_module() {
    let without_module = |f: &mut Fixture| {
        fs::remove_file(f.hw.sysfs.lcw_path(paths::GPU_MUX)).unwrap();
        f.restart();
        assert!(f.hw.caps.gpu_modes.is_empty());
    };
    let mut f = Fixture::new();
    f.mode("auto").unwrap();
    without_module(&mut f);
    f.lock_status(Some(GpuAutoState::Asleep));
    let state = f.state();
    assert_eq!(state.gpu_mode, None);
    assert!(state.gpu_auto.is_some(), "what the app goes by");
    // The other modes need it.
    for mode in ["auto", "igpu-only", "dgpu"] {
        not_supported(f.mode(mode));
        assert!(f.auto(), "{mode}");
    }
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert!(!f.auto());
    let verbs = TARGETS.map(|(_, name)| f.hw.gpu.lock_service(&f.hw.sysfs, name));
    assert_eq!(verbs, [Some(Verb::Stop), None, None, None]);
    assert!(
        !f.hw.sysfs.lcw_path(paths::GPU_MUX).exists(),
        "no MUX write"
    );
    // Nothing left to leave.
    not_supported(f.mode("hybrid"));

    // The same on an 82RG with another graphics card, with Hybrid-Auto stored:
    // the MUX is there but may not be used.
    let mut f = Fixture::new();
    f.mode("auto").unwrap();
    put(
        &f.hw.sysfs,
        &format!("{}/device", paths::DGPU_PCI),
        "0x2520\n",
    );
    f.restart();
    assert!(f.hw.caps.gpu_modes.is_empty());
    f.lock_status(Some(GpuAutoState::Asleep));
    crate::setter::written::take();
    for mode in ["auto", "igpu-only", "dgpu"] {
        not_supported(f.mode(mode));
    }
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert!(!f.auto());
    assert_eq!(crate::setter::written::take(), [], "no MUX write");
    not_supported(f.mode("hybrid"));

    // The choice cannot be dropped: an error, and it stays.
    let mut f = Fixture::new();
    f.mode("auto").unwrap();
    without_module(&mut f);
    let state_dir = f.dir.path().join("state");
    chmod(&state_dir, 0o500);
    let result = f.mode("hybrid");
    chmod(&state_dir, 0o700);
    assert!(matches!(result, Err(ControlError::Io(_))), "{result:?}");
    assert!(f.auto());

    // The module went away after dGPU only was asked for: that cannot be taken back without it.
    let f = Fixture::new();
    f.mode("auto").unwrap();
    f.mode("dgpu").unwrap();
    fs::remove_file(f.hw.sysfs.lcw_path(paths::GPU_MUX)).unwrap();
    assert!(f.mode("hybrid").is_err() && f.auto());

    // Nor is it Hybrid while the panel is on the NVIDIA GPU.
    let mut f = Fixture::new();
    f.mode("auto").unwrap();
    without_module(&mut f);
    let panel = format!("{}/drm/card2/card2-eDP-1", paths::DGPU_PCI);
    put(&f.hw.sysfs, &format!("{panel}/status"), "connected\n");
    let class = f.hw.sysfs.path("/sys/class/drm");
    fs::create_dir_all(&class).unwrap();
    let link = class.join("card2-eDP-1");
    std::os::unix::fs::symlink(f.hw.sysfs.path(&panel), link).unwrap();
    not_supported(f.mode("hybrid"));
    assert!(f.auto());
}

#[test]
fn undo_returns_to_hybrid_auto() {
    for other in ["dgpu", "igpu-only"] {
        let mut f = Fixture::new();
        f.mode("auto").unwrap();
        f.mode(other).unwrap();
        f.put_lcw(paths::GPU_MUX, "0\n");
        let state = f.state();
        assert_eq!(state.gpu_mode, Some(GpuMode::Auto), "{other}");
        assert_ne!(state.gpu_mode_pending, None);
        assert_eq!(f.mode("auto"), Ok(Outcome::Written));
        f.put_lcw(paths::GPU_MUX, "0\n");
        assert_eq!(f.modes(), (Some(GpuMode::Auto), None), "{other}");

        // Through the other mode and back with one choice each.
        f.mode(other).unwrap();
        f.reboot();
        assert_eq!(f.state().gpu_mode_pending, None, "{other}");
        // Plain Hybrid is a choice of its own there.
        for (name, mode) in [("hybrid", GpuMode::Hybrid), ("auto", GpuMode::Auto)] {
            f.mode(name).unwrap();
            let mux = if other == "dgpu" { "1\n" } else { "0\n" };
            f.put_lcw(paths::GPU_MUX, mux);
            assert_eq!(f.state().gpu_mode_pending, Some(mode), "{other}");
        }
        f.untouched();
    }
}

#[test]
fn a_lock_service_that_cannot_start_leaves_plain_hybrid() {
    let f = Fixture::new();
    f.mode("auto").unwrap();
    f.hw.gpu.withdraw_auto();
    assert!(!f.auto());
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None));
}

#[test]
fn a_choice_that_cannot_be_stored_is_not_made() {
    let f = Fixture::new();
    let state_dir = f.dir.path().join("state");
    f.mode("auto").unwrap();
    f.mode("hybrid").unwrap();
    // The directory cannot be synced, so the file may not last.
    chmod(&state_dir, 0o300);
    let result = f.mode("auto");
    chmod(&state_dir, 0o700);
    assert!(matches!(result, Err(ControlError::Io(_))), "{result:?}");
    assert!(!f.auto());
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None));
}

// ---- Without the MUX (a machine type of MAINLINE_TESTED) ----

/// The fake laptop of a machine type whose owner tested the GPU modes without our module: its
/// NVIDIA GPU at 02:00.0, the Intel iGPU at 00:02.0.
const LISTED: &str = "mainline-tested";
const LISTED_DGPU: &str = "/sys/bus/pci/devices/0000:02:00.0";
const LISTED_IGPU: &str = "/sys/bus/pci/devices/0000:00:02.0";

/// The display of the next boot on [`LISTED`] where the start-up helper's display checks find
/// `reason`: the MUX switched in the firmware setup, a GPU that does not say, the iGPU not the
/// boot display.
fn display_elsewhere(f: &Fixture, reason: GpuBootReason) {
    let sysfs = &f.hw.sysfs;
    match reason {
        GpuBootReason::DisplayOnDgpu => {
            put(sysfs, &format!("{LISTED_DGPU}/boot_vga"), "1\n");
            put(sysfs, &format!("{LISTED_IGPU}/boot_vga"), "0\n");
        }
        GpuBootReason::DisplayUnconfirmed => {
            fs::remove_file(sysfs.path(&format!("{LISTED_DGPU}/boot_vga"))).unwrap();
        }
        GpuBootReason::NoBootIgpu => put(sysfs, &format!("{LISTED_IGPU}/boot_vga"), "0\n"),
        other => panic!("not a display reason: {other:?}"),
    }
}

const DISPLAY_REASONS: [GpuBootReason; 3] = [
    GpuBootReason::DisplayOnDgpu,
    GpuBootReason::DisplayUnconfirmed,
    GpuBootReason::NoBootIgpu,
];

/// Hybrid, Hybrid-Auto and iGPU only, as with the MUX: iGPU only once the start-up helper
/// decided a boot without a guard failing. Never dGPU only, never clock offsets.
#[test]
fn without_the_mux_hybrid_auto_and_igpu_only_are_offered() {
    use GpuMode::{Auto, Hybrid, IgpuOnly};
    let mut f = Fixture::of(LISTED);
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly]);
    assert!(f.hw.caps.gpu_auto_lock);
    assert!(f.hw.caps.gpu_overclock.is_none());
    let dgpu = unavailable(&f.hw.caps, "dgpu").unwrap();
    assert_eq!(dgpu.code, support::CODE_NOT_TESTED);
    assert_eq!(unavailable(&f.hw.caps, AUTO), None);
    assert_eq!(igpu_unavailable(&f.hw.caps), None);
    // An iGPU-only boot: offered (to keep it, or to come back to it).
    f.start_up(Some(APPLIED));
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly]);

    // The helper did not run with nothing asked of it (right after installing): no failure,
    // just available after a restart.
    f.start_up(None);
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto]);
    let missing = igpu_unavailable(&f.hw.caps).unwrap();
    assert_eq!(missing.code, read::CODE_GPU_BOOT_AFTER_RESTART);
    not_supported(f.mode("igpu-only"));
    // It did not run although iGPU only was chosen (masked for this boot, or it failed).
    f.start_up(Some(NOT_REQUESTED));
    f.mode("igpu-only").unwrap();
    f.start_up(None);
    let missing = igpu_unavailable(&f.hw.caps).unwrap();
    assert_eq!(missing.code, read::CODE_GPU_BOOT_NOT_RUN);

    // A guard failed at this start-up: its reason is the code.
    for reason in GpuBootReason::ALL.into_iter().filter(|r| {
        !matches!(
            r,
            GpuBootReason::NotRequested | GpuBootReason::DisplayOnDgpu
        )
    }) {
        f.start_up(Some(skipped(reason)));
        assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto], "{reason:?}");
        let why = igpu_unavailable(&f.hw.caps).unwrap();
        assert_eq!(why.code, reason.code());
        assert!(why.reason.starts_with("not applied at this start-up: "));
    }

    // The GPU gone from the bus: no mode at all (nothing of a MUX to take back).
    let away = f.dir.path().join("dgpu-away");
    fs::rename(f.hw.sysfs.path(LISTED_DGPU), &away).unwrap();
    f.start_up(Some(NOT_REQUESTED));
    assert!(f.hw.caps.gpu_modes.is_empty());
    let why =
        f.hw.caps
            .unavailable
            .iter()
            .find(|u| u.feature == Feature::GpuMode && u.value.is_none());
    assert_eq!(why.unwrap().code, support::CODE_GPU_NOT_FOUND);
    assert_eq!(unavailable(&f.hw.caps, AUTO), None);
    assert_eq!(igpu_unavailable(&f.hw.caps), None);
    fs::rename(&away, f.hw.sysfs.path(LISTED_DGPU)).unwrap();
    // With the LenovoLegionLinux module loaded alone, all of them; bound, which can move the MUX,
    // none either.
    put(&f.hw.sysfs, "/sys/module/legion_laptop/refcnt", "0\n");
    f.start_up(Some(NOT_REQUESTED));
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly]);
    legion_control_core::fake::bind_lll(&f.hw.sysfs);
    f.start_up(Some(NOT_REQUESTED));
    assert!(f.hw.caps.gpu_modes.is_empty());
}

/// A boot whose display is not where the modes need it (a MUX switched in the firmware setup or
/// by another tool): no mode can be told or chosen, with the start-up reason for all of them;
/// only Hybrid-Auto can be left.
#[test]
fn without_the_mux_a_display_elsewhere_keeps_every_mode_off() {
    for reason in DISPLAY_REASONS {
        let mut f = Fixture::of(LISTED);
        f.mode("auto").unwrap();
        display_elsewhere(&f, reason);
        f.start_up(Some(NOT_REQUESTED));
        assert!(f.hw.caps.gpu_modes.is_empty(), "{reason:?}");
        assert!(f.hw.caps.gpu_auto_lock);
        let why =
            f.hw.caps
                .unavailable
                .iter()
                .find(|u| u.feature == Feature::GpuMode && u.value.is_none())
                .unwrap();
        assert_eq!(why.code, reason.code());
        assert_eq!(
            why.reason,
            format!(
                "not applied at this start-up: {}",
                boot::reason_text(reason)
            )
        );
        for mode in ["auto", "igpu-only", "dgpu"] {
            not_supported(f.mode(mode));
        }
        assert_eq!(f.modes(), (None, None), "{reason:?}");
        // Hybrid-Auto chosen before can be left, and nothing else is written.
        crate::setter::written::take();
        assert!(f.auto());
        assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
        assert!(!f.auto());
        assert_eq!(crate::setter::written::take(), []);
        not_supported(f.mode("hybrid"));
        assert_eq!(f.request(), None, "{reason:?}");
    }
}

/// No change of mode writes a file of the kernel: only the request and the choice of
/// Hybrid-Auto, in the state store.
#[test]
fn without_the_mux_no_change_writes_a_kernel_file() {
    let mut f = Fixture::of(LISTED);
    crate::setter::written::take();
    for (from, from_name) in TARGETS {
        for (to, name) in TARGETS {
            let first = f.mode(from_name);
            let result = f.mode(name);
            if from == GpuMode::Dgpu {
                not_supported(first);
            }
            if to == GpuMode::Dgpu {
                not_supported(result);
            } else {
                assert!(result.is_ok(), "{from:?} -> {to:?}: {result:?}");
            }
            assert_eq!(crate::setter::written::take(), [], "{from:?} -> {to:?}");
        }
    }
    // The same in an iGPU-only boot.
    f.mode("igpu-only").unwrap();
    f.start_up(Some(APPLIED));
    for (_, name) in TARGETS {
        let _ = f.mode(name);
        assert_eq!(crate::setter::written::take(), [], "{name}");
    }
}

/// What a change stores without the MUX, and what the service then reports.
#[test]
fn without_the_mux_a_change_is_the_request_and_the_flag() {
    use GpuMode::{Auto, Hybrid, IgpuOnly};
    let mut f = Fixture::of(LISTED);
    assert_eq!(f.modes(), (Some(Hybrid), None));
    // iGPU only waits for the restart and can be undone.
    assert_eq!(f.mode("igpu-only"), Ok(Outcome::Written));
    assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
    assert_eq!(f.modes(), (Some(Hybrid), Some(IgpuOnly)));
    assert_eq!(f.mode("igpu-only"), Ok(Outcome::Unchanged));
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Written));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    assert_eq!(f.modes(), (Some(Hybrid), None));
    assert_eq!(f.mode("hybrid"), Ok(Outcome::Unchanged));
    // Hybrid-Auto applies at once.
    assert_eq!(f.mode("auto"), Ok(Outcome::Written));
    assert!(f.auto());
    assert_eq!(f.modes(), (Some(Auto), None));
    // iGPU only leaves the flag, so that taking it back returns to Hybrid-Auto.
    assert_eq!(f.mode("igpu-only"), Ok(Outcome::Written));
    assert!(f.auto());
    assert_eq!(f.modes(), (Some(Auto), Some(IgpuOnly)));
    // The restart: the real start-up helper applies it.
    let gate = boot::Gate::new(f.dir.path().join("sys"));
    let stored = f.dir.path().join("state").join(crate::store::GPU_BOOT_FILE);
    let (dir, file) = (crate::store::SYSTEM_STATE_DIR, crate::store::GPU_BOOT_FILE);
    put(
        &f.hw.sysfs,
        &format!("{dir}/{file}"),
        &fs::read_to_string(stored).unwrap(),
    );
    fs::remove_file(f.hw.sysfs.path(paths::GPU_BOOT_STATUS)).unwrap();
    let decided = gate
        .run(|path, text| {
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, text)
        })
        .unwrap()
        .unwrap();
    assert_eq!(decided.applied, GpuBootMode::IgpuOnly);
    f.start_up(Some((decided.requested, decided.applied, decided.reason)));
    assert_eq!(f.modes(), (Some(IgpuOnly), None));
    assert_eq!(f.mode("auto"), Ok(Outcome::Written));
    assert_eq!(f.modes(), (Some(IgpuOnly), Some(Auto)));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
}

#[test]
fn without_the_mux_running_and_next_mode_follow_the_request_and_the_helper() {
    use GpuBootMode as B;
    use GpuMode::{Hybrid, IgpuOnly};
    let skip = skipped(GpuBootReason::DriverAlreadyLoaded);
    let on_dgpu = skipped(GpuBootReason::DisplayOnDgpu);
    let display = Some(GpuBootReason::DisplayOnDgpu);
    // (request, helper, display) -> (gpu_mode, gpu_mode_pending)
    type Row = (
        B,
        Option<Helper>,
        Option<GpuBootReason>,
        Option<GpuMode>,
        Option<GpuMode>,
    );
    #[rustfmt::skip]
    let rows: [Row; 12] = [
        (B::Hybrid,   Some(NOT_REQUESTED), None,    Some(Hybrid),   None),
        (B::IgpuOnly, Some(NOT_REQUESTED), None,    Some(Hybrid),   Some(IgpuOnly)),
        (B::Hybrid,   None,                None,    Some(Hybrid),   None),
        // The helper was masked for one boot; the choice still waits.
        (B::IgpuOnly, None,                None,    Some(Hybrid),   Some(IgpuOnly)),
        // Skipped by a guard, before the start hook clears the request.
        (B::IgpuOnly, Some(skip),          None,    Some(Hybrid),   Some(IgpuOnly)),
        (B::Hybrid,   Some(skip),          None,    Some(Hybrid),   None),
        (B::IgpuOnly, Some(APPLIED),       None,    Some(IgpuOnly), None),
        (B::Hybrid,   Some(APPLIED),       None,    Some(IgpuOnly), Some(Hybrid)),
        // The display is elsewhere: no mode is known, none is pending.
        (B::Hybrid,   Some(NOT_REQUESTED), display, None,           None),
        (B::IgpuOnly, Some(on_dgpu),       display, None,           None),
        (B::IgpuOnly, None,                display, None,           None),
        (B::Hybrid,   None,                Some(GpuBootReason::DisplayUnconfirmed), None, None),
    ];
    for (request, helper, display, running, next) in rows {
        let boot = helper.map(boot_status);
        let row = (request, helper, display);
        for auto in [false, true] {
            // Whatever sysfs said, and a mark of the MUX that does not exist here.
            let mut state = State {
                gpu_mode: Some(GpuMode::Dgpu),
                gpu_mode_unconfirmed: true,
                ..State::default()
            };
            mux::fill_state_without_mux(request, auto, boot.as_ref(), display, &mut state);
            // With the flag of Hybrid-Auto, every Hybrid is one, running or next.
            let kind = |mode| {
                if auto && mode == Hybrid {
                    GpuMode::Auto
                } else {
                    mode
                }
            };
            assert_eq!(
                (state.gpu_mode, state.gpu_mode_pending),
                (running.map(kind), next.map(kind)),
                "{row:?} {auto}"
            );
            assert!(!state.gpu_mode_unconfirmed);
        }
    }
}

#[test]
fn without_the_mux_the_start_hook_clears_what_cannot_apply() {
    // (helper, display) with iGPU only stored -> cleared
    let mut rows = vec![
        (Some(NOT_REQUESTED), None, false),
        (None, None, false),
        (Some(APPLIED), None, false),
        (None, Some(GpuBootReason::DisplayUnconfirmed), true),
        (
            Some(NOT_REQUESTED),
            Some(GpuBootReason::DisplayOnDgpu),
            true,
        ),
    ];
    // Every skip, also for a display on the NVIDIA GPU: there is no MUX to move back.
    for reason in GpuBootReason::ALL {
        if reason != GpuBootReason::NotRequested {
            rows.push((Some(skipped(reason)), None, true));
        }
    }
    for (helper, display, cleared) in rows {
        let boot = helper.map(boot_status);
        let stale = |request| mux::stale_request_without_mux(request, boot.as_ref(), display);
        let row = (helper, display);
        assert_eq!(stale(GpuBootMode::IgpuOnly).is_some(), cleared, "{row:?}");
        assert_eq!(stale(GpuBootMode::Hybrid), None, "{row:?}");
    }

    // Through the start hook.
    let mut f = Fixture::of(LISTED);
    f.mode("igpu-only").unwrap();
    f.start_up(Some(skipped(GpuBootReason::DriverAlreadyLoaded)));
    let before = f.state();
    assert_eq!(before.gpu_mode_pending, Some(GpuMode::IgpuOnly));
    // Polls and resumes leave it to the start.
    assert!(!f.refresh(Cause::Poll, &before));
    assert!(f.refresh(Cause::Start, &before));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), None));
    // Only once.
    assert!(!f.refresh(Cause::Start, &f.state()));

    // The helper did not run (masked for one boot): the choice stays, still pending.
    f.start_up(Some(NOT_REQUESTED));
    f.mode("igpu-only").unwrap();
    f.start_up(None);
    assert!(!f.refresh(Cause::Start, &f.state()));
    assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
    assert_eq!(f.modes(), (Some(GpuMode::Hybrid), Some(GpuMode::IgpuOnly)));

    // The display of a boot is elsewhere: cleared, whatever the helper said.
    for reason in DISPLAY_REASONS {
        for helper in [Some(NOT_REQUESTED), Some(skipped(reason)), None] {
            let mut f = Fixture::of(LISTED);
            f.mode("igpu-only").unwrap();
            display_elsewhere(&f, reason);
            f.start_up(helper);
            assert!(f.refresh(Cause::Start, &f.state()), "{reason:?} {helper:?}");
            assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
            assert_eq!(f.modes(), (None, None));
        }
    }
}

/// As [`igpu_only_stored_before_a_helper_that_could_not_read_it`], without the MUX.
#[test]
fn without_the_mux_igpu_only_stored_before_a_helper_that_could_not_read_it() {
    use GpuMode::{Auto, Hybrid, IgpuOnly};
    let mut f = Fixture::of(LISTED);
    f.arrange(None, GpuBootMode::IgpuOnly, false);
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly]);
    assert_eq!(igpu_unavailable(&f.hw.caps), None);
    let before = f.state();
    assert!(!f.refresh(Cause::Start, &before));
    assert_eq!(f.request(), Some(GpuBootMode::IgpuOnly));
    let request = f.dir.path().join("state").join(crate::store::GPU_BOOT_FILE);
    let long_ago = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(86_400);
    fs::File::options()
        .write(true)
        .open(&request)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    f.restart();
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto]);
    let why = igpu_unavailable(&f.hw.caps).unwrap();
    assert_eq!(why.code, read::CODE_GPU_BOOT_REQUEST_UNREAD);
    let before = f.state();
    assert!(f.refresh(Cause::Start, &before));
    assert_eq!(f.request(), Some(GpuBootMode::Hybrid));
    assert_eq!(f.modes(), (Some(Hybrid), None));
}

#[test]
fn without_the_mux_the_lock_service_follows_the_choice_in_a_hybrid_boot() {
    let mut f = Fixture::of(LISTED);
    let verbs = |f: &Fixture| TARGETS.map(|(_, name)| f.hw.gpu.lock_service(&f.hw.sysfs, name));
    for helper in [Some(NOT_REQUESTED), None] {
        f.start_up(helper);
        let expected = [Some(Verb::Stop), Some(Verb::Start), None, None];
        assert_eq!(verbs(&f), expected, "{helper:?}");
    }
    f.start_up(Some(APPLIED));
    assert_eq!(verbs(&f), [None; 4], "nothing to lock in an iGPU-only boot");
    for reason in DISPLAY_REASONS {
        let mut f = Fixture::of(LISTED);
        display_elsewhere(&f, reason);
        f.start_up(Some(NOT_REQUESTED));
        let expected = [Some(Verb::Stop), None, None, None];
        assert_eq!(verbs(&f), expected, "{reason:?}");
    }
}

/// Our module bound with `force=1` on a listed model: none of its files is read or written, also
/// not the firmware iGPU mode, which the start resets where our module is used.
#[test]
fn without_the_mux_our_module_bound_by_force_is_never_read() {
    use GpuMode::{Auto, Hybrid, IgpuOnly};
    let mut f = Fixture::of(LISTED);
    f.bind_our_module();
    f.put_lcw(paths::IGPU_MODE, "2\n");
    f.restart();
    assert!(!f.hw.sysfs.module_in_use());
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly]);
    crate::setter::written::take();
    assert!(!f.refresh(Cause::Start, &f.state()));
    assert_eq!(crate::setter::written::take(), []);
    assert_eq!(f.lcw(paths::GPU_MUX), "0\n");
    assert_eq!(f.lcw(paths::IGPU_MODE), "2\n");

    // Neither its MUX nor its iGPU mode can be read: nothing changes, nothing fails.
    f.unreadable_lcw(paths::GPU_MUX);
    f.unreadable_lcw(paths::IGPU_MODE);
    f.restart();
    assert_eq!(f.hw.caps.gpu_modes, [Hybrid, Auto, IgpuOnly]);
    assert!(!f.refresh(Cause::Start, &f.state()));
    assert_eq!(f.modes(), (Some(Hybrid), None));
    let verbs = TARGETS.map(|(_, name)| f.hw.gpu.lock_service(&f.hw.sysfs, name));
    assert_eq!(verbs, [Some(Verb::Stop), Some(Verb::Start), None, None]);
    for name in ["auto", "igpu-only", "hybrid"] {
        assert_eq!(f.mode(name), Ok(Outcome::Written), "{name}");
    }
    assert_eq!(crate::setter::written::take(), []);
}

/// Our module bound with `force=1` on an untested model: the lock service's verbs come without
/// reading its MUX.
#[test]
fn on_an_untested_model_the_lock_service_reads_nothing_of_our_module() {
    let mut f = Fixture::of("83f5");
    f.bind_our_module();
    f.restart();
    assert!(f.hw.caps.gpu_modes.is_empty());
    let verbs = |f: &Fixture| TARGETS.map(|(_, name)| f.hw.gpu.lock_service(&f.hw.sysfs, name));
    let expected = [Some(Verb::Stop), None, None, None];
    // dGPU only, if it were read.
    f.put_lcw(paths::GPU_MUX, "1\n");
    assert_eq!(verbs(&f), expected);
    f.unreadable_lcw(paths::GPU_MUX);
    assert_eq!(verbs(&f), expected);
    crate::setter::written::take();
    assert!(!f.refresh(Cause::Start, &f.state()));
    assert_eq!(crate::setter::written::take(), []);
}

// ---- Overclock ----

const LOCKED: [GpuAutoState; 3] = [
    GpuAutoState::Settling,
    GpuAutoState::Asleep,
    GpuAutoState::InUse,
];

#[test]
fn a_locked_gpu_gets_no_nvml_call() {
    let f = Fixture::new();
    f.dgpu(Some("active"));
    f.oc(true, 100, 200).unwrap();
    assert_eq!(f.nvml.take(), [USER_OC]);
    for locked in LOCKED {
        // The daemon missed the seconds before the lock: nothing more it can do now.
        f.lock_status(Some(locked));
        let before = f.state();
        f.put_lcw(paths::AC_FULL_POWER, "0\n");
        for cause in [Cause::Poll, Cause::Resume, Cause::Start] {
            assert!(!f.refresh(cause, &before), "{locked:?}");
        }
        f.thermal("balanced");
        f.thermal("performance");
        // The user's own change is stored for later, also one that would wake the GPU.
        f.dgpu(Some("suspended"));
        assert_eq!(f.oc(true, 120, 200), Ok(Outcome::Written));
        assert_eq!(f.oc(true, 100, 200), Ok(Outcome::Written));
        f.dgpu(Some("active"));
        assert!(f.nvml.take().is_empty(), "{locked:?}");

        // Plugged in: released, then the offsets are written again although they were the last
        // ones written.
        let before = f.state();
        assert_eq!(before.gpu_overclock_applied, Some(false));
        f.put_lcw(paths::AC_FULL_POWER, "1\n");
        let between = f.state();
        assert!(!f.refresh(Cause::Poll, &before), "still locked");
        f.lock_status(Some(GpuAutoState::PluggedIn));
        assert!(f.refresh(Cause::Poll, &between), "{locked:?}");
        assert_eq!(f.nvml.take(), [USER_OC]);
        assert!(!f.refresh(Cause::Poll, &f.state()));
    }
}

#[test]
fn without_a_lock_the_offsets_behave_as_in_hybrid() {
    let f = Fixture::new();
    f.dgpu(Some("active"));
    for unlocked in [
        GpuAutoState::PluggedIn,
        GpuAutoState::Waiting,
        GpuAutoState::Failed,
    ] {
        f.lock_status(Some(unlocked));
        f.oc(true, 100, 200).unwrap();
        assert_eq!(f.nvml.take(), [USER_OC], "{unlocked:?}");
        // The seconds between unplugging and the lock: back to 0.
        let before = f.state();
        f.put_lcw(paths::AC_FULL_POWER, "0\n");
        assert!(f.refresh(Cause::Poll, &before));
        assert_eq!(f.nvml.take(), [Offsets::ZERO], "{unlocked:?}");
        f.put_lcw(paths::AC_FULL_POWER, "1\n");
    }
    // The lock service ended while it had the GPU locked (killed, or Hybrid chosen on battery).
    f.lock_status(Some(GpuAutoState::InUse));
    let before = f.state();
    f.lock_status(None);
    assert!(f.refresh(Cause::Poll, &before));
    assert_eq!(f.nvml.take(), [USER_OC]);
}

#[test]
fn offsets_are_validated_and_need_the_library() {
    let f = Fixture::new();
    for (core, memory) in [(151, 0), (0, 301)] {
        let err = f.oc(true, core, memory).unwrap_err();
        assert!(matches!(err, ControlError::InvalidValue(_)), "{err:?}");
    }
    assert!(f.nvml.take().is_empty());
    assert!(
        !f.dir
            .path()
            .join("state")
            .join(crate::store::GPU_FILE)
            .exists()
    );

    let f = Fixture::build(false);
    assert_eq!(f.hw.caps.gpu_overclock, None);
    let missing =
        f.hw.caps
            .unavailable
            .iter()
            .find(|u| u.feature == Feature::GpuOverclock)
            .expect("reported as unavailable");
    assert_eq!(missing.code, read::CODE_DRIVER_NOT_LOADED);
    not_supported(f.oc(true, 100, 200));
    assert_eq!(f.state().gpu_overclock, None);
    assert_eq!(f.hw.gpu.poll_interval(), None);
}

#[test]
fn offsets_are_reported_with_the_firmware_presets_before_the_first_choice() {
    let f = Fixture::new();
    let state = f.state();
    assert_eq!(
        state.gpu_overclock,
        Some(GpuOverclock {
            enabled: false,
            core_mhz: 100,
            memory_mhz: 200
        })
    );
    assert_eq!(state.gpu_overclock_applied, Some(false));
    assert_eq!(f.hw.gpu.poll_interval(), None);
}

#[test]
fn offsets_apply_on_the_full_power_adapter_and_persist() {
    let mut f = Fixture::new();
    f.dgpu(Some("active"));
    assert_eq!(f.oc(true, 100, 200), Ok(Outcome::Written));
    assert_eq!(f.nvml.take(), [USER_OC]);
    let state = f.state();
    assert_eq!(state.gpu_overclock_applied, Some(true));
    assert_eq!(f.hw.gpu.poll_interval(), Some(POLL_INTERVAL));
    let stored =
        fs::read_to_string(f.dir.path().join("state").join(crate::store::GPU_FILE)).unwrap();
    let json: serde_json::Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"version": 1,
            "overclock": {"enabled": true, "core_mhz": 100, "memory_mhz": 200}})
    );

    // Asking again writes again (the user may be recovering from a lost setting).
    assert_eq!(f.oc(true, 100, 200), Ok(Outcome::Written));
    assert_eq!(f.nvml.take(), [USER_OC]);

    // After a restart the choice is back, not yet applied by this run.
    f.restart();
    let state = f.state();
    assert_eq!(state.gpu_overclock.map(|oc| oc.enabled), Some(true));
    assert_eq!(state.gpu_overclock_applied, Some(false));
    assert!(f.refresh(Cause::Start, &state));
    assert_eq!(f.nvml.take(), [USER_OC]);
    assert_eq!(f.state().gpu_overclock_applied, Some(true));
}

/// The app's sliders can be moved while the overclock is off.
#[test]
fn offsets_are_stored_while_switched_off() {
    let mut f = Fixture::new();
    f.dgpu(Some("active"));
    let off = GpuOverclock {
        enabled: false,
        core_mhz: 45,
        memory_mhz: 120,
    };
    assert_eq!(f.oc(false, 45, 120), Ok(Outcome::Written));
    assert_eq!(f.state().gpu_overclock, Some(off));
    f.restart();
    assert_eq!(f.state().gpu_overclock, Some(off));
    assert!(f.nvml.take().is_empty());
}

#[test]
fn on_battery_or_in_quiet_the_choice_is_only_stored() {
    let f = Fixture::new();
    f.dgpu(Some("active"));
    f.put_lcw(paths::AC_FULL_POWER, "0\n");
    assert_eq!(f.oc(true, 100, 200), Ok(Outcome::Written));
    assert!(f.nvml.take().is_empty());
    assert_eq!(f.state().gpu_overclock_applied, Some(false));

    f.put_lcw(paths::AC_FULL_POWER, "1\n");
    put(&f.hw.sysfs, paths::PLATFORM_PROFILE, "low-power\n");
    assert_eq!(f.oc(true, 120, 200), Ok(Outcome::Written));
    assert!(f.nvml.take().is_empty());
    // Unchanged choice, nothing to write.
    assert_eq!(f.oc(true, 120, 200), Ok(Outcome::Unchanged));
}

#[test]
fn the_users_own_change_may_wake_the_dgpu_but_hooks_never_do() {
    let f = Fixture::new();
    assert_eq!(f.hw.sysfs.dgpu_power(), DgpuPower::Suspended);
    assert_eq!(f.oc(true, 100, 200), Ok(Outcome::Written));
    assert_eq!(f.nvml.take(), [USER_OC]);

    let asleep = f.state();
    // Resume, an adapter change or a thermal mode change with the dGPU asleep: wait for it.
    assert!(!f.refresh(Cause::Resume, &asleep));
    f.thermal("balanced");
    assert!(f.nvml.take().is_empty());

    // It wakes: the offsets go in again (D3cold may have dropped them).
    f.dgpu(Some("active"));
    assert!(f.refresh(Cause::Poll, &asleep));
    assert_eq!(f.nvml.take(), [USER_OC]);
    // Further polls leave it alone.
    let awake = f.state();
    assert!(!f.refresh(Cause::Poll, &awake));
    assert!(f.nvml.take().is_empty());
    // Resume with the dGPU awake: written again.
    assert!(f.refresh(Cause::Resume, &awake));
    assert_eq!(f.nvml.take(), [USER_OC]);
}

#[test]
fn offsets_follow_the_adapter_and_the_thermal_mode() {
    let f = Fixture::new();
    f.dgpu(Some("active"));
    f.oc(true, 100, 200).unwrap();
    f.nvml.take();

    // Unplugged (or a weaker adapter): back to 0.
    let before = f.state();
    f.put_lcw(paths::AC_FULL_POWER, "0\n");
    assert!(f.refresh(Cause::Poll, &before));
    assert_eq!(f.nvml.take(), [Offsets::ZERO]);
    assert_eq!(f.state().gpu_overclock_applied, Some(false));
    // The full-power adapter is back.
    let before = f.state();
    f.put_lcw(paths::AC_FULL_POWER, "1\n");
    assert!(f.refresh(Cause::Poll, &before));
    assert_eq!(f.nvml.take(), [USER_OC]);

    // Fn+Q to Quiet: 0; our own switch back to Performance applies them again.
    let before = f.state();
    put(&f.hw.sysfs, paths::PLATFORM_PROFILE, "low-power\n");
    assert!(f.refresh(Cause::Poll, &before));
    assert_eq!(f.nvml.take(), [Offsets::ZERO]);
    f.thermal("performance");
    assert_eq!(f.nvml.take(), [USER_OC]);
    // The OwnWrite read after it has nothing left to do.
    let before = f.state();
    assert!(!f.refresh(Cause::OwnWrite, &before));

    // Quiet chosen while the dGPU sleeps: reset once it wakes.
    f.dgpu(Some("suspended"));
    f.thermal("quiet");
    assert!(f.nvml.take().is_empty());
    let asleep = f.state();
    f.dgpu(Some("active"));
    assert!(f.refresh(Cause::Poll, &asleep));
    assert_eq!(f.nvml.take(), [Offsets::ZERO]);
    let awake = f.state();
    assert!(!f.refresh(Cause::Resume, &awake), "0 is already in");
    assert!(f.nvml.take().is_empty());
}

#[test]
fn switching_off_resets_only_an_awake_dgpu() {
    let f = Fixture::new();
    f.dgpu(Some("active"));
    f.oc(true, 100, 200).unwrap();
    f.nvml.take();
    assert_eq!(f.oc(false, 100, 200), Ok(Outcome::Written));
    assert_eq!(f.nvml.take(), [Offsets::ZERO]);
    assert_eq!(f.hw.gpu.poll_interval(), None);
    // Off again: nothing of ours is left in the driver.
    assert_eq!(f.oc(false, 100, 200), Ok(Outcome::Unchanged));
    assert!(f.nvml.take().is_empty());

    // Switched off while asleep: no wake-up; the reset waits for the next wake.
    f.oc(true, 100, 200).unwrap();
    f.nvml.take();
    f.dgpu(Some("suspended"));
    assert_eq!(f.oc(false, 100, 200), Ok(Outcome::Written));
    assert!(f.nvml.take().is_empty());
    assert_eq!(f.hw.gpu.poll_interval(), Some(POLL_INTERVAL));
    let asleep = f.state();
    f.dgpu(Some("active"));
    assert!(f.refresh(Cause::Poll, &asleep));
    assert_eq!(f.nvml.take(), [Offsets::ZERO]);
    assert_eq!(f.hw.gpu.poll_interval(), None);
}

#[test]
fn a_user_who_never_overclocks_never_reaches_nvml() {
    let f = Fixture::new();
    let asleep = f.state();
    f.dgpu(Some("active"));
    for cause in [Cause::Start, Cause::Poll, Cause::Resume] {
        assert!(!f.refresh(cause, &asleep));
    }
    f.thermal("quiet");
    f.thermal("performance");
    assert!(f.nvml.take().is_empty());
}

#[test]
fn a_failed_write_is_reverted_and_retried_only_on_the_next_event() {
    let f = Fixture::new();
    f.dgpu(Some("active"));
    f.nvml.reply(Err("nvmlInit_v2: no permission (4)".into()));
    let err = f.oc(true, 100, 200).unwrap_err();
    assert!(matches!(err, ControlError::Io(_)), "{err:?}");
    assert_eq!(f.nvml.take(), [USER_OC, Offsets::ZERO], "reverted to 0");
    let state = f.state();
    assert_eq!(state.gpu_overclock_applied, Some(false));
    assert_eq!(state.gpu_overclock.map(|oc| oc.enabled), Some(true));

    // Not on every poll...
    assert!(!f.refresh(Cause::Poll, &state));
    assert!(f.nvml.take().is_empty());
    // ...but on the next event.
    assert!(f.refresh(Cause::Resume, &state));
    assert_eq!(f.nvml.take(), [USER_OC]);
    assert_eq!(f.state().gpu_overclock_applied, Some(true));

    // A read-back that differs is a failure too.
    f.nvml.reply(Ok(offsets(100, 400)));
    let err = f.oc(true, 100, 200).unwrap_err();
    assert!(matches!(err, ControlError::Io(_)), "{err:?}");
    assert_eq!(f.nvml.take(), [USER_OC, Offsets::ZERO]);
}

#[test]
fn an_offset_the_driver_rounds_is_applied_and_left_alone() {
    let f = Fixture::new();
    f.dgpu(Some("active"));
    f.nvml.reply(Ok(offsets(100, 222)));
    assert_eq!(f.oc(true, 100, 223), Ok(Outcome::Written));
    assert_eq!(f.nvml.take(), [offsets(100, 223)], "not reverted");
    let state = f.state();
    assert_eq!(state.gpu_overclock_applied, Some(true));
    assert_eq!(state.gpu_overclock.map(|oc| oc.memory_mhz), Some(223));
    // The rounded value is no reason to write again.
    assert!(!f.refresh(Cause::Poll, &state));
    assert!(f.nvml.take().is_empty());
    // Switched off: the reset must read back as 0.
    f.nvml.reply(Ok(offsets(0, 2)));
    let err = f.oc(false, 100, 223).unwrap_err();
    assert!(matches!(err, ControlError::Io(_)), "{err:?}");
    assert_eq!(f.state().gpu_overclock_applied, Some(false));
}

#[test]
fn a_detached_or_foreign_dgpu_gets_no_nvml_call() {
    let f = Fixture::new();
    f.dgpu(Some("active"));
    f.oc(true, 100, 200).unwrap();
    f.nvml.take();
    // The dGPU left the bus: its offsets are gone with it.
    let before = f.state();
    f.dgpu(None);
    assert!(!f.refresh(Cause::Poll, &before));
    assert_eq!(f.state().gpu_overclock_applied, Some(false));
    assert!(f.nvml.take().is_empty());

    // Not an NVIDIA device: NVML has nothing to drive.
    f.dgpu(Some("active"));
    put(
        &f.hw.sysfs,
        &format!("{}/vendor", paths::DGPU_PCI),
        "0x1002\n",
    );
    assert_eq!(nvidia_bus_id(&f.hw.sysfs), None);
    assert_eq!(f.oc(true, 120, 200), Ok(Outcome::Written));
    assert!(f.nvml.take().is_empty());
}

#[test]
fn stored_offsets_outside_the_ranges_or_of_another_version_are_ignored() {
    let mut f = Fixture::new();
    let file = f.dir.path().join("state").join(crate::store::GPU_FILE);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    for text in [
        r#"{"version":1,"overclock":{"enabled":true,"core_mhz":900,"memory_mhz":200}}"#,
        r#"{"version":7,"overclock":{"enabled":true,"core_mhz":100,"memory_mhz":200}}"#,
        "[]",
    ] {
        fs::write(&file, text).unwrap();
        f.restart();
        let oc = f.state().gpu_overclock.unwrap();
        assert!(!oc.enabled, "{text}");
        assert_eq!((oc.core_mhz, oc.memory_mhz), (100, 200), "{text}");
    }
}

#[test]
fn offsets_left_by_an_earlier_run_are_reset_when_they_no_longer_apply() {
    let mut f = Fixture::new();
    f.dgpu(Some("active"));
    f.oc(true, 100, 200).unwrap();
    f.nvml.take();
    f.restart();
    f.put_lcw(paths::AC_FULL_POWER, "0\n");
    let state = f.state();
    assert!(f.refresh(Cause::Start, &state));
    assert_eq!(f.nvml.take(), [Offsets::ZERO]);
}
