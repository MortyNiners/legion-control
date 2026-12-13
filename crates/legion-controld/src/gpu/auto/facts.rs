//! What the kernel says: the NVIDIA GPU's device numbers, and whether the GPU sleeps. Found again
//! every time instead of listed: the majors change between boots, and a driver or kernel update may
//! add or rename nodes.
//!
//! Nothing here calls the driver or wakes the GPU. Only attributes the kernel answers from its own
//! memory are read; never `config`, `current_link_*` or `max_link_*`, which power a sleeping GPU
//! up.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};

use legion_control_core::GpuAutoReason;
use legion_control_core::paths;
use legion_control_core::read::{Sysfs, read_trimmed};
use rustix::fs::{Access, AtFlags, CWD};
use rustix::io::Errno;

use super::filter::Blocked;

const PROC_DEVICES: &str = "/proc/devices";
/// The GPUs' cards, and one link per connector ("card2-HDMI-A-1").
const DRM_CLASS: &str = "/sys/class/drm";

const PCI_VENDOR_NVIDIA: &str = "0x10de";
/// PCI base class 0x03: display controllers.
const CLASS_DISPLAY: &str = "0x03";
/// PCI class 0x0c03: USB host controllers (older NVIDIA GPUs had one for their USB-C port). What
/// is plugged in there is not the GPU.
const CLASS_USB_HOST: &str = "0x0c03";

/// The char major NVIDIA's driver has always used (assigned in the kernel's device list).
const NVIDIA_MAJOR: u32 = 195;
/// Name prefix of every char major NVIDIA's driver registers.
const NVIDIA_PREFIX: &str = "nvidia";

/// Subsystems below the GPU whose devices stay free: logind opens the `input` ones (HDMI jack
/// events of the sound function) for the desktop.
const FREE_SUBSYSTEMS: [&str; 2] = ["input", "block"];
const DRM: &str = "drm";
const SOUND: &str = "sound";

/// Connectors of built-in screens; every other kind takes an external one.
const INTERNAL: [&str; 3] = ["-eDP-", "-LVDS-", "-DSI-"];

/// Limits of the directory walks; the real trees are far shallower.
const MAX_SYSFS_DEPTH: u32 = 12;
const MAX_DEV_DEPTH: u32 = 4;

/// The NVIDIA GPU on the PCI bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpu {
    /// The display function, resolved to its place in the device tree.
    device: PathBuf,
    /// Every function of its slot (display, HDMI audio), without a USB controller.
    functions: Vec<PathBuf>,
    /// The PCI port above it, which cuts its power.
    port: Option<PathBuf>,
}

/// Where the desktop runs in this boot, as far as the GPU is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Certainly on another GPU: this one can be locked.
    Secondary,
    /// On this GPU, which has the built-in screen: the MUX is on dGPU only until a restart.
    Panel,
    /// Maybe on this GPU.
    Unclear,
}

/// The device numbers of the GPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Numbers {
    pub blocked: Blocked,
    /// Not refused for now: the GPU's sound devices while a screen is connected to it. Who has
    /// them open holds the GPU all the same.
    pub free: BTreeSet<(u32, u32)>,
    /// Those of its DRM nodes (card and render node) among the blocked ones.
    pub drm: BTreeSet<(u32, u32)>,
}

impl Numbers {
    /// Whether the device is one of the GPU's, refused or not.
    pub fn contains(&self, device: (u32, u32)) -> bool {
        self.blocked.contains(device) || self.free.contains(&device)
    }
}

/// A device file in /dev.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub path: PathBuf,
    pub device: (u32, u32),
}

/// Whether the GPU sleeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Power {
    /// The GPU is suspended and its power is cut: it and the port above are in D3cold, and the
    /// port's ACPI power resource, if it has one, is off.
    pub asleep: bool,
    /// Runtime PM has it awake. Neither of the two: suspended, but the power is still on.
    pub active: bool,
    /// How long runtime PM has had it awake since the driver was bound. It also counts the wakes
    /// between two readings.
    pub active_ms: Option<u64>,
}

