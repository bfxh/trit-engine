//! Contact solver passes: warm starting, sequential impulses and the
//! nonlinear split-impulse position pass.

use super::*;
use crate::math::{cross, length, normalize_or, sub, Quat};

/// Local-anchor distance (metres) within which a regenerated contact point
/// counts as the same contact as a cached point from the previous step.
/// Face manifolds regenerate at the same local corners (so the match is exact
/// to rounding); 2 cm tolerates small clipping changes without letting
/// distinct corners of a small box borrow each other's impulse.
const CONTACT_MATCH_DISTANCE: f64 = 0.02;

pub(super) fn tangent_basis(normal: Vec3) -> [Vec3; 2] {
    let helper = if normal[0].abs() > 0.577 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t1 = normalize_or(cross(normal, helper), [1.0, 0.0, 0.0]);
    let t2 = normalize_or(cross(normal, t1), [0.0, 0.0, 1.0]);
    [t1, t2]
}

pub(super) fn effective_mass(
    a: &RigidBody,
    b: &RigidBody,
    r_a: Vec3,
    r_b: Vec3,
    direction: Vec3,
) -> f64 {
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

pub(super) fn relative_velocity(a: &RigidBody, b: &RigidBody, r_a: Vec3, r_b: Vec3) -> Vec3 {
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

/// Warm-start every manifold whose body pair also touched on the previous
/// step: match each new point to the cached point with the nearest body-local
/// anchors on both bodies, seed its accumulated impulses from the cache and
/// apply them to the bodies. The iteration loop then adds its corrections on
/// top, so the solver starts from last step's answer. Points without a match
/// start at zero as before.
pub(super) fn warm_start_manifolds(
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
pub(super) fn solve_contact_positions(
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

pub(super) fn solve_manifold(bodies: &mut [RigidBody], manifold: &mut SolverManifold) {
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
