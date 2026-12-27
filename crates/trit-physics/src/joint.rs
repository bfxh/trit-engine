//! Joints and constraints between rigid bodies.
//!
//! Three kinds are provided, all deterministic (fixed iteration order, no
//! hashing, no platform-dependent trigonometry beyond the shared `f64` math
//! already used by the contact solver):
//!
//! - [`JointKind::Distance`] — a rigid rod between two local anchors: the
//!   distance between the world anchors is kept at `rest_length`.
//! - [`JointKind::Hinge`] — a revolute joint: the two anchors coincide and the
//!   two body-local axes stay parallel, leaving rotation about that axis free.
//! - [`JointKind::Spring`] — a soft, force-based spring-damper along the line
//!   between the anchors (`F = -k·(len - rest) - c·v_rel`), accumulated as
//!   forces at the anchors before velocity integration so it also produces
//!   torque.
//!
//! Distance and hinge are solved like contacts: sequential impulses over the
//! solver's `velocity_iterations` with a Baumgarte bias for drift, followed by
//! a split-impulse position pass (`position_iterations`, `position_correction`)
//! that moves positions and rotates bodies without injecting velocity.

use crate::body::RigidBody;
use crate::math::{add, cross, dot, is_finite3, length, normalize_or, scale, sub, Quat, Vec3};
use crate::world::BodyId;

/// Handle to a joint inside a [`crate::PhysicsWorld`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JointId(pub usize);

impl JointId {
    /// Underlying index in the world's joint table.
    pub fn index(self) -> usize {
        self.0
    }
}

/// Fraction of the position error fed back as velocity bias per step.
const BAUMGARTE: f64 = 0.2;
/// Largest bias speed a joint row may ask for, m/s.
const MAX_BIAS_SPEED: f64 = 5.0;
/// Largest angular bias a hinge limit may ask for, rad/s.
const MAX_ANGULAR_BIAS: f64 = 20.0;
/// Denominator guard for effective masses.
const MIN_K: f64 = 1.0e-12;

type Mat3 = [[f64; 3]; 3];

/// Local anchors and parameters of a joint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JointKind {
    /// Rigid distance constraint between two body-local anchors.
    Distance {
        /// Anchor on body A, in A's local frame (metres from its centre).
        local_anchor_a: Vec3,
        /// Anchor on body B, in B's local frame.
        local_anchor_b: Vec3,
        /// Distance to keep between the world anchors (metres, `>= 0`).
        rest_length: f64,
    },
    /// Revolute joint: anchors coincide, local axes stay parallel, rotation
    /// about the shared axis is free.
    Hinge {
        /// Anchor on body A, in A's local frame.
        local_anchor_a: Vec3,
        /// Anchor on body B, in B's local frame.
        local_anchor_b: Vec3,
        /// Hinge axis on body A, in A's local frame (normalised on use).
        local_axis_a: Vec3,
        /// Hinge axis on body B, in B's local frame (normalised on use).
        local_axis_b: Vec3,
    },
    /// Soft spring-damper along the anchor line.
    Spring {
        /// Anchor on body A, in A's local frame.
        local_anchor_a: Vec3,
        /// Anchor on body B, in B's local frame.
        local_anchor_b: Vec3,
        /// Length at which the spring force is zero (metres, `>= 0`).
        rest_length: f64,
        /// Spring constant in N/m (`>= 0`).
        stiffness: f64,
        /// Damping coefficient in N·s/m (`>= 0`).
        damping: f64,
    },
}

impl JointKind {
    /// Rigid distance joint.
    pub fn distance(local_anchor_a: Vec3, local_anchor_b: Vec3, rest_length: f64) -> Self {
        Self::Distance {
            local_anchor_a,
            local_anchor_b,
            rest_length: sanitize_rest(rest_length),
        }
    }

    /// Hinge joint; axes are normalised, a zero/invalid axis falls back to +Y.
    pub fn hinge(
        local_anchor_a: Vec3,
        local_anchor_b: Vec3,
        local_axis_a: Vec3,
        local_axis_b: Vec3,
    ) -> Self {
        Self::Hinge {
            local_anchor_a: sanitize_vec(local_anchor_a),
            local_anchor_b: sanitize_vec(local_anchor_b),
            local_axis_a: normalize_or(sanitize_vec(local_axis_a), [0.0, 1.0, 0.0]),
            local_axis_b: normalize_or(sanitize_vec(local_axis_b), [0.0, 1.0, 0.0]),
        }
    }

    /// Spring-damper; negative or non-finite values are clamped to zero.
    pub fn spring(
        local_anchor_a: Vec3,
        local_anchor_b: Vec3,
        rest_length: f64,
        stiffness: f64,
        damping: f64,
    ) -> Self {
        Self::Spring {
            local_anchor_a: sanitize_vec(local_anchor_a),
            local_anchor_b: sanitize_vec(local_anchor_b),
            rest_length: sanitize_rest(rest_length),
            stiffness: non_negative(stiffness),
            damping: non_negative(damping),
        }
    }
}

/// Motor on a hinge joint: drives the relative angular velocity of body B
/// with respect to body A about the hinge axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JointMotor {
    /// Target relative angular velocity about A's hinge axis, rad/s.
    pub target_velocity: f64,
    /// Largest torque the motor may apply, N·m (`>= 0`).
    pub max_torque: f64,
}

