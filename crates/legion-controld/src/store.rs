//! Small JSON files the daemon keeps between runs (docs/DESIGN.md, "Persistence").
//!
//! Two places, both managed by systemd for the real service:
//! * [`Store::state`]: `StateDirectory=legion-controld` (`/var/lib/legion-controld`), kept across
//!   reboots: the user's explicit choices (custom limits, fan curve, overdrive, GPU overclock,
//!   the GPU mode for the next start-ups, the thermal mode per power source, the charging mode).
//! * [`Store::runtime`]: `RuntimeDirectory=legion-controld` (`/run/legion-controld`, a tmpfs kept
//!   across service restarts by `RuntimeDirectoryPreserve=yes`), emptied by every reboot: facts
//!   that are only true until the next boot, such as a pending GPU MUX change.
//!
//! Development mode (`--session-bus`, never root) keeps both under the user's own directories.
//! Each owner module uses its own file name, so no two modules write the same file.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::warn;

/// File of the firmware settings (owner: `crate::firmware`).
pub const FIRMWARE_FILE: &str = "firmware.json";
/// File of the GPU settings that survive a reboot (owner: `crate::gpu`).
pub const GPU_FILE: &str = "gpu.json";
/// File of the GPU facts valid until the next boot, in the runtime store (owner: `crate::gpu`).
pub const GPU_PENDING_FILE: &str = "gpu-pending.json";
/// File of the GPU mode chosen for the next start-ups, in the state store (owner: `crate::gpu`).
/// Also read, never written, by the start-up helper (`legion-controld --gpu-boot`).
pub const GPU_BOOT_FILE: &str = "gpu-boot.json";
/// Exists while Hybrid-Auto is chosen, in the state store (owner: `crate::gpu`). Also the start
/// condition of `legion-control-gpu-auto.service`, which stops once it is gone.
pub const GPU_AUTO_FILE: &str = "gpu-auto.json";
/// File of the thermal modes per power source, in the state store (owner: `crate::power_modes`).
pub const POWER_MODES_FILE: &str = "power-modes.json";
/// Exists while switching the mode with the power source is on, in the state store (owner:
/// `crate::power_modes`). Also the start condition of `legion-control-power-modes.service`, which
/// starts the daemon at boot.
pub const POWER_MODES_ON_FILE: &str = "power-modes-on.json";

/// The charging mode chosen through the service, the last one it read and in which boot, in the
/// state store (owner: `crate::charging`). Exists from the first choice on; also a start condition
/// of `legion-control-power-modes.service`, which starts the daemon at boot.
pub const CHARGING_FILE: &str = "charging-mode.json";

/// Larger files are not ours (or corrupt) and are ignored instead of read into memory.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// The system service's state store; the start-up helper reads it here (it has no
/// `StateDirectory=`, which would order it after the mounts and so after udev).
pub const SYSTEM_STATE_DIR: &str = "/var/lib/legion-controld";
const SYSTEM_RUNTIME_DIR: &str = "/run/legion-controld";
/// Development mode: overrides the state directory (the runtime one is `<it>/run`).
pub const DEV_STATE_DIR_ENV: &str = "LEGION_CONTROL_STATE_DIR";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Survives reboots. `dev`: development mode (session bus).
    pub fn state(dev: bool) -> Self {
        if dev {
            return Self::new(dev_root());
        }
        Self::new(systemd_dir("STATE_DIRECTORY").unwrap_or_else(|| SYSTEM_STATE_DIR.into()))
    }

    /// Emptied by every reboot. `dev`: development mode (session bus).
    pub fn runtime(dev: bool) -> Self {
        if dev {
            return Self::new(dev_root().join("run"));
        }
        Self::new(systemd_dir("RUNTIME_DIRECTORY").unwrap_or_else(|| SYSTEM_RUNTIME_DIR.into()))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The stored value, or `T::default()` when the file is missing, too large or unreadable
    /// (logged: a broken file must never stop the daemon).
    pub fn load<T: DeserializeOwned + Default>(&self, name: &str) -> T {
        let path = self.dir.join(name);
        match read_limited(&path) {
            Ok(Some(text)) => serde_json::from_str(&text).unwrap_or_else(|err| {
                warn!(path = %path.display(), "ignoring unreadable stored settings: {err}");
                T::default()
            }),
            Ok(None) => T::default(),
            Err(err) => {
                warn!(path = %path.display(), "cannot read stored settings: {err}");
                T::default()
            }
        }
    }

    /// Replaces the file atomically (temporary file, fsync, rename) and durably: the directory is
    /// synced too, so a power cut after the return never brings the old file back. The GPU mode
    /// relies on it (the MUX may only move once the request is on disk).
    pub fn save<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        let path = self.dir.join(name);
        let tmp = self.dir.join(format!(".{name}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&tmp)?;
        file.write_all(&json)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&tmp, &path)?;
        self.sync()
    }

    /// Whether the file is there, whatever it holds.
    pub fn exists(&self, name: &str) -> bool {
        self.dir.join(name).exists()
    }

    /// Removes the file, as durably as [`Store::save`] writes one. No error if there is none.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        match fs::remove_file(self.dir.join(name)) {
            Ok(()) => self.sync(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn sync(&self) -> io::Result<()> {
        File::open(&self.dir)?.sync_all()
    }
}

/// First entry of a `*_DIRECTORY` variable set by systemd (colon-separated list).
fn systemd_dir(var: &str) -> Option<PathBuf> {
    let value = std::env::var_os(var)?;
    let first = value.to_str()?.split(':').next()?.to_owned();
    (!first.is_empty()).then(|| PathBuf::from(first))
}

fn dev_root() -> PathBuf {
    let env = |name: &str| std::env::var_os(name).filter(|v: &OsString| !v.is_empty());
    if let Some(dir) = env(DEV_STATE_DIR_ENV) {
        return dir.into();
    }
    let base = env("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("legion-controld-dev")
}

fn read_limited(path: &Path) -> io::Result<Option<String>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if File::metadata(&file)?.len() > MAX_FILE_BYTES {
        return Err(io::Error::other("file too large"));
    }
    let mut text = String::new();
    file.take(MAX_FILE_BYTES).read_to_string(&mut text)?;
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use tempfile::TempDir;

    #[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
    #[serde(default)]
    struct Sample {
        a: u32,
        b: Option<String>,
    }

    #[test]
    fn round_trip_and_fallbacks() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path().join("nested"));
        assert_eq!(store.load::<Sample>("x.json"), Sample::default());
        let value = Sample {
            a: 7,
            b: Some("hi".into()),
        };
        store.save("x.json", &value).unwrap();
        assert_eq!(store.load::<Sample>("x.json"), value);

        fs::write(store.dir().join("x.json"), "{not json").unwrap();
        assert_eq!(store.load::<Sample>("x.json"), Sample::default());
        fs::write(store.dir().join("x.json"), vec![b' '; 70 * 1024]).unwrap();
        assert_eq!(store.load::<Sample>("x.json"), Sample::default());
    }

    #[test]
    fn a_file_can_be_a_flag() {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path().join("nested"));
        assert!(!store.exists("flag.json"));
        store.remove("flag.json").unwrap();
        store.save("flag.json", &Sample::default()).unwrap();
        assert!(store.exists("flag.json"));
        store.remove("flag.json").unwrap();
        assert!(!store.exists("flag.json"));
    }

    #[test]
    fn unset_systemd_directory_is_none() {
        assert_eq!(systemd_dir("LEGION_CONTROL_NO_SUCH_VARIABLE"), None);
    }
}
