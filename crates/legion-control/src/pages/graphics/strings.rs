//! The texts of the Graphics & display page and the GPU mode dialog.
//!
//! Translators: Graphics & display page

use legion_control_core::{DgpuPower, GpuAutoReason, GpuBootReason, GpuMode, read};

use super::state::{AppsLayout, AutoLine, AwakeNow, Lock};
pub use crate::strings::gpu_mode_name as mode_name;
use crate::{
    i18n::{texts, tr, trn, verbatim},
    strings::{self as app_strings, thousands},
};

// ---- GPU mode ----
texts! {
    /// Heading above the GPU modes.
    pub const GPU_WORKING_MODE: &str = "GPU working mode";
    /// Before the name of the GPU mode that is in use.
    pub const RUNNING_NOW: &str = "GPU mode" | "Running now:";
    /// Tooltip, where the GPU mode in use is not known.
    pub const MODE_UNKNOWN_TIP: &str = "The current GPU mode can’t be read from this system";
}
pub const MODE_UNKNOWN: &str = app_strings::NO_VALUE;

texts! {
    /// Under the title of the page on a laptop with a single GPU. The screen refreshes when it draws its
    /// picture again.
    pub const SUB_ONE_GPU: &str = "How the screen refreshes";
    /// Under “GPU modes stay off · …”. F2 is a key; BIOS setup: the laptop's own settings before the
    /// system starts.
    pub const MODES_OFF_BIOS: &str =
        "If the laptop has GPU modes, BIOS setup can change them: press F2 while it starts.";
}

/// Instead of the GPU modes, where they are not used and the running one can't be read. {reason} is a
/// text of its own, such as “not tested on this model”.
pub fn modes_off(reason: &str) -> String {
    tr!("GPU modes stay off · {reason}", reason)
}

/// Under the name of a GPU mode: what it does.
pub fn mode_description(mode: GpuMode) -> &'static str {
    match mode {
        GpuMode::Hybrid => tr!("Both GPUs on. The system picks the right one for each app."),
        GpuMode::IgpuOnly => {
            tr!("Dedicated GPU off from start-up, NVIDIA driver not loaded. Longest battery life.")
        }
        // Translators: “Hybrid” is another GPU mode; the name stays.
        GpuMode::Auto => tr!(
            "Works like Hybrid when plugged in. On battery, the NVIDIA GPU sleeps and new programs \
             can’t use it."
        ),
        // Translators: MUX (a switch between the GPUs and the screen) and G-Sync are names: they stay.
        GpuMode::Dgpu => {
            tr!("Display wired to the dedicated GPU (MUX, G-Sync). Fastest, uses the most power.")
        }
    }
}

texts! {
    /// Badge on a GPU mode. At most about 16 letters.
    pub const RECOMMENDED: &str = "Recommended";
    /// Badge on a GPU mode: the one that is used after the next restart. Also above its name in a dialog.
    /// At most about 18 letters.
    pub const AFTER_RESTART: &str = "After restart";
    /// Under a GPU mode: what choosing it needs.
    const APPLIES_NOW: &str = "Applies right away";
    /// Under a GPU mode: what choosing it needs.
    const NEEDS_RESTART: &str = "Needs a restart";
    /// Under a GPU mode, after “Needs a restart · ”. “dGPU” (dedicated GPU) stays. Ports: for screens.
    // iGPU only: the HDMI port (and possibly a USB-C one) is wired to the dGPU, which has no driver.
    const IGPU_PORTS_NOTE: &str = "ports wired to the dGPU won’t work";
}

/// What switching to a mode involves; iGPU only adds its caveat.
pub fn restart_line(needs_restart: bool, ports_note: bool) -> String {
    let base = if needs_restart {
        NEEDS_RESTART()
    } else {
        APPLIES_NOW()
    };
    if ports_note {
        format!("{base} · {}", IGPU_PORTS_NOTE())
    } else {
        base.to_owned()
    }
}

