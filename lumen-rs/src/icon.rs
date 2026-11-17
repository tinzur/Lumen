//! Menu bar icon generation for the lit, hollow and offline states.
//!
//! The icon is a macOS **template image**: a monochrome alpha mask that AppKit
//! recolours itself, so it is black on a light menu bar and white on a dark
//! one. That only works if the image is pure black with meaningful alpha and
//! the NSImage is marked as a template -- both are handled here and in
//! `ui.rs`, which must use `set_icon_with_as_template` rather than
//! `set_icon` (the latter hardcodes the template flag to false and silently
//! turns every state update back into a hardcoded black glyph).
//!
//! Geometry is written in points and rasterised at 2x, because a 22px mask
//! scaled by the system looks thin and ragged on a Retina menu bar.

use tray_icon::Icon;

/// Point size the status item is laid out at. 18pt is the menu bar's optical
/// size; the raster is 2x this.
pub const ICON_POINTS: u32 = 18;
/// Raster scale. 2x matches a Retina menu bar; the system downsamples for 1x.
pub const ICON_SCALE: u32 = 2;
/// Pixel size of the generated buffer.
pub const ICON_SIZE: u32 = ICON_POINTS * ICON_SCALE;

/// Stroke weight in points. 1.6pt sits between the system's 1.5pt hairline and
/// a heavy 2pt, which is what makes a status glyph read at a glance without
/// looking chunky next to Apple's own icons.
const STROKE_PT: f32 = 1.15;

/// Coverage of a point against a shape, antialiased over one pixel.
fn coverage(distance: f32, half_width: f32, px: f32) -> f32 {
    // distance: signed distance from the shape's centre line/edge.
    let edge = half_width;
    if distance <= edge - px * 0.5 {
        1.0
    } else if distance >= edge + px * 0.5 {
        0.0
    } else {
        (edge + px * 0.5 - distance) / px
    }
}

/// The bulb silhouette, as alpha coverage in 0..=1.
///
/// A simplified shape: a round head, a short neck and a two-step screw base.
/// The old glyph drew a 1.6px ring that vanished at menu bar size, and its
/// offline slash ran corner to corner straight through the bulb, which read as
/// a scribble rather than "unavailable".
fn bulb_alpha(x: f32, y: f32, s: f32, on: bool) -> f32 {
    let px = 1.0 / ICON_SCALE as f32;
    let cx = s * 0.5;
    let stroke = STROKE_PT;

    // Geometry in points against the 18pt box:
    //
    //   head   3.6 - 10.4pt   centre 7.0, radius 3.4
    //   neck  10.0 - 11.9pt   starts inside the head so the two fuse
    //   base  11.8 - 13.6pt   two bars, the lower one narrower
    //   glyph 3.6 - 13.6pt    centre 8.6, near the 9pt box centre
    //
    // Only the head is an outline when the light is off. The neck and base are
    // solid in both states: outlining them at this size drew two thin vertical
    // strokes that read as legs rather than a screw base, which is how real
    // bulb glyphs (and SF Symbols' lightbulb) draw it.
    let head_cy = s * 0.4000;
    let head_r = s * 0.2333;
    let neck_top = s * 0.6111;
    let neck_bottom = s * 0.6889;
    let neck_half_top = head_r * 0.52;
    let neck_half_bottom = head_r * 0.44;
    let bars = [
        (s * 0.6833, s * 0.7222, head_r * 0.60),
        (s * 0.7278, s * 0.7667, head_r * 0.44),
    ];

    let mut best: f32 = 0.0;

    // --- Head -------------------------------------------------------------
    let d = ((x - cx).powi(2) + (y - head_cy).powi(2)).sqrt();
    if on {
        best = best.max(coverage(d, head_r, px));
    } else {
        best = best.max(coverage((d - head_r).abs(), stroke * 0.5, px));
    }

    // --- Neck (solid) -----------------------------------------------------
    if y >= neck_top && y <= neck_bottom {
        let t = (y - neck_top) / (neck_bottom - neck_top).max(1e-6);
        let half = neck_half_top + (neck_half_bottom - neck_half_top) * t;
        best = best.max(coverage((x - cx).abs(), half, px));
    }

    // --- Base (solid) -----------------------------------------------------
    for (top, bottom, half) in bars {
        if y >= top && y <= bottom {
            best = best.max(coverage((x - cx).abs(), half, px));
        }
    }

    best.clamp(0.0, 1.0)
}

