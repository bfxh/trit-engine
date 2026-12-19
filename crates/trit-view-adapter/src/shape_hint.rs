//! Legacy shape hints carried in [`InstanceView::flags`](lssmj_view::InstanceView).
//!
//! Since `view-api/1`, [`InstanceView::shape`](lssmj_view::InstanceView) is the
//! authoritative shape slot. These helpers remain for backends and producers
//! that still speak `view-api/0`: the engine populates both, and a backend that
//! understands the slot must prefer it. The hint is compact and lossy; the slot
//! is exact. Bits 8..32 of `flags` carry the hint, and bits 0..8 stay available
//! to the backend (bit 0 is the existing "hot" tint in `trit-swrast`).
//!
//! Two kinds share the payload: a capsule carries radius and cylinder
//! half-height at 11 bits each, and a box carries three half extents at 7 bits
//! each. Box dimensions are 20 mm units up to 2540 mm; when any axis is larger,
//! one coarse bit switches all three to 40 mm units up to 5080 mm. A third kind
//! carries very large boxes at 100 mm units up to 12 700 mm, so floors and long
//! walls can still be drawn at their real size. Anything beyond that gets no
//! hint and keeps the backend's fallback, just as an oversize capsule does.
//!
//! A backend that does not understand the hint ignores it. Dimensions are
//! millimetres, 11 bits each, so the hint covers capsules up to 2047 mm radius
//! and 2047 mm half-height. Larger capsules deliberately get no hint: the
//! envelope in `transform_m` is still valid, and a renderer can fall back to a
//! box instead of drawing a smaller lie.

/// First bit of the reserved payload. Bits below this are backend flags.
pub const FLAG_SHIFT: u32 = 8;
/// Two bits for the shape kind. Zero means "no hint".
pub const KIND_MASK: u32 = 0b11 << FLAG_SHIFT;
/// A vertical capsule: radius then cylinder half-height.
pub const KIND_CAPSULE: u32 = 1 << FLAG_SHIFT;
/// An axis-aligned box: three half extents in [`BOX_UNIT_MM`] units.
pub const KIND_BOX: u32 = 2 << FLAG_SHIFT;
/// A large axis-aligned box: three half extents in [`BOX_LARGE_UNIT_MM`] units.
pub const KIND_BOX_LARGE: u32 = 3 << FLAG_SHIFT;
/// Bits per dimension.
pub const DIM_BITS: u32 = 11;
pub const DIM_MASK: u32 = (1 << DIM_BITS) - 1;
pub const MAX_DIM_MM: u32 = DIM_MASK;
/// Bits per box half extent. The 22-bit payload leaves one spare bit.
pub const BOX_DIM_BITS: u32 = 7;
pub const BOX_DIM_MASK: u32 = (1 << BOX_DIM_BITS) - 1;
/// Fine quantisation of a box half extent, millimetres.
pub const BOX_UNIT_MM: u32 = 20;
pub const BOX_MAX_DIM_MM: u32 = BOX_DIM_MASK * BOX_UNIT_MM;
/// Coarse quantisation, used when any axis exceeds [`BOX_MAX_DIM_MM`].
pub const BOX_COARSE_UNIT_MM: u32 = 40;
pub const BOX_COARSE_MAX_DIM_MM: u32 = BOX_DIM_MASK * BOX_COARSE_UNIT_MM;
/// Very large box quantisation, used beyond [`BOX_COARSE_MAX_DIM_MM`].
pub const BOX_LARGE_UNIT_MM: u32 = 100;
pub const BOX_LARGE_MAX_DIM_MM: u32 = BOX_DIM_MASK * BOX_LARGE_UNIT_MM;
/// The spare 22nd payload bit: all three axes use [`BOX_COARSE_UNIT_MM`].
pub const BOX_COARSE_BIT: u32 = 1 << 31;