/// Under a GPU mode that can’t be chosen now, or one that did not work.
pub fn lock_line(lock: &Lock) -> String {
    match lock {
        Lock::Service => app_strings::SETTINGS_READ_ONLY().to_owned(),
        Lock::Unsupported(Some(reason)) => app_strings::unavailable(reason),
        Lock::Unsupported(None) => app_strings::NOT_SUPPORTED_HERE().to_owned(),
        Lock::NotAtStartUp(reason) => {
            // Translators: {reason} is a text of its own, such as “no NVIDIA GPU was found”.
            tr!("Not applied at this start-up: {reason}", reason)
        }
        Lock::AfterRestart => tr!("Available after a restart").to_owned(),
        Lock::UpdateService => tr!("Needs an updated system service").to_owned(),
    }
}

/// Why the GPU mode “iGPU only” was not applied, after “Not applied at this start-up: ”. The start-up
/// helper is a part of the app. Also after “GPU modes stay off · ”, where the display of this start-up
/// keeps every GPU mode off.
// By the service's code (`Unavailable::code`); `None` for a code that is not about the start-up.
pub fn start_up_reason(code: &str) -> Option<&'static str> {
    if code == read::CODE_GPU_BOOT_NOT_RUN {
        return Some(tr!("the start-up helper did not run"));
    }
    // It runs before other file systems are mounted, and the mode is stored in /var.
    if code == read::CODE_GPU_BOOT_REQUEST_UNREAD {
        return Some(tr!(
            "the start-up helper couldn’t read the chosen mode (is /var on a partition of its own?)"
        ));
    }
    Some(match GpuBootReason::from_code(code)? {
        GpuBootReason::NotRequested => return None,
        GpuBootReason::DisplayOnDgpu => tr!("the display started on the NVIDIA GPU"),
        GpuBootReason::DisplayUnconfirmed => {
            tr!("it couldn’t be confirmed that the display started on the integrated GPU")
        }
        // Translators: The initramfs is a file that Linux starts from: the word stays.
        GpuBootReason::DriverAlreadyLoaded => tr!(
            "the NVIDIA driver was loaded before the start-up helper ran (it may be in the \
             initramfs)"
        ),
        GpuBootReason::NoNvidiaGpu => tr!("no NVIDIA GPU was found"),
        GpuBootReason::NoBootIgpu => tr!("the display didn’t start on the integrated GPU"),
        GpuBootReason::UnknownModel => tr!("not verified on this laptop model"),
        GpuBootReason::WriteFailed => tr!("the start-up helper couldn’t write its settings"),
    })
}

/// Tooltip of a GPU mode.
// Only of those that are the app's own work rather than the firmware's. Hybrid-Auto: what can still wake
// the GPU.
pub fn mode_tip(mode: GpuMode) -> Option<&'static str> {
    match mode {
        GpuMode::IgpuOnly => Some(tr!(
            "The NVIDIA driver isn’t loaded at start-up and the dedicated GPU powers down."
        )),
        // Translators: lspci is the name of a program.
        GpuMode::Auto => Some(tr!(
            "Programs that already use the NVIDIA GPU when you unplug keep it until \
             you close them. An external screen, the driver or tools such as lspci can still wake \
             it."
        )),
        GpuMode::Hybrid | GpuMode::Dgpu => None,
    }
}

// ---- Hybrid-Auto ----
texts! {
    /// Button next to a message such as “The lock isn’t working.”
    // Asks the service to start the lock service again.
    pub const AUTO_RETRY: &str = "Try again";
}

