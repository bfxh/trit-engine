//! M0 coordinate math.
//!
//! Authority positions are integer millimetres. Rotations are unit quaternions.
//! Composition rounds rotated translations back to millimetres; callers can
//! detect invalid/overflow states instead of silently losing precision.

use std::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Vec3Mm {
    pub x: i64,
    pub y: i64,
    pub z: i64,
}

impl Vec3Mm {
    pub const ZERO: Self = Self::new(0, 0, 0);

    pub const fn new(x: i64, y: i64, z: i64) -> Self {
        Self { x, y, z }
    }

    pub const fn splat(value: i64) -> Self {
        Self::new(value, value, value)
    }

    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        Some(Self::new(
            self.x.checked_add(rhs.x)?,
            self.y.checked_add(rhs.y)?,
            self.z.checked_add(rhs.z)?,
        ))
    }

    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        Some(Self::new(
            self.x.checked_sub(rhs.x)?,
            self.y.checked_sub(rhs.y)?,
            self.z.checked_sub(rhs.z)?,
        ))
    }

    pub fn max_abs_component(self) -> u64 {
        self.x
            .unsigned_abs()
            .max(self.y.unsigned_abs())
            .max(self.z.unsigned_abs())
    }

    /// Millimetres as `f64`, still in millimetre units.
    pub fn to_f64(self) -> [f64; 3] {
        [self.x as f64, self.y as f64, self.z as f64]
    }

    /// Millimetres as metres.
    pub fn to_meters_f64(self) -> [f64; 3] {
        let [x, y, z] = self.to_f64();
        [x * 1e-3, y * 1e-3, z * 1e-3]
    }

    pub fn from_f64_rounded(value: [f64; 3]) -> Option<Self> {
        Some(Self::new(
            round_to_i64(value[0])?,
            round_to_i64(value[1])?,
            round_to_i64(value[2])?,
        ))
    }
}

impl fmt::Display for Vec3Mm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({},{},{})mm", self.x, self.y, self.z)
    }
}

