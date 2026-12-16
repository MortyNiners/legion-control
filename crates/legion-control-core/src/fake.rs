//! Fake laptops: one text file per model in `tests/models/`, built into a tree of plain files
//! that stands in for `/sys` (and the few other kernel files the code reads), so that every
//! crate's tests, and the service and the app run against a fake laptop, read and write the same
//! laptops. Only with the `fake-laptops` feature, which no shipped binary has.
//!
//! A tree is not a kernel: a file keeps what was written to it. Where the real kernel keeps two
//! files in step (the legacy `platform_profile` and the profile of its only handler), the model
//! makes them one file (a hard link).

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::model::CustomLimit;
use crate::read::Sysfs;
use crate::support::{MainlineCustom, MainlineModel};

/// Where the model files are.
pub const MODELS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/models");

/// The machine type of the fake laptop `mainline-tested`. Lower case, which no Lenovo
/// `product_name` is.
pub const MAINLINE_MACHINE_TYPE: &str = "fake-mainline";

/// A machine type of the same entries with the fan speeds alone (no GPU modes, no Custom), for
/// tests that put it in place of [`MAINLINE_MACHINE_TYPE`].
pub const MAINLINE_FANS_MACHINE_TYPE: &str = "fake-mainline-fans";

/// The support list's entries of the fake laptops `mainline-tested*`, as if their owner had
/// tested them with the mainline drivers ([`crate::support`]). The support list consults them
/// only in a build with this module, and only on a fake tree.
pub(crate) const MAINLINE_TESTED: &[MainlineModel] = &[
    MainlineModel {
        machine_type: MAINLINE_MACHINE_TYPE,
        fan_speeds: true,
        // The NVIDIA GPU of 83f5.
        dgpu: (0x10de, 0x2c02),
        gpu_modes: true,
        custom: Some(MainlineCustom {
            // The BIOS of 83f5.
            bios: &["Q7CN30WW"],
            limits: &[
                CustomLimit::CpuLongTerm,
                CustomLimit::CpuShortTerm,
                CustomLimit::CpuPeak,
                CustomLimit::CpuTempLimit,
            ],
        }),
    },
    MainlineModel {
        machine_type: MAINLINE_FANS_MACHINE_TYPE,
        fan_speeds: true,
        dgpu: (0x10de, 0x2c02),
        gpu_modes: false,
        custom: None,
    },
];

/// How deep `include` may nest.
const MAX_INCLUDE_DEPTH: u32 = 8;

/// One line of a model.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    /// A file holding the value and a newline (an empty value: an empty file).
    File(String),
    /// The same file as another path (a hard link).
    Same(String),
    /// A symbolic link to this target.
    Symlink(String),
    /// An empty directory.
    Dir,
}

/// A fake laptop, read from its model file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    name: String,
    /// In order: a path given again replaces the earlier entry.
    entries: Vec<(String, Entry)>,
    /// Permissions, set after everything is written.
    modes: Vec<(String, u32)>,
}