/// First bit of the optional uniform model-scale hint carried in
/// [`InstanceSpec::flags`](crate::InstanceSpec::flags). Bits 1..=7 (7 bits)
/// store a logarithmic scale code; bit 0 stays free for backend flags and bits
/// 8..32 keep the legacy shape hint. Code `0` means "no hint" (scale 1.0), so
/// legacy instances with `flags = 0` render models unscaled.
pub const MODEL_SCALE_SHIFT: u32 = 1;
/// Mask covering the 7 model-scale hint bits.
pub const MODEL_SCALE_MASK: u32 = 0x7f << MODEL_SCALE_SHIFT;
const MODEL_SCALE_MIN_EXP: f32 = -4.0;
const MODEL_SCALE_MAX_EXP: f32 = 4.0;
const MODEL_SCALE_STEPS: f32 = 126.0;

/// Encodes a uniform model scale into the low flag bits (bit 1..=7).
///
/// The code is `0` when `scale == 1.0` so existing consumers see no hint;
/// otherwise `log2(scale)` is mapped linearly onto `-4..=4` (scale
/// `0.0625..=16`) with 126 steps. Non-finite/out-of-range scales are clamped.
pub fn model_scale_code(scale: f32) -> u32 {
    if !scale.is_finite() || (scale - 1.0).abs() < 1.0e-4 {
        return 0;
    }
    let log2 = scale
        .max(1.0e-6)
        .log2()
        .clamp(MODEL_SCALE_MIN_EXP, MODEL_SCALE_MAX_EXP);
    let step = ((log2 - MODEL_SCALE_MIN_EXP) / (MODEL_SCALE_MAX_EXP - MODEL_SCALE_MIN_EXP)
        * MODEL_SCALE_STEPS)
        .round() as u32;
    (step + 1).min(127)
}

/// Returns `flags` with the uniform model-scale hint bits replaced.
///
/// Backend flags in bit 0 and the legacy shape hint in bits 8..32 survive.
pub fn with_model_scale(flags: u32, scale: f32) -> u32 {
    (flags & !MODEL_SCALE_MASK)
        | ((model_scale_code(scale) << MODEL_SCALE_SHIFT) & MODEL_SCALE_MASK)
}

/// Decodes the uniform model scale hint from `flags`; absent/invalid code is
/// identity (`1.0`).
pub fn model_scale(flags: u32) -> f32 {
    let code = (flags & MODEL_SCALE_MASK) >> MODEL_SCALE_SHIFT;
    if code == 0 {
        return 1.0;
    }
    let log2 = MODEL_SCALE_MIN_EXP
        + (code - 1) as f32 * (MODEL_SCALE_MAX_EXP - MODEL_SCALE_MIN_EXP) / MODEL_SCALE_STEPS;
    2.0_f32.powf(log2)
}

/// Encode a capsule into the reserved flag bits.
///
/// `radius_mm` and `half_height_mm` are the same values as `Capsule`: the
/// half-height is the cylinder segment, not the total half-height including the
/// caps. Returns `None` when either value is zero/too large, so the caller can
/// leave the instance as an unhinted (box-drawn) envelope.
pub fn capsule(radius_mm: u32, half_height_mm: u32) -> Option<u32> {
    if radius_mm == 0 || radius_mm > MAX_DIM_MM || half_height_mm > MAX_DIM_MM {
        return None;
    }
    Some(
        KIND_CAPSULE
            | (radius_mm << (FLAG_SHIFT + 2))
            | (half_height_mm << (FLAG_SHIFT + 2 + DIM_BITS)),
    )
}

/// Add a capsule hint to existing backend flags without touching bits 0..8.
pub fn with_capsule(flags: u32, radius_mm: u32, half_height_mm: u32) -> u32 {
    match capsule(radius_mm, half_height_mm) {
        Some(hint) => (flags & 0xff) | hint,
        None => flags & 0xff,
    }
}

