//! The pure "render a glyph to an RGBA buffer" logic — no `egui`
//! dependency, deliberately, so this same file can be pulled into
//! `build.rs` via `#[path]` (see there) to render the icon `.ico`
//! embedded into the Windows `.exe`, without needing `egui`/`eframe` as
//! build-dependencies just for that.

use ab_glyph::{Font, FontRef, point};
use egui_phosphor::regular as icon_glyphs;

use crate::icon_colors::{ACCENT_RGB, TITLE_BAR_BG_RGB};

fn bg_rgba() -> [u8; 4] {
    [
        TITLE_BAR_BG_RGB[0],
        TITLE_BAR_BG_RGB[1],
        TITLE_BAR_BG_RGB[2],
        255,
    ]
}

fn fg_rgba() -> [u8; 4] {
    [ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 255]
}

/// Renders the app icon at an arbitrary square `size`, as unmultiplied
/// RGBA bytes (row-major, `size * size * 4` long).
pub fn render_icon_rgba(size: u32) -> Vec<u8> {
    let bg = bg_rgba();
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&bg);
    }

    let ch = single_char(icon_glyphs::PAPER_PLANE_TILT);
    draw_glyph_centered(&mut rgba, size, size, ch, 0.58, bg, fg_rgba());
    rgba
}

/// Renders the macOS app icon: Apple's icon grid rather than a full-bleed
/// tile. macOS shows icon images as-is (it doesn't mask them the way iOS
/// does), so a square tile looks like a hard-edged block next to every
/// other Dock icon. This draws the body as a superellipse ("squircle",
/// close to Apple's continuous-corner shape) spanning 824/1024 of the
/// canvas, with transparent padding around it and a soft drop shadow,
/// the same proportions as Apple's macOS app icon template.
///
/// Used for both the bundle's `.icns` (`icon::write_iconset`) and the
/// runtime Dock icon (`icon::app_icon`, which eframe applies with
/// `setApplicationIconImage`, overriding the bundle icon while running).
#[allow(dead_code)]
pub fn render_macos_icon_rgba(size: u32) -> Vec<u8> {
    const BODY: f32 = 824.0 / 1024.0;
    const EXPONENT: f32 = 5.0;
    // Shadow per Apple's template: offset down, soft falloff, ~30% black.
    const SHADOW_DY: f32 = 10.0 / 1024.0;
    const SHADOW_SPREAD: f32 = 0.07;
    const SHADOW_ALPHA: f32 = 0.30;

    let s = size as f32;
    let half_body = s * BODY / 2.0;
    let c = s / 2.0;
    // Normalized superellipse "radius": 1.0 exactly on the body's edge.
    let radius = |x: f32, y: f32| -> f32 {
        let nx = ((x - c) / half_body).abs();
        let ny = ((y - c) / half_body).abs();
        (nx.powf(EXPONENT) + ny.powf(EXPONENT)).powf(1.0 / EXPONENT)
    };
    let bg = bg_rgba();
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    const SS: usize = 4; // 4x4 supersampling for a smooth edge
    let edge_band = 2.5 / half_body;
    for py in 0..size {
        for px in 0..size {
            let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
            let r = radius(cx, cy);
            let coverage = if r < 1.0 - edge_band {
                1.0
            } else if r > 1.0 + edge_band {
                0.0
            } else {
                let mut inside = 0;
                for sy in 0..SS {
                    for sx in 0..SS {
                        let x = px as f32 + (sx as f32 + 0.5) / SS as f32;
                        let y = py as f32 + (sy as f32 + 0.5) / SS as f32;
                        if radius(x, y) <= 1.0 {
                            inside += 1;
                        }
                    }
                }
                inside as f32 / (SS * SS) as f32
            };
            let rs = radius(cx, cy - SHADOW_DY * s);
            let t = ((rs - 1.0 + SHADOW_SPREAD * 0.5) / SHADOW_SPREAD).clamp(0.0, 1.0);
            let shadow = SHADOW_ALPHA * (1.0 - t * t * (3.0 - 2.0 * t));
            // Body over shadow ("over" compositing, unpremultiplied output).
            let a = coverage + shadow * (1.0 - coverage);
            let idx = ((py * size + px) * 4) as usize;
            if a > 0.0 {
                for ch in 0..3 {
                    rgba[idx + ch] = (bg[ch] as f32 * coverage / a).round() as u8;
                }
                rgba[idx + 3] = (a * 255.0).round() as u8;
            }
        }
    }
    let ch = single_char(icon_glyphs::PAPER_PLANE_TILT);
    draw_glyph_centered(&mut rgba, size, size, ch, 0.58 * BODY, bg, fg_rgba());
    rgba
}

