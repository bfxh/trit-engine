//! `ShapeSpec`, `InstanceSpec`, `AdapterError` and quaternion conversion.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Exact shape in engine millimetres, before conversion to the view contract.
///
/// Kept integral so [`InstanceSpec`] stays `Eq` and no precision is lost before
/// the adapter converts to metres. `Box` half extents and `Capsule` radius /
/// segment half-height must be positive (capsule half-height may be zero for a
/// sphere); the adapter rejects anything else instead of emitting an invalid
/// frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeSpec {
    /// Axis-aligned box half extents, millimetres.
    Box { half_mm: [i64; 3] },
    /// Vertical capsule radius and segment half-height, millimetres.
    Capsule { radius_mm: i64, half_height_mm: i64 },
}

impl ShapeSpec {
    /// Whether the dimensions can describe a real shape.
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Box { half_mm } => half_mm.iter().all(|half| *half > 0),
            Self::Capsule {
                radius_mm,
                half_height_mm,
            } => *radius_mm > 0 && *half_height_mm >= 0,
        }
    }

    /// Converts to the view contract's exact metre representation.
    pub fn to_view(self) -> ShapeView {
        match self {
            Self::Box { half_mm } => ShapeView::Box {
                half_m: [
                    half_mm[0] as f32 / 1_000.0,
                    half_mm[1] as f32 / 1_000.0,
                    half_mm[2] as f32 / 1_000.0,
                ],
            },
            Self::Capsule {
                radius_mm,
                half_height_mm,
            } => ShapeView::Capsule {
                radius_m: radius_mm as f32 / 1_000.0,
                half_height_m: half_height_mm as f32 / 1_000.0,
            },
        }
    }
}

/// Engine-side instance input before it is made camera-relative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstanceSpec {
    pub id: u64,
    pub asset: u64,
    pub position: WorldPos,
    pub prev_position: Option<WorldPos>,
    /// Optional orientation as a unit quaternion `[x, y, z, w]` in Q30.
    ///
    /// Kept integral for the same reason as [`ShapeSpec`]: `InstanceSpec` stays
    /// `Eq` and no precision is lost before the adapter converts to `f32`.
    pub rotation_q30: Option<[i32; 4]>,
    /// Previous tick's orientation, for view interpolation.
    pub prev_rotation_q30: Option<[i32; 4]>,
    /// Exact shape, or `None` to keep the legacy asset/envelope path.
    pub shape: Option<ShapeSpec>,
    /// Backend flags. [`shape_hint`] still reserves bits 8..32 for the legacy
    /// quantized fallback; bits 0..8 stay free.
    pub flags: u32,
}

#[derive(Debug)]
pub enum AdapterError {
    Kernel(KernelError),
    View(ViewError),
    FrameIdExhausted,
    /// Camera pose is non-finite or the lens is unusable.
    InvalidPose(CameraPose),
    /// A shape dimension is zero, negative, or otherwise unusable.
    InvalidShape(ShapeSpec),
    /// A rotation is not a finite unit quaternion in Q30.
    InvalidRotation([i32; 4]),
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel(error) => write!(f, "kernel: {error}"),
            Self::View(error) => write!(f, "view: {error}"),
            Self::FrameIdExhausted => f.write_str("view frame id exhausted"),
            Self::InvalidPose(pose) => write!(f, "invalid camera pose: {pose:?}"),
            Self::InvalidShape(shape) => write!(f, "invalid instance shape: {shape:?}"),
            Self::InvalidRotation(rotation) => {
                write!(f, "invalid instance rotation: {rotation:?}")
            }
        }
    }
}

impl Error for AdapterError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Kernel(error) => Some(error),
            Self::View(error) => Some(error),
            Self::FrameIdExhausted => None,
            Self::InvalidPose(_) => None,
            Self::InvalidShape(_) => None,
            Self::InvalidRotation(_) => None,
        }
    }
}

impl From<KernelError> for AdapterError {
    fn from(error: KernelError) -> Self {
        Self::Kernel(error)
    }
}

impl From<ViewError> for AdapterError {
    fn from(error: ViewError) -> Self {
        Self::View(error)
    }
}

/// Q30 is the engine's integral unit-quaternion scale: `1 << 30`.
pub(super) const QUAT_ONE: i32 = 1 << 30;

/// Convert a Q30 unit quaternion to the view contract's `f32` components.
pub(super) fn q30_to_view(rotation: [i32; 4]) -> Result<[f32; 4], AdapterError> {
    let norm_sq: i128 = rotation
        .iter()
        .map(|value| (*value as i128) * (*value as i128))
        .sum();
    let norm = norm_sq.isqrt();
    if (norm - QUAT_ONE as i128).abs() > QUAT_ONE as i128 / 1_000 {
        return Err(AdapterError::InvalidRotation(rotation));
    }
    Ok([
        rotation[0] as f32 / QUAT_ONE as f32,
        rotation[1] as f32 / QUAT_ONE as f32,
        rotation[2] as f32 / QUAT_ONE as f32,
        rotation[3] as f32 / QUAT_ONE as f32,
    ])
}
