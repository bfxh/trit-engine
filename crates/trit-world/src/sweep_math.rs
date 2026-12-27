//! Exact sweep-of-shape helpers used by the world cast queries.
//!
//! Each helper reduces a swept shape (sphere, vertical capsule, axis-aligned
//! box or oriented box) against an axis-aligned box, rotated box, or vertical
//! capsule to exact roots. Against a rotated box, a sphere is swept in the
//! box's local frame, box and oriented box use swept SAT, and a capsule uses
//! the exact capsule-OBB gap root. An oriented box sweeping a capsule uses the
//! same distance gap with the box held fixed and the capsule shifted by the
//! relative travel. The helpers are pure geometry and shared only by
//! `world_casts.rs` and the static-edit sweep in `sweep.rs`.

use super::*;
use crate::obb::{is_rotated_box, swept_aabb_obb_toi, swept_obb_from_q30, swept_obb_toi};
use crate::obb_queries::{capsule_oriented_box_gap, local_point, local_vector};

fn axis_crossings(origin: f64, dir: f64, bound: f64, limit: f64, out: &mut Vec<f64>) {
    if dir == 0.0 {
        return;
    }
    let t = (bound - origin) / dir;
    if t > 0.0 && t < limit {
        out.push(t);
    }
}

/// Smallest `t` in `[0, limit]` where a continuously differentiable distance
/// function first reaches zero, with a piecewise-quadratic squared distance.
///
/// `breakpoints` are the `t` values where the nearest feature changes (the
/// squared distance is a quadratic `qa t² + qb t + qc` on each open interval);
/// `coeffs(mid)` returns that quadratic for the interval containing `mid`.
fn sweep_entry(
    mut breakpoints: Vec<f64>,
    limit: f64,
    mut coeffs: impl FnMut(f64) -> (f64, f64, f64),
) -> Option<f64> {
    breakpoints.push(0.0);
    breakpoints.push(limit);
    breakpoints.sort_by(|a, b| a.total_cmp(b));
    breakpoints.dedup_by(|a, b| (*a - *b).abs() <= 1.0e-9);
    let eval = |(qa, qb, qc): (f64, f64, f64), t: f64| qa * t * t + qb * t + qc;
    if limit <= 0.0 {
        return (eval(coeffs(0.0), 0.0) <= 0.0).then_some(0.0);
    }
    for window in breakpoints.windows(2) {
        let (lo, hi) = (window[0], window[1]);
        if hi < 0.0 || lo > limit {
            continue;
        }
        let (lo, hi) = (lo.max(0.0), hi.min(limit));
        if hi < lo {
            continue;
        }
        let at_lo = coeffs(lo);
        if eval(at_lo, lo) <= 0.0 {
            return Some(lo);
        }
        let mid = 0.5 * (lo + hi);
        let (qa, qb, qc) = coeffs(mid);
        if qa.abs() <= 1.0e-12 {
            if qb != 0.0 {
                let t = -qc / qb;
                if t > lo && t <= hi {
                    return Some(t);
                }
            }
        } else {
            let disc = qb * qb - 4.0 * qa * qc;
            if disc >= 0.0 {
                let root = disc.sqrt();
                let r1 = (-qb - root) / (2.0 * qa);
                let r2 = (-qb + root) / (2.0 * qa);
                let (low_root, high_root) = if r1 <= r2 { (r1, r2) } else { (r2, r1) };
                // With F(lo) > 0: an upward parabola enters the negative region
                // at its lower root, a downward one leaves it at its upper root.
                let candidate = if qa > 0.0 { low_root } else { high_root };
                if candidate > lo && candidate <= hi {
                    return Some(candidate);
                }
            }
        }
        if eval((qa, qb, qc), hi) <= 0.0 {
            return Some(hi);
        }
    }
    None
}

