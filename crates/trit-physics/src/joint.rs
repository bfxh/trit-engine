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

/// A constraint between two bodies of a [`crate::PhysicsWorld`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Joint {
    /// First body.
    pub a: BodyId,
    /// Second body.
    pub b: BodyId,
    /// Geometry and parameters.
    pub kind: JointKind,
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

fn body_indices(joint: &Joint, count: usize) -> Option<(usize, usize)> {
    let ia = joint.a.index();
    let ib = joint.b.index();
    if ia == ib || ia >= count || ib >= count {
        return None;
    }
    Some((ia, ib))
}

/// Accumulates spring-damper forces for this step.
pub(crate) fn solve_springs(bodies: &mut [RigidBody], joints: &[Joint]) {
    for joint in joints {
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
    }
}

/// One sequential-impulse pass over every distance and hinge joint.
pub(crate) fn solve_joint_velocities(bodies: &mut [RigidBody], joints: &[Joint], dt: f64) {
    if dt <= 0.0 {
        return;
    }
    let bias_factor = BAUMGARTE / dt;
    for joint in joints {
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
                let bias = clamp_scalar(-bias_factor * c, MAX_BIAS_SPEED);
                let lambda = -(cdot + bias) / k;
                if !lambda.is_finite() {
                    continue;
                }
                let impulse = scale(u, lambda);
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
                        apply_velocity_impulse(&mut a, ra, impulse, -1.0);
                        apply_velocity_impulse(&mut b, rb, impulse, 1.0);
                    }
                }

                // Row block 2: hinge axes stay parallel (2 rotational rows).
                let axis_a = normalize_or(a.rotation.rotate(local_axis_a), [0.0, 1.0, 0.0]);
                let axis_b = normalize_or(b.rotation.rotate(local_axis_b), [0.0, 1.0, 0.0]);
                let error = cross(axis_a, axis_b);
                let relative_spin = sub(b.angular_velocity, a.angular_velocity);
                for tangent in tangent_basis(axis_a) {
                    let row = dot(error, tangent);
                    let row_speed = dot(relative_spin, tangent);
                    let k = dot(tangent, a.inv_inertia_world(tangent))
                        + dot(tangent, b.inv_inertia_world(tangent));
                    if !k.is_finite() || k < MIN_K {
                        continue;
                    }
                    let bias = clamp_scalar(-bias_factor * row, MAX_BIAS_SPEED);
                    let lambda = -(row_speed + bias) / k;
                    if !lambda.is_finite() {
                        continue;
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

/// One split-impulse position pass over every distance and hinge joint.
pub(crate) fn solve_joint_positions(
    bodies: &mut [RigidBody],
    joints: &[Joint],
    correction: f64,
    slop: f64,
) {
    if correction <= 0.0 {
        return;
    }
    for joint in joints {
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
                let error = cross(axis_a, axis_b);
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
                bodies[ia] = a;
                bodies[ib] = b;
            }
        }
    }
}
