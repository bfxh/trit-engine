//! Cached layer compositing, mask rasterization entry and pixel mix helpers.
//!
//! Split out of `layers.rs` in round 107; same code, own module.

use super::*;

pub(super) fn composite_layer_cached(
    canvas: &mut [[f32; 4]],
    canvas_w: u32,
    canvas_h: u32,
    layer: &CompositeLayer,
    cache: &mut CompositeCache,
) -> Result<(), MediaError> {
    let edit_key = layer.edit_digest();
    let edited = if let Some(image) = cache.edited.get(&edit_key) {
        cache.stats.edited_hits += 1;
        image.clone()
    } else {
        cache.stats.edited_misses += 1;
        let image = layer.bake_edits()?;
        if cache.edited.len() >= MAX_EDITED_CACHE {
            cache.edited.clear();
        }
        cache.edited.insert(edit_key, image.clone());
        image
    };
    let mask = layer.mask.clamped();
    let mask_raster = raster_for_mask(&mask, canvas_w, canvas_h, cache);
    let placement = layer.placement.clamped();
    let opacity = layer.opacity.clamp(0.0, 1.0);
    let (lw, lh) = (edited.width.max(1) as f32, edited.height.max(1) as f32);
    let (cwf, chf) = (canvas_w as f32, canvas_h as f32);
    let (target_w, target_h) = match placement.fit {
        LayerFit::Contain => {
            let fit = (cwf / lw).min(chf / lh) * placement.scale;
            (lw * fit, lh * fit)
        }
        LayerFit::Stretch => (cwf * placement.scale, chf * placement.scale),
    };
    let tw = target_w.round().clamp(1.0, 8192.0) as u32;
    let th = target_h.round().clamp(1.0, 8192.0) as u32;
    let scaled = if tw == edited.width && th == edited.height {
        edited
    } else {
        edited.resize_bilinear(tw, th)?
    };
    let offset_x = ((cwf - tw as f32) * 0.5 + placement.offset_x * cwf).round() as i64;
    let offset_y = ((chf - th as f32) * 0.5 + placement.offset_y * chf).round() as i64;
    let start_x = (-offset_x).max(0) as u32;
    let start_y = (-offset_y).max(0) as u32;
    let end_x = (canvas_w as i64 - offset_x).clamp(0, tw as i64) as u32;
    let end_y = (canvas_h as i64 - offset_y).clamp(0, th as i64) as u32;
    for sy in start_y..end_y {
        let cy = offset_y + sy as i64;
        if cy < 0 || cy >= canvas_h as i64 {
            continue;
        }
        let ny = (cy as f32 + 0.5) / chf;
        for sx in start_x..end_x {
            let cx = offset_x + sx as i64;
            if cx < 0 || cx >= canvas_w as i64 {
                continue;
            }
            let source = scaled.pixel(sx, sy);
            let source_alpha = f32::from(source[3]) / 255.0;
            if source_alpha <= 0.0 {
                continue;
            }
            let index = (cy as usize) * (canvas_w as usize) + cx as usize;
            let mask_factor = match mask_raster.as_deref() {
                Some(buffer) => buffer[index],
                None => {
                    let nx = (cx as f32 + 0.5) / cwf;
                    mask.factor_at(nx, ny)
                }
            };
            let alpha = source_alpha * opacity * mask_factor;
            if alpha <= 0.0 {
                continue;
            }
            let source_rgb = [
                f32::from(source[0]) / 255.0,
                f32::from(source[1]) / 255.0,
                f32::from(source[2]) / 255.0,
            ];
            canvas[index] = composite_pixel(canvas[index], source_rgb, alpha, layer.blend);
        }
    }
    Ok(())
}

