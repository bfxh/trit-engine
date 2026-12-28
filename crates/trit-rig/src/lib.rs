#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! **Local automatic rigging and skinning** — deterministic, dependency-free,
//! pure Rust primitives for turning a static triangle mesh into an animated
//! skeleton plus compact skin weights.
//!
//! Pipeline:
//! 1. [`auto_rig`] voxelizes the mesh ([`voxel`] is internal; surface voxels by
//!    point-triangle distance, watertight interior by exterior flood fill,
//!    surface-only fallback for open meshes).
//! 2. A template-free geodesic medial-axis extractor picks farthest interior
//!    sites, connects them with shortest paths inside the solid and contracts
//!    degree-2 chains into a rooted [`Skeleton`] (joints in integer millimetres,
//!    parent indices, deterministic BFS ordering).
//! 3. [`skin_mesh`] computes Geodesic Voxel Binding distances from every bone,
//!    smooths the teacher weights along mesh edges and optionally distills them
//!    into a tiny per-asset [`LocalSkinNet`] trained on-device (pure Rust SGD,
//!    deterministic seed, no external ML runtime). Final weights are clamped to
//!    four influences per vertex and normalized to Q16 sum `65535`.
//!
//! The crate is intentionally aligned with the engine's fixed-point scene
//! conventions (millimetre joint positions, Q16 weights, max 32 joints), but
//! stays free of scene/render dependencies so importers and tools can use it
//! directly.

mod error;
mod mesh;
mod neural;
mod skeleton;
mod skin;
mod voxel;

pub use error::RigError;
pub use mesh::Mesh;
pub use neural::LocalSkinNet;
pub use skeleton::{bone_length_mm, Bone, Joint, Skeleton, MAX_JOINTS};
pub use skin::{
    skin_mesh, Influence, SkinOptions, SkinReport, SkinWeights, VertexWeights, MAX_INFLUENCES,
    WEIGHT_SUM_Q16,
};
pub use voxel::{MAX_VOXEL_CELLS, MAX_VOXEL_RESOLUTION, MIN_VOXEL_RESOLUTION};

/// Options for the end-to-end [`auto_rig`] pipeline.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoRigOptions {
    /// Voxel resolution along the longest mesh bounding-box axis.
    pub voxel_resolution: u32,
    /// Upper bound on generated joints (`2..=MAX_JOINTS`); the extractor may
    /// return fewer when the shape has no more significant limbs.
    pub max_joints: u16,
    /// Skinning and local neural refiner options. `skin.voxel_resolution` is
    /// overwritten to [`AutoRigOptions::voxel_resolution`] during [`auto_rig`].
    pub skin: SkinOptions,
}

impl Default for AutoRigOptions {
    fn default() -> Self {
        Self {
            voxel_resolution: 24,
            max_joints: 8,
            skin: SkinOptions::default(),
        }
    }
}

/// Diagnostics from voxelization, skeleton extraction and skinning.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoRigReport {
    /// Voxel grid dimensions `[nx, ny, nz]`.
    pub voxel_dims: [usize; 3],
    /// Voxel edge length in millimetres.
    pub voxel_cell_mm: f32,
    /// Number of surface voxels.
    pub surface_voxels: usize,
    /// Number of solid (surface or interior) voxels.
    pub solid_voxels: usize,
    /// Number of filled interior voxels (zero for open-surface fallback).
    pub interior_voxels: usize,
    /// Number of generated joints.
    pub joints: usize,
    /// Number of generated bones.
    pub bones: usize,
    /// Skinning diagnostics including neural loss before/after.
    pub skin: SkinReport,
}

/// Result of end-to-end automatic rigging.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoRigResult {
    /// Extracted kinematic skeleton.
    pub skeleton: Skeleton,
    /// Per-vertex skin weights for [`AutoRigResult::skeleton`].
    pub weights: SkinWeights,
    /// Diagnostics and counts.
    pub report: AutoRigReport,
}

/// Runs automatic skeleton extraction and skinning on a static triangle mesh.
///
/// Equivalent to [`auto_rig_with_min_joints`] with `min_joints = 2`.
pub fn auto_rig(mesh: &Mesh, options: &AutoRigOptions) -> Result<AutoRigResult, RigError> {
    auto_rig_with_min_joints(mesh, options, 2)
}

/// Runs automatic rigging and guarantees at least `min_joints` joints when
/// the mesh has enough distinct bone midpoints.
///
/// After medial-axis extraction the longest bones are split at their midpoint
/// until `min_joints` is reached (never above [`AutoRigOptions::max_joints`]
/// and [`MAX_JOINTS`]), then teacher skinning and the local neural refiner run
/// against the subdivided skeleton. Straight tube/bar meshes that otherwise
/// contract to two endpoint joints receive intermediate bend joints this way.
pub fn auto_rig_with_min_joints(
    mesh: &Mesh,
    options: &AutoRigOptions,
    min_joints: u16,
) -> Result<AutoRigResult, RigError> {
    mesh.validate()?;
    options.skin.validate()?;
    if !(2..=MAX_JOINTS as u16).contains(&options.max_joints) {
        return Err(RigError::InvalidOption {
            name: "max_joints",
            reason: "must be between 2 and MAX_JOINTS",
        });
    }
    if !(2..=options.max_joints).contains(&min_joints) {
        return Err(RigError::InvalidOption {
            name: "min_joints",
            reason: "must be between 2 and max_joints",
        });
    }
    let grid = voxel::voxelize(mesh, options.voxel_resolution)?;
    let mut skeleton = skeleton::extract_skeleton(&grid, options.max_joints)?;
    if skeleton.joint_count() < usize::from(min_joints) {
        skeleton.subdivide_long_bones(min_joints)?;
    }
    let surface_voxels = grid.surface.iter().filter(|&&value| value).count();
    let solid_voxels = grid.solid.iter().filter(|&&value| value).count();
    let interior_voxels = grid.interior.iter().filter(|&&value| value).count();
    let voxel_dims = grid.dims;
    let voxel_cell_mm = grid.cell_mm;
    let mut skin_options = options.skin.clone();
    skin_options.voxel_resolution = options.voxel_resolution;
    let weights = skin_mesh(mesh, &skeleton, &skin_options)?;
    let report = AutoRigReport {
        voxel_dims,
        voxel_cell_mm,
        surface_voxels,
        solid_voxels,
        interior_voxels,
        joints: skeleton.joint_count(),
        bones: skeleton.bone_count(),
        skin: weights.report.clone(),
    };
    Ok(AutoRigResult {
        skeleton,
        weights,
        report,
    })
}
