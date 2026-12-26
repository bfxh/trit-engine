//! Pixel-wise effect application: color adjust, hue rotate, vignette, grain and blur.
//!
//! Split out of `effects.rs` in round 107; same code, own module.

use super::*;

pub(super) fn clamp_or(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

pub(super) fn to_u8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8
}

pub(super) fn luminance(rgb: [f32; 3]) -> f32 {
    rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722
}

pub(super) fn apply_pixelwise(pixel: &mut [f32; 4], effect: EffectKind) {
    let mut rgb = [pixel[0], pixel[1], pixel[2]];
    match effect {
        EffectKind::Brightness { amount } => {
            rgb[0] += amount;
            rgb[1] += amount;
            rgb[2] += amount;
        }
        EffectKind::Contrast { amount } => {
            for channel in &mut rgb {
                *channel = (*channel - 0.5) * amount + 0.5;
            }
        }
        EffectKind::Saturation { amount } => {
            let lum = luminance(rgb);
            for channel in &mut rgb {
                *channel = lum + (*channel - lum) * amount;
            }
        }
        EffectKind::HueShift { degrees } => {
            rgb = hue_rotate(rgb, degrees);
        }
        EffectKind::Tint { hue_deg, strength } => {
            let color = hsv_to_rgb(hue_deg.rem_euclid(360.0), 0.65, 1.0);
            let lum = luminance(rgb).clamp(0.0, 1.0);
            for channel in 0..3 {
                let target = color[channel] * (0.25 + 0.75 * lum);
                rgb[channel] = rgb[channel] * (1.0 - strength) + target * strength;
            }
        }
        EffectKind::Blur { .. } | EffectKind::Vignette { .. } | EffectKind::Grain { .. } => {}
    }
    pixel[0] = rgb[0].clamp(0.0, 1.0);
    pixel[1] = rgb[1].clamp(0.0, 1.0);
    pixel[2] = rgb[2].clamp(0.0, 1.0);
}

pub(super) fn hue_rotate(rgb: [f32; 3], degrees: f32) -> [f32; 3] {
    let radians = degrees.to_radians();
    let (sin, cos) = radians.sin_cos();
    let matrix = [
        [
            0.213 + cos * 0.787 - sin * 0.213,
            0.715 - cos * 0.715 - sin * 0.715,
            0.072 - cos * 0.072 + sin * 0.928,
        ],
        [
            0.213 - cos * 0.213 + sin * 0.143,
            0.715 + cos * 0.285 + sin * 0.140,
            0.072 - cos * 0.072 - sin * 0.283,
        ],
        [
            0.213 - cos * 0.213 - sin * 0.787,
            0.715 - cos * 0.715 + sin * 0.715,
            0.072 + cos * 0.928 + sin * 0.072,
        ],
    ];
    [
        matrix[0][0] * rgb[0] + matrix[0][1] * rgb[1] + matrix[0][2] * rgb[2],
        matrix[1][0] * rgb[0] + matrix[1][1] * rgb[1] + matrix[1][2] * rgb[2],
        matrix[2][0] * rgb[0] + matrix[2][1] * rgb[1] + matrix[2][2] * rgb[2],
    ]
}

pub(super) fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> [f32; 3] {
    let h = (hue / 60.0).rem_euclid(6.0);
    let c = value * saturation;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = value - c;
    [r + m, g + m, b + m]
}

pub(super) fn apply_vignette(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    strength: f32,
    radius: f32,
) {
    if strength <= 0.0 {
        return;
    }
    let wf = width.max(1) as f32;
    let hf = height.max(1) as f32;
    let diagonal = (2.0_f32).sqrt();
    for y in 0..height {
        let dy = ((y as f32 + 0.5) / hf * 2.0 - 1.0) / diagonal;
        for x in 0..width {
            let dx = ((x as f32 + 0.5) / wf * 2.0 - 1.0) / diagonal;
            let distance = (dx * dx + dy * dy).sqrt();
            let factor = smoothstep(radius, 1.05, distance) * strength;
            let keep = 1.0 - factor;
            let pixel = &mut pixels[y * width + x];
            pixel[0] = (pixel[0] * keep).clamp(0.0, 1.0);
            pixel[1] = (pixel[1] * keep).clamp(0.0, 1.0);
            pixel[2] = (pixel[2] * keep).clamp(0.0, 1.0);
        }
    }
}

