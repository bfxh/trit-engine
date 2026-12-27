//! Exact query tests against an oriented box body.
//!
//! The unrotated `trit-sim` envelope only sees axis-aligned boxes. A body that
//! carries a Q30 orientation needs a query narrow phase in the world layer:
//! ray-OBB slab intersection, sphere-OBB distance and vertical-capsule-OBB
//! segment distance. Coordinates are converted from world millimetres into the
//! box's local frame with the inverse Q30 quaternion; all divisions stay in
//! `f64` and the caller compares against integer millimetre geometry.

use super::*;

#[derive(Clone, Copy)]
struct QuatF64 {
    x: f64,
    y: f64,
    z: f64,
    w: f64,
}

fn quat_f64(q: [i32; 4]) -> QuatF64 {
    let raw = [q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64];
    let norm = (raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2] + raw[3] * raw[3]).sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return QuatF64 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        };
    }
    QuatF64 {
        x: raw[0] / norm,
        y: raw[1] / norm,
        z: raw[2] / norm,
        w: raw[3] / norm,
    }
}

fn rotate_by(q: QuatF64, v: [f64; 3]) -> [f64; 3] {
    let tx = 2.0 * (q.y * v[2] - q.z * v[1]);
    let ty = 2.0 * (q.z * v[0] - q.x * v[2]);
    let tz = 2.0 * (q.x * v[1] - q.y * v[0]);
    [
        v[0] + q.w * tx + (q.y * tz - q.z * ty),
        v[1] + q.w * ty + (q.z * tx - q.x * tz),
        v[2] + q.w * tz + (q.x * ty - q.y * tx),
    ]
}

fn rotate_inverse(q: QuatF64, v: [f64; 3]) -> [f64; 3] {
    rotate_by(
        QuatF64 {
            x: -q.x,
            y: -q.y,
            z: -q.z,
            w: q.w,
        },
        v,
    )
}

fn relative_f64(point: [f64; 3], center: [i64; 3]) -> [f64; 3] {
    [
        point[0] - center[0] as f64,
        point[1] - center[1] as f64,
        point[2] - center[2] as f64,
    ]
}

fn point_i64(point: [i64; 3]) -> [f64; 3] {
    [point[0] as f64, point[1] as f64, point[2] as f64]
}

fn half_f64(half_mm: [i64; 3]) -> [f64; 3] {
    [
        half_mm[0].max(0) as f64,
        half_mm[1].max(0) as f64,
        half_mm[2].max(0) as f64,
    ]
}

/// Transform a world point into an oriented box's local frame (offset from
/// the box centre and rotated by the inverse Q30 orientation).
pub(crate) fn local_point(
    point: [f64; 3],
    center_mm: [i64; 3],
    orientation_q30: [i32; 4],
) -> [f64; 3] {
    rotate_inverse(quat_f64(orientation_q30), relative_f64(point, center_mm))
}

/// Rotate a world direction into an oriented box's local frame.
pub(crate) fn local_vector(vector: [f64; 3], orientation_q30: [i32; 4]) -> [f64; 3] {
    rotate_inverse(quat_f64(orientation_q30), vector)
}

fn local_box_distance_sq(point: [f64; 3], half: [f64; 3]) -> f64 {
    (0..3)
        .map(|axis| {
            let excess = point[axis].abs() - half[axis];
            if excess > 0.0 {
                excess * excess
            } else {
                0.0
            }
        })
        .sum()
}

/// Exact squared distance from a line segment `[p0, p1]` to the local box
/// `[-half, half]`.
///
/// Each coordinate's excess over the box is piecewise linear, so the squared
/// distance is a quadratic on every interval cut by the six face crossings;
/// the minimum is at an interval endpoint or at the quadratic's vertex.
fn segment_box_distance_sq(p0: [f64; 3], p1: [f64; 3], half: [f64; 3]) -> f64 {
    let delta = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let at = |s: f64| {
        local_box_distance_sq(
            [
                p0[0] + delta[0] * s,
                p0[1] + delta[1] * s,
                p0[2] + delta[2] * s,
            ],
            half,
        )
    };
    let mut best = at(0.0).min(at(1.0));
    let mut cuts = Vec::with_capacity(8);
    cuts.push(0.0);
    cuts.push(1.0);
    for axis in 0..3 {
        if delta[axis] == 0.0 {
            continue;
        }
        for bound in [-half[axis], half[axis]] {
            let s = (bound - p0[axis]) / delta[axis];
            if s > 0.0 && s < 1.0 {
                cuts.push(s);
            }
        }
    }
    cuts.sort_by(|a, b| a.total_cmp(b));
    for window in cuts.windows(2) {
        let (lo, hi) = (window[0], window[1]);
        let mid = 0.5 * (lo + hi);
        let mut slope_sq = 0.0;
        let mut gap_slope = 0.0;
        for axis in 0..3 {
            let p = p0[axis] + delta[axis] * mid;
            let (gap, slope) = if p < -half[axis] {
                (-half[axis] - p, -delta[axis])
            } else if p > half[axis] {
                (p - half[axis], delta[axis])
            } else {
                (0.0, 0.0)
            };
            slope_sq += slope * slope;
            gap_slope += gap * slope;
        }
        if slope_sq > 0.0 {
            let vertex = (mid - gap_slope / slope_sq).clamp(lo, hi);
            best = best.min(at(vertex));
        }
        best = best.min(at(lo)).min(at(hi));
    }
    best.max(0.0)
}

