//! Physics world: broad phase, sequential-impulse contact solver and
//! integration.

use crate::body::{BodyDesc, RigidBody};
use crate::collide::{collide_pair, ContactCandidate};
use crate::field::{FieldId, ForceField};
use crate::joint::{
    hinge_angle_of, solve_hinge_actuators, solve_joint_positions, solve_joint_velocities,
    solve_springs, Joint, JointId, JointKind, JointSettings, JointSolveState,
};
use crate::math::{
    add, cross, dot, is_finite3, length, length_sq, normalize_or, scale, sub, Quat, Vec3,
};
use crate::shape::Shape;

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
    /// Sequential impulse iterations per step (`>= 1`). Defaults to 16: with
    /// warm starting and the nonlinear position pass below, 16 iterations hold
    /// a 10-cube stack at rest; 8 iterations only hold about 6 cubes before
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
            velocity_iterations: 16,
            position_iterations: 2,
            position_correction: 0.4,
            penetration_slop: 0.005,
            warm_start: true,
            restitution_threshold: 1.0,
            ccd: false,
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
        self.joints.push(Joint {
            a,
            b,
            kind,
            settings,
        });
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
        true
    }

    /// Joints that broke (were removed) during the most recent step, in
    /// ascending joint order.
    pub fn broken_joints(&self) -> &[Joint] {
        &self.broken
    }

    /// Current hinge angle of joint `id` in radians (body B relative to body A
    /// about A's hinge axis), or `None` for a non-hinge or unknown joint.
    pub fn hinge_angle(&self, id: JointId) -> Option<f64> {
        let joint = self.joints.get(id.0)?;
        let a = self.bodies.get(joint.a.index())?;
        let b = self.bodies.get(joint.b.index())?;
        hinge_angle_of(a, b, &joint.kind).map(|(angle, _)| angle)
    }

    /// Replaces an existing joint's kind, keeping its body pair.
    ///
    /// Returns `false` for an out-of-range handle.
    pub fn set_joint(&mut self, id: JointId, kind: JointKind) -> bool {
        let Some(joint) = self.joints.get_mut(id.0) else {
            return false;
        };
        joint.kind = kind;
        true
    }

    /// Removes a joint by swapping in the last one; ids after it shift.
    pub fn remove_joint(&mut self, id: JointId) -> bool {
        if id.0 >= self.joints.len() {
            return false;
        }
        self.joints.swap_remove(id.0);
        true
    }

    /// Removes every joint.
    pub fn clear_joints(&mut self) {
        self.joints.clear();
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
        let substeps = self.ccd_substeps(dt);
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

    /// How many equal sub-steps [`PhysicsWorld::step`] should run for `dt`.
    ///
    /// One when CCD is off or no dynamic body is fast enough to move more
    /// than `ccd_fraction` of its smallest feature in `dt`; otherwise the
    /// largest ratio needed by any body, capped at `ccd_max_substeps`. Linear
    /// travel is `|v| * dt`; rotation counts as `|omega| * bounding_radius *
    /// dt`, so a spinning long box is split too.
    fn ccd_substeps(&self, dt: f64) -> usize {
        if !self.config.ccd {
            return 1;
        }
        let max_substeps = self.config.ccd_max_substeps.max(1);
        let fraction = if self.config.ccd_fraction.is_finite() {
            self.config.ccd_fraction.clamp(0.05, 1.0)
        } else {
            0.5
        };
        let mut substeps = 1usize;
        for body in &self.bodies {
            if !body.is_dynamic() {
                continue;
            }
            let linear = length(body.linear_velocity);
            let radius = shape_bounding_radius(&body.shape);
            let angular = length(body.angular_velocity) * radius;
            let travel = (linear + angular) * dt;
            if !travel.is_finite() || travel <= 0.0 {
                continue;
            }
            let feature = (shape_smallest_feature(&body.shape) * fraction).max(1.0e-6);
            let needed = (travel / feature).ceil();
            if needed.is_finite() && needed > substeps as f64 {
                substeps = needed.min(max_substeps as f64) as usize;
            }
        }
        substeps.clamp(1, max_substeps)
    }

    /// One solver pass over `dt` (no CCD split). [`PhysicsWorld::step`] calls
    /// this once, or once per CCD sub-step.
    fn step_once(&mut self, dt: f64) -> StepStats {
        let dynamic_bodies = self.bodies.iter().filter(|b| b.is_active()).count();
        let broken_before = self.broken.len();
        let mut joint_states = vec![JointSolveState::default(); self.joints.len()];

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

        // 3. Broad phase (AABB overlap, ascending index pairs) + narrow phase.
        let mut manifolds = self.detect_contacts();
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
                solve_hinge_actuators(&mut self.bodies, &self.joints, dt, &mut joint_states);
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
        // 8. Break joints whose accumulated constraint impulse exceeded their
        //    threshold; removed joints are reported through `broken_joints`.
        if !self.joints.is_empty() {
            let mut kept = Vec::with_capacity(self.joints.len());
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
                }
            }
            self.joints = kept;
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

    fn detect_contacts(&self) -> Vec<SolverManifold> {
        let mut manifolds = Vec::new();
        let count = self.bodies.len();
        let mut aabbs: Vec<(Vec3, Vec3)> = Vec::with_capacity(count);
        for body in &self.bodies {
            aabbs.push(body.shape.aabb(body.position, body.rotation));
        }
        let filtered: Vec<(usize, usize)> = self
            .joints
            .iter()
            .filter(|joint| !joint.settings.collide_connected)
            .map(|joint| {
                let a = joint.a.index();
                let b = joint.b.index();
                if a < b {
                    (a, b)
                } else {
                    (b, a)
                }
            })
            .collect();
        for i in 0..count {
            for j in (i + 1)..count {
                if !filtered.is_empty() && filtered.contains(&(i, j)) {
                    continue;
                }
                let a = &self.bodies[i];
                let b = &self.bodies[j];
                if !a.is_dynamic() && !b.is_dynamic() {
                    continue;
                }
                let (min_a, max_a) = aabbs[i];
                let (min_b, max_b) = aabbs[j];
                if max_a[0] < min_b[0]
                    || max_b[0] < min_a[0]
                    || max_a[1] < min_b[1]
                    || max_b[1] < min_a[1]
                    || max_a[2] < min_b[2]
                    || max_b[2] < min_a[2]
                {
                    continue;
                }
                let candidates: Vec<ContactCandidate> = collide_pair(
                    a.shape, a.position, a.rotation, b.shape, b.position, b.rotation,
                );
                if candidates.is_empty() {
                    continue;
                }
                let friction = (a.friction * b.friction).sqrt();
                let restitution = a.restitution.max(b.restitution);
                let threshold = self.config.restitution_threshold;
                let inv_a = a.rotation.conjugate();
                let inv_b = b.rotation.conjugate();
                let points: Vec<SolverPoint> = candidates
                    .into_iter()
                    .map(|candidate| {
                        let normal = normalize_or(candidate.normal, [0.0, 1.0, 0.0]);
                        let r_a = sub(candidate.point, a.position);
                        let r_b = sub(candidate.point, b.position);
                        let penetration = candidate.penetration.max(0.0);
                        // Position-solver anchors: A's anchor is the contact point
                        // itself, B's anchor sits `penetration` along -normal from
                        // it, so the anchor separation at detection is exactly
                        // -penetration (a single shared point would make it zero
                        // and the position pass would have nothing to push out).
                        let b_anchor = sub(candidate.point, scale(normal, penetration));
                        let r_b_anchor = sub(b_anchor, b.position);
                        let tangent = tangent_basis(normal);
                        let vn0 = dot(relative_velocity(a, b, r_a, r_b), normal);
                        let restitution_bias = if vn0 < -threshold {
                            -restitution * vn0
                        } else {
                            0.0
                        };
                        SolverPoint {
                            position: candidate.point,
                            penetration,
                            normal,
                            tangent,
                            r_a,
                            r_b,
                            local_a: inv_a.rotate(r_a),
                            local_b: inv_b.rotate(r_b_anchor),
                            normal_impulse: 0.0,
                            tangent_impulse: [0.0; 2],
                            restitution_bias,
                        }
                    })
                    .collect();
                manifolds.push(SolverManifold {
                    a: i,
                    b: j,
                    friction,
                    points,
                });
            }
        }
        manifolds
    }
}

