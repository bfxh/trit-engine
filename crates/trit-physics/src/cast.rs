//! Convex shape casts and ray casts against a [`PhysicsWorld`].
//!
//! Shapes are swept by translation only (orientation is fixed during the
//! sweep) against every body in the world, fixed or dynamic. The shape cast
//! uses conservative advancement on top of an exact GJK distance (support
//! mapping on the Minkowski difference), so it works for every combination of
//! sphere, oriented box and oriented capsule without per-pair code. A ray cast
//! is answered analytically per shape (slab test for boxes, quadratic for
//! spheres and capsules) and costs one body walk with no iteration.

use crate::math::{add, dot, length_sq, neg, normalize_or, scale, sub, Quat, Vec3};
use crate::shape::Shape;
use crate::world::{BodyId, PhysicsWorld};

/// Result of a shape cast or ray cast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CastHit {
    /// The first body the sweep (or ray) touched.
    pub body: BodyId,
    /// Distance travelled along the unit sweep direction in metres; `0` when
    /// the shapes already touch (or overlap) at the start.
    pub distance: f64,
    /// Contact point on the target body's surface (world space, metres).
    pub point: Vec3,
    /// Unit normal pointing from the target body toward the swept shape.
    pub normal: Vec3,
}

/// Distance tolerance of the shape cast in metres: a sweep reports a hit when
/// the gap reaches this value, so the reported distance is conservative by at
/// most this gap (plus the closing-direction refinement below).
const CAST_TOLERANCE: f64 = 1.0e-4;

/// Iteration budgets for the GJK distance and the conservative advance.
const GJK_ITERATIONS: usize = 48;
const CAST_ITERATIONS: usize = 64;

/// Support point of `shape` positioned at `position` with `rotation`, in
/// world space, for the unit direction `direction`.
fn support(shape: Shape, position: Vec3, rotation: Quat, direction: Vec3) -> Vec3 {
    match shape {
        Shape::Sphere { radius } => add(
            position,
            scale(normalize_or(direction, [1.0, 0.0, 0.0]), radius),
        ),
        Shape::Box { half_extents } => {
            let local = rotation.conjugate().rotate(direction);
            let corner = [
                if local[0] >= 0.0 {
                    half_extents[0]
                } else {
                    -half_extents[0]
                },
                if local[1] >= 0.0 {
                    half_extents[1]
                } else {
                    -half_extents[1]
                },
                if local[2] >= 0.0 {
                    half_extents[2]
                } else {
                    -half_extents[2]
                },
            ];
            add(position, rotation.rotate(corner))
        }
        Shape::Capsule {
            radius,
            half_height,
        } => {
            let axis = rotation.rotate([0.0, half_height, 0.0]);
            let segment_end = if dot(axis, direction) >= 0.0 {
                add(position, axis)
            } else {
                sub(position, axis)
            };
            add(
                segment_end,
                scale(normalize_or(direction, [1.0, 0.0, 0.0]), radius),
            )
        }
    }
}

/// One point of the Minkowski difference A − B with both witnesses.
#[derive(Clone, Copy)]
struct MinkowskiPoint {
    /// `a - b`, the point in difference space.
    v: Vec3,
    /// Witness on A.
    a: Vec3,
    /// Witness on B.
    b: Vec3,
}

fn support_difference(
    shape_a: Shape,
    pos_a: Vec3,
    rot_a: Quat,
    shape_b: Shape,
    pos_b: Vec3,
    rot_b: Quat,
    direction: Vec3,
) -> MinkowskiPoint {
    let a = support(shape_a, pos_a, rot_a, direction);
    let b = support(shape_b, pos_b, rot_b, neg(direction));
    MinkowskiPoint { v: sub(a, b), a, b }
}