/// Exact sweep of a sphere (centre `origin`, radius `radius`) along `dir`
/// against an axis-aligned box: the Minkowski sum of the box and the sphere is
/// the box grown by `radius` with rounded edges and corners.
fn sweep_box(origin: [f64; 3], dir: [f64; 3], radius: f64, aabb: &Aabb, limit: f64) -> Option<f64> {
    let min = [aabb.min[0] as f64, aabb.min[1] as f64, aabb.min[2] as f64];
    let max = [aabb.max[0] as f64, aabb.max[1] as f64, aabb.max[2] as f64];
    let mut points = Vec::with_capacity(8);
    for axis in 0..3 {
        axis_crossings(origin[axis], dir[axis], min[axis], limit, &mut points);
        axis_crossings(origin[axis], dir[axis], max[axis], limit, &mut points);
    }
    sweep_entry(points, limit, |mid| {
        let mut qa = 0.0;
        let mut qb = 0.0;
        let mut qc = -radius * radius;
        for axis in 0..3 {
            let p = origin[axis] + dir[axis] * mid;
            let (m, c) = if p < min[axis] {
                (-dir[axis], min[axis] - origin[axis])
            } else if p > max[axis] {
                (dir[axis], origin[axis] - max[axis])
            } else {
                (0.0, 0.0)
            };
            qa += m * m;
            qb += 2.0 * m * c;
            qc += c * c;
        }
        (qa, qb, qc)
    })
}

/// Exact sweep of a sphere (centre `origin`, radius `radius`) along `dir`
/// against a vertical capsule segment (`center`, half height `half_height`):
/// equivalent to a sphere of radius `radius + capsule_radius` against the
/// segment.
fn sweep_capsule(
    origin: [f64; 3],
    dir: [f64; 3],
    radius: f64,
    center: [i64; 3],
    half_height: f64,
    limit: f64,
) -> Option<f64> {
    let cx = center[0] as f64;
    let cy = center[1] as f64;
    let cz = center[2] as f64;
    let low = cy - half_height;
    let high = cy + half_height;
    let mut points = Vec::with_capacity(2);
    axis_crossings(origin[1], dir[1], low, limit, &mut points);
    axis_crossings(origin[1], dir[1], high, limit, &mut points);
    sweep_entry(points, limit, |mid| {
        let mut qa = 0.0;
        let mut qb = 0.0;
        let mut qc = -radius * radius;
        for axis in [0usize, 2] {
            let base = if axis == 0 { cx } else { cz };
            let m = dir[axis];
            let c = origin[axis] - base;
            qa += m * m;
            qb += 2.0 * m * c;
            qc += c * c;
        }
        let py = origin[1] + dir[1] * mid;
        let (m, c) = if py < low {
            (-dir[1], low - origin[1])
        } else if py > high {
            (dir[1], origin[1] - high)
        } else {
            (0.0, 0.0)
        };
        qa += m * m;
        qb += 2.0 * m * c;
        qc += c * c;
        (qa, qb, qc)
    })
}

