//! iGPU only at start-up: the request the daemon stores, and the gate
//! that `legion-control-gpu-boot.service` runs early in every boot (`legion-controld --gpu-boot`),
//! before systemd-udevd and systemd-modules-load.
//!
//! Why at start-up: switching the dGPU off while the desktop runs is not safe with the NVIDIA
//! driver (the compositor, Xwayland and others keep its device files open). Instead the driver
//! never loads: the gate writes a modprobe blacklist and a udev rule into /run, which libkmod and
//! udevd read natively. With no driver bound, runtime PM lets the root port above the GPU suspend
//! and its ACPI power resource cuts the GPU's rails. Nothing persists: /run is emptied by every
//! restart, so each boot is decided again from the request and the hardware. No firmware call
//! (GZ 65/66), no write to /etc, /usr, /boot or /sys, no initramfs rebuild.
//!
//! The gate fails open: anything unexpected (no request, a corrupt one, an unknown model, the
//! display starting on the NVIDIA GPU, a driver already loaded, a failed write) leaves the boot in
//! Hybrid, with the reason in the status file ([`paths::GPU_BOOT_STATUS`]). It only creates files
//! and never deletes one; it never removes a PCI device. Once the status file exists the boot is
//! decided, so running the gate again (a manual restart of the unit) changes nothing.

use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use legion_control_core::read::{self, SYSFS_ROOT_ENV, Sysfs};
use legion_control_core::support::GpuControl;
use legion_control_core::{GpuBootMode, GpuBootReason, GpuBootStatus, paths};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use crate::store::{GPU_BOOT_FILE, SYSTEM_STATE_DIR, Store};

const VERSION: u32 = 1;

/// For every NVIDIA function (GPU and its HDMI audio), as udev adds it at coldplug and before
/// any driver can bind:
/// * `driver_override` to a name no driver has, so nothing can bind it however the module gets
///   loaded. The modprobe block alone is not enough: on Ubuntu something (gpu-manager or
///   nvidia-powerd at display-manager time) still loaded nvidia.ko and bound the GPU (seen on
///   the 82RG).
/// * runtime PM `auto`: the PCI default is `on`, which keeps the root port awake and so the GPU
///   powered; NVIDIA's own udev rule sets `auto` only when its driver binds, which never happens.
///
/// Both are ordinary per-boot sysfs state: a restart without this rule is plain Hybrid again.
const UDEV_RULE: &str = "/run/udev/rules.d/70-legion-control-igpu-only.rules";
const UDEV_RULE_TEXT: &str = "\
# legion-control-gpu-boot.service: iGPU only, for this boot only (/run is emptied by a restart).
ACTION==\"add\", SUBSYSTEM==\"pci\", ATTR{vendor}==\"0x10de\", TEST==\"driver_override\", ATTR{driver_override}=\"legion-control-igpu-only\"
ACTION==\"add\", SUBSYSTEM==\"pci\", ATTR{vendor}==\"0x10de\", TEST==\"power/control\", ATTR{power/control}=\"auto\"
";

/// For every NVIDIA driver module (proprietary/open, nouveau, nova): `blacklist` stops loading
/// by PCI alias; `install <m> /bin/false` also stops an explicit `modprobe nvidia` (Ubuntu's
/// gpu-manager does one) and a load as a dependency (`nvidia_uvm` pulls in `nvidia`), which
/// `alias <m> off` would not.
const MODPROBE_CONF: &str = paths::GPU_BOOT_MODPROBE;
const MODPROBE_CONF_TEXT: &str = "\
# legion-control-gpu-boot.service: iGPU only, for this boot only (/run is emptied by a restart).
blacklist nvidia
install nvidia /bin/false
blacklist nvidia_drm
install nvidia_drm /bin/false
blacklist nvidia_modeset
install nvidia_modeset /bin/false
blacklist nvidia_uvm
install nvidia_uvm /bin/false
blacklist nvidia_peermem
install nvidia_peermem /bin/false
blacklist nouveau
install nouveau /bin/false
blacklist nova_core
install nova_core /bin/false
blacklist nova_drm
install nova_drm /bin/false
";

/// Drivers that, once loaded, make the gate too late (loaded from the initramfs).
const GPU_DRIVERS: [&str; 2] = ["nvidia", "nouveau"];

