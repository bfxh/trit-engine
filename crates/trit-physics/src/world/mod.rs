//! Physics world: broad phase, sequential-impulse contact solver and
//! integration.
//!
//! The implementation is split by responsibility into child modules:
//! [`broad_phase`] (sweep-and-prune candidate pairs), [`detect`] (narrow phase
//! and solver-manifold construction), [`solver`] (warm starting, velocity
//! iterations and the nonlinear split-impulse position pass), [`islands`]
//! (union-find islands for sleeping) and [`ccd`] (adaptive sub-step count).

mod broad_phase;
mod ccd;
mod detect;
mod islands;
mod solver;

use crate::body::{BodyDesc, RigidBody};
use crate::field::{FieldId, ForceField};
use crate::joint::{
    hinge_angle_of, solve_hinge_actuators, solve_joint_positions, solve_joint_velocities,
    solve_springs, unwrap_hinge_angle, warm_start_joints, Joint, JointId, JointKind, JointSettings,
    JointSolveState, JointWarmState,
};
use crate::math::{add, dot, is_finite3, length_sq, scale, Vec3};
use crate::shape::Shape;

use self::ccd::ccd_substeps_for;
use self::detect::detect_contacts;
use self::islands::island_roots;
use self::solver::{solve_contact_positions, solve_manifold, warm_start_manifolds};

/// Handle to a body inside a [`PhysicsWorld`]. Indices are stable; bodies are
/// not removed automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BodyId(pub usize);

impl BodyId {
    /// Underlying index in the world's body table.
    pub fn index(self) -> usize {
        self.0
    }
}

/// Solver tuning parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SolverConfig {
    /// Sequential impulse iterations per step (`>= 1`). Defaults to 32: with
    /// warm starting and the nonlinear position pass below, 32 iterations
    /// hold 12-14 cube stacks at rest (16 held 10; 48 holds 16, 96 holds 18,
    /// 20 layers still topple). 8 iterations only hold about 6 cubes before
    /// compression waves topple the column.
    pub velocity_iterations: usize,
    /// Position-correction iterations after integration (`0` disables the
    /// split-impulse overlap push-out).
    pub position_iterations: usize,
    /// Fraction of the remaining penetration removed per position iteration
    /// (`0..=1`), applied as a direct split from velocity integration.
    pub position_correction: f64,
    /// Penetration tolerated before position correction pushes bodies apart.
    pub penetration_slop: f64,
    /// Contact warm starting (on by default). The solver caches every contact
    /// point's accumulated normal and friction impulses in body-local space
    /// and, when the same pair touches again at (nearly) the same local
    /// anchors on the next step, re-applies those impulses before the
    /// iteration loop so the iterative solver starts from last step's answer.
    /// Without it resting stacks only converge to a roughly correct contact
    /// force, jitter between steps and topple once they are more than two
    /// cubes tall. Set to `false` to rebuild every contact's impulse from
    /// zero each step (the pre-warm-start behaviour).
    pub warm_start: bool,
    /// Approach speed (m/s) below which restitution is ignored.
    pub restitution_threshold: f64,
    /// Continuous collision detection (CCD) by adaptive temporal
    /// sub-stepping (off by default, so ordinary scenes keep the exact
    /// single-pass semi-implicit Euler step). When enabled, a step in which
    /// a dynamic body would
    /// travel farther than `ccd_fraction` of its smallest feature (linear
    /// speed, or angular speed times its bounding radius) is split into
    /// equal sub-steps so the narrow phase samples the motion before it can
    /// tunnel through a thin obstacle. A step where no body is that fast is
    /// not split, so ordinary scenes are bit-identical to CCD off.
    pub ccd: bool,
    /// Speculative contacts (off by default). When enabled, the narrow phase
    /// also creates a contact for a pair that is still separated by a gap this
    /// step's closing motion would consume (`gap <= -v_normal * dt`), using a
    /// GJK closest-point query and a velocity bias of `-gap / dt`. The solver
    /// then allows the gap to close to exactly zero within the step instead
    /// of letting a fast body tunnel through a thin obstacle, without
    /// splitting the step. Slow resting scenes keep their ordinary contacts.
    pub speculative_contacts: bool,
    /// Upper bound on sub-steps per [`PhysicsWorld::step`] (`>= 1`). Motion
    /// beyond `ccd_max_substeps * ccd_fraction * smallest_feature` per step
    /// is still under-sampled; the cap keeps the cost bounded.
    pub ccd_max_substeps: usize,
    /// Largest per-sub-step travel as a fraction of a body's smallest
    /// feature (clamped to `0.05..=1.0`; `0.5` halves the feature per
    /// sub-step).
    pub ccd_fraction: f64,
    /// Sleeping islands (off by default). When enabled, a dynamic body whose
    /// linear and angular speeds stay under `sleep_linear_threshold` /
    /// `sleep_angular_threshold` for `sleep_time` seconds, while every
    /// dynamic body it touches or is jointed to does too, falls asleep:
    /// velocities and forces are zeroed and the solver holds it as immovable
    /// (so a resting stack costs no solver work) until woken by an impulse,
    /// force, teleport or velocity setter, a contact with an awake body,
    /// [`PhysicsWorld::wake_body`], or a joint partner waking.
    pub sleep: bool,
    /// Linear speed (m/s) at or below which a body counts as at rest.
    pub sleep_linear_threshold: f64,
    /// Angular speed (rad/s) at or below which a body counts as at rest.
    pub sleep_angular_threshold: f64,
    /// Seconds an island must stay at rest before it falls asleep.
    pub sleep_time: f64,
}