/// Root of `index` in the union-find forest `parent`.
fn island_root(parent: &mut [usize], mut index: usize) -> usize {
    while parent[index] != index {
        parent[index] = parent[parent[index]];
        index = parent[index];
    }
    index
}

fn island_union(parent: &mut [usize], a: usize, b: usize) {
    let root_a = island_root(parent, a);
    let root_b = island_root(parent, b);
    if root_a != root_b {
        parent[root_b] = root_a;
    }
}

/// Groups bodies into islands connected by `pairs` (dynamic-dynamic contacts)
/// and joints. Returns the root index of each body; fixed bodies are nodes
/// but never bridge two dynamic bodies because only dynamic-dynamic pairs
/// are unioned.
fn island_roots(count: usize, joints: &[Joint], pairs: &[(usize, usize)]) -> Vec<usize> {
    let mut parent: Vec<usize> = (0..count).collect();
    for &(a, b) in pairs {
        island_union(&mut parent, a, b);
    }
    for joint in joints {
        island_union(&mut parent, joint.a.index(), joint.b.index());
    }
    (0..count)
        .map(|index| island_root(&mut parent, index))
        .collect()
}

/// Largest distance from a shape's centre to any of its points: the radius of
/// its bounding sphere. Used to turn angular speed into surface travel.
fn shape_bounding_radius(shape: &Shape) -> f64 {
    match *shape {
        Shape::Sphere { radius } => radius,
        Shape::Box { half_extents } => length(half_extents),
        Shape::Capsule {
            radius,
            half_height,
        } => radius + half_height,
    }
}