impl Gpu {
    /// The first NVIDIA display controller on the PCI bus.
    pub fn find(sysfs: &Sysfs) -> Option<Self> {
        let mut entries: Vec<PathBuf> = fs::read_dir(sysfs.path(paths::PCI_DEVICES))
            .ok()?
            .filter_map(|entry| Some(entry.ok()?.path()))
            .collect();
        entries.sort();
        let class = |dev: &Path| read_trimmed(&dev.join("class")).unwrap_or_default();
        let found = entries.iter().find(|dev| {
            read_trimmed(&dev.join("vendor")).as_deref() == Some(PCI_VENDOR_NVIDIA)
                && class(dev).starts_with(CLASS_DISPLAY)
        })?;
        // "0000:01:00.0" -> "0000:01:00."
        let name = found.file_name()?.to_str()?;
        let slot = &name[..=name.rfind('.')?];
        let resolved = |dev: &Path| fs::canonicalize(dev).unwrap_or_else(|_| dev.to_owned());
        let functions = entries
            .iter()
            .filter(|dev| {
                let name = dev.file_name().and_then(|name| name.to_str());
                name.is_some_and(|name| name.starts_with(slot))
                    && !class(dev).starts_with(CLASS_USB_HOST)
            })
            .map(|dev| resolved(dev))
            .collect();
        let device = resolved(found);
        let port = device
            .parent()
            .filter(|port| port.join("class").is_file())
            .map(Path::to_owned);
        Some(Self {
            device,
            functions,
            port,
        })
    }

    /// The desktop runs on the GPU that has the built-in screen, whichever one the firmware
    /// started on: that can be the NVIDIA GPU in Hybrid too, on a monitor wired to it. Only while
    /// no GPU reports a built-in screen does `boot_vga` decide, and only a certain 0 counts.
    pub fn role(&self, sysfs: &Sysfs) -> Role {
        let (own, other): (Vec<PathBuf>, Vec<PathBuf>) = dirs(&sysfs.path(DRM_CLASS))
            .into_iter()
            .filter(|connector| is_internal(connector) && is_connected(connector))
            .filter_map(|connector| fs::canonicalize(connector).ok())
            .partition(|connector| connector.starts_with(&self.device));
        match (own.is_empty(), other.is_empty()) {
            (true, false) => Role::Secondary,
            (false, true) => Role::Panel,
            (true, true) if self.did_not_start_the_display() => Role::Secondary,
            _ => Role::Unclear,
        }
    }

    fn did_not_start_the_display(&self) -> bool {
        read_trimmed(&self.device.join("boot_vga")).as_deref() == Some("0")
    }

    fn driver(&self) -> Option<String> {
        let link = fs::read_link(self.device.join("driver")).ok()?;
        Some(link.file_name()?.to_str()?.to_owned())
    }

    /// The device numbers to refuse, or why there is nothing to lock.
    ///
    /// The sound devices are left out while a screen is connected: it may be used on battery, and
    /// its sound is opened when something plays, by a sound server that did not have it open when
    /// the lock engaged. The screen has the GPU powered anyway.
    pub fn numbers(&self, sysfs: &Sysfs) -> Result<Numbers, GpuAutoReason> {
        let driver = self.driver().ok_or(GpuAutoReason::NoDriver)?;
        let registered = read_trimmed(&sysfs.path(PROC_DEVICES))
            .map(|text| nvidia_majors(&text))
            .unwrap_or_default();
        if driver == NVIDIA_PREFIX && registered.is_empty() {
            return Err(GpuAutoReason::NoDeviceNumbers);
        }
        let mut found = Vec::new();
        for function in &self.functions {
            collect_numbers(function, MAX_SYSFS_DEPTH, &mut found);
        }
        if registered.is_empty() && found.is_empty() {
            return Err(GpuAutoReason::NoDeviceNumbers);
        }
        let mut majors = registered;
        majors.insert(NVIDIA_MAJOR);
        let of = |wanted: &str| -> BTreeSet<(u32, u32)> {
            let numbers = found.iter().filter(|(_, subsystem)| subsystem == wanted);
            numbers.map(|(number, _)| *number).collect()
        };
        let drm = of(DRM);
        let free = if self.external_screen() {
            of(SOUND)
        } else {
            BTreeSet::new()
        };
        let devices = found
            .iter()
            .map(|(number, _)| *number)
            .filter(|number| !majors.contains(&number.0) && !free.contains(number))
            .collect();
        Ok(Numbers {
            blocked: Blocked { majors, devices },
            free,
            drm,
        })
    }

