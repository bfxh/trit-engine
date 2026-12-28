//! NeDO cloth adapter for the generic TRIT scene stack.
//!
//! A cloth entity carries three validated [`trit_scene::ComponentValue`]s:
//!
//! - `cloth`: [`ClothSpec`] map (grid resolution, side/height in mm, iteration
//!   count, fixed step in ns, gravity in mm/s², whether the `j == 0` row is
//!   pinned).
//! - optional `cloth.mesh` / `cloth.tet`: arbitrary triangle mesh or a
//!   tetrahedral volumetric mesh (mutually exclusive), both in millimetres.
//! - `cloth.positions`: `List` of `Vec3i` millimetre positions written after
//!   every step. This is the textual/digest snapshot other systems observe; the
//!   authoritative floating-point solver state lives in [`ClothSystem`] and its
//!   checkpoints.
//! - optional `cloth.pins`: `List` of `Vec3i` millimetre pin targets, one per
//!   pinned row vertex. Replay commands can edit it with
//!   [`trit_replay::SceneReplayCommand::SetComponent`].
//! - optional `cloth.impulse`: one-shot `{ vertex, velocity_mm_s }` map consumed
//!   by the next step (removed from the scene afterwards).
//!
//! [`ClothSystem`] implements [`trit_scene_runtime::System`] and can be
//! registered with [`add_cloth_system`], registered directly in a `Schedule`,
//! or driven manually through [`ClothSystem::step_scene`]. Its state is saved
//! and restored by scene-runtime checkpoints. For deterministic scene playback
//! use [`trit_replay::SceneReplayRecorder::step_with`] with
//! [`ClothSystem::step_scene`], or the helpers [`record_cloth_replay`] and
//! [`play_cloth_replay`].
//!
//! The solver is the pure-Rust NeDO rollout from `nedo-trit`; by default the
//! analytic negative-gradient optimizer is used so playback is reproducible
//! without external NTP weights. Pass a learned [`Network`] to
//! [`ClothSystem::new`] to use a packed checkpoint instead.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;

use nedo_trit::api::{grid_cloth_mesh, grid_pin_row, ClothOptions, ClothSim, Network};
pub use nedo_trit::api::{ClothCollider, MAX_COLLIDER_MESH_FACES, MAX_COLLIDER_MESH_VERTICES};
use trit_replay::{
    SceneReplay, SceneReplayCommand, SceneReplayError, SceneReplayRecorder, SceneReplayReport,
};
use trit_scene::{ComponentValue, EntityId, Scene, SceneError};
use trit_scene_runtime::{SceneRuntime, ScheduleError, Stage, System, SystemContext, SystemError};

/// Component name holding [`ClothSpec`].
pub const CLOTH_COMPONENT: &str = "cloth";
/// Component name holding the last stepped `Vec3i` millimetre positions.
pub const CLOTH_POSITIONS_COMPONENT: &str = "cloth.positions";
/// Optional component with `Vec3i` millimetre pin targets.
pub const CLOTH_PINS_COMPONENT: &str = "cloth.pins";
/// Optional `List<Int>` of explicitly pinned vertex indices.
///
/// For grid cloth it overrides the implicit `j == 0` row; for mesh cloth it is
/// the only way to pin vertices.
pub const CLOTH_PIN_INDICES_COMPONENT: &str = "cloth.pin_indices";
/// Optional one-shot `{ vertex, velocity_mm_s }` velocity impulse map.
pub const CLOTH_IMPULSE_COMPONENT: &str = "cloth.impulse";
/// Optional `Map { vertices: List<Vec3i>, faces: List<Vec3i> }` mesh topology.
///
/// When present, the entity is a mesh cloth instead of a square grid; the
/// `res` / `side_mm` / `height_mm` / `pin_row` fields of `cloth` are ignored
/// and the solver uses `vertices` as rest millimetre positions and `faces` as
/// triangle indices.
pub const CLOTH_MESH_COMPONENT: &str = "cloth.mesh";
/// Optional tetrahedral volume component `Map { vertices: List<Vec3i>, tets: List<List<Int>> }`.
///
/// When present, the entity is a tetrahedral deformable body instead of a
/// triangle grid/cloth; each `tets` entry is a positively oriented quadruple
/// of vertex indices. Mutually exclusive with [`CLOTH_MESH_COMPONENT`]. The
/// `res` / `side_mm` / `height_mm` / `pin_row` fields of `cloth` are ignored.
pub const CLOTH_TET_COMPONENT: &str = "cloth.tet";
/// Optional `List<Map>` of static colliders in millimetres.
///
/// Supported `kind` values: `sphere`, `box`, `obb` (oriented box with Q30
/// `orientation_q30`), `capsule`, `torus` (Y axis), and `mesh` (`vertices_mm`
/// + `faces` triangle indices).
pub const CLOTH_COLLIDERS_COMPONENT: &str = "cloth.colliders";
/// Optional stitch constraints between vertices of one cloth mesh.
///
/// A map `{ stiffness: Float, items: List<Map> }`; each item is
/// `{ indices: Vec3i([i, j, k]), ratio: Float }` and constrains
/// `(x_i - x_j) - (x_k - x_j) * ratio` toward zero. Indices are zero-based
/// vertex indices into this entity's cloth mesh and must be pairwise distinct.
pub const CLOTH_STITCHES_COMPONENT: &str = "cloth.stitches";
/// Optional attachment springs tying cloth vertices to static world-space targets.
///
/// A map `{ stiffness: Float, items: List<Map> }`; each item is
/// `{ vertex: Int, target_mm: Vec3i }`. Targets are millimetre positions in
/// the cloth scene frame and are converted to metres by the adapter.
pub const CLOTH_ATTACHMENTS_COMPONENT: &str = "cloth.attachments";
/// Optional attachment springs bound to a moving world body's local frame.
///
/// A map `{ stiffness: Float, items: List<Map> }`; each item is
/// `{ vertex: Int, zone: Int, body: Int, offset_mm: Vec3i }`. The runtime
/// resolves `offset_mm` through the body's current centre and Q30 orientation
/// each step and passes the resulting world-space targets to the solver.
/// Cannot be combined with static `cloth.attachments` on the same entity.
pub const CLOTH_SURFACE_ATTACHMENTS_COMPONENT: &str = "cloth.surface_attachments";
/// Optional position-level stitch links between two cloth entities.
///
/// A map `{ stiffness: Float, items: List<Map> }`; each item is
/// `{ vertex: Int, target_entity: Int, target_pair: Vec3i([j, k]), ratio: Float }`.
/// After every scene step the owner's vertex is projected toward
/// `x_j + (x_k - x_j) * ratio` on the target entity, with the correction
/// distributed by inverse vertex mass across both entities. `stiffness` is in
/// `(0, 1]`, where 1 is a full position projection.
pub const CLOTH_STITCH_LINKS_COMPONENT: &str = "cloth.stitch_links";
/// Default registered system name in a [`trit_scene_runtime::Schedule`].
pub const CLOTH_SYSTEM_NAME: &str = "cloth.step";

/// Largest supported grid resolution (`res × res` vertices must fit in one
/// scene collection of at most 1024 values: `16² = 256`).
pub const MAX_CLOTH_RES: u32 = 16;
/// Largest supported arbitrary mesh vertex count (bounded by scene list limits).
pub const MAX_CLOTH_VERTICES: usize = 512;
/// Largest supported arbitrary mesh triangle count (bounded by scene list limits).
pub const MAX_CLOTH_FACES: usize = 1024;
/// Largest supported tetrahedral volume element count.
pub const MAX_CLOTH_TETS: usize = 1024;
/// Most solver substeps one [`ClothSystem::step_scene_elapsed`] call may run per
/// cloth entity. A larger elapsed time is rejected before any state changes.
pub const MAX_CLOTH_SUBSTEPS: u64 = 64;
/// Most stitch constraints one `cloth.stitches` component may describe.
pub const MAX_CLOTH_STITCHES: usize = 1024;
/// Most attachment springs one `cloth.attachments` component may describe.
pub const MAX_CLOTH_ATTACHMENTS: usize = 512;
/// Most cross-entity stitch links one `cloth.stitch_links` component may describe.
pub const MAX_CLOTH_STITCH_LINKS: usize = 512;

/// One parsed cross-entity stitch link.
#[derive(Clone, Debug, PartialEq)]
pub struct ClothStitchLink {
    /// Owner cloth vertex index.
    pub vertex: usize,
    /// Target cloth entity in the same scene.
    pub target_entity: EntityId,
    /// Two distinct target vertices forming the edge parameterized by `ratio`.
    pub target_pair: [usize; 2],
    /// Blend along the target edge (`0` = first vertex, `1` = second).
    pub ratio: f32,
    /// Position projection factor in `(0, 1]`.
    pub stiffness: f32,
}

/// One parsed item of a `cloth.surface_attachments` component.
#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceAttachment {
    /// Cloth vertex index.
    pub vertex: usize,
    /// Target world zone.
    pub zone: u64,
    /// Target world body id.
    pub body: u64,
    /// Binding point in the body's local frame, millimetres.
    pub offset_mm: [f32; 3],
    /// Spring stiffness shared by the component.
    pub stiffness: f32,
}

/// Runtime-resolved world-space attachment targets for one cloth entity.
///
/// Passed to [`ClothSystem::step_scene_elapsed_with_colliders_and_attachments`];
/// not persisted in solver snapshots.
#[derive(Clone, Debug, PartialEq)]
pub struct ClothAttachmentOverride {
    /// Cloth vertex indices.
    pub indices: Vec<usize>,
    /// World-space targets in metres, parallel to `indices`.
    pub targets: Vec<[f32; 3]>,
    /// Positive spring stiffness.
    pub stiffness: f32,
}

/// Errors returned by cloth scene adapters.
#[derive(Debug)]
pub enum ClothError {
    /// A scene read/write failed.
    Scene(SceneError),
    /// A component value or cloth command is malformed.
    Invalid(String),
    /// The underlying NeDO solver rejected the mesh or options.
    Solver(String),
    /// Replay recording/playback failed.
    Replay(SceneReplayError),
    /// Schedule registration failed.
    Schedule(ScheduleError),
}

impl fmt::Display for ClothError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scene(error) => write!(f, "scene error: {error}"),
            Self::Invalid(message) => write!(f, "invalid cloth data: {message}"),
            Self::Solver(message) => write!(f, "cloth solver error: {message}"),
            Self::Replay(error) => write!(f, "cloth replay error: {error}"),
            Self::Schedule(error) => write!(f, "cloth schedule error: {error}"),
        }
    }
}

impl std::error::Error for ClothError {}

impl From<SceneError> for ClothError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<SceneReplayError> for ClothError {
    fn from(error: SceneReplayError) -> Self {
        Self::Replay(error)
    }
}

impl From<ScheduleError> for ClothError {
    fn from(error: ScheduleError) -> Self {
        Self::Schedule(error)
    }
}

/// Scene-level cloth parameters; all lengths are millimetres and the step is in
/// nanoseconds so scene text and replay stay integral and deterministic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClothSpec {
    /// Grid resolution (`2..=MAX_CLOTH_RES`), producing `res × res` vertices.
    pub res: u32,
    /// Side length in millimetres (`> 0`).
    pub side_mm: i64,
    /// Initial height (Y) in millimetres.
    pub height_mm: i64,
    /// Solver iterations per step (`1..=64`).
    pub iterations: u32,
    /// Fixed step in nanoseconds (`1..=1_000_000_000`).
    pub dt_ns: u64,
    /// Downward gravity magnitude in mm/s².
    pub gravity_mm_s2: i64,
    /// Whether the `j == 0` grid row is pinned.
    pub pin_row: bool,
}

impl Default for ClothSpec {
    fn default() -> Self {
        Self {
            res: 4,
            side_mm: 100,
            height_mm: 100,
            iterations: 6,
            dt_ns: 3_333_333,
            gravity_mm_s2: 9810,
            pin_row: true,
        }
    }
}

impl ClothSpec {
    /// Validates all fields.
    pub fn validate(&self) -> Result<(), ClothError> {
        if !(2..=MAX_CLOTH_RES).contains(&self.res) {
            return Err(ClothError::Invalid(format!(
                "cloth res must be in 2..={MAX_CLOTH_RES}"
            )));
        }
        if self.side_mm <= 0 || self.side_mm > 1_000_000 {
            return Err(ClothError::Invalid(
                "cloth side_mm must be in 1..=1000000".to_owned(),
            ));
        }
        if self.height_mm.abs() > 1_000_000 {
            return Err(ClothError::Invalid(
                "cloth height_mm must be within ±1000000".to_owned(),
            ));
        }
        if !(1..=64).contains(&self.iterations) {
            return Err(ClothError::Invalid(
                "cloth iterations must be in 1..=64".to_owned(),
            ));
        }
        if self.dt_ns == 0 || self.dt_ns > 1_000_000_000 {
            return Err(ClothError::Invalid(
                "cloth dt_ns must be in 1..=1000000000".to_owned(),
            ));
        }
        if !(0..=100_000).contains(&self.gravity_mm_s2) {
            return Err(ClothError::Invalid(
                "cloth gravity_mm_s2 must be in 0..=100000".to_owned(),
            ));
        }
        Ok(())
    }

    /// Encodes this spec as the `cloth` component map.
    pub fn to_component(&self) -> Result<ComponentValue, ClothError> {
        self.validate()?;
        let mut map = BTreeMap::new();
        map.insert("res".to_owned(), ComponentValue::Int(i64::from(self.res)));
        map.insert("side_mm".to_owned(), ComponentValue::Int(self.side_mm));
        map.insert("height_mm".to_owned(), ComponentValue::Int(self.height_mm));
        map.insert(
            "iterations".to_owned(),
            ComponentValue::Int(i64::from(self.iterations)),
        );
        map.insert("dt_ns".to_owned(), ComponentValue::Int(self.dt_ns as i64));
        map.insert(
            "gravity_mm_s2".to_owned(),
            ComponentValue::Int(self.gravity_mm_s2),
        );
        map.insert("pin_row".to_owned(), ComponentValue::Bool(self.pin_row));
        Ok(ComponentValue::Map(map))
    }