fn round_to_i64(value: f64) -> Option<i64> {
    if !value.is_finite() {
        return None;
    }
    let rounded = value.round();
    // `i64::MAX as f64` rounds *up* to 2^63, so the range `..=i64::MAX as f64`
    // admits 2^63 itself and `as i64` would silently saturate it to `i64::MAX`.
    // Use the exact half-open interval [-2^63, 2^63) instead.
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if !(-LIMIT..LIMIT).contains(&rounded) {
        return None;
    }
    Some(rounded as i64)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Quat {
    pub const IDENTITY: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    /// Build a rotation from an axis and angle. Invalid input (zero-length or
    /// non-finite axis, non-finite angle) collapses to [`Quat::IDENTITY`] for
    /// ergonomics; call [`Quat::try_from_axis_angle`] when the caller must
    /// reject bad data explicitly.
    pub fn from_axis_angle(axis: [f64; 3], angle: f64) -> Self {
        Self::try_from_axis_angle(axis, angle).unwrap_or(Self::IDENTITY)
    }

    /// Fallible constructor: `None` when the axis has no usable direction or
    /// the angle is not finite.
    pub fn try_from_axis_angle(axis: [f64; 3], angle: f64) -> Option<Self> {
        let [x, y, z] = axis;
        let axis_len_sq = x * x + y * y + z * z;
        if !axis_len_sq.is_finite() || !angle.is_finite() {
            return None;
        }
        let axis_len = axis_len_sq.sqrt();
        // Same threshold the infallible constructor always used: sub-epsilon
        // axes have no usable direction.
        if axis_len <= f64::EPSILON {
            return None;
        }
        let (sin_half, cos_half) = (angle * 0.5).sin_cos();
        let scale = sin_half / axis_len;
        Some(
            Self {
                x: x * scale,
                y: y * scale,
                z: z * scale,
                w: cos_half,
            }
            .normalize(),
        )
    }

    pub fn norm_sq(self) -> f64 {
        self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w
    }

    pub fn normalize(self) -> Self {
        let len_sq = self.norm_sq();
        if !len_sq.is_finite() || len_sq <= f64::EPSILON {
            return Self::IDENTITY;
        }
        let inv = 1.0 / len_sq.sqrt();
        Self {
            x: self.x * inv,
            y: self.y * inv,
            z: self.z * inv,
            w: self.w * inv,
        }
    }

    pub fn conjugate(self) -> Self {
        Self {
            x: -self.x,
            y: -self.y,
            z: -self.z,
            w: self.w,
        }
    }

    pub fn rotate_vec3(self, value: [f64; 3]) -> [f64; 3] {
        let vector = Self {
            x: value[0],
            y: value[1],
            z: value[2],
            w: 0.0,
        };
        let rotated = self * vector * self.conjugate();
        [rotated.x, rotated.y, rotated.z]
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.z.is_finite()
            && self.w.is_finite()
            && self.norm_sq() > f64::EPSILON
    }
}

impl std::ops::Mul for Quat {
    type Output = Self;

    fn mul(self, rhs: Self) -> Self {
        Self {
            x: self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            y: self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            z: self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
            w: self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameTransform {
    pub translation_mm: Vec3Mm,
    pub rotation: Quat,
}

impl FrameTransform {
    pub const IDENTITY: Self = Self {
        translation_mm: Vec3Mm::ZERO,
        rotation: Quat::IDENTITY,
    };

    pub fn new(translation_mm: Vec3Mm, rotation: Quat) -> Self {
        // Keep an invalid rotation invalid so `is_finite`/`compose` can reject
        // it explicitly. Valid rotations are normalized.
        let rotation = if rotation.is_finite() {
            rotation.normalize()
        } else {
            rotation
        };
        Self {
            translation_mm,
            rotation,
        }
    }

    pub fn from_translation(translation_mm: Vec3Mm) -> Self {
        Self::new(translation_mm, Quat::IDENTITY)
    }

    pub fn is_finite(self) -> bool {
        // Integer translations are always finite; only the rotation can carry
        // NaN/Inf from imported data.
        self.rotation.is_finite()
    }

    /// `self ∘ child`: parent transform applied to a child transform.
    ///
    /// The translation of `child` is rotated by `self.rotation`, then rounded
    /// back to millimetres. This is a representation decision, not a world
    /// mutation.
    pub fn compose(self, child: Self) -> Option<Self> {
        if !self.is_finite() || !child.is_finite() {
            return None;
        }

        let rotated_child_translation = self.rotation.rotate_vec3(child.translation_mm.to_f64());
        let translation_mm = Vec3Mm::from_f64_rounded(rotated_child_translation)?
            .checked_add(self.translation_mm)?;
        let rotation = (self.rotation * child.rotation).normalize();

        Some(Self::new(translation_mm, rotation))
    }

    pub fn inverse(self) -> Option<Self> {
        if !self.is_finite() {
            return None;
        }

        let inverse_rotation = self.rotation.conjugate().normalize();
        let rotated_translation = inverse_rotation.rotate_vec3(self.translation_mm.to_f64());
        let translation_mm = Vec3Mm::from_f64_rounded([
            -rotated_translation[0],
            -rotated_translation[1],
            -rotated_translation[2],
        ])?;

        Some(Self::new(translation_mm, inverse_rotation))
    }

    pub fn transform_point(self, point: Vec3Mm) -> Option<Vec3Mm> {
        if !self.is_finite() {
            return None;
        }
        let rotated = self.rotation.rotate_vec3(point.to_f64());
        Vec3Mm::from_f64_rounded(rotated)?.checked_add(self.translation_mm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "expected {b}, got {a}");
    }

    #[test]
    fn vec3_checked_arithmetic_reports_overflow() {
        assert_eq!(
            Vec3Mm::new(1, 2, 3).checked_add(Vec3Mm::new(4, 5, 6)),
            Some(Vec3Mm::new(5, 7, 9))
        );
        assert_eq!(
            Vec3Mm::new(i64::MAX, 0, 0).checked_add(Vec3Mm::new(1, 0, 0)),
            None
        );
    }

    #[test]
    fn vec3_max_abs_component_handles_min() {
        assert_eq!(Vec3Mm::new(i64::MIN, 0, 0).max_abs_component(), 1u64 << 63);
    }

    #[test]
    fn quaternion_rotates_around_z() {
        let q = Quat::from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2);
        let rotated = q.rotate_vec3([1.0, 0.0, 0.0]);
        assert_close(rotated[0], 0.0);
        assert_close(rotated[1], 1.0);
        assert_close(rotated[2], 0.0);
    }

    #[test]
    fn transform_identity_is_neutral() {
        let t = FrameTransform::new(
            Vec3Mm::new(10, 20, 30),
            Quat::from_axis_angle([0.0, 0.0, 1.0], 0.25),
        );
        let composed = FrameTransform::IDENTITY.compose(t).unwrap();
        assert_eq!(composed.translation_mm, t.translation_mm);
        assert_eq!(composed.rotation, t.rotation);
    }

    #[test]
    fn transform_inverse_roundtrips_point() {
        let t = FrameTransform::new(
            Vec3Mm::new(100, -50, 25),
            Quat::from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2),
        );
        let point = Vec3Mm::new(3, 4, 5);
        let world = t.transform_point(point).unwrap();
        let back = t.inverse().unwrap().transform_point(world).unwrap();
        assert_eq!(back, point);
    }

    #[test]
    fn non_finite_transforms_are_rejected() {
        let rotation = Quat {
            x: f64::NAN,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        };
        let transform = FrameTransform::new(Vec3Mm::ZERO, rotation);
        assert!(!transform.is_finite());
        assert_eq!(transform.compose(FrameTransform::IDENTITY), None);
    }

    #[test]
    fn from_f64_rounded_rejects_two_to_the_sixty_three() {
        // `i64::MAX as f64` rounds up to 2^63, which is one past the largest
        // representable millimetre value. It must be rejected, not saturated.
        const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
        assert_eq!(Vec3Mm::from_f64_rounded([TWO_POW_63, 0.0, 0.0]), None);
        assert_eq!(Vec3Mm::from_f64_rounded([i64::MAX as f64, 0.0, 0.0]), None);
        assert_eq!(Vec3Mm::from_f64_rounded([f64::INFINITY, 0.0, 0.0]), None);

        // The largest f64 strictly below 2^63 is representable as an i64.
        let below = TWO_POW_63 - 1024.0;
        assert_eq!(
            Vec3Mm::from_f64_rounded([below, 0.0, 0.0]),
            Some(Vec3Mm::new(below as i64, 0, 0))
        );
        // -2^63 itself is exactly i64::MIN and stays valid.
        assert_eq!(
            Vec3Mm::from_f64_rounded([-TWO_POW_63, 0.0, 0.0]),
            Some(Vec3Mm::new(i64::MIN, 0, 0))
        );
    }

    #[test]
    fn fallible_axis_angle_reports_bad_input() {
        assert!(Quat::try_from_axis_angle([0.0, 0.0, 0.0], 1.0).is_none());
        assert!(Quat::try_from_axis_angle([0.0, 0.0, 1.0], f64::NAN).is_none());
        assert!(Quat::try_from_axis_angle([f64::NAN, 0.0, 1.0], 1.0).is_none());
        assert_eq!(Quat::from_axis_angle([0.0, 0.0, 0.0], 1.0), Quat::IDENTITY);
        let quarter_turn =
            Quat::try_from_axis_angle([0.0, 0.0, 2.0], std::f64::consts::FRAC_PI_2).unwrap();
        let rotated = quarter_turn.rotate_vec3([1.0, 0.0, 0.0]);
        assert_close(rotated[0], 0.0);
        assert_close(rotated[1], 1.0);
        assert_close(rotated[2], 0.0);
    }
}
