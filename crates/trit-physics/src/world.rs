//! Physics world: broad phase, sequential-impulse contact solver and
//! integration.

use crate::body::{BodyDesc, RigidBody};
use crate::collide::{collide_pair, ContactCandidate};
use crate::field::{FieldId, ForceField};
use crate::joint::{
    solve_joint_positions, solve_joint_velocities, solve_springs, Joint, JointId, JointKind,
};
use crate::math::{add, cross, dot, is_finite3, normalize_or, scale, sub, Vec3};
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
    /// Sequential impulse iterations per step (`>= 1`).
    pub velocity_iterations: usize,
    /// Position-correction iterations after integration (`0` disables the
    /// split-impulse overlap push-out).
    pub position_iterations: usize,
    /// Fraction of the remaining penetration removed per position iteration
    /// (`0..=1`), applied as a direct split from velocity integration.
    pub position_correction: f64,
    /// Penetration tolerated before position correction pushes bodies apart.
    pub penetration_slop: f64,
    /// Approach speed (m/s) below which restitution is ignored.
    pub restitution_threshold: f64,
}

impl Default for SolverConfig {
    fn default() -> Self {
        Self {
            velocity_iterations: 8,
            position_iterations: 2,
            position_correction: 0.4,
            penetration_slop: 0.005,
            restitution_threshold: 1.0,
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
}

struct SolverPoint {
    position: Vec3,
    penetration: f64,
    normal: Vec3,
    tangent: [Vec3; 2],
    r_a: Vec3,
    r_b: Vec3,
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
    config: SolverConfig,
    contacts: Vec<ContactManifold>,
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
            config: SolverConfig::default(),
            contacts: Vec::new(),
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

    /// Adds a joint between two existing bodies and returns its handle.
    ///
    /// Returns `None` when either handle is out of range or both name the same
    /// body. Joints are solved in insertion order after the contact solver on
    /// every velocity iteration and corrected in the split-impulse position
    /// pass, so identical inputs stay bit-identical.
    pub fn add_joint(&mut self, a: BodyId, b: BodyId, kind: JointKind) -> Option<JointId> {
        if a == b || a.index() >= self.bodies.len() || b.index() >= self.bodies.len() {
            return None;
        }
        let id = JointId(self.joints.len());
        self.joints.push(Joint { a, b, kind });
        Some(id)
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

    /// Total kinetic energy (translational + rotational) in joules.
    pub fn kinetic_energy(&self) -> f64 {
        self.bodies
            .iter()
            .filter(|body| body.is_dynamic())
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
    pub fn step(&mut self, dt: f64) -> StepStats {
        if !dt.is_finite() || dt <= 0.0 {
            return StepStats::default();
        }
        let dt = dt.min(0.1);
        let dynamic_bodies = self.bodies.iter().filter(|b| b.is_dynamic()).count();
        if dynamic_bodies == 0 {
            self.contacts.clear();
            self.step_index = self.step_index.wrapping_add(1);
            self.bodies.iter_mut().for_each(RigidBody::clear_forces);
            return StepStats {
                manifolds: 0,
                contacts: 0,
                dynamic_bodies: 0,
            };
        }

        // 1. Force fields: sampled in ascending body index, then field id
        //    order, and added as central forces for this step's integration.
        if !self.fields.is_empty() {
            for body in &mut self.bodies {
                if !body.is_dynamic() {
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
            solve_springs(&mut self.bodies, &self.joints);
        }

        // 2. External forces, gravity and damping update velocities.
        for body in &mut self.bodies {
            body.integrate_velocities(self.gravity, dt);
        }

        // 3. Broad phase (AABB overlap, ascending index pairs) + narrow phase.
        let mut manifolds = self.detect_contacts();

        // 4. Sequential impulse solver: contacts first, then joints in
        //    insertion order, repeated for every velocity iteration.
        let iterations = self.config.velocity_iterations.max(1);
        for _ in 0..iterations {
            for manifold in &mut manifolds {
                solve_manifold(&mut self.bodies, manifold);
            }
            if !self.joints.is_empty() {
                solve_joint_velocities(&mut self.bodies, &self.joints, dt);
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

        // 6. Integrate positions and orientations with solved velocities.
        for body in &mut self.bodies {
            body.integrate_position(dt);
        }

        // 7. Split-impulse position correction: push remaining overlap out
        //    without injecting energy into linear/angular velocities.
        let position_iterations = self.config.position_iterations;
        let correction = self.config.position_correction.clamp(0.0, 1.0);
        let slop = self.config.penetration_slop.max(0.0);
        if correction > 0.0 {
            for _ in 0..position_iterations {
                for manifold in &mut manifolds {
                    let mut a = self.bodies[manifold.a];
                    let mut b = self.bodies[manifold.b];
                    let inv_sum = a.inv_mass + b.inv_mass;
                    if inv_sum <= 0.0 {
                        continue;
                    }
                    for point in &mut manifold.points {
                        let excess = point.penetration - slop;
                        if excess <= 0.0 {
                            continue;
                        }
                        let push = excess * correction / inv_sum;
                        if a.is_dynamic() {
                            a.position = sub(a.position, scale(point.normal, push * a.inv_mass));
                        }
                        if b.is_dynamic() {
                            b.position = add(b.position, scale(point.normal, push * b.inv_mass));
                        }
                        point.penetration = (point.penetration - excess * correction).max(0.0);
                    }
                    self.bodies[manifold.a] = a;
                    self.bodies[manifold.b] = b;
                }
                if !self.joints.is_empty() {
                    solve_joint_positions(&mut self.bodies, &self.joints, correction, slop);
                }
            }
        }
        let stats = StepStats {
            manifolds: manifolds.len(),
            contacts: manifolds.iter().map(|m| m.points.len()).sum(),
            dynamic_bodies,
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
        for i in 0..count {
            for j in (i + 1)..count {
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
                let points: Vec<SolverPoint> = candidates
                    .into_iter()
                    .map(|candidate| {
                        let normal = normalize_or(candidate.normal, [0.0, 1.0, 0.0]);
                        let r_a = sub(candidate.point, a.position);
                        let r_b = sub(candidate.point, b.position);
                        let tangent = tangent_basis(normal);
                        let vn0 = dot(relative_velocity(a, b, r_a, r_b), normal);
                        let restitution_bias = if vn0 < -threshold {
                            -restitution * vn0
                        } else {
                            0.0
                        };
                        SolverPoint {
                            position: candidate.point,
                            penetration: candidate.penetration.max(0.0),
                            normal,
                            tangent,
                            r_a,
                            r_b,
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
