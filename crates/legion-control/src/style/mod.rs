//! Design tokens and the app stylesheet.
//!
//! `build.rs` generates one complete stylesheet per theme (tokens as `@define-color` + utility
//! classes + `resources/style/app.css`). A single CSS provider swaps between them whenever
//! libadwaita's [`adw::StyleManager`] switches between dark and light, so following the system
//! preference and the user's override are the same code path.

use std::cell::RefCell;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

pub mod tokens {
    include!(concat!(env!("OUT_DIR"), "/tokens.rs"));
}

pub use tokens::Palette;

pub const RESOURCE_PREFIX: &str = "/io/github/legioncontrol/LegionControl";

/// Registers the compiled GResource bundle (stylesheets + icons). Call once, before any widget.
pub fn register_resources() {
    gio::resources_register_include!("legion-control.gresource")
        .expect("embedded GResource bundle");
}

/// User override of the colour scheme. `System` follows the desktop preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ColorPreference {
    #[default]
    System,
    Dark,
    Light,
}

impl ColorPreference {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "system" | "auto" => Some(Self::System),
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    fn scheme(self) -> adw::ColorScheme {
        match self {
            Self::System => adw::ColorScheme::Default,
            Self::Dark => adw::ColorScheme::ForceDark,
            Self::Light => adw::ColorScheme::ForceLight,
        }
    }
}

thread_local! {
    static PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
}

/// Installs the app stylesheet on `display` and keeps it in sync with the dark/light state.
pub fn init(display: &gdk::Display) {
    let provider = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(
        display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    PROVIDER.with(|p| *p.borrow_mut() = Some(provider));

    let manager = adw::StyleManager::default();
    load_theme(manager.is_dark());
    manager.connect_dark_notify(|m| load_theme(m.is_dark()));
}

/// Text rendering for the whole app: unhinted outlines.
///
/// Ubuntu's `fonts-inter` ships Inter as CFF (`.otf`). With slight hinting and the unhinted
/// metrics GTK uses, FreeType's CFF hinter pushes the top of "f" past the glyph box and it is
/// clipped: "Off" reads "Ott", "affiliated" reads "attiliated". Unhinted outlines, which GTK
/// already picks on high-resolution screens, render every Inter build correctly and stay
/// closest to how a browser renders the font.
pub fn init_font_rendering() {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_font_rendering(gtk::FontRendering::Manual);
        settings.set_gtk_hint_font_metrics(false);
        settings.set_gtk_xft_hinting(0);
        settings.set_gtk_xft_hintstyle(Some("hintnone"));
    }
}

fn load_theme(dark: bool) {
    let path = format!(
        "{RESOURCE_PREFIX}/css/theme-{}.css",
        if dark { "dark" } else { "light" }
    );
    PROVIDER.with(|p| {
        if let Some(provider) = p.borrow().as_ref() {
            provider.load_from_resource(&path);
        }
    });
}

pub fn set_preference(pref: ColorPreference) {
    adw::StyleManager::default().set_color_scheme(pref.scheme());
}

/// The palette of the theme currently shown; for widgets that draw with GtkSnapshot.
pub fn palette() -> &'static Palette {
    if adw::StyleManager::default().is_dark() {
        &tokens::DARK
    } else {
        &tokens::LIGHT
    }
}

pub fn rgba(c: [f32; 4]) -> gdk::RGBA {
    gdk::RGBA::new(c[0], c[1], c[2], c[3])
}

/// Redraws `widget` whenever the theme flips, for widgets whose colours come from [`palette`].
pub fn redraw_on_theme_change(widget: &impl IsA<gtk::Widget>) {
    let weak = widget.downgrade();
    adw::StyleManager::default().connect_dark_notify(move |_| {
        if let Some(w) = weak.upgrade() {
            w.queue_draw();
        }
    });
}

/// Small persistent GUI preferences (`$XDG_CONFIG_HOME/legion-control/gui.ini`).
pub mod prefs {
    use super::*;

    const GROUP: &str = "appearance";
    const KEY: &str = "color-scheme";

    fn path() -> std::path::PathBuf {
        glib::user_config_dir()
            .join("legion-control")
            .join("gui.ini")
    }

    pub fn load_color_preference() -> ColorPreference {
        let file = glib::KeyFile::new();
        if file
            .load_from_file(path(), glib::KeyFileFlags::NONE)
            .is_err()
        {
            return ColorPreference::System;
        }
        file.string(GROUP, KEY)
            .ok()
            .and_then(|s| ColorPreference::parse(s.as_str()))
            .unwrap_or_default()
    }

    pub fn save_color_preference(pref: ColorPreference) {
        let path = path();
        let file = glib::KeyFile::new();
        let _ = file.load_from_file(&path, glib::KeyFileFlags::KEEP_COMMENTS);
        file.set_string(GROUP, KEY, pref.as_str());
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = file.save_to_file(&path) {
            tracing::warn!("could not save {}: {e}", path.display());
        }
    }
}