/// Smallest thickness of a shape: the linear distance a body can travel in
/// one CCD sub-step before it could skip over this feature.
fn shape_smallest_feature(shape: &Shape) -> f64 {
    match *shape {
        Shape::Sphere { radius } => radius,
        Shape::Box { half_extents } => half_extents[0].min(half_extents[1]).min(half_extents[2]),
        Shape::Capsule {
            radius,
            half_height,
        } => {
            if half_height > 0.0 {
                radius.min(half_height)
            } else {
                radius
            }
        }
    }
}

fn tangent_basis(normal: Vec3) -> [Vec3; 2] {
    let helper = if normal[0].abs() > 0.577 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t1 = normalize_or(cross(normal, helper), [1.0, 0.0, 0.0]);
    let t2 = normalize_or(cross(normal, t1), [0.0, 0.0, 1.0]);
    [t1, t2]
}

fn effective_mass(a: &RigidBody, b: &RigidBody, r_a: Vec3, r_b: Vec3, direction: Vec3) -> f64 {
    let mut k = a.inv_mass + b.inv_mass;
    if a.is_dynamic() {
        let angular = cross(a.inv_inertia_world(cross(r_a, direction)), r_a);
        k += dot(angular, direction);
    }
    if b.is_dynamic() {
        let angular = cross(b.inv_inertia_world(cross(r_b, direction)), r_b);
        k += dot(angular, direction);
    }
    k.max(1.0e-12)
}

fn relative_velocity(a: &RigidBody, b: &RigidBody, r_a: Vec3, r_b: Vec3) -> Vec3 {
    let va = add(a.linear_velocity, cross(a.angular_velocity, r_a));
    let vb = add(b.linear_velocity, cross(b.angular_velocity, r_b));
    sub(vb, va)
}