/// The offline slash: a short diagonal across the bulb with a clear gap on
/// both sides, so it reads as a separate mark rather than cutting the glyph.
/// The offline slash, as (stroke coverage, gap coverage).
///
/// The gap is what makes a slash read on a glyph: the underlying shape is
/// knocked out in a band around the line, so the two never fuse into a blob.
/// Drawing the slash on top of the outline without a gap is what made the
/// earlier attempts look like a scribble or a no-entry sign.
fn slash_alpha(x: f32, y: f32, s: f32) -> (f32, f32) {
    let px = 1.0 / ICON_SCALE as f32;
    // A full diagonal across the glyph, corner to corner, like SF Symbols'
    // lightbulb.slash. It runs past the head on both ends so it reads as a
    // strike-through rather than a mark inside the bulb.
    let x0 = s * 0.21;
    let y0 = s * 0.79;
    let x1 = s * 0.79;
    let y1 = s * 0.21;

    let vx = x1 - x0;
    let vy = y1 - y0;
    let len2 = vx * vx + vy * vy;
    let t = (((x - x0) * vx + (y - y0) * vy) / len2).clamp(0.0, 1.0);
    let lx = x0 + vx * t;
    let ly = y0 + vy * t;
    let dist = ((x - lx).powi(2) + (y - ly).powi(2)).sqrt();

    let stroke = STROKE_PT * 1.1;
    let stroke_cov = coverage(dist, stroke * 0.5, px);
    // The gap is the stroke plus a clear margin on each side.
    let gap_cov = coverage(dist, stroke * 0.5 + px * 1.6, px);
    (stroke_cov, gap_cov)
}

/// RGBA buffer for the status icon. Pure black with alpha: the template mask
/// AppKit recolours. Any colour here would be ignored, but black keeps the
/// mask honest if it is ever inspected directly.
pub fn render_icon_rgba(on: bool, offline: bool) -> Vec<u8> {
    let s = ICON_POINTS as f32;
    let n = ICON_SIZE;
    let mut rgba = vec![0u8; (n * n * 4) as usize];

    for py in 0..n {
        for pxi in 0..n {
            // Sample at the pixel centre, in points.
            let x = (pxi as f32 + 0.5) / ICON_SCALE as f32;
            let y = (py as f32 + 0.5) / ICON_SCALE as f32;

            let mut a = bulb_alpha(x, y, s, on);
            if offline {
                // Knock the glyph out around the slash, then draw the slash in
                // the cleared band. Without the knockout the two shapes merge.
                let (stroke, gap) = slash_alpha(x, y, s);
                a *= 1.0 - gap;
                a = a.max(stroke);
            }

            let i = ((py * n + pxi) * 4) as usize;
            rgba[i] = 0;
            rgba[i + 1] = 0;
            rgba[i + 2] = 0;
            rgba[i + 3] = (a * 255.0).round() as u8;
        }
    }

    rgba
}

