//! Pictures for the tray and the notification, drawn at run time from the design tokens: the
//! coloured mode dots (menu items, panel-icon overlay) and the OSD badge
//! (dark disc with the mode's line icon in the mode colour) used as the notification icon.
//! Mode colours: Quiet `info`, Balanced `ink`, Performance `accent-text`, Custom `mode-custom`.

use gtk::{gdk, gdk_pixbuf, gio, glib, prelude::*};
use legion_control_core::{ThermalMode, ids};

use super::view::MODES;
use crate::{
    style::{Palette, RESOURCE_PREFIX, tokens},
    widgets::common::mode_icon,
};

pub fn mode_color(p: &Palette, mode: ThermalMode) -> [f32; 4] {
    match mode {
        ThermalMode::Quiet => p.info,
        ThermalMode::Balanced => p.ink,
        ThermalMode::Performance => p.accent_text,
        ThermalMode::Custom => p.mode_custom,
    }
}

fn hex(c: [f32; 4]) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]))
}

/// `size`×`size` straight-alpha RGBA8 picture of concentric anti-aliased discs around
/// `centre` (px), given as (radius px, colour) and painted in order (largest first).
fn discs(size: u32, centre: (f32, f32), layers: &[(f32, [f32; 4])]) -> Vec<u8> {
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let d = (x as f32 + 0.5 - centre.0).hypot(y as f32 + 0.5 - centre.1);
            // Premultiplied "over" compositing.
            let mut px = [0.0f32; 4];
            for &(radius, c) in layers {
                let a = (radius + 0.5 - d).clamp(0.0, 1.0) * c[3];
                for i in 0..3 {
                    px[i] = c[i] * a + px[i] * (1.0 - a);
                }
                px[3] = a + px[3] * (1.0 - a);
            }
            if px[3] > 0.0 {
                let i = ((y * size + x) * 4) as usize;
                for k in 0..3 {
                    out[i + k] = (px[k] / px[3] * 255.0).round() as u8;
                }
                out[i + 3] = (px[3] * 255.0).round() as u8;
            }
        }
    }
    out
}

/// PNGs of the 8 px mode dots in front of the radio items (drawn at 2× for HiDPI), in the
/// palette of the current theme: the shell's menus follow the desktop's light/dark preference.
pub fn menu_dots(p: &Palette) -> [Vec<u8>; 4] {
    MODES.map(|mode| {
        let size = 32;
        let rgba = discs(size, (16.0, 16.0), &[(8.0, mode_color(p, mode))]);
        let texture = gdk::MemoryTexture::new(
            size as i32,
            size as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(rgba),
            (size * 4) as usize,
        );
        texture.save_to_png_bytes().to_vec()
    })
}

/// Sizes of the overlay pixmaps. Hosts draw the overlay over the bottom-right corner of the icon
/// at 1/1.6 of its size (KDE: 10 px on 16 px; the GNOME extension copies the ratio, takes the
/// smallest pixmap at least that big and scales it down). These are the exact sizes for 16, 22
/// and 24 px icons at 1× and 2×, so the usual cases are drawn without resampling.
const OVERLAY_SIZES: [u32; 6] = [10, 13, 15, 20, 27, 30];

/// Mode dot of the panel icon in an overlay square of `size` px: (centre, dot radius, radius of
/// the panel-black gap around it). On a 16 px icon the dot is 5 px wide with a 1 px gap, pushed
/// into the very corner, so the logo keeps its shape and the dot stays apart from it.
fn overlay_geometry(size: u32) -> (f32, f32, f32) {
    let s = size as f32;
    let icon = s * 1.6;
    let dot = icon * 2.5 / 16.0;
    let gap = (icon / 16.0).max(1.0);
    (s - dot, dot, dot + gap)
}

/// ARGB32 (network byte order) overlays for the panel icon: the mode dot inside a thin ring in
/// the panel's black that cuts it free from the white symbolic glyph. The GNOME top bar is dark
/// in both desktop styles, so these always use the dark palette.
pub fn overlays() -> [Vec<ksni::Icon>; 4] {
    let p = &tokens::DARK;
    MODES.map(|mode| {
        OVERLAY_SIZES
            .into_iter()
            .map(|size| {
                let (c, dot, ring) = overlay_geometry(size);
                let mut data = discs(
                    size,
                    (c, c),
                    &[(ring, p.bg_000), (dot, mode_color(p, mode))],
                );
                for px in data.as_chunks_mut::<4>().0 {
                    px.rotate_right(1); // RGBA -> ARGB
                }
                ksni::Icon {
                    width: size as i32,
                    height: size as i32,
                    data,
                }
            })
            .collect()
    })
}