/// Weights of the closest point to the origin in the affine hull of `points`
/// (a 1..=4 point simplex), or `None` when the affine system is singular or
/// the solution falls outside the simplex.
fn simplex_weights(points: &[Vec3]) -> Option<Vec<f64>> {
    let k = points.len();
    if k == 1 {
        return Some(vec![1.0]);
    }
    let dim = k - 1;
    let p0 = points[0];
    let mut d = [[0.0f64; 3]; 3];
    for i in 0..dim {
        d[i] = sub(points[i + 1], p0);
    }
    let mut g = [[0.0f64; 4]; 4];
    for i in 0..dim {
        for j in 0..dim {
            g[i][j] = dot(d[i], d[j]);
        }
        g[i][dim] = -dot(d[i], p0);
    }
    for col in 0..dim {
        let mut pivot = col;
        for row in (col + 1)..dim {
            if g[row][col].abs() > g[pivot][col].abs() {
                pivot = row;
            }
        }
        if g[pivot][col].abs() < 1.0e-18 {
            return None;
        }
        g.swap(col, pivot);
        let diagonal = g[col][col];
        for row in (col + 1)..dim {
            let factor = g[row][col] / diagonal;
            for column in col..=dim {
                g[row][column] -= factor * g[col][column];
            }
        }
    }
    let mut x = [0.0f64; 3];
    for row in (0..dim).rev() {
        let mut sum = g[row][dim];
        for column in (row + 1)..dim {
            sum -= g[row][column] * x[column];
        }
        x[row] = sum / g[row][row];
    }
    let mut weights = Vec::with_capacity(k);
    weights.push(1.0 - x[..dim].iter().sum::<f64>());
    weights.extend(x[..dim].iter().copied());
    if weights.iter().any(|weight| *weight < -1.0e-9) {
        return None;
    }
    for weight in &mut weights {
        if *weight < 0.0 {
            *weight = 0.0;
        }
    }
    let sum: f64 = weights.iter().sum();
    if sum <= 1.0e-15 {
        return None;
    }
    for weight in &mut weights {
        *weight /= sum;
    }
    Some(weights)
}

/// Closest point to the origin of the convex hull of `simplex` and the
/// barycentric weights of that point (one per simplex vertex).
fn closest_on_simplex(simplex: &[MinkowskiPoint]) -> (Vec3, Vec<f64>) {
    let count = simplex.len();
    let mut best: Option<(f64, Vec3, Vec<f64>)> = None;
    for mask in 1u32..(1u32 << count) {
        let indices: Vec<usize> = (0..count).filter(|i| mask & (1 << i) != 0).collect();
        let points: Vec<Vec3> = indices.iter().map(|i| simplex[*i].v).collect();
        let Some(weights) = simplex_weights(&points) else {
            continue;
        };
        let mut point = [0.0f64; 3];
        let mut full = vec![0.0f64; count];
        for (weight, index) in weights.iter().zip(&indices) {
            point = add(point, scale(simplex[*index].v, *weight));
            full[*index] = *weight;
        }
        let norm_sq = length_sq(point);
        if best
            .as_ref()
            .is_none_or(|(best_norm, _, _)| norm_sq < *best_norm)
        {
            best = Some((norm_sq, point, full));
        }
    }
    let (_, point, weights) = best.expect("a non-empty simplex has a closest point");
    (point, weights)
}

/// Result of the GJK distance between two positioned convex shapes.
struct GjkDistance {
    /// Distance between the shapes (metres); `0` when they touch or overlap.
    distance: f64,
    /// Closest point on the first shape.
    point_a: Vec3,
    /// Closest point on the second shape.
    point_b: Vec3,
    /// Unit direction from the first shape toward the second.
    direction: Vec3,
}

/// Closest-point query between two positioned convex shapes: `(distance,
/// point_on_a, point_on_b, unit_normal_from_a_to_b)`. Used by speculative
/// contacts to create a constraint for a gap the pair will close this step.
pub(crate) fn closest_points(
    shape_a: Shape,
    pos_a: Vec3,
    rot_a: Quat,
    shape_b: Shape,
    pos_b: Vec3,
    rot_b: Quat,
) -> (f64, Vec3, Vec3, Vec3) {
    let gjk = gjk_distance(shape_a, pos_a, rot_a, shape_b, pos_b, rot_b);
    (gjk.distance, gjk.point_a, gjk.point_b, gjk.direction)
}

