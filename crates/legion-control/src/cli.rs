//! Command line. GApplication gets no arguments; everything is parsed here.

use std::path::PathBuf;

use crate::{
    data::{DemoScene, details::Tile},
    pages::Place,
    style::ColorPreference,
};

pub const USAGE: &str = "\
Usage: legion-control [OPTIONS]

Options:
  --page <PAGE>            Page to open (default: dashboard)
  --tile <TILE>            Open a tile of the Dashboard's System status, also in a screenshot
                           (cpu, gpu, memory, storage, fans, power)
  --theme <dark|light|system>
                           Colour scheme for this run (default: saved preference, else system)
  --demo                   Show sample data instead of this machine
  --service-down           With --demo: show the 'system service not running' state
  --state <STATE>          With --demo: show a state: auth (waiting for authorization),
                           toast-error, toast-applied, toast-undo
  --screenshot <PAGE>      Render PAGE to a PNG without showing a window, then exit
  --width <W>              Screenshot width in px (default 1280)
  --height <H>             Screenshot height in px (default 1060)
  --out <FILE>             Screenshot output file (default <PAGE>.png)
  --backend <auto|broadway|native>
                           Screenshot display: auto uses a private gtk4-broadwayd when
                           installed (nothing appears on screen), native the current display
  --chrome                 Screenshot with the window controls of the real window
  --refresh-rate-service   Run 'Adaptive refresh rate' without a window; started by the systemd
                           user unit that its switch enables
  -h, --help               Show this help
  -V, --version            Show the version

Pages: dashboard, performance, graphics, battery, keyboard, macros, game-tools,
       system, settings; overclock opens game-tools at its GPU overclock card