/// Earliest `t` in `[0, limit]` where a convex signed-gap function reaches
/// zero or below.
///
/// The gap between two convex shapes under linear translation is convex along
/// the path, so a ternary minimum plus a binary root finds the first touch.
/// `Some(0.0)` means the shapes already overlap at the start.
pub(super) fn sweep_gap_root(limit: f64, gap: impl Fn(f64) -> f64) -> Option<f64> {
    if gap(0.0) <= 0.0 {
        return Some(0.0);
    }
    if limit <= 0.0 {
        return None;
    }
    let (mut low, mut high) = (0.0, limit);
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

/// Exact sweep of an oriented box held at `orientation_q30` (centre `origin`,
/// half extents `half_mm`) along `dir` against a static vertical capsule at
/// `center`.
///
/// Shifting the capsule by `-dir·t` relative to the box held fixed at the
/// origin is the same translation problem, and
/// [`capsule_oriented_box_gap`] already accepts a continuous capsule centre.
fn sweep_oriented_box_capsule(
    origin: [f64; 3],
    dir: [f64; 3],
    half_mm: [i64; 3],
    orientation_q30: [i32; 4],
    center: [i64; 3],
    target: Capsule,
    limit: f64,
) -> Option<f64> {
    let half = half_mm.map(|h| h.max(0));
    sweep_gap_root(limit, |t| {
        let shifted = [
            center[0] as f64 - (origin[0] + dir[0] * t),
            center[1] as f64 - (origin[1] + dir[1] * t),
            center[2] as f64 - (origin[2] + dir[2] * t),
        ];
        capsule_oriented_box_gap(shifted, target, [0, 0, 0], orientation_q30, half)
    })
}

/// The convex shape a [`World::cast_sphere`] / [`World::cast_capsule`] /
/// [`World::cast_box`] / [`World::cast_oriented_box`] sweep moves. Each variant
/// is centred on the ray origin; every sweep is the exact Minkowski sum of the
/// moving shape and travel, so rounded corners stay rounded.
#[derive(Clone, Copy, Debug)]
pub(super) enum SweepShape {
    /// Sphere of `radius_mm`.
    Sphere { radius_mm: i64 },
    /// Vertical capsule (same convention as a capsule body).
    Capsule(Capsule),
    /// Axis-aligned box with `half_mm` half extents.
    Box([i64; 3]),
    /// Oriented box with `half_mm` half extents and a normalised Q30
    /// `orientation_q30`; the orientation stays fixed during the sweep.
    OrientedBox {
        half_mm: [i64; 3],
        orientation_q30: [i32; 4],
    },
}

impl SweepShape {
    pub(super) fn is_valid(&self) -> bool {
        match self {
            Self::Sphere { radius_mm } => *radius_mm >= 0,
            Self::Capsule(capsule) => capsule.radius_mm >= 0 && capsule.half_height_mm >= 0,
            Self::Box(half) => half.iter().all(|h| *h >= 0),
            Self::OrientedBox { half_mm, .. } => half_mm.iter().all(|h| *h >= 0),
        }
    }

    /// Sweep against a static axis-aligned box.
    ///
    /// Every variant is a box/segment "core" swept with a rounding radius:
    /// box ⊕ box adds half extents (radius 0), capsule ⊕ box extends the box
    /// along y by the capsule's half height and rounds by its radius, sphere ⊕
    /// box is the rounded box itself.
    fn sweep_box(&self, origin: [f64; 3], dir: [f64; 3], aabb: &Aabb, limit: f64) -> Option<f64> {
        match self {
            Self::Sphere { radius_mm } => sweep_box(origin, dir, *radius_mm as f64, aabb, limit),
            Self::Capsule(capsule) => {
                let extended = Aabb::new(
                    [
                        aabb.min[0],
                        aabb.min[1] - capsule.half_height_mm,
                        aabb.min[2],
                    ],
                    [
                        aabb.max[0],
                        aabb.max[1] + capsule.half_height_mm,
                        aabb.max[2],
                    ],
                );
                sweep_box(origin, dir, capsule.radius_mm as f64, &extended, limit)
            }
            Self::Box(half) => {
                let extended = Aabb::new(
                    [
                        aabb.min[0] - half[0],
                        aabb.min[1] - half[1],
                        aabb.min[2] - half[2],
                    ],
                    [
                        aabb.max[0] + half[0],
                        aabb.max[1] + half[1],
                        aabb.max[2] + half[2],
                    ],
                );
                sweep_box(origin, dir, 0.0, &extended, limit)
            }
            Self::OrientedBox {
                half_mm,
                orientation_q30,
            } => {
                let center = aabb.center();
                let a = swept_obb_from_q30(
                    origin,
                    *orientation_q30,
                    half_mm.map(|half| half.max(0) as f64),
                );
                let b = swept_obb_from_q30(
                    [center[0] as f64, center[1] as f64, center[2] as f64],
                    IDENTITY_ORIENTATION_Q30,
                    [
                        aabb.half(0) as f64,
                        aabb.half(1) as f64,
                        aabb.half(2) as f64,
                    ],
                );
                swept_obb_toi(a, b, dir, limit)
            }
        }
    }

    /// Sweep against a static vertical capsule at `center`.
    ///
    /// Capsule ⊕ capsule merges the two vertical segments (half heights add)
    /// and adds the radii. A sphere is a capsule with zero half height, so the
    /// two round variants share one formula; box ⊕ capsule extends the box
    /// along y by the capsule's half height and rounds it by the capsule radius.
    fn sweep_capsule(
        &self,
        origin: [f64; 3],
        dir: [f64; 3],
        center: [i64; 3],
        target: Capsule,
        limit: f64,
    ) -> Option<f64> {
        match self {
            Self::Sphere { radius_mm } => sweep_capsule(
                origin,
                dir,
                *radius_mm as f64 + target.radius_mm as f64,
                center,
                target.half_height_mm as f64,
                limit,
            ),
            Self::Capsule(capsule) => sweep_capsule(
                origin,
                dir,
                capsule.radius_mm as f64 + target.radius_mm as f64,
                center,
                (capsule.half_height_mm + target.half_height_mm) as f64,
                limit,
            ),
            Self::Box(half) => {
                let reach =
                    |axis: usize| half[axis] + if axis == 1 { target.half_height_mm } else { 0 };
                let extended = Aabb::new(
                    [
                        center[0] - reach(0),
                        center[1] - reach(1),
                        center[2] - reach(2),
                    ],
                    [
                        center[0] + reach(0),
                        center[1] + reach(1),
                        center[2] + reach(2),
                    ],
                );
                sweep_box(origin, dir, target.radius_mm as f64, &extended, limit)
            }
            Self::OrientedBox {
                half_mm,
                orientation_q30,
            } => sweep_oriented_box_capsule(
                origin,
                dir,
                *half_mm,
                *orientation_q30,
                center,
                target,
                limit,
            ),
        }
    }

    /// Sweep against a static oriented-box body.
    ///
    /// A sphere is swept in the box's local frame, where the oriented box is
    /// axis-aligned and rotation leaves `t` unchanged. A box uses the exact
    /// 15-axis swept SAT, and a capsule uses the exact capsule-OBB gap root.
    fn sweep_oriented_box(
        &self,
        origin: [f64; 3],
        dir: [f64; 3],
        body: &Body,
        limit: f64,
    ) -> Option<f64> {
        let half = [
            body.half_mm[0].max(0),
            body.half_mm[1].max(0),
            body.half_mm[2].max(0),
        ];
        match self {
            Self::Sphere { radius_mm } => {
                let local_origin = local_point(origin, body.center_mm, body.orientation_q30);
                let local_dir = local_vector(dir, body.orientation_q30);
                let local_box = Aabb::new([-half[0], -half[1], -half[2]], half);
                sweep_box(
                    local_origin,
                    local_dir,
                    *radius_mm as f64,
                    &local_box,
                    limit,
                )
            }
            Self::Capsule(capsule) => sweep_gap_root(limit, |t| {
                capsule_oriented_box_gap(
                    [
                        origin[0] + dir[0] * t,
                        origin[1] + dir[1] * t,
                        origin[2] + dir[2] * t,
                    ],
                    *capsule,
                    body.center_mm,
                    body.orientation_q30,
                    body.half_mm,
                )
            }),
            Self::Box(moving_half) => swept_aabb_obb_toi(
                origin,
                [
                    moving_half[0] as f64,
                    moving_half[1] as f64,
                    moving_half[2] as f64,
                ],
                dir,
                body.center_mm,
                body.orientation_q30,
                body.half_mm,
                limit,
            ),
            Self::OrientedBox {
                half_mm,
                orientation_q30,
            } => {
                let a = swept_obb_from_q30(
                    origin,
                    *orientation_q30,
                    half_mm.map(|half| half.max(0) as f64),
                );
                let b = swept_obb_from_q30(
                    [
                        body.center_mm[0] as f64,
                        body.center_mm[1] as f64,
                        body.center_mm[2] as f64,
                    ],
                    body.orientation_q30,
                    [
                        body.half_mm[0].max(0) as f64,
                        body.half_mm[1].max(0) as f64,
                        body.half_mm[2].max(0) as f64,
                    ],
                );
                swept_obb_toi(a, b, dir, limit)
            }
        }
    }

    pub(super) fn sweep_static(
        &self,
        origin: [f64; 3],
        dir: [f64; 3],
        wall: &StaticBox,
        limit: f64,
    ) -> Option<f64> {
        match wall.shape() {
            Shape::Box => self.sweep_box(origin, dir, &wall.aabb(), limit),
            Shape::Capsule(capsule) => {
                self.sweep_capsule(origin, dir, wall.aabb().center(), capsule, limit)
            }
        }
    }

    pub(super) fn sweep_body(
        &self,
        origin: [f64; 3],
        dir: [f64; 3],
        body: &Body,
        limit: f64,
    ) -> Option<f64> {
        match body.shape {
            Shape::Box if is_rotated_box(body) => self.sweep_oriented_box(origin, dir, body, limit),
            Shape::Box => self.sweep_box(origin, dir, &body.broad_aabb(), limit),
            Shape::Capsule(capsule) => {
                self.sweep_capsule(origin, dir, body.center_mm, capsule, limit)
            }
        }
    }
}
