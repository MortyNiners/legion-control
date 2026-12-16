//! "Start at login": an XDG autostart entry in
//! `$XDG_CONFIG_HOME/autostart/io.github.legioncontrol.LegionControl.desktop`.
//!
//! The entry starts the copy found in `PATH` (so it keeps working across updates), or this very
//! executable when the app is not installed. While the tray icon and "Start hidden in the top bar"
//! are on (Settings, `AppSettings::background`), it adds `--background` (parsed by the tray module:
//! the app starts with its tray icon only and opens the window when there is no tray host); with
//! either off the window opens at login.
//!
//! Everything here except [`entry`] and [`exec_arg`] touches the filesystem or scans `PATH`:
//! call it from a worker thread.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use gtk::glib;
use legion_control_core::ids;

const PROGRAM: &str = "legion-control";

pub fn path() -> PathBuf {
    glib::user_config_dir()
        .join("autostart")
        .join(format!("{}.desktop", ids::APP_ID))
}

/// The flag that starts the app without a window.
fn background_flag() -> &'static str {
    crate::tray::BACKGROUND_FLAG
}

/// Enabled = our entry exists and is not switched off (`Hidden`, `X-GNOME-Autostart-enabled`),
/// which GNOME Tweaks and other tools may set instead of deleting the file.
pub fn is_enabled_at(path: &Path) -> bool {
    let file = glib::KeyFile::new();
    if file.load_from_file(path, glib::KeyFileFlags::NONE).is_err() {
        return false;
    }
    let group = "Desktop Entry";
    let hidden = file.boolean(group, "Hidden").unwrap_or(false);
    let enabled = file
        .boolean(group, "X-GNOME-Autostart-enabled")
        .unwrap_or(true);
    !hidden && enabled
}

pub fn is_enabled() -> bool {
    is_enabled_at(&path())
}

/// `background`: start with the tray icon only (the icon and "Start hidden in the top bar" are on
/// in Settings).
pub fn set_enabled(enabled: bool, background: bool) -> io::Result<()> {
    set_enabled_at(&path(), enabled, &exec_line(background))
}

pub fn set_enabled_at(path: &Path, enabled: bool, exec: &str) -> io::Result<()> {
    if !enabled {
        return match fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("desktop.tmp");
    fs::write(&tmp, entry(exec))?;
    fs::rename(&tmp, path)
}

pub fn entry(exec: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={name}\n\
         {comments}\
         Exec={exec}\n\
         Icon={icon}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n",
        name = crate::strings::APP_NAME,
        comments = super::strings::autostart_comments(),
        icon = ids::APP_ID,
    )
}

/// The `Exec=` value for this installation.
pub fn exec_line(background: bool) -> String {
    let program = if glib::find_program_in_path(PROGRAM).is_some() {
        PROGRAM.to_owned()
    } else {
        std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| PROGRAM.to_owned())
    };
    let mut line = exec_arg(&program);
    if background {
        line.push(' ');
        line.push_str(background_flag());
    }
    line
}

/// Quotes one argument for a desktop entry's `Exec` key: reserved characters need double quotes,
/// inside which `"`, `` ` ``, `$` and `\` are backslash-escaped; then the string-value escaping
/// doubles every backslash, and `%` is doubled because it starts field codes.
pub fn exec_arg(arg: &str) -> String {
    const RESERVED: &str = " \t\n\"'\\><~|&;$*?#()`";
    let arg = arg.replace('%', "%%");
    if !arg.is_empty() && !arg.chars().any(|c| RESERVED.contains(c)) {
        return arg;
    }
    let mut quoted = String::from("\"");
    for c in arg.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted.replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_exec_arguments() {
        assert_eq!(exec_arg("legion-control"), "legion-control");
        assert_eq!(
            exec_arg("/run/media/u/My Disk/legion-control"),
            "\"/run/media/u/My Disk/legion-control\""
        );
        assert_eq!(exec_arg("/a/$b"), "\"/a/\\\\$b\"");
        assert_eq!(exec_arg("/a/100%"), "/a/100%%");
    }

    #[test]
    fn writes_and_removes_the_entry() {
        let dir = std::env::temp_dir().join(format!("lc-autostart-test-{}", std::process::id()));
        let file = dir.join("autostart").join("x.desktop");
        let _ = fs::remove_dir_all(&dir);
        assert!(!is_enabled_at(&file));
        set_enabled_at(&file, true, "legion-control").unwrap();
        assert!(is_enabled_at(&file));
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains("\nExec=legion-control\n"));
        assert!(text.contains("\nComment=Unofficial control app"));
        assert!(text.contains(&format!("\nIcon={}\n", ids::APP_ID)));
        fs::write(&file, text.replace("enabled=true", "enabled=false")).unwrap();
        assert!(!is_enabled_at(&file));
        set_enabled_at(&file, false, "").unwrap();
        assert!(!file.exists());
        // Removing twice is fine.
        set_enabled_at(&file, false, "").unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