fn gjk_distance(
    shape_a: Shape,
    pos_a: Vec3,
    rot_a: Quat,
    shape_b: Shape,
    pos_b: Vec3,
    rot_b: Quat,
) -> GjkDistance {
    let direction = normalize_or(sub(pos_b, pos_a), [1.0, 0.0, 0.0]);
    let first = support_difference(shape_a, pos_a, rot_a, shape_b, pos_b, rot_b, direction);
    let mut simplex = vec![first];
    let mut weights = vec![1.0f64];
    let mut v = first.v;
    for _ in 0..GJK_ITERATIONS {
        let vv = length_sq(v);
        if vv < 1.0e-18 {
            // The difference contains the origin: touching or overlapping.
            return GjkDistance {
                distance: 0.0,
                point_a: first.a,
                point_b: first.b,
                direction: normalize_or(neg(direction), [1.0, 0.0, 0.0]),
            };
        }
        let witness = support_difference(shape_a, pos_a, rot_a, shape_b, pos_b, rot_b, neg(v));
        // For any point x of the difference, x·v >= witness.v·v: the norm is
        // at least witness.v·v / |v|, so the gap to |v| below bounds the
        // remaining error.
        let improvement = vv - dot(v, witness.v);
        if improvement <= 1.0e-12 * vv.max(1.0) {
            break;
        }
        if simplex.len() == 4 {
            // A closest feature of a 4-point simplex in 3D touches at most
            // three vertices unless the origin is inside (handled above), so
            // dropping the lightest vertex never removes the active feature.
            if let Some((lightest, _)) = weights
                .iter()
                .enumerate()
                .min_by(|left, right| left.1.total_cmp(right.1))
            {
                simplex.remove(lightest);
                weights.remove(lightest);
            }
        }
        simplex.push(witness);
        let (new_v, new_weights) = closest_on_simplex(&simplex);
        let new_norm = length_sq(new_v);
        if new_norm >= vv {
            // Numerical stall: keep the previous closest feature.
            simplex.pop();
            break;
        }
        let mut reduced = Vec::with_capacity(simplex.len());
        let mut reduced_weights = Vec::with_capacity(simplex.len());
        for (point, weight) in simplex.iter().zip(new_weights) {
            if weight > 1.0e-12 {
                reduced.push(*point);
                reduced_weights.push(weight);
            }
        }
        if reduced.is_empty() {
            simplex.pop();
            break;
        }
        simplex = reduced;
        weights = reduced_weights;
        v = new_v;
    }
    let mut point_a = [0.0f64; 3];
    let mut point_b = [0.0f64; 3];
    for (point, weight) in simplex.iter().zip(&weights) {
        point_a = add(point_a, scale(point.a, *weight));
        point_b = add(point_b, scale(point.b, *weight));
    }
    let delta = sub(point_b, point_a);
    GjkDistance {
        distance: length_sq(delta).sqrt().max(length_sq(v).sqrt()),
        point_a,
        point_b,
        direction: normalize_or(delta, direction),
    }
}

/// Conservative advancement of the moving shape against `target`.
///
/// Returns `(distance, point_on_target, normal)` when the sweep touches the
/// target before `max_distance`. Each iteration asks GJK for the exact
/// separating direction `n` and gap `d`; along `n` the gap shrinks at
/// `dir · n` per metre travelled, so contact cannot happen before
/// `d / (dir · n)` more metres. When the gap is within [`CAST_TOLERANCE`] the
/// remaining first-order distance is added so flat and head-on approaches
/// report the exact touch point.
#[allow(clippy::too_many_arguments)]
fn sweep_against(
    shape: Shape,
    rotation: Quat,
    origin: Vec3,
    dir: Vec3,
    max_distance: f64,
    target_shape: Shape,
    target_pos: Vec3,
    target_rot: Quat,
) -> Option<(f64, Vec3, Vec3)> {
    let mut t = 0.0;
    for _ in 0..CAST_ITERATIONS {
        let position = add(origin, scale(dir, t));
        let gjk = gjk_distance(
            shape,
            position,
            rotation,
            target_shape,
            target_pos,
            target_rot,
        );
        let closing = dot(dir, gjk.direction);
        if gjk.distance <= CAST_TOLERANCE {
            let mut hit_t = t;
            if closing > 1.0e-9 {
                let refined = t + gjk.distance / closing;
                if refined <= max_distance {
                    hit_t = refined;
                }
            }
            let normal = if gjk.distance > 0.0 {
                neg(gjk.direction)
            } else {
                normalize_or(neg(dir), [0.0, 1.0, 0.0])
            };
            return Some((hit_t, gjk.point_b, normal));
        }
        if closing <= 1.0e-9 {
            return None;
        }
        let advance = gjk.distance / closing;
        if t + advance > max_distance {
            return None;
        }
        t += advance;
    }
    None
}

