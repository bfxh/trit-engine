//! Static grid rebuild, sweep collection and swept/overlap geometry helpers.

use super::*;
use crate::obb::{is_rotated_box, swept_aabb_obb_toi};
use crate::obb_queries::{capsule_oriented_box_gap, capsule_overlaps_oriented_box};
use crate::sweep_math::sweep_gap_root;

pub(super) fn rebuild_static_grid(zone: &mut Zone) {
    zone.static_grid.clear();
    for wall in &zone.statics {
        zone.static_grid.insert(wall.aabb());
    }
}

/// Record the bodies a single geometry edit passed through.
///
/// `shape` is the sweeper's collision shape, not merely its envelope: a moving
/// capsule has rounded ends and a different first-contact distance than the box
/// that encloses it. `sweep_toi` grows the target by the sweeper's half extents,
/// so a box edit asks the exact question the solver would have asked had it
/// swept the box: "while this box travelled from `old` to `new`, did it reach
/// that body?" Bodies inside either end shape are excluded — those are overlaps,
/// and the checker already has a kind for them; reporting them here too would
/// double-count one defect.
pub(super) struct SweepEdit {
    pub(super) zone: u64,
    pub(super) geometry: u64,
    pub(super) old: Aabb,
    pub(super) new: Aabb,
    pub(super) shape: Shape,
    pub(super) layer: u16,
    pub(super) mask: u16,
}

pub(super) fn collect_sweeps(
    edit: SweepEdit,
    bodies: &[Body],
    except: &[u64],
    out: &mut Vec<StaticSweep>,
) {
    let SweepEdit {
        zone,
        geometry,
        old,
        new,
        shape,
        layer,
        mask,
    } = edit;
    let from = old.center();
    let to = new.center();
    let delta = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    if delta == [0, 0, 0] {
        return;
    }
    for body in bodies {
        if except.contains(&body.id) || !interacts(layer, mask, body.layer, body.mask) {
            continue;
        }
        // The envelope is not the shape. A capsule's rounded corner can be
        // inside the box's envelope and outside the capsule; using the envelope
        // here both invents crossings that never happened and lets an
        // envelope-only overlap at the destination hide a crossing that did.
        if geometry_overlaps_body(shape, &old, body) || geometry_overlaps_body(shape, &new, body) {
            continue;
        }
        let Some(toi) = geometry_sweep_toi(shape, &old, delta, body) else {
            continue;
        };
        if toi <= 0.0 {
            continue;
        }
        let travelled =
            ((delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]) as f64).sqrt() * toi;
        out.push(StaticSweep {
            zone,
            geometry,
            body: body.id,
            travelled_mm: travelled as i64,
        });
    }
}

/// Whether a moving geometry's real shape shares volume with a body.
pub(super) fn geometry_overlaps_body(shape: Shape, geometry: &Aabb, body: &Body) -> bool {
    match shape {
        Shape::Box => body_overlaps_box(body, geometry),
        Shape::Capsule(capsule) => body_overlaps_capsule(body, geometry.center(), capsule),
    }
}

/// Whether a body's real shape shares volume with a vertical capsule.
pub(super) fn body_overlaps_capsule(body: &Body, center: [i64; 3], capsule: Capsule) -> bool {
    let center = [center[0] as f64, center[1] as f64, center[2] as f64];
    match body.shape {
        Shape::Box if is_rotated_box(body) => capsule_overlaps_oriented_box(
            center,
            capsule,
            body.center_mm,
            body.orientation_q30,
            body.half_mm,
        ),
        Shape::Box => capsule_box_gap(center, capsule, &body.aabb()) < 0.0,
        Shape::Capsule(body_capsule) => {
            capsule_capsule_gap(
                center,
                capsule,
                [
                    body.center_mm[0] as f64,
                    body.center_mm[1] as f64,
                    body.center_mm[2] as f64,
                ],
                body_capsule,
            ) < 0.0
        }
    }
}

