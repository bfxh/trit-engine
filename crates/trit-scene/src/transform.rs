//! Local TRS transforms in fixed point and 3D affine world transforms.
//!
//! A [`Transform`] stores translation in millimetres, a unit quaternion in Q30
//! (`x, y, z, w`, where `1.0 == 1 << 30`), and per-axis scale in Q16
//! (`1.0 == 1 << 16`). Q30 rotation-matrix entries and all affine products use
//! `i128` intermediates with checked arithmetic and round-to-nearest (ties away
//! from zero) at each documented shift; any value that does not fit `i64` is
//! reported as [`SceneError::TransformOverflow`].
//!
//! Quaternion norm tolerance: `|x² + y² + z² + w² - 2^60| <= 2^46` (about
//! 6.1e-5 relative squared error; rounded Q30 rotations such as the 90-degree
//! quaternions are comfortably inside).

use std::collections::BTreeMap;

use crate::value::ComponentValue;
use crate::SceneError;

/// Q30 representation of `1.0`.
pub const Q30_ONE: i32 = 1 << 30;
/// Q16 representation of `1.0`.
pub const Q16_ONE: i32 = 1 << 16;
/// Tolerance on the squared Q30 quaternion norm, in Q60 units.
pub const QUATERNION_NORM_TOLERANCE_Q60: i64 = 1 << 46;

const Q30_ONE_I64: i64 = 1 << 30;

/// Local transform of an entity: translation, rotation and scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transform {
    /// Translation in millimetres.
    pub translation_mm: [i64; 3],
    /// Unit quaternion `[x, y, z, w]` in Q30.
    pub rotation_q30: [i32; 4],
    /// Per-axis scale in Q16; every component must be strictly positive.
    pub scale_q16: [i32; 3],
}

impl Default for Transform {
    fn default() -> Self {
        Self::identity()
    }
}

impl Transform {
    /// The identity transform: zero translation, identity rotation, unit scale.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            translation_mm: [0, 0, 0],
            rotation_q30: [0, 0, 0, Q30_ONE],
            scale_q16: [Q16_ONE, Q16_ONE, Q16_ONE],
        }
    }

    /// A pure translation with identity rotation and unit scale.
    #[must_use]
    pub const fn from_translation(translation_mm: [i64; 3]) -> Self {
        Self {
            translation_mm,
            rotation_q30: [0, 0, 0, Q30_ONE],
            scale_q16: [Q16_ONE, Q16_ONE, Q16_ONE],
        }
    }

    /// Builds a transform from all three parts without validating them.
    #[must_use]
    pub const fn from_trs(
        translation_mm: [i64; 3],
        rotation_q30: [i32; 4],
        scale_q16: [i32; 3],
    ) -> Self {
        Self {
            translation_mm,
            rotation_q30,
            scale_q16,
        }
    }

    /// Returns this transform's translation.
    #[must_use]
    pub const fn translation(&self) -> [i64; 3] {
        self.translation_mm
    }

    /// Returns a copy with a different translation.
    #[must_use]
    pub const fn with_translation(mut self, translation_mm: [i64; 3]) -> Self {
        self.translation_mm = translation_mm;
        self
    }

    /// Returns a copy with a different Q30 rotation.
    #[must_use]
    pub const fn with_rotation_q30(mut self, rotation_q30: [i32; 4]) -> Self {
        self.rotation_q30 = rotation_q30;
        self
    }

    /// Returns a copy with a different Q16 scale.
    #[must_use]
    pub const fn with_scale_q16(mut self, scale_q16: [i32; 3]) -> Self {
        self.scale_q16 = scale_q16;
        self
    }

    /// Validates the rotation norm and positive non-zero scales.
    ///
    /// Translation is unrestricted. Scale entries must each be `> 0`; negative
    /// and zero scales are rejected so orientation is never silently mirrored or
    /// collapsed.
    pub fn validate(&self) -> Result<(), SceneError> {
        validate_rotation(self.rotation_q30)?;
        for (axis, &scale) in self.scale_q16.iter().enumerate() {
            if scale <= 0 {
                return Err(SceneError::InvalidTransform(format!(
                    "scale axis {axis} must be positive, got {scale}"
                )));
            }
        }
        Ok(())
    }

    /// Rotation matrix in Q30 (row-major) for this transform's quaternion.
    pub fn rotation_matrix_q30(&self) -> Result<[[i64; 3]; 3], SceneError> {
        validate_rotation(self.rotation_q30)?;
        Ok(quaternion_matrix_unchecked(self.rotation_q30))
    }

    /// Converts this validated local TRS into an affine matrix in Q30.
    ///
    /// `linear[i][j] = round(R[i][j] * scale_q16[j] / 2^16)` where `R` is the
    /// Q30 rotation matrix. Translation passes through unchanged.
    pub fn to_affine(&self) -> Result<AffineTransform, SceneError> {
        self.validate()?;
        let rotation = quaternion_matrix_unchecked(self.rotation_q30);
        let mut linear = [[0i64; 3]; 3];
        for (row, linear_row) in linear.iter_mut().enumerate() {
            for (col, cell) in linear_row.iter_mut().enumerate() {
                let scaled = i128::from(rotation[row][col]) * i128::from(self.scale_q16[col]);
                *cell = i64::try_from(rounded_shift(scaled, 16))
                    .map_err(|_| SceneError::TransformOverflow)?;
            }
        }
        Ok(AffineTransform {
            linear,
            translation: self.translation_mm,
        })
    }

    /// Alias for [`Transform::to_affine`].
    pub fn local_affine(&self) -> Result<AffineTransform, SceneError> {
        self.to_affine()
    }

    /// Converts this transform to its ordinary `transform` component value.
    ///
    /// The value is a map with keys `translation_mm` (`Vec3i`), `rotation_q30`
    /// (`List` of four `Int`s) and `scale_q16` (`List` of three `Int`s).
    pub fn to_component_value(&self) -> Result<ComponentValue, SceneError> {
        self.validate()?;
        let mut map = BTreeMap::new();
        map.insert(
            "translation_mm".to_owned(),
            ComponentValue::Vec3i(self.translation_mm),
        );
        map.insert(
            "rotation_q30".to_owned(),
            ComponentValue::List(
                self.rotation_q30
                    .iter()
                    .map(|&value| ComponentValue::Int(i64::from(value)))
                    .collect(),
            ),
        );
        map.insert(
            "scale_q16".to_owned(),
            ComponentValue::List(
                self.scale_q16
                    .iter()
                    .map(|&value| ComponentValue::Int(i64::from(value)))
                    .collect(),
            ),
        );
        Ok(ComponentValue::Map(map))
    }

    /// Parses and validates a `transform` component value.
    ///
    /// The map must contain exactly the three fields written by
    /// [`Transform::to_component_value`].
    pub fn from_component_value(value: &ComponentValue) -> Result<Self, SceneError> {
        let map = value.as_map().ok_or_else(|| {
            SceneError::InvalidTransform("transform component must be a map".to_owned())
        })?;
        let translation_mm = map
            .get("translation_mm")
            .and_then(ComponentValue::as_vec3i)
            .ok_or_else(|| {
                SceneError::InvalidTransform(
                    "translation_mm must be a Vec3i of three integers".to_owned(),
                )
            })?;
        let rotation_q30 = int_array::<4>(map.get("rotation_q30"), "rotation_q30")?;
        let scale_q16 = int_array::<3>(map.get("scale_q16"), "scale_q16")?;
        if map.len() != 3
            || !map.contains_key("translation_mm")
            || !map.contains_key("rotation_q30")
            || !map.contains_key("scale_q16")
        {
            return Err(SceneError::InvalidTransform(
                "transform component must contain exactly translation_mm, rotation_q30 and scale_q16".to_owned(),
            ));
        }
        let transform = Self {
            translation_mm,
            rotation_q30,
            scale_q16,
        };
        transform.validate()?;
        Ok(transform)
    }
}