/// What the GPU mode Hybrid-Auto is doing: on battery it locks the NVIDIA GPU, so that no new program can use
/// it and it can sleep. “Hybrid” is the GPU mode without that.
// `programs`: their names, for `AutoLine::Programs`.
pub fn auto_status(line: AutoLine, programs: &[&str]) -> String {
    let text = match line {
        AutoLine::PluggedIn => tr!("Plugged in: works like Hybrid."),
        // Also the first seconds after unplugging.
        AutoLine::Waiting => tr!("Locks in a moment, once your desktop has started."),
        AutoLine::Settling => tr!("Locking the NVIDIA GPU…"),
        AutoLine::Asleep => {
            tr!("NVIDIA GPU asleep. New programs can’t use it until you plug in.")
        }
        AutoLine::Programs => {
            return trn!(
                programs.len(),
                // Translators: {programs} is a list of names, such as “Blender, Steam”. The number is how
                // many, it does not show.
                "New programs are locked out. Still using the GPU: {programs}. Close it to let the GPU \
                 sleep.",
                "New programs are locked out. Still using the GPU: {programs}. Close them to let it \
                 sleep.",
                programs = app_strings::name_list(programs, false)
            );
        }
        AutoLine::ExternalScreen => {
            tr!("New programs are locked out. An external screen keeps the GPU on.")
        }
        AutoLine::SleepDisabled => tr!(
            "New programs are locked out, but the GPU’s power saving is switched off, so it stays \
             on."
        ),
        AutoLine::Unknown => {
            tr!("New programs are locked out, but something keeps the GPU awake.")
        }
        AutoLine::Failed(Some(GpuAutoReason::DisplayOnDgpu)) => tr!(
            "The display started on the NVIDIA GPU, so it can’t be locked until you restart \
             without the external screen. Running as plain Hybrid."
        ),
        AutoLine::Failed(reason) => match reason.and_then(auto_failure) {
            // Translators: {reason} is a text of its own, such as “the kernel refused it”.
            Some(reason) => {
                return tr!(
                    "The lock isn’t working: {reason}. Running as plain Hybrid.",
                    reason
                );
            }
            None => tr!("The lock isn’t working. Running as plain Hybrid."),
        },
        AutoLine::NotRunning => {
            tr!("The lock service isn’t running. Running as plain Hybrid.")
        }
    };
    text.to_owned()
}

/// Why Hybrid-Auto locks nothing, after “The lock isn’t working: ”.
// `None` for the reasons of a working lock, and for the one with its own sentence.
fn auto_failure(reason: GpuAutoReason) -> Option<&'static str> {
    match reason {
        GpuAutoReason::NoDriver => Some(tr!("no driver is loaded for the NVIDIA GPU")),
        GpuAutoReason::NoDeviceNumbers => Some(tr!("the driver has no device files to lock")),
        // Translators: “It”: the lock.
        GpuAutoReason::FilterRefused => Some(tr!("the kernel refused it")),
        GpuAutoReason::NotRefused => Some(tr!("the GPU could still be opened")),
        // Translators: “It”: the lock.
        GpuAutoReason::Unverifiable => Some(tr!("it couldn’t be checked")),
        GpuAutoReason::ExternalScreen
        | GpuAutoReason::SleepDisabled
        | GpuAutoReason::Unknown
        | GpuAutoReason::DisplayOnDgpu => None,
    }
}

/// What the GPU mode Hybrid-Auto is doing, after its name (Dashboard, tray menu): on battery it locks
/// the NVIDIA GPU, so that no new program can use it and it can sleep. At most about 34 letters.
// `None` while there is nothing to say: plugged in.
pub fn auto_short(line: AutoLine) -> Option<&'static str> {
    Some(match line {
        AutoLine::PluggedIn => return None,
        AutoLine::Waiting => tr!("GPU locks in a moment"),
        AutoLine::Settling => tr!("locking the GPU…"),
        AutoLine::Asleep => tr!("GPU asleep"),
        AutoLine::Programs => tr!("GPU still in use"),
        AutoLine::ExternalScreen => tr!("external screen keeps the GPU on"),
        AutoLine::SleepDisabled | AutoLine::Unknown => tr!("GPU still awake"),
        AutoLine::Failed(_) => tr!("the lock isn’t working"),
        AutoLine::NotRunning => tr!("the lock isn’t running"),
    })
}

// ---- the NVIDIA GPU awake on battery in plain Hybrid ----
texts! {
    /// Button next to the message that the NVIDIA GPU has stayed awake on battery, and in its
    /// notification. “Hybrid-Auto” is the name of a GPU mode: it stays.
    // Switches from Hybrid at once, like a click on its card.
    pub const USE_AUTO: &str = "Use Hybrid-Auto";
}