impl Default for SolverConfig {
    fn default() -> Self {
        Self {
            velocity_iterations: 32,
            position_iterations: 2,
            position_correction: 0.4,
            penetration_slop: 0.005,
            warm_start: true,
            restitution_threshold: 1.0,
            ccd: false,
            speculative_contacts: false,
            ccd_max_substeps: 8,
            ccd_fraction: 0.5,
            sleep: false,
            sleep_linear_threshold: 0.05,
            sleep_angular_threshold: 0.05,
            sleep_time: 0.5,
        }
    }
}

/// Resolved contact point after solving, exposed for diagnostics/tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactPoint {
    /// World-space contact position (metres).
    pub position: Vec3,
    /// Final penetration depth (metres, `>= 0`).
    pub penetration: f64,
    /// Accumulated normal impulse magnitude (N·s).
    pub normal_impulse: f64,
    /// Accumulated friction impulses along the two contact tangents.
    pub tangent_impulse: [f64; 2],
}

/// One contact manifold between two bodies. `normal` points from body A to B.
#[derive(Clone, Debug, PartialEq)]
pub struct ContactManifold {
    /// First body.
    pub body_a: BodyId,
    /// Second body.
    pub body_b: BodyId,
    /// Unit normal from A to B.
    pub normal: Vec3,
    /// Contact points (up to 4 for face-face contacts).
    pub points: Vec<ContactPoint>,
}

/// Summary returned by [`PhysicsWorld::step`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepStats {
    /// Contact manifolds generated this step.
    pub manifolds: usize,
    /// Contact points generated this step.
    pub contacts: usize,
    /// Dynamic bodies integrated this step.
    pub dynamic_bodies: usize,
    /// Joints removed this step because their constraint impulse exceeded
    /// their `break_impulse` threshold.
    pub broken_joints: usize,
    /// Sub-steps the step was split into by CCD (`1` when not split).
    pub substeps: usize,
    /// Dynamic bodies asleep at the end of the step (0 unless
    /// [`SolverConfig::sleep`] is enabled).
    pub sleeping_bodies: usize,
}

/// One contact point as the solver sees it.
struct SolverPoint {
    position: Vec3,
    penetration: f64,
    normal: Vec3,
    tangent: [Vec3; 2],
    r_a: Vec3,
    r_b: Vec3,
    /// Position-solver anchors in each body's local frame. A's anchor is the
    /// contact point; B's anchor is shifted `penetration` along -normal so the
    /// anchor separation starts at exactly -penetration. The position solver
    /// re-derives world anchors from the current poses each iteration.
    local_a: Vec3,
    local_b: Vec3,
    normal_impulse: f64,
    tangent_impulse: [f64; 2],
    restitution_bias: f64,
}

struct SolverManifold {
    a: usize,
    b: usize,
    friction: f64,
    points: Vec<SolverPoint>,
}

/// One contact point's accumulated impulses from the previous step, stored as
/// body-local anchors so it can be matched again after the bodies moved and
/// rotated.
#[derive(Clone, Copy, Debug)]
struct CachedContactPoint {
    local_a: Vec3,
    local_b: Vec3,
    normal_impulse: f64,
    tangent_impulse: [f64; 2],
}

/// Cached impulses for one body pair's contact manifold (ascending pair order,
/// rebuilt every step from the solved manifolds).
#[derive(Clone, Debug)]
struct CachedManifold {
    a: usize,
    b: usize,
    points: Vec<CachedContactPoint>,
}

/// Deterministic 3D rigid-body world.
///
/// Units are metres, kilograms and seconds. The solver applies gravity and
/// damping, detects contacts (sphere, oriented box, capsule in any
/// combination), resolves them with sequential impulses (Coulomb friction and
/// restitution) and integrates positions/orientations with semi-implicit
/// Euler. Contacts are rebuilt from scratch every step in ascending body-index
/// order, and iteration order never depends on hashing, so identical inputs
/// produce identical outputs.
#[derive(Clone, Debug)]
pub struct PhysicsWorld {
    bodies: Vec<RigidBody>,
    gravity: Vec3,
    fields: Vec<ForceField>,
    joints: Vec<Joint>,
    /// Joints that broke during the most recent [`PhysicsWorld::step`].
    broken: Vec<Joint>,
    config: SolverConfig,
    contacts: Vec<ContactManifold>,
    /// Contact impulses of the previous step, used to warm-start the solver
    /// when [`SolverConfig::warm_start`] is on.
    contact_cache: Vec<CachedManifold>,
    /// Hinge motor/limit impulses of the previous step, parallel to `joints`
    /// and used to warm-start the actuator rows under the same switch.
    joint_warm: Vec<JointWarmState>,
    step_index: u64,
}