/// Local-space endpoints of a vertical world capsule's segment inside an
/// oriented box's frame.
fn capsule_local_segment(
    center: [f64; 3],
    capsule: Capsule,
    box_center_mm: [i64; 3],
    orientation_q30: [i32; 4],
    half: [f64; 3],
) -> ([f64; 3], [f64; 3], [f64; 3]) {
    let q = quat_f64(orientation_q30);
    let local_center = rotate_inverse(q, relative_f64(center, box_center_mm));
    let half_up = rotate_inverse(q, [0.0, capsule.half_height_mm.max(0) as f64, 0.0]);
    (
        [
            local_center[0] - half_up[0],
            local_center[1] - half_up[1],
            local_center[2] - half_up[2],
        ],
        [
            local_center[0] + half_up[0],
            local_center[1] + half_up[1],
            local_center[2] + half_up[2],
        ],
        half,
    )
}

/// First `t` along `ray` that reaches the oriented box, or `None`.
///
/// The ray is moved into the box's local frame, where the box is the
/// half-extent slab `[-half, half]`. Rotation preserves the ray parameter, so
/// the slab entry `t` is already in the original ray's direction units. An
/// origin inside the box reports `0.0`, matching [`Ray::hit`].
pub(crate) fn ray_oriented_box_hit(
    ray: &Ray,
    center_mm: [i64; 3],
    orientation_q30: [i32; 4],
    half_mm: [i64; 3],
) -> Option<f32> {
    if ray.dir == [0.0, 0.0, 0.0] {
        return None;
    }
    let q = quat_f64(orientation_q30);
    let origin = rotate_inverse(q, relative_f64(point_i64(ray.origin), center_mm));
    let dir = rotate_inverse(q, [ray.dir[0] as f64, ray.dir[1] as f64, ray.dir[2] as f64]);
    let half = half_f64(half_mm);
    let mut enter = f64::NEG_INFINITY;
    let mut exit = f64::INFINITY;
    for axis in 0..3 {
        if dir[axis] == 0.0 {
            if origin[axis] < -half[axis] || origin[axis] > half[axis] {
                return None;
            }
            continue;
        }
        let inv = 1.0 / dir[axis];
        let mut near = (-half[axis] - origin[axis]) * inv;
        let mut far = (half[axis] - origin[axis]) * inv;
        if near > far {
            std::mem::swap(&mut near, &mut far);
        }
        enter = enter.max(near);
        exit = exit.min(far);
        if enter > exit {
            return None;
        }
    }
    let t = enter.max(0.0);
    (t <= exit).then_some(t as f32)
}

/// Whether a sphere overlaps the oriented box body (touching counts).
pub(crate) fn sphere_overlaps_oriented_box(
    center: [i64; 3],
    radius_mm: i64,
    box_center_mm: [i64; 3],
    orientation_q30: [i32; 4],
    half_mm: [i64; 3],
) -> bool {
    let q = quat_f64(orientation_q30);
    let local = rotate_inverse(q, relative_f64(point_i64(center), box_center_mm));
    let distance_sq = local_box_distance_sq(local, half_f64(half_mm));
    let radius = radius_mm.max(0) as f64;
    distance_sq <= radius * radius + 1.0e-6
}

/// Signed gap from a vertical capsule to an oriented box, in millimetres.
///
/// Negative means overlap or touch. The capsule's world-vertical segment is
/// moved into the box's local frame, where the distance to the box is exact
/// (`segment_box_distance_sq`), then the capsule radius is subtracted.
pub(crate) fn capsule_oriented_box_gap(
    center: [f64; 3],
    capsule: Capsule,
    box_center_mm: [i64; 3],
    orientation_q30: [i32; 4],
    half_mm: [i64; 3],
) -> f64 {
    capsule_oriented_box_gap_f64(
        center,
        capsule,
        box_center_mm,
        orientation_q30,
        half_f64(half_mm),
    )
}

/// [`capsule_oriented_box_gap`] with fractional half extents (used by the
/// conservative rotating-box sweep's inflated interval box).
pub(crate) fn capsule_oriented_box_gap_f64(
    center: [f64; 3],
    capsule: Capsule,
    box_center_mm: [i64; 3],
    orientation_q30: [i32; 4],
    half: [f64; 3],
) -> f64 {
    let (p0, p1, half) =
        capsule_local_segment(center, capsule, box_center_mm, orientation_q30, half);
    segment_box_distance_sq(p0, p1, half).sqrt() - capsule.radius_mm.max(0) as f64
}

/// Whether a vertical capsule overlaps the oriented box body (touching counts).
///
/// A capsule whose orientation spins in the authoritative layer remains a
/// vertical collider: the spin is a visual/kinematic orientation, matching
/// `trit-sim`'s capsule convention.
pub(crate) fn capsule_overlaps_oriented_box(
    center: [f64; 3],
    capsule: Capsule,
    box_center_mm: [i64; 3],
    orientation_q30: [i32; 4],
    half_mm: [i64; 3],
) -> bool {
    let (p0, p1, half) = capsule_local_segment(
        center,
        capsule,
        box_center_mm,
        orientation_q30,
        half_f64(half_mm),
    );
    let distance_sq = segment_box_distance_sq(p0, p1, half);
    let radius = capsule.radius_mm.max(0) as f64;
    distance_sq <= radius * radius + 1.0e-6
}