    /// The device files that show whether the lock works: every one in `dev` with a blocked
    /// number. With NVIDIA's driver at least one has to be its own.
    pub fn nodes(&self, dev: &Path, blocked: &Blocked) -> Result<Vec<Node>, GpuAutoReason> {
        let nodes = nodes(dev, blocked);
        let own = nodes
            .iter()
            .any(|node| blocked.majors.contains(&node.device.0));
        let enough = match self.driver().as_deref() {
            Some(NVIDIA_PREFIX) => own,
            _ => !nodes.is_empty(),
        };
        if enough {
            Ok(nodes)
        } else {
            Err(GpuAutoReason::NoDeviceNumbers)
        }
    }

    pub fn power(&self) -> Power {
        let off = |dev: &Path| read_trimmed(&dev.join("power_state")).as_deref() == Some("D3cold");
        let status = read_trimmed(&self.device.join("power/runtime_status"));
        let cut = off(&self.device)
            && self.port.as_deref().is_none_or(|port| {
                off(port)
                    && power_resources(port)
                        .iter()
                        .all(|in_use| read_trimmed(in_use).as_deref() == Some("0"))
            });
        Power {
            asleep: status.as_deref() == Some("suspended") && cut,
            active: status.as_deref() == Some("active"),
            active_ms: read_trimmed(&self.device.join("power/runtime_active_time"))
                .and_then(|ms| ms.parse().ok()),
        }
    }

    /// Runtime PM is switched off for a function of the GPU or the port above it, so it can never
    /// sleep.
    pub fn sleep_disabled(&self) -> bool {
        self.functions
            .iter()
            .chain(&self.port)
            .any(|dev| read_trimmed(&dev.join("power/control")).as_deref() == Some("on"))
    }

    /// A screen is connected to one of the GPU's own outputs. `status` is what the driver last
    /// detected; reading it probes nothing.
    pub fn external_screen(&self) -> bool {
        dirs(&self.device.join(DRM))
            .iter()
            .flat_map(|card| dirs(card))
            .any(|connector| !is_internal(&connector) && is_connected(&connector))
    }
}

/// What is in a directory of sysfs.
fn dirs(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect()
}

fn is_internal(connector: &Path) -> bool {
    let name = connector.file_name().unwrap_or_default().to_string_lossy();
    INTERNAL.iter().any(|kind| name.contains(kind))
}

fn is_connected(connector: &Path) -> bool {
    read_trimmed(&connector.join("status")).as_deref() == Some("connected")
}

/// The char majors NVIDIA's driver registered, from the text of /proc/devices.
fn nvidia_majors(devices: &str) -> BTreeSet<u32> {
    devices
        .lines()
        .take_while(|line| !line.starts_with("Block devices"))
        .filter_map(|line| {
            let (major, name) = line.trim().split_once(char::is_whitespace)?;
            name.trim()
                .starts_with(NVIDIA_PREFIX)
                .then(|| major.parse().ok())?
        })
        .collect()
}