impl Model {
    /// The model `tests/models/<name>.txt`.
    pub fn named(name: &str) -> io::Result<Self> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return Err(invalid(format!("{name:?} is not the name of a model")));
        }
        Self::file(&Path::new(MODELS_DIR).join(format!("{name}.txt")))
    }

    /// A model file anywhere; `include` looks next to it.
    pub fn file(path: &Path) -> io::Result<Self> {
        let mut model = Self {
            name: path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            entries: Vec::new(),
            modes: Vec::new(),
        };
        model.read(path, 0)?;
        Ok(model)
    }

    /// The names of every model in [`MODELS_DIR`], sorted.
    pub fn names() -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(MODELS_DIR)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                name.strip_suffix(".txt").map(str::to_owned)
            })
            .collect();
        names.sort();
        names
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// What the model writes to a file, if it is one.
    pub fn value(&self, absolute: &str) -> Option<&str> {
        self.entries.iter().find_map(|(path, entry)| match entry {
            Entry::File(value) if path == absolute => Some(value.as_str()),
            _ => None,
        })
    }

    /// Writes the tree below `root`, which must not exist yet or be empty.
    pub fn build(&self, root: &Path) -> io::Result<Sysfs> {
        fs::create_dir_all(root)?;
        if fs::read_dir(root)?.next().is_some() {
            return Err(invalid(format!("{} is not empty", root.display())));
        }
        let sysfs = Sysfs::new(root);
        let parent = |path: &Path| match path.parent() {
            Some(parent) => fs::create_dir_all(parent),
            None => Ok(()),
        };
        for (path, entry) in &self.entries {
            let target = sysfs.path(path);
            match entry {
                Entry::Dir => fs::create_dir_all(&target)?,
                Entry::File(value) => {
                    parent(&target)?;
                    let text = if value.is_empty() {
                        String::new()
                    } else {
                        format!("{value}\n")
                    };
                    fs::write(&target, text)?;
                }
                Entry::Symlink(to) => {
                    parent(&target)?;
                    std::os::unix::fs::symlink(to, &target)?;
                }
                Entry::Same(_) => {}
            }
        }
        // After every file, so the order of the lines does not matter.
        for (path, entry) in &self.entries {
            if let Entry::Same(other) = entry {
                let target = sysfs.path(path);
                parent(&target)?;
                fs::hard_link(sysfs.path(other), &target).map_err(|err| {
                    io::Error::new(err.kind(), format!("{path} == {other}: {err}"))
                })?;
            }
        }
        for (path, mode) in &self.modes {
            fs::set_permissions(sysfs.path(path), fs::Permissions::from_mode(*mode))?;
        }
        Ok(sysfs)
    }

    fn read(&mut self, path: &Path, depth: u32) -> io::Result<()> {
        if depth > MAX_INCLUDE_DEPTH {
            return Err(invalid(format!(
                "{}: includes nest too deep",
                path.display()
            )));
        }
        let text = fs::read_to_string(path)
            .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", path.display())))?;
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let at = |err: io::Error| {
                io::Error::new(
                    err.kind(),
                    format!("{}:{}: {err}", path.display(), number + 1),
                )
            };
            self.line(path, line, depth).map_err(at)?;
        }
        Ok(())
    }

    fn line(&mut self, file: &Path, line: &str, depth: u32) -> io::Result<()> {
        if let Some(name) = line.strip_prefix("include ") {
            let dir = file.parent().unwrap_or(Path::new("."));
            return self.read(&dir.join(format!("{}.txt", name.trim())), depth + 1);
        }
        if let Some(path) = line.strip_prefix("remove ") {
            let path = checked(path.trim())?;
            let below = format!("{path}/");
            let gone = |p: &String| *p == path || p.starts_with(&below);
            self.entries.retain(|(p, _)| !gone(p));
            self.modes.retain(|(p, _)| !gone(p));
            return Ok(());
        }
        if let Some(rest) = line.strip_prefix("chmod ") {
            let (mode, path) = rest
                .trim()
                .split_once(' ')
                .ok_or_else(|| invalid("chmod wants a mode and a path".into()))?;
            let mode = u32::from_str_radix(mode, 8)
                .map_err(|_| invalid(format!("{mode:?} is not an octal mode")))?;
            let path = checked(path.trim())?;
            self.modes.retain(|(p, _)| *p != path);
            self.modes.push((path, mode));
            return Ok(());
        }
        let (path, entry) = if let Some((path, other)) = line.split_once(" == ") {
            (path, Entry::Same(checked(other.trim())?))
        } else if let Some((path, to)) = line.split_once(" -> ") {
            (path, Entry::Symlink(to.trim().to_owned()))
        } else if let Some((path, value)) = line.split_once('=') {
            (path, Entry::File(value.trim().to_owned()))
        } else if let Some(path) = line.strip_suffix('/') {
            (path, Entry::Dir)
        } else {
            return Err(invalid(format!("cannot read {line:?}")));
        };
        let path = checked(path.trim())?;
        self.entries.retain(|(p, _)| *p != path);
        self.entries.push((path, entry));
        Ok(())
    }
}