/// Whether the swept bounding box of `shape` moving from `origin` to
/// `origin + dir * max_distance` overlaps `target`'s bounding box (with a
/// safety margin for the cast tolerance and GJK rounding).
#[allow(clippy::too_many_arguments)]
fn swept_aabbs_overlap(
    shape: Shape,
    rotation: Quat,
    origin: Vec3,
    dir: Vec3,
    max_distance: f64,
    target_shape: Shape,
    target_pos: Vec3,
    target_rot: Quat,
) -> bool {
    let (min_a, max_a) = shape.aabb(origin, rotation);
    let end = add(origin, scale(dir, max_distance));
    let (min_b, max_b) = shape.aabb(end, rotation);
    let margin = 1.0e-3_f64.max(max_distance * 1.0e-9);
    let (min_t, max_t) = target_shape.aabb(target_pos, target_rot);
    let lo = [
        min_a[0].min(min_b[0]) - margin,
        min_a[1].min(min_b[1]) - margin,
        min_a[2].min(min_b[2]) - margin,
    ];
    let hi = [
        max_a[0].max(max_b[0]) + margin,
        max_a[1].max(max_b[1]) + margin,
        max_a[2].max(max_b[2]) + margin,
    ];
    !(hi[0] < min_t[0]
        || max_t[0] < lo[0]
        || hi[1] < min_t[1]
        || max_t[1] < lo[1]
        || hi[2] < min_t[2]
        || max_t[2] < lo[2])
}

impl PhysicsWorld {
    /// Sweeps a convex `shape` (with fixed `rotation`) from `origin` along
    /// `direction` up to `max_distance` metres and returns the first body it
    /// touches.
    ///
    /// Translation-only sweep: the orientation stays `rotation` for the whole
    /// travel. Every body in the world (fixed and dynamic) is a target; the
    /// nearest hit wins, ties go to the lower body index. The distance is
    /// conservative (never past the true first contact) and accurate to
    /// [`CAST_TOLERANCE`] for head-on approaches; a shape that already
    /// overlaps a body reports `distance = 0`. Invalid shapes, a zero
    /// direction, non-finite input or a negative `max_distance` return `None`.
    pub fn cast_shape(
        &self,
        shape: Shape,
        rotation: Quat,
        origin: Vec3,
        direction: Vec3,
        max_distance: f64,
    ) -> Option<CastHit> {
        self.cast_shape_inner(shape, rotation, origin, direction, max_distance, None)
    }

    /// [`PhysicsWorld::cast_shape`] ignoring [`BodyId`] `exclude` (typically
    /// the body the sweep starts from).
    pub fn cast_shape_excluding(
        &self,
        shape: Shape,
        rotation: Quat,
        origin: Vec3,
        direction: Vec3,
        max_distance: f64,
        exclude: BodyId,
    ) -> Option<CastHit> {
        self.cast_shape_inner(
            shape,
            rotation,
            origin,
            direction,
            max_distance,
            Some(exclude),
        )
    }