/// Encode an axis-aligned box into the reserved flag bits.
///
/// Each half extent is rounded to the nearest [`BOX_UNIT_MM`] and must land in
/// `1..=BOX_DIM_MASK`. Returns `None` for a zero or oversize axis, so a backend
/// that only knows the fallback draws its own box rather than a smaller lie.
pub fn box_hint(half_mm: [u32; 3]) -> Option<u32> {
    let largest = *half_mm.iter().max()?;
    let (kind, unit, limit) = if largest <= BOX_MAX_DIM_MM {
        (KIND_BOX, BOX_UNIT_MM, BOX_MAX_DIM_MM)
    } else if largest <= BOX_COARSE_MAX_DIM_MM {
        (KIND_BOX, BOX_COARSE_UNIT_MM, BOX_COARSE_MAX_DIM_MM)
    } else {
        (KIND_BOX_LARGE, BOX_LARGE_UNIT_MM, BOX_LARGE_MAX_DIM_MM)
    };
    let mut quantised = [0u32; 3];
    for (axis, half) in half_mm.into_iter().enumerate() {
        if half == 0 || half > limit {
            return None;
        }
        let units = (half + unit / 2) / unit;
        if units == 0 || units > BOX_DIM_MASK {
            return None;
        }
        quantised[axis] = units;
    }
    let coarse = kind == KIND_BOX && largest > BOX_MAX_DIM_MM;
    Some(
        kind | if coarse { BOX_COARSE_BIT } else { 0 }
            | (quantised[0] << (FLAG_SHIFT + 2))
            | (quantised[1] << (FLAG_SHIFT + 2 + BOX_DIM_BITS))
            | (quantised[2] << (FLAG_SHIFT + 2 + 2 * BOX_DIM_BITS)),
    )
}

/// Add a box hint to existing backend flags without touching bits 0..8.
pub fn with_box(flags: u32, half_mm: [i64; 3]) -> u32 {
    let dims = [
        u32::try_from(half_mm[0]).unwrap_or(u32::MAX),
        u32::try_from(half_mm[1]).unwrap_or(u32::MAX),
        u32::try_from(half_mm[2]).unwrap_or(u32::MAX),
    ];
    match box_hint(dims) {
        Some(hint) => (flags & 0xff) | hint,
        None => flags & 0xff,
    }
}

/// Read a box hint, if this instance carries one.
pub fn decode_box(flags: u32) -> Option<[u32; 3]> {
    let kind = flags & KIND_MASK;
    if kind != KIND_BOX && kind != KIND_BOX_LARGE {
        return None;
    }
    let unit = if kind == KIND_BOX_LARGE {
        BOX_LARGE_UNIT_MM
    } else if flags & BOX_COARSE_BIT != 0 {
        BOX_COARSE_UNIT_MM
    } else {
        BOX_UNIT_MM
    };
    let mut dims = [0u32; 3];
    for (axis, slot) in dims.iter_mut().enumerate() {
        let units = (flags >> (FLAG_SHIFT + 2 + axis as u32 * BOX_DIM_BITS)) & BOX_DIM_MASK;
        if units == 0 {
            return None;
        }
        *slot = units * unit;
    }
    Some(dims)
}

