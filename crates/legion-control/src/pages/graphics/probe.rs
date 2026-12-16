//! Read-only probes of the Graphics page. They touch procfs and sysfs, so they run on a worker
//! thread (`gio::spawn_blocking`), never on the GTK main loop.
//!
//! * Apps using the dGPU: processes with a `/dev/nvidia*` file open, found through the
//!   `/proc/<pid>/fd` symlinks. Only the user's own processes can be inspected (the kernel denies
//!   the others), the device files are never opened and NVML is never used, so the probe cannot
//!   wake a sleeping GPU.
//! * Names for the programs Hybrid-Auto's lock service reports (it sees every user's processes, and
//!   gives the kernel's short process name).
//! * The internal panel: the enabled eDP/LVDS/DSI connector in `/sys/class/drm` and its preferred
//!   mode. Only the cached `enabled` and `modes` attributes are read, not `status`, which makes the
//!   driver probe the connector.
//! * The static hardware profile of this machine (DMI product name), read once.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use legion_control_core::{
    GpuAutoHolder,
    profile::{self, HardwareProfile},
    read::read_trimmed,
};

use super::{
    state::{self, DgpuApp, SysfsPanel},
    strings,
};

const PROC: &str = "/proc";
const DRM: &str = "/sys/class/drm";
const NVIDIA_DEVICE_PREFIX: &str = "/dev/nvidia";

/// One probe result, sent back to the main loop.
#[derive(Debug)]
pub struct Probe {
    pub profile: Option<&'static HardwareProfile>,
    pub apps: Vec<DgpuApp>,
    /// [`program_names`] of the processes asked about.
    pub program_names: HashMap<u32, String>,
    pub panel: SysfsPanel,
}

/// Runs every probe. `own_pid` is left out of the app list: GTK's renderer enumerates the GPUs
/// when the app starts, so this process holds the device files without using the dGPU.
/// `programs`: what Hybrid-Auto's lock service reports, to be named.
pub fn run(own_pid: u32, programs: &[GpuAutoHolder]) -> Probe {
    Probe {
        profile: machine_profile(),
        apps: dgpu_apps(Path::new(PROC), own_pid, desktop_names()),
        program_names: program_names(programs),
        panel: internal_panel(Path::new(DRM)),
    }
}

fn machine_profile() -> Option<&'static HardwareProfile> {
    static PROFILE: OnceLock<Option<&'static HardwareProfile>> = OnceLock::new();
    *PROFILE.get_or_init(profile::current)
}

// ---------------------------------------------------------------------------------------------
// Apps holding the dGPU

/// Processes under `proc_root` with an open `/dev/nvidia*` file, grouped by app name and sorted
/// by name. Processes that cannot be inspected (other users) are skipped silently.
pub fn dgpu_apps(proc_root: &Path, own_pid: u32, names: &HashMap<String, String>) -> Vec<DgpuApp> {
    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    // Sorted case-insensitively, then by the displayed name.
    let mut apps: BTreeMap<(String, String), (u32, usize)> = BTreeMap::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own_pid || !holds_nvidia_device(&entry.path()) {
            continue;
        }
        let Some(name) = app_name(&entry.path(), names) else {
            continue;
        };
        let slot = apps.entry((name.to_lowercase(), name)).or_insert((pid, 0));
        slot.0 = slot.0.min(pid);
        slot.1 += 1;
    }
    apps.into_iter()
        .map(|((_, name), (pid, processes))| DgpuApp {
            name,
            pid,
            processes,
            vram_mb: None,
        })
        .collect()
}

/// The user's apps with a `/dev/nvidia*` file open, without this app (`own_pid`), as the page's
/// list has them: for the notification that the GPU stays awake on battery. Blocking (procfs, and
/// the desktop entries the first time).
pub fn user_apps(own_pid: u32) -> Vec<DgpuApp> {
    dgpu_apps(Path::new(PROC), own_pid, desktop_names())
}

/// The app names of processes the lock service reports, by process ID. One that ended meanwhile has
/// none: its kernel name is used until the service looks again. Blocking (procfs, and the desktop
/// entries the first time).
pub fn program_names(programs: &[GpuAutoHolder]) -> HashMap<u32, String> {
    if programs.is_empty() {
        return HashMap::new();
    }
    names_of(Path::new(PROC), programs, desktop_names())
}

fn names_of(
    proc_root: &Path,
    programs: &[GpuAutoHolder],
    names: &HashMap<String, String>,
) -> HashMap<u32, String> {
    programs
        .iter()
        .filter_map(|program| {
            let dir = proc_root.join(program.pid.to_string());
            // Read like the service does; another name means another process by now.
            let comm = fs::read(dir.join("comm")).ok()?;
            if String::from_utf8_lossy(&comm).trim() != program.name {
                return None;
            }
            Some((program.pid, app_name(&dir, names)?))
        })
        .collect()
}