/// Renders the macOS installer DMG's Finder-window background: a solid
/// tile in the app's own colors with a right-pointing arrow between
/// where the CI packaging step (see `.github/workflows/ci.yml`) tells
/// `create-dmg` to place the `.app` icon and the `Applications` alias —
/// the usual "drag me over there" affordance, in the app's own palette
/// instead of a generic/default-looking one.
///
/// Called from `icon::write_dmg_background`, in turn from `main.rs`'s
/// `--emit-dmg-background` flag — genuinely used, just never by
/// `build.rs`. `build.rs` pulls this whole file in via `#[path]` (see
/// its own docs) as an entirely separate compilation from the main
/// binary, and only ever calls `render_icon_rgba`, so on a from-scratch
/// Windows build (where `build.rs` runs, this file included) rustc sees
/// this function as unreachable from that compilation's own `main` and
/// flags it dead — a real dead-code false positive caused by one source
/// file serving two different compilation roots, not something actually
/// unused, hence the narrow `#[allow(dead_code)]` rather than fixing
/// the "problem" by removing the function.
#[allow(dead_code)]
pub fn render_dmg_background_rgba(width: u32, height: u32) -> Vec<u8> {
    let bg = bg_rgba();
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&bg);
    }

    let ch = single_char(icon_glyphs::ARROW_RIGHT);
    draw_glyph_centered(&mut rgba, width, height, ch, 0.22, bg, fg_rgba());
    rgba
}

fn single_char(s: &str) -> char {
    s.chars()
        .next()
        .expect("icon glyph constants are always exactly one char")
}

/// Draws `ch` centered within a `width`x`height` canvas, scaled relative
/// to `height` (so a wide, short canvas like the DMG background doesn't
/// need a separately-tuned scale from the square icon canvas).
fn draw_glyph_centered(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    ch: char,
    scale_of_height: f32,
    bg: [u8; 4],
    fg: [u8; 4],
) {
    let Ok(font) = FontRef::try_from_slice(egui_phosphor::Variant::Regular.font_bytes()) else {
        return;
    };
    let glyph_id = font.glyph_id(ch);
    let scale = height as f32 * scale_of_height;

    // `outline_glyph` positions the outline relative to wherever the
    // glyph's origin was placed; probe once at the origin, then re-outline
    // at the position that centers it.
    //
    // Centered *optically*, on the ink's center of mass, not on its
    // bounding box: an asymmetric glyph like the paper plane has its long
    // thin tips at the top-right and bottom, so box-centering leaves its
    // visual weight sitting off to one side.
    let Some(probe) = font.outline_glyph(glyph_id.with_scale_and_position(scale, point(0.0, 0.0)))
    else {
        return;
    };
    let natural = probe.px_bounds();
    let (mut sum, mut sx, mut sy) = (0.0f32, 0.0f32, 0.0f32);
    probe.draw(|x, y, coverage| {
        sum += coverage;
        sx += coverage * (x as f32 + 0.5);
        sy += coverage * (y as f32 + 0.5);
    });
    let (cx, cy) = if sum > 0.0 {
        (natural.min.x + sx / sum, natural.min.y + sy / sum)
    } else {
        (
            natural.min.x + natural.width() / 2.0,
            natural.min.y + natural.height() / 2.0,
        )
    };
    let pos_x = width as f32 / 2.0 - cx;
    let pos_y = height as f32 / 2.0 - cy;

    let Some(outline) =
        font.outline_glyph(glyph_id.with_scale_and_position(scale, point(pos_x, pos_y)))
    else {
        return;
    };
    let bounds = outline.px_bounds();

    outline.draw(|x, y, coverage| {
        let px = bounds.min.x as i32 + x as i32;
        let py = bounds.min.y as i32 + y as i32;
        if px < 0 || py < 0 || px as u32 >= width || py as u32 >= height {
            return;
        }
        let idx = ((py as u32 * width + px as u32) * 4) as usize;
        for c in 0..3 {
            let blended = bg[c] as f32 + (fg[c] as f32 - bg[c] as f32) * coverage;
            rgba[idx + c] = blended.clamp(0.0, 255.0) as u8;
        }
        rgba[idx + 3] = 255;
    });
}
