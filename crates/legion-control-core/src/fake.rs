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

/// What a file of a tree holds while reading it fails with `EINVAL`, as the kernel's `charge_types`
/// does while conservation and rapid charge are both on. A plain file cannot refuse a read:
/// [`crate::read::read_attr`] does it for this content, in a build with this module alone. A write
/// takes its place, as it does in the kernel.
pub const EINVAL: &str = "(read fails: EINVAL)\n";

/// A file of this name next to `charge_types` makes its answers late
/// ([`crate::read::ChargeTypes::late`]) without anybody having to wait, in the same builds: all of
/// them, or as many more as it says.
pub const LATE: &str = "(charge_types answers late)";

/// This answer of `file` is late ([`LATE`]).
pub(crate) fn is_late(file: &Path) -> bool {
    let marker = file.with_file_name(LATE);
    let Ok(text) = fs::read_to_string(&marker) else {
        return false;
    };
    match text.trim().parse::<u32>() {
        Ok(0) => false,
        Ok(left) => fs::write(marker, (left - 1).to_string()).is_ok(),
        Err(_) => true,
    }
}

/// How deep `include` may nest.
const MAX_INCLUDE_DEPTH: u32 = 8;

/// One line of a model.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    /// A file holding the value and a newline (an empty value: an empty file).
    File(String),
    /// A file holding exactly these bytes (binary files, such as ACPI tables). Only from code
    /// ([`Model::put_bytes`]): a model file has no way to write one.
    Bytes(Vec<u8>),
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

    /// Adds a file holding exactly `bytes`, replacing an entry of the same path.
    pub fn put_bytes(&mut self, absolute: &str, bytes: &[u8]) -> io::Result<()> {
        let path = checked(absolute)?;
        self.entries.retain(|(p, _)| *p != path);
        self.entries.push((path, Entry::Bytes(bytes.to_vec())));
        Ok(())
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
                Entry::Bytes(bytes) => {
                    parent(&target)?;
                    fs::write(&target, bytes)?;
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

    /// Writes a file of the tree that holds exactly `bytes` (an ACPI table, say), making its
    /// directories. The text of a model has no binary files; tests add them with this.
    pub fn put_bytes(&self, absolute: &str, bytes: &[u8]) {
        let path = self.sysfs.path(absolute);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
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

    /// The LenovoLegionLinux module lets go of the laptop ([`Self::bind_lll`]): loaded, bound to
    /// nothing.
    pub fn release_lll(&self) {
        self.remove(&format!(
            "{}/{}",
            crate::paths::LLL_PLATFORM_DRIVER,
            crate::paths::LLL_DEVICE_VIRTUAL
        ));
    }

    /// Unloads the LenovoLegionLinux module that [`Self::bind_lll`] loaded.
    pub fn unload_lll(&self) {
        self.remove(crate::paths::LLL_PLATFORM_DRIVER);
        self.remove("/sys/devices/platform/legion");
        self.remove(&format!(
            "{}/{}",
            crate::paths::SYS_MODULE,
            crate::lll::MODULE
        ));
    }

    /// Loads the read-only sensors module, or loads it again: its folder below `/sys/module` (a
    /// new one, with another inode than any before), its platform device with a `status`, and its
    /// hwmon device, number 91, with `channels`, each a name and its raw value
    /// (`("temp1", "48000")`), with the module's labels. Without channels it has no hwmon device.
    pub fn bind_sensors_module(&self, channels: &[(&str, &str)]) {
        self.begin_sensors_module();
        let device = crate::paths::SENSORS_DEVICE;
        if !channels.is_empty() {
            let hwmon = format!("{device}/hwmon/hwmon91");
            self.put(
                &format!("{hwmon}/name"),
                &format!("{}\n", crate::ids::SENSORS_MODULE),
            );
            for (channel, value) in channels {
                let label = match *channel {
                    "fan1" => "Fan 1",
                    "fan2" => "Fan 2",
                    "temp1" => "EC CPU",
                    "temp2" => "EC GPU",
                    other => panic!("{other} is no channel of the sensors module"),
                };
                self.put(&format!("{hwmon}/{channel}_input"), &format!("{value}\n"));
                self.put(&format!("{hwmon}/{channel}_label"), &format!("{label}\n"));
            }
            let class = self.sysfs.path(crate::paths::HWMON_ROOT);
            fs::create_dir_all(&class).unwrap();
            std::os::unix::fs::symlink(
                format!(
                    "../../devices/platform/{}/hwmon/hwmon91",
                    crate::ids::SENSORS_MODULE
                ),
                class.join("hwmon91"),
            )
            .unwrap();
        }
        self.sensors_status(if channels.is_empty() {
            "g0-sensors-a NO_GUID\ng1-sensors-a DIGEST\n"
        } else {
            "g0-sensors-a NO_GUID\ng1-sensors-a OK\n"
        });
    }

    /// The sensors module as it is while it loads: its folder below `/sys/module` is there, its
    /// device is not yet. What an earlier load showed is gone.
    pub fn begin_sensors_module(&self) {
        self.unload_sensors_module();
        self.put(
            &format!(
                "{}/{}/version",
                crate::paths::SYS_MODULE,
                crate::ids::SENSORS_MODULE
            ),
            "0.1.0\n",
        );
    }

    /// Writes the `status` of the sensors module.
    pub fn sensors_status(&self, status: &str) {
        self.put(&format!("{}/status", crate::paths::SENSORS_DEVICE), status);
    }

    /// Unloads the sensors module, if it is loaded. Its folder is kept under another name, so
    /// that no later one gets its inode, as sysfs gives none twice.
    pub fn unload_sensors_module(&self) {
        static UNLOADED: AtomicU32 = AtomicU32::new(0);
        let module = self
            .sysfs
            .path(crate::paths::SYS_MODULE)
            .join(crate::ids::SENSORS_MODULE);
        if module.exists() {
            let kept = self.root.join(format!(
                "unloaded-{}",
                UNLOADED.fetch_add(1, Ordering::Relaxed)
            ));
            fs::rename(&module, kept).unwrap();
        }
        let class = self.sysfs.path(crate::paths::HWMON_ROOT).join("hwmon91");
        if class.is_symlink() {
            fs::remove_file(class).unwrap();
        }
        let _ = fs::remove_dir_all(self.sysfs.path(crate::paths::SENSORS_DEVICE));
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

// A synthetic firmware for the firmware test ([`crate::fwtest`]): tables written by the test
// assembler from made-up names (no firmware's bytes), and the kernel's WMI devices that point to
// them. Every name, GUID record and number here is made up, apart from the catalogue's GUIDs.

/// The families of firmware the firmware test knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// GameZone only: fan speeds and temperatures as GameZone methods 8, 9, 18 and 19.
    G0,
    /// The fan methods: `FAN.7.<sub>` speeds and `FAN.8.<sub>` temperatures.
    G1,
    /// "Other": method 17 with a 32-bit feature id, and its data blocks.
    G2,
}

/// A synthetic firmware: the shape, what differs from one machine to another with the same
/// BIOS, and the variants the tests of the firmware test need.
#[derive(Clone, Debug)]
pub struct SyntheticFirmware {
    pub shape: Shape,
    /// The address of the firmware's RAM area (a SystemMemory region).
    pub gnvs: u64,
    pub oem_id: [u8; 6],
    pub oem_table_id: &'static str,
    pub oem_revision: u32,
    /// The value of a `Name` that a getter returns.
    pub name_value: u64,
    /// The number of the first SSDT (`SSDT<n>`, `SSDT<n+1>` …).
    pub first_ssdt: u32,
    /// Unrelated `Name`s declared first, which move every object to another place.
    pub padding: usize,
    /// The handlers live in an SSDT that adds them to the DSDT's device.
    pub handlers_in_ssdt: bool,
    /// `_WDG` is a method rather than a buffer.
    pub method_wdg: bool,
    /// GameZone moves to a second WMI device, and both devices use object id `AA`.
    pub shared_object_id: bool,
    /// The kernel lists the first GUID twice (`<GUID>-1`).
    pub duplicate_guid: bool,
    /// The kernel names every WMI device `<GUID>-N` (without its legacy names).
    pub numbered_names: bool,
    /// The `_WDG` flags of the first method GUID other than GameZone (the fan methods, "Other"),
    /// instead of 0x2; the handler stays as it is.
    pub main_flags: Option<u8>,
    /// The data blocks are expensive (flag 0x1), with a `WC<object>` method.
    pub expensive_blocks: bool,
    /// `_WDG` is `Buffer (size) { bytes }` with a size below its bytes, and five bytes more than
    /// its records (the kernel reads as many records as fit).
    pub odd_wdg: bool,
    /// The WMI devices say `PNP0C14` with `_CID`, not `_HID`.
    pub cid_only: bool,
    /// The WMI devices define `_HID` twice.
    pub hid_twice: bool,
    /// The kernel's WMI devices are written (else only the tables).
    pub live_map: bool,
    /// The second fan's getter reads the first fan's field (one fan shown twice).
    pub mirrored_fans: bool,
    /// The second fan's getter reads the first fan's field shifted right by 4 (another half of
    /// it: the same field, other code).
    pub shifted_fans: bool,
}

/// A GUID of a synthetic device: an event, so that records of every kind are there.
const SYNTHETIC_EVENT: &str = "4C435445-5645-4E54-8000-000000000001";

/// One GUID of a synthetic WMI device.
struct Declared {
    guid: &'static str,
    object: &'static str,
    /// 0x2 method, 0x8 event, 0 data block.
    flags: u8,
    /// The flags `_WDG` declares, when they are not `flags`.
    declared_flags: Option<u8>,
    /// The handler's body (`WM<object>` or `WQ<object>`); none for an event.
    handler: Option<Vec<crate::aml::asm::Aml>>,
}

impl SyntheticFirmware {
    pub fn new(shape: Shape) -> Self {
        Self {
            shape,
            gnvs: 0x9A00_1018,
            oem_id: *b"LCTEST",
            oem_table_id: "LCSYNTH",
            oem_revision: 1,
            name_value: 1,
            first_ssdt: 1,
            padding: 0,
            handlers_in_ssdt: false,
            method_wdg: false,
            shared_object_id: false,
            duplicate_guid: false,
            numbered_names: false,
            main_flags: None,
            expensive_blocks: false,
            odd_wdg: false,
            cid_only: false,
            hid_twice: false,
            live_map: true,
            mirrored_fans: false,
            shifted_fans: false,
        }
    }

    /// The field the second fan's getter reads ([`fan_read`]).
    fn second_fan(&self) -> &'static str {
        match (self.mirrored_fans, self.shifted_fans) {
            (_, true) => "FAN1>>4",
            (true, false) => "FAN1",
            (false, false) => "FAN2",
        }
    }

    /// The WMI devices (`WMI1`, `WMI2`) and the GUIDs each declares.
    fn devices(&self) -> Vec<(&'static str, Vec<Declared>)> {
        use crate::ids;
        let shared = |object: &'static str| if self.shared_object_id { "AA" } else { object };
        let gamezone = Declared {
            guid: ids::WMI_GAMEZONE,
            object: shared("G1"),
            flags: 0x2,
            declared_flags: None,
            handler: Some(gamezone_handler(self.shape, self.second_fan())),
        };
        let event = Declared {
            guid: SYNTHETIC_EVENT,
            object: "D0",
            flags: 0x8,
            declared_flags: None,
            handler: None,
        };
        let block = |guid: &'static str, object: &'static str| Declared {
            guid,
            object,
            flags: 0,
            declared_flags: self.expensive_blocks.then_some(0x1),
            handler: Some(block_handler()),
        };
        let mut first = match self.shape {
            Shape::G0 => vec![],
            Shape::G1 => vec![
                Declared {
                    guid: ids::WMI_FAN,
                    object: shared("F1"),
                    flags: 0x2,
                    declared_flags: self.main_flags,
                    handler: Some(fan_handler(self.second_fan())),
                },
                block(ids::WMI_FAN_TABLE, "FT"),
            ],
            Shape::G2 => vec![
                Declared {
                    guid: ids::WMI_OTHER,
                    object: shared("O1"),
                    flags: 0x2,
                    declared_flags: self.main_flags,
                    handler: Some(other_handler(self.second_fan())),
                },
                block(ids::WMI_CD00, "C0"),
                block(ids::WMI_FAN_TEST_DATA, "T0"),
            ],
        };
        if self.shared_object_id {
            first.push(event);
            vec![("WMI1", first), ("WMI2", vec![gamezone])]
        } else {
            first.insert(0, gamezone);
            first.push(event);
            vec![("WMI1", first)]
        }
    }

    /// The tables, by name in `/sys/firmware/acpi/tables`, in load order.
    pub fn tables(&self) -> Vec<(String, Vec<u8>)> {
        use crate::aml::asm::{self, Fld};
        let header = |signature: &str| asm::Header {
            oem_id: self.oem_id,
            oem_revision: self.oem_revision,
            ..asm::Header::new(signature, 2, self.oem_table_id)
        };
        let mut ssdt_handlers = Vec::new();
        let mut wmi_devices = Vec::new();
        for (name, declared) in self.devices() {
            let mut records = Vec::new();
            let mut handlers = Vec::new();
            for d in &declared {
                records.extend(crate::fwtest::wmi_map::guid_bytes(d.guid).expect("a GUID"));
                records.extend(d.object.as_bytes());
                records.extend([1, d.declared_flags.unwrap_or(d.flags)]);
                if let Some(body) = &d.handler {
                    let prefix = if d.flags & 0x2 != 0 { "WM" } else { "WQ" };
                    let argc = if d.flags & 0x2 != 0 { 3 } else { 1 };
                    let method_name = format!("{prefix}{}", d.object);
                    handlers.push(asm::method(&method_name, argc, true, 0, body));
                    if d.declared_flags.is_some_and(|flags| flags & 0x1 != 0) {
                        // Enables the block: writes the EC.
                        let enable = format!("WC{}", d.object);
                        let body = [asm::store(asm::arg(0), asm::path(&ec("FSMD")))];
                        handlers.push(asm::method(&enable, 1, true, 0, &body));
                    }
                }
            }
            let wdg = if self.method_wdg {
                asm::method("_WDG", 0, false, 0, &[asm::ret(asm::buffer(&records))])
            } else if self.odd_wdg {
                let mut bytes = records.clone();
                bytes.extend([0xEE; 5]);
                let size = asm::int(records.len() as u64 - 3);
                asm::name("_WDG", asm::buffer_sized(size, &bytes))
            } else {
                asm::name("_WDG", asm::buffer(&records))
            };
            let id = || asm::dword(asm::eisa_id("PNP0C14"));
            let mut body = vec![asm::name(if self.cid_only { "_CID" } else { "_HID" }, id())];
            if self.hid_twice {
                body.push(asm::name("_HID", id()));
            }
            body.extend([asm::name("_UID", asm::string(name)), wdg]);
            if self.handlers_in_ssdt {
                ssdt_handlers.push(asm::scope(&format!("\\_SB.{name}"), &handlers));
            } else {
                body.extend(handlers);
            }
            wmi_devices.push(asm::device(name, &body));
        }
        let ec = asm::device(
            "EC0",
            &[
                asm::name("_HID", asm::dword(asm::eisa_id("PNP0C09"))),
                asm::region("ERAM", 3, asm::zero(), asm::int(0x100)),
                asm::field(
                    "ERAM",
                    0x11,
                    &[
                        Fld::Offset(0x20),
                        Fld::Named("FAN1", 8),
                        Fld::Named("FAN2", 8),
                        Fld::Offset(0x40),
                        Fld::Named("TMP1", 8),
                        Fld::Named("TMP2", 8),
                        Fld::Named("ADPT", 8),
                        Fld::Named("FSMD", 8),
                        Fld::Offset(0x50),
                        Fld::Named("FCV0", 8),
                    ],
                ),
                asm::mutex("ECMX", 0),
            ],
        );
        let lpc = asm::device(
            "LPC0",
            &[
                ec,
                asm::region("SMIP", 1, asm::int(0xB2), asm::one()),
                asm::field("SMIP", 0x01, &[Fld::Named("SMIC", 8)]),
            ],
        );
        let mut sb = vec![asm::device("PCI0", &[asm::name("_ADR", asm::zero()), lpc])];
        sb.extend(wmi_devices);
        let mut body: Vec<asm::Aml> = (0..self.padding)
            .map(|i| asm::name(&format!("P{i:03}"), asm::zero()))
            .collect();
        body.extend([
            asm::region("GNVS", 0, asm::int(self.gnvs), asm::int(0x100)),
            asm::field(
                "GNVS",
                0x00,
                &[
                    Fld::Offset(0x10),
                    Fld::Named("GMOD", 8),
                    Fld::Named("GMUX", 8),
                ],
            ),
            asm::name("GVER", asm::int(self.name_value)),
            asm::scope("\\_SB", &sb),
        ]);
        let mut tables = vec![("DSDT".to_owned(), asm::table_with(&header("DSDT"), &body))];
        let mut ssdts = vec![asm::table_with(
            &header("SSDT"),
            &[asm::scope(
                "\\_SB",
                &[asm::device(
                    "LCTD",
                    &[
                        asm::name("_HID", asm::string("LCTS0001")),
                        asm::name("_STA", asm::byte(0x0F)),
                    ],
                )],
            )],
        )];
        if self.handlers_in_ssdt {
            ssdts.push(asm::table_with(&header("SSDT"), &ssdt_handlers));
        }
        for (i, ssdt) in ssdts.into_iter().enumerate() {
            tables.push((format!("SSDT{}", self.first_ssdt + i as u32), ssdt));
        }
        tables
    }

    /// Writes the tables, and (with [`SyntheticFirmware::live_map`]) the kernel's WMI devices:
    /// `/sys/bus/wmi/devices/<GUID>` links to the device below `PNP0C14:0n`, whose
    /// `firmware_node` links to the ACPI device with its `path`. A WMI device the model already
    /// has as a plain folder (the 82RG's attributes of our module) moves there, behind the link;
    /// one of a GUID this firmware does not declare stays a plain folder, which is not a device
    /// of the kernel's bus.
    pub fn install(&self, laptop: &FakeLaptop) {
        let tables = laptop.sysfs().path(crate::paths::ACPI_TABLES);
        if tables.exists() {
            fs::remove_dir_all(&tables).unwrap();
        }
        for (name, bytes) in self.tables() {
            laptop.put_bytes(&format!("{}/{name}", crate::paths::ACPI_TABLES), &bytes);
        }
        if !self.live_map {
            return;
        }
        let bus = laptop.sysfs().path(crate::paths::WMI_DEVICES);
        fs::create_dir_all(&bus).unwrap();
        for (index, (name, declared)) in self.devices().into_iter().enumerate() {
            let acpi = format!("PNP0C14:{index:02}");
            let platform = format!("/sys/devices/platform/{acpi}");
            let node = format!("/sys/devices/LNXSYSTM:00/LNXSYBUS:00/{acpi}");
            laptop.put(&format!("{node}/path"), &format!("\\_SB_.{name}\n"));
            laptop.put(&format!("{node}/uid"), &format!("{name}\n"));
            let link = laptop.sysfs().path(&format!("{platform}/firmware_node"));
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            let _ = fs::remove_file(&link);
            std::os::unix::fs::symlink(format!("../../LNXSYSTM:00/LNXSYBUS:00/{acpi}"), &link)
                .unwrap();
            for (i, d) in declared.iter().enumerate() {
                let duplicated = self.duplicate_guid && index == 0 && i == 0;
                let names: Vec<String> = match (duplicated, self.numbered_names) {
                    (false, false) => vec![d.guid.to_owned()],
                    (true, false) => vec![d.guid.to_owned(), format!("{}-1", d.guid)],
                    // The kernel's own numbers, unique over every device.
                    (false, true) => vec![format!("{}-{}", d.guid, 10 * index + i)],
                    (true, true) => vec![
                        format!("{}-{}", d.guid, 10 * index + i),
                        format!("{}-{}", d.guid, 90 + i),
                    ],
                };
                for (n, wmi_name) in names.iter().enumerate() {
                    let real = format!("{platform}/wmi_bus/wmi_bus-{acpi}/{wmi_name}");
                    let at = bus.join(wmi_name);
                    // The model's folder has the legacy name.
                    let plain = if n == 0 { bus.join(d.guid) } else { at.clone() };
                    if plain.is_dir() && !plain.is_symlink() {
                        move_dir(&plain, &laptop.sysfs().path(&real));
                    }
                    laptop.put(&format!("{real}/guid"), &format!("{}\n", d.guid));
                    laptop.put(&format!("{real}/instance_count"), "1\n");
                    if d.flags & 0x8 != 0 {
                        laptop.put(&format!("{real}/notify_id"), &format!("{}\n", d.object));
                    } else {
                        laptop.put(&format!("{real}/object_id"), &format!("{}\n", d.object));
                    }
                    if d.flags & 0xA == 0 {
                        laptop.put(&format!("{real}/setable"), "0\n");
                    }
                    let _ = fs::remove_file(&at);
                    let below_sys = real.strip_prefix("/sys").expect("a path below /sys");
                    std::os::unix::fs::symlink(format!("../../..{below_sys}"), &at).unwrap();
                }
            }
        }
    }
}

/// Writes a synthetic firmware of `shape` into the fake laptop: tables, WMI devices and their
/// ACPI paths ([`SyntheticFirmware`]).
pub fn synthetic_firmware(laptop: &FakeLaptop, shape: Shape) {
    SyntheticFirmware::new(shape).install(laptop);
}

/// The absolute path of an object of the synthetic EC.
const EC: &str = "\\_SB.PCI0.LPC0.EC0";

fn ec(seg: &str) -> String {
    format!("{EC}.{seg}")
}

/// A fan's field of the EC; `FIELD>>4` is `ShiftRight (FIELD, 4)`.
fn fan_read(field: &str) -> crate::aml::asm::Aml {
    use crate::aml::asm;
    use crate::aml::parse::op;
    match field.strip_suffix(">>4") {
        Some(field) => asm::op(
            op::SHIFT_RIGHT,
            &[asm::path(&ec(field)), asm::byte(4), asm::null()],
        ),
        None => asm::path(&ec(field)),
    }
}

/// `Local0 = Zero; If (Acquire (ECMX, 0xA000) == Zero) { Local0 = <field> * 100;
/// Release (ECMX) } Return (Local0)`.
fn fan_arm(field: &str) -> Vec<crate::aml::asm::Aml> {
    use crate::aml::asm;
    use crate::aml::parse::op;
    vec![
        asm::store(asm::zero(), asm::local(0)),
        asm::if_(
            asm::equal(asm::acquire(&ec("ECMX"), 0xA000), asm::zero()),
            &[
                asm::store(
                    asm::op(
                        op::MULTIPLY,
                        &[fan_read(field), asm::byte(100), asm::null()],
                    ),
                    asm::local(0),
                ),
                asm::release(&ec("ECMX")),
            ],
        ),
        asm::ret(asm::local(0)),
    ]
}

/// `If (Arg1 == method) { body }`.
fn on_method(method: u8, body: &[crate::aml::asm::Aml]) -> crate::aml::asm::Aml {
    use crate::aml::asm;
    asm::if_(asm::equal(asm::arg(1), asm::byte(method)), body)
}

/// `If (ToInteger (Arg2) == value) { body }`.
fn on_input(value: u32, body: &[crate::aml::asm::Aml]) -> crate::aml::asm::Aml {
    use crate::aml::asm;
    asm::if_(
        asm::equal(asm::to_integer(asm::arg(2)), asm::dword(value)),
        body,
    )
}

/// The G1 fan methods: speeds under the EC mutex, temperatures, full speed, the fan table.
fn fan_handler(fan2: &str) -> Vec<crate::aml::asm::Aml> {
    use crate::aml::asm;
    let set = |field: &str| {
        vec![
            asm::store(asm::to_integer(asm::arg(2)), asm::path(&ec(field))),
            asm::ret(asm::zero()),
        ]
    };
    vec![
        on_method(
            7,
            &[on_input(0, &fan_arm("FAN1")), on_input(1, &fan_arm(fan2))],
        ),
        on_method(
            8,
            &[
                on_input(3, &[asm::ret(asm::path(&ec("TMP1")))]),
                on_input(4, &[asm::ret(asm::path(&ec("TMP2")))]),
            ],
        ),
        on_method(1, &[asm::ret(asm::path(&ec("FSMD")))]),
        on_method(2, &set("FSMD")),
        on_method(5, &[asm::ret(asm::path(&ec("FCV0")))]),
        on_method(6, &set("FCV0")),
        asm::ret(asm::zero()),
    ]
}

/// GameZone: the mode from the firmware's RAM, the adapter from the EC, a version `Name`, the
/// MUX (its setter writes the SMI port), and on G0 the fans and temperatures.
fn gamezone_handler(shape: Shape, fan2: &str) -> Vec<crate::aml::asm::Aml> {
    use crate::aml::asm;
    use crate::aml::parse::op;
    let mut body = vec![
        on_method(45, &[asm::ret(asm::path("\\GMOD"))]),
        on_method(55, &[asm::ret(asm::path("\\GMOD"))]),
        on_method(47, &[asm::ret(asm::path(&ec("ADPT")))]),
        on_method(4, &[asm::ret(asm::path("\\GVER"))]),
        on_method(41, &[asm::ret(asm::path("\\GMUX"))]),
        on_method(
            42,
            &[
                asm::store(asm::byte(0xA0), asm::path("\\_SB.PCI0.LPC0.SMIC")),
                asm::ret(asm::zero()),
            ],
        ),
    ];
    if shape == Shape::G0 {
        let times_100 = |field: &str| {
            vec![asm::ret(asm::op(
                op::MULTIPLY,
                &[fan_read(field), asm::byte(100), asm::null()],
            ))]
        };
        body.extend([
            on_method(8, &times_100("FAN1")),
            on_method(9, &times_100(fan2)),
            on_method(18, &[asm::ret(asm::path(&ec("TMP1")))]),
            on_method(19, &[asm::ret(asm::path(&ec("TMP2")))]),
        ]);
    }
    body.push(asm::ret(asm::zero()));
    body
}

/// "Other" method 17: `CreateByteField (Arg2, 3, GFDI)`, a `Switch` on that byte, then the whole
/// id compared in each case.
fn other_handler(fan2: &str) -> Vec<crate::aml::asm::Aml> {
    use crate::aml::asm::{self, Case};
    use crate::aml::parse::op;
    let (temp, switch) = asm::switch(
        "_T_0",
        asm::to_integer(asm::path("GFDI")),
        &[
            (
                Case::Value(asm::byte(4)),
                vec![
                    on_input(0x0403_0001, &fan_arm("FAN1")),
                    on_input(0x0403_0002, &fan_arm(fan2)),
                ],
            ),
            (
                Case::Value(asm::byte(5)),
                vec![
                    on_input(0x0504_0000, &[asm::ret(asm::path(&ec("TMP1")))]),
                    on_input(0x0505_0000, &[asm::ret(asm::path(&ec("TMP2")))]),
                ],
            ),
        ],
        None,
    );
    vec![
        temp,
        on_method(
            17,
            &[
                asm::create(op::CREATE_BYTE_FIELD, asm::arg(2), asm::byte(3), "GFDI"),
                switch,
            ],
        ),
        asm::ret(asm::zero()),
    ]
}

/// A data block: a buffer from the EC.
fn block_handler() -> Vec<crate::aml::asm::Aml> {
    use crate::aml::asm;
    vec![asm::ret(asm::path(&ec("FCV0")))]
}

/// Moves a folder of the tree, and points the relative links in it at their targets again.
fn move_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let link = entry.path();
        let Ok(target) = fs::read_link(&link) else {
            continue;
        };
        if target.is_absolute() {
            continue;
        }
        let absolute = lexical(&from.join(&target));
        let new = relative(to, &absolute);
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(new, &link).unwrap();
    }
    fs::rename(from, to).unwrap();
}