/// Earliest fraction of a moving geometry's path that reaches a body's real shape.
pub(super) fn geometry_sweep_toi(
    shape: Shape,
    old: &Aabb,
    delta: [i64; 3],
    body: &Body,
) -> Option<f64> {
    match shape {
        Shape::Box => body_sweep_toi(old, delta, body),
        Shape::Capsule(capsule) => {
            let center = old.center();
            swept_capsule_shape_toi(
                [center[0] as f64, center[1] as f64, center[2] as f64],
                capsule,
                [delta[0] as f64, delta[1] as f64, delta[2] as f64],
                body,
            )
        }
    }
}

/// Whether a body's real shape shares volume with a static box.
pub(super) fn body_overlaps_box(body: &Body, boxed: &Aabb) -> bool {
    match body.shape {
        Shape::Box if is_rotated_box(body) => {
            let center = boxed.center();
            let half = [boxed.half(0), boxed.half(1), boxed.half(2)];
            box_box_obb_contact(
                center,
                IDENTITY_ORIENTATION_Q30,
                half,
                body.center_mm,
                body.orientation_q30,
                body.half_mm,
            )
            .is_some()
        }
        Shape::Box => body.aabb().overlaps(boxed),
        Shape::Capsule(capsule) => {
            capsule_box_gap(
                [
                    body.center_mm[0] as f64,
                    body.center_mm[1] as f64,
                    body.center_mm[2] as f64,
                ],
                capsule,
                boxed,
            ) < 0.0
        }
    }
}

/// Earliest fraction of a box edit's path that reaches a body's real shape.
///
/// An axis-aligned box keeps the exact slab sweep; against a rotated box body
/// the 15-axis swept SAT gives the exact entry time. A capsule is swept in the
/// static box's frame for an axis-aligned body, or against the exact
/// capsule-OBB gap for a rotated one. Both gaps are distances between convex
/// sets along a straight path, so the ternary minimum plus binary root is safe.
pub(super) fn body_sweep_toi(old: &Aabb, delta: [i64; 3], body: &Body) -> Option<f64> {
    match body.shape {
        Shape::Box if is_rotated_box(body) => swept_aabb_obb_toi(
            [
                old.center()[0] as f64,
                old.center()[1] as f64,
                old.center()[2] as f64,
            ],
            [old.half(0) as f64, old.half(1) as f64, old.half(2) as f64],
            [delta[0] as f64, delta[1] as f64, delta[2] as f64],
            body.center_mm,
            body.orientation_q30,
            body.half_mm,
            1.0,
        ),
        Shape::Box => sweep_toi(old, delta, &body.aabb()).map(f64::from),
        Shape::Capsule(capsule) if is_rotated_box(body) => {
            let center = old.center();
            let start = [center[0] as f64, center[1] as f64, center[2] as f64];
            let travel = [delta[0] as f64, delta[1] as f64, delta[2] as f64];
            sweep_gap_root(1.0, |t| {
                capsule_oriented_box_gap(
                    [
                        start[0] + travel[0] * t,
                        start[1] + travel[1] * t,
                        start[2] + travel[2] * t,
                    ],
                    capsule,
                    body.center_mm,
                    body.orientation_q30,
                    body.half_mm,
                )
            })
        }
        Shape::Capsule(capsule) => {
            let start = [
                body.center_mm[0] as f64,
                body.center_mm[1] as f64,
                body.center_mm[2] as f64,
            ];
            let relative = [-delta[0] as f64, -delta[1] as f64, -delta[2] as f64];
            swept_capsule_box_toi(start, capsule, relative, old)
        }
    }
}

/// Signed gap from a vertical capsule's segment to a box, in millimetres.
///
/// Negative means overlap. When the segment is inside the box the closest
/// point is ambiguous, so the result is simply negative; callers only need the
/// sign at the ends and a root along a path, not a depenetration normal.
pub(super) fn capsule_box_gap(center: [f64; 3], capsule: Capsule, boxed: &Aabb) -> f64 {
    let half_h = capsule.half_height_mm as f64;
    let radius = capsule.radius_mm as f64;
    let segment_min = center[1] - half_h;
    let segment_max = center[1] + half_h;
    let cy = if (boxed.max[1] as f64) < segment_min {
        segment_min
    } else if (boxed.min[1] as f64) > segment_max {
        segment_max
    } else {
        center[1].clamp(boxed.min[1] as f64, boxed.max[1] as f64)
    };
    let qx = center[0].clamp(boxed.min[0] as f64, boxed.max[0] as f64);
    let qy = cy.clamp(boxed.min[1] as f64, boxed.max[1] as f64);
    let qz = center[2].clamp(boxed.min[2] as f64, boxed.max[2] as f64);
    let dx = center[0] - qx;
    let dy = cy - qy;
    let dz = center[2] - qz;
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    if len > 1.0e-9 {
        len - radius
    } else {
        -1.0
    }
}