impl PhysicsWorld {
    /// Creates an empty world with the given gravity vector (m/s²).
    pub fn new(gravity: Vec3) -> Self {
        Self {
            bodies: Vec::new(),
            gravity: if is_finite3(gravity) {
                gravity
            } else {
                [0.0, -9.81, 0.0]
            },
            fields: Vec::new(),
            joints: Vec::new(),
            broken: Vec::new(),
            config: SolverConfig::default(),
            contacts: Vec::new(),
            contact_cache: Vec::new(),
            joint_warm: Vec::new(),
            step_index: 0,
        }
    }

    /// World with Earth gravity `[0, -9.81, 0]`.
    pub fn earth() -> Self {
        Self::new([0.0, -9.81, 0.0])
    }

    /// Current gravity vector.
    pub fn gravity(&self) -> Vec3 {
        self.gravity
    }

    /// Replaces the gravity vector (non-finite input is ignored).
    pub fn set_gravity(&mut self, gravity: Vec3) {
        if is_finite3(gravity) {
            self.gravity = gravity;
        }
    }

    /// Solver tuning parameters.
    pub fn config(&self) -> &SolverConfig {
        &self.config
    }

    /// Mutable solver tuning parameters.
    pub fn config_mut(&mut self) -> &mut SolverConfig {
        &mut self.config
    }

    /// Adds a force field and returns its stable handle.
    ///
    /// Fields are sampled in ascending id order once per dynamic body per
    /// step, before velocity integration; a disabled field is skipped.
    pub fn add_field(&mut self, field: ForceField) -> FieldId {
        let id = FieldId(self.fields.len());
        self.fields.push(field);
        id
    }

    /// Replaces an existing field's parameters (including its enabled flag).
    ///
    /// Returns `false` for an out-of-range handle.
    pub fn set_field(&mut self, id: FieldId, field: ForceField) -> bool {
        match self.fields.get_mut(id.0) {
            Some(slot) => {
                *slot = field;
                true
            }
            None => false,
        }
    }

    /// Removes every field; ids restart at zero after this call.
    pub fn clear_fields(&mut self) {
        self.fields.clear();
    }

    /// All fields in id order.
    pub fn fields(&self) -> &[ForceField] {
        &self.fields
    }

    /// Immutable field access.
    pub fn field(&self, id: FieldId) -> Option<&ForceField> {
        self.fields.get(id.0)
    }

    /// Adds a joint with [`JointSettings::default`] (no limits, no motor,
    /// unbreakable, connected bodies do not collide).
    pub fn add_joint(&mut self, a: BodyId, b: BodyId, kind: JointKind) -> Option<JointId> {
        self.add_joint_with(a, b, kind, JointSettings::default())
    }

    /// Adds a joint with explicit limits, motor, break threshold and contact
    /// filtering.
    ///
    /// Returns `None` when either handle is out of range or both name the same
    /// body. Joints are solved in insertion order after the contact solver on
    /// every velocity iteration, corrected in the split-impulse position pass,
    /// and their loads are checked against `break_impulse` after the step.
    pub fn add_joint_with(
        &mut self,
        a: BodyId,
        b: BodyId,
        kind: JointKind,
        settings: JointSettings,
    ) -> Option<JointId> {
        if a == b || a.index() >= self.bodies.len() || b.index() >= self.bodies.len() {
            return None;
        }
        let id = JointId(self.joints.len());
        let angle_rad = if matches!(kind, JointKind::Hinge { .. }) {
            hinge_angle_of(&self.bodies[a.index()], &self.bodies[b.index()], &kind)
                .map(|(angle, _)| angle)
                .unwrap_or(0.0)
        } else {
            0.0
        };
        self.joints.push(Joint {
            a,
            b,
            kind,
            settings,
            angle_rad,
        });
        self.joint_warm.push(JointWarmState::default());
        Some(id)
    }

    /// Replaces an existing joint's settings, keeping bodies and kind.
    ///
    /// Returns `false` for an out-of-range handle.
    pub fn set_joint_settings(&mut self, id: JointId, settings: JointSettings) -> bool {
        let Some(joint) = self.joints.get_mut(id.0) else {
            return false;
        };
        joint.settings = settings;
        if let Some(warm) = self.joint_warm.get_mut(id.0) {
            *warm = JointWarmState::default();
        }
        true
    }

    /// Joints that broke (were removed) during the most recent step, in
    /// ascending joint order.
    pub fn broken_joints(&self) -> &[Joint] {
        &self.broken
    }

    /// Current wrapped hinge angle of joint `id` in radians (body B relative
    /// to body A about A's hinge axis, in `[-π, π]`), or `None` for a
    /// non-hinge or unknown joint.
    pub fn hinge_angle(&self, id: JointId) -> Option<f64> {
        let joint = self.joints.get(id.0)?;
        let a = self.bodies.get(joint.a.index())?;
        let b = self.bodies.get(joint.b.index())?;
        hinge_angle_of(a, b, &joint.kind).map(|(angle, _)| angle)
    }