const PCI_VENDOR_NVIDIA: &str = "0x10de";
/// PCI class prefix of a VGA-compatible display controller (`class` reads `0x0300xx`).
const PCI_CLASS_VGA: &str = "0x0300";
/// Integrated GPUs: AMD and Intel.
const PCI_VENDORS_IGPU: [&str; 2] = ["0x1002", "0x8086"];

/// [`GPU_BOOT_FILE`] in the state store: `{"version":1,"mode":"hybrid"|"igpu-only"}`, the GPU
/// mode chosen for the next start-ups. Written by the daemon, read by the gate.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct BootRequest {
    version: u32,
    mode: GpuBootMode,
}

impl Default for BootRequest {
    fn default() -> Self {
        Self {
            version: VERSION,
            mode: GpuBootMode::Hybrid,
        }
    }
}

impl BootRequest {
    /// The stored mode. Missing, corrupt, unreadable or of another version: Hybrid (fail open).
    pub fn load(store: &Store) -> GpuBootMode {
        let request: Self = store.load(GPU_BOOT_FILE);
        if request.version != VERSION {
            warn!("ignoring a GPU start-up request of another version");
            return GpuBootMode::Hybrid;
        }
        request.mode
    }

    pub fn save(store: &Store, mode: GpuBootMode) -> io::Result<()> {
        store.save(
            GPU_BOOT_FILE,
            &Self {
                version: VERSION,
                mode,
            },
        )
    }
}

/// Why iGPU only was not applied, for the log and the daemon's capabilities. English, short.
pub fn reason_text(reason: GpuBootReason) -> &'static str {
    match reason {
        GpuBootReason::NotRequested => "Hybrid was chosen",
        GpuBootReason::DisplayOnDgpu => "the display started on the NVIDIA GPU",
        GpuBootReason::DisplayUnconfirmed => {
            "the NVIDIA GPU does not confirm that the display started elsewhere (no boot_vga 0)"
        }
        GpuBootReason::DriverAlreadyLoaded => {
            "the NVIDIA driver was loaded before the start-up helper ran (it may be in the \
             initramfs)"
        }
        GpuBootReason::NoNvidiaGpu => "no NVIDIA GPU at 0000:01:00.0",
        GpuBootReason::NoBootIgpu => "the display did not start on an AMD or Intel integrated GPU",
        GpuBootReason::UnknownModel => "not verified on this laptop model",
        GpuBootReason::WriteFailed => "the start-up helper could not write its files in /run",
    }
}

/// `legion-controld --gpu-boot`: runs the gate on the live system. Success once the status
/// file is written (whatever it says) or already existed; failure only when the status could not
/// be written (systemd then shows the unit as failed, and the daemon reports the helper as not
/// run).
pub fn run_gate() -> ExitCode {
    if std::env::var_os(SYSFS_ROOT_ENV).is_some() {
        warn!("{SYSFS_ROOT_ENV} is ignored by --gpu-boot");
    }
    if !rustix::process::geteuid().is_root() {
        error!("--gpu-boot writes /run and must run as root (legion-control-gpu-boot.service)");
        return ExitCode::FAILURE;
    }
    match Gate::new("/").run(write_file) {
        Ok(Some(status)) => {
            match status.reason {
                None => info!("iGPU only for this boot: the NVIDIA driver is blocked"),
                Some(GpuBootReason::NotRequested) => info!("Hybrid for this boot"),
                Some(reason) => warn!(
                    "iGPU only was chosen but this boot stays Hybrid: {}",
                    reason_text(reason)
                ),
            }
            ExitCode::SUCCESS
        }
        Ok(None) => {
            info!("the GPU mode of this boot is already decided; nothing changed");
            ExitCode::SUCCESS
        }
        Err(err) => {
            error!("cannot write {}: {err}", paths::GPU_BOOT_STATUS);
            ExitCode::FAILURE
        }
    }
}

/// The gate over a root directory: `/` for the real run, a temporary tree in tests. Every path
/// it reads or writes is resolved against the root.
pub struct Gate {
    sysfs: Sysfs,
}