/// Read a capsule hint, if this instance carries one.
pub fn decode_capsule(flags: u32) -> Option<(u32, u32)> {
    if flags & KIND_MASK != KIND_CAPSULE {
        return None;
    }
    let radius = (flags >> (FLAG_SHIFT + 2)) & DIM_MASK;
    let half_height = (flags >> (FLAG_SHIFT + 2 + DIM_BITS)) & DIM_MASK;
    if radius == 0 {
        None
    } else {
        Some((radius, half_height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capsule_round_trips_through_flags() {
        let flags = with_capsule(0b1010_0101, 150, 300);
        assert_eq!(flags & 0xff, 0b1010_0101, "backend flags survive");
        assert_eq!(decode_capsule(flags), Some((150, 300)));
    }

    #[test]
    fn an_oversize_capsule_is_not_squeezed_into_the_hint() {
        assert_eq!(capsule(0, 300), None);
        assert_eq!(capsule(MAX_DIM_MM + 1, 300), None);
        assert_eq!(capsule(150, MAX_DIM_MM + 1), None);
        assert_eq!(decode_capsule(with_capsule(0, MAX_DIM_MM + 1, 300)), None);
    }

    #[test]
    fn a_box_hint_is_absent_not_a_zero_capsule() {
        assert_eq!(decode_capsule(0), None);
        assert_eq!(decode_capsule(KIND_CAPSULE), None, "radius zero is invalid");
    }

    #[test]
    fn a_box_round_trips_at_twenty_millimetres() {
        let flags = with_box(0b1010_0101, [500, 20, 1_000]);
        assert_eq!(flags & 0xff, 0b1010_0101, "backend flags survive");
        assert_eq!(decode_box(flags), Some([500, 20, 1_000]));
        assert_eq!(decode_capsule(flags), None, "the kinds do not alias");
    }

    #[test]
    fn a_box_outside_the_hint_range_is_not_squeezed() {
        assert_eq!(box_hint([0, 500, 500]), None);
        assert_eq!(box_hint([500, BOX_LARGE_MAX_DIM_MM + 1, 500]), None);
        assert_eq!(box_hint([BOX_LARGE_MAX_DIM_MM + 1, 500, 500]), None);
        assert_eq!(decode_box(with_box(0, [500, 20_000, 500])), None);
        assert_eq!(with_box(0, [-1, 500, 500]), 0);
    }

    #[test]
    fn a_box_rounds_to_the_nearest_twenty_millimetres() {
        assert_eq!(
            box_hint([10, 11, 29]),
            Some(KIND_BOX | (1 << 10) | (1 << 17) | (1 << 24))
        );
        assert_eq!(
            decode_box(box_hint([10, 11, 29]).unwrap()),
            Some([20, 20, 20])
        );
        assert_eq!(box_hint([9, 500, 500]), None, "a sub-unit axis has no hint");
        assert_eq!(
            decode_box(box_hint([2_530, 500, 500]).unwrap()),
            Some([2_540, 500, 500])
        );
    }

    #[test]
    fn a_large_box_switches_all_axes_to_forty_millimetres() {
        let flags = box_hint([5_000, 100, 5_000]).expect("within coarse range");
        assert_ne!(flags & BOX_COARSE_BIT, 0);
        assert_eq!(decode_box(flags), Some([5_000, 120, 5_000]));
    }

    #[test]
    fn a_floor_beyond_five_metres_uses_the_hundred_millimetre_kind() {
        let flags = box_hint([10_000, 250, 10_000]).expect("within large range");
        assert_eq!(flags & KIND_MASK, KIND_BOX_LARGE);
        assert_eq!(decode_box(flags), Some([10_000, 300, 10_000]));
        assert_eq!(
            decode_box(box_hint([12_700, 100, 12_700]).unwrap()),
            Some([12_700, 100, 12_700])
        );
    }

    #[test]
    fn model_scale_hint_round_trips_and_preserves_other_flags() {
        assert_eq!(model_scale(0), 1.0);
        assert_eq!(model_scale_code(1.0), 0);
        let flags = with_box(0b0000_0001, [500, 500, 500]);
        assert_eq!(model_scale(flags), 1.0);
        for scale in [0.25_f32, 0.5, 0.85, 1.5, 2.0, 4.0] {
            let hinted = with_model_scale(flags, scale);
            assert_eq!(hinted & 1, 0b0000_0001, "bit 0 backend flag survives");
            assert_eq!(decode_box(hinted), Some([500, 500, 500]));
            let decoded = model_scale(hinted);
            let rel = (decoded - scale).abs() / scale;
            assert!(rel < 0.05, "scale {scale} -> {decoded} ({rel})");
        }
        assert_eq!(model_scale(with_model_scale(0, f32::NAN)), 1.0);
        assert!((model_scale(with_model_scale(0, 1e9)) - 16.0).abs() < 0.5);
    }
}