    /// Cumulative relative hinge angle of joint `id` in radians: the
    /// wrapped pose unwrapped to the branch closest to the joint's stored
    /// cumulative angle, so it keeps counting past `±π`. `None` for a
    /// non-hinge or unknown joint.
    pub fn hinge_angle_cumulative(&self, id: JointId) -> Option<f64> {
        let joint = self.joints.get(id.0)?;
        let a = self.bodies.get(joint.a.index())?;
        let b = self.bodies.get(joint.b.index())?;
        let (wrapped, _) = hinge_angle_of(a, b, &joint.kind)?;
        Some(unwrap_hinge_angle(wrapped, joint.angle_rad))
    }

    /// Sets a hinge's stored cumulative angle in radians and clears its warm
    /// cache. Returns `false` for an out-of-range handle, a non-hinge joint
    /// or a non-finite angle.
    pub fn set_joint_angle(&mut self, id: JointId, angle_rad: f64) -> bool {
        if !angle_rad.is_finite() {
            return false;
        }
        let Some(joint) = self.joints.get_mut(id.0) else {
            return false;
        };
        if !matches!(joint.kind, JointKind::Hinge { .. }) {
            return false;
        }
        joint.angle_rad = angle_rad;
        if let Some(warm) = self.joint_warm.get_mut(id.0) {
            *warm = JointWarmState::default();
        }
        true
    }

    /// Unwraps every hinge's stored cumulative angle to the branch closest to
    /// the current body pose, keeping external rotations/teleports and the
    /// split position pass in sync without jumping a full turn.
    fn refresh_joint_angles(&mut self) {
        for joint in &mut self.joints {
            if !matches!(joint.kind, JointKind::Hinge { .. }) {
                continue;
            }
            let Some(a) = self.bodies.get(joint.a.index()) else {
                continue;
            };
            let Some(b) = self.bodies.get(joint.b.index()) else {
                continue;
            };
            if let Some((wrapped, _)) = hinge_angle_of(a, b, &joint.kind) {
                joint.angle_rad = unwrap_hinge_angle(wrapped, joint.angle_rad);
            }
        }
    }

    /// Replaces an existing joint's kind, keeping its body pair. A hinge's
    /// cumulative angle is reset to the current wrapped pose of the new
    /// hinge frame; non-hinge joints reset the stored angle to `0`.
    ///
    /// Returns `false` for an out-of-range handle.
    pub fn set_joint(&mut self, id: JointId, kind: JointKind) -> bool {
        let Some(joint) = self.joints.get(id.0).copied() else {
            return false;
        };
        let angle_rad = if matches!(kind, JointKind::Hinge { .. }) {
            self.bodies
                .get(joint.a.index())
                .zip(self.bodies.get(joint.b.index()))
                .and_then(|(a, b)| hinge_angle_of(a, b, &kind))
                .map(|(angle, _)| angle)
                .unwrap_or(0.0)
        } else {
            0.0
        };
        if let Some(joint) = self.joints.get_mut(id.0) {
            joint.kind = kind;
            joint.angle_rad = angle_rad;
        }
        if let Some(warm) = self.joint_warm.get_mut(id.0) {
            *warm = JointWarmState::default();
        }
        true
    }

    /// Removes a joint by swapping in the last one; ids after it shift.
    pub fn remove_joint(&mut self, id: JointId) -> bool {
        if id.0 >= self.joints.len() {
            return false;
        }
        self.joints.swap_remove(id.0);
        if id.0 < self.joint_warm.len() {
            self.joint_warm.swap_remove(id.0);
        }
        true
    }

    /// Removes every joint.
    pub fn clear_joints(&mut self) {
        self.joints.clear();
        self.joint_warm.clear();
    }

    /// All joints in id order.
    pub fn joints(&self) -> &[Joint] {
        &self.joints
    }

    /// Immutable joint access.
    pub fn joint(&self, id: JointId) -> Option<&Joint> {
        self.joints.get(id.0)
    }

    /// Number of joints.
    pub fn joint_count(&self) -> usize {
        self.joints.len()
    }

    /// Adds a body and returns its stable handle.
    pub fn add_body(&mut self, desc: BodyDesc) -> BodyId {
        let id = BodyId(self.bodies.len());
        self.bodies.push(RigidBody::from_desc(&desc));
        id
    }

    /// Convenience helper: adds a dynamic body at `position`.
    pub fn add_dynamic(&mut self, shape: Shape, position: Vec3) -> BodyId {
        self.add_body(BodyDesc::dynamic(shape).at(position))
    }

    /// Convenience helper: adds a fixed body at `position`.
    pub fn add_fixed(&mut self, shape: Shape, position: Vec3) -> BodyId {
        self.add_body(BodyDesc::fixed(shape).at(position))
    }

    /// Number of bodies.
    pub fn len(&self) -> usize {
        self.bodies.len()
    }

    /// Whether the world has no bodies.
    pub fn is_empty(&self) -> bool {
        self.bodies.is_empty()
    }

    /// Immutable body access. Panics for out-of-range handles.
    pub fn body(&self, id: BodyId) -> &RigidBody {
        &self.bodies[id.0]
    }

    /// Mutable body access. Panics for out-of-range handles.
    pub fn body_mut(&mut self, id: BodyId) -> &mut RigidBody {
        &mut self.bodies[id.0]
    }