fn apply_impulse_pair(a: &mut RigidBody, b: &mut RigidBody, r_a: Vec3, r_b: Vec3, impulse: Vec3) {
    if a.is_dynamic() {
        a.linear_velocity = sub(a.linear_velocity, scale(impulse, a.inv_mass));
        let torque = cross(r_a, impulse);
        a.angular_velocity = sub(a.angular_velocity, a.inv_inertia_world(torque));
    }
    if b.is_dynamic() {
        b.linear_velocity = add(b.linear_velocity, scale(impulse, b.inv_mass));
        let torque = cross(r_b, impulse);
        b.angular_velocity = add(b.angular_velocity, b.inv_inertia_world(torque));
    }
}

/// Local-anchor distance (metres) within which a regenerated contact point
/// counts as the same contact as a cached point from the previous step.
/// Face manifolds regenerate at the same local corners (so the match is exact
/// to rounding); 2 cm tolerates small clipping changes without letting
/// distinct corners of a small box borrow each other's impulse.
const CONTACT_MATCH_DISTANCE: f64 = 0.02;

/// Warm-start every manifold whose body pair also touched on the previous
/// step: match each new point to the cached point with the nearest
/// body-local anchors on both bodies, seed its accumulated impulses from the
/// cache and apply them to the bodies. The iteration loop then adds its
/// corrections on top, so the solver starts from last step's answer. Points
/// without a match start at zero as before.
fn warm_start_manifolds(
    bodies: &mut [RigidBody],
    manifolds: &mut [SolverManifold],
    cache: &[CachedManifold],
) {
    if cache.is_empty() {
        return;
    }
    let limit_sq = CONTACT_MATCH_DISTANCE * CONTACT_MATCH_DISTANCE;
    for manifold in manifolds.iter_mut() {
        let Some(cached) = cache
            .iter()
            .find(|entry| entry.a == manifold.a && entry.b == manifold.b)
        else {
            continue;
        };
        // Each new point already carries its body-local anchors; match it to
        // the cached point nearest in local space (first minimum wins, so the
        // result does not depend on iteration order).
        let matches: Vec<Option<(f64, [f64; 2])>> = manifold
            .points
            .iter()
            .map(|point| {
                let local_a = point.local_a;
                let local_b = point.local_b;
                let mut best: Option<(f64, &CachedContactPoint)> = None;
                for old in &cached.points {
                    let da = sub(local_a, old.local_a);
                    let db = sub(local_b, old.local_b);
                    if dot(da, da) >= limit_sq || dot(db, db) >= limit_sq {
                        continue;
                    }
                    let d2 = dot(da, da) + dot(db, db);
                    if best.is_none_or(|(best_d2, _)| d2 < best_d2) {
                        best = Some((d2, old));
                    }
                }
                best.map(|(_, old)| (old.normal_impulse.max(0.0), old.tangent_impulse))
            })
            .collect();
        for (point, matched) in manifold.points.iter_mut().zip(matches) {
            let Some((normal_impulse, tangent_impulse)) = matched else {
                continue;
            };
            if !normal_impulse.is_finite() {
                continue;
            }
            let max_friction = manifold.friction * normal_impulse;
            let mut clamped = [0.0; 2];
            for (index, value) in tangent_impulse.into_iter().enumerate() {
                if value.is_finite() {
                    clamped[index] = value.clamp(-max_friction, max_friction);
                }
            }
            point.normal_impulse = normal_impulse;
            point.tangent_impulse = clamped;
            let mut impulse = scale(point.normal, normal_impulse);
            for (index, tangent) in point.tangent.into_iter().enumerate() {
                impulse = add(impulse, scale(tangent, clamped[index]));
            }
            // `a < b` for every manifold (ascending pair order), so the two
            // bodies come from disjoint halves of the slice.
            let (left, right) = bodies.split_at_mut(manifold.b);
            apply_impulse_pair(
                &mut left[manifold.a],
                &mut right[0],
                point.r_a,
                point.r_b,
                impulse,
            );
        }
    }
}