impl Gate {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            sysfs: Sysfs::new(root),
        }
    }

    fn at(&self, absolute: &str) -> PathBuf {
        self.sysfs.path(absolute)
    }

    /// Decides this boot. `write(path, text)` creates or replaces one file ([`write_file`] in
    /// the real run): the udev rule, then the modprobe file, then the status. A crash or failed
    /// write part way through leaves plain Hybrid, a harmless rule (it only lets an unbound GPU
    /// sleep), or a blocked driver without a status, which `Sysfs::gpu_boot_status` still reports
    /// as iGPU only from the modprobe file. `Ok(None)`: the status already existed and nothing
    /// was done.
    pub fn run(
        &self,
        mut write: impl FnMut(&Path, &str) -> io::Result<()>,
    ) -> io::Result<Option<GpuBootStatus>> {
        let status_path = self.at(paths::GPU_BOOT_STATUS);
        if fs::symlink_metadata(&status_path).is_ok() {
            return Ok(None);
        }
        let requested = BootRequest::load(&Store::new(self.at(SYSTEM_STATE_DIR)));
        let mut status = GpuBootStatus {
            version: GpuBootStatus::VERSION,
            requested,
            applied: GpuBootMode::Hybrid,
            reason: Some(GpuBootReason::NotRequested),
        };
        if requested == GpuBootMode::IgpuOnly {
            status.reason = check_guards(&self.sysfs);
            if status.reason.is_none() {
                let written = write(&self.at(UDEV_RULE), UDEV_RULE_TEXT)
                    .and_then(|()| write(&self.at(MODPROBE_CONF), MODPROBE_CONF_TEXT));
                match written {
                    Ok(()) => status.applied = GpuBootMode::IgpuOnly,
                    Err(err) => {
                        warn!("cannot block the NVIDIA driver: {err}");
                        status.reason = Some(GpuBootReason::WriteFailed);
                    }
                }
            }
        }
        let mut json = serde_json::to_string(&status).map_err(io::Error::other)?;
        json.push('\n');
        write(&status_path, &json)?;
        Ok(Some(status))
    }
}

/// The hardware checks, in order; `None` when all pass. Only attributes the PCI core caches
/// (`vendor`, `class`, `boot_vga`) and module directories are read, so nothing wakes the GPU.
fn check_guards(sysfs: &Sysfs) -> Option<GpuBootReason> {
    // A machine type of the support list with its tested GPU only (legion_control_core::support):
    // DMI and the cached PCI ids, nothing that wakes the GPU. The tested machine types have it at
    // 0000:01:00.0; on one of MAINLINE_TESTED it is the device whose ids the support list compared.
    let support = sysfs.support();
    let dgpu = match support.gpu_control {
        // The LenovoLegionLinux module bound already (it can move the MUX too): the support list
        // keeps the GPU modes off then, on every machine type. This helper runs before udev and
        // systemd-modules-load, so it sees that module only where the initramfs loaded it; else
        // the service, which sees it bound at its start, clears a stored iGPU-only request then
        // (`Gpu::stale_reason`). The status has no reason of its own for it.
        _ if support.lll_refusal().is_some() => return Some(GpuBootReason::UnknownModel),
        GpuControl::Full => sysfs.path(paths::DGPU_PCI),
        GpuControl::WithoutMux => match sysfs.dgpu_device() {
            Some(dev) => dev,
            None => return Some(GpuBootReason::NoNvidiaGpu),
        },
        GpuControl::OnlyHybrid | GpuControl::None => return Some(GpuBootReason::UnknownModel),
    };
    if let Some(reason) = display_guards(sysfs, &dgpu) {
        return Some(reason);
    }
    let modules = sysfs.path(paths::SYS_MODULE);
    if GPU_DRIVERS
        .iter()
        .any(|m| fs::symlink_metadata(modules.join(m)).is_ok())
    {
        return Some(GpuBootReason::DriverAlreadyLoaded);
    }
    None
}