    /// All bodies in insertion order.
    pub fn bodies(&self) -> &[RigidBody] {
        &self.bodies
    }

    /// Contacts solved during the most recent step.
    pub fn contacts(&self) -> &[ContactManifold] {
        &self.contacts
    }

    /// Number of steps completed (wraps only after 2^64 steps).
    pub fn step_index(&self) -> u64 {
        self.step_index
    }

    /// Whether body `id` is asleep (`false` for fixed, awake or unknown ids).
    pub fn is_sleeping(&self, id: BodyId) -> bool {
        self.bodies
            .get(id.index())
            .is_some_and(|body| body.is_sleeping())
    }

    /// Wakes body `id` (a no-op for an awake or fixed body). Returns `false`
    /// for an out-of-range handle.
    pub fn wake_body(&mut self, id: BodyId) -> bool {
        match self.bodies.get_mut(id.index()) {
            Some(body) => {
                body.wake();
                true
            }
            None => false,
        }
    }

    /// How many dynamic bodies are asleep right now.
    pub fn sleeping_count(&self) -> usize {
        self.bodies.iter().filter(|b| b.is_sleeping()).count()
    }

    /// Wakes every sleeping body in an island that also holds an awake
    /// dynamic body (contacts and joints connect bodies into islands).
    fn wake_contact_islands(&mut self, manifolds: &[SolverManifold]) {
        let count = self.bodies.len();
        let pairs: Vec<(usize, usize)> = manifolds
            .iter()
            .filter(|m| self.bodies[m.a].is_dynamic() && self.bodies[m.b].is_dynamic())
            .map(|m| (m.a, m.b))
            .collect();
        let roots = island_roots(count, &self.joints, &pairs);
        let mut awake = vec![false; count];
        for (index, body) in self.bodies.iter().enumerate() {
            if body.is_active() {
                awake[roots[index]] = true;
            }
        }
        for (index, body) in self.bodies.iter_mut().enumerate() {
            if body.is_sleeping() && awake[roots[index]] {
                body.wake();
            }
        }
    }

    /// Advances the per-body sleep timers and puts whole resting islands to
    /// sleep once every active member has been at rest for `sleep_time`.
    fn update_sleeping(&mut self, dt: f64) {
        let count = self.bodies.len();
        let pairs: Vec<(usize, usize)> = self
            .contacts
            .iter()
            .filter(|m| {
                self.bodies[m.body_a.index()].is_dynamic()
                    && self.bodies[m.body_b.index()].is_dynamic()
            })
            .map(|m| (m.body_a.index(), m.body_b.index()))
            .collect();
        let roots = island_roots(count, &self.joints, &pairs);
        let linear = self.config.sleep_linear_threshold.max(0.0);
        let angular = self.config.sleep_angular_threshold.max(0.0);
        let hold = self.config.sleep_time.max(0.0);
        let mut resting = vec![true; count];
        let mut active_count = vec![0usize; count];
        let mut ready = vec![0usize; count];
        for (index, body) in self.bodies.iter().enumerate() {
            if !body.is_active() {
                continue;
            }
            let root = roots[index];
            active_count[root] += 1;
            let slow = length_sq(body.linear_velocity) <= linear * linear
                && length_sq(body.angular_velocity) <= angular * angular;
            if !slow {
                resting[root] = false;
            }
        }
        for (index, body) in self.bodies.iter_mut().enumerate() {
            if !body.is_active() {
                continue;
            }
            let root = roots[index];
            if resting[root] {
                body.sleep_timer += dt;
                if body.sleep_timer >= hold {
                    ready[root] += 1;
                }
            } else {
                body.sleep_timer = 0.0;
            }
        }
        for (index, body) in self.bodies.iter_mut().enumerate() {
            let root = roots[index];
            if body.is_active() && active_count[root] > 0 && ready[root] == active_count[root] {
                body.fall_asleep();
            }
        }
    }

    /// Total kinetic energy (translational + rotational) in joules.
    pub fn kinetic_energy(&self) -> f64 {
        self.bodies
            .iter()
            .filter(|body| body.is_active())
            .map(|body| {
                let v = body.linear_velocity;
                let w_world = body.angular_velocity;
                let w_local = body.rotation.conjugate().rotate(w_world);
                let rot = 0.5
                    * (body.inertia[0] * w_local[0] * w_local[0]
                        + body.inertia[1] * w_local[1] * w_local[1]
                        + body.inertia[2] * w_local[2] * w_local[2]);
                0.5 * body.mass * dot(v, v) + rot
            })
            .sum()
    }