    /// Decodes and validates a `cloth` component map.
    pub fn from_component(value: &ComponentValue) -> Result<Self, ClothError> {
        let ComponentValue::Map(map) = value else {
            return Err(ClothError::Invalid(
                "cloth component must be a map".to_owned(),
            ));
        };
        let int = |key: &str| -> Result<i64, ClothError> {
            match map.get(key) {
                Some(ComponentValue::Int(value)) => Ok(*value),
                Some(_) => Err(ClothError::Invalid(format!(
                    "cloth.{key} must be an integer"
                ))),
                None => Err(ClothError::Invalid(format!("cloth.{key} is missing"))),
            }
        };
        let res = int("res")?;
        let side_mm = int("side_mm")?;
        let height_mm = int("height_mm")?;
        let iterations = int("iterations")?;
        let dt_ns = int("dt_ns")?;
        let gravity_mm_s2 = int("gravity_mm_s2")?;
        let pin_row = match map.get("pin_row") {
            Some(ComponentValue::Bool(value)) => *value,
            Some(_) => {
                return Err(ClothError::Invalid(
                    "cloth.pin_row must be a bool".to_owned(),
                ));
            }
            None => {
                return Err(ClothError::Invalid("cloth.pin_row is missing".to_owned()));
            }
        };
        let spec = Self {
            res: u32::try_from(res)
                .map_err(|_| ClothError::Invalid("cloth.res out of range".to_owned()))?,
            side_mm,
            height_mm,
            iterations: u32::try_from(iterations)
                .map_err(|_| ClothError::Invalid("cloth.iterations out of range".to_owned()))?,
            dt_ns: u64::try_from(dt_ns)
                .map_err(|_| ClothError::Invalid("cloth.dt_ns out of range".to_owned()))?,
            gravity_mm_s2,
            pin_row,
        };
        spec.validate()?;
        Ok(spec)
    }

    /// Vertex count (`res × res`).
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        (self.res * self.res) as usize
    }

    /// Initial rest grid in integer millimetres, row-major `i * res + j`.
    pub fn rest_positions_mm(&self) -> Result<Vec<[i64; 3]>, ClothError> {
        self.validate()?;
        let (rest, _) = grid_cloth_mesh(
            self.res as usize,
            self.side_mm as f32 / 1000.0,
            self.height_mm as f32 / 1000.0,
        )
        .map_err(ClothError::Solver)?;
        Ok(rest
            .into_iter()
            .map(|p| {
                [
                    (p[0] * 1000.0).round() as i64,
                    (p[1] * 1000.0).round() as i64,
                    (p[2] * 1000.0).round() as i64,
                ]
            })
            .collect())
    }

    /// Initial `cloth.positions` component.
    pub fn rest_positions_component(&self) -> Result<ComponentValue, ClothError> {
        Ok(ComponentValue::List(
            self.rest_positions_mm()?
                .into_iter()
                .map(ComponentValue::Vec3i)
                .collect(),
        ))
    }

    /// Pinned row indices (`j == 0`) when [`ClothSpec::pin_row`] is set.
    #[must_use]
    pub fn pin_indices(&self) -> Vec<usize> {
        if self.pin_row {
            grid_pin_row(self.res as usize)
        } else {
            Vec::new()
        }
    }

    fn solver_options(&self) -> ClothOptions {
        ClothOptions {
            dt: self.dt_ns as f32 / 1_000_000_000.0,
            iterations: self.iterations as usize,
            gravity: self.gravity_mm_s2 as f32 / 1000.0,
            ..ClothOptions::default()
        }
    }

    /// Builds a fresh grid [`ClothSim`] with the implicit `j == 0` row pins.
    fn build_grid_sim(&self, network: &Network) -> Result<ClothSim, ClothError> {
        self.validate()?;
        let (rest, faces) = grid_cloth_mesh(
            self.res as usize,
            self.side_mm as f32 / 1000.0,
            self.height_mm as f32 / 1000.0,
        )
        .map_err(ClothError::Solver)?;
        let mut sim = ClothSim::new(&rest, &faces, &self.solver_options(), network.clone())
            .map_err(ClothError::Solver)?;
        let pins = self.pin_indices();
        if pins.is_empty() {
            sim.set_pins(&[], &[]).map_err(ClothError::Solver)?;
        } else {
            let rest_mm = self.rest_positions_mm()?;
            let targets: Vec<[f32; 3]> =
                pins.iter().map(|&index| mm_to_m(rest_mm[index])).collect();
            sim.set_pins(&pins, &targets).map_err(ClothError::Solver)?;
        }
        Ok(sim)
    }
}

/// Validated arbitrary triangle mesh topology in integer millimetres.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MeshTopology {
    vertices_mm: Vec<[i64; 3]>,
    faces: Vec<[usize; 3]>,
}

impl MeshTopology {
    fn new(vertices_mm: Vec<[i64; 3]>, faces: Vec<[usize; 3]>) -> Result<Self, ClothError> {
        if vertices_mm.is_empty() || vertices_mm.len() > MAX_CLOTH_VERTICES {
            return Err(ClothError::Invalid(format!(
                "cloth mesh vertex count must be in 1..={MAX_CLOTH_VERTICES}"
            )));
        }
        if faces.is_empty() || faces.len() > MAX_CLOTH_FACES {
            return Err(ClothError::Invalid(format!(
                "cloth mesh face count must be in 1..={MAX_CLOTH_FACES}"
            )));
        }
        for (index, [x, y, z]) in vertices_mm.iter().enumerate() {
            if x.abs() > 1_000_000 || y.abs() > 1_000_000 || z.abs() > 1_000_000 {
                return Err(ClothError::Invalid(format!(
                    "cloth mesh vertex {index} is outside ±1000000 mm"
                )));
            }
        }
        for (index, face) in faces.iter().enumerate() {
            for &vertex in face {
                if vertex >= vertices_mm.len() {
                    return Err(ClothError::Invalid(format!(
                        "cloth mesh face {index} references missing vertex {vertex}"
                    )));
                }
            }
            if face[0] == face[1] || face[1] == face[2] || face[0] == face[2] {
                return Err(ClothError::Invalid(format!(
                    "cloth mesh face {index} repeats a vertex"
                )));
            }
        }
        Ok(Self { vertices_mm, faces })
    }

    fn vertex_count(&self) -> usize {
        self.vertices_mm.len()
    }

    fn rest_positions_m(&self) -> Vec<[f32; 3]> {
        self.vertices_mm.iter().map(|&p| mm_to_m(p)).collect()
    }

    fn from_component(value: &ComponentValue) -> Result<Self, ClothError> {
        let ComponentValue::Map(map) = value else {
            return Err(ClothError::Invalid("cloth.mesh must be a map".to_owned()));
        };
        check_map_keys(map, &["vertices", "faces"], CLOTH_MESH_COMPONENT)?;
        let vertices = match map.get("vertices") {
            Some(ComponentValue::List(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let ComponentValue::Vec3i(p) = item else {
                        return Err(ClothError::Invalid(format!(
                            "cloth.mesh.vertices[{index}] must be vec3i"
                        )));
                    };
                    out.push(*p);
                }
                out
            }
            Some(_) => {
                return Err(ClothError::Invalid(
                    "cloth.mesh.vertices must be a list".to_owned(),
                ));
            }
            None => {
                return Err(ClothError::Invalid(
                    "cloth.mesh.vertices is missing".to_owned(),
                ));
            }
        };
        let faces = match map.get("faces") {
            Some(ComponentValue::List(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let ComponentValue::Vec3i(p) = item else {
                        return Err(ClothError::Invalid(format!(
                            "cloth.mesh.faces[{index}] must be vec3i"
                        )));
                    };
                    let convert = |value: i64| -> Result<usize, ClothError> {
                        usize::try_from(value).map_err(|_| {
                            ClothError::Invalid(format!(
                                "cloth.mesh.faces[{index}] has a negative index"
                            ))
                        })
                    };
                    out.push([convert(p[0])?, convert(p[1])?, convert(p[2])?]);
                }
                out
            }
            Some(_) => {
                return Err(ClothError::Invalid(
                    "cloth.mesh.faces must be a list".to_owned(),
                ));
            }
            None => {
                return Err(ClothError::Invalid(
                    "cloth.mesh.faces is missing".to_owned(),
                ));
            }
        };
        Self::new(vertices, faces)
    }

    fn to_component(&self) -> ComponentValue {
        let mut map = BTreeMap::new();
        map.insert(
            "vertices".to_owned(),
            ComponentValue::List(
                self.vertices_mm
                    .iter()
                    .map(|p| ComponentValue::Vec3i(*p))
                    .collect(),
            ),
        );
        map.insert(
            "faces".to_owned(),
            ComponentValue::List(
                self.faces
                    .iter()
                    .map(|f| ComponentValue::Vec3i([f[0] as i64, f[1] as i64, f[2] as i64]))
                    .collect(),
            ),
        );
        ComponentValue::Map(map)
    }

    fn build_sim(&self, spec: &ClothSpec, network: &Network) -> Result<ClothSim, ClothError> {
        spec.validate()?;
        ClothSim::new(
            &self.rest_positions_m(),
            &self.faces,
            &spec.solver_options(),
            network.clone(),
        )
        .map_err(ClothError::Solver)
    }
}

/// Validated tetrahedral volume topology in integer millimetres.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TetTopology {
    vertices_mm: Vec<[i64; 3]>,
    tets: Vec<[usize; 4]>,
}

impl TetTopology {
    fn new(vertices_mm: Vec<[i64; 3]>, tets: Vec<[usize; 4]>) -> Result<Self, ClothError> {
        if vertices_mm.is_empty() || vertices_mm.len() > MAX_CLOTH_VERTICES {
            return Err(ClothError::Invalid(format!(
                "tet mesh vertex count must be in 1..={MAX_CLOTH_VERTICES}"
            )));
        }
        if tets.is_empty() || tets.len() > MAX_CLOTH_TETS {
            return Err(ClothError::Invalid(format!(
                "tet mesh count must be in 1..={MAX_CLOTH_TETS}"
            )));
        }
        for (index, [x, y, z]) in vertices_mm.iter().enumerate() {
            if x.abs() > 1_000_000 || y.abs() > 1_000_000 || z.abs() > 1_000_000 {
                return Err(ClothError::Invalid(format!(
                    "tet vertex {index} is outside ±1000000 mm"
                )));
            }
        }
        for (index, tet) in tets.iter().enumerate() {
            for &vertex in tet {
                if vertex >= vertices_mm.len() {
                    return Err(ClothError::Invalid(format!(
                        "tet {index} references missing vertex {vertex}"
                    )));
                }
            }
            let [i, j, k, l] = *tet;
            if i == j || i == k || i == l || j == k || j == l || k == l {
                return Err(ClothError::Invalid(format!("tet {index} repeats a vertex")));
            }
        }
        Ok(Self { vertices_mm, tets })
    }

    fn vertex_count(&self) -> usize {
        self.vertices_mm.len()
    }

    fn rest_positions_m(&self) -> Vec<[f32; 3]> {
        self.vertices_mm.iter().map(|&p| mm_to_m(p)).collect()
    }

    fn from_component(value: &ComponentValue) -> Result<Self, ClothError> {
        let ComponentValue::Map(map) = value else {
            return Err(ClothError::Invalid("cloth.tet must be a map".to_owned()));
        };
        check_map_keys(map, &["vertices", "tets"], CLOTH_TET_COMPONENT)?;
        let vertices = match map.get("vertices") {
            Some(ComponentValue::List(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let ComponentValue::Vec3i(p) = item else {
                        return Err(ClothError::Invalid(format!(
                            "cloth.tet.vertices[{index}] must be vec3i"
                        )));
                    };
                    out.push(*p);
                }
                out
            }
            Some(_) => {
                return Err(ClothError::Invalid(
                    "cloth.tet.vertices must be a list".to_owned(),
                ));
            }
            None => {
                return Err(ClothError::Invalid(
                    "cloth.tet.vertices is missing".to_owned(),
                ));
            }
        };
        let tets = match map.get("tets") {
            Some(ComponentValue::List(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let ComponentValue::List(indices) = item else {
                        return Err(ClothError::Invalid(format!(
                            "cloth.tet.tets[{index}] must be a list of four indices"
                        )));
                    };
                    if indices.len() != 4 {
                        return Err(ClothError::Invalid(format!(
                            "cloth.tet.tets[{index}] must have exactly four indices"
                        )));
                    }
                    let mut tet = [0usize; 4];
                    for (slot, value) in indices.iter().enumerate() {
                        let ComponentValue::Int(raw) = value else {
                            return Err(ClothError::Invalid(format!(
                                "cloth.tet.tets[{index}][{slot}] must be an int"
                            )));
                        };
                        tet[slot] = usize::try_from(*raw).map_err(|_| {
                            ClothError::Invalid(format!(
                                "cloth.tet.tets[{index}] has a negative index"
                            ))
                        })?;
                    }
                    out.push(tet);
                }
                out
            }
            Some(_) => {
                return Err(ClothError::Invalid(
                    "cloth.tet.tets must be a list".to_owned(),
                ));
            }
            None => {
                return Err(ClothError::Invalid("cloth.tet.tets is missing".to_owned()));
            }
        };
        Self::new(vertices, tets)
    }

    fn to_component(&self) -> ComponentValue {
        let mut map = BTreeMap::new();
        map.insert(
            "vertices".to_owned(),
            ComponentValue::List(
                self.vertices_mm
                    .iter()
                    .map(|p| ComponentValue::Vec3i(*p))
                    .collect(),
            ),
        );
        map.insert(
            "tets".to_owned(),
            ComponentValue::List(
                self.tets
                    .iter()
                    .map(|tet| {
                        ComponentValue::List(
                            tet.iter()
                                .map(|&index| ComponentValue::Int(index as i64))
                                .collect(),
                        )
                    })
                    .collect(),
            ),
        );
        ComponentValue::Map(map)
    }

    fn build_sim(&self, spec: &ClothSpec, network: &Network) -> Result<ClothSim, ClothError> {
        spec.validate()?;
        ClothSim::new_tet(
            &self.rest_positions_m(),
            &self.tets,
            &spec.solver_options(),
            network.clone(),
        )
        .map_err(ClothError::Solver)
    }
}

fn mm_to_m(p: [i64; 3]) -> [f32; 3] {
    [
        p[0] as f32 / 1000.0,
        p[1] as f32 / 1000.0,
        p[2] as f32 / 1000.0,
    ]
}

fn check_map_keys(
    map: &BTreeMap<String, ComponentValue>,
    allowed: &[&str],
    what: &str,
) -> Result<(), ClothError> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ClothError::Invalid(format!("{what} has unknown key {key}")));
        }
    }
    Ok(())
}

