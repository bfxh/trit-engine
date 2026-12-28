//! Error types for `trit-rig`.

use std::fmt;

/// Errors returned by mesh validation, voxelization, skeleton extraction and skinning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RigError {
    /// The mesh has no vertices.
    EmptyMesh,
    /// A triangle references a vertex index outside `vertices`.
    InvalidTriangle {
        /// Triangle index.
        triangle: usize,
        /// Offending vertex index.
        vertex: u32,
    },
    /// A vertex coordinate is NaN or infinite.
    NonFiniteVertex {
        /// Vertex index.
        vertex: usize,
    },
    /// The mesh has no triangles.
    NoTriangles,
    /// The voxel resolution is outside the supported range.
    VoxelResolution {
        /// Requested voxel resolution.
        requested: u32,
        /// Minimum supported resolution.
        min: u32,
        /// Maximum supported resolution.
        max: u32,
    },
    /// The voxel grid would exceed the cell budget.
    GridTooLarge {
        /// Requested number of cells.
        cells: usize,
        /// Maximum allowed cells.
        limit: usize,
    },
    /// No solid voxels were produced from the mesh.
    EmptyVoxelDomain,
    /// A skeleton needs at least two joints.
    TooFewJoints {
        /// Number of joints supplied.
        got: usize,
    },
    /// A joint index is out of range.
    InvalidJoint {
        /// Offending joint index.
        joint: u16,
        /// Number of joints in the skeleton.
        joints: usize,
    },
    /// A joint's parent is invalid or forms a cycle.
    InvalidParent {
        /// Joint whose parent is invalid.
        joint: u16,
    },
    /// A skeleton has more joints than the supported influence layout.
    TooManyJoints {
        /// Number of joints supplied.
        got: usize,
        /// Maximum supported joints.
        limit: usize,
    },
    /// A skinning or neural option is invalid.
    InvalidOption {
        /// Option name.
        name: &'static str,
        /// Human-readable reason.
        reason: &'static str,
    },
}

impl fmt::Display for RigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyMesh => write!(f, "mesh has no vertices"),
            Self::InvalidTriangle { triangle, vertex } => write!(
                f,
                "triangle {triangle} references vertex {vertex}, outside the vertex array"
            ),
            Self::NonFiniteVertex { vertex } => {
                write!(f, "vertex {vertex} has a NaN or infinite coordinate")
            }
            Self::NoTriangles => write!(f, "mesh has no triangles"),
            Self::VoxelResolution {
                requested,
                min,
                max,
            } => write!(
                f,
                "voxel resolution {requested} is outside the supported range {min}..={max}"
            ),
            Self::GridTooLarge { cells, limit } => {
                write!(f, "voxel grid {cells} cells exceeds the limit of {limit}")
            }
            Self::EmptyVoxelDomain => write!(f, "mesh produced no solid voxels"),
            Self::TooFewJoints { got } => {
                write!(f, "skeleton needs at least 2 joints, got {got}")
            }
            Self::InvalidJoint { joint, joints } => {
                write!(
                    f,
                    "joint {joint} is outside the skeleton of {joints} joints"
                )
            }
            Self::InvalidParent { joint } => {
                write!(f, "joint {joint} has an invalid or cyclic parent")
            }
            Self::TooManyJoints { got, limit } => {
                write!(
                    f,
                    "skeleton has {got} joints, more than the supported {limit}"
                )
            }
            Self::InvalidOption { name, reason } => {
                write!(f, "invalid rig option `{name}`: {reason}")
            }
        }
    }
}

impl std::error::Error for RigError {}