    /// Advances the simulation by `dt` seconds and returns contact statistics.
    ///
    /// Non-finite or non-positive `dt` is ignored (empty stats, no state
    /// change); `dt` is clamped to `0.1` s to keep the semi-implicit integrator
    /// stable. For large gaps callers should sub-step.
    ///
    /// With [`SolverConfig::ccd`] on (the default), a step in which a dynamic
    /// body would move farther than [`SolverConfig::ccd_fraction`] of its
    /// smallest feature is split into equal sub-steps (at most
    /// [`SolverConfig::ccd_max_substeps`]), each a full solver pass, so fast
    /// bodies cannot jump through thin obstacles between narrow-phase samples.
    /// A step that needs no split runs the single pass unchanged. The
    /// statistics sum contact counts over the sub-steps and report the split
    /// in [`StepStats::substeps`]; [`PhysicsWorld::contacts`] and
    /// [`PhysicsWorld::broken_joints`] hold the step's results (joints broken
    /// in any sub-step are all reported).
    pub fn step(&mut self, dt: f64) -> StepStats {
        if !dt.is_finite() || dt <= 0.0 {
            return StepStats::default();
        }
        let dt = dt.min(0.1);
        self.broken.clear();
        if !self.bodies.iter().any(RigidBody::is_dynamic) {
            self.contacts.clear();
            self.step_index = self.step_index.wrapping_add(1);
            self.bodies.iter_mut().for_each(RigidBody::clear_forces);
            return StepStats {
                substeps: 1,
                ..StepStats::default()
            };
        }
        let substeps = ccd_substeps_for(self, dt);
        if substeps <= 1 {
            let mut stats = self.step_once(dt);
            stats.substeps = 1;
            return stats;
        }
        let sub_dt = dt / substeps as f64;
        let mut total = StepStats {
            substeps,
            ..StepStats::default()
        };
        for _ in 0..substeps {
            let stats = self.step_once(sub_dt);
            total.manifolds += stats.manifolds;
            total.contacts += stats.contacts;
            total.dynamic_bodies = stats.dynamic_bodies;
            total.broken_joints += stats.broken_joints;
        }
        total
    }