/// The OSD badge as an SVG icon: a `bg-300` disc with the mode's line icon
/// in the mode colour. It carries its own dark background, so the white of Balanced reads on
/// light and dark notification styles alike.
pub fn notification_icon(mode: ThermalMode) -> gio::BytesIcon {
    let p = &tokens::DARK;
    let glyph = gio::resources_lookup_data(
        &format!("{RESOURCE_PREFIX}/icons/{}.svg", mode_icon(mode)),
        gio::ResourceLookupFlags::NONE,
    )
    .ok()
    .and_then(|b| String::from_utf8(b.to_vec()).ok())
    .unwrap_or_default()
    // 24 px glyph centred on the 44 px disc.
    .replacen("<svg ", "<svg x=\"10\" y=\"10\" ", 1)
    .replace("currentColor", &hex(mode_color(p, mode)));
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"88\" height=\"88\" viewBox=\"0 0 44 44\">\
         <circle cx=\"22\" cy=\"22\" r=\"22\" fill=\"{}\"/>{glyph}</svg>",
        hex(p.bg_300)
    );
    gio::BytesIcon::new(&glib::Bytes::from_owned(svg.into_bytes()))
}

/// Symbolic icon name of the panel icon, when an installed copy exists in the default icon
/// theme. The AppIndicator extension recolours it to the panel's foreground only when it finds
/// it in the default theme: with an `IconThemePath` it loads the file as a plain picture (dark
/// grey #2e3436 on the black bar), so no theme path is ever sent.
pub fn installed_icon_name() -> Option<String> {
    let name = format!("{}-symbolic", ids::APP_ID);
    let file = format!("icons/hicolor/symbolic/apps/{name}.svg");
    std::iter::once(glib::user_data_dir())
        .chain(glib::system_data_dirs())
        .any(|dir| dir.join(&file).is_file())
        .then_some(name)
}

/// The symbolic app icon, built into the binary for [`builtin_pixmap`].
const SYMBOLIC_SVG: &str = include_str!(
    "../../../../data/icons/hicolor/symbolic/apps/io.github.legioncontrol.LegionControl-symbolic.svg"
);

/// The symbolic glyph in the panel's white, `size` px square, with an alpha channel.
fn white_glyph(size: i32) -> Option<gdk_pixbuf::Pixbuf> {
    let white = SYMBOLIC_SVG.replace("#2e3436", &hex(tokens::DARK.ink));
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(white.into_bytes()));
    gdk_pixbuf::Pixbuf::from_stream_at_scale(&stream, size, size, true, None::<&gio::Cancellable>)
        .ok()?
        .add_alpha(false, 0, 0, 0)
        .ok()
}