/// Spawns a named `"cloth"` entity with the `cloth` and initial
/// `cloth.positions` components.
pub fn spawn_cloth(scene: &mut Scene, spec: &ClothSpec) -> Result<EntityId, ClothError> {
    let component = spec.to_component()?;
    let positions = spec.rest_positions_component()?;
    let entity = scene.spawn_named("cloth")?;
    if let Err(error) = scene.set_component(entity, CLOTH_COMPONENT, component) {
        return Err(error.into());
    }
    scene.set_component(entity, CLOTH_POSITIONS_COMPONENT, positions)?;
    Ok(entity)
}

/// Spawns a named `"cloth"` entity from an arbitrary triangle mesh.
///
/// `vertices_mm` are rest positions in millimetres and `faces` are triangle
/// indices. The mesh is validated by the solver before the scene is touched.
/// `spec` still supplies `iterations` / `dt_ns` / `gravity_mm_s2`; its grid
/// fields (`res`, `side_mm`, `height_mm`, `pin_row`) are ignored for mesh
/// cloth. Pins are opt-in through [`pin_indices_component`].
pub fn spawn_cloth_mesh(
    scene: &mut Scene,
    spec: &ClothSpec,
    vertices_mm: &[[i64; 3]],
    faces: &[[usize; 3]],
) -> Result<EntityId, ClothError> {
    let topology = MeshTopology::new(vertices_mm.to_vec(), faces.to_vec())?;
    // Let the solver validate degeneracy/manifoldness before mutating the scene.
    topology.build_sim(spec, &Network::gradient_descent(1.0))?;
    let cloth_component = spec.to_component()?;
    let mesh_component = topology.to_component();
    let positions = ComponentValue::List(
        vertices_mm
            .iter()
            .map(|p| ComponentValue::Vec3i(*p))
            .collect(),
    );
    let entity = scene.spawn_named("cloth")?;
    for (name, value) in [
        (CLOTH_COMPONENT, cloth_component),
        (CLOTH_MESH_COMPONENT, mesh_component),
        (CLOTH_POSITIONS_COMPONENT, positions),
    ] {
        if let Err(error) = scene.set_component(entity, name, value) {
            return Err(error.into());
        }
    }
    Ok(entity)
}

/// Spawns a named `"cloth"` entity from a tetrahedral deformable mesh.
///
/// `vertices_mm` are rest positions in millimetres and `tets` are positively
/// oriented index quadruples. The mesh is validated by the solver before the
/// scene is touched. `spec` supplies `iterations` / `dt_ns` / `gravity_mm_s2`;
/// grid fields are ignored. Pins are opt-in through
/// [`pin_indices_component`].
pub fn spawn_cloth_tet(
    scene: &mut Scene,
    spec: &ClothSpec,
    vertices_mm: &[[i64; 3]],
    tets: &[[usize; 4]],
) -> Result<EntityId, ClothError> {
    let topology = TetTopology::new(vertices_mm.to_vec(), tets.to_vec())?;
    topology.build_sim(spec, &Network::gradient_descent(1.0))?;
    let cloth_component = spec.to_component()?;
    let tet_component = topology.to_component();
    let positions = ComponentValue::List(
        vertices_mm
            .iter()
            .map(|p| ComponentValue::Vec3i(*p))
            .collect(),
    );
    let entity = scene.spawn_named("cloth")?;
    for (name, value) in [
        (CLOTH_COMPONENT, cloth_component),
        (CLOTH_TET_COMPONENT, tet_component),
        (CLOTH_POSITIONS_COMPONENT, positions),
    ] {
        if let Err(error) = scene.set_component(entity, name, value) {
            return Err(error.into());
        }
    }
    Ok(entity)
}

/// Builds a `cloth.pin_indices` component from explicit vertex indices.
pub fn pin_indices_component(indices: &[usize]) -> ComponentValue {
    ComponentValue::List(
        indices
            .iter()
            .map(|&index| ComponentValue::Int(index as i64))
            .collect(),
    )
}

struct SimEntry {
    spec: ClothSpec,
    mesh: Option<MeshTopology>,
    tet: Option<TetTopology>,
    sim: ClothSim,
    /// Nanoseconds accumulated by [`ClothSystem::step_scene_elapsed`] that did
    /// not yet add up to one solver step for this entity.
    pending_ns: u64,
}

struct ParsedStitches {
    indices: Vec<[usize; 3]>,
    ratios: Vec<f32>,
    stiffness: f32,
}

struct ParsedAttachments {
    indices: Vec<usize>,
    targets: Vec<[f32; 3]>,
    stiffness: f32,
}

struct PreparedCloth {
    spec: ClothSpec,
    mesh: Option<MeshTopology>,
    tet: Option<TetTopology>,
    vertex_count: usize,
    pins: Vec<usize>,
    pin_targets: Option<Vec<[f32; 3]>>,
    impulse: Option<(usize, [f32; 3])>,
    colliders: Vec<ClothCollider>,
    stitches: Option<ParsedStitches>,
    attachments: Option<ParsedAttachments>,
    surface_attachments: Option<Vec<SurfaceAttachment>>,
    stitch_links: Option<Vec<ClothStitchLink>>,
}

enum Advance {
    /// One forced solver step, used by [`ClothSystem::step_scene`].
    Once,
    /// Advance by this much simulation time, keeping the remainder.
    Elapsed(u64),
}

/// Read-only solver state of one cloth/tet entity, for rendering and runtime coupling.
#[derive(Clone, Debug)]
pub struct ClothEntityState {
    /// Scene entity that owns this simulation.
    pub entity: EntityId,
    /// Current vertex positions in metres.
    pub positions_m: Vec<[f32; 3]>,
    /// Current vertex velocities in metres per second.
    pub velocities_m_s: Vec<[f32; 3]>,
    /// Per-vertex masses in kilograms.
    pub masses_kg: Vec<f32>,
    /// Triangle surface faces (authored triangles or tet boundary faces).
    pub faces: Vec<[usize; 3]>,
    /// Rest vertex positions in metres.
    pub rest_positions_m: Vec<[f32; 3]>,
    /// Downward gravity magnitude in mm/s².
    pub gravity_mm_s2: i64,
    /// Fixed solver step in nanoseconds.
    pub dt_ns: u64,
    /// Elapsed time not yet adding up to a solver step.
    pub pending_ns: u64,
}

/// Deterministic fixed-step cloth runtime for all `cloth` entities in a scene.
pub struct ClothSystem {
    network: Network,
    sims: BTreeMap<EntityId, SimEntry>,
}

impl Default for ClothSystem {
    fn default() -> Self {
        Self::new(Network::gradient_descent(4.0))
    }
}

impl ClothSystem {
    /// Creates a system using `network` when new cloth entities appear.
    #[must_use]
    pub fn new(network: Network) -> Self {
        Self {
            network,
            sims: BTreeMap::new(),
        }
    }

    /// Number of live cloth simulations.
    #[must_use]
    pub fn sim_count(&self) -> usize {
        self.sims.len()
    }

    /// Read-only states of every live cloth/tet simulation, in entity order.
    #[must_use]
    pub fn entity_states(&self) -> Vec<ClothEntityState> {
        self.sims
            .iter()
            .map(|(&entity, entry)| ClothEntityState {
                entity,
                positions_m: entry.sim.positions(),
                velocities_m_s: entry.sim.velocities(),
                masses_kg: entry.sim.vertex_masses(),
                faces: entry.sim.faces(),
                rest_positions_m: entry.sim.rest_positions(),
                gravity_mm_s2: entry.spec.gravity_mm_s2,
                dt_ns: entry.spec.dt_ns,
                pending_ns: entry.pending_ns,
            })
            .collect()
    }

    /// Advances every cloth entity in `scene` by exactly one solver step and
    /// rewrites `cloth.positions`.
    ///
    /// This is the manual single-step entry; it clears any fractional elapsed
    /// time previously kept by [`ClothSystem::step_scene_elapsed`]. For a
    /// fixed-rate scene loop use `step_scene_elapsed` (or the [`System`] impl,
    /// which passes the scene clock's `delta_ns`).
    ///
    /// All specs, optional pin targets, and optional impulse directives are
    /// validated before any solver or scene state changes. Returns the number
    /// of stepped cloth entities.
    pub fn step_scene(&mut self, scene: &mut Scene) -> Result<usize, ClothError> {
        self.step_scene_inner(scene, Advance::Once, &[], &BTreeMap::new())
    }

    /// Advances every cloth entity by `elapsed_ns` of simulation time.
    ///
    /// Each entity owns a fixed solver step (`ClothSpec::dt_ns`). Elapsed time
    /// is accumulated per entity; one call runs `floor((pending + elapsed) /
    /// dt_ns)` solver steps and keeps the remainder for the next call. Time
    /// before a full step performs validation and may build a new simulation,
    /// but does not touch positions or consume a queued impulse.
    ///
    /// More than [`MAX_CLOTH_SUBSTEPS`] required steps for any entity is an
    /// error and leaves both the system and the scene unchanged.
    pub fn step_scene_elapsed(
        &mut self,
        scene: &mut Scene,
        elapsed_ns: u64,
    ) -> Result<usize, ClothError> {
        self.step_scene_inner(scene, Advance::Elapsed(elapsed_ns), &[], &BTreeMap::new())
    }

    /// Like [`ClothSystem::step_scene_elapsed`], appending caller-supplied SDF
    /// colliders to every cloth entity for this call.
    ///
    /// Extra colliders are validated up front, added after the entity's
    /// `cloth.colliders` component, and are not persisted: the caller recomputes
    /// them each step (for example from moving world bodies). They do not enter
    /// `state_text` snapshots.
    pub fn step_scene_elapsed_with_colliders(
        &mut self,
        scene: &mut Scene,
        elapsed_ns: u64,
        extra_colliders: &[ClothCollider],
    ) -> Result<usize, ClothError> {
        self.step_scene_inner(
            scene,
            Advance::Elapsed(elapsed_ns),
            extra_colliders,
            &BTreeMap::new(),
        )
    }

    /// Like [`ClothSystem::step_scene_elapsed_with_colliders`], also accepting
    /// per-entity dynamic attachment targets for entities carrying
    /// `cloth.surface_attachments`.
    ///
    /// Entities without that component ignore any override entry. An entity
    /// with a non-empty `cloth.surface_attachments` component requires an
    /// override entry; otherwise the call fails before stepping.
    pub fn step_scene_elapsed_with_colliders_and_attachments(
        &mut self,
        scene: &mut Scene,
        elapsed_ns: u64,
        extra_colliders: &[ClothCollider],
        attachment_overrides: &BTreeMap<EntityId, ClothAttachmentOverride>,
    ) -> Result<usize, ClothError> {
        self.step_scene_inner(
            scene,
            Advance::Elapsed(elapsed_ns),
            extra_colliders,
            attachment_overrides,
        )
    }