impl JointMotor {
    /// Motor driving toward `target_velocity` with at most `max_torque` N·m.
    pub fn new(target_velocity: f64, max_torque: f64) -> Self {
        Self {
            target_velocity: if target_velocity.is_finite() {
                target_velocity
            } else {
                0.0
            },
            max_torque: non_negative(max_torque),
        }
    }
}

/// Optional limits, motor, break threshold and contact filtering of a joint.
///
/// [`JointSettings::default`] disables limits, motors and breaking, and makes
/// the two connected bodies skip contacts with each other (the usual
/// behaviour: a hinge's two halves overlap at the pivot and must not collide).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct JointSettings {
    /// Hinge angle limits `[min, max]` in radians, `min <= max`, measured
    /// about A's hinge axis (body B's relative angle to body A; zero when the
    /// two local hinge reference tangents, derived by `tangent_basis` from each
    /// local hinge axis, coincide). Only used by [`JointKind::Hinge`];
    /// `None` leaves rotation free.
    pub limits: Option<[f64; 2]>,
    /// Hinge motor. Only used by [`JointKind::Hinge`].
    pub motor: Option<JointMotor>,
    /// Break threshold in N·s: the joint is removed after a step whose
    /// constraint impulse magnitude (for springs, `|force| · dt`) exceeds this
    /// value. `None`, negative or non-finite values never break.
    pub break_impulse: Option<f64>,
    /// Whether the two connected bodies still generate contacts with each
    /// other. Default `false`: jointed pairs skip narrow-phase contacts.
    pub collide_connected: bool,
}

/// Per-joint scratch state accumulated during one step: limit and motor
/// impulse accumulators and the total constraint impulse magnitude (used for
/// the break threshold). The actuator accumulators are seeded from
/// [`JointWarmState`] when warm starting is on; the load itself is always
/// rebuilt from zero on every step.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct JointSolveState {
    /// Accumulated impulse magnitude this step (N·s; springs use `|F|·dt`).
    pub load: f64,
    /// Accumulated lower-limit angular impulse (N·m·s, `>= 0`).
    pub limit_lower: f64,
    /// Accumulated upper-limit angular impulse (N·m·s, `<= 0`).
    pub limit_upper: f64,
    /// Accumulated motor angular impulse (N·m·s).
    pub motor_impulse: f64,
    /// Accumulated anchor impulse in world space (N·s), shared by distance
    /// and hinge point-anchor rows.
    pub anchor_impulse: Vec3,
    /// Accumulated hinge axis-alignment angular impulse along the two tangent
    /// rows (N·m·s).
    pub align_impulse: [f64; 2],
    /// Hinge axis the alignment cache was computed for (gates reuse when the
    /// joint axis rotates far).
    pub align_axis: Vec3,
    /// The joint hit its break threshold this step: remaining constraint rows
    /// are skipped and the joint is removed at the end of the step.
    pub broken: bool,
}

/// impulses carried from one step to the next for one joint, used
/// to warm start the hinge motor and limit rows. Kept parallel to the joint
/// table and cleared whenever that joint's kind or settings change.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct JointWarmState {
    /// Cached motor angular impulse (N·m·s).
    pub motor_impulse: f64,
    /// Cached lower-limit angular impulse (N·m·s, `>= 0`).
    pub limit_lower: f64,
    /// Cached upper-limit angular impulse (N·m·s, `<= 0`).
    pub limit_upper: f64,
    /// Cached anchor impulse in world space (N·s).
    pub anchor_impulse: Vec3,
    /// Cached hinge alignment angular impulses along the two tangent rows.
    pub align_impulse: [f64; 2],
    /// Hinge axis the alignment cache was computed for.
    pub align_axis: Vec3,
}

/// Budgets one impulse of magnitude `magnitude` against the joint's break
/// threshold. Returns the magnitude the joint can still transmit (`<= |magnitude|`)
/// and records the load; when the demand exceeds the remaining budget the
/// joint is marked `broken` and only the remaining budget is applied.
fn budget_impulse(state: &mut JointSolveState, threshold: Option<f64>, magnitude: f64) -> f64 {
    let demand = magnitude.abs();
    if !demand.is_finite() {
        return magnitude;
    }
    let Some(limit) = threshold.filter(|value| value.is_finite() && *value >= 0.0) else {
        state.load += demand;
        return magnitude;
    };
    let remaining = (limit - state.load).max(0.0);
    if demand > remaining {
        state.load = limit;
        state.broken = true;
        if demand > 0.0 {
            magnitude * (remaining / demand)
        } else {
            0.0
        }
    } else {
        state.load += demand;
        magnitude
    }
}

/// A constraint between two bodies of a [`crate::PhysicsWorld`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Joint {
    /// First body.
    pub a: BodyId,
    /// Second body.
    pub b: BodyId,
    /// Geometry and parameters.
    pub kind: JointKind,
    /// Optional limits, motor, break threshold and contact filtering.
    pub settings: JointSettings,
    /// Cumulative relative hinge angle in radians (unwrapped about the hinge
    /// axis, so it may exceed `[-π, π]`). Always `0` for non-hinge joints.
    /// Hinge limits are checked against this cumulative angle.
    pub angle_rad: f64,
}

fn sanitize_vec(value: Vec3) -> Vec3 {
    if is_finite3(value) {
        value
    } else {
        [0.0; 3]
    }
}