    fn cast_shape_inner(
        &self,
        shape: Shape,
        rotation: Quat,
        origin: Vec3,
        direction: Vec3,
        max_distance: f64,
        exclude: Option<BodyId>,
    ) -> Option<CastHit> {
        let rotation = rotation.normalized();
        let dir_len = length_sq(direction).sqrt();
        if !shape.is_valid()
            || !origin.iter().all(|v| v.is_finite())
            || !direction.iter().all(|v| v.is_finite())
            || !max_distance.is_finite()
            || max_distance < 0.0
            || dir_len <= 1.0e-12
        {
            return None;
        }
        let dir = scale(direction, 1.0 / dir_len);
        let mut best: Option<CastHit> = None;
        for (index, body) in self.bodies().iter().enumerate() {
            if exclude == Some(BodyId(index)) {
                continue;
            }
            if !swept_aabbs_overlap(
                shape,
                rotation,
                origin,
                dir,
                max_distance,
                body.shape,
                body.position,
                body.rotation,
            ) {
                continue;
            }
            if let Some((distance, point, normal)) = sweep_against(
                shape,
                rotation,
                origin,
                dir,
                max_distance,
                body.shape,
                body.position,
                body.rotation,
            ) {
                let closer = best.as_ref().is_none_or(|hit| distance < hit.distance);
                if closer {
                    best = Some(CastHit {
                        body: BodyId(index),
                        distance,
                        point,
                        normal,
                    });
                }
            }
        }
        best
    }

    /// Casts a ray from `origin` along `direction` up to `max_distance` metres
    /// and returns the first body it hits.
    ///
    /// Analytic per shape: spheres solve a quadratic, boxes a slab test in
    /// the body's local frame, capsules an infinite-cylinder quadratic clipped
    /// to the segment plus the two end spheres. A ray starting inside a body
    /// reports `distance = 0` with the surface normal nearest the origin.
    /// Non-finite input, a zero direction or a negative `max_distance`
    /// return `None`.
    pub fn raycast(&self, origin: Vec3, direction: Vec3, max_distance: f64) -> Option<CastHit> {
        let dir_len = length_sq(direction).sqrt();
        if !origin.iter().all(|v| v.is_finite())
            || !direction.iter().all(|v| v.is_finite())
            || !max_distance.is_finite()
            || max_distance < 0.0
            || dir_len <= 1.0e-12
        {
            return None;
        }
        let dir = scale(direction, 1.0 / dir_len);
        let mut best: Option<CastHit> = None;
        for (index, body) in self.bodies().iter().enumerate() {
            let hit = match body.shape {
                Shape::Sphere { radius } => {
                    let offset = sub(origin, body.position);
                    ray_sphere(offset, dir, radius).map(|t| {
                        let surface = add(origin, scale(dir, t));
                        let normal = normalize_or(sub(surface, body.position), neg(dir));
                        (t, surface, normal)
                    })
                }
                Shape::Box { half_extents } => {
                    let local_origin = body.rotation.conjugate().rotate(sub(origin, body.position));
                    let local_dir = body.rotation.conjugate().rotate(dir);
                    ray_box(local_origin, local_dir, half_extents).map(|(t, local_normal)| {
                        let surface = add(origin, scale(dir, t));
                        (t, surface, body.rotation.rotate(local_normal))
                    })
                }
                Shape::Capsule {
                    radius,
                    half_height,
                } => {
                    let local_origin = body.rotation.conjugate().rotate(sub(origin, body.position));
                    let local_dir = body.rotation.conjugate().rotate(dir);
                    ray_capsule(local_origin, local_dir, radius, half_height).map(
                        |(t, local_normal)| {
                            let surface = add(origin, scale(dir, t));
                            (t, surface, body.rotation.rotate(local_normal))
                        },
                    )
                }
            };
            if let Some((distance, point, normal)) = hit {
                if distance <= max_distance
                    && best.as_ref().is_none_or(|hit| distance < hit.distance)
                {
                    best = Some(CastHit {
                        body: BodyId(index),
                        distance,
                        point,
                        normal,
                    });
                }
            }
        }
        best
    }
}

/// Ray versus sphere centred at the origin: first non-negative `t` or `None`.
fn ray_sphere(offset: Vec3, dir: Vec3, radius: f64) -> Option<f64> {
    let b = dot(offset, dir);
    let c = dot(offset, offset) - radius * radius;
    if c <= 0.0 {
        return Some(0.0);
    }
    if b >= 0.0 {
        return None;
    }
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let t = -b - disc.sqrt();
    (t >= 0.0).then_some(t)
}