/// Under the GPU modes while Hybrid runs on battery and the NVIDIA GPU has not slept for minutes.
/// {time} is "5 min" or "1 h 10 min".
pub fn awake_for(minutes: u32) -> String {
    tr!(
        "On battery, the NVIDIA GPU has been awake for {time}.",
        time = app_strings::duration(minutes)
    )
}

/// After “On battery, the NVIDIA GPU has been awake for 5 min.”: the user's programs that have it
/// open. {programs} is a list of names, such as “Blender and Steam”; the form goes by how many they
/// are.
// Not "keeping it awake": with fine-grained runtime D3 an open device file alone does not keep it
// awake, and only the user's own processes can be seen.
pub fn programs_using_it(programs: &[&str]) -> String {
    trn!(
        programs.len(),
        "Used by {programs}. Closing it may let the GPU sleep.",
        "Used by {programs}. Closing them may let the GPU sleep.",
        programs = app_strings::name_list(programs, true)
    )
}

/// The line under the GPU modes, or the text of its notification: how long the GPU has been awake
/// and which of the user's programs use it. `programs`: `None` before they were looked for.
pub fn awake_status(awake: AwakeNow, programs: Option<&[&str]>) -> String {
    match (awake, programs) {
        (AwakeNow::SleepOff, _) => APPS_SLEEP_DISABLED().to_owned(),
        (AwakeNow::Awake { minutes }, None) => awake_for(minutes),
        (AwakeNow::Awake { minutes }, Some([])) => {
            app_strings::sentences(&awake_for(minutes), APPS_NONE_ACTIVE())
        }
        (AwakeNow::Awake { minutes }, Some(programs)) => {
            app_strings::sentences(&awake_for(minutes), &programs_using_it(programs))
        }
    }
}

// ---- message about a restart ----
texts! {
    /// Title: the GPU mode changes when the laptop restarts.
    pub const RESTART_PENDING: &str = "Restart pending";
    /// Button: the GPU mode stays as it is.
    pub const UNDO: &str = "GPU mode" | "Undo";
    /// Button.
    pub const RESTART_NOW: &str = "Restart now";

    /// Title.
    // The last change may or may not have reached the firmware.
    pub const UNCONFIRMED: &str = "GPU mode not confirmed";
    pub const UNCONFIRMED_BODY: &str =
        "The last change failed, so the next start may use another GPU mode. Choose a mode again.";
}

/// Button under “GPU mode not confirmed”. {mode} is the name of the GPU mode in use, such as “dGPU only”.
pub fn keep(running: GpuMode) -> String {
    tr!("Keep {mode}", mode = mode_name(running))
}

/// Tooltip of the button “Undo”. {mode} is the name of a GPU mode.
// The button stays, but the text does not promise that it works. Only the MUX goes through the
// firmware; iGPU only is the app's own start-up setting.
pub fn undo_tip(running: GpuMode, pending: GpuMode) -> String {
    let mode = mode_name(running);
    if running.is_mux() || pending.is_mux() {
        tr!(
            "Asks the firmware to keep “{mode}” at the next start.",
            mode
        )
    } else {
        tr!("Keeps “{mode}” at the next start.", mode)
    }
}

/// Under “Restart pending”. {mode} is the name of a GPU mode.
pub fn restart_pending_body(mode: GpuMode) -> String {
    tr!(
        "GPU mode changes to “{mode}” after you restart. Save your work first.",
        mode = mode_name(mode)
    )
}