pub(super) fn apply_grain(pixels: &mut [[f32; 4]], width: usize, amount: f32) {
    if amount <= 0.0 {
        return;
    }
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let x = (index % width.max(1)) as u32;
        let y = (index / width.max(1)) as u32;
        let delta = (hash2(x, y) - 0.5) * 2.0 * amount;
        pixel[0] = (pixel[0] + delta).clamp(0.0, 1.0);
        pixel[1] = (pixel[1] + delta).clamp(0.0, 1.0);
        pixel[2] = (pixel[2] + delta).clamp(0.0, 1.0);
    }
}

pub(super) fn hash2(x: u32, y: u32) -> f32 {
    let mut h = x
        .wrapping_mul(374_761_393)
        .wrapping_add(y.wrapping_mul(668_265_263))
        .wrapping_add(0x9e37_79b9);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    f32::from((h & 0xffff) as u16) / 65535.0
}

pub(super) fn blur_rgb(pixels: &mut [[f32; 4]], width: usize, height: usize, radius_px: f32) {
    if radius_px < 0.5 || width == 0 || height == 0 {
        return;
    }
    let box_radius = ((radius_px * 0.6).round() as usize).max(1);
    let mut scratch = vec![[0.0f32; 4]; pixels.len()];
    for _ in 0..3 {
        // Horizontal pass: pixels -> scratch.
        let window = (2 * box_radius + 1) as f32;
        for y in 0..height {
            let row = y * width;
            let mut sum = [0.0f32; 3];
            for offset in 0..=2 * box_radius {
                let sx = offset.saturating_sub(box_radius).min(width - 1);
                let p = pixels[row + sx];
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
            }
            for x in 0..width {
                let source = pixels[row + x];
                scratch[row + x] = [
                    (sum[0] / window).clamp(0.0, 1.0),
                    (sum[1] / window).clamp(0.0, 1.0),
                    (sum[2] / window).clamp(0.0, 1.0),
                    source[3],
                ];
                let remove_x = x.saturating_sub(box_radius).min(width - 1);
                let add_x = (x + box_radius + 1).min(width - 1);
                let remove = pixels[row + if x < box_radius { 0 } else { remove_x }];
                let add = pixels[row + add_x];
                sum[0] += add[0] - remove[0];
                sum[1] += add[1] - remove[1];
                sum[2] += add[2] - remove[2];
            }
        }
        // Vertical pass: scratch -> pixels.
        for x in 0..width {
            let mut sum = [0.0f32; 3];
            for offset in 0..=2 * box_radius {
                let sy = offset.saturating_sub(box_radius).min(height - 1);
                let p = scratch[sy * width + x];
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
            }
            for y in 0..height {
                let source = scratch[y * width + x];
                pixels[y * width + x] = [
                    (sum[0] / window).clamp(0.0, 1.0),
                    (sum[1] / window).clamp(0.0, 1.0),
                    (sum[2] / window).clamp(0.0, 1.0),
                    source[3],
                ];
                let remove_y = if y < box_radius {
                    0
                } else {
                    (y - box_radius).min(height - 1)
                };
                let add_y = (y + box_radius + 1).min(height - 1);
                let remove = scratch[remove_y * width + x];
                let add = scratch[add_y * width + x];
                sum[0] += add[0] - remove[0];
                sum[1] += add[1] - remove[1];
                sum[2] += add[2] - remove[2];
            }
        }
    }
}

pub(super) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() <= 1.0e-6 {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