/// Every device number below `dir` with its subsystem, without [`FREE_SUBSYSTEMS`]. Does not
/// follow links: they lead to other devices.
fn collect_numbers(dir: &Path, depth: u32, found: &mut Vec<((u32, u32), String)>) {
    let Some(deeper) = depth.checked_sub(1) else {
        return;
    };
    if let Some(number) = read_trimmed(&dir.join("dev")).and_then(|text| parse_number(&text)) {
        let subsystem = fs::read_link(dir.join("subsystem"))
            .ok()
            .and_then(|link| Some(link.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_default();
        if !FREE_SUBSYSTEMS.contains(&subsystem.as_str()) {
            found.push((number, subsystem));
        }
    }
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect_numbers(&entry.path(), deeper, found);
        }
    }
}

/// "226:2"
fn parse_number(text: &str) -> Option<(u32, u32)> {
    let (major, minor) = text.split_once(':')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// The state files of the ACPI power resources that power what is behind `port`.
fn power_resources(port: &Path) -> Vec<PathBuf> {
    fs::read_dir(port.join("firmware_node/power_resources_D3hot"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("resource_in_use"))
        .filter(|in_use| in_use.is_file())
        .collect()
}

/// Every device file below `dev` with a blocked number. Stays on that file system: others mounted
/// below it (/dev/shm) hold whatever users put there.
fn nodes(dev: &Path, blocked: &Blocked) -> Vec<Node> {
    fn walk(dir: &Path, fs_id: u64, depth: u32, blocked: &Blocked, found: &mut Vec<Node>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            // Of the entry itself, not of what a link points to.
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() && meta.dev() == fs_id && depth > 1 {
                walk(&entry.path(), fs_id, depth - 1, blocked, found);
            } else if meta.file_type().is_char_device() {
                let device = (
                    rustix::fs::major(meta.rdev()),
                    rustix::fs::minor(meta.rdev()),
                );
                if blocked.contains(device) {
                    found.push(Node {
                        path: entry.path(),
                        device,
                    });
                }
            }
        }
    }
    let mut found = Vec::new();
    if let Ok(meta) = fs::metadata(dev) {
        walk(dev, meta.dev(), MAX_DEV_DEPTH, blocked, &mut found);
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Whether this process could open `node` for reading and writing, or only for reading where the
/// file mode allows no more (NVIDIA's capability nodes are read-only, also for root without
/// CAP_DAC_OVERRIDE). The kernel runs the same check as for an open, the file mode first and then
/// the device filters, but never calls the driver, so it cannot wake the GPU.
pub fn may_open(node: &Path) -> Result<(), Errno> {
    let may = |access| rustix::fs::accessat(CWD, node, access, AtFlags::empty());
    match may(Access::READ_OK | Access::WRITE_OK) {
        Err(Errno::ACCESS) => may(Access::READ_OK),
        result => result,
    }
}

/// Fake trees of the 82RG in Hybrid, shared by the tests of the lock service.
#[cfg(test)]
pub mod testing {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::*;
    use crate::setter::testing::put;

    pub const GPU: &str = "/sys/devices/pci0000:00/0000:00:01.1/0000:01:00.0";
    pub const AUDIO: &str = "/sys/devices/pci0000:00/0000:00:01.1/0000:01:00.1";
    pub const PORT: &str = "/sys/devices/pci0000:00/0000:00:01.1";
    pub const IGPU: &str = "/sys/devices/pci0000:00/0000:00:08.1/0000:34:00.0";
    pub const RESOURCE: &str = "firmware_node/power_resources_D3hot/LNXPOWER:00/resource_in_use";
    pub const ADAPTER: &str = "/sys/class/power_supply/ADP0";
    /// The connectors of the built-in screen (the MUX wires it to one of them) and of the HDMI
    /// port, which belongs to the NVIDIA GPU.
    pub const PANEL_IGPU: &str = "card1-eDP-2";
    pub const PANEL_DGPU: &str = "card2-eDP-1";
    pub const HDMI: &str = "card2-HDMI-A-1";

    pub const DEVICES: &str = "\
Character devices:
  1 mem
  4 tty
 89 i2c
116 alsa
195 nvidia
195 nvidia-modeset
195 nvidiactl
226 drm
506 nvidia-uvm
508 nvidia-nvswitch
509 nvidia-nvlink
510 nvidia-caps
511 nvidia-caps-imex-channels

Block devices:
  8 sd
259 nvidia-not-a-char-device
";

    pub struct Tree {
        pub dir: TempDir,
        pub sysfs: Sysfs,
    }

    impl Tree {
        /// Plugged in, the GPU asleep, NVIDIA's driver bound.
        pub fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let sysfs = Sysfs::new(dir.path());
            let tree = Self { dir, sysfs };
            for (path, value) in [
                (format!("{PORT}/class"), "0x060400"),
                (format!("{PORT}/vendor"), "0x1022"),
                (format!("{PORT}/power_state"), "D3cold"),
                (format!("{PORT}/power/control"), "auto"),
                (format!("{PORT}/{RESOURCE}"), "0"),
                (format!("{GPU}/class"), "0x030000"),
                (format!("{GPU}/vendor"), "0x10de"),
                (format!("{GPU}/boot_vga"), "0"),
                (format!("{GPU}/power_state"), "D3cold"),
                (format!("{GPU}/power/control"), "auto"),
                (format!("{GPU}/power/runtime_status"), "suspended"),
                (format!("{GPU}/power/runtime_active_time"), "50000"),
                (format!("{AUDIO}/class"), "0x040300"),
                (format!("{AUDIO}/vendor"), "0x10de"),
                (format!("{AUDIO}/power/control"), "auto"),
                (format!("{IGPU}/class"), "0x030000"),
                (format!("{IGPU}/vendor"), "0x1002"),
                (format!("{IGPU}/boot_vga"), "1"),
                (format!("{ADAPTER}/type"), "Mains"),
                (format!("{ADAPTER}/online"), "1"),
                ("/sys/class/power_supply/BAT0/type".into(), "Battery"),
            ] {
                tree.put(&path, value);
            }
            for dev in [PORT, GPU, AUDIO, IGPU] {
                let name = dev.rsplit('/').next().unwrap();
                tree.link(dev, &format!("{}/{name}", paths::PCI_DEVICES));
            }
            tree.driver(Some("nvidia"));
            tree.put(PROC_DEVICES, DEVICES);
            tree.device(&format!("{GPU}/drm/card2"), "drm", "226:2");
            tree.device(&format!("{GPU}/drm/renderD129"), "drm", "226:129");
            for (connector, connected) in [
                ("card1-DP-3", false),
                (PANEL_IGPU, true),
                ("card2-DP-1", false),
                (HDMI, false),
                (PANEL_DGPU, false),
            ] {
                tree.connect(connector, connected);
                let card = connector.split('-').next().unwrap();
                tree.link(
                    &format!("{}/drm/{card}/{connector}", Tree::gpu_of(connector)),
                    &format!("{DRM_CLASS}/{connector}"),
                );
            }
            tree.device(&format!("{GPU}/i2c-4/i2c-dev/i2c-4"), "i2c-dev", "89:4");
            let sound = format!("{AUDIO}/sound/card0");
            tree.device(&format!("{sound}/controlC0"), "sound", "116:10");
            tree.device(&format!("{sound}/pcmC0D3p"), "sound", "116:5");
            tree.device(&format!("{sound}/input19/event14"), "input", "13:78");
            tree.device(&format!("{IGPU}/drm/card1"), "drm", "226:1");
            tree.device(&format!("{IGPU}/drm/renderD128"), "drm", "226:128");
            // Links below the GPU that lead elsewhere, as sysfs has them.
            tree.link(IGPU, &format!("{GPU}/consumer:pci:0000:34:00.0"));
            tree
        }

        pub fn put(&self, path: &str, value: &str) {
            put(&self.sysfs, path, &format!("{value}\n"));
        }

        pub fn remove(&self, path: &str) {
            fs::remove_file(self.sysfs.path(path)).unwrap();
        }

        pub fn link(&self, to: &str, at: &str) {
            let at = self.sysfs.path(at);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            let _ = fs::remove_file(&at);
            symlink(self.sysfs.path(to), at).unwrap();
        }

        /// A class device with its number and subsystem.
        pub fn device(&self, path: &str, subsystem: &str, number: &str) {
            self.put(&format!("{path}/dev"), number);
            self.link(
                &format!("/sys/class/{subsystem}"),
                &format!("{path}/subsystem"),
            );
        }

        pub fn driver(&self, name: Option<&str>) {
            let at = format!("{GPU}/driver");
            match name {
                Some(name) => self.link(&format!("/sys/bus/pci/drivers/{name}"), &at),
                None => self.remove(&at),
            }
        }

        fn gpu_of(connector: &str) -> &'static str {
            if connector.starts_with("card1") {
                IGPU
            } else {
                GPU
            }
        }

        /// A screen is connected to a connector of either GPU, or removed.
        pub fn connect(&self, connector: &str, connected: bool) {
            let (gpu, card) = (
                Self::gpu_of(connector),
                connector.split('-').next().unwrap(),
            );
            self.put(
                &format!("{gpu}/drm/{card}/{connector}/status"),
                if connected {
                    "connected"
                } else {
                    "disconnected"
                },
            );
        }

        pub fn plug(&self, online: bool) {
            self.put(&format!("{ADAPTER}/online"), if online { "1" } else { "0" });
        }

        pub fn gpu(&self) -> Gpu {
            Gpu::find(&self.sysfs).unwrap()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::testing::*;
    use super::*;

    #[test]
    fn the_numbers_of_the_gpu_and_only_those() {
        let tree = Tree::new();
        let gpu = tree.gpu();
        assert_eq!(gpu.device, fs::canonicalize(tree.sysfs.path(GPU)).unwrap());
        assert_eq!(gpu.functions.len(), 2, "display and sound");
        let numbers = gpu.numbers(&tree.sysfs).unwrap();
        assert_eq!(
            numbers.blocked.majors,
            BTreeSet::from([195, 506, 508, 509, 510, 511]),
            "the block major with such a name stays out"
        );
        assert_eq!(
            numbers.blocked.devices,
            BTreeSet::from([(89, 4), (116, 5), (116, 10), (226, 2), (226, 129)]),
            "not the HDMI jack (input), not the AMD GPU"
        );
        assert_eq!(numbers.drm, BTreeSet::from([(226, 2), (226, 129)]));
        assert!(numbers.free.is_empty());
        for free in [(226, 1), (226, 128), (13, 78), (1, 3)] {
            assert!(!numbers.blocked.contains(free), "{free:?}");
            assert!(!numbers.contains(free), "{free:?}");
        }
    }

    #[test]
    fn a_screen_on_the_gpu_keeps_its_sound() {
        let tree = Tree::new();
        let numbers = || tree.gpu().numbers(&tree.sysfs).unwrap();
        let without = numbers();
        let sound = BTreeSet::from([(116, 5), (116, 10)]);
        tree.connect(HDMI, true);
        let with = numbers();
        assert_eq!(with.free, sound);
        assert_eq!(with.blocked.majors, without.blocked.majors);
        assert_eq!(
            with.blocked.devices,
            &without.blocked.devices - &sound,
            "nothing else is let go"
        );
        assert!(sound.iter().all(|&number| with.contains(number)));
        assert_eq!(with.drm, without.drm);
        // Removed again. A screen on the AMD GPU says nothing about this one.
        tree.connect(HDMI, false);
        tree.connect("card1-DP-3", true);
        assert_eq!(numbers(), without);
    }

    #[test]
    fn the_built_in_screen_tells_where_the_desktop_runs() {
        let tree = Tree::new();
        let role = || tree.gpu().role(&tree.sysfs);
        let boot_vga = format!("{GPU}/boot_vga");
        assert_eq!(role(), Role::Secondary);
        // Hybrid, but the firmware started on a monitor wired to the NVIDIA GPU.
        tree.connect(HDMI, true);
        tree.put(&boot_vga, "1");
        assert_eq!(role(), Role::Secondary);
        // The MUX on dGPU only, whatever `boot_vga` says.
        tree.connect(PANEL_IGPU, false);
        tree.connect(PANEL_DGPU, true);
        for vga in ["1", "0"] {
            tree.put(&boot_vga, vga);
            assert_eq!(role(), Role::Panel, "{vga}");
        }
        // Two of them: no certainty.
        tree.connect(PANEL_IGPU, true);
        assert_eq!(role(), Role::Unclear);
        // None is reported: what the firmware started on.
        tree.connect(PANEL_IGPU, false);
        tree.connect(PANEL_DGPU, false);
        for (vga, expected) in [("0", Role::Secondary), ("1", Role::Unclear)] {
            tree.put(&boot_vga, vga);
            assert_eq!(role(), expected, "{vga}");
        }
        tree.remove(&boot_vga);
        assert_eq!(role(), Role::Unclear, "it does not say");
        fs::remove_dir_all(tree.sysfs.path(DRM_CLASS)).unwrap();
        assert_eq!(role(), Role::Unclear);
        tree.put(&boot_vga, "0");
        assert_eq!(role(), Role::Secondary);
    }

    #[test]
    fn majors_are_found_wherever_they_are() {
        let tree = Tree::new();
        // Another boot: the dynamic majors moved.
        let moved = DEVICES.replace("509 nvidia-nvlink", "507 nvidia-nvlink");
        tree.put(PROC_DEVICES, &moved);
        let majors = tree.gpu().numbers(&tree.sysfs).unwrap().blocked.majors;
        assert_eq!(majors, BTreeSet::from([195, 506, 507, 508, 510, 511]));
        assert_eq!(
            nvidia_majors("garbage\n\nBlock devices:\n 9 nvidia\n"),
            BTreeSet::new()
        );
        assert_eq!(
            nvidia_majors("Character devices:\nx nvidia\n 7 nvidia-new"),
            BTreeSet::from([7])
        );
    }

    #[test]
    fn a_usb_controller_of_the_gpu_stays_free() {
        let tree = Tree::new();
        let usb = "/sys/devices/pci0000:00/0000:00:01.1/0000:01:00.2";
        tree.put(&format!("{usb}/class"), "0x0c0330");
        tree.put(&format!("{usb}/vendor"), "0x10de");
        tree.device(&format!("{usb}/usb5/5-1"), "usb", "189:512");
        tree.link(usb, &format!("{}/0000:01:00.2", paths::PCI_DEVICES));
        let numbers = tree.gpu().numbers(&tree.sysfs).unwrap();
        assert!(!numbers.blocked.contains((189, 512)));
    }

    #[test]
    fn what_cannot_be_locked() {
        let tree = Tree::new();
        // NVIDIA's driver without a char device (a rename): its DRM nodes alone are not enough.
        tree.put(PROC_DEVICES, "Character devices:\n226 drm\n");
        assert_eq!(
            tree.gpu().numbers(&tree.sysfs),
            Err(GpuAutoReason::NoDeviceNumbers)
        );
        // Another driver has only those.
        tree.driver(Some("nouveau"));
        let numbers = tree.gpu().numbers(&tree.sysfs).unwrap();
        assert_eq!(numbers.blocked.majors, BTreeSet::from([195]));
        assert!(numbers.blocked.contains((226, 2)));
        tree.driver(None);
        assert_eq!(
            tree.gpu().numbers(&tree.sysfs),
            Err(GpuAutoReason::NoDriver)
        );

        // No NVIDIA GPU at all.
        tree.put(&format!("{GPU}/vendor"), "0x1002");
        assert_eq!(Gpu::find(&tree.sysfs), None);
        assert_eq!(Gpu::find(&Sysfs::new(tree.dir.path().join("none"))), None);
    }

    #[test]
    fn asleep_needs_every_fact() {
        let tree = Tree::new();
        let gpu = tree.gpu();
        let asleep = Power {
            asleep: true,
            active: false,
            active_ms: Some(50000),
        };
        assert_eq!(gpu.power(), asleep);
        for (path, value) in [
            (format!("{GPU}/power/runtime_status"), "suspending"),
            (format!("{GPU}/power_state"), "D3hot"),
            (format!("{PORT}/power_state"), "D0"),
            (format!("{PORT}/{RESOURCE}"), "1"),
        ] {
            let before = read_trimmed(&tree.sysfs.path(&path)).unwrap();
            tree.put(&path, value);
            let power = gpu.power();
            assert!(!power.asleep && !power.active, "{path}");
            tree.put(&path, &before);
            assert_eq!(gpu.power(), asleep, "{path}");
        }
        tree.put(&format!("{GPU}/power/runtime_status"), "active");
        assert!(gpu.power().active && !gpu.power().asleep);
        // No ACPI power resource: the other facts decide.
        let tree = Tree::new();
        tree.remove(&format!("{PORT}/{RESOURCE}"));
        assert!(tree.gpu().power().asleep);
        tree.remove(&format!("{GPU}/power/runtime_active_time"));
        assert_eq!(tree.gpu().power().active_ms, None);
    }

    #[test]
    fn what_keeps_the_gpu_awake() {
        let tree = Tree::new();
        let gpu = tree.gpu();
        // The NVIDIA side of the internal panel does not count.
        assert!(!gpu.external_screen() && !gpu.sleep_disabled());
        tree.connect(PANEL_DGPU, true);
        assert!(!gpu.external_screen());
        tree.connect(HDMI, true);
        assert!(gpu.external_screen());
        for dev in [GPU, AUDIO, PORT] {
            tree.put(&format!("{dev}/power/control"), "on");
            assert!(gpu.sleep_disabled(), "{dev}");
            tree.put(&format!("{dev}/power/control"), "auto");
            assert!(!gpu.sleep_disabled());
        }
    }

    /// The real /dev, where every Linux has these; only listed, never opened.
    #[test]
    fn device_files_are_found_by_number() {
        let blocked = Blocked {
            majors: BTreeSet::new(),
            devices: BTreeSet::from([(1, 3), (1, 5), (4095, 1)]),
        };
        let found = nodes(Path::new("/dev"), &blocked);
        let null = Node {
            path: "/dev/null".into(),
            device: (1, 3),
        };
        assert!(found.contains(&null), "{found:?}");
        assert!(found.iter().all(|node| blocked.contains(node.device)));
        assert_eq!(may_open(Path::new("/dev/null")), Ok(()));
        assert_eq!(may_open(Path::new("/dev/no-such-node")), Err(Errno::NOENT));
        // Links and plain files are no device files.
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(may_open(&file), Ok(()), "read-only is enough to check");
        std::os::unix::fs::symlink("/dev/null", dir.path().join("link")).unwrap();
        assert!(nodes(dir.path(), &blocked).is_empty());
    }

    #[test]
    fn the_lock_needs_a_device_file_to_check() {
        let tree = Tree::new();
        let gpu = tree.gpu();
        let blocked = Blocked {
            majors: BTreeSet::from([1]),
            devices: BTreeSet::new(),
        };
        let dev = Path::new("/dev");
        assert!(gpu.nodes(dev, &blocked).is_ok());
        // Only its DRM nodes: not enough for NVIDIA's driver, all there is for another.
        let drm = Blocked {
            majors: BTreeSet::from([4095]),
            devices: BTreeSet::from([(1, 3)]),
        };
        assert_eq!(gpu.nodes(dev, &drm), Err(GpuAutoReason::NoDeviceNumbers));
        tree.driver(Some("nouveau"));
        assert!(gpu.nodes(dev, &drm).is_ok());
        let empty = tree.dir.path().join("empty");
        assert_eq!(
            gpu.nodes(&empty, &blocked),
            Err(GpuAutoReason::NoDeviceNumbers)
        );
    }
}