    fn step_scene_inner(
        &mut self,
        scene: &mut Scene,
        advance: Advance,
        extra_colliders: &[ClothCollider],
        attachment_overrides: &BTreeMap<EntityId, ClothAttachmentOverride>,
    ) -> Result<usize, ClothError> {
        for collider in extra_colliders {
            collider
                .validate()
                .map_err(|error| ClothError::Invalid(format!("extra collider: {error}")))?;
        }
        let ids = scene.entities_with_component(CLOTH_COMPONENT)?;
        if ids.is_empty() {
            self.sims.clear();
            return Ok(0);
        }
        let mut prepared: BTreeMap<EntityId, PreparedCloth> = BTreeMap::new();
        for &id in &ids {
            let value = scene
                .get_component(id, CLOTH_COMPONENT)?
                .ok_or_else(|| ClothError::Invalid(format!("entity {id} lost cloth component")))?;
            let spec = ClothSpec::from_component(value)?;
            let mesh = match scene.get_component(id, CLOTH_MESH_COMPONENT)? {
                Some(value) => Some(MeshTopology::from_component(value)?),
                None => None,
            };
            let tet = match scene.get_component(id, CLOTH_TET_COMPONENT)? {
                Some(value) => Some(TetTopology::from_component(value)?),
                None => None,
            };
            if mesh.is_some() && tet.is_some() {
                return Err(ClothError::Invalid(format!(
                    "entity {id} cannot carry both {CLOTH_MESH_COMPONENT} and {CLOTH_TET_COMPONENT}"
                )));
            }
            let vertex_count = match (&mesh, &tet) {
                (Some(topology), _) => topology.vertex_count(),
                (_, Some(topology)) => topology.vertex_count(),
                (None, None) => spec.vertex_count(),
            };
            let pins = resolve_pin_indices(scene, id, &spec, mesh.as_ref(), vertex_count)?;
            let pin_targets = match scene.get_component(id, CLOTH_PINS_COMPONENT)? {
                Some(value) => Some(parse_pin_targets(value, pins.len())?),
                None => None,
            };
            let impulse = match scene.get_component(id, CLOTH_IMPULSE_COMPONENT)? {
                Some(value) => Some(parse_impulse(value, vertex_count)?),
                None => None,
            };
            let colliders = match scene.get_component(id, CLOTH_COLLIDERS_COMPONENT)? {
                Some(value) => parse_colliders(value)?,
                None => Vec::new(),
            };
            let stitches = match scene.get_component(id, CLOTH_STITCHES_COMPONENT)? {
                Some(value) => Some(parse_stitches(value, vertex_count)?),
                None => None,
            };
            let attachments = match scene.get_component(id, CLOTH_ATTACHMENTS_COMPONENT)? {
                Some(value) => Some(parse_attachments(value, vertex_count)?),
                None => None,
            };
            let surface_attachments =
                match scene.get_component(id, CLOTH_SURFACE_ATTACHMENTS_COMPONENT)? {
                    Some(value) => Some(parse_surface_attachments(value, vertex_count)?),
                    None => None,
                };
            if attachments.is_some() && surface_attachments.is_some() {
                return Err(ClothError::Invalid(format!(
                    "entity {id} cannot carry both {CLOTH_ATTACHMENTS_COMPONENT} and {CLOTH_SURFACE_ATTACHMENTS_COMPONENT}"
                )));
            }
            let stitch_links = match scene.get_component(id, CLOTH_STITCH_LINKS_COMPONENT)? {
                Some(value) => Some(parse_stitch_links(value, vertex_count)?),
                None => None,
            };
            prepared.insert(
                id,
                PreparedCloth {
                    spec,
                    mesh,
                    tet,
                    vertex_count,
                    pins,
                    pin_targets,
                    impulse,
                    colliders,
                    stitches,
                    attachments,
                    surface_attachments,
                    stitch_links,
                },
            );
        }
        for (&id, cloth) in &prepared {
            let Some(links) = &cloth.stitch_links else {
                continue;
            };
            for (slot, link) in links.iter().enumerate() {
                if link.target_entity == id {
                    return Err(ClothError::Invalid(format!(
                        "{CLOTH_STITCH_LINKS_COMPONENT}[{slot}] on entity {id} must target another entity"
                    )));
                }
                let Some(target) = prepared.get(&link.target_entity) else {
                    return Err(ClothError::Invalid(format!(
                        "{CLOTH_STITCH_LINKS_COMPONENT}[{slot}] on entity {id} targets missing entity {}",
                        link.target_entity
                    )));
                };
                if link
                    .target_pair
                    .iter()
                    .any(|&index| index >= target.vertex_count)
                {
                    return Err(ClothError::Invalid(format!(
                        "{CLOTH_STITCH_LINKS_COMPONENT}[{slot}] on entity {id} target vertices out of range ({})",
                        target.vertex_count
                    )));
                }
            }
        }
        // Plan every entity's step count before mutating live state: an
        // over-budget elapsed time or a rebuild failure must be atomic.
        let mut plans: BTreeMap<EntityId, (usize, u64, bool)> = BTreeMap::new();
        for (&id, cloth) in &prepared {
            let existing = self.sims.get(&id);
            let needs_build = existing.is_none_or(|entry| {
                entry.spec != cloth.spec || entry.mesh != cloth.mesh || entry.tet != cloth.tet
            });
            let prior_pending = if needs_build {
                0
            } else {
                existing.map_or(0, |entry| entry.pending_ns)
            };
            let (steps, pending_ns) = match advance {
                Advance::Once => (1, 0),
                Advance::Elapsed(elapsed_ns) => {
                    let total = prior_pending.checked_add(elapsed_ns).ok_or_else(|| {
                        ClothError::Invalid("cloth elapsed_ns overflowed accumulator".to_owned())
                    })?;
                    let steps = total / cloth.spec.dt_ns;
                    if steps > MAX_CLOTH_SUBSTEPS {
                        return Err(ClothError::Invalid(format!(
                            "cloth elapsed_ns requires {steps} substeps (max {MAX_CLOTH_SUBSTEPS})"
                        )));
                    }
                    (steps as usize, total % cloth.spec.dt_ns)
                }
            };
            plans.insert(id, (steps, pending_ns, needs_build));
        }
        // Prebuild every new/changed simulation before touching live state.
        let mut pending_sims = Vec::new();
        for (&id, cloth) in &prepared {
            let needs_build = plans.get(&id).is_some_and(|plan| plan.2);
            if needs_build {
                let sim = match (&cloth.tet, &cloth.mesh) {
                    (Some(tet), _) => tet.build_sim(&cloth.spec, &self.network)?,
                    (None, Some(mesh)) => mesh.build_sim(&cloth.spec, &self.network)?,
                    (None, None) => cloth.spec.build_grid_sim(&self.network)?,
                };
                let pending_ns = plans.get(&id).map_or(0, |plan| plan.1);
                pending_sims.push((
                    id,
                    cloth.spec.clone(),
                    cloth.mesh.clone(),
                    cloth.tet.clone(),
                    sim,
                    pending_ns,
                ));
            }
        }
        self.sims.retain(|id, _| prepared.contains_key(id));
        for (id, spec, mesh, tet, sim, pending_ns) in pending_sims {
            self.sims.insert(
                id,
                SimEntry {
                    spec,
                    mesh,
                    tet,
                    sim,
                    pending_ns,
                },
            );
        }
        let mut consumed_impulses = Vec::new();
        let mut stepped_entities = 0;
        for &id in &ids {
            let cloth = prepared
                .get(&id)
                .ok_or_else(|| ClothError::Invalid(format!("missing prepared cloth for {id}")))?;
            let (steps, pending_ns) = plans
                .get(&id)
                .map(|plan| (plan.0, plan.1))
                .ok_or_else(|| ClothError::Invalid(format!("missing cloth plan for {id}")))?;
            let entry = self
                .sims
                .get_mut(&id)
                .ok_or_else(|| ClothError::Invalid(format!("missing sim for {id}")))?;
            entry.pending_ns = pending_ns;
            if steps == 0 {
                continue;
            }
            let rest_mm = match (&cloth.tet, &cloth.mesh) {
                (Some(tet), _) => tet.vertices_mm.clone(),
                (None, Some(mesh)) => mesh.vertices_mm.clone(),
                (None, None) => cloth.spec.rest_positions_mm()?,
            };
            let targets: Vec<[f32; 3]> = match &cloth.pin_targets {
                Some(targets) => targets.clone(),
                None => cloth
                    .pins
                    .iter()
                    .map(|&index| mm_to_m(rest_mm[index]))
                    .collect(),
            };
            entry
                .sim
                .set_pins(&cloth.pins, &targets)
                .map_err(ClothError::Solver)?;
            match &cloth.stitches {
                Some(stitches) => entry
                    .sim
                    .set_stitches(&stitches.indices, &stitches.ratios, stitches.stiffness)
                    .map_err(ClothError::Solver)?,
                None => entry
                    .sim
                    .set_stitches(&[], &[], 0.0)
                    .map_err(ClothError::Solver)?,
            }
            match (&cloth.surface_attachments, attachment_overrides.get(&id)) {
                (Some(items), Some(overrides)) => {
                    if items.is_empty() {
                        entry
                            .sim
                            .set_attachments(&[], &[], 0.0)
                            .map_err(ClothError::Solver)?;
                    } else {
                        entry
                            .sim
                            .set_attachments(
                                &overrides.indices,
                                &overrides.targets,
                                overrides.stiffness,
                            )
                            .map_err(ClothError::Solver)?;
                    }
                }
                (Some(items), None) if items.is_empty() => entry
                    .sim
                    .set_attachments(&[], &[], 0.0)
                    .map_err(ClothError::Solver)?,
                (Some(_), None) => {
                    return Err(ClothError::Invalid(format!(
                        "entity {id} has {CLOTH_SURFACE_ATTACHMENTS_COMPONENT} but no resolved attachment override"
                    )));
                }
                (None, _) => match &cloth.attachments {
                    Some(attachments) => entry
                        .sim
                        .set_attachments(
                            &attachments.indices,
                            &attachments.targets,
                            attachments.stiffness,
                        )
                        .map_err(ClothError::Solver)?,
                    None => entry
                        .sim
                        .set_attachments(&[], &[], 0.0)
                        .map_err(ClothError::Solver)?,
                },
            }
            let mut combined = cloth.colliders.clone();
            combined.extend_from_slice(extra_colliders);
            entry
                .sim
                .set_colliders(&combined)
                .map_err(ClothError::Solver)?;
            if let Some((vertex, delta)) = cloth.impulse {
                entry
                    .sim
                    .apply_velocity_impulse(vertex, delta)
                    .map_err(ClothError::Solver)?;
                consumed_impulses.push(id);
            }
            for _ in 0..steps {
                entry.sim.step().map_err(ClothError::Solver)?;
            }
            let component = positions_component(&entry.sim.positions());
            scene.set_component(id, CLOTH_POSITIONS_COMPONENT, component)?;
            stepped_entities += 1;
        }
        for id in consumed_impulses {
            scene.remove_component(id, CLOTH_IMPULSE_COMPONENT)?;
        }
        apply_stitch_links(scene, &prepared, &mut self.sims)?;
        Ok(stepped_entities)
    }

    /// Deterministic text snapshot of all cloth solver states.
    ///
    /// Saved and restored by scene-runtime checkpoints; also usable directly
    /// for `trit-runtime` session checkpoints.
    #[must_use]
    pub fn state_text(&self) -> String {
        self.encode_state()
    }

    /// Restores state previously captured by [`ClothSystem::state_text`].
    ///
    /// Parses every simulation before replacing the live map, so a malformed
    /// state leaves the system untouched.
    pub fn load_state_text(&mut self, state: &str) -> Result<(), String> {
        let decoded = self.decode_state(state)?;
        self.sims = decoded;
        Ok(())
    }

    /// Checks that `state` is a well-formed cloth system snapshot.
    pub fn validate_state_text(state: &str) -> Result<(), String> {
        Self::default().decode_state(state).map(|_| ())
    }

    fn encode_state(&self) -> String {
        let mut out = String::from("trit-cloth-system 4\n");
        for (id, entry) in &self.sims {
            if entry.pending_ns != 0 {
                out.push_str(&format!("pending {} {}\n", id, entry.pending_ns));
            }
        }
        for (id, entry) in &self.sims {
            match (&entry.tet, &entry.mesh) {
                (Some(tet), _) => {
                    out.push_str(&format!(
                        "sim {} tet {} {} {} {} {} {} {} {} {}\n",
                        id,
                        entry.spec.res,
                        entry.spec.side_mm,
                        entry.spec.height_mm,
                        entry.spec.iterations,
                        entry.spec.dt_ns,
                        entry.spec.gravity_mm_s2,
                        u8::from(entry.spec.pin_row),
                        tet.vertices_mm.len(),
                        tet.tets.len()
                    ));
                    for p in &tet.vertices_mm {
                        out.push_str(&format!("v {} {} {}\n", p[0], p[1], p[2]));
                    }
                    for tet in &tet.tets {
                        out.push_str(&format!("t {} {} {} {}\n", tet[0], tet[1], tet[2], tet[3]));
                    }
                }
                (None, Some(mesh)) => {
                    out.push_str(&format!(
                        "sim {} mesh {} {} {} {} {} {} {} {} {}\n",
                        id,
                        entry.spec.res,
                        entry.spec.side_mm,
                        entry.spec.height_mm,
                        entry.spec.iterations,
                        entry.spec.dt_ns,
                        entry.spec.gravity_mm_s2,
                        u8::from(entry.spec.pin_row),
                        mesh.vertices_mm.len(),
                        mesh.faces.len()
                    ));
                    for p in &mesh.vertices_mm {
                        out.push_str(&format!("v {} {} {}\n", p[0], p[1], p[2]));
                    }
                    for face in &mesh.faces {
                        out.push_str(&format!("f {} {} {}\n", face[0], face[1], face[2]));
                    }
                }
                (None, None) => {
                    out.push_str(&format!(
                        "sim {} grid {} {} {} {} {} {} {}\n",
                        id,
                        entry.spec.res,
                        entry.spec.side_mm,
                        entry.spec.height_mm,
                        entry.spec.iterations,
                        entry.spec.dt_ns,
                        entry.spec.gravity_mm_s2,
                        u8::from(entry.spec.pin_row)
                    ));
                }
            }
            out.push_str(&entry.sim.snapshot_text());
            out.push_str("end\n");
        }
        out
    }