fn int_array<const N: usize>(
    value: Option<&ComponentValue>,
    field: &str,
) -> Result<[i32; N], SceneError> {
    let items = value
        .and_then(ComponentValue::as_list)
        .ok_or_else(|| SceneError::InvalidTransform(format!("{field} must be a list")))?;
    if items.len() != N {
        return Err(SceneError::InvalidTransform(format!(
            "{field} must contain {N} integers"
        )));
    }
    let mut out = [0i32; N];
    for (slot, item) in out.iter_mut().zip(items) {
        let raw = item.as_i64().ok_or_else(|| {
            SceneError::InvalidTransform(format!("{field} must contain only integers"))
        })?;
        *slot = i32::try_from(raw).map_err(|_| {
            SceneError::InvalidTransform(format!("{field} entry {raw} is outside i32 range"))
        })?;
    }
    Ok(out)
}

fn validate_rotation(rotation: [i32; 4]) -> Result<(), SceneError> {
    let x = i128::from(rotation[0]);
    let y = i128::from(rotation[1]);
    let z = i128::from(rotation[2]);
    let w = i128::from(rotation[3]);
    let norm = x * x + y * y + z * z + w * w;
    let target = 1i128 << 60;
    let difference = (norm - target).abs();
    if difference > i128::from(QUATERNION_NORM_TOLERANCE_Q60) {
        return Err(SceneError::InvalidTransform(format!(
            "quaternion squared norm {norm} differs from 2^60 by {difference} (tolerance {QUATERNION_NORM_TOLERANCE_Q60})"
        )));
    }
    Ok(())
}

fn quaternion_matrix_unchecked(rotation: [i32; 4]) -> [[i64; 3]; 3] {
    let x = i128::from(rotation[0]);
    let y = i128::from(rotation[1]);
    let z = i128::from(rotation[2]);
    let w = i128::from(rotation[3]);
    let one = i128::from(Q30_ONE);
    let half_angle = |value: i128| rounded_shift(2 * value, 30);
    let diag = |sum: i128| i64::try_from(one - half_angle(sum)).unwrap_or(i64::MAX);
    let off = |value: i128| i64::try_from(half_angle(value)).unwrap_or(i64::MAX);
    [
        [diag(y * y + z * z), off(x * y - z * w), off(x * z + y * w)],
        [off(x * y + z * w), diag(x * x + z * z), off(y * z - x * w)],
        [off(x * z - y * w), off(y * z + x * w), diag(x * x + y * y)],
    ]
}