    /// One solver pass over `dt` (no CCD split). [`PhysicsWorld::step`] calls
    /// this once, or once per CCD sub-step.
    fn step_once(&mut self, dt: f64) -> StepStats {
        let dynamic_bodies = self.bodies.iter().filter(|b| b.is_active()).count();
        let broken_before = self.broken.len();
        if !self.joints.is_empty() {
            self.refresh_joint_angles();
        }
        let mut joint_states = vec![JointSolveState::default(); self.joints.len()];
        if self.config.warm_start {
            for (index, state) in joint_states.iter_mut().enumerate() {
                if let Some(warm) = self.joint_warm.get(index) {
                    state.motor_impulse = warm.motor_impulse;
                    state.limit_lower = warm.limit_lower;
                    state.limit_upper = warm.limit_upper;
                    state.anchor_impulse = warm.anchor_impulse;
                    state.align_impulse = warm.align_impulse;
                    state.align_axis = warm.align_axis;
                }
            }
        }

        // 1. Force fields: sampled in ascending body index, then field id
        //    order, and added as central forces for this step's integration.
        if !self.fields.is_empty() {
            for body in &mut self.bodies {
                if !body.is_active() {
                    continue;
                }
                let position = body.position();
                let velocity = body.linear_velocity();
                let mut accel = [0.0; 3];
                for field in &self.fields {
                    let sampled = field.sample(position, velocity, dt);
                    accel = add(accel, sampled);
                }
                if accel != [0.0; 3] && is_finite3(accel) {
                    body.apply_central_force(scale(accel, body.mass()));
                }
            }
        }

        // 1b. Soft springs accumulate forces at their anchors for this step.
        if !self.joints.is_empty() {
            solve_springs(&mut self.bodies, &self.joints, dt, &mut joint_states);
        }

        // 2. External forces, gravity and damping update velocities.
        for body in &mut self.bodies {
            body.integrate_velocities(self.gravity, dt);
        }

        // 3. Broad phase (sweep-and-prune on X, ascending index pairs) +
        //    narrow phase.
        let mut manifolds = detect_contacts(self, dt);
        // 3b. A sleeping island touched by an awake dynamic body wakes up
        //     before the solver runs, so the contact moves both sides.
        if self.config.sleep {
            self.wake_contact_islands(&manifolds);
        }
        // 3c. Warm start: re-apply the impulses cached for the same local
        //     contact anchors on the previous step, so the iteration loop
        //     starts from last step's answer instead of from zero.
        if self.config.warm_start {
            warm_start_manifolds(&mut self.bodies, &mut manifolds, &self.contact_cache);
            if !self.joints.is_empty() {
                warm_start_joints(&mut self.bodies, &self.joints, dt, &mut joint_states);
            }
        }

        // 4. Sequential impulse solver: contacts first, then joints in
        //    insertion order, repeated for every velocity iteration.
        let iterations = self.config.velocity_iterations.max(1);
        for _ in 0..iterations {
            for manifold in &mut manifolds {
                solve_manifold(&mut self.bodies, manifold);
            }
            if !self.joints.is_empty() {
                solve_joint_velocities(&mut self.bodies, &self.joints, dt, &mut joint_states);
                let use_limit_bias = self.config.position_correction <= 0.0;
                solve_hinge_actuators(
                    &mut self.bodies,
                    &self.joints,
                    dt,
                    &mut joint_states,
                    use_limit_bias,
                );
            }
        }

        // 5. Publish solved contacts.
        self.contacts = manifolds
            .iter()
            .map(|manifold| ContactManifold {
                body_a: BodyId(manifold.a),
                body_b: BodyId(manifold.b),
                normal: manifold
                    .points
                    .first()
                    .map(|point| point.normal)
                    .unwrap_or([0.0, 1.0, 0.0]),
                points: manifold
                    .points
                    .iter()
                    .map(|point| ContactPoint {
                        position: point.position,
                        penetration: point.penetration,
                        normal_impulse: point.normal_impulse,
                        tangent_impulse: point.tangent_impulse,
                    })
                    .collect(),
            })
            .collect();

        // 5a. Cache this step's joint actuator impulses for the next step's
        //     warm start; joints that break below are filtered out with their
        //     cache entries.
        if self.config.warm_start {
            self.joint_warm = joint_states
                .iter()
                .map(|state| JointWarmState {
                    motor_impulse: state.motor_impulse,
                    limit_lower: state.limit_lower,
                    limit_upper: state.limit_upper,
                    anchor_impulse: state.anchor_impulse,
                    align_impulse: state.align_impulse,
                    align_axis: state.align_axis,
                })
                .collect();
        } else {
            self.joint_warm.clear();
        }

        // 5b. Cache this step's solved impulses for the next step's warm
        //     start (body-local anchors were stored at contact detection).
        if self.config.warm_start {
            self.contact_cache = manifolds
                .iter()
                .map(|manifold| CachedManifold {
                    a: manifold.a,
                    b: manifold.b,
                    points: manifold
                        .points
                        .iter()
                        .map(|point| CachedContactPoint {
                            local_a: point.local_a,
                            local_b: point.local_b,
                            normal_impulse: point.normal_impulse,
                            tangent_impulse: point.tangent_impulse,
                        })
                        .collect(),
                })
                .collect();
        } else {
            self.contact_cache.clear();
        }

        // 6. Integrate positions and orientations with solved velocities.
        for body in &mut self.bodies {
            body.integrate_position(dt);
        }

        // 7. Split-impulse position correction: push remaining overlap out
        //    without touching linear/angular velocities. Contact points are
        //    re-measured from the current poses each iteration (nonlinear
        //    Gauss-Seidel) and pushed with the full linear + angular effective
        //    mass, like the joint position pass below.
        let position_iterations = self.config.position_iterations;
        let correction = self.config.position_correction.clamp(0.0, 1.0);
        let slop = self.config.penetration_slop.max(0.0);
        if correction > 0.0 {
            for _ in 0..position_iterations {
                solve_contact_positions(&mut self.bodies, &manifolds, correction, slop);
                if !self.joints.is_empty() {
                    solve_joint_positions(
                        &mut self.bodies,
                        &self.joints,
                        correction,
                        slop,
                        &joint_states,
                    );
                }
            }
        }
        if !self.joints.is_empty() {
            self.refresh_joint_angles();
        }
        // 8. Break joints whose accumulated constraint impulse exceeded their
        //    threshold; removed joints are reported through `broken_joints`.
        if !self.joints.is_empty() {
            let old_warm = std::mem::take(&mut self.joint_warm);
            let mut kept = Vec::with_capacity(self.joints.len());
            let mut kept_warm = Vec::with_capacity(old_warm.len());
            for (index, joint) in self.joints.drain(..).enumerate() {
                let state = &joint_states[index];
                let broke = state.broken
                    || joint
                        .settings
                        .break_impulse
                        .filter(|threshold| threshold.is_finite() && *threshold >= 0.0)
                        .is_some_and(|threshold| state.load > threshold);
                if broke {
                    self.broken.push(joint);
                } else {
                    kept.push(joint);
                    if let Some(warm) = old_warm.get(index) {
                        kept_warm.push(*warm);
                    }
                }
            }
            self.joints = kept;
            if self.config.warm_start {
                self.joint_warm = kept_warm;
            }
        }
        // 9. Sleeping islands: an island whose dynamic bodies all stayed
        //    under the speed thresholds for `sleep_time` falls asleep as one.
        if self.config.sleep {
            self.update_sleeping(dt);
        }
        let sleeping_bodies = self.bodies.iter().filter(|b| b.is_sleeping()).count();
        let stats = StepStats {
            manifolds: manifolds.len(),
            contacts: manifolds.iter().map(|m| m.points.len()).sum(),
            dynamic_bodies,
            broken_joints: self.broken.len() - broken_before,
            substeps: 0,
            sleeping_bodies,
        };
        self.step_index = self.step_index.wrapping_add(1);
        stats
    }
}

/// Converts metres to engine millimetres (rounding to nearest).
pub fn meters_to_mm(position: Vec3) -> [i64; 3] {
    [
        (position[0] * 1000.0).round() as i64,
        (position[1] * 1000.0).round() as i64,
        (position[2] * 1000.0).round() as i64,
    ]
}

/// Converts engine millimetres to metres.
pub fn mm_to_meters(position: [i64; 3]) -> Vec3 {
    [
        position[0] as f64 / 1000.0,
        position[1] as f64 / 1000.0,
        position[2] as f64 / 1000.0,
    ]
}

#[cfg(test)]
mod joint_warm_tests {
    use super::*;
    use crate::joint::JointMotor;

