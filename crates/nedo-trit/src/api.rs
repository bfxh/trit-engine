//! Public library facade for the pure-Rust NeDO cloth rollout.
//!
//! `nedo-trit` started as a command-line packer/rollout tool; this module
//! exposes a small, non-panicking, engine-friendly API that scene/runtime crates
//! can drive:
//!
//! - [`Network`] loads packed NTP v1 checkpoints or builds a deterministic
//!   analytic negative-gradient optimizer via [`Network::gradient_descent`].
//! - [`ClothOptions`] configures substeps, iterations, gravity and solver
//!   parameters with defaults mirroring NeDO's `config.yaml`.
//! - [`ClothSim`] owns a triangle or tetrahedral cloth/deformable mesh, pinned
//!   vertices, solver history and positions; [`ClothSim::step`] advances it one
//!   fixed step.
//! - [`grid_cloth_mesh`] builds the standard pinned-row square grid used by
//!   scene components, tests and demos.

pub use crate::infer::Network;
use crate::rollout::BodyComponent;
use crate::rollout::bodies::SdfShape;
use crate::rollout::bodies::parse_obj_checked;
use crate::rollout::{
    ClothModel, Config, Control, StitchData, V3, body_from_components, empty_body, initial_state,
    new_solver, state_from_snapshot_text, state_snapshot_text,
};

/// Maximum triangle-mesh collider vertices accepted by [`ClothCollider::Mesh`].
pub const MAX_COLLIDER_MESH_VERTICES: usize = 512;
/// Maximum triangle-mesh collider triangles accepted by [`ClothCollider::Mesh`].
pub const MAX_COLLIDER_MESH_FACES: usize = 1024;

/// Static collider in world coordinates (metres).
///
/// Colliders are shared by every cloth vertex; contacts are handled by NeDO's
/// incremental body-contact potential and friction. The torus is aligned with
/// the Y axis (major radius in XZ, minor radius tube). `Obb` uses a Q30
/// quaternion (`[x, y, z, w]`) for exact orientation; `Mesh` is an arbitrary
/// triangle mesh (closed meshes use parity for inside/outside).
#[derive(Clone, Debug, PartialEq)]
pub enum ClothCollider {
    /// Sphere at `center` with positive `radius`.
    Sphere {
        /// Centre in metres.
        center: [f32; 3],
        /// Radius in metres, `> 0`.
        radius: f32,
    },
    /// Axis-aligned box at `center` with positive half extents.
    Box {
        /// Centre in metres.
        center: [f32; 3],
        /// Half extents in metres, each `> 0`.
        half: [f32; 3],
    },
    /// Oriented box at `center` with positive half extents and Q30 rotation.
    Obb {
        /// Centre in metres.
        center: [f32; 3],
        /// Half extents in local box axes, each `> 0`.
        half: [f32; 3],
        /// Unit quaternion `[x, y, z, w]` scaled by `1 << 30`.
        orientation_q30: [i32; 4],
    },
    /// Capsule from `a` to `b` with positive `radius`.
    Capsule {
        /// First segment endpoint in metres.
        a: [f32; 3],
        /// Second segment endpoint in metres.
        b: [f32; 3],
        /// Radius in metres, `> 0`.
        radius: f32,
    },
    /// Y-axis torus at `center`.
    Torus {
        /// Centre in metres.
        center: [f32; 3],
        /// Distance from the ring centre to the tube centre, `> 0`.
        major_radius: f32,
        /// Tube radius, `> 0`.
        minor_radius: f32,
    },
    /// Arbitrary triangle mesh in metres.
    Mesh {
        /// Vertex positions in metres (at least 1, at most
        /// [`MAX_COLLIDER_MESH_VERTICES`]).
        vertices: Vec<[f32; 3]>,
        /// Triangle vertex indices (at least 1, at most
        /// [`MAX_COLLIDER_MESH_FACES`]); each face's three indices must be
        /// distinct and in range.
        faces: Vec<[u32; 3]>,
    },
}