/// Converts a Q30 unit quaternion `[x, y, z, w]` to a Q30 rotation matrix.
///
/// Uses `R = [[1 - 2(y²+z²), 2(xy-zw), 2(xz+yw)], ...]` with each term rounded
/// to Q30. Rejects quaternions outside the norm tolerance.
pub fn quaternion_to_matrix_q30(rotation_q30: [i32; 4]) -> Result<[[i64; 3]; 3], SceneError> {
    validate_rotation(rotation_q30)?;
    Ok(quaternion_matrix_unchecked(rotation_q30))
}

/// Divides by `2^bits`, rounding to nearest with ties away from zero.
pub(crate) fn rounded_shift(value: i128, bits: u32) -> i128 {
    let divisor = 1i128 << bits;
    let quotient = value / divisor;
    let remainder = value % divisor;
    let half = divisor >> 1;
    if remainder >= half {
        quotient + 1
    } else if remainder <= -half {
        quotient - 1
    } else {
        quotient
    }
}

/// A 3D affine transform with Q30 linear entries and millimetre translation.
///
/// A point `p` maps to `linear * p / 2^30 + translation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AffineTransform {
    /// Row-major 3x3 linear part in Q30 (`1.0 == 1 << 30`).
    pub linear: [[i64; 3]; 3],
    /// Translation in millimetres.
    pub translation: [i64; 3],
}

impl AffineTransform {
    /// The identity affine transform.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            linear: [
                [Q30_ONE_I64, 0, 0],
                [0, Q30_ONE_I64, 0],
                [0, 0, Q30_ONE_I64],
            ],
            translation: [0, 0, 0],
        }
    }

    /// Composes `self` (outer/parent) with `inner` (local/child).
    ///
    /// `linear = self.linear * inner.linear` and
    /// `translation = self.linear * inner.translation / 2^30 + self.translation`,
    /// using `i128` intermediates and one round-to-nearest per output entry.
    pub fn compose(&self, inner: &AffineTransform) -> Result<AffineTransform, SceneError> {
        let mut linear = [[0i64; 3]; 3];
        for (row, out_row) in linear.iter_mut().enumerate() {
            for (col, cell) in out_row.iter_mut().enumerate() {
                let mut sum = 0i128;
                for k in 0..3 {
                    let product = i128::from(self.linear[row][k])
                        .checked_mul(i128::from(inner.linear[k][col]))
                        .ok_or(SceneError::TransformOverflow)?;
                    sum = sum
                        .checked_add(product)
                        .ok_or(SceneError::TransformOverflow)?;
                }
                *cell = i64::try_from(rounded_shift(sum, 30))
                    .map_err(|_| SceneError::TransformOverflow)?;
            }
        }
        let mut translation = [0i64; 3];
        for (row, out) in translation.iter_mut().enumerate() {
            let mut sum = 0i128;
            for k in 0..3 {
                let product = i128::from(self.linear[row][k])
                    .checked_mul(i128::from(inner.translation[k]))
                    .ok_or(SceneError::TransformOverflow)?;
                sum = sum
                    .checked_add(product)
                    .ok_or(SceneError::TransformOverflow)?;
            }
            let shifted = rounded_shift(sum, 30);
            let total = shifted
                .checked_add(i128::from(self.translation[row]))
                .ok_or(SceneError::TransformOverflow)?;
            *out = i64::try_from(total).map_err(|_| SceneError::TransformOverflow)?;
        }
        Ok(AffineTransform {
            linear,
            translation,
        })
    }

    /// Applies `self` first and then `next`: `next.compose(self)`.
    pub fn then(&self, next: &AffineTransform) -> Result<AffineTransform, SceneError> {
        next.compose(self)
    }

    /// Applies this transform to an integer point, returning integer millimetres.
    ///
    /// Each output coordinate is
    /// `round((linear[i] · point) / 2^30) + translation[i]`, computed in
    /// `i128` with checked arithmetic. Overflow in any intermediate or result
    /// returns [`SceneError::TransformOverflow`].
    pub fn apply_point(&self, point: [i64; 3]) -> Result<[i64; 3], SceneError> {
        let mut out = [0i64; 3];
        for (row, slot) in out.iter_mut().enumerate() {
            let mut sum = 0i128;
            for col in 0..3 {
                let product = i128::from(self.linear[row][col])
                    .checked_mul(i128::from(point[col]))
                    .ok_or(SceneError::TransformOverflow)?;
                sum = sum
                    .checked_add(product)
                    .ok_or(SceneError::TransformOverflow)?;
            }
            let shifted = rounded_shift(sum, 30);
            let total = shifted
                .checked_add(i128::from(self.translation[row]))
                .ok_or(SceneError::TransformOverflow)?;
            *slot = i64::try_from(total).map_err(|_| SceneError::TransformOverflow)?;
        }
        Ok(out)
    }
}