/// Fallback when the icon is not installed where the shell looks for it (running from the build
/// tree, an unusual prefix): the built-in symbolic icon rendered white as a pixmap, which the
/// extension shows unchanged.
pub fn builtin_pixmap() -> Vec<ksni::Icon> {
    [16, 22, 32, 44]
        .into_iter()
        .filter_map(|size| {
            let pixbuf = white_glyph(size)?;
            let (w, h, stride) = (pixbuf.width(), pixbuf.height(), pixbuf.rowstride() as usize);
            let bytes = pixbuf.read_pixel_bytes();
            let mut data = Vec::with_capacity((w * h * 4) as usize);
            for row in bytes.chunks(stride).take(h as usize) {
                for px in row[..(w * 4) as usize].as_chunks::<4>().0 {
                    data.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
                }
            }
            Some(ksni::Icon {
                width: w,
                height: h,
                data,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discs_are_antialiased_and_transparent_outside() {
        let px = discs(16, (8.0, 8.0), &[(4.0, [1.0, 0.0, 0.0, 1.0])]);
        let at = |x: usize, y: usize| &px[(y * 16 + x) * 4..(y * 16 + x) * 4 + 4];
        assert_eq!(at(8, 8), [255, 0, 0, 255]);
        assert_eq!(at(0, 0)[3], 0);
        let edge = at(10, 11)[3];
        assert!(
            edge > 0 && edge < 255,
            "edge pixel is partly covered: {edge}"
        );
    }

    #[test]
    fn panel_dot_is_small_and_in_the_corner() {
        // 16 px icon: 10 px overlay, 5 px dot touching the corner, 1 px gap.
        let (c, dot, ring) = overlay_geometry(10);
        assert_eq!((c, dot, ring), (7.5, 2.5, 3.5));
        // 22 px icon: 13 px overlay (KDE and the GNOME extension use size / 1.6, rounded down).
        let (c, dot, ring) = overlay_geometry(13);
        assert!(
            (dot * 2.0 - 6.5).abs() < 0.1,
            "about 6.5 px on 22 px: {dot}"
        );
        assert!((ring - dot - 1.3).abs() < 0.1);
        assert!((c + dot - 13.0).abs() < f32::EPSILON);
        let all = overlays();
        assert!(all.iter().all(|sizes| sizes.len() == OVERLAY_SIZES.len()));
        assert!(!builtin_pixmap().is_empty(), "the built-in SVG renders");
    }

    #[test]
    fn colours_come_from_the_tokens() {
        assert_eq!(
            hex(mode_color(&tokens::DARK, ThermalMode::Quiet)),
            "#818cf8"
        );
        assert_eq!(
            hex(mode_color(&tokens::DARK, ThermalMode::Performance)),
            "#ff5a4f"
        );
    }

    fn pixbuf_of(icon: &ksni::Icon) -> gdk_pixbuf::Pixbuf {
        let mut rgba = icon.data.clone();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.rotate_left(1); // ARGB -> RGBA
        }
        gdk_pixbuf::Pixbuf::from_bytes(
            &glib::Bytes::from_owned(rgba),
            gdk_pixbuf::Colorspace::Rgb,
            true,
            8,
            icon.width,
            icon.height,
            icon.width * 4,
        )
    }

    /// Draws the panel icon the way the GNOME extension puts it together (glyph, overlay at
    /// size / 1.6 over the bottom-right corner) at 16 and 22 px on the black top bar and on the
    /// hover highlight, and at 32 and 44 px (2x screens), magnified without smoothing.
    /// `LC_TRAY_PREVIEW=out.png cargo test -p legion-control panel_icon_preview -- --ignored`
    #[test]
    #[ignore = "writes a PNG for visual review"]
    fn panel_icon_preview() {
        let Some(out) = std::env::var_os("LC_TRAY_PREVIEW") else {
            return;
        };
        const ZOOM: i32 = 5;
        const PAD: i32 = 4;
        let bar = 0x000000ffu32;
        let hover = 0x3a3a3dffu32;
        let columns = [
            (16, bar),
            (16, hover),
            (22, bar),
            (22, hover),
            (32, bar),
            (44, bar),
        ];
        let width: i32 = columns.iter().map(|&(s, _)| s + 2 * PAD).sum();
        let row_h = 44 + 2 * PAD;
        let canvas =
            gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, width, row_h * 4)
                .unwrap();
        canvas.fill(0x18181aff);
        let overlays = overlays();
        for (row, sizes) in overlays.iter().enumerate() {
            let mut x = 0;
            for &(size, bg) in &columns {
                let cell_y = row as i32 * row_h + (row_h - size - 2 * PAD) / 2;
                canvas
                    .new_subpixbuf(x, cell_y, size + 2 * PAD, size + 2 * PAD)
                    .fill(bg);
                let (gx, gy) = (x + PAD, cell_y + PAD);
                let glyph = white_glyph(size).unwrap();
                glyph.composite(
                    &canvas,
                    gx,
                    gy,
                    size,
                    size,
                    gx as f64,
                    gy as f64,
                    1.0,
                    1.0,
                    gdk_pixbuf::InterpType::Bilinear,
                    255,
                );
                let want = (size as f32 / 1.6).floor() as i32;
                let best = sizes
                    .iter()
                    .filter(|i| i.width >= want)
                    .min_by_key(|i| i.width)
                    .unwrap();
                let emblem = pixbuf_of(best)
                    .scale_simple(want, want, gdk_pixbuf::InterpType::Bilinear)
                    .unwrap();
                let (ex, ey) = (gx + size - want, gy + size - want);
                emblem.composite(
                    &canvas,
                    ex,
                    ey,
                    want,
                    want,
                    ex as f64,
                    ey as f64,
                    1.0,
                    1.0,
                    gdk_pixbuf::InterpType::Bilinear,
                    255,
                );
                x += size + 2 * PAD;
            }
        }
        let big = canvas
            .scale_simple(
                width * ZOOM,
                row_h * 4 * ZOOM,
                gdk_pixbuf::InterpType::Nearest,
            )
            .unwrap();
        big.savev(std::path::Path::new(&out), "png", &[]).unwrap();
    }
}
