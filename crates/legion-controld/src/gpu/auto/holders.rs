//! Which processes have the NVIDIA GPU open, from /proc.
//!
//! They keep it when the lock engages: the filter only sees new opens, and NVIDIA's driver opens
//! more descriptors for a running program, so refusing those could crash one with unsaved work.
//! An open descriptor is not use, though: the GPU sleeps while its holders are idle.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use legion_control_core::GpuAutoHolder;
use rustix::fs::{AtFlags, CWD, FileType, StatxFlags, statx};

use super::facts::Numbers;

/// The kernel's char major of DRM devices. Minors below 64 are the primary ("card") nodes, which
/// only display servers keep open; other programs render through the render nodes.
const DRM_MAJOR: u32 = 226;
const DRM_PRIMARY_MINORS: u32 = 64;

/// Processes of the desktop or the driver that the numbers alone may not give away, by their
/// kernel names (15 characters). Only decides what is shown.
const SYSTEM_NAMES: [&str; 3] = ["Xwayland", "nvidia-powerd", "nvidia-persiste"];

/// A process that has a device of the GPU open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    /// When it started, in clock ticks: with the ID it names one process for good.
    pub start: u64,
    pub uid: u32,
    pub name: String,
    /// Part of the desktop or the driver: never to be offered for closing.
    pub desktop: bool,
    /// Has a DRM node of the GPU open. A desktop that does has set the GPU's outputs up.
    pub drm: bool,
    /// Has memory of the GPU mapped, so it is more likely a real user than an idle one.
    pub mapped: bool,
}

impl Holder {
    pub fn status(&self) -> GpuAutoHolder {
        GpuAutoHolder {
            pid: self.pid,
            name: self.name.clone(),
            desktop: self.desktop,
        }
    }
}

/// Every process in `proc` with a device of `numbers` open, those with GPU memory mapped first.
/// Looks at the descriptors with statx(2), which calls no driver and, asked not to sync, does not
/// wait for a network or FUSE server either.
pub fn scan(proc: &Path, numbers: &Numbers) -> Vec<Holder> {
    let own = std::process::id();
    let mut holders: Vec<Holder> = fs::read_dir(proc)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&pid| pid != own)
        .filter_map(|pid| holder(proc, pid, numbers))
        .collect();
    holders.sort_by_key(|holder| (!holder.mapped, holder.pid));
    holders
}

/// When the process `pid` started, or `None` if there is none.
pub fn start_of(proc: &Path, pid: u32) -> Option<u64> {
    parse_start(&read_text(&proc.join(pid.to_string()).join("stat"))?)
}

/// Any bytes: the name in these files is cut at 15 of them, also in the middle of a character.
fn read_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).trim().to_owned())
}

fn holder(proc: &Path, pid: u32, numbers: &Numbers) -> Option<Holder> {
    let dir = proc.join(pid.to_string());
    let open = open_devices(&dir, numbers);
    if !open.iter().any(|&device| numbers.contains(device)) {
        return None;
    }
    let name = read_text(&dir.join("comm")).unwrap_or_default();
    Some(Holder {
        pid,
        // Gone in the meantime if this fails.
        start: start_of(proc, pid)?,
        uid: read_text(&dir.join("status")).and_then(|text| parse_uid(&text))?,
        desktop: is_desktop(&name, &open, numbers),
        drm: open.iter().any(|device| numbers.drm.contains(device)),
        mapped: fs::read(dir.join("maps")).is_ok_and(|maps| maps_gpu(&maps)),
        name,
    })
}

/// The open character devices of a process that matter here: the GPU's, and every DRM primary
/// node.
fn open_devices(dir: &Path, numbers: &Numbers) -> BTreeSet<(u32, u32)> {
    fs::read_dir(dir.join("fd"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let flags = AtFlags::STATX_DONT_SYNC | AtFlags::NO_AUTOMOUNT;
            let stat = statx(CWD, entry.ok()?.path(), flags, StatxFlags::TYPE).ok()?;
            let device = (stat.stx_rdev_major, stat.stx_rdev_minor);
            let kind = FileType::from_raw_mode(stat.stx_mode.into());
            (kind == FileType::CharacterDevice && (numbers.contains(device) || is_primary(device)))
                .then_some(device)
        })
        .collect()
}