    fn decode_state(&self, text: &str) -> Result<BTreeMap<EntityId, SimEntry>, String> {
        let mut lines = text.lines();
        let version = match lines.next() {
            Some("trit-cloth-system 1") => 1,
            Some("trit-cloth-system 2") => 2,
            Some("trit-cloth-system 3") => 3,
            Some("trit-cloth-system 4") => 4,
            _ => return Err("bad cloth system state header".to_owned()),
        };
        let all: Vec<&str> = lines.collect();
        let mut index = 0;
        let mut sims = BTreeMap::new();
        let mut pending_by_entity: BTreeMap<EntityId, u64> = BTreeMap::new();
        while index < all.len() {
            let line = all[index].trim_end();
            if line.is_empty() {
                index += 1;
                continue;
            }
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.first() == Some(&"pending") {
                if version < 3 {
                    return Err("cloth pending_ns line requires state version 3".to_owned());
                }
                if tokens.len() != 3 {
                    return Err(format!("bad cloth pending line: {line}"));
                }
                let pending_id = EntityId::new(
                    tokens[1]
                        .parse::<u64>()
                        .map_err(|_| "bad cloth pending entity id".to_owned())?,
                )
                .ok_or_else(|| "cloth pending entity id must be non-zero".to_owned())?;
                let pending_ns = tokens[2]
                    .parse::<u64>()
                    .map_err(|_| "bad cloth pending ns".to_owned())?;
                if pending_by_entity.insert(pending_id, pending_ns).is_some() {
                    return Err("duplicate cloth pending entry".to_owned());
                }
                index += 1;
                continue;
            }
            if tokens.first() != Some(&"sim") {
                return Err(format!("bad cloth system sim header: {line}"));
            }
            let id = EntityId::new(
                tokens
                    .get(1)
                    .ok_or_else(|| "cloth sim header missing entity id".to_owned())?
                    .parse::<u64>()
                    .map_err(|_| "bad cloth entity id".to_owned())?,
            )
            .ok_or_else(|| "cloth entity id must be non-zero".to_owned())?;
            let parse_i64 = |slot: usize, tokens: &[&str]| -> Result<i64, String> {
                tokens
                    .get(slot)
                    .ok_or_else(|| "cloth sim header truncated".to_owned())?
                    .parse::<i64>()
                    .map_err(|_| format!("bad cloth spec field {}", tokens[slot]))
            };
            let parse_spec = |offset: usize, tokens: &[&str]| -> Result<ClothSpec, String> {
                let res = u32::try_from(parse_i64(offset, tokens)?)
                    .map_err(|_| "cloth res out of range".to_owned())?;
                let iterations = u32::try_from(parse_i64(offset + 3, tokens)?)
                    .map_err(|_| "cloth iterations out of range".to_owned())?;
                let dt_ns = u64::try_from(parse_i64(offset + 4, tokens)?)
                    .map_err(|_| "cloth dt_ns out of range".to_owned())?;
                let pin_row = match tokens[offset + 6] {
                    "0" => false,
                    "1" => true,
                    _ => return Err("bad cloth pin_row flag".to_owned()),
                };
                let spec = ClothSpec {
                    res,
                    side_mm: parse_i64(offset + 1, tokens)?,
                    height_mm: parse_i64(offset + 2, tokens)?,
                    iterations,
                    dt_ns,
                    gravity_mm_s2: parse_i64(offset + 5, tokens)?,
                    pin_row,
                };
                spec.validate().map_err(|error| error.to_string())?;
                Ok(spec)
            };
            let (spec, mesh, tet) = if version == 1 {
                if tokens.len() != 9 {
                    return Err(format!("bad cloth system sim header: {line}"));
                }
                (parse_spec(2, &tokens)?, None, None)
            } else {
                match tokens.get(2).copied() {
                    Some("grid") => {
                        if tokens.len() != 10 {
                            return Err(format!("bad cloth system sim header: {line}"));
                        }
                        (parse_spec(3, &tokens)?, None, None)
                    }
                    Some("mesh") => {
                        if tokens.len() != 12 {
                            return Err(format!("bad cloth system mesh header: {line}"));
                        }
                        let spec = parse_spec(3, &tokens)?;
                        let nv = usize::try_from(parse_i64(10, &tokens)?)
                            .map_err(|_| "cloth mesh vertex count out of range".to_owned())?;
                        let nf = usize::try_from(parse_i64(11, &tokens)?)
                            .map_err(|_| "cloth mesh face count out of range".to_owned())?;
                        if nv == 0 || nv > MAX_CLOTH_VERTICES || nf == 0 || nf > MAX_CLOTH_FACES {
                            return Err("cloth mesh counts out of range".to_owned());
                        }
                        index += 1;
                        let mut vertices = Vec::with_capacity(nv);
                        for _ in 0..nv {
                            let vline = all.get(index).ok_or_else(|| {
                                "cloth mesh state truncated in vertices".to_owned()
                            })?;
                            let parts: Vec<&str> = vline.split_whitespace().collect();
                            if parts.first() != Some(&"v") || parts.len() != 4 {
                                return Err(format!("bad cloth mesh vertex line: {vline}"));
                            }
                            vertices.push([
                                parts[1]
                                    .parse()
                                    .map_err(|_| "bad cloth mesh vertex".to_owned())?,
                                parts[2]
                                    .parse()
                                    .map_err(|_| "bad cloth mesh vertex".to_owned())?,
                                parts[3]
                                    .parse()
                                    .map_err(|_| "bad cloth mesh vertex".to_owned())?,
                            ]);
                            index += 1;
                        }
                        let mut faces = Vec::with_capacity(nf);
                        for _ in 0..nf {
                            let fline = all
                                .get(index)
                                .ok_or_else(|| "cloth mesh state truncated in faces".to_owned())?;
                            let parts: Vec<&str> = fline.split_whitespace().collect();
                            if parts.first() != Some(&"f") || parts.len() != 4 {
                                return Err(format!("bad cloth mesh face line: {fline}"));
                            }
                            let parse = |slot: usize| -> Result<usize, String> {
                                parts[slot]
                                    .parse()
                                    .map_err(|_| "bad cloth mesh face".to_owned())
                            };
                            faces.push([parse(1)?, parse(2)?, parse(3)?]);
                            index += 1;
                        }
                        let topology = MeshTopology::new(vertices, faces)
                            .map_err(|error| error.to_string())?;
                        (spec, Some(topology), None)
                    }
                    Some("tet") => {
                        if version < 4 {
                            return Err("cloth tet topology requires state version 4".to_owned());
                        }
                        if tokens.len() != 12 {
                            return Err(format!("bad cloth system tet header: {line}"));
                        }
                        let spec = parse_spec(3, &tokens)?;
                        let nv = usize::try_from(parse_i64(10, &tokens)?)
                            .map_err(|_| "cloth tet vertex count out of range".to_owned())?;
                        let nt = usize::try_from(parse_i64(11, &tokens)?)
                            .map_err(|_| "cloth tet count out of range".to_owned())?;
                        if nv == 0 || nv > MAX_CLOTH_VERTICES || nt == 0 || nt > MAX_CLOTH_TETS {
                            return Err("cloth tet counts out of range".to_owned());
                        }
                        index += 1;
                        let mut vertices = Vec::with_capacity(nv);
                        for _ in 0..nv {
                            let vline = all.get(index).ok_or_else(|| {
                                "cloth tet state truncated in vertices".to_owned()
                            })?;
                            let parts: Vec<&str> = vline.split_whitespace().collect();
                            if parts.first() != Some(&"v") || parts.len() != 4 {
                                return Err(format!("bad cloth tet vertex line: {vline}"));
                            }
                            vertices.push([
                                parts[1]
                                    .parse()
                                    .map_err(|_| "bad cloth tet vertex".to_owned())?,
                                parts[2]
                                    .parse()
                                    .map_err(|_| "bad cloth tet vertex".to_owned())?,
                                parts[3]
                                    .parse()
                                    .map_err(|_| "bad cloth tet vertex".to_owned())?,
                            ]);
                            index += 1;
                        }
                        let mut tets = Vec::with_capacity(nt);
                        for _ in 0..nt {
                            let tline = all
                                .get(index)
                                .ok_or_else(|| "cloth tet state truncated in tets".to_owned())?;
                            let parts: Vec<&str> = tline.split_whitespace().collect();
                            if parts.first() != Some(&"t") || parts.len() != 5 {
                                return Err(format!("bad cloth tet element line: {tline}"));
                            }
                            let parse = |slot: usize| -> Result<usize, String> {
                                parts[slot]
                                    .parse()
                                    .map_err(|_| "bad cloth tet element".to_owned())
                            };
                            tets.push([parse(1)?, parse(2)?, parse(3)?, parse(4)?]);
                            index += 1;
                        }
                        let topology =
                            TetTopology::new(vertices, tets).map_err(|error| error.to_string())?;
                        (spec, None, Some(topology))
                    }
                    _ => return Err(format!("bad cloth system sim header: {line}")),
                }
            };
            // Grid headers are followed directly by the snapshot; mesh/tet
            // headers already advanced `index` past their topology lines.
            let snapshot_start = if version == 1 {
                index + 1
            } else {
                match tokens.get(2).copied() {
                    Some("grid") => index + 1,
                    _ => index,
                }
            };
            let start = snapshot_start;
            index = start;
            while index < all.len() && all[index] != "end" {
                index += 1;
            }
            if index >= all.len() {
                return Err("cloth system state missing end marker".to_owned());
            }
            let mut snapshot = String::new();
            for line in &all[start..index] {
                snapshot.push_str(line);
                snapshot.push('\n');
            }
            index += 1;
            let mut sim = match (&tet, &mesh) {
                (Some(topology), _) => topology
                    .build_sim(&spec, &self.network)
                    .map_err(|error| error.to_string())?,
                (None, Some(topology)) => topology
                    .build_sim(&spec, &self.network)
                    .map_err(|error| error.to_string())?,
                (None, None) => spec
                    .build_grid_sim(&self.network)
                    .map_err(|error| error.to_string())?,
            };
            sim.restore_snapshot_text(&snapshot)?;
            let pending_ns = pending_by_entity.remove(&id).unwrap_or(0);
            if pending_ns >= spec.dt_ns {
                return Err(format!(
                    "cloth pending ns {pending_ns} must be below dt_ns {}",
                    spec.dt_ns
                ));
            }
            if sims
                .insert(
                    id,
                    SimEntry {
                        spec,
                        mesh,
                        tet,
                        sim,
                        pending_ns,
                    },
                )
                .is_some()
            {
                return Err("duplicate cloth entity in system state".to_owned());
            }
        }
        if !pending_by_entity.is_empty() {
            return Err("cloth pending entry references unknown entity".to_owned());
        }
        Ok(sims)
    }
}

impl System for ClothSystem {
    fn run(&mut self, ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
        self.step_scene_elapsed(ctx.scene, ctx.time.delta_ns)
            .map(|_| ())
            .map_err(|error| SystemError::new(error.to_string()))
    }

    fn save_state(&self) -> Option<String> {
        Some(self.encode_state())
    }

    fn load_state(&mut self, state: &str) -> Result<(), String> {
        self.load_state_text(state)
    }
}

/// Registers `system` in a [`SceneRuntime`]'s `Update` stage.
pub fn add_cloth_system(runtime: &mut SceneRuntime, system: ClothSystem) -> Result<(), ClothError> {
    runtime
        .schedule_mut()
        .add_system(Stage::Update, CLOTH_SYSTEM_NAME, Box::new(system))?;
    Ok(())
}

/// Records `frames` deterministic steps of `system` into a [`SceneReplay`].
///
/// `commands_for(frame, &scene)` supplies per-frame [`SceneReplayCommand`]s
/// (for example editing `cloth.pins` or injecting `cloth.impulse`); commands
/// are applied through the recorder before the cloth closure runs.
pub fn record_cloth_replay<F>(
    scene: &mut Scene,
    system: &mut ClothSystem,
    dt_ns: u64,
    frames: usize,
    mut commands_for: F,
) -> Result<SceneReplay, ClothError>
where
    F: FnMut(usize, &Scene) -> Vec<SceneReplayCommand>,
{
    let mut recorder = SceneReplayRecorder::new(scene, dt_ns)?;
    let mut step_error = None;
    for frame in 0..frames {
        let commands = commands_for(frame, scene);
        recorder.step_with(scene, &commands, |scene, dt_ns| {
            if step_error.is_none() {
                if let Err(error) = system.step_scene_elapsed(scene, dt_ns) {
                    step_error = Some(error);
                }
            }
        })?;
        if let Some(error) = step_error {
            return Err(error);
        }
    }
    Ok(recorder.finish())
}

/// Plays `replay` with `system` as the per-frame cloth closure.
///
/// Returns the replay report; call [`SceneReplayReport::is_clean`] to check
/// for divergence. Any cloth error encountered during playback is returned as
/// `Err` after playback finishes.
pub fn play_cloth_replay(
    replay: &SceneReplay,
    system: &mut ClothSystem,
) -> Result<SceneReplayReport, ClothError> {
    let mut step_error = None;
    let report = replay.play_with(|scene, dt_ns| {
        if step_error.is_none() {
            if let Err(error) = system.step_scene_elapsed(scene, dt_ns) {
                step_error = Some(error);
            }
        }
    })?;
    if let Some(error) = step_error {
        return Err(error);
    }
    Ok(report)
}

fn parse_vec3i_list(
    value: &ComponentValue,
    expected: usize,
    what: &str,
) -> Result<Vec<[f32; 3]>, ClothError> {
    let ComponentValue::List(items) = value else {
        return Err(ClothError::Invalid(format!("{what} must be a list")));
    };
    if items.len() != expected {
        return Err(ClothError::Invalid(format!(
            "{what} must have {expected} entries, got {}",
            items.len()
        )));
    }
    let mut out = Vec::with_capacity(expected);
    for item in items {
        let ComponentValue::Vec3i(p) = item else {
            return Err(ClothError::Invalid(format!("{what} entries must be vec3i")));
        };
        out.push([
            p[0] as f32 / 1000.0,
            p[1] as f32 / 1000.0,
            p[2] as f32 / 1000.0,
        ]);
    }
    Ok(out)
}

fn parse_pin_targets(value: &ComponentValue, expected: usize) -> Result<Vec<[f32; 3]>, ClothError> {
    parse_vec3i_list(value, expected, CLOTH_PINS_COMPONENT)
}

fn resolve_pin_indices(
    scene: &Scene,
    entity: EntityId,
    spec: &ClothSpec,
    mesh: Option<&MeshTopology>,
    vertex_count: usize,
) -> Result<Vec<usize>, ClothError> {
    if let Some(value) = scene.get_component(entity, CLOTH_PIN_INDICES_COMPONENT)? {
        let ComponentValue::List(items) = value else {
            return Err(ClothError::Invalid(
                "cloth.pin_indices must be a list".to_owned(),
            ));
        };
        if items.len() > MAX_CLOTH_VERTICES {
            return Err(ClothError::Invalid(format!(
                "cloth.pin_indices has too many entries (max {MAX_CLOTH_VERTICES})"
            )));
        }
        let mut pins = Vec::with_capacity(items.len());
        let mut seen = std::collections::BTreeSet::new();
        for item in items {
            let ComponentValue::Int(value) = item else {
                return Err(ClothError::Invalid(
                    "cloth.pin_indices entries must be integers".to_owned(),
                ));
            };
            let index = usize::try_from(*value).map_err(|_| {
                ClothError::Invalid("cloth.pin_indices has a negative index".to_owned())
            })?;
            if index >= vertex_count {
                return Err(ClothError::Invalid(format!(
                    "cloth.pin_indices entry {index} out of range ({vertex_count})"
                )));
            }
            if !seen.insert(index) {
                return Err(ClothError::Invalid(format!(
                    "cloth.pin_indices repeats vertex {index}"
                )));
            }
            pins.push(index);
        }
        return Ok(pins);
    }
    if mesh.is_some() || !spec.pin_row {
        Ok(Vec::new())
    } else {
        Ok(grid_pin_row(spec.res as usize))
    }
}

fn parse_impulse(
    value: &ComponentValue,
    vertex_count: usize,
) -> Result<(usize, [f32; 3]), ClothError> {
    let ComponentValue::Map(map) = value else {
        return Err(ClothError::Invalid(
            "cloth.impulse must be a map".to_owned(),
        ));
    };
    check_map_keys(map, &["vertex", "velocity_mm_s"], CLOTH_IMPULSE_COMPONENT)?;
    let vertex = match map.get("vertex") {
        Some(ComponentValue::Int(v)) => usize::try_from(*v)
            .map_err(|_| ClothError::Invalid("cloth.impulse.vertex out of range".to_owned()))?,
        _ => {
            return Err(ClothError::Invalid(
                "cloth.impulse.vertex must be an integer".to_owned(),
            ));
        }
    };
    let velocity = match map.get("velocity_mm_s") {
        Some(ComponentValue::Vec3i(v)) => [
            v[0] as f32 / 1000.0,
            v[1] as f32 / 1000.0,
            v[2] as f32 / 1000.0,
        ],
        _ => {
            return Err(ClothError::Invalid(
                "cloth.impulse.velocity_mm_s must be vec3i".to_owned(),
            ));
        }
    };
    if vertex >= vertex_count {
        return Err(ClothError::Invalid(format!(
            "cloth.impulse.vertex {vertex} out of range ({vertex_count})"
        )));
    }
    Ok((vertex, velocity))
}

fn map_int(
    map: &BTreeMap<String, ComponentValue>,
    key: &str,
    what: &str,
) -> Result<i64, ClothError> {
    match map.get(key) {
        Some(ComponentValue::Int(value)) => Ok(*value),
        Some(_) => Err(ClothError::Invalid(format!(
            "{what}.{key} must be an integer"
        ))),
        None => Err(ClothError::Invalid(format!("{what}.{key} is missing"))),
    }
}