/// `path` with `.` and `..` worked out, without looking at the file system.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// The relative path from the folder `from` to `to` (both absolute, worked out).
fn relative(from: &Path, to: &Path) -> PathBuf {
    let from: Vec<Component> = from.components().collect();
    let to: Vec<Component> = to.components().collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for component in &to[common..] {
        out.push(component);
    }
    out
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
    fn binary_files_keep_every_byte() {
        let bytes = [0x00, 0xFF, b'\n', 0x5B, 0x80, 0x00];
        let laptop = FakeLaptop::new("82rg");
        laptop.put_bytes("/sys/firmware/acpi/tables/SSDT1", &bytes);
        let path = laptop.sysfs().path("/sys/firmware/acpi/tables/SSDT1");
        assert_eq!(fs::read(&path).unwrap(), bytes);

        let mut model = Model::named("82rg").unwrap();
        model
            .put_bytes("/sys/firmware/acpi/tables/DSDT", &bytes)
            .unwrap();
        model
            .put_bytes("/sys/firmware/acpi/tables/DSDT", &bytes[1..])
            .unwrap();
        assert!(model.put_bytes("relative", &bytes).is_err());
        assert_eq!(model.value("/sys/firmware/acpi/tables/DSDT"), None);
        let dir = scratch_dir();
        let sysfs = model.build(&dir.join("tree")).unwrap();
        assert_eq!(
            fs::read(sysfs.path("/sys/firmware/acpi/tables/DSDT")).unwrap(),
            bytes[1..]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_synthetic_firmware_changes_nothing_else_of_the_model() {
        for name in Model::names() {
            for shape in [Shape::G0, Shape::G1, Shape::G2] {
                let laptop = FakeLaptop::new(&name);
                let sysfs = laptop.sysfs();
                let before = (
                    sysfs.capabilities(),
                    sysfs.state(),
                    crate::support::of(sysfs),
                    crate::lll::Lll::detect(sysfs),
                );
                synthetic_firmware(&laptop, shape);
                let after = (
                    sysfs.capabilities(),
                    sysfs.state(),
                    crate::support::of(sysfs),
                    crate::lll::Lll::detect(sysfs),
                );
                assert_eq!(after, before, "{name} {shape:?}");
                let tables = sysfs.path(paths::ACPI_TABLES);
                assert!(tables.join("DSDT").is_file(), "{name}");
                assert!(tables.join("SSDT1").is_file(), "{name}");
                let gamezone = sysfs.path(paths::GAMEZONE_WMI_DEVICE);
                assert!(gamezone.is_symlink(), "{name}");
                let real = fs::canonicalize(&gamezone).unwrap();
                let bus = "platform/PNP0C14:00/wmi_bus/wmi_bus-PNP0C14:00";
                let below = format!("{bus}/{}", crate::ids::WMI_GAMEZONE);
                assert!(real.ends_with(&below), "{real:?}");
                let node = real.parent().unwrap().parent().unwrap().parent().unwrap();
                assert_eq!(
                    fs::read_to_string(node.join("firmware_node/path")).unwrap(),
                    "\\_SB_.WMI1\n"
                );
            }
        }
    }

    #[test]
    fn links_of_a_moved_wmi_device_still_lead_to_their_targets() {
        let laptop = FakeLaptop::new("lll-0.1.11-7.0");
        let driver = laptop
            .sysfs()
            .path(paths::GAMEZONE_WMI_DEVICE)
            .join("driver");
        let before = fs::canonicalize(&driver).unwrap();
        synthetic_firmware(&laptop, Shape::G2);
        assert!(fs::symlink_metadata(&driver).unwrap().is_symlink());
        assert_eq!(fs::canonicalize(&driver).unwrap(), before);
        // The 82RG's attributes of our module are behind the link too.
        let laptop = FakeLaptop::new("82rg");
        let mode = format!("{}/{}", paths::LCW_WMI_DIR, paths::THERMAL_MODE_SELECTED);
        let before = laptop.get(&mode);
        synthetic_firmware(&laptop, Shape::G1);
        assert_eq!(laptop.get(&mode), before);
        assert!(laptop.sysfs().path(paths::LCW_WMI_DIR).is_symlink());
    }

    #[test]
    fn a_file_can_be_made_unreadable() {
        let laptop = FakeLaptop::new("82rg");
        laptop.unreadable(paths::PLATFORM_PROFILE_CHOICES);
        assert!(fs::read_to_string(laptop.sysfs().path(paths::PLATFORM_PROFILE_CHOICES)).is_err());
    }
}