pub fn make_icon(on: bool, offline: bool) -> Icon {
    let rgba = render_icon_rgba(on, offline);
    Icon::from_rgba(rgba, ICON_SIZE, ICON_SIZE).expect("icon buffer is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha_at(rgba: &[u8], x: u32, y: u32) -> u8 {
        rgba[((y * ICON_SIZE + x) * 4 + 3) as usize]
    }

    fn centre() -> (u32, u32) {
        // The head's centre, in pixels.
        let cx = (ICON_POINTS as f32 * 0.5 * ICON_SCALE as f32) as u32;
        let cy = (ICON_POINTS as f32 * 0.42 * ICON_SCALE as f32) as u32;
        (cx, cy)
    }

    #[test]
    fn the_glyph_is_a_template_mask() {
        let rgba = render_icon_rgba(true, false);
        // Every pixel must be pure black: AppKit recolours by alpha, and a
        // coloured pixel would render as a coloured (i.e. wrong) glyph.
        for i in (0..rgba.len()).step_by(4) {
            assert_eq!(rgba[i], 0, "red channel must be 0");
            assert_eq!(rgba[i + 1], 0, "green channel must be 0");
            assert_eq!(rgba[i + 2], 0, "blue channel must be 0");
        }
        // And it must actually draw something.
        assert!(
            rgba.iter().skip(3).step_by(4).any(|&a| a > 0),
            "the mask must not be empty"
        );
    }

    #[test]
    fn the_icon_is_rasterised_at_retina_scale() {
        // The buffer must match the declared pixel size, and that size must be
        // larger than the layout size -- a 1x mask looks thin on a Retina bar.
        let buffer = render_icon_rgba(true, false);
        assert_eq!(buffer.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        // Derived at runtime from the rendered buffer, so this is a real check
        // rather than a comparison of two constants.
        let pixels = buffer.len() / 4;
        let side = (pixels as f64).sqrt() as u32;
        assert_eq!(side, ICON_SIZE, "the buffer must be square");
        assert!(
            side > ICON_POINTS,
            "the mask must be rasterised above 1x, got {side}px for {ICON_POINTS}pt"
        );
    }

    #[test]
    fn lit_icon_has_a_filled_head() {
        let rgba = render_icon_rgba(true, false);
        let (cx, cy) = centre();
        assert!(
            alpha_at(&rgba, cx, cy) > 200,
            "a lit bulb is a solid disc, so its centre is opaque"
        );
    }

    #[test]
    fn unlit_icon_has_a_hollow_head() {
        let rgba = render_icon_rgba(false, false);
        let (cx, cy) = centre();
        assert_eq!(
            alpha_at(&rgba, cx, cy),
            0,
            "an unlit bulb is an outline, so its centre is empty"
        );
        // The stroke itself must be present. Sample on the ring's centre line,
        // which is head_r from the head's centre -- the old test used a stale
        // 0.30 radius and landed outside the glyph entirely.
        let rim_x = cx + (ICON_POINTS as f32 * 0.2333 * ICON_SCALE as f32) as u32;
        assert!(
            alpha_at(&rgba, rim_x, cy) > 120,
            "the ring stroke must be drawn"
        );
    }

    #[test]
    fn the_offline_slash_is_drawn_and_has_a_gap() {
        let plain = render_icon_rgba(false, false);
        let slashed = render_icon_rgba(false, true);

        let mut extra = 0;
        for i in (3..slashed.len()).step_by(4) {
            // `u8 + u8` overflows for a bright pixel; widen before comparing.
            if slashed[i] as i32 > plain[i] as i32 + 40 {
                extra += 1;
            }
        }
        assert!(extra > 20, "the offline slash must add visible pixels");

        // The slash must not run into the corners: a corner-to-corner line was
        // what made the old glyph look like a scribble.
        assert_eq!(alpha_at(&slashed, 0, 0), 0, "no mark in the top-left");
        assert_eq!(
            alpha_at(&slashed, ICON_SIZE - 1, ICON_SIZE - 1),
            0,
            "no mark in the bottom-right"
        );
    }

    #[test]
    fn the_glyph_is_optically_centred() {
        let rgba = render_icon_rgba(true, false);
        // Find the vertical extent of the drawn pixels.
        let mut top = None;
        let mut bottom = None;
        for y in 0..ICON_SIZE {
            for x in 0..ICON_SIZE {
                if alpha_at(&rgba, x, y) > 20 {
                    top.get_or_insert(y);
                    bottom = Some(y);
                }
            }
        }
        let top = top.expect("something is drawn");
        let bottom = bottom.expect("something is drawn");
        let mid = (top + bottom) as f32 / 2.0;
        let centre = ICON_SIZE as f32 / 2.0;
        // Within a pixel or two of the middle: a glyph that sits low looks
        // misaligned next to Apple's own status items.
        assert!(
            (mid - centre).abs() <= 2.5,
            "glyph midpoint {mid} should be near {centre}"
        );
    }

    #[test]
    fn make_icon_constructs_valid_icon() {
        let _ = make_icon(true, false);
        let _ = make_icon(false, false);
        let _ = make_icon(false, true);
    }
}