/// The checks of the display, in order; `None` when all pass: `dgpu` is an NVIDIA display
/// controller that says it is not the boot display, and an AMD or Intel GPU is. The service runs
/// them too, at its start, where the GPU modes go without the MUX ([`super`]).
pub(super) fn display_guards(sysfs: &Sysfs, dgpu: &Path) -> Option<GpuBootReason> {
    let attr = |dev: &Path, name: &str| read::read_trimmed(&dev.join(name));
    let is_display = |dev: &Path| attr(dev, "class").is_some_and(|c| c.starts_with("0x03"));
    if attr(dgpu, "vendor").as_deref() != Some(PCI_VENDOR_NVIDIA) || !is_display(dgpu) {
        return Some(GpuBootReason::NoNvidiaGpu);
    }
    // The MUX guard: in a dGPU-only boot the NVIDIA GPU holds the firmware's framebuffer. It
    // also catches a MUX switched in the firmware setup or from another system. Only a positive
    // Hybrid fact passes: the kernel has `boot_vga` only on VGA-class functions and the VGA
    // arbiter only picks among those, so for a 3D controller, or a missing or unreadable
    // attribute, the iGPU below could be the boot device merely by elimination.
    let vga = attr(dgpu, "class").is_some_and(|c| c.starts_with(PCI_CLASS_VGA));
    match (vga, attr(dgpu, "boot_vga").as_deref()) {
        (true, Some("0")) => {}
        (true, Some("1")) => return Some(GpuBootReason::DisplayOnDgpu),
        _ => return Some(GpuBootReason::DisplayUnconfirmed),
    }
    let boot_igpu = fs::read_dir(sysfs.path(paths::PCI_DEVICES))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .any(|entry| {
            let dev = entry.path();
            attr(&dev, "vendor").is_some_and(|v| PCI_VENDORS_IGPU.contains(&v.as_str()))
                && is_display(&dev)
                && attr(&dev, "boot_vga").as_deref() == Some("1")
        });
    if !boot_igpu {
        return Some(GpuBootReason::NoBootIgpu);
    }
    None
}

