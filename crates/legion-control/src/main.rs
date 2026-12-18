//! Legion Control — unofficial control app for Lenovo Legion laptops (GTK4 + libadwaita).
//! Not affiliated with Lenovo.
//!
//! Reads world-readable sysfs/procfs directly and changes settings only through the
//! `legion-controld` system service over D-Bus.

mod cli;
mod data;
mod games;
mod i18n;
mod macros;
mod pages;
mod refresh;
mod screenshot;
mod shortcuts;
mod strings;
mod style;
mod tray;
mod updates;
mod widgets;
mod window;

use std::{
    cell::{Cell, OnceCell},
    ops::ControlFlow,
    process::ExitCode,
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use legion_control_core::ids;

use crate::{
    data::Controller,
    pages::{PageId, Place},
    style::ColorPreference,
};

fn main() -> ExitCode {
    // The background service's log is the journal, where what it did can be read later.
    let service = std::env::args().skip(1).any(|arg| arg == refresh::FLAG);
    let level = if service { "info" } else { "warn" };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level)),
        )
        .with_writer(std::io::stderr)
        .init();

    // `--background` belongs to the tray module; the rest goes to the regular parser.
    let (background, rest) = tray::take_background_flag(std::env::args().skip(1));
    let args = match cli::parse(rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("legion-control: {e}\n\n{}", tray::usage(cli::USAGE));
            return ExitCode::from(2);
        }
    };
    if args.help {
        println!("{}", tray::usage(cli::USAGE));
        return ExitCode::SUCCESS;
    }
    if args.version {
        println!("legion-control {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if args.refresh_rate_service {
        return refresh::service::run();
    }
    if let Some(code) = args.screenshot.as_ref().and_then(screenshot::run_isolated) {
        return code;
    }
    i18n::start(&match (&args.screenshot, args.demo) {
        // Screenshots are in English, unless a language is forced.
        (Some(_), _) => i18n::forced().unwrap_or("en").to_owned(),
        (None, true) => i18n::SYSTEM.to_owned(),
        (None, false) => pages::settings::language(),
    });
    i18n::tell_pango();
    run(args, background)
}

/// Development aid: `LEGION_CONTROL_NEW_INSTANCE=1` runs this build next to an already running
/// (installed) instance instead of handing the start over to it.
fn new_instance_requested() -> bool {
    std::env::var_os("LEGION_CONTROL_NEW_INSTANCE").is_some_and(|v| v == "1")
}

/// `background`: start with only the tray icon (`--background`), for autostart at login.
fn run(args: cli::Args, background: bool) -> ExitCode {
    let background = background && args.screenshot.is_none();
    let flags = if args.screenshot.is_some() || new_instance_requested() {
        // Never hand the screenshot over to an already running instance.
        gio::ApplicationFlags::NON_UNIQUE
    } else {
        gio::ApplicationFlags::default()
    };
    let app = adw::Application::builder()
        .application_id(ids::APP_ID)
        .flags(flags)
        .build();
    let failed = Rc::new(Cell::new(false));

    app.connect_startup(|_| {
        style::register_resources();
        style::init_font_rendering();
        if let Some(display) = gdk::Display::default() {
            style::init(&display);
            // Installed builds find the icon in hicolor; a development build running from the
            // source tree also looks in the repo's data/icons, so the window/dock icon is right.
            // Only there: a release build must not carry the path of the computer it was built on.
            #[cfg(debug_assertions)]
            {
                let theme = gtk::IconTheme::for_display(&display);
                let dev_icons = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/icons");
                if std::path::Path::new(dev_icons).is_dir() {
                    theme.add_search_path(dev_icons);
                }
            }
        }
        gtk::Window::set_default_icon_name(ids::APP_ID);
    });

    let f = failed.clone();
    // Window, tray and notifications once the app is up (see `tray`).
    let shell: OnceCell<Rc<tray::Background>> = OnceCell::new();
    app.connect_activate(move |app| {
        let place = args.page.unwrap_or(Place::Page(PageId::Dashboard));
        if let Some(shot) = args.screenshot.clone() {
            style::set_preference(args.theme.unwrap_or(ColorPreference::Dark));
            screenshot::render(app, place, shot, &args, f.clone());
            return;
        }
        // Started again (app grid, dock, a second `legion-control`): show the window, which may
        // be hidden behind the tray or not built yet.
        if let Some(shell) = shell.get() {
            shell.present(None);
            return;
        }
        let saved = style::prefs::load_color_preference();
        style::set_preference(args.theme.unwrap_or(saved));
        install_color_scheme_action(app, args.theme.unwrap_or(saved));

        let ctrl = if args.demo {
            Controller::demo(args.service_down)
        } else {
            let ctrl = Controller::live();
            // User-session engines: macros and game detection.
            macros::start(&ctrl);
            games::start(&ctrl);
            ctrl
        };
        ctrl.open_tile(args.tile);
        let _ = shell.set(tray::Background::start(
            app,
            ctrl.clone(),
            place,
            background,
        ));
        if let Some(scene) = args.scene {
            ctrl.demo_scene(scene);
        }
    });

    if background {
        // Autostart while the app already runs: its tray is up, so do not raise its window.
        app.connect_handle_local_options(|app, _| match app.register(None::<&gio::Cancellable>) {
            Ok(()) if app.is_remote() => ControlFlow::Break(glib::ExitCode::SUCCESS),
            Ok(()) => ControlFlow::Continue(()),
            Err(e) => {
                eprintln!("legion-control: {e}");
                ControlFlow::Break(glib::ExitCode::FAILURE)
            }
        });
    }
    let status = app.run_with_args::<&str>(&[]);
    if failed.get() || status != glib::ExitCode::SUCCESS {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `app.color-scheme` ("system" | "dark" | "light"): overrides the desktop preference and is
/// remembered in `$XDG_CONFIG_HOME/legion-control/gui.ini`.
fn install_color_scheme_action(app: &adw::Application, current: ColorPreference) {
    let action = gio::SimpleAction::new_stateful(
        "color-scheme",
        Some(glib::VariantTy::STRING),
        &current.as_str().to_variant(),
    );
    action.connect_activate(|action, param| {
        let Some(pref) = param.and_then(|p| p.str()).and_then(ColorPreference::parse) else {
            return;
        };
        style::set_preference(pref);
        style::prefs::save_color_preference(pref);
        action.set_state(&pref.as_str().to_variant());
    });
    app.add_action(&action);
}