fn map_vec3(
    map: &BTreeMap<String, ComponentValue>,
    key: &str,
    what: &str,
) -> Result<[i64; 3], ClothError> {
    match map.get(key) {
        Some(ComponentValue::Vec3i(value)) => Ok(*value),
        Some(_) => Err(ClothError::Invalid(format!("{what}.{key} must be vec3i"))),
        None => Err(ClothError::Invalid(format!("{what}.{key} is missing"))),
    }
}

fn mm_value_to_m(value: i64) -> f32 {
    value as f32 / 1000.0
}

fn map_float(
    map: &BTreeMap<String, ComponentValue>,
    key: &str,
    what: &str,
) -> Result<f64, ClothError> {
    match map.get(key) {
        Some(ComponentValue::Float(value)) if value.is_finite() => Ok(*value),
        Some(ComponentValue::Float(_)) => {
            Err(ClothError::Invalid(format!("{what}.{key} must be finite")))
        }
        Some(ComponentValue::Int(value)) => Ok(*value as f64),
        Some(_) => Err(ClothError::Invalid(format!(
            "{what}.{key} must be a number"
        ))),
        None => Err(ClothError::Invalid(format!("{what}.{key} is missing"))),
    }
}

fn inverse_mass(mass: f32) -> f32 {
    if mass.is_finite() && mass > 0.0 {
        1.0 / mass
    } else {
        0.0
    }
}

fn apply_stitch_links(
    scene: &mut Scene,
    prepared: &BTreeMap<EntityId, PreparedCloth>,
    sims: &mut BTreeMap<EntityId, SimEntry>,
) -> Result<(), ClothError> {
    let has_links = prepared.values().any(|cloth| {
        cloth
            .stitch_links
            .as_ref()
            .is_some_and(|links| !links.is_empty())
    });
    if !has_links {
        return Ok(());
    }
    let mut positions: BTreeMap<EntityId, Vec<[f32; 3]>> = BTreeMap::new();
    let mut masses: BTreeMap<EntityId, Vec<f32>> = BTreeMap::new();
    for &id in prepared.keys() {
        let Some(entry) = sims.get(&id) else {
            continue;
        };
        positions.insert(id, entry.sim.positions());
        masses.insert(id, entry.sim.vertex_masses());
    }
    let mut moves: BTreeMap<EntityId, Vec<(usize, [f32; 3])>> = BTreeMap::new();
    for (&id, cloth) in prepared {
        let Some(links) = &cloth.stitch_links else {
            continue;
        };
        let Some(owner_pos) = positions.get(&id) else {
            continue;
        };
        let owner_mass = masses.get(&id);
        for (slot, link) in links.iter().enumerate() {
            let Some(target_pos) = positions.get(&link.target_entity) else {
                return Err(ClothError::Invalid(format!(
                    "stitch link {slot} on entity {id}: target sim missing"
                )));
            };
            let Some(target_mass) = masses.get(&link.target_entity) else {
                return Err(ClothError::Invalid(format!(
                    "stitch link {slot} on entity {id}: target masses missing"
                )));
            };
            let ratio = link.ratio;
            let r = ratio;
            let (j, k) = (link.target_pair[0], link.target_pair[1]);
            let p_i = owner_pos[link.vertex];
            let p_j = target_pos[j];
            let p_k = target_pos[k];
            let target = [
                p_j[0] + (p_k[0] - p_j[0]) * r,
                p_j[1] + (p_k[1] - p_j[1]) * r,
                p_j[2] + (p_k[2] - p_j[2]) * r,
            ];
            let gap = [p_i[0] - target[0], p_i[1] - target[1], p_i[2] - target[2]];
            let inv_i = owner_mass.map_or(0.0, |m| inverse_mass(m[link.vertex]));
            let inv_j = inverse_mass(target_mass[j]);
            let inv_k = inverse_mass(target_mass[k]);
            let denom = inv_i + (1.0 - r) * (1.0 - r) * inv_j + r * r * inv_k;
            if !denom.is_finite() || denom <= 0.0 {
                continue;
            }
            let factor = link.stiffness / denom;
            let lambda = [gap[0] * factor, gap[1] * factor, gap[2] * factor];
            let owner_delta = [-lambda[0] * inv_i, -lambda[1] * inv_i, -lambda[2] * inv_i];
            let j_delta = [
                lambda[0] * (1.0 - r) * inv_j,
                lambda[1] * (1.0 - r) * inv_j,
                lambda[2] * (1.0 - r) * inv_j,
            ];
            let k_delta = [
                lambda[0] * r * inv_k,
                lambda[1] * r * inv_k,
                lambda[2] * r * inv_k,
            ];
            moves
                .entry(id)
                .or_default()
                .push((link.vertex, owner_delta));
            moves
                .entry(link.target_entity)
                .or_default()
                .push((j, j_delta));
            moves
                .entry(link.target_entity)
                .or_default()
                .push((k, k_delta));
        }
    }
    for (entity, list) in moves {
        let Some(entry) = sims.get_mut(&entity) else {
            continue;
        };
        entry
            .sim
            .project_vertex_positions(&list)
            .map_err(ClothError::Solver)?;
        let component = positions_component(&entry.sim.positions());
        scene.set_component(entity, CLOTH_POSITIONS_COMPONENT, component)?;
    }
    Ok(())
}

fn parse_stitches(
    value: &ComponentValue,
    vertex_count: usize,
) -> Result<ParsedStitches, ClothError> {
    let ComponentValue::Map(map) = value else {
        return Err(ClothError::Invalid(
            "cloth.stitches must be a map".to_owned(),
        ));
    };
    check_map_keys(map, &["stiffness", "items"], "cloth.stitches")?;
    let stiffness64 = map_float(map, "stiffness", "cloth.stitches")?;
    let stiffness = stiffness64 as f32;
    if !stiffness.is_finite() || stiffness <= 0.0 {
        return Err(ClothError::Invalid(
            "cloth.stitches.stiffness must be finite and positive".to_owned(),
        ));
    }
    let items = match map.get("items") {
        Some(ComponentValue::List(items)) => items,
        Some(_) => {
            return Err(ClothError::Invalid(
                "cloth.stitches.items must be a list".to_owned(),
            ));
        }
        None => {
            return Err(ClothError::Invalid(
                "cloth.stitches.items is missing".to_owned(),
            ));
        }
    };
    if items.len() > MAX_CLOTH_STITCHES {
        return Err(ClothError::Invalid(format!(
            "cloth.stitches supports at most {MAX_CLOTH_STITCHES} items"
        )));
    }
    let mut indices = Vec::with_capacity(items.len());
    let mut ratios = Vec::with_capacity(items.len());
    for (slot, item) in items.iter().enumerate() {
        let what = format!("cloth.stitches[{slot}]");
        let ComponentValue::Map(item) = item else {
            return Err(ClothError::Invalid(format!("{what} must be a map")));
        };
        check_map_keys(item, &["indices", "ratio"], &what)?;
        let raw = map_vec3(item, "indices", &what)?;
        let mut index = [0usize; 3];
        for (axis, value) in raw.iter().enumerate() {
            if *value < 0 {
                return Err(ClothError::Invalid(format!(
                    "{what}.indices[{axis}] has a negative index"
                )));
            }
            let value = usize::try_from(*value).map_err(|_| {
                ClothError::Invalid(format!("{what}.indices[{axis}] is out of range"))
            })?;
            if value >= vertex_count {
                return Err(ClothError::Invalid(format!(
                    "{what}.indices[{axis}] references vertex {value} out of range ({vertex_count})"
                )));
            }
            index[axis] = value;
        }
        if index[0] == index[1] || index[0] == index[2] || index[1] == index[2] {
            return Err(ClothError::Invalid(format!(
                "{what}.indices must be pairwise distinct"
            )));
        }
        let ratio64 = map_float(item, "ratio", &what)?;
        let ratio = ratio64 as f32;
        if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
            return Err(ClothError::Invalid(format!(
                "{what}.ratio must be finite and in 0..=1"
            )));
        }
        indices.push(index);
        ratios.push(ratio);
    }
    Ok(ParsedStitches {
        indices,
        ratios,
        stiffness,
    })
}

/// Parses a `cloth.stitch_links` component value.
pub fn parse_stitch_links(
    value: &ComponentValue,
    vertex_count: usize,
) -> Result<Vec<ClothStitchLink>, ClothError> {
    let ComponentValue::Map(map) = value else {
        return Err(ClothError::Invalid(
            "cloth.stitch_links must be a map".to_owned(),
        ));
    };
    check_map_keys(map, &["stiffness", "items"], "cloth.stitch_links")?;
    let stiffness64 = map_float(map, "stiffness", "cloth.stitch_links")?;
    let stiffness = stiffness64 as f32;
    if !stiffness.is_finite() || stiffness <= 0.0 || stiffness > 1.0 {
        return Err(ClothError::Invalid(
            "cloth.stitch_links.stiffness must be finite and in (0, 1]".to_owned(),
        ));
    }
    let items = match map.get("items") {
        Some(ComponentValue::List(items)) => items,
        Some(_) => {
            return Err(ClothError::Invalid(
                "cloth.stitch_links.items must be a list".to_owned(),
            ));
        }
        None => {
            return Err(ClothError::Invalid(
                "cloth.stitch_links.items is missing".to_owned(),
            ));
        }
    };
    if items.len() > MAX_CLOTH_STITCH_LINKS {
        return Err(ClothError::Invalid(format!(
            "cloth.stitch_links supports at most {MAX_CLOTH_STITCH_LINKS} items"
        )));
    }
    let mut out = Vec::with_capacity(items.len());
    for (slot, item) in items.iter().enumerate() {
        let what = format!("cloth.stitch_links[{slot}]");
        let ComponentValue::Map(item) = item else {
            return Err(ClothError::Invalid(format!("{what} must be a map")));
        };
        check_map_keys(
            item,
            &["vertex", "target_entity", "target_pair", "ratio"],
            &what,
        )?;
        let raw_vertex = map_int(item, "vertex", &what)?;
        if raw_vertex < 0 {
            return Err(ClothError::Invalid(format!(
                "{what}.vertex has a negative index"
            )));
        }
        let vertex = usize::try_from(raw_vertex)
            .map_err(|_| ClothError::Invalid(format!("{what}.vertex is out of range")))?;
        if vertex >= vertex_count {
            return Err(ClothError::Invalid(format!(
                "{what}.vertex {vertex} out of range ({vertex_count})"
            )));
        }
        let raw_entity = map_int(item, "target_entity", &what)?;
        if raw_entity <= 0 {
            return Err(ClothError::Invalid(format!(
                "{what}.target_entity must be a positive entity id"
            )));
        }
        let target_entity = EntityId(raw_entity as u64);
        let pair = map_vec3(item, "target_pair", &what)?;
        if pair[0] < 0 || pair[1] < 0 || pair[0] == pair[1] {
            return Err(ClothError::Invalid(format!(
                "{what}.target_pair must hold two distinct non-negative indices"
            )));
        }
        let ratio = map_float(item, "ratio", &what)?;
        if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
            return Err(ClothError::Invalid(format!(
                "{what}.ratio must be finite and in 0..=1"
            )));
        }
        out.push(ClothStitchLink {
            vertex,
            target_entity,
            target_pair: [pair[0] as usize, pair[1] as usize],
            ratio: ratio as f32,
            stiffness,
        });
    }
    Ok(out)
}

/// Parses a `cloth.surface_attachments` component value.
///
/// Exposed so runtime adapters can resolve body-local offsets into world-space
/// targets without duplicating component validation.
pub fn parse_surface_attachments(
    value: &ComponentValue,
    vertex_count: usize,
) -> Result<Vec<SurfaceAttachment>, ClothError> {
    parse_surface_attachments_inner(value, Some(vertex_count))
}

/// Parses a `cloth.surface_attachments` value without checking vertex indices.
///
/// Runtime adapters use this before a solver simulation exists, then the cloth
/// step validates the indices once the mesh is built.
pub fn parse_surface_attachments_unchecked(
    value: &ComponentValue,
) -> Result<Vec<SurfaceAttachment>, ClothError> {
    parse_surface_attachments_inner(value, None)
}

fn parse_surface_attachments_inner(
    value: &ComponentValue,
    vertex_count: Option<usize>,
) -> Result<Vec<SurfaceAttachment>, ClothError> {
    let ComponentValue::Map(map) = value else {
        return Err(ClothError::Invalid(
            "cloth.surface_attachments must be a map".to_owned(),
        ));
    };
    check_map_keys(map, &["stiffness", "items"], "cloth.surface_attachments")?;
    let stiffness64 = map_float(map, "stiffness", "cloth.surface_attachments")?;
    let stiffness = stiffness64 as f32;
    if !stiffness.is_finite() || stiffness <= 0.0 {
        return Err(ClothError::Invalid(
            "cloth.surface_attachments.stiffness must be finite and positive".to_owned(),
        ));
    }
    let items = match map.get("items") {
        Some(ComponentValue::List(items)) => items,
        Some(_) => {
            return Err(ClothError::Invalid(
                "cloth.surface_attachments.items must be a list".to_owned(),
            ));
        }
        None => {
            return Err(ClothError::Invalid(
                "cloth.surface_attachments.items is missing".to_owned(),
            ));
        }
    };
    if items.len() > MAX_CLOTH_ATTACHMENTS {
        return Err(ClothError::Invalid(format!(
            "cloth.surface_attachments supports at most {MAX_CLOTH_ATTACHMENTS} items"
        )));
    }
    let mut out = Vec::with_capacity(items.len());
    let mut seen = std::collections::BTreeSet::new();
    for (slot, item) in items.iter().enumerate() {
        let what = format!("cloth.surface_attachments[{slot}]");
        let ComponentValue::Map(item) = item else {
            return Err(ClothError::Invalid(format!("{what} must be a map")));
        };
        check_map_keys(item, &["vertex", "zone", "body", "offset_mm"], &what)?;
        let raw_vertex = map_int(item, "vertex", &what)?;
        if raw_vertex < 0 {
            return Err(ClothError::Invalid(format!(
                "{what}.vertex has a negative index"
            )));
        }
        let vertex = usize::try_from(raw_vertex)
            .map_err(|_| ClothError::Invalid(format!("{what}.vertex is out of range")))?;
        if let Some(vertex_count) = vertex_count {
            if vertex >= vertex_count {
                return Err(ClothError::Invalid(format!(
                    "{what}.vertex {vertex} out of range ({vertex_count})"
                )));
            }
        }
        if !seen.insert(vertex) {
            return Err(ClothError::Invalid(format!(
                "{what}.vertex {vertex} is attached more than once"
            )));
        }
        let zone = map_int(item, "zone", &what)?;
        let body = map_int(item, "body", &what)?;
        if zone <= 0 || body <= 0 {
            return Err(ClothError::Invalid(format!(
                "{what}.zone and .body must be positive ids"
            )));
        }
        let offset = map_vec3(item, "offset_mm", &what)?;
        if offset.iter().any(|value| value.abs() > 1_000_000) {
            return Err(ClothError::Invalid(format!(
                "{what}.offset_mm is outside ±1000000 mm"
            )));
        }
        out.push(SurfaceAttachment {
            vertex,
            zone: zone as u64,
            body: body as u64,
            offset_mm: offset.map(|value| value as f32),
            stiffness,
        });
    }
    Ok(out)
}