/// An absolute path that stays below the root of the tree.
fn checked(path: &str) -> io::Result<String> {
    let inside = path.starts_with('/')
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    if inside {
        Ok(path.trim_end_matches('/').to_owned())
    } else {
        Err(invalid(format!(
            "{path:?} is not an absolute path inside the tree"
        )))
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// A model built in a directory of its own below the system's temporary directory, removed
/// again when this is dropped. For tests: every step panics on failure.
pub struct FakeLaptop {
    root: PathBuf,
    sysfs: Sysfs,
}

impl FakeLaptop {
    pub fn new(model: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "legion-control-fake-{model}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let model = Model::named(model).unwrap_or_else(|err| panic!("model {model}: {err}"));
        let sysfs = model
            .build(&root)
            .unwrap_or_else(|err| panic!("model {}: {err}", model.name()));
        Self { root, sysfs }
    }

    pub fn sysfs(&self) -> &Sysfs {
        &self.sysfs
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Writes a file of the tree in place (a hard link stays one), making its directories.
    pub fn put(&self, absolute: &str, contents: &str) {
        let path = self.sysfs.path(absolute);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// Reads a file of the tree.
    pub fn get(&self, absolute: &str) -> String {
        fs::read_to_string(self.sysfs.path(absolute))
            .unwrap_or_else(|err| panic!("{absolute}: {err}"))
    }

    /// Removes a file or a directory with everything below it.
    pub fn remove(&self, absolute: &str) {
        let path = self.sysfs.path(absolute);
        if path.is_dir() && !path.is_symlink() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }

    /// Plants the files our kernel module shows on the 82RG, as if it had been bound here with
    /// `force=1`: the attributes of its WMI device and its hwmon device, which
    /// gets the number 90.
    pub fn bind_our_module(&self) {
        let reference = Model::named("82rg").expect("model 82rg");
        let hwmon = reference
            .entries
            .iter()
            .find_map(|(path, entry)| match entry {
                Entry::File(name) if name == crate::ids::HWMON_NAME => path.strip_suffix("/name"),
                _ => None,
            });
        let hwmon = hwmon.expect("the 82rg has our hwmon device");
        for (path, entry) in &reference.entries {
            let Entry::File(value) = entry else {
                continue;
            };
            let target = if path.starts_with(crate::paths::LCW_WMI_DIR) {
                path.clone()
            } else if let Some(file) = path.strip_prefix(hwmon) {
                format!("{}/hwmon90{file}", crate::paths::HWMON_ROOT)
            } else {
                continue;
            };
            let text = if value.is_empty() {
                String::new()
            } else {
                format!("{value}\n")
            };
            self.put(&target, &text);
        }
    }

    /// Loads the LenovoLegionLinux module and binds its platform driver to its own device, as
    /// 0.0.21 and newer do from Linux 7.0 on ([`bind_lll`]).
    pub fn bind_lll(&self) {
        bind_lll(&self.sysfs);
    }

    /// Makes a file impossible to read, also for root: a directory takes its place.
    pub fn unreadable(&self, absolute: &str) {
        let path = self.sysfs.path(absolute);
        let _ = fs::remove_file(&path);
        fs::create_dir_all(path).unwrap();
    }
}

/// Loads the LenovoLegionLinux module in a fake tree and binds its platform driver `legion` to its
/// own device `legion`, with the links the kernel makes ([`crate::lll::Lll::bound`]); nothing else of
/// it. For the tests of every crate, also those that hold only a [`Sysfs`].
pub fn bind_lll(sysfs: &Sysfs) {
    let module = sysfs
        .path(crate::paths::SYS_MODULE)
        .join(crate::lll::MODULE);
    let driver = sysfs.path(crate::paths::LLL_PLATFORM_DRIVER);
    let device = sysfs.path("/sys/devices/platform/legion");
    for dir in [&module, &driver, &device] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(module.join("refcnt"), "0\n").unwrap();
    let link = |target: &str, link: PathBuf| {
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(target, link).unwrap();
    };
    link("../../../../module/legion_laptop", driver.join("module"));
    link(
        "../../../../devices/platform/legion",
        driver.join(crate::paths::LLL_DEVICE_VIRTUAL),
    );
}

impl Drop for FakeLaptop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths;
    use std::os::unix::fs::MetadataExt as _;

    fn parse(text: &str) -> io::Result<Model> {
        let dir = scratch_dir();
        let file = dir.join("m.txt");
        fs::write(&file, text).unwrap();
        let model = Model::file(&file);
        fs::remove_dir_all(&dir).unwrap();
        model
    }

    fn scratch_dir() -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "legion-control-model-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn every_model_builds_and_names_its_sources() {
        let names = Model::names();
        assert!(names.len() >= 12, "{names:?}");
        for name in &names {
            let laptop = FakeLaptop::new(name);
            let sysfs = laptop.sysfs();
            assert!(
                sysfs.machine_type().is_some(),
                "{name}: every laptop has a machine type"
            );
            let text =
                fs::read_to_string(Path::new(MODELS_DIR).join(format!("{name}.txt"))).unwrap();
            assert!(
                text.starts_with('#')
                    && (text.contains("https://")
                        || text.contains("read on that laptop")
                        || text.contains("\ninclude ")),
                "{name}: the header says where the real facts come from"
            );
            assert!(
                text.contains("made up") || text.contains("Made up"),
                "{name}: the header says what is made up"
            );
        }
    }

    #[test]
    fn the_legacy_profile_and_its_only_handler_are_one_file() {
        let laptop = FakeLaptop::new("82rg");
        let legacy = laptop.sysfs().path(paths::PLATFORM_PROFILE);
        let handler = laptop
            .sysfs()
            .path("/sys/class/platform-profile/platform-profile-0/profile");
        assert_eq!(
            fs::metadata(&legacy).unwrap().ino(),
            fs::metadata(&handler).unwrap().ino()
        );
        fs::write(&legacy, "low-power").unwrap();
        assert_eq!(fs::read_to_string(&handler).unwrap(), "low-power");
    }

    #[test]
    fn the_format() {
        let dir = scratch_dir();
        fs::write(
            dir.join("base.txt"),
            "# base\n/a/b = one two\n/a/empty =\n/c/d = x\n/c/e = y\n/f/\n",
        )
        .unwrap();
        fs::write(
            dir.join("top.txt"),
            "include base\n/a/b = three\nremove /c\n/g == /a/b\n/h -> ../a\nchmod 0444 /a/b\n",
        )
        .unwrap();
        let model = Model::file(&dir.join("top.txt")).unwrap();
        assert_eq!(model.name(), "top");
        assert_eq!(model.value("/a/b"), Some("three"));
        assert_eq!(model.value("/c/d"), None);
        let root = dir.join("tree");
        let sysfs = model.build(&root).unwrap();
        assert_eq!(fs::read_to_string(sysfs.path("/a/b")).unwrap(), "three\n");
        assert_eq!(fs::read_to_string(sysfs.path("/a/empty")).unwrap(), "");
        assert!(!sysfs.path("/c").exists());
        assert!(sysfs.path("/f").is_dir());
        assert_eq!(fs::read_link(sysfs.path("/h")).unwrap(), Path::new("../a"));
        assert_eq!(fs::read_to_string(sysfs.path("/g")).unwrap(), "three\n");
        let mode = fs::metadata(sysfs.path("/g")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o444);
        // Only into an empty directory.
        assert!(model.build(&root).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mistakes_are_refused() {
        for text in [
            "relative = 1",
            "/a/../../etc/passwd = 1",
            "/a == ../b",
            "just words",
            "chmod 999 /a",
            "include missing",
        ] {
            assert!(parse(text).is_err(), "{text:?}");
        }
        assert!(Model::named("../82rg").is_err());
        let looping = scratch_dir();
        fs::write(looping.join("loop.txt"), "include loop\n").unwrap();
        assert!(Model::file(&looping.join("loop.txt")).is_err());
        fs::remove_dir_all(&looping).unwrap();
    }

    #[test]
    fn a_file_can_be_made_unreadable() {
        let laptop = FakeLaptop::new("82rg");
        laptop.unreadable(paths::PLATFORM_PROFILE_CHOICES);
        assert!(fs::read_to_string(laptop.sysfs().path(paths::PLATFORM_PROFILE_CHOICES)).is_err());
    }
}