/// Position-only impulse at a contact arm: shifts the centre and rotates the
/// body to close penetration, never touching velocities (split impulse).
fn apply_position_impulse(body: &mut RigidBody, r: Vec3, impulse: Vec3, sign: f64) {
    if !body.is_dynamic() {
        return;
    }
    let scaled = scale(impulse, sign);
    body.position = add(body.position, scale(scaled, body.inv_mass));
    let delta_angle = body.inv_inertia_world(cross(r, scaled));
    let angle = length(delta_angle);
    if angle.is_finite() && angle >= 1.0e-12 {
        let axis = scale(delta_angle, 1.0 / angle);
        body.rotation = Quat::from_axis_angle(axis, angle)
            .compose(body.rotation)
            .normalized();
    }
}

/// Nonlinear Gauss-Seidel position pass over the contact manifolds.
///
/// Each point's penetration is re-derived from the bodies' current poses
/// (local anchors rotated by the current orientations), so rotations produced
/// by earlier pushes are accounted for instead of re-using the detection-time
/// depth. The push uses the full point effective mass along the normal (linear
/// plus angular response) scaled by `correction`, leaving `slop` untouched.
/// Velocities are not modified.
fn solve_contact_positions(
    bodies: &mut [RigidBody],
    manifolds: &[SolverManifold],
    correction: f64,
    slop: f64,
) {
    for manifold in manifolds {
        // `a < b` for every manifold (ascending pair order).
        let (left, right) = bodies.split_at_mut(manifold.b);
        let a = &mut left[manifold.a];
        let b = &mut right[0];
        if !a.is_dynamic() && !b.is_dynamic() {
            continue;
        }
        for point in &manifold.points {
            let r_a = a.rotation.rotate(point.local_a);
            let r_b = b.rotation.rotate(point.local_b);
            let separation = dot(
                sub(add(b.position, r_b), add(a.position, r_a)),
                point.normal,
            );
            let excess = -separation - slop;
            if excess <= 0.0 {
                continue;
            }
            let k = effective_mass(a, b, r_a, r_b, point.normal);
            if !k.is_finite() || k <= 0.0 {
                continue;
            }
            let lambda = excess * correction / k;
            if !lambda.is_finite() {
                continue;
            }
            let impulse = scale(point.normal, lambda);
            apply_position_impulse(a, r_a, impulse, -1.0);
            apply_position_impulse(b, r_b, impulse, 1.0);
        }
    }
}

fn solve_manifold(bodies: &mut [RigidBody], manifold: &mut SolverManifold) {
    let mut a = bodies[manifold.a];
    let mut b = bodies[manifold.b];
    if !a.is_dynamic() && !b.is_dynamic() {
        return;
    }
    for point in &mut manifold.points {
        let normal = point.normal;
        let r_a = point.r_a;
        let r_b = point.r_b;

        // Normal impulse: target separating speed is the pre-computed
        // restitution bias (zero for resting/inelastic contacts).
        let rel = relative_velocity(&a, &b, r_a, r_b);
        let vn = dot(rel, normal);
        let k_n = effective_mass(&a, &b, r_a, r_b, normal);
        let lambda = (point.restitution_bias - vn) / k_n;
        let old = point.normal_impulse;
        let new = (old + lambda).max(0.0);
        let delta = new - old;
        point.normal_impulse = new;
        if delta != 0.0 {
            apply_impulse_pair(&mut a, &mut b, r_a, r_b, scale(normal, delta));
        }

        // Coulomb friction along two tangents.
        let max_friction = manifold.friction * point.normal_impulse;
        for (index, tangent) in point.tangent.into_iter().enumerate() {
            let rel = relative_velocity(&a, &b, r_a, r_b);
            let vt = dot(rel, tangent);
            let k_t = effective_mass(&a, &b, r_a, r_b, tangent);
            let lambda_t = -vt / k_t;
            let old = point.tangent_impulse[index];
            let new = (old + lambda_t).clamp(-max_friction, max_friction);
            let delta = new - old;
            point.tangent_impulse[index] = new;
            if delta != 0.0 {
                apply_impulse_pair(&mut a, &mut b, r_a, r_b, scale(tangent, delta));
            }
        }
    }
    bodies[manifold.a] = a;
    bodies[manifold.b] = b;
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