fn parse_attachments(
    value: &ComponentValue,
    vertex_count: usize,
) -> Result<ParsedAttachments, ClothError> {
    let ComponentValue::Map(map) = value else {
        return Err(ClothError::Invalid(
            "cloth.attachments must be a map".to_owned(),
        ));
    };
    check_map_keys(map, &["stiffness", "items"], "cloth.attachments")?;
    let stiffness64 = map_float(map, "stiffness", "cloth.attachments")?;
    let stiffness = stiffness64 as f32;
    if !stiffness.is_finite() || stiffness <= 0.0 {
        return Err(ClothError::Invalid(
            "cloth.attachments.stiffness must be finite and positive".to_owned(),
        ));
    }
    let items = match map.get("items") {
        Some(ComponentValue::List(items)) => items,
        Some(_) => {
            return Err(ClothError::Invalid(
                "cloth.attachments.items must be a list".to_owned(),
            ));
        }
        None => {
            return Err(ClothError::Invalid(
                "cloth.attachments.items is missing".to_owned(),
            ));
        }
    };
    if items.len() > MAX_CLOTH_ATTACHMENTS {
        return Err(ClothError::Invalid(format!(
            "cloth.attachments supports at most {MAX_CLOTH_ATTACHMENTS} items"
        )));
    }
    let mut indices = Vec::with_capacity(items.len());
    let mut targets = Vec::with_capacity(items.len());
    let mut seen = std::collections::BTreeSet::new();
    for (slot, item) in items.iter().enumerate() {
        let what = format!("cloth.attachments[{slot}]");
        let ComponentValue::Map(item) = item else {
            return Err(ClothError::Invalid(format!("{what} must be a map")));
        };
        check_map_keys(item, &["vertex", "target_mm"], &what)?;
        let raw_vertex = map_int(item, "vertex", &what)?;
        if raw_vertex < 0 {
            return Err(ClothError::Invalid(format!(
                "{what}.vertex has a negative index"
            )));
        }
        let vertex = usize::try_from(raw_vertex)
            .map_err(|_| ClothError::Invalid(format!("{what}.vertex is out of range")))?;
        if vertex >= vertex_count {
            return Err(ClothError::Invalid(format!(
                "{what}.vertex {vertex} out of range ({vertex_count})"
            )));
        }
        if !seen.insert(vertex) {
            return Err(ClothError::Invalid(format!(
                "{what}.vertex {vertex} is attached more than once"
            )));
        }
        let target = map_vec3(item, "target_mm", &what)?;
        if target.iter().any(|value| value.abs() > 1_000_000) {
            return Err(ClothError::Invalid(format!(
                "{what}.target_mm is outside ±1000000 mm"
            )));
        }
        indices.push(vertex);
        targets.push(target.map(mm_value_to_m));
    }
    Ok(ParsedAttachments {
        indices,
        targets,
        stiffness,
    })
}

