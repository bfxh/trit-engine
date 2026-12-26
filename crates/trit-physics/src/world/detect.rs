//! Narrow phase bridge: turn broad-phase candidate pairs into solver
//! manifolds.

use super::broad_phase::broad_phase_pairs;
use super::solver::{relative_velocity, tangent_basis};
use super::*;
use crate::collide::{collide_pair, ContactCandidate};
use crate::math::{dot, normalize_or, scale, sub};

/// Run the broad-phase pair list through narrow-phase collision detection and
/// build one [`SolverManifold`] per touching pair, in ascending `(a, b)` order.
pub(super) fn detect_contacts(world: &PhysicsWorld) -> Vec<SolverManifold> {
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
    manifolds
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