fn holds_nvidia_device(proc_dir: &Path) -> bool {
    let Ok(fds) = fs::read_dir(proc_dir.join("fd")) else {
        return false;
    };
    fds.flatten().any(|fd| {
        fs::read_link(fd.path())
            .is_ok_and(|target| target.to_string_lossy().starts_with(NVIDIA_DEVICE_PREFIX))
    })
}

/// A readable name for a process: the installed app's name when its executable is known, the
/// executable's file name otherwise; Windows programs (Wine/Proton) get a suffix.
fn app_name(proc_dir: &Path, names: &HashMap<String, String>) -> Option<String> {
    let cmdline = fs::read(proc_dir.join("cmdline")).unwrap_or_default();
    let argv0 = cmdline
        .split(|&b| b == 0)
        .next()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .unwrap_or_default();
    // Programs that rewrite their title put everything into argv[0] ("chrome --type=gpu").
    let argv0 = argv0.split(" --").next().unwrap_or_default();
    let exe = file_name(argv0);
    let exe = if exe.is_empty() {
        read_trimmed(&proc_dir.join("comm"))?
    } else {
        exe.to_owned()
    };
    if let Some(stem) = exe
        .len()
        .checked_sub(4)
        .filter(|&i| exe.is_char_boundary(i) && exe[i..].eq_ignore_ascii_case(".exe"))
        .map(|i| &exe[..i])
    {
        let proton = fs::read(proc_dir.join("environ"))
            .is_ok_and(|env| contains(&env, b"STEAM_COMPAT_DATA_PATH="));
        return Some(strings::wine_name(stem, proton));
    }
    let key = exe.to_lowercase();
    let known = || {
        strings::PROCESS_NAMES
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, name)| (*name).to_owned())
    };
    Some(names.get(&key).cloned().or_else(known).unwrap_or(exe))
}

/// Last path component, for both `/` and Windows `\` separators.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path).trim()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

// ---------------------------------------------------------------------------------------------
// Installed app names

/// Executable file name (lower case) → `Name=` of the installed desktop entries, read once.
fn desktop_names() -> &'static HashMap<String, String> {
    static NAMES: OnceLock<HashMap<String, String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = HashMap::new();
        for dir in application_dirs() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
                .collect();
            files.sort();
            for file in files {
                if let Some((exe, name)) = fs::read_to_string(&file)
                    .ok()
                    .and_then(|text| parse_desktop_entry(&text))
                {
                    // XDG order: the first directory wins.
                    names.entry(exe).or_insert(name);
                }
            }
        }
        names
    })
}

/// `$XDG_DATA_HOME/applications` and every `$XDG_DATA_DIRS/applications`, in precedence order.
fn application_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    home.into_iter()
        .chain(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from))
        .map(|d| d.join("applications"))
        .collect()
}

/// (executable file name in lower case, untranslated `Name`) of a desktop entry.
fn parse_desktop_entry(text: &str) -> Option<(String, String)> {
    let mut in_entry = false;
    let (mut name, mut exec) = (None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(v) = line.strip_prefix("Name=") {
            name.get_or_insert_with(|| v.trim().to_owned());
        } else if let Some(v) = line.strip_prefix("Exec=") {
            exec.get_or_insert_with(|| v.trim().to_owned());
        }
    }
    let exe = exec_program(&exec?)?;
    Some((exe.to_lowercase(), name?))
}

/// The program an `Exec=` line starts: skips `env VAR=…`, unwraps `flatpak run --command=…`.
fn exec_program(exec: &str) -> Option<String> {
    let tokens = exec_tokens(exec);
    let mut tokens = tokens.iter().map(String::as_str);
    let mut program = tokens.next()?;
    while file_name(program) == "env" || program.contains('=') {
        program = tokens.next()?;
    }
    if file_name(program) == "flatpak" {
        let command = tokens.find_map(|t| t.strip_prefix("--command="))?;
        return Some(file_name(command).to_owned());
    }
    let name = file_name(program);
    (!name.is_empty() && !name.starts_with('%')).then(|| name.to_owned())
}