fn parse_colliders(value: &ComponentValue) -> Result<Vec<ClothCollider>, ClothError> {
    let ComponentValue::List(items) = value else {
        return Err(ClothError::Invalid(
            "cloth.colliders must be a list".to_owned(),
        ));
    };
    if items.len() > 64 {
        return Err(ClothError::Invalid(
            "cloth.colliders supports at most 64 shapes".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (slot, item) in items.iter().enumerate() {
        let what = format!("cloth.colliders[{slot}]");
        let ComponentValue::Map(map) = item else {
            return Err(ClothError::Invalid(format!("{what} must be a map")));
        };
        let kind = match map.get("kind") {
            Some(ComponentValue::Text(kind)) => kind.as_str(),
            Some(_) => return Err(ClothError::Invalid(format!("{what}.kind must be text"))),
            None => return Err(ClothError::Invalid(format!("{what}.kind is missing"))),
        };
        let collider = match kind {
            "sphere" => {
                check_map_keys(map, &["kind", "center_mm", "radius_mm"], &what)?;
                let center = map_vec3(map, "center_mm", &what)?;
                let radius = map_int(map, "radius_mm", &what)?;
                if radius <= 0 {
                    return Err(ClothError::Invalid(format!(
                        "{what}.radius_mm must be positive"
                    )));
                }
                ClothCollider::Sphere {
                    center: center.map(mm_value_to_m),
                    radius: mm_value_to_m(radius),
                }
            }
            "box" => {
                check_map_keys(map, &["kind", "center_mm", "half_mm"], &what)?;
                let center = map_vec3(map, "center_mm", &what)?;
                let half = map_vec3(map, "half_mm", &what)?;
                if half.iter().any(|value| *value <= 0) {
                    return Err(ClothError::Invalid(format!(
                        "{what}.half_mm must be positive on every axis"
                    )));
                }
                ClothCollider::Box {
                    center: center.map(mm_value_to_m),
                    half: half.map(mm_value_to_m),
                }
            }
            "obb" => {
                check_map_keys(
                    map,
                    &["kind", "center_mm", "half_mm", "orientation_q30"],
                    &what,
                )?;
                let center = map_vec3(map, "center_mm", &what)?;
                let half = map_vec3(map, "half_mm", &what)?;
                if half.iter().any(|value| *value <= 0) {
                    return Err(ClothError::Invalid(format!(
                        "{what}.half_mm must be positive on every axis"
                    )));
                }
                let orientation_q30 = match map.get("orientation_q30") {
                    Some(ComponentValue::List(items)) if items.len() == 4 => {
                        let mut q = [0i32; 4];
                        for (slot, item) in items.iter().enumerate() {
                            let ComponentValue::Int(value) = item else {
                                return Err(ClothError::Invalid(format!(
                                    "{what}.orientation_q30[{slot}] must be an integer"
                                )));
                            };
                            q[slot] = i32::try_from(*value).map_err(|_| {
                                ClothError::Invalid(format!(
                                    "{what}.orientation_q30[{slot}] is out of i32 range"
                                ))
                            })?;
                        }
                        q
                    }
                    Some(_) => {
                        return Err(ClothError::Invalid(format!(
                            "{what}.orientation_q30 must be a list of 4 integers"
                        )));
                    }
                    None => {
                        return Err(ClothError::Invalid(format!(
                            "{what}.orientation_q30 is missing"
                        )));
                    }
                };
                let collider = ClothCollider::Obb {
                    center: center.map(mm_value_to_m),
                    half: half.map(mm_value_to_m),
                    orientation_q30,
                };
                collider
                    .validate()
                    .map_err(|error| ClothError::Invalid(format!("{what}: {error}")))?;
                collider
            }
            "mesh" => {
                check_map_keys(map, &["kind", "vertices_mm", "faces"], &what)?;
                let vertices_mm = match map.get("vertices_mm") {
                    Some(ComponentValue::List(items)) => {
                        if items.is_empty() || items.len() > MAX_COLLIDER_MESH_VERTICES {
                            return Err(ClothError::Invalid(format!(
                                "{what}.vertices_mm count must be in 1..={MAX_COLLIDER_MESH_VERTICES}"
                            )));
                        }
                        let mut vertices = Vec::with_capacity(items.len());
                        for (index, item) in items.iter().enumerate() {
                            let ComponentValue::Vec3i(vertex) = item else {
                                return Err(ClothError::Invalid(format!(
                                    "{what}.vertices_mm[{index}] must be vec3i"
                                )));
                            };
                            if vertex.iter().any(|value| value.abs() > 1_000_000) {
                                return Err(ClothError::Invalid(format!(
                                    "{what}.vertices_mm[{index}] is outside ±1000000 mm"
                                )));
                            }
                            vertices.push(*vertex);
                        }
                        vertices
                    }
                    Some(_) => {
                        return Err(ClothError::Invalid(format!(
                            "{what}.vertices_mm must be a list"
                        )));
                    }
                    None => {
                        return Err(ClothError::Invalid(format!(
                            "{what}.vertices_mm is missing"
                        )));
                    }
                };
                let faces = match map.get("faces") {
                    Some(ComponentValue::List(items)) => {
                        if items.is_empty() || items.len() > MAX_COLLIDER_MESH_FACES {
                            return Err(ClothError::Invalid(format!(
                                "{what}.faces count must be in 1..={MAX_COLLIDER_MESH_FACES}"
                            )));
                        }
                        let mut faces = Vec::with_capacity(items.len());
                        for (index, item) in items.iter().enumerate() {
                            let ComponentValue::Vec3i(face) = item else {
                                return Err(ClothError::Invalid(format!(
                                    "{what}.faces[{index}] must be vec3i"
                                )));
                            };
                            if face.iter().any(|value| *value < 0) {
                                return Err(ClothError::Invalid(format!(
                                    "{what}.faces[{index}] has a negative index"
                                )));
                            }
                            if face
                                .iter()
                                .any(|value| *value as usize >= vertices_mm.len())
                            {
                                return Err(ClothError::Invalid(format!(
                                    "{what}.faces[{index}] references a vertex out of range ({})",
                                    vertices_mm.len()
                                )));
                            }
                            let face = [
                                u32::try_from(face[0]).map_err(|_| {
                                    ClothError::Invalid(format!(
                                        "{what}.faces[{index}] index is out of u32 range"
                                    ))
                                })?,
                                u32::try_from(face[1]).map_err(|_| {
                                    ClothError::Invalid(format!(
                                        "{what}.faces[{index}] index is out of u32 range"
                                    ))
                                })?,
                                u32::try_from(face[2]).map_err(|_| {
                                    ClothError::Invalid(format!(
                                        "{what}.faces[{index}] index is out of u32 range"
                                    ))
                                })?,
                            ];
                            faces.push(face);
                        }
                        faces
                    }
                    Some(_) => {
                        return Err(ClothError::Invalid(format!("{what}.faces must be a list")));
                    }
                    None => {
                        return Err(ClothError::Invalid(format!("{what}.faces is missing")));
                    }
                };
                let collider = ClothCollider::Mesh {
                    vertices: vertices_mm.iter().map(|p| p.map(mm_value_to_m)).collect(),
                    faces,
                };
                collider
                    .validate()
                    .map_err(|error| ClothError::Invalid(format!("{what}: {error}")))?;
                collider
            }
            "capsule" => {
                check_map_keys(map, &["kind", "a_mm", "b_mm", "radius_mm"], &what)?;
                let a = map_vec3(map, "a_mm", &what)?;
                let b = map_vec3(map, "b_mm", &what)?;
                let radius = map_int(map, "radius_mm", &what)?;
                if radius <= 0 {
                    return Err(ClothError::Invalid(format!(
                        "{what}.radius_mm must be positive"
                    )));
                }
                ClothCollider::Capsule {
                    a: a.map(mm_value_to_m),
                    b: b.map(mm_value_to_m),
                    radius: mm_value_to_m(radius),
                }
            }
            "torus" => {
                check_map_keys(
                    map,
                    &["kind", "center_mm", "major_radius_mm", "minor_radius_mm"],
                    &what,
                )?;
                let center = map_vec3(map, "center_mm", &what)?;
                let major = map_int(map, "major_radius_mm", &what)?;
                let minor = map_int(map, "minor_radius_mm", &what)?;
                if major <= 0 || minor <= 0 {
                    return Err(ClothError::Invalid(format!(
                        "{what} torus radii must be positive"
                    )));
                }
                ClothCollider::Torus {
                    center: center.map(mm_value_to_m),
                    major_radius: mm_value_to_m(major),
                    minor_radius: mm_value_to_m(minor),
                }
            }
            other => {
                return Err(ClothError::Invalid(format!(
                    "{what} has unknown kind {other:?}"
                )));
            }
        };
        out.push(collider);
    }
    Ok(out)
}

fn positions_component(positions: &[[f32; 3]]) -> ComponentValue {
    ComponentValue::List(
        positions
            .iter()
            .map(|p| {
                ComponentValue::Vec3i([
                    (p[0] * 1000.0).round() as i64,
                    (p[1] * 1000.0).round() as i64,
                    (p[2] * 1000.0).round() as i64,
                ])
            })
            .collect(),
    )
}

/// Reads a `cloth.positions` component back as `[x_mm, y_mm, z_mm]` triples.
pub fn read_cloth_positions(scene: &Scene, entity: EntityId) -> Result<Vec<[i64; 3]>, ClothError> {
    let value = scene
        .get_component(entity, CLOTH_POSITIONS_COMPONENT)?
        .ok_or_else(|| ClothError::Invalid("entity has no cloth.positions".to_owned()))?;
    let ComponentValue::List(items) = value else {
        return Err(ClothError::Invalid(
            "cloth.positions must be a list".to_owned(),
        ));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let ComponentValue::Vec3i(p) = item else {
            return Err(ClothError::Invalid(
                "cloth.positions entries must be vec3i".to_owned(),
            ));
        };
        out.push(*p);
    }
    Ok(out)
}

/// Builds a `cloth.pins` component value from millimetre targets.
pub fn pins_component(targets_mm: &[[i64; 3]]) -> ComponentValue {
    ComponentValue::List(
        targets_mm
            .iter()
            .map(|p| ComponentValue::Vec3i(*p))
            .collect(),
    )
}

/// Builds a one-shot `cloth.impulse` component from vertex and mm/s delta.
pub fn impulse_component(vertex: usize, velocity_mm_s: [i64; 3]) -> ComponentValue {
    let mut map = BTreeMap::new();
    map.insert("vertex".to_owned(), ComponentValue::Int(vertex as i64));
    map.insert(
        "velocity_mm_s".to_owned(),
        ComponentValue::Vec3i(velocity_mm_s),
    );
    ComponentValue::Map(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: &[(&str, ComponentValue)]) -> ComponentValue {
        ComponentValue::Map(
            entries
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect(),
        )
    }

    #[test]
    fn collider_component_parses_all_four_analytic_shapes() {
        let value = ComponentValue::List(vec![
            map(&[
                ("kind", ComponentValue::Text("sphere".to_owned())),
                ("center_mm", ComponentValue::Vec3i([1000, 0, -500])),
                ("radius_mm", ComponentValue::Int(250)),
            ]),
            map(&[
                ("kind", ComponentValue::Text("box".to_owned())),
                ("center_mm", ComponentValue::Vec3i([0, -50, 0])),
                ("half_mm", ComponentValue::Vec3i([500, 50, 500])),
            ]),
            map(&[
                ("kind", ComponentValue::Text("capsule".to_owned())),
                ("a_mm", ComponentValue::Vec3i([0, 0, 0])),
                ("b_mm", ComponentValue::Vec3i([0, 100, 0])),
                ("radius_mm", ComponentValue::Int(20)),
            ]),
            map(&[
                ("kind", ComponentValue::Text("torus".to_owned())),
                ("center_mm", ComponentValue::Vec3i([0, 0, 0])),
                ("major_radius_mm", ComponentValue::Int(100)),
                ("minor_radius_mm", ComponentValue::Int(25)),
            ]),
        ]);
        let parsed = parse_colliders(&value).expect("valid colliders");
        assert_eq!(parsed.len(), 4);
        assert!(matches!(
            parsed[0],
            ClothCollider::Sphere { radius, .. } if (radius - 0.25).abs() < 1e-6
        ));
        assert!(matches!(
            parsed[1],
            ClothCollider::Box { half, .. } if half == [0.5, 0.05, 0.5]
        ));
        assert!(matches!(
            parsed[2],
            ClothCollider::Capsule { radius, .. } if (radius - 0.02).abs() < 1e-6
        ));
        assert!(matches!(
            parsed[3],
            ClothCollider::Torus {
                major_radius,
                minor_radius,
                ..
            } if (major_radius - 0.1).abs() < 1e-6 && (minor_radius - 0.025).abs() < 1e-6
        ));
    }

    #[test]
    fn collider_component_rejects_unknown_kind_and_keys() {
        let bad_kind = ComponentValue::List(vec![map(&[(
            "kind",
            ComponentValue::Text("cone".to_owned()),
        )])]);
        assert!(parse_colliders(&bad_kind).is_err());
        let extra_key = ComponentValue::List(vec![map(&[
            ("kind", ComponentValue::Text("sphere".to_owned())),
            ("center_mm", ComponentValue::Vec3i([0, 0, 0])),
            ("radius_mm", ComponentValue::Int(10)),
            ("extra", ComponentValue::Int(1)),
        ])]);
        assert!(parse_colliders(&extra_key).is_err());
    }

    #[test]
    fn stitches_and_attachments_components_parse_and_reject_bad_fields() {
        let stitches = ComponentValue::Map(BTreeMap::from([
            ("stiffness".to_owned(), ComponentValue::Float(50.0)),
            (
                "items".to_owned(),
                ComponentValue::List(vec![map(&[
                    ("indices", ComponentValue::Vec3i([4, 0, 1])),
                    ("ratio", ComponentValue::Float(0.5)),
                ])]),
            ),
        ]));
        let parsed = parse_stitches(&stitches, 8).expect("valid stitches");
        assert_eq!(parsed.indices, vec![[4, 0, 1]]);
        assert_eq!(parsed.ratios, vec![0.5]);
        assert_eq!(parsed.stiffness, 50.0);

        let bad_ratio = ComponentValue::Map(BTreeMap::from([
            ("stiffness".to_owned(), ComponentValue::Float(50.0)),
            (
                "items".to_owned(),
                ComponentValue::List(vec![map(&[
                    ("indices", ComponentValue::Vec3i([4, 0, 1])),
                    ("ratio", ComponentValue::Float(1.5)),
                ])]),
            ),
        ]));
        assert!(parse_stitches(&bad_ratio, 8).is_err());
        let duplicate = ComponentValue::Map(BTreeMap::from([
            ("stiffness".to_owned(), ComponentValue::Float(50.0)),
            (
                "items".to_owned(),
                ComponentValue::List(vec![map(&[
                    ("indices", ComponentValue::Vec3i([4, 4, 1])),
                    ("ratio", ComponentValue::Float(0.5)),
                ])]),
            ),
        ]));
        assert!(parse_stitches(&duplicate, 8).is_err());
        let out_of_range = ComponentValue::Map(BTreeMap::from([
            ("stiffness".to_owned(), ComponentValue::Float(50.0)),
            (
                "items".to_owned(),
                ComponentValue::List(vec![map(&[
                    ("indices", ComponentValue::Vec3i([4, 0, 8])),
                    ("ratio", ComponentValue::Float(0.5)),
                ])]),
            ),
        ]));
        assert!(parse_stitches(&out_of_range, 8).is_err());

        let attachments = ComponentValue::Map(BTreeMap::from([
            ("stiffness".to_owned(), ComponentValue::Float(50.0)),
            (
                "items".to_owned(),
                ComponentValue::List(vec![map(&[
                    ("vertex", ComponentValue::Int(0)),
                    ("target_mm", ComponentValue::Vec3i([0, 500, 0])),
                ])]),
            ),
        ]));
        let parsed = parse_attachments(&attachments, 8).expect("valid attachments");
        assert_eq!(parsed.indices, vec![0]);
        assert_eq!(parsed.targets, vec![[0.0, 0.5, 0.0]]);
        assert_eq!(parsed.stiffness, 50.0);

        let duplicate = ComponentValue::Map(BTreeMap::from([
            ("stiffness".to_owned(), ComponentValue::Float(50.0)),
            (
                "items".to_owned(),
                ComponentValue::List(vec![
                    map(&[
                        ("vertex", ComponentValue::Int(0)),
                        ("target_mm", ComponentValue::Vec3i([0, 500, 0])),
                    ]),
                    map(&[
                        ("vertex", ComponentValue::Int(0)),
                        ("target_mm", ComponentValue::Vec3i([0, 600, 0])),
                    ]),
                ]),
            ),
        ]));
        assert!(parse_attachments(&duplicate, 8).is_err());
        let bad_vertex = ComponentValue::Map(BTreeMap::from([
            ("stiffness".to_owned(), ComponentValue::Float(50.0)),
            (
                "items".to_owned(),
                ComponentValue::List(vec![map(&[
                    ("vertex", ComponentValue::Int(8)),
                    ("target_mm", ComponentValue::Vec3i([0, 500, 0])),
                ])]),
            ),
        ]));
        assert!(parse_attachments(&bad_vertex, 8).is_err());
    }

    #[test]
    fn collider_component_parses_obb_and_mesh_and_rejects_bad_fields() {
        let identity = 1_073_741_824i64;
        let value = ComponentValue::List(vec![
            map(&[
                ("kind", ComponentValue::Text("obb".to_owned())),
                ("center_mm", ComponentValue::Vec3i([0, 500, 0])),
                ("half_mm", ComponentValue::Vec3i([200, 50, 300])),
                (
                    "orientation_q30",
                    ComponentValue::List(vec![
                        ComponentValue::Int(0),
                        ComponentValue::Int(0),
                        ComponentValue::Int(0),
                        ComponentValue::Int(identity),
                    ]),
                ),
            ]),
            map(&[
                ("kind", ComponentValue::Text("mesh".to_owned())),
                (
                    "vertices_mm",
                    ComponentValue::List(vec![
                        ComponentValue::Vec3i([0, 0, 0]),
                        ComponentValue::Vec3i([1000, 0, 0]),
                        ComponentValue::Vec3i([0, 0, 1000]),
                    ]),
                ),
                (
                    "faces",
                    ComponentValue::List(vec![ComponentValue::Vec3i([0, 1, 2])]),
                ),
            ]),
        ]);
        let parsed = parse_colliders(&value).expect("obb + mesh");
        assert_eq!(parsed.len(), 2);
        assert!(matches!(
            parsed[0],
            ClothCollider::Obb {
                center,
                half,
                orientation_q30,
            } if center == [0.0, 0.5, 0.0]
                && half == [0.2, 0.05, 0.3]
                && orientation_q30 == [0, 0, 0, 1 << 30]
        ));
        assert!(matches!(
            parsed[1],
            ClothCollider::Mesh { ref vertices, ref faces }
                if vertices.len() == 3 && faces.len() == 1 && faces[0] == [0, 1, 2]
        ));

        let bad_obb = ComponentValue::List(vec![map(&[
            ("kind", ComponentValue::Text("obb".to_owned())),
            ("center_mm", ComponentValue::Vec3i([0, 0, 0])),
            ("half_mm", ComponentValue::Vec3i([200, 50, 300])),
            (
                "orientation_q30",
                ComponentValue::List(vec![
                    ComponentValue::Int(0),
                    ComponentValue::Int(0),
                    ComponentValue::Int(0),
                    ComponentValue::Int(0),
                ]),
            ),
        ])]);
        assert!(parse_colliders(&bad_obb).is_err());

        let bad_mesh = ComponentValue::List(vec![map(&[
            ("kind", ComponentValue::Text("mesh".to_owned())),
            (
                "vertices_mm",
                ComponentValue::List(vec![
                    ComponentValue::Vec3i([0, 0, 0]),
                    ComponentValue::Vec3i([1000, 0, 0]),
                    ComponentValue::Vec3i([0, 0, 1000]),
                ]),
            ),
            (
                "faces",
                ComponentValue::List(vec![ComponentValue::Vec3i([0, 1, 9])]),
            ),
        ])]);
        assert!(parse_colliders(&bad_mesh).is_err());
    }

    fn small_spec(dt_ns: u64) -> ClothSpec {
        ClothSpec {
            res: 2,
            side_mm: 100,
            height_mm: 100,
            iterations: 2,
            dt_ns,
            pin_row: false,
            ..ClothSpec::default()
        }
    }

    #[test]
    fn elapsed_substeps_accumulate_and_roundtrip_state() {
        let spec = small_spec(10_000_000);
        let mut scene = Scene::new();
        let id = spawn_cloth(&mut scene, &spec).expect("spawn");
        let mut system = ClothSystem::default();
        assert_eq!(
            system
                .step_scene_elapsed(&mut scene, 25_000_000)
                .expect("elapsed"),
            1
        );
        let after_two = read_cloth_positions(&scene, id).expect("positions");
        let mid_state = system.state_text();
        assert!(mid_state.starts_with("trit-cloth-system 4\n"));
        assert!(
            mid_state.contains(&format!("pending {id} 5000000")),
            "{mid_state}"
        );

        // Two 10 ms substeps from the 25 ms call must match two forced steps.
        let mut reference_scene = Scene::new();
        let reference_id = spawn_cloth(&mut reference_scene, &spec).expect("reference spawn");
        let mut reference = ClothSystem::default();
        reference.step_scene(&mut reference_scene).expect("step 1");
        reference.step_scene(&mut reference_scene).expect("step 2");
        assert_eq!(
            after_two,
            read_cloth_positions(&reference_scene, reference_id).expect("reference positions")
        );

        // The 5 ms remainder is part of the checkpointed state.
        let mut restored_scene = Scene::new();
        let restored_id = spawn_cloth(&mut restored_scene, &spec).expect("restored spawn");
        let mut restored = ClothSystem::default();
        restored.load_state_text(&mid_state).expect("load mid");
        assert_eq!(
            restored
                .step_scene_elapsed(&mut restored_scene, 5_000_000)
                .expect("restored elapsed"),
            1
        );
        assert_eq!(
            system
                .step_scene_elapsed(&mut scene, 5_000_000)
                .expect("original elapsed"),
            1
        );
        assert_eq!(
            read_cloth_positions(&scene, id).expect("original positions"),
            read_cloth_positions(&restored_scene, restored_id).expect("restored positions")
        );
        reference.step_scene(&mut reference_scene).expect("step 3");
        assert_eq!(
            read_cloth_positions(&scene, id).expect("original positions"),
            read_cloth_positions(&reference_scene, reference_id).expect("reference positions")
        );
        assert_eq!(restored.state_text(), system.state_text());
    }

    #[test]
    fn elapsed_substep_overflow_and_bad_extra_collider_are_atomic() {
        let spec = small_spec(1_000_000);
        let mut scene = Scene::new();
        let id = spawn_cloth(&mut scene, &spec).expect("spawn");
        let mut system = ClothSystem::default();
        assert_eq!(
            system
                .step_scene_elapsed(&mut scene, 5_000_000)
                .expect("five steps"),
            1
        );
        let before_scene = scene.to_text();
        let before_state = system.state_text();
        let error = system
            .step_scene_elapsed(&mut scene, 100_000_000)
            .expect_err("100 substeps exceed the cap");
        assert!(error.to_string().contains("substeps"), "{error}");
        assert_eq!(scene.to_text(), before_scene);
        assert_eq!(system.state_text(), before_state);

        let error = system
            .step_scene_elapsed_with_colliders(
                &mut scene,
                1_000_000,
                &[ClothCollider::Sphere {
                    center: [0.0; 3],
                    radius: 0.0,
                }],
            )
            .expect_err("invalid extra collider");
        assert!(matches!(error, ClothError::Invalid(_)), "{error}");
        assert_eq!(scene.to_text(), before_scene);
        assert_eq!(system.state_text(), before_state);

        let before_positions = read_cloth_positions(&scene, id).expect("positions");
        assert_eq!(
            system
                .step_scene_elapsed(&mut scene, 0)
                .expect("zero elapsed"),
            0
        );
        assert_eq!(
            read_cloth_positions(&scene, id).expect("positions"),
            before_positions
        );
        assert_eq!(system.state_text(), before_state);
    }

    #[test]
    fn version_two_state_without_pending_still_loads() {
        let spec = small_spec(10_000_000);
        let mut scene = Scene::new();
        spawn_cloth(&mut scene, &spec).expect("spawn");
        let mut system = ClothSystem::default();
        system
            .step_scene_elapsed(&mut scene, 10_000_000)
            .expect("step");
        let v2 = system
            .state_text()
            .replacen("trit-cloth-system 4", "trit-cloth-system 2", 1);
        ClothSystem::validate_state_text(&v2).expect("v2 state still accepted");
        let mut loaded = ClothSystem::default();
        loaded.load_state_text(&v2).expect("load v2");
        assert_eq!(
            loaded
                .step_scene_elapsed(&mut scene, 25_000_000)
                .expect("v2 continues"),
            1
        );
        assert!(loaded.state_text().contains("pending "));
    }
}