// ---- apps using the dedicated GPU ----
texts! {
    /// Heading above a list of apps.
    pub const APPS_TITLE: &str = "Apps using the dedicated GPU";
    pub const APPS_SUB: &str = "Apps that have the dedicated GPU open. While one renders on it, \
         the GPU can’t sleep and the battery drains faster.";
    pub const APPS_LOOKING: &str = "Looking for apps…";
    pub const APPS_NONE_SLEEPING: &str = "No app has the dedicated GPU open, so it can sleep.";
    /// “It”: the dedicated GPU.
    pub const APPS_NONE_ACTIVE: &str =
        "None of your apps has it open. A system service may be keeping it awake.";
    pub const APPS_DGPU_OFF: &str = "The dedicated GPU is switched off, so no app can use it.";
    // Although apps hold it open: none of them is keeping it awake.
    pub const APPS_IDLE_SLEEPING: &str =
        "The dedicated GPU is asleep, so no app is keeping it awake right now.";
    // While Hybrid-Auto has the GPU locked, the list is the lock service's.
    pub const APPS_LOCKED_SUB: &str =
        "Apps that had the dedicated GPU open when it was locked. They keep it until you close them.";
    /// Cable: of the charger.
    // The driver wakes the GPU itself on every cable change (about 22 s on the 82RG).
    const APPS_SETTLING: &str =
        "Locked just now. The dedicated GPU can stay awake for half a minute after a cable change.";
    const APPS_SCREEN: &str = "The external screen keeps the dedicated GPU on, not your apps.";
    const APPS_SLEEP_DISABLED: &str =
        "The dedicated GPU’s power saving is switched off, so closing apps won’t let it sleep.";
    /// Under the list.
    pub const APPS_LOCKED_FOOTNOTE: &str =
        "Parts of the desktop and of the driver aren’t listed: they can’t be closed.";
}

/// The message of the apps card while Hybrid-Auto has the GPU locked (not shown with
/// [`AutoLine::Programs`]: the list says it).
pub fn apps_locked(line: AutoLine, layout: AppsLayout) -> &'static str {
    match line {
        AutoLine::Settling => APPS_SETTLING(),
        AutoLine::ExternalScreen => APPS_SCREEN(),
        AutoLine::SleepDisabled => APPS_SLEEP_DISABLED(),
        AutoLine::Asleep if layout == AppsLayout::Empty => APPS_NONE_SLEEPING(),
        AutoLine::Asleep => APPS_IDLE_SLEEPING(),
        _ => APPS_NONE_ACTIVE(),
    }
}

/// Shows or hides the list of apps. “It”: the dedicated GPU.
pub fn apps_open(n: usize) -> String {
    trn!(n, "{n} app has it open", "{n} apps have it open")
}

/// Badge: the state of the dedicated GPU. At most about 20 letters.
pub fn gpu_badge(power: DgpuPower, watts: Option<u32>) -> Option<String> {
    let state = match power {
        DgpuPower::Active => tr!("GPU active"),
        DgpuPower::Suspended => tr!("GPU sleeping"),
        DgpuPower::Off => tr!("GPU off"),
        DgpuPower::Unknown => return None,
    };
    Some(match watts {
        Some(w) if power == DgpuPower::Active => {
            format!("{state} · {}", app_strings::watts(w.into(), 0))
        }
        _ => state.to_owned(),
    })
}

/// Tooltip, after the name of the dedicated GPU and “ · ”.
pub fn gpu_badge_tip(name: &str, power: DgpuPower) -> String {
    let state = match power {
        DgpuPower::Active => tr!("GPU" | "awake"),
        DgpuPower::Suspended => tr!("GPU" | "sleeping to save power"),
        DgpuPower::Off => tr!("switched off, integrated graphics only"),
        DgpuPower::Unknown => tr!("power state unknown"),
    };
    format!("{name} · {state}")
}

/// "PID 3104", or "PID 3104 +2" when the app runs several processes.
pub fn pid(pid: u32, extra_processes: usize) -> String {
    const PID: &str = verbatim!("PID");
    match extra_processes {
        0 => format!("{PID} {pid}"),
        n => format!("{PID} {pid} +{n}"),
    }
}

/// A value with its unit. Use the unit as your language writes it.
pub fn vram(mb: u32) -> String {
    tr!("{value} MB", value = thousands(mb.into()))
}

/// At the end of the list: how many apps it does not show.
pub fn more_apps(n: usize) -> String {
    trn!(n, "apps" | "and {n} more", "and {n} more")
}