/// Splits an `Exec=` value into arguments, honouring double quotes (desktop entry spec).
fn exec_tokens(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in exec.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

// ---------------------------------------------------------------------------------------------
// Internal panel

/// The internal panel's connector state with its preferred (native) mode.
pub fn internal_panel(drm: &Path) -> SysfsPanel {
    let Ok(entries) = fs::read_dir(drm) else {
        return SysfsPanel::Absent;
    };
    let mut connectors: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.split_once('-'))
                .is_some_and(|(card, connector)| {
                    card.starts_with("card") && state::is_internal_connector(connector)
                })
        })
        .map(|e| e.path())
        .collect();
    if connectors.is_empty() {
        return SysfsPanel::Absent;
    }
    connectors.sort();
    let Some(enabled) = connectors
        .iter()
        .find(|c| read_trimmed(&c.join("enabled")).as_deref() == Some("enabled"))
    else {
        return SysfsPanel::Off;
    };
    let mode = fs::read_to_string(enabled.join("modes"))
        .ok()
        .and_then(|m| m.lines().next().and_then(state::parse_mode));
    SysfsPanel::On(mode)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "legion-control-gfx-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn process(root: &Path, pid: u32, argv0: &str, fds: &[&str], environ: &str) {
        let dir = root.join(pid.to_string());
        fs::create_dir_all(dir.join("fd")).unwrap();
        fs::write(dir.join("cmdline"), format!("{argv0}\0--flag\0")).unwrap();
        fs::write(dir.join("comm"), "truncated-comm\n").unwrap();
        fs::write(dir.join("environ"), environ).unwrap();
        for (i, target) in fds.iter().enumerate() {
            symlink(target, dir.join("fd").join(i.to_string())).unwrap();
        }
    }

    #[test]
    fn finds_processes_holding_the_nvidia_device() {
        let tmp = TempDir::new("proc");
        let root = &tmp.0;
        process(
            root,
            3104,
            "/usr/games/steam",
            &["/dev/nvidiactl", "/dev/null"],
            "",
        );
        process(root, 3200, "/usr/games/steam", &["/dev/nvidia0"], "");
        process(
            root,
            1877,
            "/usr/bin/gnome-shell",
            &["/dev/nvidia-modeset"],
            "",
        );
        process(
            root,
            48211,
            "Z:\\games\\Cyberpunk 2077\\bin\\x64\\Cyberpunk2077.exe",
            &["/dev/nvidia0"],
            "STEAM_COMPAT_DATA_PATH=/x\0",
        );
        process(root, 500, "/usr/bin/foot", &["/dev/dri/renderD128"], "");
        process(root, 42, "/usr/bin/legion-control", &["/dev/nvidia0"], "");
        fs::create_dir_all(root.join("self")).unwrap();

        // gnome-shell has no desktop entry: named by the built-in list.
        let names = HashMap::from([("steam".to_owned(), "Steam".to_owned())]);
        let apps = dgpu_apps(root, 42, &names);
        let summary: Vec<(&str, u32, usize)> = apps
            .iter()
            .map(|a| (a.name.as_str(), a.pid, a.processes))
            .collect();
        assert_eq!(
            summary,
            [
                ("Cyberpunk2077 (Proton)", 48211, 1),
                ("GNOME Shell", 1877, 1),
                ("Steam", 3104, 2),
            ]
        );
        assert!(apps.iter().all(|a| a.vram_mb.is_none()));
    }

    #[test]
    fn names_the_programs_the_lock_service_reports() {
        let tmp = TempDir::new("programs");
        process(&tmp.0, 4242, "/opt/blender/blender", &[], "");
        process(&tmp.0, 4300, "/usr/bin/other", &[], "");
        let holder = |pid, name: &str| GpuAutoHolder {
            pid,
            name: name.into(),
            desktop: false,
        };
        let names = HashMap::from([("blender".to_owned(), "Blender".to_owned())]);
        let found = names_of(
            &tmp.0,
            &[
                // The fake processes' kernel name.
                holder(4242, "truncated-comm"),
                // Its number belongs to another process now.
                holder(4300, "steam"),
                holder(5000, "gone"),
            ],
            &names,
        );
        assert_eq!(found, HashMap::from([(4242, "Blender".to_owned())]));
    }

    #[test]
    fn reads_desktop_entries() {
        let entry = "[Desktop Entry]\nName=Steam\nName[ro]=Steam RO\nExec=/usr/games/steam %U\n\
                     [Desktop Action x]\nName=Other\nExec=other\n";
        assert_eq!(
            parse_desktop_entry(entry),
            Some(("steam".into(), "Steam".into()))
        );
        assert_eq!(
            exec_program("env GDK_BACKEND=x11 /opt/app/bin/App --x"),
            Some("App".into())
        );
        assert_eq!(
            exec_program(
                "/usr/bin/flatpak run --branch=stable --command=blender org.blender.Blender"
            ),
            Some("blender".into())
        );
        assert_eq!(exec_program("\"/opt/My App/run\" %F"), Some("run".into()));
        assert_eq!(exec_program("%U"), None);
        assert_eq!(file_name("C:\\Program Files\\Game\\game.exe"), "game.exe");
    }

    #[test]
    fn finds_the_enabled_internal_panel() {
        let tmp = TempDir::new("drm");
        let root = &tmp.0;
        let connector = |name: &str, enabled: &str, modes: &str| {
            let dir = root.join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("enabled"), format!("{enabled}\n")).unwrap();
            fs::write(dir.join("modes"), modes).unwrap();
        };
        assert_eq!(internal_panel(root), SysfsPanel::Absent);
        connector("card2-eDP-1", "disabled", "");
        connector("card1-DP-3", "enabled", "3840x2160\n");
        assert_eq!(internal_panel(root), SysfsPanel::Off);
        connector(
            "card1-eDP-2",
            "enabled",
            "2560x1600\n2560x1600\n1920x1200\n",
        );
        assert_eq!(internal_panel(root), SysfsPanel::On(Some((2560, 1600))));
    }
}