impl ClothCollider {
    /// Checks that every coordinate is finite and every size is positive.
    ///
    /// [`ClothSim::set_colliders`] runs this automatically; callers that keep
    /// collider lists of their own can validate before applying them.
    pub fn validate(&self) -> Result<(), String> {
        let point = |name: &str, p: &[f32; 3]| -> Result<(), String> {
            if p.iter().all(|v| v.is_finite()) {
                Ok(())
            } else {
                Err(format!("cloth collider {name} must be finite"))
            }
        };
        let positive = |name: &str, value: f32| -> Result<(), String> {
            if value.is_finite() && value > 0.0 {
                Ok(())
            } else {
                Err(format!("cloth collider {name} must be finite and positive"))
            }
        };
        match self {
            Self::Sphere { center, radius } => {
                point("center", center)?;
                positive("radius", *radius)
            }
            Self::Box { center, half } => {
                point("center", center)?;
                if half.iter().all(|v| v.is_finite() && *v > 0.0) {
                    Ok(())
                } else {
                    Err("cloth collider half extents must be finite and positive".to_owned())
                }
            }
            Self::Obb {
                center,
                half,
                orientation_q30,
            } => {
                point("center", center)?;
                if !half.iter().all(|v| v.is_finite() && *v > 0.0) {
                    return Err(
                        "cloth collider half extents must be finite and positive".to_owned()
                    );
                }
                let norm_sq: f64 = orientation_q30
                    .iter()
                    .map(|&value| f64::from(value) * f64::from(value))
                    .sum();
                let norm = norm_sq.sqrt() / f64::from(1u32 << 30);
                if !norm.is_finite() || !(0.5..=2.0).contains(&norm) {
                    return Err(
                        "cloth collider orientation_q30 must be a unit quaternion".to_owned()
                    );
                }
                Ok(())
            }
            Self::Capsule { a, b, radius } => {
                point("a", a)?;
                point("b", b)?;
                positive("radius", *radius)
            }
            Self::Torus {
                center,
                major_radius,
                minor_radius,
            } => {
                point("center", center)?;
                positive("major_radius", *major_radius)?;
                positive("minor_radius", *minor_radius)
            }
            Self::Mesh { vertices, faces } => {
                if vertices.is_empty() || vertices.len() > MAX_COLLIDER_MESH_VERTICES {
                    return Err(format!(
                        "cloth collider mesh vertex count must be in 1..={MAX_COLLIDER_MESH_VERTICES}"
                    ));
                }
                if faces.is_empty() || faces.len() > MAX_COLLIDER_MESH_FACES {
                    return Err(format!(
                        "cloth collider mesh face count must be in 1..={MAX_COLLIDER_MESH_FACES}"
                    ));
                }
                for (index, vertex) in vertices.iter().enumerate() {
                    point(&format!("mesh.vertices[{index}]"), vertex)?;
                }
                for (index, face) in faces.iter().enumerate() {
                    if face[0] == face[1] || face[1] == face[2] || face[0] == face[2] {
                        return Err(format!(
                            "cloth collider mesh face {index} must reference three distinct vertices"
                        ));
                    }
                    for &vertex in face {
                        if vertex as usize >= vertices.len() {
                            return Err(format!(
                                "cloth collider mesh face {index} references vertex {vertex} out of range ({})",
                                vertices.len()
                            ));
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// Parses a Wavefront OBJ string into a validated [`ClothCollider::Mesh`].
    pub fn from_obj(text: &str) -> Result<Self, String> {
        let (verts, faces) = parse_obj_checked(text)?;
        if verts.len() > MAX_COLLIDER_MESH_VERTICES {
            return Err(format!(
                "OBJ collider has {} vertices (max {MAX_COLLIDER_MESH_VERTICES})",
                verts.len()
            ));
        }
        if faces.len() > MAX_COLLIDER_MESH_FACES {
            return Err(format!(
                "OBJ collider has {} faces (max {MAX_COLLIDER_MESH_FACES})",
                faces.len()
            ));
        }
        let collider = Self::Mesh {
            vertices: verts.iter().map(|vertex| vertex.0).collect(),
            faces: faces
                .iter()
                .map(|face| [face[0] as u32, face[1] as u32, face[2] as u32])
                .collect(),
        };
        collider.validate()?;
        Ok(collider)
    }

    fn to_component(&self) -> BodyComponent {
        match self {
            Self::Sphere { center, radius } => BodyComponent::from_sdf(SdfShape::Sphere {
                center: V3(*center),
                radius: *radius,
            }),
            Self::Box { center, half } => BodyComponent::from_sdf(SdfShape::Box {
                center: V3(*center),
                half: V3(*half),
            }),
            Self::Obb {
                center,
                half,
                orientation_q30,
            } => BodyComponent::from_sdf(SdfShape::Obb {
                center: V3(*center),
                half: V3(*half),
                axes: q30_axes(*orientation_q30),
            }),
            Self::Capsule { a, b, radius } => BodyComponent::from_sdf(SdfShape::Capsule {
                a: V3(*a),
                b: V3(*b),
                radius: *radius,
            }),
            Self::Torus {
                center,
                major_radius,
                minor_radius,
            } => BodyComponent::from_sdf(SdfShape::Torus {
                center: V3(*center),
                major: *major_radius,
                minor: *minor_radius,
            }),
            Self::Mesh { vertices, faces } => BodyComponent::from_mesh(
                vertices.iter().map(|vertex| V3(*vertex)).collect(),
                faces
                    .iter()
                    .map(|face| [face[0] as usize, face[1] as usize, face[2] as usize])
                    .collect(),
            ),
        }
    }
}

fn q30_axes(orientation_q30: [i32; 4]) -> [V3; 3] {
    const Q30_SCALE: f32 = 1_073_741_824.0;
    let [mut x, mut y, mut z, mut w] = orientation_q30.map(|value| value as f32 / Q30_SCALE);
    let norm = (x * x + y * y + z * z + w * w).sqrt();
    if norm > 0.0 {
        let inv = 1.0 / norm;
        x *= inv;
        y *= inv;
        z *= inv;
        w *= inv;
    }
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    [
        V3([1.0 - 2.0 * (yy + zz), 2.0 * (xy + wz), 2.0 * (xz - wy)]),
        V3([2.0 * (xy - wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz + wx)]),
        V3([2.0 * (xz + wy), 2.0 * (yz - wx), 1.0 - 2.0 * (xx + yy)]),
    ]
}

/// Configuration for one cloth simulation.
#[derive(Clone, Debug, PartialEq)]
pub struct ClothOptions {
    /// Fixed time step in seconds (`> 0`).
    pub dt: f32,
    /// Learned-optimizer iterations per step (`>= 1`).
    pub iterations: usize,
    /// Downward acceleration magnitude in m/s².
    pub gravity: f32,
    /// Linear velocity damping rate in 1/s (`0` disables damping).
    pub damping_rate: f32,
    /// Material density.
    pub density: f32,
    /// Triangle stretch stiffness.
    pub tri_ke: f32,
    /// Triangle area stiffness.
    pub tri_ka: f32,
    /// Bending stiffness.
    pub edge_ke: f32,
    /// Enable DAT intersection-free projection.
    pub dat: bool,
    /// Use the uniform-grid self-contact broad phase.
    pub broad_phase: bool,
    /// Initial learned step scale.
    pub initial_scale: f32,
    /// Topology contact filter rings.
    pub filter_rings: usize,
}

impl Default for ClothOptions {
    fn default() -> Self {
        let cfg = Config::default();
        Self {
            dt: cfg.dt,
            iterations: 8,
            gravity: cfg.gravity,
            damping_rate: cfg.damping_rate,
            density: cfg.density,
            tri_ke: cfg.tri_ke,
            tri_ka: cfg.tri_ka,
            edge_ke: cfg.edge_ke,
            dat: cfg.dat,
            broad_phase: cfg.broad_phase,
            initial_scale: cfg.initial_scale,
            filter_rings: cfg.filter_rings,
        }
    }
}

impl ClothOptions {
    fn validate(&self) -> Result<(), String> {
        if !self.dt.is_finite() || self.dt <= 0.0 {
            return Err("cloth dt must be finite and positive".to_owned());
        }
        if self.iterations == 0 {
            return Err("cloth iterations must be at least 1".to_owned());
        }
        if !self.gravity.is_finite() || self.gravity < 0.0 {
            return Err("cloth gravity must be finite and non-negative".to_owned());
        }
        for (name, value) in [
            ("damping_rate", self.damping_rate),
            ("density", self.density),
            ("tri_ke", self.tri_ke),
            ("tri_ka", self.tri_ka),
            ("edge_ke", self.edge_ke),
            ("initial_scale", self.initial_scale),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!("cloth {name} must be finite and non-negative"));
            }
        }
        if self.initial_scale <= 0.0 {
            return Err("cloth initial_scale must be positive".to_owned());
        }
        if self.filter_rings == 0 || self.filter_rings > 16 {
            return Err("cloth filter_rings must be in 1..=16".to_owned());
        }
        Ok(())
    }

    fn to_config(&self) -> Config {
        let defaults = Config::default();
        Config {
            dt: self.dt,
            gravity: self.gravity,
            damping_rate: self.damping_rate,
            density: self.density,
            tri_ke: self.tri_ke,
            tri_ka: self.tri_ka,
            edge_ke: self.edge_ke,
            iterations: self.iterations,
            dat: self.dat,
            broad_phase: self.broad_phase,
            initial_scale: self.initial_scale,
            filter_rings: self.filter_rings,
            ..defaults
        }
    }
}

/// Owns one deterministic triangle cloth simulation.
pub struct ClothSim {
    model: ClothModel,
    body: crate::rollout::Body,
    net: Network,
    cfg: Config,
    stitches: StitchData,
    pin_indices: Vec<usize>,
    pin_targets: Vec<V3>,
    prescribe_pins: bool,
    state: crate::rollout::State,
}

impl ClothSim {
    /// Builds a simulation from rest vertices (metres), triangle faces and
    /// options. Returns an error instead of panicking on invalid topology.
    pub fn new(
        rest: &[[f32; 3]],
        faces: &[[usize; 3]],
        options: &ClothOptions,
        network: Network,
    ) -> Result<Self, String> {
        options.validate()?;
        validate_topology(rest, faces)?;
        let cfg = options.to_config();
        let rest_v3: Vec<V3> = rest.iter().map(|p| V3(*p)).collect();
        let faces: Vec<[usize; 3]> = faces.to_vec();
        let model = ClothModel::build(rest_v3.clone(), faces, &cfg);
        let state = initial_state(rest_v3);
        Ok(Self {
            model,
            body: empty_body(),
            net: network,
            cfg,
            stitches: StitchData::default(),
            pin_indices: Vec::new(),
            pin_targets: Vec::new(),
            prescribe_pins: true,
            state,
        })
    }

    /// Builds a volumetric tetrahedral simulation (NeDO tet model) from rest
    /// vertices (metres) and positively oriented tetrahedra `[i, j, k, l]`.
    ///
    /// Returns an error instead of panicking on malformed or degenerate input.
    /// The model uses the same default stable neo-Hookean material parameters
    /// and `1000 kg/m³` density as NeDO's generated tet scenes. Pins, stitches,
    /// attachments and colliders are set through the same methods as a triangle
    /// [`ClothSim`].
    pub fn new_tet(
        rest: &[[f32; 3]],
        tets: &[[usize; 4]],
        options: &ClothOptions,
        network: Network,
    ) -> Result<Self, String> {
        options.validate()?;
        validate_tet_topology(rest, tets)?;
        let cfg = options.to_config();
        let rest_v3: Vec<V3> = rest.iter().map(|p| V3(*p)).collect();
        let tets: Vec<[usize; 4]> = tets.to_vec();
        let mu = 100_000.0 / (2.0 * 1.4);
        let lam = 100_000.0 * 0.4 / (1.4 * 0.2) + mu;
        let model =
            ClothModel::build_tet(rest_v3.clone(), tets, &cfg, 1_000.0, None, None, mu, lam);
        let state = initial_state(rest_v3);
        Ok(Self {
            model,
            body: empty_body(),
            net: network,
            cfg,
            stitches: StitchData::default(),
            pin_indices: Vec::new(),
            pin_targets: Vec::new(),
            prescribe_pins: true,
            state,
        })
    }

    /// Number of cloth vertices.
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        self.model.vertex_count()
    }

    /// Current vertex positions in metres.
    #[must_use]
    pub fn positions(&self) -> Vec<[f32; 3]> {
        self.state.positions().iter().map(|p| p.0).collect()
    }
    /// Current vertex velocities in metres per second.
    #[must_use]
    pub fn velocities(&self) -> Vec<[f32; 3]> {
        self.state.velocities().iter().map(|v| v.0).collect()
    }

    /// Current per-vertex masses in kilograms.
    #[must_use]
    pub fn vertex_masses(&self) -> Vec<f32> {
        self.model.vertex_masses().to_vec()
    }

    /// Triangle surface faces: the authored triangle topology, or the boundary
    /// triangles of a tetrahedral model. Stable for the lifetime of the model.
    #[must_use]
    pub fn faces(&self) -> Vec<[usize; 3]> {
        self.model.face_indices().to_vec()
    }

    /// Whether this simulation uses a tetrahedral volumetric model.
    #[must_use]
    pub fn is_tet(&self) -> bool {
        self.model.is_tet()
    }

    /// Completed simulation steps.
    #[must_use]
    pub fn frame(&self) -> usize {
        self.state.frame()
    }

    /// Sets the pinned vertex set and their target positions (metres).
    ///
    /// Every entry of `indices` is marked pinned; pins from a previous call
    /// that are not listed are released. Targets default to rest positions
    /// when `targets` is shorter than `indices`.
    pub fn set_pins(&mut self, indices: &[usize], targets: &[[f32; 3]]) -> Result<(), String> {
        let n = self.model.vertex_count();
        for &index in indices {
            if index >= n {
                return Err(format!("cloth pin vertex {index} out of range ({n})"));
            }
        }
        let rest = self.rest_positions();
        let mut new_targets = Vec::with_capacity(indices.len());
        for (slot, &index) in indices.iter().enumerate() {
            let target = targets.get(slot).copied().unwrap_or(rest[index]);
            if !target.iter().all(|v| v.is_finite()) {
                return Err("cloth pin target must be finite".to_owned());
            }
            new_targets.push(V3(target));
        }
        for &old in &self.pin_indices {
            self.model.set_pinned(old, false)?;
        }
        for &index in indices {
            self.model.set_pinned(index, true)?;
        }
        self.pin_indices = indices.to_vec();
        self.pin_targets = new_targets;
        Ok(())
    }

    /// Whether pinned vertices are hard-prescribed before each step.
    pub fn set_prescribe_pins(&mut self, prescribe: bool) {
        self.prescribe_pins = prescribe;
    }

    /// Replaces the static collision bodies with analytic SDF or triangle-mesh
    /// colliders.
    ///
    /// Passing an empty slice clears all colliders. Colliders do not enter the
    /// solver state snapshot: the caller owns them and must restore them again
    /// after [`ClothSim::restore_snapshot_text`].
    pub fn set_colliders(&mut self, colliders: &[ClothCollider]) -> Result<(), String> {
        for collider in colliders {
            collider.validate()?;
        }
        self.body = if colliders.is_empty() {
            empty_body()
        } else {
            body_from_components(colliders.iter().map(ClothCollider::to_component).collect())
        };
        Ok(())
    }

    /// Replaces the NeDO stitch constraints (`gap = (x_i - x_j) - (x_k - x_j) * ratio`).
    ///
    /// Every stitch index must refer to a vertex of this cloth and the three
    /// indices of one stitch must be pairwise distinct. Passing empty slices
    /// clears all stitches. Stitch constraints are solver configuration, not
    /// part of [`ClothSim::snapshot_text`]; callers restore them explicitly.
    pub fn set_stitches(
        &mut self,
        stitches: &[[usize; 3]],
        ratios: &[f32],
        stiffness: f32,
    ) -> Result<(), String> {
        if stitches.len() != ratios.len() {
            return Err(format!(
                "cloth stitches ({}) and ratios ({}) must have the same length",
                stitches.len(),
                ratios.len()
            ));
        }
        let n = self.model.vertex_count();
        for (slot, &[i, j, k]) in stitches.iter().enumerate() {
            if i >= n || j >= n || k >= n {
                return Err(format!(
                    "cloth stitch {slot} indices [{i}, {j}, {k}] out of range ({n})"
                ));
            }
            if i == j || i == k || j == k {
                return Err(format!(
                    "cloth stitch {slot} indices [{i}, {j}, {k}] must be pairwise distinct"
                ));
            }
            let ratio = ratios[slot];
            if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
                return Err(format!(
                    "cloth stitch {slot} ratio must be finite and in 0..=1"
                ));
            }
        }
        let stiffness = if stitches.is_empty() {
            0.0
        } else {
            if !stiffness.is_finite() || stiffness <= 0.0 {
                return Err("cloth stitch stiffness must be finite and positive".to_owned());
            }
            stiffness
        };
        self.stitches.indices = stitches.to_vec();
        self.stitches.ratios = ratios.to_vec();
        self.stitches.stiffness = stiffness;
        Ok(())
    }

    /// Replaces the attachment springs (`target` in metres for each vertex).
    ///
    /// Passing empty slices clears all attachments. Attachments are solver
    /// configuration, not part of [`ClothSim::snapshot_text`].
    pub fn set_attachments(
        &mut self,
        indices: &[usize],
        targets: &[[f32; 3]],
        stiffness: f32,
    ) -> Result<(), String> {
        if indices.len() != targets.len() {
            return Err(format!(
                "cloth attachment vertices ({}) and targets ({}) must have the same length",
                indices.len(),
                targets.len()
            ));
        }
        let n = self.model.vertex_count();
        let mut seen = std::collections::BTreeSet::new();
        for (slot, (&index, target)) in indices.iter().zip(targets).enumerate() {
            if index >= n {
                return Err(format!(
                    "cloth attachment {slot} vertex {index} out of range ({n})"
                ));
            }
            if !seen.insert(index) {
                return Err(format!("cloth attachment {slot} repeats vertex {index}"));
            }
            if !target.iter().all(|value| value.is_finite()) {
                return Err(format!("cloth attachment {slot} target must be finite"));
            }
        }
        let stiffness = if indices.is_empty() {
            0.0
        } else {
            if !stiffness.is_finite() || stiffness <= 0.0 {
                return Err("cloth attachment stiffness must be finite and positive".to_owned());
            }
            stiffness
        };
        self.stitches.attachment_ids = indices.to_vec();
        self.stitches.attachment_targets = targets.iter().map(|p| V3(*p)).collect();
        self.stitches.attachment_stiffness = stiffness;
        Ok(())
    }

    /// Shifts vertex positions by metre deltas after a solver step.
    ///
    /// Used by position-level cross-entity constraints. Velocities are left
    /// untouched, and the shift is validated for range and finiteness before
    /// any position is written.
    pub fn project_vertex_positions(&mut self, moves: &[(usize, [f32; 3])]) -> Result<(), String> {
        let n = self.model.vertex_count();
        for &(vertex, delta) in moves {
            if vertex >= n {
                return Err(format!("cloth vertex {vertex} out of range ({n})"));
            }
            if !delta.iter().all(|value| value.is_finite()) {
                return Err(format!("cloth vertex {vertex} projection must be finite"));
            }
        }
        for &(vertex, delta) in moves {
            self.state
                .shift_position(vertex, V3(delta))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Adds a velocity impulse (m/s) to one vertex.
    pub fn apply_velocity_impulse(
        &mut self,
        vertex: usize,
        delta_m_s: [f32; 3],
    ) -> Result<(), String> {
        if !delta_m_s.iter().all(|v| v.is_finite()) {
            return Err("cloth impulse must be finite".to_owned());
        }
        self.state.apply_velocity_impulse(vertex, V3(delta_m_s))
    }

    /// Advances the cloth by one fixed step.
    pub fn step(&mut self) -> Result<(), String> {
        let pin_targets: Vec<(usize, V3)> = self
            .pin_indices
            .iter()
            .zip(&self.pin_targets)
            .map(|(&index, &target)| (index, target))
            .collect();
        let solver = new_solver(
            &self.model,
            &self.body,
            &self.net,
            &self.cfg,
            self.stitches.clone(),
            pin_targets,
            self.prescribe_pins,
        );
        let control = Control {
            pin_targets: self.pin_targets.clone(),
            ..Control::default()
        };
        let _ = solver.step_control(&mut self.state, false, &control);
        Ok(())
    }

    /// Rest positions in metres.
    #[must_use]
    pub fn rest_positions(&self) -> Vec<[f32; 3]> {
        self.model.rest_positions().iter().map(|p| p.0).collect()
    }

    /// Deterministic text snapshot of solver state for scene checkpoints.
    #[must_use]
    pub fn snapshot_text(&self) -> String {
        state_snapshot_text(&self.state)
    }

    /// Restores solver state from [`ClothSim::snapshot_text`].
    ///
    /// The vertex count must match this simulation; pins and topology are not
    /// part of the snapshot and stay owned by the caller.
    pub fn restore_snapshot_text(&mut self, text: &str) -> Result<(), String> {
        let state = state_from_snapshot_text(text)?;
        if state.positions().len() != self.model.vertex_count() {
            return Err(format!(
                "cloth snapshot has {} vertices, simulation has {}",
                state.positions().len(),
                self.model.vertex_count()
            ));
        }
        self.state = state;
        Ok(())
    }
}

fn validate_tet_topology(rest: &[[f32; 3]], tets: &[[usize; 4]]) -> Result<(), String> {
    let n = rest.len();
    if n == 0 {
        return Err("tet mesh has no vertices".to_owned());
    }
    if tets.is_empty() {
        return Err("tet mesh has no tetrahedra".to_owned());
    }
    for (vi, p) in rest.iter().enumerate() {
        if !p.iter().all(|v| v.is_finite()) {
            return Err(format!("tet vertex {vi} is not finite"));
        }
    }
    let mut used = vec![false; n];
    for (ti, &[i, j, k, l]) in tets.iter().enumerate() {
        if i >= n || j >= n || k >= n || l >= n {
            return Err(format!("tet {ti} references a missing vertex"));
        }
        if i == j || i == k || i == l || j == k || j == l || k == l {
            return Err(format!("tet {ti} repeats a vertex"));
        }
        let a = rest[i];
        let b = rest[j];
        let c = rest[k];
        let d = rest[l];
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let e3 = [d[0] - a[0], d[1] - a[1], d[2] - a[2]];
        let det = f64::from(e1[0])
            * (f64::from(e2[1]) * f64::from(e3[2]) - f64::from(e2[2]) * f64::from(e3[1]))
            - f64::from(e1[1])
                * (f64::from(e2[0]) * f64::from(e3[2]) - f64::from(e2[2]) * f64::from(e3[0]))
            + f64::from(e1[2])
                * (f64::from(e2[0]) * f64::from(e3[1]) - f64::from(e2[1]) * f64::from(e3[0]));
        if det / 6.0 <= 1e-12 {
            return Err(format!("tet {ti} has non-positive rest volume"));
        }
        for v in [i, j, k, l] {
            used[v] = true;
        }
    }
    if let Some(missing) = used.iter().position(|&used| !used) {
        return Err(format!(
            "tet vertex {missing} does not belong to any tetrahedron"
        ));
    }
    Ok(())
}

fn validate_topology(rest: &[[f32; 3]], faces: &[[usize; 3]]) -> Result<(), String> {
    let n = rest.len();
    if n == 0 {
        return Err("cloth mesh has no vertices".to_owned());
    }
    if faces.is_empty() {
        return Err("cloth mesh has no triangles".to_owned());
    }
    for (vi, p) in rest.iter().enumerate() {
        if !p.iter().all(|v| v.is_finite()) {
            return Err(format!("cloth vertex {vi} is not finite"));
        }
    }
    let mut edge_faces = std::collections::BTreeMap::<(usize, usize), usize>::new();
    for (fi, face) in faces.iter().enumerate() {
        if face.iter().any(|&index| index >= n) {
            return Err(format!("cloth face {fi} references a missing vertex"));
        }
        if face[0] == face[1] || face[1] == face[2] || face[0] == face[2] {
            return Err(format!("cloth face {fi} repeats a vertex"));
        }
        let a = V3(rest[face[0]]);
        let b = V3(rest[face[1]]);
        let c = V3(rest[face[2]]);
        let area2 = (b - a).cross(c - a).len();
        if area2 <= 1e-12 {
            return Err(format!("cloth face {fi} has zero rest area"));
        }
        for (u, v) in [(face[0], face[1]), (face[1], face[2]), (face[2], face[0])] {
            let key = if u < v { (u, v) } else { (v, u) };
            let count = edge_faces.entry(key).or_insert(0);
            *count += 1;
            if *count > 2 {
                return Err(format!("cloth edge ({u},{v}) is non-manifold"));
            }
        }
    }
    Ok(())
}

/// `(rest_vertices_m, triangle_faces)` tuple returned by [`grid_cloth_mesh`].
pub type ClothGridMesh = (Vec<[f32; 3]>, Vec<[usize; 3]>);

/// Builds the standard `res × res` triangulated cloth grid in the XZ plane at
/// `height_m`, centred at the origin, with side length `side_m` metres.
pub fn grid_cloth_mesh(res: usize, side_m: f32, height_m: f32) -> Result<ClothGridMesh, String> {
    if !(2..=32).contains(&res) {
        return Err("cloth grid resolution must be in 2..=32".to_owned());
    }
    if !side_m.is_finite() || side_m <= 0.0 || !height_m.is_finite() {
        return Err("cloth grid side/height must be finite with side > 0".to_owned());
    }
    let mut rest = Vec::with_capacity(res * res);
    for i in 0..res {
        let x = -0.5 * side_m + side_m * i as f32 / (res - 1) as f32;
        for j in 0..res {
            let z = -0.5 * side_m + side_m * j as f32 / (res - 1) as f32;
            rest.push([x, height_m, z]);
        }
    }
    let mut faces = Vec::with_capacity((res - 1) * (res - 1) * 2);
    for i in 0..(res - 1) {
        for j in 0..(res - 1) {
            let a = i * res + j;
            let b = a + res;
            faces.push([a, b + 1, b]);
            faces.push([a, a + 1, b + 1]);
        }
    }
    Ok((rest, faces))
}

/// Vertex indices of the `j == 0` pinned row of a [`grid_cloth_mesh`].
#[must_use]
pub fn grid_pin_row(res: usize) -> Vec<usize> {
    (0..res).map(|i| i * res).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_sim() -> ClothSim {
        let options = ClothOptions {
            iterations: 2,
            ..ClothOptions::default()
        };
        let (rest, faces) = grid_cloth_mesh(3, 0.1, 0.1).expect("grid");
        let mut sim = ClothSim::new(&rest, &faces, &options, Network::gradient_descent(4.0))
            .expect("cloth sim");
        let pins = grid_pin_row(3);
        sim.set_pins(&pins, &[]).expect("pins");
        sim
    }

    #[test]
    fn snapshot_roundtrip_continues_bit_identically() {
        let mut original = tiny_sim();
        original.step().expect("step 1");
        original.step().expect("step 2");
        let snapshot = original.snapshot_text();
        let mut restored = tiny_sim();
        restored.restore_snapshot_text(&snapshot).expect("restore");
        assert_eq!(original.frame(), restored.frame());
        assert_eq!(original.positions(), restored.positions());

        original.step().expect("step 3");
        restored.step().expect("step 3 restored");
        original.step().expect("step 4");
        restored.step().expect("step 4 restored");
        assert_eq!(original.positions(), restored.positions());
    }

    #[test]
    fn snapshot_rejects_malformed_or_wrong_size_state() {
        let mut sim = tiny_sim();
        assert!(sim.restore_snapshot_text("not a snapshot").is_err());
        let snapshot = sim.snapshot_text().replace("nv 9", "nv 8");
        assert!(sim.restore_snapshot_text(&snapshot).is_err());
        assert_eq!(sim.frame(), 0);
    }

    #[test]
    fn box_collider_supports_unpinned_cloth_and_clears() {
        let options = ClothOptions {
            iterations: 8,
            ..ClothOptions::default()
        };
        let (rest, faces) = grid_cloth_mesh(3, 0.1, 0.15).expect("grid");
        let mut sim =
            ClothSim::new(&rest, &faces, &options, Network::gradient_descent(4.0)).expect("sim");
        let floor = ClothCollider::Box {
            center: [0.0, -0.05, 0.0],
            half: [0.5, 0.05, 0.5],
        };
        sim.set_colliders(std::slice::from_ref(&floor))
            .expect("collider");
        for _ in 0..600 {
            sim.step().expect("step");
        }
        let min_y = sim
            .positions()
            .iter()
            .map(|p| p[1])
            .fold(f32::INFINITY, f32::min);
        assert!(
            min_y > -0.05 && min_y < 0.05,
            "cloth should rest near the box top, min_y={min_y}"
        );
        // Clearing colliders makes the cloth fall through the old floor again.
        sim.set_colliders(&[]).expect("clear colliders");
        for _ in 0..300 {
            sim.step().expect("step");
        }
        let cleared_y = sim
            .positions()
            .iter()
            .map(|p| p[1])
            .fold(f32::INFINITY, f32::min);
        assert!(
            cleared_y < -0.05,
            "cleared colliders must stop constraining cloth, min_y={cleared_y}"
        );
        assert!(
            sim.set_colliders(&[ClothCollider::Sphere {
                center: [0.0, 0.0, 0.0],
                radius: 0.0,
            }])
            .is_err()
        );
    }

    #[test]
    fn obb_sdf_tracks_orientation_and_rejects_bad_quaternion() {
        const Q30: f32 = 1_073_741_824.0;
        let q90_y = [
            0,
            (Q30 * 0.707_106_77) as i32,
            0,
            (Q30 * 0.707_106_77) as i32,
        ];
        let collider = ClothCollider::Obb {
            center: [0.0, 0.0, 0.0],
            half: [0.5, 0.05, 0.2],
            orientation_q30: q90_y,
        };
        collider.validate().expect("valid obb");
        let shape = SdfShape::Obb {
            center: V3([0.0, 0.0, 0.0]),
            half: V3([0.5, 0.05, 0.2]),
            axes: q30_axes(q90_y),
        };
        // After a 90 degree Y rotation the long +/-0.5 axis lies on world Z.
        let (_, _, inside_sd) = shape.query(V3([0.0, 0.0, 0.4]));
        assert!(
            (inside_sd + 0.05).abs() < 1e-3,
            "inside point is 0.05 from the nearest +/-y face, got {inside_sd}"
        );
        let (contact, normal, outside_sd) = shape.query(V3([0.0, 0.0, 0.6]));
        assert!(outside_sd > 0.05, "outside sdf={outside_sd}");
        assert!((contact.0[2] - 0.5).abs() < 2e-3, "contact={contact:?}");
        assert!(normal.0[2] > 0.9, "normal={normal:?}");
        let (_, _, sideways_sd) = shape.query(V3([0.4, 0.0, 0.0]));
        assert!(
            sideways_sd > 0.1,
            "x=0.4 is outside the rotated 0.2 half extent, got {sideways_sd}"
        );
        let bad = ClothCollider::Obb {
            center: [0.0, 0.0, 0.0],
            half: [0.5, 0.05, 0.2],
            orientation_q30: [0, 0, 0, 0],
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn mesh_and_obj_colliders_are_validated_and_block_cloth() {
        let obj = r#"
            v -0.5 -0.1 -0.5
            v 0.5 -0.1 -0.5
            v 0.5 0.0 -0.5
            v -0.5 0.0 -0.5
            v -0.5 -0.1 0.5
            v 0.5 -0.1 0.5
            v 0.5 0.0 0.5
            v -0.5 0.0 0.5
            f 1 2 3
            f 1 3 4
            f 5 6 7
            f 5 7 8
            f 1 2 6
            f 1 6 5
            f 2 3 7
            f 2 7 6
            f 3 4 8
            f 3 8 7
            f 4 1 5
            f 4 5 8
        "#;
        let collider = ClothCollider::from_obj(obj).expect("valid obj collider");
        assert!(matches!(collider, ClothCollider::Mesh { .. }));
        collider.validate().expect("validated mesh");
        assert!(ClothCollider::from_obj("v 0 0 0\nf 1 2 3\n").is_err());
        assert!(ClothCollider::from_obj("not an obj").is_err());
        let bad_mesh = ClothCollider::Mesh {
            vertices: vec![[0.0, 0.0, 0.0]; 3],
            faces: vec![[0, 0, 1]],
        };
        assert!(bad_mesh.validate().is_err());

        let options = ClothOptions {
            iterations: 6,
            ..ClothOptions::default()
        };
        let (rest, faces) = grid_cloth_mesh(3, 0.1, 0.15).expect("grid");
        let mut sim =
            ClothSim::new(&rest, &faces, &options, Network::gradient_descent(4.0)).expect("sim");
        sim.set_colliders(std::slice::from_ref(&collider))
            .expect("mesh collider");
        for _ in 0..120 {
            sim.step().expect("step");
        }
        let min_y = sim
            .positions()
            .iter()
            .map(|p| p[1])
            .fold(f32::INFINITY, f32::min);
        assert!(
            min_y > -0.1,
            "cloth should rest on the mesh box top, min_y={min_y}"
        );
        sim.set_colliders(&[]).expect("clear colliders");
        for _ in 0..120 {
            sim.step().expect("step");
        }
        let cleared_y = sim
            .positions()
            .iter()
            .map(|p| p[1])
            .fold(f32::INFINITY, f32::min);
        assert!(
            cleared_y < -0.1,
            "cleared mesh collider must stop constraining cloth, min_y={cleared_y}"
        );
    }

    #[test]
    fn stitches_and_attachments_are_validated_and_drive_cloth() {
        let rest = [
            [-0.05, 0.1, -0.05],
            [0.05, 0.1, -0.05],
            [0.05, 0.1, 0.05],
            [-0.05, 0.1, 0.05],
            [0.2, 0.1, -0.05],
            [0.3, 0.1, -0.05],
            [0.3, 0.1, 0.05],
            [0.2, 0.1, 0.05],
        ];
        let faces = [[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]];
        let options = ClothOptions {
            iterations: 8,
            gravity: 0.0,
            ..ClothOptions::default()
        };

        let mut baseline =
            ClothSim::new(&rest, &faces, &options, Network::gradient_descent(4.0)).expect("sim");
        let mut stitched =
            ClothSim::new(&rest, &faces, &options, Network::gradient_descent(4.0)).expect("sim");
        assert!(stitched.set_stitches(&[[4, 0, 1]], &[0.5], 50.0).is_ok());
        assert!(stitched.set_stitches(&[[4, 0, 1]], &[], 50.0).is_err());
        assert!(stitched.set_stitches(&[[4, 0, 99]], &[0.5], 50.0).is_err());
        assert!(stitched.set_stitches(&[[4, 4, 1]], &[0.5], 50.0).is_err());
        assert!(stitched.set_stitches(&[[4, 0, 1]], &[1.5], 50.0).is_err());
        assert!(stitched.set_stitches(&[[4, 0, 1]], &[0.5], 0.0).is_err());
        for _ in 0..60 {
            baseline.step().expect("baseline step");
            stitched.step().expect("stitched step");
        }
        let baseline_x = baseline.positions()[4][0];
        let stitched_x = stitched.positions()[4][0];
        assert!(
            stitched_x < baseline_x - 0.01,
            "stitch should pull vertex 4 toward the bottom edge: baseline={baseline_x}, stitched={stitched_x}"
        );

        let mut attached =
            ClothSim::new(&rest, &faces, &options, Network::gradient_descent(4.0)).expect("sim");
        assert!(
            attached
                .set_attachments(&[0], &[[0.0, 0.5, 0.0]], 100.0)
                .is_ok()
        );
        assert!(
            attached
                .set_attachments(&[0, 0], &[[0.0; 3], [0.0; 3]], 10.0)
                .is_err()
        );
        assert!(attached.set_attachments(&[99], &[[0.0; 3]], 10.0).is_err());
        assert!(
            attached
                .set_attachments(&[0], &[[f32::NAN, 0.0, 0.0]], 10.0)
                .is_err()
        );
        for _ in 0..60 {
            attached.step().expect("attached step");
        }
        let attached_y = attached.positions()[0][1];
        assert!(
            attached_y > 0.15,
            "attachment should lift vertex 0 toward y=0.5, got {attached_y}"
        );
        assert!(attached.set_attachments(&[], &[], 0.0).is_ok());
    }

    #[test]
    fn tet_sim_validates_falls_and_snapshot_roundtrips() {
        let rest = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let tets = [[0, 1, 2, 3]];
        let options = ClothOptions {
            iterations: 4,
            gravity: 9.81,
            ..ClothOptions::default()
        };
        let mut sim = ClothSim::new_tet(&rest, &tets, &options, Network::gradient_descent(4.0))
            .expect("tet sim");
        assert!(sim.is_tet());
        assert_eq!(sim.vertex_count(), 4);
        assert_eq!(sim.faces().len(), 4, "a single tet has four boundary faces");
        let masses = sim.vertex_masses();
        assert_eq!(masses.len(), 4);
        assert!((masses.iter().sum::<f32>() - 1000.0 / 6.0).abs() < 1e-3);
        assert!(sim.velocities().iter().all(|v| v == &[0.0, 0.0, 0.0]));

        let before = sim.positions();
        for _ in 0..4 {
            sim.step().expect("tet step");
        }
        let after = sim.positions();
        let drop = before
            .iter()
            .zip(&after)
            .map(|(b, a)| b[1] - a[1])
            .fold(0.0f32, f32::max);
        assert!(drop > 0.0, "tet should fall under gravity, drop={drop}");
        assert!(sim.velocities().iter().any(|v| v[1] < 0.0));

        let snapshot = sim.snapshot_text();
        let mut restored =
            ClothSim::new_tet(&rest, &tets, &options, Network::gradient_descent(4.0))
                .expect("tet sim restored");
        restored
            .restore_snapshot_text(&snapshot)
            .expect("restore tet");
        assert_eq!(restored.positions(), sim.positions());
        sim.step().expect("tet step");
        restored.step().expect("tet step restored");
        assert_eq!(restored.positions(), sim.positions());

        assert!(
            ClothSim::new_tet(
                &rest,
                &[[0, 1, 2, 2]],
                &options,
                Network::gradient_descent(4.0)
            )
            .is_err()
        );
        assert!(
            ClothSim::new_tet(
                &rest,
                &[[0, 2, 1, 3]],
                &options,
                Network::gradient_descent(4.0)
            )
            .is_err()
        );
        assert!(
            ClothSim::new_tet(&rest[..3], &tets, &options, Network::gradient_descent(4.0)).is_err()
        );
    }
}