/// Names for desktop components that ship no desktop entry of their own (executable in lower
/// case → name). Installed apps are named from their desktop entries.
pub const PROCESS_NAMES: &[(&str, &str)] = &[
    ("gnome-shell", verbatim!("GNOME Shell")),
    ("mutter", verbatim!("Mutter")),
    ("kwin_wayland", verbatim!("KWin")),
    ("kwin_x11", verbatim!("KWin")),
    ("plasmashell", verbatim!("Plasma")),
    ("xwayland", verbatim!("Xwayland")),
    ("xorg", verbatim!("Xorg")),
];

pub fn wine_name(exe: &str, proton: bool) -> String {
    let layer = if proton {
        verbatim!("Proton")
    } else {
        verbatim!("Wine")
    };
    format!("{exe} ({layer})")
}

/// Under the list. /dev/nvidia* are names of files: they stay.
pub fn apps_footnote(gpu: Option<&str>) -> String {
    match gpu {
        Some(gpu) => tr!(
            // Translators: {gpu} is its name, such as “GeForce RTX 3070 Ti Laptop GPU”.
            "Only your own apps are listed, found by their open /dev/nvidia* files. Memory use per \
             app isn’t shown: reading it would wake the {gpu}.",
            gpu
        ),
        None => tr!(
            "Only your own apps are listed, found by their open /dev/nvidia* files. Memory use per \
             app isn’t shown: reading it would wake the dedicated GPU."
        )
        .to_owned(),
    }
}

// ---- display ----
texts! {
    /// Heading: settings of the laptop's screen.
    pub const DISPLAY: &str = "Display";
    /// The setting that is “Display overdrive” on the Dashboard.
    pub const OVERDRIVE: &str = "Overdrive";
    /// Ghosting: trails behind things that move.
    pub const OVERDRIVE_SUB: &str = "Faster pixel response time, less ghosting in motion";
    /// Tooltip. Legion Control is the name of the app.
    pub const OVERDRIVE_TIP: &str =
        "Changes only when you switch it. Legion Control never resets it on its own.";
    /// Badge instead of a switch. At most about 18 letters.
    pub const OVERDRIVE_UNKNOWN: &str = "State unknown";
    /// Tooltip. Panel: the laptop's screen.
    pub const OVERDRIVE_UNKNOWN_TIP: &str = "The firmware didn’t report the panel’s overdrive \
         setting, so it isn’t shown or changed.";
    /// How often the screen draws its picture; the value is under it.
    pub const CURRENT_REFRESH: &str = "Current refresh rate";
    /// Under “Current refresh rate”: the laptop's own screen.
    pub const INTERNAL_OFF: &str = "The internal display is off or closed";
    /// Under “Current refresh rate”: the laptop's own screen.
    pub const NO_INTERNAL: &str = "No internal display found";
    /// Button: opens the settings of the desktop.
    pub const OPEN_DISPLAY_SETTINGS: &str = "Open display settings";
    /// Tooltip of the button “Open display settings”.
    pub const NO_DISPLAY_SETTINGS: &str = "No display settings app found on this system";
}

/// Under “Adaptive refresh rate”. {rates} is “165 Hz plugged in, 60 Hz on battery” or “Highest rate plugged in,
/// about 60 Hz on battery”.
pub fn adaptive_sub(rates: Option<(u32, u32)>) -> String {
    tr!(
        "{rates}. The screen may flicker briefly when it switches.",
        rates = app_strings::adaptive_rates(rates)
    )
}

/// Under “Current refresh rate”: "165 Hz · 2560 × 1600 · internal display". It is the laptop's own screen.
pub fn refresh_line(hz: u32, width: u32, height: u32) -> String {
    tr!(
        "{rate} · {resolution} · internal display",
        rate = app_strings::hz(hz),
        resolution = format!("{width} × {height}")
    )
}

/// Under “Current refresh rate”. {resolution} is "2560 × 1600". The internal display is the laptop's own screen.
// The desktop does not tell (screenshot display, unknown compositor): native mode only.
pub fn native_line(width: u32, height: u32) -> String {
    tr!(
        "{resolution} · internal display · refresh rate not reported by the desktop",
        resolution = format!("{width} × {height}")
    )
}

