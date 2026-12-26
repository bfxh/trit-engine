//! Narrow phase bridge: turn broad-phase candidate pairs into solver
//! manifolds.

use super::broad_phase::broad_phase_pairs;
use super::ccd::shape_bounding_radius;
use super::solver::{relative_velocity, tangent_basis};
use super::*;
use crate::cast::closest_points;
use crate::collide::{box_box_gap, collide_pair, ContactCandidate};
use crate::math::{add, dot, length, normalize_or, scale, sub};
use std::collections::HashSet;

/// Run the broad-phase pair list through narrow-phase collision detection and
/// build one [`SolverManifold`] per touching pair, in ascending `(a, b)` order.
/// With [`SolverConfig::speculative_contacts`] on, pairs that are still apart
/// but will touch within `dt` get a speculative contact too.
pub(super) fn detect_contacts(world: &PhysicsWorld, dt: f64) -> Vec<SolverManifold> {
    let count = world.bodies.len();
    let mut aabbs: Vec<(Vec3, Vec3)> = Vec::with_capacity(count);
    for body in &world.bodies {
        aabbs.push(body.shape.aabb(body.position, body.rotation));
    }
    // Jointed pairs that must not collide, sorted so membership is a binary
    // search instead of a linear scan per candidate pair.
    let mut filtered: Vec<(usize, usize)> = world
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
    filtered.sort_unstable();
    let mut manifolds = Vec::new();
    for (i, j) in broad_phase_pairs(&aabbs) {
        if !filtered.is_empty() && filtered.binary_search(&(i, j)).is_ok() {
            continue;
        }
        let a = &world.bodies[i];
        let b = &world.bodies[j];
        if !a.is_dynamic() && !b.is_dynamic() {
            continue;
        }
        let candidates: Vec<ContactCandidate> = collide_pair(
            a.shape, a.position, a.rotation, b.shape, b.position, b.rotation,
        );
        if candidates.is_empty() {
            continue;
        }
        manifolds.push(build_manifold(
            i,
            j,
            a,
            b,
            candidates,
            world.config.restitution_threshold,
        ));
    }
    if world.config.speculative_contacts && dt > 0.0 {
        detect_speculative(world, dt, &filtered, &mut manifolds);
    }
    manifolds
}