Environment:
  LEGION_CONTROL_LANG=<LANGUAGE>
                           The language to start with, also in a screenshot (else English): a
                           tag such as ro, or pseudo, which shows the texts that can't be
                           translated and those that are cut off
  LEGION_CONTROL_DEMO_GPU=<MODE>[:<NEXT>]
                           With --demo: the running GPU mode (hybrid, auto, igpu-only, dgpu)
                           and the one waiting for the restart; :unconfirmed, :not-applied,
                           :old-service or :no-module at the end shows a change that failed,
                           one that a start left out, a service without Hybrid-Auto, or one
                           without the kernel module
  LEGION_CONTROL_DEMO_GPU=auto:<STATE>
                           With --demo: Hybrid-Auto when it is plugged-in, waiting, settling,
                           asleep, in-use, failed or not-running, or for one reason to be in
                           use (external-screen, sleep-disabled, unknown) or to fail
                           (no-driver, no-device-numbers, filter-refused, not-refused,
                           unverifiable, display-on-dgpu)
  LEGION_CONTROL_DEMO_CHARGER=<STATE>[:<STATE>…]
                           With --demo: what the charger changes by itself: on (both
                           switches), battery, custom, unknown, picked, mirrored,
                           just-changed, refused, not-running, other-desktop,
                           not-installed, old-service
  LEGION_CONTROL_DEMO_SENSORS=<STATE>
                           With --demo: another laptop, one the sensors module is for, with
                           that module offered, unknown (a firmware it does not know),
                           needs-linux-7, key or key-waits (Secure Boot), on, nothing (to
                           show), stopped, lll (LenovoLegionLinux in use) or lll-loaded
                           (LenovoLegionLinux in the way)
  LEGION_CONTROL_DEMO_DIALOG=gpu-mode
                           With --demo --screenshot graphics: draw the GPU mode dialog
                           over the page (hybrid, auto, igpu-only, dgpu: the dialog for that
                           mode)
  LEGION_CONTROL_DEMO_DIALOG=add-apps
                           With --demo --screenshot game-tools: draw the Add apps
                           dialog over the page
  LEGION_CONTROL_DEMO_DIALOG=model-report
                           With --screenshot system: draw the dialog 'Send my model's
                           data' over the page, with this laptop's report (with --demo
                           the reference laptop's)
  LEGION_CONTROL_DEMO_DIALOG=firmware-test
                           With --screenshot system: draw the dialog 'Test my laptop'
                           over the page as it would open now (with --demo the
                           sample laptop's result)
  LEGION_CONTROL_DEMO_DIALOG=<DIALOG>
                           With --demo --screenshot: draw a dialog of the new versions
                           over the page: check-new-versions (the question), whats-new,
                           new-version (with the notice above the page), or only the
                           notice with new-version-banner";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Backend {
    #[default]
    Auto,
    Broadway,
    Native,
}

#[derive(Clone, Debug)]
pub struct Screenshot {
    pub width: i32,
    pub height: i32,
    pub out: PathBuf,
    pub backend: Backend,
    pub chrome: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Args {
    pub page: Option<Place>,
    pub tile: Option<Tile>,
    pub theme: Option<ColorPreference>,
    pub demo: bool,
    pub service_down: bool,
    pub scene: Option<DemoScene>,
    pub screenshot: Option<Screenshot>,
    pub refresh_rate_service: bool,
    pub help: bool,
    pub version: bool,
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut out = Args::default();
    let mut shot_page: Option<Place> = None;
    let (mut width, mut height, mut file, mut backend) = (1280, 1060, None, Backend::Auto);
    let mut chrome = false;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        let page = |v: String| Place::from_id(&v).ok_or_else(|| format!("unknown page '{v}'"));
        let px = |v: String, name: &str| match v.parse::<i32>() {
            Ok(n) if (100..=8192).contains(&n) => Ok(n),
            _ => Err(format!("{name} must be a number between 100 and 8192")),
        };
        match flag.as_str() {
            "--page" => out.page = Some(page(value("--page")?)?),
            "--tile" => {
                let v = value("--tile")?;
                out.tile = Some(Tile::from_id(&v).ok_or_else(|| format!("unknown tile '{v}'"))?);
            }
            "--theme" => {
                let v = value("--theme")?;
                out.theme =
                    Some(ColorPreference::parse(&v).ok_or_else(|| format!("unknown theme '{v}'"))?);
            }
            "--demo" => out.demo = true,
            "--service-down" => out.service_down = true,
            "--state" => {
                out.scene = Some(match value("--state")?.as_str() {
                    "auth" => DemoScene::WaitingForAuth,
                    "toast-error" => DemoScene::ToastFailed,
                    "toast-applied" => DemoScene::ToastApplied,
                    "toast-undo" => DemoScene::ToastUndo,
                    other => return Err(format!("unknown state '{other}'")),
                })
            }
            "--chrome" => chrome = true,
            crate::refresh::FLAG => out.refresh_rate_service = true,
            "--screenshot" => shot_page = Some(page(value("--screenshot")?)?),
            "--width" => width = px(value("--width")?, "--width")?,
            "--height" => height = px(value("--height")?, "--height")?,
            "--out" => file = Some(PathBuf::from(value("--out")?)),
            "--backend" => {
                backend = match value("--backend")?.as_str() {
                    "auto" => Backend::Auto,
                    "broadway" => Backend::Broadway,
                    "native" => Backend::Native,
                    other => return Err(format!("unknown backend '{other}'")),
                }
            }
            "-h" | "--help" => out.help = true,
            "-V" | "--version" => out.version = true,
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    // Its situations are made up: outside the demo, "Undo" of `toast-undo` would reach the service.
    if out.scene.is_some() && !out.demo {
        return Err("--state needs --demo".into());
    }
    if let Some(page) = shot_page {
        out.page = Some(page);
        out.screenshot = Some(Screenshot {
            width,
            height,
            out: file.unwrap_or_else(|| PathBuf::from(format!("{}.png", page.id()))),
            backend,
            chrome,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::PageId;

    fn p(args: &[&str]) -> Result<Args, String> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_screenshot_mode() {
        let a = p(&[
            "--screenshot",
            "dashboard",
            "--width",
            "400",
            "--height=2200",
            "--theme",
            "light",
            "--demo",
            "--out",
            "x.png",
        ])
        .unwrap();
        let s = a.screenshot.unwrap();
        assert_eq!((s.width, s.height), (400, 2200));
        assert_eq!(s.out, PathBuf::from("x.png"));
        assert_eq!(a.theme, Some(ColorPreference::Light));
        assert!(a.demo);
        assert_eq!(a.page, Some(Place::Page(PageId::Dashboard)));
    }

    #[test]
    fn overclock_opens_its_card_on_game_tools() {
        let a = p(&["--page", "overclock"]).unwrap();
        assert_eq!(a.page, Some(Place::GpuOverclock));
        assert_eq!(a.page.map(Place::page), Some(PageId::GameTools));
        let a = p(&["--screenshot=overclock"]).unwrap();
        assert_eq!(a.page, Some(Place::GpuOverclock));
        assert_eq!(a.screenshot.unwrap().out, PathBuf::from("overclock.png"));
        // The sidebar has no entry for it.
        assert_eq!(PageId::from_id("overclock"), None);
    }

    #[test]
    fn opens_a_tile() {
        let a = p(&["--screenshot", "dashboard", "--tile", "fans"]).unwrap();
        assert_eq!(a.tile, Some(Tile::Fans));
        for tile in Tile::ALL {
            assert!(USAGE.contains(tile.id()));
        }
    }

    #[test]
    fn parses_the_background_service() {
        assert!(p(&[crate::refresh::FLAG]).unwrap().refresh_rate_service);
        assert!(USAGE.contains(crate::refresh::FLAG));
    }

    #[test]
    fn rejects_unknown_input() {
        assert!(p(&["--screenshot", "nope"]).is_err());
        assert!(p(&["--bogus"]).is_err());
        assert!(p(&["--width"]).is_err());
        assert!(p(&["--tile", "nope"]).is_err());
        assert!(p(&["--state", "nope"]).is_err());
    }

    /// The made-up situations are only for the demo.
    #[test]
    fn a_state_needs_the_demo() {
        assert_eq!(
            p(&["--state", "toast-undo"]).unwrap_err(),
            "--state needs --demo"
        );
        let a = p(&["--state", "toast-undo", "--demo"]).unwrap();
        assert_eq!(a.scene, Some(DemoScene::ToastUndo));
        let a = p(&["--demo", "--screenshot", "settings", "--state=auth"]).unwrap();
        assert_eq!(a.scene, Some(DemoScene::WaitingForAuth));
    }
}