    fn hinge_world() -> (PhysicsWorld, JointId, BodyId) {
        let mut world = PhysicsWorld::new([0.0; 3]);
        let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
        let arm = world.add_body(
            BodyDesc::dynamic(Shape::cuboid([0.5, 0.1, 0.1]))
                .at([0.5, 0.0, 0.0])
                .with_mass(1.0),
        );
        let settings = JointSettings {
            limits: Some([-0.5, 0.5]),
            motor: Some(JointMotor {
                target_velocity: 0.0,
                max_torque: 100.0,
            }),
            ..JointSettings::default()
        };
        let joint = world
            .add_joint_with(
                post,
                arm,
                JointKind::hinge([0.0; 3], [-0.5, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
                settings,
            )
            .expect("hinge");
        world.body_mut(arm).set_angular_velocity([0.0, 5.0, 0.0]);
        (world, joint, arm)
    }

    #[test]
    fn joint_warm_cache_is_populated_and_cleared_on_mutation() {
        let (mut world, joint, _arm) = hinge_world();
        assert_eq!(world.joint_warm.len(), 1);
        world.step(1.0 / 60.0);
        let warm = world.joint_warm[0];
        assert!(
            warm.motor_impulse != 0.0,
            "motor should leave a cached braking impulse: {warm:?}"
        );

        // Changing settings, changing kind, removing and clearing all drop
        // the cached actuator impulse.
        assert!(world.set_joint_settings(joint, JointSettings::default()));
        assert_eq!(world.joint_warm[0].motor_impulse, 0.0);
        world.step(1.0 / 60.0);
        assert!(world.set_joint(joint, JointKind::distance([0.0; 3], [0.0; 3], 1.0)));
        assert_eq!(world.joint_warm[0].motor_impulse, 0.0);
        assert!(world.remove_joint(joint));
        assert!(world.joint_warm.is_empty());

        let (mut world, joint, _) = hinge_world();
        world.clear_joints();
        assert!(world.joints.is_empty() && world.joint_warm.is_empty());
        assert!(!world.remove_joint(joint));

        // With warm starting disabled the cache stays empty.
        let (mut world, _, _) = hinge_world();
        world.config.warm_start = false;
        world.step(1.0 / 60.0);
        assert!(world.joint_warm.is_empty());
    }

    #[test]
    fn hinge_anchor_and_alignment_warm_cache_populates_from_tilt() {
        let mut world = PhysicsWorld::new([0.0; 3]);
        let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
        let arm = world.add_body(
            BodyDesc::dynamic(Shape::cuboid([0.5, 0.1, 0.1]))
                .at([0.5, 0.0, 0.0])
                .with_mass(1.0),
        );
        world
            .add_joint(
                post,
                arm,
                JointKind::hinge([0.0; 3], [-0.5, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
            )
            .expect("hinge");
        // Tilt the arm so the axis-alignment rows carry real impulses.
        world
            .body_mut(arm)
            .set_rotation(crate::math::Quat::from_axis_angle([1.0, 0.0, 0.0], 0.2));
        world.body_mut(arm).set_linear_velocity([0.0, 0.0, 2.0]);
        world.step(1.0 / 60.0);
        let warm = world.joint_warm[0];
        assert!(
            warm.anchor_impulse.iter().any(|value| value.abs() > 1.0e-6),
            "hinge anchor rows should cache an impulse: {warm:?}"
        );
        assert!(
            warm.align_impulse.iter().any(|value| value.abs() > 1.0e-6),
            "hinge alignment rows should cache an impulse: {warm:?}"
        );
        assert!(
            warm.align_axis[1] > 0.8,
            "alignment cache stores the hinge axis: {warm:?}"
        );
        // Replaying the cached anchor/alignment rows stays finite and bounded.
        world.step(1.0 / 60.0);
        let body = world.body(arm);
        assert!(
            body.linear_velocity()
                .iter()
                .chain(body.angular_velocity().iter())
                .all(|value| value.is_finite() && value.abs() < 100.0),
            "warm-started hinge stays bounded"
        );
    }

    #[test]
    fn distance_joint_warm_cache_replays_axial_impulse() {
        let mut world = PhysicsWorld::new([0.0; 3]);
        let a = world.add_body(BodyDesc::dynamic(Shape::cube(0.1)).with_mass(1.0));
        let b = world.add_body(
            BodyDesc::dynamic(Shape::cube(0.1))
                .at([1.2, 0.0, 0.0])
                .with_mass(1.0),
        );
        world
            .add_joint(a, b, JointKind::distance([0.0; 3], [0.0; 3], 1.0))
            .expect("distance");
        world.body_mut(b).set_linear_velocity([2.0, 0.0, 0.0]);
        world.step(1.0 / 60.0);
        let warm = world.joint_warm[0];
        assert!(
            warm.anchor_impulse[0].abs() > 1.0e-6,
            "distance rod should cache its axial impulse: {warm:?}"
        );
        assert_eq!(warm.anchor_impulse[1], 0.0);
        assert_eq!(warm.anchor_impulse[2], 0.0);
        world.step(1.0 / 60.0);
        let distance = crate::math::length(crate::math::sub(
            world.body(b).position(),
            world.body(a).position(),
        ));
        assert!(
            (distance - 1.0).abs() < 0.05,
            "warm-started rod keeps its rest length: {distance}"
        );
    }
}