/// Creates or replaces `path` through a temporary file in the same directory and a rename, so
/// udevd and libkmod never read half a file (they ignore the `.tmp` name). World-readable; the
/// directories are created as needed.
pub fn write_file(path: &Path, text: &str) -> io::Result<()> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::other("not a file path"));
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir)?;
    let tmp = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&tmp)?;
    file.set_permissions(Permissions::from_mode(0o644))?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use tempfile::TempDir;

    use super::*;
    use crate::setter::testing::{fake_laptop, put};

    /// A fake 82RG in Hybrid (NVIDIA at 01:00.0 not boot VGA, the AMD iGPU boot VGA, no GPU
    /// driver loaded yet) as the gate sees it before udev starts.
    struct Tree {
        dir: TempDir,
        sysfs: Sysfs,
    }

    impl Tree {
        fn new() -> Self {
            Self::of("82rg")
        }

        /// Any fake laptop of the core's `tests/models/`.
        fn of(model: &str) -> Self {
            let dir = TempDir::new().unwrap();
            let sysfs = fake_laptop(model, dir.path());
            Self { dir, sysfs }
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn put(&self, absolute: &str, contents: &str) {
            put(&self.sysfs, absolute, contents);
        }

        fn request(&self, mode: GpuBootMode) {
            let store = Store::new(self.sysfs.path(SYSTEM_STATE_DIR));
            BootRequest::save(&store, mode).unwrap();
        }

        /// Runs the gate with the real writer, recording the order of the writes.
        fn run(&self) -> (Option<GpuBootStatus>, Vec<PathBuf>) {
            let order = RefCell::new(Vec::new());
            let status = Gate::new(self.root())
                .run(|path, text| {
                    order.borrow_mut().push(path.to_owned());
                    write_file(path, text)
                })
                .unwrap();
            (status, order.into_inner())
        }

        fn read(&self, absolute: &str) -> Option<String> {
            fs::read_to_string(self.sysfs.path(absolute)).ok()
        }

        /// The status file as the daemon and the app read it.
        fn status(&self) -> (GpuBootMode, GpuBootMode, Option<GpuBootReason>) {
            let s = self.sysfs.gpu_boot_status().expect("a readable status");
            (s.requested, s.applied, s.reason)
        }

        fn blocked(&self) -> bool {
            let rule = self.read(UDEV_RULE);
            let conf = self.read(MODPROBE_CONF);
            assert_eq!(rule.is_some(), conf.is_some(), "both files or none");
            rule.is_some()
        }
    }

    use GpuBootMode::{Hybrid, IgpuOnly};

    #[test]
    fn hybrid_unless_igpu_only_is_requested() {
        // No request at all (missing state directory), a corrupt one, another version, Hybrid.
        let texts = [
            None,
            Some("{not json"),
            Some(r#"{"version":2,"mode":"igpu-only"}"#),
            Some(r#"{"version":1,"mode":"dgpu"}"#),
            Some(r#"{"version":1,"mode":"hybrid"}"#),
        ];
        for text in texts {
            let t = Tree::new();
            if let Some(text) = text {
                t.put(&format!("{SYSTEM_STATE_DIR}/{GPU_BOOT_FILE}"), text);
            }
            let (status, order) = t.run();
            assert_eq!(status.map(|s| s.applied), Some(Hybrid), "{text:?}");
            assert_eq!(
                t.status(),
                (Hybrid, Hybrid, Some(GpuBootReason::NotRequested)),
                "{text:?}"
            );
            assert!(!t.blocked(), "{text:?}");
            assert_eq!(order, [t.sysfs.path(paths::GPU_BOOT_STATUS)]);
        }
    }

    #[test]
    fn igpu_only_on_the_reference_laptop_in_hybrid() {
        let t = Tree::new();
        t.request(IgpuOnly);
        let (status, order) = t.run();
        assert_eq!(status.unwrap().applied, IgpuOnly);
        assert_eq!(t.status(), (IgpuOnly, IgpuOnly, None));
        // The fixed texts, written rule first, then modprobe, then the status.
        assert_eq!(t.read(UDEV_RULE).as_deref(), Some(UDEV_RULE_TEXT));
        assert_eq!(t.read(MODPROBE_CONF).as_deref(), Some(MODPROBE_CONF_TEXT));
        assert_eq!(
            order,
            [
                t.sysfs.path(UDEV_RULE),
                t.sysfs.path(MODPROBE_CONF),
                t.sysfs.path(paths::GPU_BOOT_STATUS)
            ]
        );
        // World-readable, nothing left behind.
        for file in [UDEV_RULE, MODPROBE_CONF, paths::GPU_BOOT_STATUS] {
            let path = t.sysfs.path(file);
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644, "{file}");
            let leftovers = fs::read_dir(path.parent().unwrap())
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .ends_with(".tmp")
                })
                .count();
            assert_eq!(leftovers, 0, "{file}");
        }
    }

    #[test]
    fn every_guard_fails_open() {
        let dgpu = paths::DGPU_PCI;
        let igpu = format!("{}/0000:34:00.0", paths::PCI_DEVICES);
        type Setup = fn(&Tree, &str, &str);
        let cases: [(GpuBootReason, Setup); 14] = [
            (GpuBootReason::UnknownModel, |t, _, _| {
                t.put(paths::DMI_PRODUCT_NAME, "83DG\n")
            }),
            // A restricted 82RG (legion_control_core::support): its GPU gone, or another one.
            (GpuBootReason::UnknownModel, |t, d, _| {
                fs::remove_dir_all(t.sysfs.path(d)).unwrap()
            }),
            (GpuBootReason::UnknownModel, |t, d, _| {
                t.put(&format!("{d}/vendor"), "0x1002\n")
            }),
            (GpuBootReason::UnknownModel, |t, d, _| {
                t.put(&format!("{d}/device"), "0x2520\n")
            }),
            (GpuBootReason::UnknownModel, |t, d, _| {
                fs::remove_file(t.sysfs.path(&format!("{d}/device"))).unwrap()
            }),
            // The tested GPU, but not where the start-up helper blocks it.
            (GpuBootReason::NoNvidiaGpu, |t, d, _| {
                let elsewhere = format!("{}/0000:02:00.0", paths::PCI_DEVICES);
                fs::rename(t.sysfs.path(d), t.sysfs.path(&elsewhere)).unwrap();
            }),
            // MUX on dGPU only: the NVIDIA GPU is the boot display, the iGPU is not.
            (GpuBootReason::DisplayOnDgpu, |t, d, i| {
                t.put(&format!("{d}/boot_vga"), "1\n");
                t.put(&format!("{i}/boot_vga"), "0\n");
            }),
            // No positive Hybrid fact from the NVIDIA GPU, although the iGPU is boot VGA: the
            // arbiter may have picked it only because it was the one VGA device it saw.
            (GpuBootReason::DisplayUnconfirmed, |t, d, _| {
                fs::remove_file(t.sysfs.path(&format!("{d}/boot_vga"))).unwrap()
            }),
            (GpuBootReason::DisplayUnconfirmed, |t, d, _| {
                t.put(&format!("{d}/boot_vga"), "\n")
            }),
            // A 3D controller has no `boot_vga` at all.
            (GpuBootReason::DisplayUnconfirmed, |t, d, _| {
                t.put(&format!("{d}/class"), "0x030200\n");
                fs::remove_file(t.sysfs.path(&format!("{d}/boot_vga"))).unwrap();
            }),
            (GpuBootReason::NoBootIgpu, |t, _, i| {
                t.put(&format!("{i}/boot_vga"), "0\n")
            }),
            (GpuBootReason::NoBootIgpu, |t, _, i| {
                t.put(&format!("{i}/vendor"), "0x1af4\n")
            }),
            // Loaded from the initramfs before the gate ran.
            (GpuBootReason::DriverAlreadyLoaded, |t, _, _| {
                t.put(&format!("{}/nvidia/refcnt", paths::SYS_MODULE), "0\n")
            }),
            (GpuBootReason::DriverAlreadyLoaded, |t, _, _| {
                t.put(&format!("{}/nouveau/refcnt", paths::SYS_MODULE), "0\n")
            }),
        ];
        for (reason, setup) in cases {
            let t = Tree::new();
            t.request(IgpuOnly);
            setup(&t, dgpu, &igpu);
            let (status, order) = t.run();
            assert_eq!(status.unwrap().applied, Hybrid, "{reason:?}");
            assert_eq!(t.status(), (IgpuOnly, Hybrid, Some(reason)));
            assert!(!t.blocked(), "{reason:?}");
            assert_eq!(order.len(), 1, "only the status: {order:?}");
        }
    }

    /// The start-up helper blocks the driver only where the support list allows the GPU modes: a
    /// tested machine type with its tested GPU, any BIOS, or one of `MAINLINE_TESTED` with its
    /// tested GPU.
    #[test]
    fn a_restricted_laptop_starts_in_hybrid() {
        for model in legion_control_core::fake::Model::names() {
            let t = Tree::of(&model);
            t.request(IgpuOnly);
            let (status, _) = t.run();
            let applied = status.unwrap().applied;
            // The LenovoLegionLinux module loaded alone changes nothing; bound (lll-0.1.11-7.0),
            // it keeps the 82RG in Hybrid too.
            if matches!(
                model.as_str(),
                "82rg"
                    | "82rg-other-bios"
                    | "lll-0.0.20-7.0-unbound"
                    | "mainline-tested"
                    | "mainline-tested-6.17"
            ) {
                assert_eq!(applied, IgpuOnly, "{model}");
                assert!(t.blocked(), "{model}");
            } else {
                assert_eq!(
                    t.status(),
                    (IgpuOnly, Hybrid, Some(GpuBootReason::UnknownModel))
                );
                assert!(!t.blocked(), "{model}");
            }
        }
    }

    /// On a machine type whose GPU modes go without the MUX (`MAINLINE_TESTED`): the same files,
    /// in the same order, for the NVIDIA GPU wherever it sits.
    #[test]
    fn igpu_only_without_the_mux() {
        let t = Tree::of("mainline-tested");
        t.request(IgpuOnly);
        let (status, order) = t.run();
        assert_eq!(status.unwrap().applied, IgpuOnly);
        assert_eq!(t.status(), (IgpuOnly, IgpuOnly, None));
        assert_eq!(t.read(UDEV_RULE).as_deref(), Some(UDEV_RULE_TEXT));
        assert_eq!(t.read(MODPROBE_CONF).as_deref(), Some(MODPROBE_CONF_TEXT));
        assert_eq!(
            order,
            [
                t.sysfs.path(UDEV_RULE),
                t.sysfs.path(MODPROBE_CONF),
                t.sysfs.path(paths::GPU_BOOT_STATUS)
            ]
        );
        for file in [UDEV_RULE, MODPROBE_CONF, paths::GPU_BOOT_STATUS] {
            let mode = fs::metadata(t.sysfs.path(file))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o644, "{file}");
        }
    }

    /// Every guard of the GPU modes without the MUX, on `mainline-tested` (its NVIDIA GPU at
    /// 02:00.0, an NVMe drive at 01:00.0, the Intel iGPU at 00:02.0).
    #[test]
    fn every_guard_fails_open_without_the_mux() {
        let dgpu = format!("{}/0000:02:00.0", paths::PCI_DEVICES);
        let igpu = format!("{}/0000:00:02.0", paths::PCI_DEVICES);
        type Setup = fn(&Tree, &str, &str);
        // The reason, or `None` where iGPU only is applied.
        let cases: [(Option<GpuBootReason>, Setup); 15] = [
            // Not the support list's: another machine type, an entry without GPU modes, another
            // graphics card, or the LenovoLegionLinux module (it can move the MUX).
            (Some(GpuBootReason::UnknownModel), |t, _, _| {
                t.put(paths::DMI_PRODUCT_NAME, "83F5\n")
            }),
            (Some(GpuBootReason::UnknownModel), |t, _, _| {
                let fans = legion_control_core::fake::MAINLINE_FANS_MACHINE_TYPE;
                t.put(paths::DMI_PRODUCT_NAME, &format!("{fans}\n"))
            }),
            (Some(GpuBootReason::UnknownModel), |t, d, _| {
                t.put(&format!("{d}/device"), "0x2c18\n")
            }),
            (Some(GpuBootReason::UnknownModel), |t, _, _| {
                legion_control_core::fake::bind_lll(&t.sysfs)
            }),
            // The support list sees a missing GPU first.
            (Some(GpuBootReason::UnknownModel), |t, d, _| {
                fs::remove_dir_all(t.sysfs.path(d)).unwrap()
            }),
            // MUX on dGPU only, switched in the firmware setup or by another tool.
            (Some(GpuBootReason::DisplayOnDgpu), |t, d, i| {
                t.put(&format!("{d}/boot_vga"), "1\n");
                t.put(&format!("{i}/boot_vga"), "0\n");
            }),
            (Some(GpuBootReason::DisplayUnconfirmed), |t, d, _| {
                fs::remove_file(t.sysfs.path(&format!("{d}/boot_vga"))).unwrap()
            }),
            (Some(GpuBootReason::DisplayUnconfirmed), |t, d, _| {
                t.put(&format!("{d}/boot_vga"), "\n")
            }),
            (Some(GpuBootReason::DisplayUnconfirmed), |t, d, _| {
                t.put(&format!("{d}/class"), "0x030200\n");
                fs::remove_file(t.sysfs.path(&format!("{d}/boot_vga"))).unwrap();
            }),
            (Some(GpuBootReason::NoBootIgpu), |t, _, i| {
                t.put(&format!("{i}/boot_vga"), "0\n")
            }),
            (Some(GpuBootReason::DriverAlreadyLoaded), |t, _, _| {
                t.put(&format!("{}/nvidia/refcnt", paths::SYS_MODULE), "0\n")
            }),
            (Some(GpuBootReason::DriverAlreadyLoaded), |t, _, _| {
                t.put(&format!("{}/nouveau/refcnt", paths::SYS_MODULE), "0\n")
            }),
            // Not guards: the same laptop with its GPU at another address, a boot_vga of the NVMe
            // drive at the 82RG's GPU address, and another BIOS.
            (None, |t, d, _| {
                let elsewhere = format!("{}/0000:03:00.0", paths::PCI_DEVICES);
                fs::rename(t.sysfs.path(d), t.sysfs.path(&elsewhere)).unwrap();
            }),
            (None, |t, _, _| {
                t.put(&format!("{}/boot_vga", paths::DGPU_PCI), "1\n")
            }),
            (None, |t, _, _| t.put(paths::DMI_BIOS_VERSION, "Q7CN99WW\n")),
        ];
        for (reason, setup) in cases {
            let t = Tree::of("mainline-tested");
            t.request(IgpuOnly);
            setup(&t, &dgpu, &igpu);
            let (status, order) = t.run();
            let applied = if reason.is_none() { IgpuOnly } else { Hybrid };
            assert_eq!(status.unwrap().applied, applied, "{reason:?}");
            assert_eq!(t.status(), (IgpuOnly, applied, reason));
            assert_eq!(t.blocked(), reason.is_none(), "{reason:?}");
            let writes = if reason.is_none() { 3 } else { 1 };
            assert_eq!(order.len(), writes, "{reason:?}: {order:?}");
        }
    }

    #[test]
    fn a_decided_boot_is_left_alone() {
        let t = Tree::new();
        t.request(IgpuOnly);
        let earlier =
            r#"{"version":1,"requested":"hybrid","applied":"hybrid","reason":"not-requested"}"#;
        t.put(paths::GPU_BOOT_STATUS, earlier);
        // Even an unreadable status (or anything else in its place) means decided.
        for status in [earlier, "garbage"] {
            t.put(paths::GPU_BOOT_STATUS, status);
            let (decided, order) = t.run();
            assert_eq!(decided, None);
            assert!(order.is_empty());
            assert_eq!(t.read(paths::GPU_BOOT_STATUS).as_deref(), Some(status));
            assert!(!t.blocked());
        }
    }

    #[test]
    fn nothing_is_ever_deleted() {
        let t = Tree::new();
        t.request(IgpuOnly);
        let others = [
            "/run/udev/rules.d/99-other.rules",
            "/run/modprobe.d/other.conf",
            "/run/legion-control-gpu-boot/notes",
        ];
        for other in others {
            t.put(other, "kept\n");
        }
        t.run();
        assert!(t.blocked());
        for other in others {
            assert_eq!(t.read(other).as_deref(), Some("kept\n"), "{other}");
        }

        // The modprobe file cannot be written: the rule already written stays (it only lets an
        // unbound GPU sleep, harmless in Hybrid), the boot stays Hybrid.
        let t = Tree::new();
        t.request(IgpuOnly);
        let status = Gate::new(t.root())
            .run(|path, text| {
                if path.ends_with("legion-control-igpu-only.conf") {
                    return Err(io::Error::other("read-only"));
                }
                write_file(path, text)
            })
            .unwrap()
            .unwrap();
        assert_eq!(status.applied, Hybrid);
        assert_eq!(
            t.status(),
            (IgpuOnly, Hybrid, Some(GpuBootReason::WriteFailed))
        );
        assert_eq!(t.read(UDEV_RULE).as_deref(), Some(UDEV_RULE_TEXT));
        assert_eq!(t.read(MODPROBE_CONF), None);

        // The status itself cannot be written: an error (the unit fails), nothing else undone.
        let t = Tree::new();
        let result = Gate::new(t.root()).run(|_, _| Err(io::Error::other("read-only")));
        assert!(result.is_err());
    }

    #[test]
    fn the_fixed_texts_block_exactly_the_gpu_drivers() {
        const BLOCKED_MODULES: [&str; 8] = [
            "nvidia",
            "nvidia_drm",
            "nvidia_modeset",
            "nvidia_uvm",
            "nvidia_peermem",
            "nouveau",
            "nova_core",
            "nova_drm",
        ];
        let mut expected = String::from(MODPROBE_CONF_TEXT.lines().next().unwrap());
        expected.push('\n');
        for module in BLOCKED_MODULES {
            expected.push_str(&format!(
                "blacklist {module}\ninstall {module} /bin/false\n"
            ));
        }
        assert_eq!(MODPROBE_CONF_TEXT, expected);
        for text in [MODPROBE_CONF_TEXT, UDEV_RULE_TEXT] {
            assert!(text.lines().next().unwrap().starts_with("# "));
        }
        let rules: Vec<&str> = UDEV_RULE_TEXT
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect();
        assert_eq!(
            rules,
            [
                concat!(
                    r#"ACTION=="add", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", "#,
                    r#"TEST=="driver_override", ATTR{driver_override}="legion-control-igpu-only""#
                ),
                concat!(
                    r#"ACTION=="add", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", "#,
                    r#"TEST=="power/control", ATTR{power/control}="auto""#
                )
            ]
        );
        // The rule names files the gate keeps apart from the system's own.
        assert!(UDEV_RULE.starts_with("/run/udev/rules.d/") && UDEV_RULE.ends_with(".rules"));
        assert!(MODPROBE_CONF.starts_with("/run/modprobe.d/") && MODPROBE_CONF.ends_with(".conf"));
    }

    #[test]
    fn the_request_round_trips_and_fails_open() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path());
        assert_eq!(BootRequest::load(&store), Hybrid);
        BootRequest::save(&store, IgpuOnly).unwrap();
        assert_eq!(BootRequest::load(&store), IgpuOnly);
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join(GPU_BOOT_FILE)).unwrap())
                .unwrap();
        assert_eq!(json, serde_json::json!({"version": 1, "mode": "igpu-only"}));
        for text in ["[]", r#"{"version":1,"mode":"auto"}"#, r#"{"version":3}"#] {
            fs::write(dir.path().join(GPU_BOOT_FILE), text).unwrap();
            assert_eq!(BootRequest::load(&store), Hybrid, "{text}");
        }
    }
}