pub(super) fn raster_for_mask(
    mask: &LayerMask,
    width: u32,
    height: u32,
    cache: &mut CompositeCache,
) -> Option<Vec<f32>> {
    if !mask.needs_raster() {
        return None;
    }
    let mut key = mask.digest();
    mix_u32(&mut key, width);
    mix_u32(&mut key, height);
    if let Some(buffer) = cache.masks.get(&key) {
        cache.stats.mask_hits += 1;
        return Some(buffer.clone());
    }
    cache.stats.mask_misses += 1;
    let buffer = mask.rasterize(width, height);
    if cache.masks.len() >= MAX_MASK_CACHE {
        cache.masks.clear();
    }
    cache.masks.insert(key, buffer.clone());
    Some(buffer)
}

pub(super) fn premultiplied_to_image(
    canvas: &[[f32; 4]],
    width: u32,
    height: u32,
) -> Result<RgbaImage, MediaError> {
    let mut pixels = Vec::with_capacity(canvas.len() * 4);
    for pixel in canvas {
        let alpha = pixel[3].clamp(0.0, 1.0);
        let inv = if alpha > 0.00001 { 1.0 / alpha } else { 0.0 };
        pixels.push(to_u8(pixel[0] * inv));
        pixels.push(to_u8(pixel[1] * inv));
        pixels.push(to_u8(pixel[2] * inv));
        pixels.push(to_u8(alpha));
    }
    RgbaImage::new(width, height, pixels)
}

pub(super) fn composite_pixel(
    backdrop: [f32; 4],
    source_rgb: [f32; 3],
    source_alpha: f32,
    blend: BlendMode,
) -> [f32; 4] {
    let backdrop_alpha = backdrop[3].clamp(0.0, 1.0);
    if source_alpha <= 0.0 {
        return backdrop;
    }
    let backdrop_rgb = if backdrop_alpha > 0.00001 {
        [
            backdrop[0] / backdrop_alpha,
            backdrop[1] / backdrop_alpha,
            backdrop[2] / backdrop_alpha,
        ]
    } else {
        [0.0; 3]
    };
    let blended = blend.blend(backdrop_rgb, source_rgb);
    let mut out = [0.0f32; 4];
    for channel in 0..3 {
        let effective =
            (1.0 - backdrop_alpha) * source_rgb[channel] + backdrop_alpha * blended[channel];
        out[channel] = source_alpha * effective + (1.0 - source_alpha) * backdrop[channel];
    }
    out[3] = source_alpha + backdrop_alpha * (1.0 - source_alpha);
    out
}

pub(super) fn gradient(start: f32, end: f32, t: f32) -> f32 {
    if (end - start).abs() <= 0.0001 {
        if t >= start {
            1.0
        } else {
            0.0
        }
    } else if start < end {
        smoothstep(start, end, t)
    } else {
        1.0 - smoothstep(end, start, t)
    }
}

pub(super) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn blend_tag(mode: BlendMode) -> u32 {
    match mode {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Overlay => 3,
        BlendMode::Darken => 4,
        BlendMode::Lighten => 5,
        BlendMode::Add => 6,
    }
}

pub(super) fn mix_effect(state: &mut u64, kind: crate::effects::EffectKind) {
    use crate::effects::EffectKind;
    let (tag, values): (u32, [f32; 2]) = match kind {
        EffectKind::Brightness { amount } => (0, [amount, 0.0]),
        EffectKind::Contrast { amount } => (1, [amount, 0.0]),
        EffectKind::Saturation { amount } => (2, [amount, 0.0]),
        EffectKind::HueShift { degrees } => (3, [degrees, 0.0]),
        EffectKind::Blur { radius_px } => (4, [radius_px, 0.0]),
        EffectKind::Tint { hue_deg, strength } => (5, [hue_deg, strength]),
        EffectKind::Vignette { strength, radius } => (6, [strength, radius]),
        EffectKind::Grain { amount } => (7, [amount, 0.0]),
    };
    mix_u32(state, tag);
    mix_f32(state, values[0]);
    mix_f32(state, values[1]);
}

pub(super) fn mix_u32(state: &mut u64, value: u32) {
    for byte in value.to_le_bytes() {
        *state ^= u64::from(byte);
        *state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

pub(super) fn mix_f32(state: &mut u64, value: f32) {
    mix_u32(state, value.to_bits());
}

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