fn is_primary((major, minor): (u32, u32)) -> bool {
    major == DRM_MAJOR && minor < DRM_PRIMARY_MINORS
}

/// A display server (it has a DRM primary node open, of either GPU: the compositor keeps only the
/// one that drives a screen), a program that uses none of the GPU but its sound or I2C devices
/// (the sound server), or a service of the driver itself.
fn is_desktop(name: &str, open: &BTreeSet<(u32, u32)>, numbers: &Numbers) -> bool {
    let renders = |device: &(u32, u32)| {
        numbers.blocked.majors.contains(&device.0) || numbers.drm.contains(device)
    };
    open.iter().any(|&device| is_primary(device))
        || !open.iter().any(renders)
        || SYSTEM_NAMES.contains(&name)
}

/// Field 22 of /proc/PID/stat. The name in field 2 may itself contain spaces and brackets.
fn parse_start(stat: &str) -> Option<u64> {
    let (_, after_name) = stat.rsplit_once(')')?;
    after_name.split_whitespace().nth(19)?.parse().ok()
}

/// The real user ID from /proc/PID/status. The owner of the directory is not it: that is root for
/// a process with file capabilities, which a compositor may have.
fn parse_uid(status: &str) -> Option<u32> {
    let ids = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
    ids.split_whitespace().next()?.parse().ok()
}

fn maps_gpu(maps: &[u8]) -> bool {
    const NODE: &[u8] = b" /dev/nvidia";
    maps.windows(NODE.len()).any(|window| window == NODE)
}

/// A fake /proc for the tests of the lock service. The descriptors are links to real device files
/// that every Linux has (/dev/null is 1:3), so they have a real number without a GPU.
#[cfg(test)]
pub mod testing {
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    pub struct Proc(pub PathBuf);

    impl Proc {
        pub fn process(&self, pid: u32, name: &str, uid: u32, fds: &[&str]) {
            let dir = self.0.join(pid.to_string());
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("fd")).unwrap();
            for (fd, target) in fds.iter().enumerate() {
                symlink(target, dir.join("fd").join(fd.to_string())).unwrap();
            }
            let status = format!("Name:\t{name}\nPid:\t{pid}\nUid:\t{uid}\t0\t0\t0\n");
            std::fs::write(dir.join("status"), status).unwrap();
            std::fs::write(dir.join("comm"), format!("{name}\n")).unwrap();
            self.started(pid, name, u64::from(pid) * 10);
        }

        pub fn started(&self, pid: u32, name: &str, start: u64) {
            let before = "S 1 1 1 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0";
            let stat = format!("{pid} ({name}) {before} {start} 0 0\n");
            std::fs::write(self.0.join(pid.to_string()).join("stat"), stat).unwrap();
        }