// ---- dialog about a restart ----
// The GPU mode dialog
texts! {
    /// Title. The change: of the GPU mode.
    pub const DIALOG_TITLE: &str = "The change applies after a restart";
    /// Above the name of the GPU mode in use. “After restart” is above the other one.
    pub const NOW: &str = "GPU mode" | "Now";
    /// Button: restarts the laptop another time.
    pub const LATER: &str = "Later";
    /// Title of a hint.
    pub const RECOVERY_TITLE: &str = "If the screen stays black after the restart";
    /// “GPU working mode” and “Hybrid” are in BIOS setup, which is in English: they stay.
    pub const RECOVERY_BODY: &str = "Hold the power button to switch off, then switch on and press \
         F2 while the laptop starts. In BIOS setup, set GPU working mode back to Hybrid.";
    /// Title of a hint. “Hybrid” is a GPU mode.
    pub const IGPU_RECOVERY_TITLE: &str = "To start once in Hybrid";
    /// Shift, Esc, E and F10 are keys. systemd.mask=legion-control-gpu-boot.service and linux stay as they are.
    pub const IGPU_RECOVERY_BODY: &str = "In the boot menu (hold Shift or press Esc while the laptop \
         starts), press E, add systemd.mask=legion-control-gpu-boot.service to the line that starts \
         with linux, then press F10.";
    /// Under “Waiting for authorization…”.
    pub const WAITING_BODY: &str =
        "Enter your password in the system dialog to switch the GPU mode and restart.";
    /// Title.
    pub const RESTARTING_TITLE: &str = "Restarting…";
    pub const RESTARTING_BODY: &str = "The GPU mode changes during the restart.";
}

/// {error} is the system's message, in English.
pub fn reboot_failed(error: &str) -> String {
    tr!(
        "Couldn’t restart: {error}. The new GPU mode is saved; restart from the system menu.",
        error
    )
}

/// What the restart changes.
// For every pair of modes (an unknown running mode reads as Hybrid).
pub fn dialog_body(current: Option<GpuMode>, target: GpuMode) -> &'static str {
    match (current, target) {
        (Some(GpuMode::IgpuOnly), GpuMode::Dgpu) => tr!(
            "After a restart the display runs on the dedicated GPU and the NVIDIA driver loads \
             again. Open apps will close, so save your work first."
        ),
        (_, GpuMode::Dgpu) => tr!(
            "Switching the display to the dedicated GPU needs a full restart. Open apps will \
             close, so save your work first."
        ),
        (Some(GpuMode::Dgpu), GpuMode::IgpuOnly) => tr!(
            "After a restart the display runs on the integrated GPU and the dedicated GPU stays \
             off until you choose another mode. Open apps will close, so save your work first."
        ),
        (_, GpuMode::IgpuOnly) => tr!(
            "After a restart the NVIDIA driver won’t load and the dedicated GPU stays off until \
             you choose another mode. Open apps will close, so save your work first."
        ),
        (Some(GpuMode::IgpuOnly), _) => tr!(
            "The NVIDIA driver loads again after a restart. Open apps will close, so save your \
             work first."
        ),
        _ => tr!(
            "Switching the display back to the integrated GPU needs a full restart. Open apps \
             will close, so save your work first."
        ),
    }
}

/// The way back if the restart goes wrong: (title, body). iGPU only, from either mode, can be
/// skipped for one start from the boot menu; otherwise the MUX can leave the panel dark, so it
/// points to BIOS setup. Back to Hybrid from iGPU only needs none.
pub fn recovery(current: Option<GpuMode>, target: GpuMode) -> Option<(&'static str, &'static str)> {
    match (current, target) {
        (_, GpuMode::IgpuOnly) => Some((IGPU_RECOVERY_TITLE(), IGPU_RECOVERY_BODY())),
        (_, GpuMode::Dgpu) | (Some(GpuMode::Dgpu), _) => Some((RECOVERY_TITLE(), RECOVERY_BODY())),
        _ => None,
    }
}
