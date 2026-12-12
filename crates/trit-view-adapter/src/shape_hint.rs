//! Optional shape hints carried in [`InstanceView::flags`](lssmj_view::InstanceView).
//!
//! LSSMJ v0.2's instance view has no shape field. The engine still has to tell a
//! software or debug backend that an instance is a capsule rather than a box,
//! without pretending the view contract owns bodies. These helpers reserve bits
//! 8..32 of `flags` for a compact, lossy hint; bits 0..8 stay available to the
//! backend (bit 0 is the existing "hot" tint in `trit-swrast`).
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
/// The only kind defined today.
pub const KIND_CAPSULE: u32 = 1 << FLAG_SHIFT;
/// Bits per dimension.
pub const DIM_BITS: u32 = 11;
pub const DIM_MASK: u32 = (1 << DIM_BITS) - 1;
pub const MAX_DIM_MM: u32 = DIM_MASK;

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
}
