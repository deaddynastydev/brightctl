//! Procedural 32×32 RGBA icon: an amber sun (disc + 8 rays) on transparency.
//!
//! Used both for the tray icon and the window icon, so no asset files are
//! needed and the look matches the GUI accent color.

/// Icon edge length in pixels.
pub const ICON_SIZE: usize = 32;

/// Amber accent, matching the GUI theme (`#ffb74d`).
const R: u8 = 0xff;
const G: u8 = 0xb7;
const B: u8 = 0x4d;

/// Build a `size`×`size` RGBA buffer (row-major, non-premultiplied) with an
/// anti-aliased amber sun on a transparent background.
pub fn sun_icon_buffer(size: usize) -> Vec<u8> {
    let mut rgba = vec![0u8; size * size * 4];
    if size == 0 {
        return rgba;
    }
    let center = (size as f32 - 1.0) / 2.0;
    let disc_r = size as f32 * 0.23;
    let ray_inner = size as f32 * 0.32;
    let ray_outer = size as f32 * 0.44;
    let ray_half = size as f32 * 0.045;

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dx = px - center;
            let dy = py - center;
            let dist = (dx * dx + dy * dy).sqrt();

            // Disc coverage with a soft 1px edge.
            let mut coverage = (disc_r + 0.5 - dist).clamp(0.0, 1.0);

            // 8 ray segments; distance-to-segment based coverage.
            for k in 0..8 {
                let angle = k as f32 * std::f32::consts::TAU / 8.0;
                let (sin, cos) = angle.sin_cos();
                let along = dx * cos + dy * sin;
                let across = (dx * -sin + dy * cos).abs();
                let d = if along < ray_inner {
                    ((ray_inner - along).powi(2) + across * across).sqrt()
                } else if along > ray_outer {
                    ((along - ray_outer).powi(2) + across * across).sqrt()
                } else {
                    across
                };
                let ray = (ray_half + 0.5 - d).clamp(0.0, 1.0);
                if ray > coverage {
                    coverage = ray;
                }
            }

            if coverage > 0.0 {
                let idx = (y * size + x) * 4;
                rgba[idx] = R;
                rgba[idx + 1] = G;
                rgba[idx + 2] = B;
                rgba[idx + 3] = (coverage * 255.0).round() as u8;
            }
        }
    }
    rgba
}

/// The 32×32 RGBA buffer used for the tray and the window icon.
pub fn sun_icon_rgba() -> Vec<u8> {
    sun_icon_buffer(ICON_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_buffer_is_32x32_rgba_and_not_blank() {
        let rgba = sun_icon_rgba();
        assert_eq!(rgba.len(), ICON_SIZE * ICON_SIZE * 4);
        assert!(rgba.iter().any(|&b| b != 0), "icon must not be all zeros");
    }

    #[test]
    fn icon_center_is_opaque_amber() {
        let rgba = sun_icon_rgba();
        let c = ICON_SIZE / 2;
        let idx = (c * ICON_SIZE + c) * 4;
        assert_eq!(rgba[idx], R);
        assert_eq!(rgba[idx + 1], G);
        assert_eq!(rgba[idx + 2], B);
        assert_eq!(rgba[idx + 3], 255);
        // Corners stay fully transparent.
        let corner = 0;
        assert_eq!(rgba[corner + 3], 0);
    }

    #[test]
    fn icon_buffer_length_matches_size() {
        for size in [16usize, 48, 64] {
            assert_eq!(sun_icon_buffer(size).len(), size * size * 4);
        }
    }
}