/// Add speculative contacts for separated pairs whose closing motion would
/// consume the gap inside this step.
fn detect_speculative(
    world: &PhysicsWorld,
    dt: f64,
    filtered: &[(usize, usize)],
    manifolds: &mut Vec<SolverManifold>,
) {
    let occupied: HashSet<(usize, usize)> = manifolds.iter().map(|m| (m.a, m.b)).collect();
    let mut expanded = Vec::with_capacity(world.bodies.len());
    for body in &world.bodies {
        let (min, max) = body.shape.aabb(body.position, body.rotation);
        // One body's travel is a safe upper bound on how far a pair can
        // close; the exact test below uses the pair's relative closing speed.
        let margin = if body.is_dynamic() {
            let radius = shape_bounding_radius(&body.shape);
            (length(body.linear_velocity) + length(body.angular_velocity) * radius) * dt + 1.0e-3
        } else {
            1.0e-3
        };
        expanded.push((
            [min[0] - margin, min[1] - margin, min[2] - margin],
            [max[0] + margin, max[1] + margin, max[2] + margin],
        ));
    }
    let mut added = false;
    for (i, j) in broad_phase_pairs(&expanded) {
        if occupied.contains(&(i, j)) || filtered.binary_search(&(i, j)).is_ok() {
            continue;
        }
        let a = &world.bodies[i];
        let b = &world.bodies[j];
        if !a.is_dynamic() && !b.is_dynamic() {
            continue;
        }
        let box_pair = match (a.shape, b.shape) {
            (Shape::Box { half_extents: ha }, Shape::Box { half_extents: hb }) => Some(
                box_box_gap(a.position, a.rotation, ha, b.position, b.rotation, hb),
            ),
            _ => None,
        };
        let (gap, normal, contact): (f64, Vec3, Option<(Vec3, Vec3)>) =
            if let Some((gap, normal)) = box_pair {
                // Face-aligned flat boxes are a degenerate GJK distance case; SAT
                // gives the exact separating axis. The contact point is placed on
                // the centre line so the speculative impulse adds no torque.
                let center_dir = normalize_or(sub(b.position, a.position), [0.0; 3]);
                let (normal, gap) = if gap <= 1.0e-9 && normal == [0.0, 1.0, 0.0] {
                    (center_dir, 0.0)
                } else {
                    (normal, gap)
                };
                if normal == [0.0; 3] {
                    continue;
                }
                (gap, normal, None)
            } else {
                let (distance, point_a, point_b, gjk_normal) = closest_points(
                    a.shape, a.position, a.rotation, b.shape, b.position, b.rotation,
                );
                if !distance.is_finite() {
                    continue;
                }
                let touching = distance <= 1.0e-9;
                if touching {
                    let center_dir = normalize_or(sub(b.position, a.position), [0.0; 3]);
                    if center_dir == [0.0; 3] {
                        continue;
                    }
                    let point = scale(add(a.position, b.position), 0.5);
                    (0.0, center_dir, Some((point, point)))
                } else {
                    if gjk_normal == [0.0; 3] {
                        continue;
                    }
                    (distance, gjk_normal, Some((point_a, point_b)))
                }
            };
        let center_line = sub(b.position, a.position);
        let (r_a, r_b, point) = if let Some((point_a, point_b)) = contact {
            let point = if gap == 0.0 {
                scale(add(a.position, b.position), 0.5)
            } else {
                add(point_a, scale(normal, gap * 0.5))
            };
            (sub(point_a, a.position), sub(point_b, b.position), point)
        } else {
            let point = add(a.position, scale(normal, dot(center_line, normal) * 0.5));
            (sub(point, a.position), sub(point, b.position), point)
        };
        let rel = relative_velocity(a, b, r_a, r_b);
        let vn = dot(rel, normal);
        if vn >= 0.0 {
            continue;
        }
        let closing = -vn;
        // Only pairs the step's motion would actually bring together become
        // speculative contacts; the bias makes them close the gap exactly.
        if gap > closing * dt + 1.0e-9 {
            continue;
        }
        let bias = -gap / dt;
        if !bias.is_finite() {
            continue;
        }
        let inv_a = a.rotation.conjugate();
        let inv_b = b.rotation.conjugate();
        let friction = (a.friction * b.friction).sqrt();
        let tangent = tangent_basis(normal);
        manifolds.push(SolverManifold {
            a: i,
            b: j,
            friction,
            points: vec![SolverPoint {
                position: point,
                penetration: 0.0,
                normal,
                tangent,
                r_a,
                r_b,
                local_a: inv_a.rotate(r_a),
                local_b: inv_b.rotate(r_b),
                normal_impulse: 0.0,
                tangent_impulse: [0.0; 2],
                restitution_bias: bias,
            }],
        });
        added = true;
    }
    if added {
        manifolds.sort_unstable_by_key(|manifold| (manifold.a, manifold.b));
    }
}

/// Convert one colliding pair's narrow-phase candidates into a solver manifold.
fn build_manifold(
    a_index: usize,
    b_index: usize,
    a: &RigidBody,
    b: &RigidBody,
    candidates: Vec<ContactCandidate>,
    threshold: f64,
) -> SolverManifold {
    let friction = (a.friction * b.friction).sqrt();
    let restitution = a.restitution.max(b.restitution);
    let inv_a = a.rotation.conjugate();
    let inv_b = b.rotation.conjugate();
    let points: Vec<SolverPoint> = candidates
        .into_iter()
        .map(|candidate| {
            let normal = normalize_or(candidate.normal, [0.0, 1.0, 0.0]);
            let r_a = sub(candidate.point, a.position);
            let r_b = sub(candidate.point, b.position);
            let penetration = candidate.penetration.max(0.0);
            // Position-solver anchors: A's anchor is the contact point itself,
            // B's anchor sits `penetration` along -normal from it, so the
            // anchor separation at detection is exactly -penetration (a single
            // shared point would make it zero and the position pass would have
            // nothing to push out).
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
    SolverManifold {
        a: a_index,
        b: b_index,
        friction,
        points,
    }
}