/// Ray versus axis-aligned box centred at the origin (already in local
/// coordinates). Returns `(t, local normal)`.
fn ray_box(origin: Vec3, dir: Vec3, half_extents: Vec3) -> Option<(f64, Vec3)> {
    let mut t_min = f64::NEG_INFINITY;
    let mut t_max = f64::INFINITY;
    let mut normal = [0.0, 1.0, 0.0];
    for axis in 0..3 {
        let h = half_extents[axis];
        let o = origin[axis];
        let d = dir[axis];
        if d.abs() < 1.0e-12 {
            if o < -h || o > h {
                return None;
            }
            continue;
        }
        let first = (-h - o) / d;
        let second = (h - o) / d;
        // Entry plane: d > 0 enters through -h (normal -axis), d < 0 through +h.
        let (entry, exit, face) = if first <= second {
            (first, second, -1.0)
        } else {
            (second, first, 1.0)
        };
        if entry > t_min {
            t_min = entry;
            let mut n = [0.0; 3];
            n[axis] = face;
            normal = n;
        }
        t_max = t_max.min(exit);
        if t_min > t_max {
            return None;
        }
    }
    if t_max < 0.0 {
        return None;
    }
    if t_min >= 0.0 {
        return Some((t_min, normal));
    }
    // Origin inside the box: normal toward the nearest face from the origin.
    let mut best_axis = 0;
    let mut best_face = half_extents[0] - origin[0].abs();
    for axis in 1..3 {
        let face = half_extents[axis] - origin[axis].abs();
        if face < best_face {
            best_face = face;
            best_axis = axis;
        }
    }
    let mut n = [0.0; 3];
    n[best_axis] = if origin[best_axis] >= 0.0 { 1.0 } else { -1.0 };
    Some((0.0, n))
}

/// Ray versus vertical capsule centred at the origin (local coordinates,
/// segment along y from `-half_height` to `half_height`). Returns
/// `(t, local normal)`.
fn ray_capsule(origin: Vec3, dir: Vec3, radius: f64, half_height: f64) -> Option<(f64, Vec3)> {
    let mut best: Option<f64> = None;
    let mut consider = |t: f64| {
        if t >= 0.0 && best.is_none_or(|current| t < current) {
            best = Some(t);
        }
    };
    // Cylindrical side.
    let a = dir[0] * dir[0] + dir[2] * dir[2];
    if a > 1.0e-14 {
        let b = origin[0] * dir[0] + origin[2] * dir[2];
        let c = origin[0] * origin[0] + origin[2] * origin[2] - radius * radius;
        let disc = b * b - a * c;
        if disc >= 0.0 {
            let root = disc.sqrt();
            for t in [(-b - root) / a, (-b + root) / a] {
                let y = origin[1] + t * dir[1];
                if t >= 0.0 && y >= -half_height && y <= half_height {
                    consider(t);
                }
            }
        }
    }
    // Round caps: each end sphere only owns its outer hemisphere.
    for (cap, upper) in [(-half_height, false), (half_height, true)] {
        let center = [0.0, cap, 0.0];
        let offset = sub(origin, center);
        if let Some(t) = ray_sphere(offset, dir, radius) {
            let relative_y = offset[1] + t * dir[1];
            if (upper && relative_y >= -1.0e-9) || (!upper && relative_y <= 1.0e-9) {
                consider(t);
            }
        }
    }
    best.map(|t| (t, capsule_normal(origin, dir, t, half_height)))
}

/// Outward normal of a capsule at `origin + dir * t` (local coordinates).
fn capsule_normal(origin: Vec3, dir: Vec3, t: f64, half_height: f64) -> Vec3 {
    let point = add(origin, scale(dir, t));
    let y = point[1].clamp(-half_height, half_height);
    let nearest = [0.0, y, 0.0];
    let delta = sub(point, nearest);
    if length_sq(delta) > 1.0e-18 {
        scale(delta, 1.0 / length_sq(delta).sqrt())
    } else {
        normalize_or(neg(dir), [0.0, 1.0, 0.0])
    }
}
