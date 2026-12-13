//! Sample data for `--screenshot graphics --demo`: three apps on an active dGPU drawing 78 W, the
//! panel at 165 Hz (60 Hz where the adaptive refresh rate put it there) and 2560 × 1600.
//!
//! The GPU modes (Hybrid running, nothing pending: picking dGPU only or iGPU only and "Later" in
//! the dialog brings up the banner, "Restart now" goes on in the new mode), the dGPU
//! power state and name, what Hybrid-Auto's lock service reports, overdrive (on, as read on the
//! reference laptop) and adaptive refresh (off) come from the shared demo model (`data::demo`), like
//! on the Dashboard.

use legion_control_core::{DgpuPower, GpuMode, profile::PROFILE_82RG};

use super::state::{DgpuApp, PageData, PanelMode, SysfsPanel};
use crate::data::{
    UiModel,
    demo::{PROGRAMS, parse_gpu_mode},
};

/// Environment variable that opens a preview of the GPU mode dialog over the page in demo mode,
/// also in a screenshot (`--screenshot graphics --demo --width 760 --height 700`). Value:
/// `gpu-mode` (the pending change, else the MUX), or the target `hybrid`, `auto`, `igpu-only` or
/// `dgpu`; the running mode comes from `LEGION_CONTROL_DEMO_GPU`
/// ([`crate::data::demo::GPU_ENV`]). Nothing is drawn for a change that applies at once. Ignored
/// without `--demo`. Below libadwaita's dialog breakpoint (450 px wide or 360 px tall) the preview is
/// the bottom sheet the real dialog becomes, so `--width 400` shows what ships on a narrow window.
pub const DIALOG_ENV: &str = "LEGION_CONTROL_DEMO_DIALOG";
pub const DIALOG_GPU_MODE: &str = "gpu-mode";

/// No app holds the dGPU while it is off (iGPU only); it draws less on battery.
pub fn data(m: &UiModel) -> PageData {
    let app = |name: &str, pid: u32, mb: u32| DgpuApp {
        name: name.into(),
        pid,
        processes: 1,
        vram_mb: Some(mb),
    };
    let apps = if m.gpu.power == DgpuPower::Off {
        Vec::new()
    } else {
        vec![
            app("Cyberpunk 2077 (Proton)", 48211, 5820),
            app("Steam", 3104, 212),
            app("GNOME Shell", 1877, 36),
        ]
    };
    let on_battery = m.power.ac_online == Some(false);
    let adaptive = m.adaptive.as_ref().and_then(|a| a.status.as_ref());
    let switched = adaptive.is_some_and(|s| s.reason.is_none() && s.picked != on_battery);
    let refresh_hz = if switched { 60 } else { 165 };
    PageData {
        profile: Some(Some(&PROFILE_82RG)),
        apps: Some(apps),
        program_names: PROGRAMS
            .iter()
            .map(|&(pid, _, app)| (pid, app.to_owned()))
            .collect(),
        sysfs_panel: Some(SysfsPanel::On(Some((2560, 1600)))),
        panel: Some(PanelMode {
            refresh_hz,
            width: 2560,
            height: 1600,
        }),
        dgpu_watts: Some(if m.power.ac_online == Some(false) {
            24
        } else {
            78
        }),
    }
}

/// Whether the dialog preview was asked for, and its target (`None`: the pending change, else
/// the other side of the MUX).
pub fn dialog_requested() -> Option<Option<GpuMode>> {
    match std::env::var(DIALOG_ENV).ok()?.as_str() {
        DIALOG_GPU_MODE => Some(None),
        target => parse_gpu_mode(target).map(Some),
    }
}