        pub fn exits(&self, pid: u32) {
            std::fs::remove_dir_all(self.0.join(pid.to_string())).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::filter::Blocked;
    use super::testing::Proc;
    use super::*;

    /// /dev/null plays the GPU's DRM node, /dev/zero a sound device.
    fn numbers() -> Numbers {
        Numbers {
            blocked: Blocked {
                majors: BTreeSet::from([195]),
                devices: BTreeSet::from([(1, 3), (1, 5)]),
            },
            free: BTreeSet::new(),
            drm: BTreeSet::from([(1, 3)]),
        }
    }

    #[test]
    fn holders_are_found_by_device_number() {
        let dir = tempfile::TempDir::new().unwrap();
        let proc = Proc(dir.path().to_owned());
        proc.process(40, "idle", 1000, &["/dev/null"]);
        proc.process(
            41,
            "blender",
            1000,
            &["/dev/full", "/dev/null", "/dev/null"],
        );
        std::fs::write(
            dir.path().join("41/maps"),
            "7f00-7f01 rw-s 0 00:06 900 /usr/lib/x\n7f01-7f02 rw-s 0 00:06 901 /dev/nvidia0\n",
        )
        .unwrap();
        proc.process(42, "wireplumber", 1000, &["/dev/zero"]);
        proc.process(
            43,
            "cat",
            1000,
            &["/dev/full", "/etc/passwd", "/no/such/file"],
        );
        proc.process(std::process::id(), "legion-controld", 0, &["/dev/null"]);
        std::fs::create_dir_all(dir.path().join("self")).unwrap();
        std::fs::create_dir_all(dir.path().join("77")).unwrap();

        let found = scan(dir.path(), &numbers());
        let names: Vec<&str> = found.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(
            names,
            ["blender", "idle", "wireplumber"],
            "GPU memory mapped first; never this process"
        );
        assert!(found[0].mapped && found[0].drm && !found[0].desktop);
        assert_eq!((found[0].uid, found[0].start), (1000, 410));
        assert!(!found[1].mapped && found[1].drm && !found[1].desktop);
        assert!(!found[2].drm && found[2].desktop, "sound only");
        assert_eq!(
            found[0].status(),
            GpuAutoHolder {
                pid: 41,
                name: "blender".into(),
                desktop: false
            }
        );
        // Sound that is free for now has the same holders.
        let mut screen = numbers();
        screen.blocked.devices.remove(&(1, 5));
        screen.free.insert((1, 5));
        assert_eq!(scan(dir.path(), &screen), found);

        assert_eq!(start_of(dir.path(), 41), Some(410));
        assert_eq!(start_of(dir.path(), 99), None);
        assert!(scan(&dir.path().join("none"), &numbers()).is_empty());
    }

    #[test]
    fn the_desktop_is_never_offered_for_closing() {
        let numbers = Numbers {
            blocked: Blocked {
                majors: BTreeSet::from([195, 506]),
                devices: BTreeSet::from([(226, 2), (226, 129), (116, 10), (89, 4)]),
            },
            free: BTreeSet::new(),
            drm: BTreeSet::from([(226, 2), (226, 129)]),
        };
        // (name, open devices, part of the desktop), as seen on the 82RG.
        type Row = (&'static str, &'static [(u32, u32)], bool);
        let rows: [Row; 9] = [
            // The compositor gives the NVIDIA card node back while no screen is on it.
            ("gnome-shell", &[(226, 1), (226, 129), (195, 0)], true),
            ("Xwayland", &[(226, 1), (226, 2)], true),
            ("Xwayland", &[(195, 0), (195, 255)], true),
            ("systemd-logind", &[(226, 2)], true),
            ("wireplumber", &[(116, 10)], true),
            ("ddcutil", &[(89, 4)], true),
            ("nvidia-powerd", &[(195, 0), (195, 255)], true),
            ("blender", &[(195, 0), (506, 0)], false),
            ("chrome", &[(226, 129)], false),
        ];
        for (name, open, desktop) in rows {
            let open = open.iter().copied().collect();
            assert_eq!(is_desktop(name, &open, &numbers), desktop, "{name}");
        }
        assert!(is_primary((226, 63)) && !is_primary((226, 128)) && !is_primary((195, 0)));
        // The kernel cuts names at 15 characters.
        assert!(SYSTEM_NAMES.iter().all(|name| name.len() <= 15));
    }

    #[test]
    fn proc_files_are_parsed_by_the_kernels_rules() {
        let stat = "41 (a) b) (c) S 1 2 3 0 -1 5 6 7 8 9 10 11 12 13 20 0 1 0 98765 1 2 3";
        assert_eq!(parse_start(stat), Some(98765));
        assert_eq!(parse_start("41 (short) S 1 2"), None);
        assert_eq!(parse_start(""), None);
        assert_eq!(parse_uid("Name:\tx\nUid:\t1000\t0\t0\t0\n"), Some(1000));
        assert_eq!(parse_uid("Name:\tx\n"), None);
        // A name cut in the middle of a character.
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("41")).unwrap();
        std::fs::write(
            dir.path().join("41/stat"),
            b"41 (\xe6\x98\x9f\xe6) S 1 2 3 0 -1 5 6 7 8 9 10 11 12 13 20 0 1 0 77 1",
        )
        .unwrap();
        assert_eq!(start_of(dir.path(), 41), Some(77));
        // This process, through the same code.
        let own = std::process::id();
        assert!(start_of(Path::new("/proc"), own).is_some());
    }
}
