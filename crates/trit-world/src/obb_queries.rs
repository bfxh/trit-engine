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

/// Whether a vertical capsule overlaps the oriented box body (touching counts).
///
/// The capsule's world-vertical segment is rotated into the box's local frame;
/// its squared distance to the local axis-aligned box is convex along the
/// segment, so a ternary search finds the minimum. A capsule whose orientation
/// spins in the authoritative layer remains a vertical collider: the spin is a
/// visual/kinematic orientation, matching `trit-sim`'s capsule convention.
pub(crate) fn capsule_overlaps_oriented_box(
    center: [f64; 3],
    capsule: Capsule,
    box_center_mm: [i64; 3],
    orientation_q30: [i32; 4],
    half_mm: [i64; 3],
) -> bool {
    let q = quat_f64(orientation_q30);
    let local_center = rotate_inverse(q, relative_f64(center, box_center_mm));
    let half_up = rotate_inverse(q, [0.0, capsule.half_height_mm.max(0) as f64, 0.0]);
    let p0 = [
        local_center[0] - half_up[0],
        local_center[1] - half_up[1],
        local_center[2] - half_up[2],
    ];
    let p1 = [
        local_center[0] + half_up[0],
        local_center[1] + half_up[1],
        local_center[2] + half_up[2],
    ];
    let segment = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let half = half_f64(half_mm);
    let at = |t: f64| {
        local_box_distance_sq(
            [
                p0[0] + segment[0] * t,
                p0[1] + segment[1] * t,
                p0[2] + segment[2] * t,
            ],
            half,
        )
    };
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    for _ in 0..64 {
        let m1 = lo + (hi - lo) / 3.0;
        let m2 = hi - (hi - lo) / 3.0;
        if at(m1) <= at(m2) {
            hi = m2;
        } else {
            lo = m1;
        }
    }
    let min_sq = at(0.5 * (lo + hi)).min(at(0.0)).min(at(1.0));
    let radius = capsule.radius_mm.max(0) as f64;
    min_sq <= radius * radius + 1.0e-6
}