pub(super) fn swept_capsule_box_toi(
    start: [f64; 3],
    capsule: Capsule,
    delta: [f64; 3],
    boxed: &Aabb,
) -> Option<f64> {
    if delta == [0.0, 0.0, 0.0] {
        return None;
    }
    let gap = |t: f64| {
        capsule_box_gap(
            [
                start[0] + delta[0] * t,
                start[1] + delta[1] * t,
                start[2] + delta[2] * t,
            ],
            capsule,
            boxed,
        )
    };
    if gap(0.0) <= 0.0 {
        return Some(0.0);
    }
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..80 {
        let third = (high - low) / 3.0;
        let a = low + third;
        let b = high - third;
        if gap(a) < gap(b) {
            high = b;
        } else {
            low = a;
        }
    }
    let closest = (low + high) / 2.0;
    if gap(closest) > 0.0 {
        return None;
    }
    let (mut low, mut high) = (0.0, closest);
    for _ in 0..60 {
        let mid = (low + high) / 2.0;
        if gap(mid) <= 0.0 {
            high = mid;
        } else {
            low = mid;
        }
    }
    Some(high)
}

/// Signed gap between two vertical capsules, in millimetres.
///
/// Both segments are vertical, so the closest points have a fixed horizontal
/// distance and only the vertical interval gap can vary. Negative means the
/// swept spheres share volume.
pub(super) fn capsule_capsule_gap(
    a_center: [f64; 3],
    a: Capsule,
    b_center: [f64; 3],
    b: Capsule,
) -> f64 {
    let dx = a_center[0] - b_center[0];
    let dz = a_center[2] - b_center[2];
    let a_min = a_center[1] - a.half_height_mm as f64;
    let a_max = a_center[1] + a.half_height_mm as f64;
    let b_min = b_center[1] - b.half_height_mm as f64;
    let b_max = b_center[1] + b.half_height_mm as f64;
    let dy = if a_max < b_min {
        b_min - a_max
    } else if b_max < a_min {
        a_min - b_max
    } else {
        0.0
    };
    (dx * dx + dy * dy + dz * dz).sqrt() - (a.radius_mm + b.radius_mm) as f64
}

/// Earliest time in `0..=1` at which a moving capsule touches a body.
///
/// A box body uses the exact capsule-to-box gap; a capsule body uses the
/// two-segment gap above. Both gaps are distances between convex sets along a
/// straight path, so the ternary minimum plus binary root is safe. This mirrors
/// the checker's sampled static sweep but shares the same integer geometry the
/// solver uses.
pub(super) fn swept_capsule_shape_toi(
    start: [f64; 3],
    capsule: Capsule,
    delta: [f64; 3],
    body: &Body,
) -> Option<f64> {
    if delta == [0.0, 0.0, 0.0] {
        return None;
    }
    if is_rotated_box(body) {
        return sweep_gap_root(1.0, |t| {
            capsule_oriented_box_gap(
                [
                    start[0] + delta[0] * t,
                    start[1] + delta[1] * t,
                    start[2] + delta[2] * t,
                ],
                capsule,
                body.center_mm,
                body.orientation_q30,
                body.half_mm,
            )
        });
    }
    let gap = |t: f64| {
        let center = [
            start[0] + delta[0] * t,
            start[1] + delta[1] * t,
            start[2] + delta[2] * t,
        ];
        match body.shape {
            Shape::Box => capsule_box_gap(center, capsule, &body.broad_aabb()),
            Shape::Capsule(body_capsule) => capsule_capsule_gap(
                center,
                capsule,
                [
                    body.center_mm[0] as f64,
                    body.center_mm[1] as f64,
                    body.center_mm[2] as f64,
                ],
                body_capsule,
            ),
        }
    };
    sweep_gap_root(1.0, gap)
}