fn sanitize_rest(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn non_negative(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn mat_vec(m: &Mat3, v: Vec3) -> Vec3 {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn invert(m: &Mat3) -> Option<Mat3> {
    let a = m[0][0];
    let b = m[0][1];
    let c = m[0][2];
    let d = m[1][0];
    let e = m[1][1];
    let f = m[1][2];
    let g = m[2][0];
    let h = m[2][1];
    let i = m[2][2];
    let c00 = e * i - f * h;
    let c01 = f * g - d * i;
    let c02 = d * h - e * g;
    let det = a * c00 + b * c01 + c * c02;
    if !det.is_finite() || det.abs() < 1.0e-12 {
        return None;
    }
    let inv = 1.0 / det;
    Some([
        [c00 * inv, (c * h - b * i) * inv, (b * f - c * e) * inv],
        [c01 * inv, (a * i - c * g) * inv, (c * d - a * f) * inv],
        [c02 * inv, (b * g - a * h) * inv, (a * e - b * d) * inv],
    ])
}

fn clamp_vec(value: Vec3, max: f64) -> Vec3 {
    let len = length(value);
    if len > max && len.is_finite() {
        scale(value, max / len)
    } else {
        value
    }
}

fn clamp_scalar(value: f64, max: f64) -> f64 {
    value.clamp(-max, max)
}

/// World position of a local anchor and its arm from the body centre.
fn world_anchor(body: &RigidBody, local: Vec3) -> (Vec3, Vec3) {
    let r = body.rotation.rotate(local);
    (add(body.position, r), r)
}

fn point_velocity(body: &RigidBody, r: Vec3) -> Vec3 {
    add(body.linear_velocity, cross(body.angular_velocity, r))
}

/// Rotational effective-mass block `[r]xᵀ · I⁻¹ · [r]x` for a body.
fn angular_block(body: &RigidBody, r: Vec3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for (column, unit) in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
        .into_iter()
        .enumerate()
    {
        let arm = cross(r, unit);
        let response = body.inv_inertia_world(arm);
        // K x = -(r × M(r × x)); the minus cancels against the cross order.
        let column_vec = cross(response, r);
        for (row, value) in column_vec.into_iter().enumerate() {
            out[row][column] = value;
        }
    }
    out
}

/// Effective mass matrix of a point-to-point constraint at the two arms.
fn point_effective_mass(a: &RigidBody, b: &RigidBody, ra: Vec3, rb: Vec3) -> Mat3 {
    let scalar = a.inv_mass + b.inv_mass;
    let ka = angular_block(a, ra);
    let kb = angular_block(b, rb);
    let mut out = ka;
    for row in 0..3 {
        for column in 0..3 {
            out[row][column] += kb[row][column];
            if row == column {
                out[row][column] += scalar;
            }
        }
    }
    out
}

/// Velocity impulse applied at an arm on a body (sign scales the impulse).
fn apply_velocity_impulse(body: &mut RigidBody, r: Vec3, impulse: Vec3, sign: f64) {
    if !body.is_dynamic() {
        return;
    }
    let scaled = scale(impulse, sign);
    body.linear_velocity = add(body.linear_velocity, scale(scaled, body.inv_mass));
    body.angular_velocity = add(
        body.angular_velocity,
        body.inv_inertia_world(cross(r, scaled)),
    );
}

/// Split-impulse position correction at an arm: shifts the centre and rotates
/// the body, never touching velocities.
fn apply_position_impulse(body: &mut RigidBody, r: Vec3, impulse: Vec3, sign: f64) {
    if !body.is_dynamic() {
        return;
    }
    let scaled = scale(impulse, sign);
    body.position = add(body.position, scale(scaled, body.inv_mass));
    let delta_angle = body.inv_inertia_world(cross(r, scaled));
    rotate_body(body, delta_angle);
}

fn rotate_body(body: &mut RigidBody, delta_angle: Vec3) {
    let angle = length(delta_angle);
    if !angle.is_finite() || angle < 1.0e-12 {
        return;
    }
    let axis = scale(delta_angle, 1.0 / angle);
    body.rotation = Quat::from_axis_angle(axis, angle)
        .compose(body.rotation)
        .normalized();
}

fn tangent_basis(axis: Vec3) -> [Vec3; 2] {
    let helper = if axis[0].abs() > 0.577 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t1 = normalize_or(cross(axis, helper), [1.0, 0.0, 0.0]);
    let t2 = normalize_or(cross(axis, t1), [0.0, 0.0, 1.0]);
    [t1, t2]
}

/// Hinge alignment error as a rotation vector `θ·n` taking `axis_b` onto
/// `axis_a`: `θ = atan2(|a × b|, a·b)` along the normalised cross product.
/// Using the full angle (not just `cross(a, b) = sin θ · n`) prevents a hinge
/// from stalling after it leaves the exact anti-parallel point, where `sin θ`
/// is tiny while the remaining `π − θ` turn is still large. Exactly
/// anti-parallel axes have no cross-product direction and fall back to a half
/// turn about the deterministic first tangent of `axis_a`, matching the
/// integer authority layer so both solvers can recover a flipped hinge.
fn alignment_error(axis_a: Vec3, axis_b: Vec3) -> Vec3 {
    let cross_ab = cross(axis_a, axis_b);
    let sin_theta = length(cross_ab);
    if sin_theta <= 1.0e-9 {
        return if dot(axis_a, axis_b) < 0.0 {
            scale(tangent_basis(axis_a)[0], std::f64::consts::PI)
        } else {
            [0.0; 3]
        };
    }
    let theta = sin_theta.atan2(dot(axis_a, axis_b));
    scale(cross_ab, theta / sin_theta)
}

fn body_indices(joint: &Joint, count: usize) -> Option<(usize, usize)> {
    let ia = joint.a.index();
    let ib = joint.b.index();
    if ia == ib || ia >= count || ib >= count {
        return None;
    }
    Some((ia, ib))
}

/// Accumulates spring-damper forces for this step and records `|F|·dt` as the
/// joint's load for break detection.
pub(crate) fn solve_springs(
    bodies: &mut [RigidBody],
    joints: &[Joint],
    dt: f64,
    states: &mut [JointSolveState],
) {
    for (index, joint) in joints.iter().enumerate() {
        let JointKind::Spring {
            local_anchor_a,
            local_anchor_b,
            rest_length,
            stiffness,
            damping,
        } = joint.kind
        else {
            continue;
        };
        let Some((ia, ib)) = body_indices(joint, bodies.len()) else {
            continue;
        };
        if !bodies[ia].is_dynamic() && !bodies[ib].is_dynamic() {
            continue;
        }
        if !is_finite3(local_anchor_a)
            || !is_finite3(local_anchor_b)
            || !rest_length.is_finite()
            || !stiffness.is_finite()
            || !damping.is_finite()
        {
            continue;
        }
        let a = bodies[ia];
        let b = bodies[ib];
        let (pa, ra) = world_anchor(&a, local_anchor_a);
        let (pb, rb) = world_anchor(&b, local_anchor_b);
        let d = sub(pb, pa);
        let len = length(d);
        let u = if len > 1.0e-9 {
            scale(d, 1.0 / len)
        } else {
            normalize_or(sub(b.position, a.position), [0.0, 1.0, 0.0])
        };
        let rel = sub(point_velocity(&b, rb), point_velocity(&a, ra));
        let rel_speed = dot(rel, u);
        let magnitude = -stiffness * (len - rest_length) - damping * rel_speed;
        if !magnitude.is_finite() || magnitude == 0.0 {
            continue;
        }
        let force = scale(u, magnitude);
        // Force on B points toward A when stretched; A feels the opposite.
        bodies[ib].apply_force(force, pb);
        bodies[ia].apply_force(scale(force, -1.0), pa);
        if let Some(state) = states.get_mut(index) {
            state.load += magnitude.abs() * dt;
        }
    }
}

/// One sequential-impulse pass over every distance and hinge joint.
///
/// Also accumulates each joint's impulse magnitude into `states[index].load`
/// for the break threshold.
pub(crate) fn solve_joint_velocities(
    bodies: &mut [RigidBody],
    joints: &[Joint],
    dt: f64,
    states: &mut [JointSolveState],
) {
    if dt <= 0.0 {
        return;
    }
    let bias_factor = BAUMGARTE / dt;
    for (index, joint) in joints.iter().enumerate() {
        if states.get(index).is_some_and(|state| state.broken) {
            continue;
        }
        let Some((ia, ib)) = body_indices(joint, bodies.len()) else {
            continue;
        };
        if !bodies[ia].is_dynamic() && !bodies[ib].is_dynamic() {
            continue;
        }
        match joint.kind {
            JointKind::Spring { .. } => {}
            JointKind::Distance {
                local_anchor_a,
                local_anchor_b,
                rest_length,
            } => {
                if !is_finite3(local_anchor_a)
                    || !is_finite3(local_anchor_b)
                    || !rest_length.is_finite()
                {
                    continue;
                }
                let mut a = bodies[ia];
                let mut b = bodies[ib];
                let (pa, ra) = world_anchor(&a, local_anchor_a);
                let (pb, rb) = world_anchor(&b, local_anchor_b);
                let d = sub(pb, pa);
                let len = length(d);
                let u = if len > 1.0e-9 {
                    scale(d, 1.0 / len)
                } else {
                    [0.0, 1.0, 0.0]
                };
                let c = len - rest_length.max(0.0);
                let rel = sub(point_velocity(&b, rb), point_velocity(&a, ra));
                let cdot = dot(rel, u);
                let rau = cross(ra, u);
                let rbu = cross(rb, u);
                let k = a.inv_mass
                    + b.inv_mass
                    + dot(rau, a.inv_inertia_world(rau))
                    + dot(rbu, b.inv_inertia_world(rbu));
                if !k.is_finite() || k < MIN_K {
                    continue;
                }
                let bias = clamp_scalar(bias_factor * c, MAX_BIAS_SPEED);
                let lambda = -(cdot + bias) / k;
                if !lambda.is_finite() {
                    continue;
                }
                let budgeted = match states.get_mut(index) {
                    Some(state) => budget_impulse(state, joint.settings.break_impulse, lambda),
                    None => lambda,
                };
                let impulse = scale(u, budgeted);
                if let Some(state) = states.get_mut(index) {
                    state.anchor_impulse = add(state.anchor_impulse, impulse);
                }
                apply_velocity_impulse(&mut a, ra, impulse, -1.0);
                apply_velocity_impulse(&mut b, rb, impulse, 1.0);
                bodies[ia] = a;
                bodies[ib] = b;
            }
            JointKind::Hinge {
                local_anchor_a,
                local_anchor_b,
                local_axis_a,
                local_axis_b,
            } => {
                if !is_finite3(local_anchor_a)
                    || !is_finite3(local_anchor_b)
                    || !is_finite3(local_axis_a)
                    || !is_finite3(local_axis_b)
                {
                    continue;
                }
                let mut a = bodies[ia];
                let mut b = bodies[ib];

                // Row block 1: anchors coincide (3 rows solved as one block).
                let (pa, ra) = world_anchor(&a, local_anchor_a);
                let (pb, rb) = world_anchor(&b, local_anchor_b);
                let c = sub(pb, pa);
                let cdot = sub(point_velocity(&b, rb), point_velocity(&a, ra));
                let k = point_effective_mass(&a, &b, ra, rb);
                if let Some(k_inv) = invert(&k) {
                    let rhs = clamp_vec(add(cdot, scale(c, bias_factor)), MAX_BIAS_SPEED);
                    let impulse = mat_vec(&k_inv, scale(rhs, -1.0));
                    if is_finite3(impulse) {
                        let impulse = match states.get_mut(index) {
                            Some(state) => {
                                let magnitude = length(impulse);
                                let budgeted =
                                    budget_impulse(state, joint.settings.break_impulse, magnitude);
                                if magnitude > 0.0 && budgeted != magnitude {
                                    scale(impulse, budgeted / magnitude)
                                } else {
                                    impulse
                                }
                            }
                            None => impulse,
                        };
                        apply_velocity_impulse(&mut a, ra, impulse, -1.0);
                        apply_velocity_impulse(&mut b, rb, impulse, 1.0);
                        if let Some(state) = states.get_mut(index) {
                            state.anchor_impulse = add(state.anchor_impulse, impulse);
                        }
                    }
                }

                // Row block 2: hinge axes stay parallel (2 rotational rows).
                let axis_a = normalize_or(a.rotation.rotate(local_axis_a), [0.0, 1.0, 0.0]);
                let axis_b = normalize_or(b.rotation.rotate(local_axis_b), [0.0, 1.0, 0.0]);
                let error = alignment_error(axis_a, axis_b);
                let relative_spin = sub(b.angular_velocity, a.angular_velocity);
                if let Some(state) = states.get_mut(index) {
                    state.align_axis = axis_a;
                }
                for (row_index, tangent) in tangent_basis(axis_a).into_iter().enumerate() {
                    let row = dot(error, tangent);
                    let row_speed = dot(relative_spin, tangent);
                    let k = dot(tangent, a.inv_inertia_world(tangent))
                        + dot(tangent, b.inv_inertia_world(tangent));
                    if !k.is_finite() || k < MIN_K {
                        continue;
                    }
                    // `error = axis_a × axis_b ≈ θ` (B relative to A). With
                    // `row = error·tangent` and `row_speed = Δω·tangent`, a
                    // positive impulse along `tangent` raises `row_speed` and
                    // therefore `row`, so the Baumgarte target is `+β·row`.
                    let bias = clamp_scalar(bias_factor * row, MAX_BIAS_SPEED);
                    let lambda = -(row_speed + bias) / k;
                    if !lambda.is_finite() {
                        continue;
                    }
                    let lambda = match states.get_mut(index) {
                        Some(state) => budget_impulse(state, joint.settings.break_impulse, lambda),
                        None => lambda,
                    };
                    if let Some(state) = states.get_mut(index) {
                        state.align_impulse[row_index] += lambda;
                    }
                    let torque_impulse = scale(tangent, lambda);
                    if a.is_dynamic() {
                        a.angular_velocity =
                            sub(a.angular_velocity, a.inv_inertia_world(torque_impulse));
                    }
                    if b.is_dynamic() {
                        b.angular_velocity =
                            add(b.angular_velocity, b.inv_inertia_world(torque_impulse));
                    }
                }
                bodies[ia] = a;
                bodies[ib] = b;
            }
        }
    }
}

/// Hinge angles: relative angle of B with respect to A about A's hinge axis
/// and the world-space unit axis. `None` for non-hinge joints or non-finite
/// data.
pub(crate) fn hinge_angle_of(
    a: &RigidBody,
    b: &RigidBody,
    kind: &JointKind,
) -> Option<(f64, Vec3)> {
    let JointKind::Hinge {
        local_axis_a,
        local_axis_b,
        ..
    } = *kind
    else {
        return None;
    };
    if !is_finite3(local_axis_a) || !is_finite3(local_axis_b) {
        return None;
    }
    let axis = normalize_or(a.rotation.rotate(local_axis_a), [0.0, 1.0, 0.0]);
    let ref_a = normalize_or(
        a.rotation.rotate(tangent_basis(local_axis_a)[0]),
        tangent_basis(axis)[0],
    );
    let ref_b = normalize_or(
        b.rotation.rotate(tangent_basis(local_axis_b)[0]),
        tangent_basis(axis)[0],
    );
    let sin_part = dot(cross(ref_a, ref_b), axis);
    let cos_part = dot(ref_a, ref_b);
    if !sin_part.is_finite() || !cos_part.is_finite() {
        return None;
    }
    Some((sin_part.atan2(cos_part), axis))
}

/// Unwraps a wrapped `[-π, π]` hinge angle to the `2π` branch closest to
/// `reference`. Non-finite inputs return the wrapped angle unchanged.
pub(crate) fn unwrap_hinge_angle(wrapped: f64, reference: f64) -> f64 {
    if !wrapped.is_finite() || !reference.is_finite() {
        return wrapped;
    }
    let turns = ((reference - wrapped) / std::f64::consts::TAU).round();
    wrapped + turns * std::f64::consts::TAU
}

/// Applies one hinge-axis torque impulse (`+` on `b`, `-` on `a`).
fn apply_hinge_actuator_impulse(a: &mut RigidBody, b: &mut RigidBody, axis: Vec3, delta: f64) {
    if !delta.is_finite() || delta == 0.0 {
        return;
    }
    let torque = scale(axis, delta);
    if a.is_dynamic() {
        a.angular_velocity = sub(a.angular_velocity, a.inv_inertia_world(torque));
    }
    if b.is_dynamic() {
        b.angular_velocity = add(b.angular_velocity, b.inv_inertia_world(torque));
    }
}

fn clear_warm_state(state: &mut JointSolveState) {
    state.motor_impulse = 0.0;
    state.limit_lower = 0.0;
    state.limit_upper = 0.0;
    state.anchor_impulse = [0.0; 3];
    state.align_impulse = [0.0; 2];
    state.align_axis = [0.0; 3];
}

/// Replays the previous step's cached joint impulses before the velocity
/// iterations, seeding [`JointSolveState`] with them:
///
/// - distance and hinge point-anchor rows replay their world-space anchor
///   impulse (for a distance rod only while it still points along the rod);
/// - hinge alignment rows replay both tangent torques while the hinge axis
///   stays within `0.999` of its cached direction;
/// - hinge motors and limits replay as before: a cached limit is kept only
///   while the angle still penetrates that same stop and a cached motor is
///   clamped to today's `max_torque · dt`.
///
/// Cached impulses for invalid parameters are dropped.
pub(crate) fn warm_start_joints(
    bodies: &mut [RigidBody],
    joints: &[Joint],
    dt: f64,
    states: &mut [JointSolveState],
) {
    if dt <= 0.0 {
        return;
    }
    for (index, joint) in joints.iter().enumerate() {
        let Some(state) = states.get_mut(index) else {
            continue;
        };
        let Some((ia, ib)) = body_indices(joint, bodies.len()) else {
            clear_warm_state(state);
            continue;
        };
        match joint.kind {
            JointKind::Spring { .. } => {
                clear_warm_state(state);
            }
            JointKind::Distance {
                local_anchor_a,
                local_anchor_b,
                rest_length,
            } => {
                let cached = state.anchor_impulse;
                state.motor_impulse = 0.0;
                state.limit_lower = 0.0;
                state.limit_upper = 0.0;
                state.align_impulse = [0.0; 2];
                state.align_axis = [0.0; 3];
                state.anchor_impulse = [0.0; 3];
                if !is_finite3(local_anchor_a)
                    || !is_finite3(local_anchor_b)
                    || !rest_length.is_finite()
                {
                    continue;
                }
                if !is_finite3(cached) || length(cached) == 0.0 {
                    continue;
                }
                let mut a = bodies[ia];
                let mut b = bodies[ib];
                let (pa, ra) = world_anchor(&a, local_anchor_a);
                let (pb, rb) = world_anchor(&b, local_anchor_b);
                let d = sub(pb, pa);
                let len = length(d);
                if len <= 1.0e-9 {
                    continue;
                }
                let u = scale(d, 1.0 / len);
                // Only replay an axial rod impulse while the rod still points
                // roughly the same way; a reversed rod would inject energy.
                if dot(cached, u) < 0.5 * length(cached) {
                    continue;
                }
                apply_velocity_impulse(&mut a, ra, cached, -1.0);
                apply_velocity_impulse(&mut b, rb, cached, 1.0);
                state.anchor_impulse = cached;
                bodies[ia] = a;
                bodies[ib] = b;
            }
            JointKind::Hinge {
                local_anchor_a,
                local_anchor_b,
                ..
            } => {
                let Some((wrapped_angle, axis)) =
                    hinge_angle_of(&bodies[ia], &bodies[ib], &joint.kind)
                else {
                    clear_warm_state(state);
                    continue;
                };
                let angle = unwrap_hinge_angle(wrapped_angle, joint.angle_rad);
                let pivot_k = dot(axis, bodies[ia].inv_inertia_world(axis))
                    + dot(axis, bodies[ib].inv_inertia_world(axis));
                if !pivot_k.is_finite() || pivot_k < MIN_K {
                    clear_warm_state(state);
                    continue;
                }
                let mut a = bodies[ia];
                let mut b = bodies[ib];

                // Point-anchor rows: replay the cached world impulse.
                let cached_anchor = state.anchor_impulse;
                if is_finite3(local_anchor_a)
                    && is_finite3(local_anchor_b)
                    && is_finite3(cached_anchor)
                    && cached_anchor != [0.0; 3]
                {
                    let (_pa, ra) = world_anchor(&a, local_anchor_a);
                    let (_pb, rb) = world_anchor(&b, local_anchor_b);
                    apply_velocity_impulse(&mut a, ra, cached_anchor, -1.0);
                    apply_velocity_impulse(&mut b, rb, cached_anchor, 1.0);
                    state.anchor_impulse = cached_anchor;
                } else {
                    state.anchor_impulse = [0.0; 3];
                }

                // Axis-alignment rows: replay only when the axis is still close.
                let cached_axis = state.align_axis;
                let cached_align = state.align_impulse;
                let aligned_axis = is_finite3(cached_axis)
                    && dot(cached_axis, axis) >= 0.999
                    && cached_align.iter().all(|value| value.is_finite());
                if aligned_axis {
                    let tangents = tangent_basis(axis);
                    for row in 0..2 {
                        apply_hinge_actuator_impulse(
                            &mut a,
                            &mut b,
                            tangents[row],
                            cached_align[row],
                        );
                    }
                    state.align_impulse = cached_align;
                    state.align_axis = axis;
                } else {
                    state.align_impulse = [0.0; 2];
                    state.align_axis = axis;
                }

                let motor = if let Some(motor) = joint.settings.motor {
                    if motor.max_torque.is_finite()
                        && motor.max_torque >= 0.0
                        && motor.target_velocity.is_finite()
                    {
                        let cap = motor.max_torque * dt;
                        let cached = if state.motor_impulse.is_finite() {
                            state.motor_impulse.clamp(-cap, cap)
                        } else {
                            0.0
                        };
                        apply_hinge_actuator_impulse(&mut a, &mut b, axis, cached);
                        cached
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                let mut lower = 0.0;
                let mut upper = 0.0;
                if let Some([min, max]) = joint.settings.limits {
                    if min.is_finite() && max.is_finite() && min <= max {
                        if angle < min && state.limit_lower.is_finite() {
                            lower = state.limit_lower.max(0.0);
                        }
                        if angle > max && state.limit_upper.is_finite() {
                            upper = state.limit_upper.min(0.0);
                        }
                    }
                }
                apply_hinge_actuator_impulse(&mut a, &mut b, axis, lower);
                apply_hinge_actuator_impulse(&mut a, &mut b, axis, upper);
                state.motor_impulse = motor;
                state.limit_lower = lower;
                state.limit_upper = upper;
                bodies[ia] = a;
                bodies[ib] = b;
            }
        }
    }
}

/// Applies hinge limits and motors for one velocity iteration.
///
/// Runs after [`solve_joint_velocities`] in every iteration. Limits use
/// accumulated angular impulses clamped to one sign (a lower limit only pushes
/// the relative angle up, an upper limit only pushes it down, with a
/// Baumgarte bias bounded by `MAX_ANGULAR_BIAS` rad/s). Motors drive the
/// relative angular velocity about the hinge axis toward `target_velocity`
/// with the accumulated torque impulse clamped to `max_torque · dt`.
pub(crate) fn solve_hinge_actuators(
    bodies: &mut [RigidBody],
    joints: &[Joint],
    dt: f64,
    states: &mut [JointSolveState],
    use_limit_bias: bool,
) {
    if dt <= 0.0 {
        return;
    }
    let bias_factor = BAUMGARTE / dt;
    for (index, joint) in joints.iter().enumerate() {
        if joint.settings.limits.is_none() && joint.settings.motor.is_none() {
            continue;
        }
        if states.get(index).is_some_and(|state| state.broken) {
            continue;
        }
        let Some((ia, ib)) = body_indices(joint, bodies.len()) else {
            continue;
        };
        let Some((wrapped_angle, axis)) = hinge_angle_of(&bodies[ia], &bodies[ib], &joint.kind)
        else {
            continue;
        };
        let angle = unwrap_hinge_angle(wrapped_angle, joint.angle_rad);
        let mut a = bodies[ia];
        let mut b = bodies[ib];
        if !a.is_dynamic() && !b.is_dynamic() {
            continue;
        }
        let Some(state) = states.get_mut(index) else {
            continue;
        };
        let k = dot(axis, a.inv_inertia_world(axis)) + dot(axis, b.inv_inertia_world(axis));
        if !k.is_finite() || k < MIN_K {
            continue;
        }
        // Motor first, then limits (limits win at the stops).
        if let Some(motor) = joint.settings.motor {
            if motor.max_torque.is_finite()
                && motor.max_torque >= 0.0
                && motor.target_velocity.is_finite()
            {
                let w_rel = dot(sub(b.angular_velocity, a.angular_velocity), axis);
                let lambda = (motor.target_velocity - w_rel) / k;
                if lambda.is_finite() {
                    let cap = motor.max_torque * dt;
                    let old = state.motor_impulse;
                    let new = (old + lambda).clamp(-cap, cap);
                    let delta = budget_impulse(state, joint.settings.break_impulse, new - old);
                    if delta != 0.0 {
                        apply_hinge_actuator_impulse(&mut a, &mut b, axis, delta);
                        state.motor_impulse = old + delta;
                    }
                }
            }
        }
        if let Some(limits) = joint.settings.limits {
            let [min, max] = limits;
            if min.is_finite() && max.is_finite() && min <= max {
                // Lower limit: angle >= min. Active while the angle penetrates
                // below the stop; the bias asks for a separating spin.
                let penetration = min - angle;
                if penetration > 0.0 {
                    let w_rel = dot(sub(b.angular_velocity, a.angular_velocity), axis);
                    let bias = if use_limit_bias {
                        clamp_scalar(bias_factor * penetration, MAX_ANGULAR_BIAS)
                    } else {
                        0.0
                    };
                    let lambda = (bias - w_rel) / k;
                    if lambda.is_finite() {
                        let old = state.limit_lower;
                        let new = (old + lambda).max(0.0);
                        let delta = budget_impulse(state, joint.settings.break_impulse, new - old);
                        if delta != 0.0 && delta.is_finite() {
                            apply_hinge_actuator_impulse(&mut a, &mut b, axis, delta);
                            state.limit_lower = old + delta;
                        }
                    }
                }
                // Upper limit: angle <= max. Active while the angle penetrates
                // above the stop; the impulse pushes the relative spin back.
                let penetration = angle - max;
                if penetration > 0.0 {
                    let w_rel = dot(sub(b.angular_velocity, a.angular_velocity), axis);
                    let bias = if use_limit_bias {
                        clamp_scalar(bias_factor * penetration, MAX_ANGULAR_BIAS)
                    } else {
                        0.0
                    };
                    let lambda = -(w_rel + bias) / k;
                    if lambda.is_finite() {
                        let old = state.limit_upper;
                        let new = (old + lambda).min(0.0);
                        let delta = budget_impulse(state, joint.settings.break_impulse, new - old);
                        if delta != 0.0 && delta.is_finite() {
                            apply_hinge_actuator_impulse(&mut a, &mut b, axis, delta);
                            state.limit_upper = old + delta;
                        }
                    }
                }
            }
        }
        bodies[ia] = a;
        bodies[ib] = b;
    }
}

/// One split-impulse position pass over every distance and hinge joint.
pub(crate) fn solve_joint_positions(
    bodies: &mut [RigidBody],
    joints: &[Joint],
    correction: f64,
    slop: f64,
    states: &[JointSolveState],
) {
    if correction <= 0.0 {
        return;
    }
    for (index, joint) in joints.iter().enumerate() {
        if states.get(index).is_some_and(|state| state.broken) {
            continue;
        }
        let Some((ia, ib)) = body_indices(joint, bodies.len()) else {
            continue;
        };
        if !bodies[ia].is_dynamic() && !bodies[ib].is_dynamic() {
            continue;
        }
        match joint.kind {
            JointKind::Spring { .. } => {}
            JointKind::Distance {
                local_anchor_a,
                local_anchor_b,
                rest_length,
            } => {
                let mut a = bodies[ia];
                let mut b = bodies[ib];
                let (pa, ra) = world_anchor(&a, local_anchor_a);
                let (pb, rb) = world_anchor(&b, local_anchor_b);
                let d = sub(pb, pa);
                let len = length(d);
                let u = if len > 1.0e-9 {
                    scale(d, 1.0 / len)
                } else {
                    [0.0, 1.0, 0.0]
                };
                let error = len - rest_length.max(0.0);
                if error.abs() <= slop {
                    continue;
                }
                let rau = cross(ra, u);
                let rbu = cross(rb, u);
                let k = a.inv_mass
                    + b.inv_mass
                    + dot(rau, a.inv_inertia_world(rau))
                    + dot(rbu, b.inv_inertia_world(rbu));
                if !k.is_finite() || k < MIN_K {
                    continue;
                }
                let lambda = -correction * error / k;
                let impulse = scale(u, lambda);
                apply_position_impulse(&mut a, ra, impulse, -1.0);
                apply_position_impulse(&mut b, rb, impulse, 1.0);
                bodies[ia] = a;
                bodies[ib] = b;
            }
            JointKind::Hinge {
                local_anchor_a,
                local_anchor_b,
                local_axis_a,
                local_axis_b,
            } => {
                let mut a = bodies[ia];
                let mut b = bodies[ib];
                let (pa, ra) = world_anchor(&a, local_anchor_a);
                let (pb, rb) = world_anchor(&b, local_anchor_b);
                let c = sub(pb, pa);
                if length(c) > slop {
                    let k = point_effective_mass(&a, &b, ra, rb);
                    if let Some(k_inv) = invert(&k) {
                        let impulse = mat_vec(&k_inv, scale(c, -correction));
                        apply_position_impulse(&mut a, ra, impulse, -1.0);
                        apply_position_impulse(&mut b, rb, impulse, 1.0);
                    }
                }
                let axis_a = normalize_or(a.rotation.rotate(local_axis_a), [0.0, 1.0, 0.0]);
                let axis_b = normalize_or(b.rotation.rotate(local_axis_b), [0.0, 1.0, 0.0]);
                let error = alignment_error(axis_a, axis_b);
                for tangent in tangent_basis(axis_a) {
                    let row = dot(error, tangent);
                    if row.abs() <= 1.0e-6 {
                        continue;
                    }
                    let k = dot(tangent, a.inv_inertia_world(tangent))
                        + dot(tangent, b.inv_inertia_world(tangent));
                    if !k.is_finite() || k < MIN_K {
                        continue;
                    }
                    let lambda = -correction * row / k;
                    let torque_impulse = scale(tangent, lambda);
                    if a.is_dynamic() {
                        let delta = a.inv_inertia_world(scale(torque_impulse, -1.0));
                        rotate_body(&mut a, delta);
                    }
                    if b.is_dynamic() {
                        let delta = b.inv_inertia_world(torque_impulse);
                        rotate_body(&mut b, delta);
                    }
                }
                // Split position projection of the hinge limits: rotate the
                // two bodies by inverse-inertia weighted shares of the signed
                // angle overshoot. Like the alignment pass it never touches
                // velocities, so a hard stop does not bounce the arm.
                if let Some([min, max]) = joint.settings.limits {
                    if min.is_finite() && max.is_finite() && min <= max {
                        if let Some((wrapped_angle, axis)) = hinge_angle_of(&a, &b, &joint.kind) {
                            let angle = unwrap_hinge_angle(wrapped_angle, joint.angle_rad);
                            let desired = if angle < min {
                                min - angle
                            } else if angle > max {
                                max - angle
                            } else {
                                0.0
                            };
                            if desired.abs() > 1.0e-6 {
                                let k = dot(axis, a.inv_inertia_world(axis))
                                    + dot(axis, b.inv_inertia_world(axis));
                                if k.is_finite() && k >= MIN_K {
                                    let torque_impulse = scale(axis, correction * desired / k);
                                    if a.is_dynamic() {
                                        let delta =
                                            a.inv_inertia_world(scale(torque_impulse, -1.0));
                                        rotate_body(&mut a, delta);
                                    }
                                    if b.is_dynamic() {
                                        let delta = b.inv_inertia_world(torque_impulse);
                                        rotate_body(&mut b, delta);
                                    }
                                }
                            }
                        }
                    }
                }
                bodies[ia] = a;
                bodies[ib] = b;
            }
        }
    }
}
