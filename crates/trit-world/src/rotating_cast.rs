//! Conservative swept cast for a box that translates and rotates.
//!
//! A rotating oriented box has no closed-form 15-axis swept SAT: its face and
//! cross axes change with the rotation, so the separation constraints are no
//! longer linear in `t`. This module instead performs a fixed-orientation
//! swept SAT over dyadic time intervals with an angular-displacement envelope.
//!
//! For an interval `[t0, t1]` the orientation is the shortest-path quaternion
//! slerp from `start_orientation_q30` at `t = 0` to `end_orientation_q30` at
//! `t = max_t`. The midpoint quaternion `q_mid` is at most
//! `angle * (t1 - t0) / (2 * max_t)` radians away from every orientation in the
//! interval (slerp moves at constant angular speed). Any point `p` of the box
//! has `|p| <= R = sqrt(hx^2 + hy^2 + hz^2)`, so rotating it by an angle
//! `delta <= angular` from `q_mid` moves it by the chord
//! `2 |p| sin(delta/2) <= 2 R sin(angular/2)`, which is tighter than the
//! arc-length bound `R * angular` for large intervals. Inflating each half
//! extent by that chord bound (plus a small Q30/f64 slack) therefore produces
//! a fixed-orientation OBB at `q_mid` that contains the real rotating box at
//! every instant of the interval.
//!
//! The existing exact `SweepShape::OrientedBox` sweeps are then reused on the
//! inflated box. If the inflated sweep misses, no real contact can occur in
//! that interval, so the interval is pruned; otherwise it is bisected in time
//! order until its width is at most `tolerance_mm`. The recursion is an
//! explicit left-first stack with a probe budget: if the budget is exhausted
//! the query falls back to the root interval's earliest inflated hit at
//! `t = 0`, which is still never later than a real contact (conservative, just
//! coarser) instead of silently returning a miss. The result is a
//! **conservative** bracket: the reported `t` is at most the true first
//! contact (never late), within `tolerance_mm` of it for a clean hit, and an
//! inflated grazing pass can report `Some` where the exact shapes only pass
//! within roughly `tolerance_mm`. If start and end orientations are identical
//! the call delegates to the exact [`World::cast_oriented_box`].

use super::*;
use crate::body_math::normalize_quat;
use crate::sweep_math::SweepShape;

const TOLERANCE_FLOOR_MM: f64 = 1.0e-3;
/// Quantisation of the midpoint Q30 orientation and f64 swept SAT test margin.
const INFLATION_SLACK_MM: f64 = 1.0e-3;
/// Upper bound on swept-SAT probes per query. A query usually needs about
/// `log2(max_t / tolerance)` probes along the first hit path; grazing paths
/// that keep hitting the inflated shell are cut off here and fall back to the
/// root interval's conservative hit at `t = 0`.
const MAX_PROBES: usize = 4_096;

fn normalize_f64(mut q: [f64; 4]) -> [f64; 4] {
    let norm = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return [0.0, 0.0, 0.0, 1.0];
    }
    for value in &mut q {
        *value /= norm;
    }
    q
}

fn q30_to_f64(q: [i32; 4]) -> [f64; 4] {
    let n = normalize_quat(q.map(i128::from));
    let scale = QUAT_ONE as f64;
    normalize_f64([
        n[0] as f64 / scale,
        n[1] as f64 / scale,
        n[2] as f64 / scale,
        n[3] as f64 / scale,
    ])
}

fn f64_to_q30(q: [f64; 4]) -> [i32; 4] {
    let scale = QUAT_ONE as f64;
    normalize_quat(q.map(|value| (value * scale).round() as i128))
}

fn quat_dot(a: [f64; 4], b: [f64; 4]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

/// Shortest rotation angle between two unit quaternions, in radians.
fn quat_angle(a: [f64; 4], b: [f64; 4]) -> f64 {
    2.0 * quat_dot(a, b).abs().clamp(0.0, 1.0).acos()
}

fn slerp(a: [f64; 4], b: [f64; 4], u: f64) -> [f64; 4] {
    let mut b = b;
    let mut dot = quat_dot(a, b);
    if dot < 0.0 {
        for value in &mut b {
            *value = -*value;
        }
        dot = -dot;
    }
    let phi = dot.clamp(-1.0, 1.0).acos();
    let sin_phi = phi.sin();
    if sin_phi.abs() <= 1.0e-7 {
        let w0 = 1.0 - u;
        let w1 = u;
        return normalize_f64([
            w0 * a[0] + w1 * b[0],
            w0 * a[1] + w1 * b[1],
            w0 * a[2] + w1 * b[2],
            w0 * a[3] + w1 * b[3],
        ]);
    }
    let s0 = ((1.0 - u) * phi).sin() / sin_phi;
    let s1 = (u * phi).sin() / sin_phi;
    normalize_f64([
        s0 * a[0] + s1 * b[0],
        s0 * a[1] + s1 * b[1],
        s0 * a[2] + s1 * b[2],
        s0 * a[3] + s1 * b[3],
    ])
}

fn overlap_target(
    zone: &Zone,
    half_mm: [i64; 3],
    orientation_q30: [i32; 4],
    origin: [f64; 3],
    filter: Option<(u16, u16)>,
    exclude: Option<u64>,
) -> Option<HitTarget> {
    let shape = SweepShape::OrientedBox {
        half: half_mm.map(|half| half as f64),
        orientation_q30,
    };
    let zero = [0.0, 0.0, 0.0];
    let mut wall_hit = None;
    for wall in &zone.statics {
        if let Some((layer, mask)) = filter {
            if !wall.interacts_with(layer, mask) {
                continue;
            }
        }
        if shape.sweep_static(origin, zero, wall, 0.0).is_some() {
            wall_hit = Some(HitTarget::Static(wall.id()));
            break;
        }
    }
    for body in &zone.bodies {
        if exclude == Some(body.id) {
            continue;
        }
        if let Some((layer, mask)) = filter {
            if !interacts(body.layer, body.mask, layer, mask) {
                continue;
            }
        }
        if shape.sweep_body(origin, zero, body, 0.0).is_some() {
            return Some(HitTarget::Body(body.id));
        }
    }
    wall_hit
}

struct RotatingQuery<'a> {
    zone: &'a Zone,
    origin: [f64; 3],
    dir: [f64; 3],
    half_mm: [i64; 3],
    q0: [f64; 4],
    q1: [f64; 4],
    angle: f64,
    radius: f64,
    limit: f64,
    tolerance: f64,
    filter: Option<(u16, u16)>,
    exclude: Option<u64>,
    max_probes: usize,
}

impl RotatingQuery<'_> {
    fn inflated_half(&self, t0: f64, t1: f64) -> [f64; 3] {
        // `angular` is the maximum angle from the interval midpoint to any
        // orientation in the interval. A point at radius `R` rotates along a
        // chord `2 R sin(angular / 2)`, never farther.
        let angular = self.angle * (t1 - t0) / (2.0 * self.limit);
        let bound = 2.0 * self.radius * (0.5 * angular).sin() + INFLATION_SLACK_MM;
        self.half_mm.map(|half| half.max(0) as f64 + bound)
    }

    /// Conservative test of the whole interval `[t0, t1]` against every
    /// target, returning the earliest inflated hit for tie-breaking.
    fn probe(&self, t0: f64, t1: f64) -> Option<(HitTarget, f64)> {
        let duration = t1 - t0;
        if duration < 0.0 {
            return None;
        }
        let mid_fraction = 0.5 * (t0 + t1) / self.limit;
        let q_mid = slerp(self.q0, self.q1, mid_fraction);
        let shape = SweepShape::OrientedBox {
            half: self.inflated_half(t0, t1),
            orientation_q30: f64_to_q30(q_mid),
        };
        let origin = [
            self.origin[0] + self.dir[0] * t0,
            self.origin[1] + self.dir[1] * t0,
            self.origin[2] + self.dir[2] * t0,
        ];
        // `self.dir` is displacement per unit `t`, so sweeping over `duration`
        // units of `t` must pass `self.dir` unscaled with `limit = duration`.
        let dir = self.dir;
        let mut best: Option<(HitTarget, f64)> = None;
        let mut consider = |target: HitTarget, local_t: f64| {
            if local_t > duration {
                return;
            }
            let replace = match best {
                None => true,
                Some((HitTarget::Static(_), best_t)) => local_t <= best_t,
                Some((HitTarget::Body(_), best_t)) => local_t < best_t,
            };
            if replace {
                best = Some((target, local_t));
            }
        };
        for wall in &self.zone.statics {
            if let Some((layer, mask)) = self.filter {
                if !wall.interacts_with(layer, mask) {
                    continue;
                }
            }
            if let Some(t) = shape.sweep_static(origin, dir, wall, duration) {
                consider(HitTarget::Static(wall.id()), t);
            }
        }
        for body in &self.zone.bodies {
            if self.exclude == Some(body.id) {
                continue;
            }
            if let Some((layer, mask)) = self.filter {
                if !interacts(body.layer, body.mask, layer, mask) {
                    continue;
                }
            }
            if let Some(t) = shape.sweep_body(origin, dir, body, duration) {
                consider(HitTarget::Body(body.id), t);
            }
        }
        best
    }

    /// Left-first depth-first search over dyadic time intervals using an
    /// explicit stack. Returns the first interval narrow enough (at most
    /// `tolerance`) whose conservative probe hit, with the interval start as
    /// the reported time. If `max_probes` is exhausted, returns the root
    /// interval's hit at `t = 0` so the result stays conservative.
    fn search(&self, t0: f64, t1: f64) -> Option<(HitTarget, f64)> {
        let root = self.probe(t0, t1)?;
        let root_target = root.0;
        let mut probes = 1usize;
        // Stack items: (interval start, interval end, known probe target).
        // A `None` target means the entry still has to be probed when popped;
        // this lets only the left child be tested eagerly and avoids probing
        // right siblings that a left hit will never visit.
        let mut stack: Vec<(f64, f64, Option<HitTarget>)> = Vec::with_capacity(64);
        stack.push((t0, t1, Some(root_target)));
        while let Some((start, end, known)) = stack.pop() {
            let target = match known {
                Some(target) => target,
                None => {
                    if probes >= self.max_probes {
                        return Some((root_target, t0));
                    }
                    let Some((probe, _)) = self.probe(start, end) else {
                        continue;
                    };
                    probes += 1;
                    probe
                }
            };
            if end - start <= self.tolerance {
                return Some((target, start));
            }
            if probes >= self.max_probes {
                return Some((root_target, t0));
            }
            let mid = 0.5 * (start + end);
            let left = self.probe(start, mid);
            probes += 1;
            stack.push((mid, end, None));
            if let Some((left_target, _)) = left {
                stack.push((start, mid, Some(left_target)));
            }
        }
        None
    }
}

impl World {
    /// Conservative swept cast for a box translating along `ray` while its
    /// orientation slerps from `start_orientation_q30` at `t = 0` to
    /// `end_orientation_q30` at `t = max_t`.
    ///
    /// The rotation parameter is tied to the ray parameter: at fraction
    /// `u = t / max_t` the orientation is the shortest-path quaternion slerp.
    /// `t` is in the ray direction's units (millimetres for a unit direction)
    /// and `tolerance_mm` (> 0; values below `0.001` are clamped) is the time
    /// subdivision bound. The returned `t` is conservative: it is never later
    /// than the first real contact and lies within `tolerance_mm` of it for a
    /// clean hit; because the bounding box is inflated, a grazing pass within
    /// roughly `tolerance_mm` of a target can report a conservative hit. When
    /// the two orientations are identical the call is exact and delegates to
    /// [`World::cast_oriented_box`]. Negative half extents, a zero direction,
    /// negative or non-finite `max_t`, or a non-positive/non-finite tolerance
    /// return `None`; touching at `t = 0` reports `0` (ties go to the body).
    #[allow(clippy::too_many_arguments)]
    pub fn cast_rotating_box(
        &self,
        zone: u64,
        half_mm: [i64; 3],
        start_orientation_q30: [i32; 4],
        end_orientation_q30: [i32; 4],
        ray: &Ray,
        max_t: f32,
        tolerance_mm: f32,
    ) -> Option<RayHit> {
        self.cast_rotating_box_inner(
            zone,
            half_mm,
            start_orientation_q30,
            end_orientation_q30,
            ray,
            max_t,
            tolerance_mm,
            None,
        )
    }

    /// [`World::cast_rotating_box`] on `layer` that reacts to `mask`.
    #[allow(clippy::too_many_arguments)]
    pub fn cast_rotating_box_filtered(
        &self,
        zone: u64,
        half_mm: [i64; 3],
        start_orientation_q30: [i32; 4],
        end_orientation_q30: [i32; 4],
        ray: &Ray,
        max_t: f32,
        tolerance_mm: f32,
        layer: u16,
        mask: u16,
    ) -> Option<RayHit> {
        self.cast_rotating_box_inner(
            zone,
            half_mm,
            start_orientation_q30,
            end_orientation_q30,
            ray,
            max_t,
            tolerance_mm,
            Some((layer, mask)),
        )
    }

    /// Conservative swept cast of a box body's own collider over the next
    /// `dt_ns` of its current linear and angular velocity.
    ///
    /// The body's collider is swept from its current centre/orientation to the
    /// centre shifted by `velocity_mm_s · dt` and the orientation advanced by
    /// `angular_velocity_mrad_s · dt` (the same integer orientation
    /// integrator used by [`World::tick`]). The body itself is excluded; every
    /// other body and static box is a target. `t` in the returned [`RayHit`]
    /// is the fraction of the tick in `[0, 1]` at which the conservative first
    /// contact lies, and `tolerance_fraction` (> 0; values below `0.001` are
    /// clamped) bounds the time subdivision. This is a pure deterministic CCD
    /// query: it does not advance or mutate the world. Missing zone/body or a
    /// non-box body returns `None`; touching at the start reports `0`.
    pub fn cast_body_motion(
        &self,
        zone: u64,
        body_id: u64,
        dt_ns: u64,
        tolerance_fraction: f32,
    ) -> Option<RayHit> {
        let zone_ref = self.zone(zone)?;
        let body = *zone_ref.body(body_id)?;
        if !matches!(body.shape, Shape::Box) {
            return None;
        }
        let dt = dt_ns as f64 / 1_000_000_000.0;
        let travel = [
            body.velocity_mm_s[0] as f64 * dt,
            body.velocity_mm_s[1] as f64 * dt,
            body.velocity_mm_s[2] as f64 * dt,
        ];
        let end_q30 =
            integrate_orientation(body.orientation_q30, body.angular_velocity_mrad_s, dt_ns);
        self.cast_rotating_box_f64(
            zone,
            body.half_mm,
            body.orientation_q30,
            end_q30,
            [
                body.center_mm[0] as f64,
                body.center_mm[1] as f64,
                body.center_mm[2] as f64,
            ],
            travel,
            1.0,
            tolerance_fraction as f64,
            None,
            Some(body_id),
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn cast_rotating_box_inner(
        &self,
        zone: u64,
        half_mm: [i64; 3],
        start_orientation_q30: [i32; 4],
        end_orientation_q30: [i32; 4],
        ray: &Ray,
        max_t: f32,
        tolerance_mm: f32,
        filter: Option<(u16, u16)>,
    ) -> Option<RayHit> {
        if !max_t.is_finite()
            || max_t < 0.0
            || !tolerance_mm.is_finite()
            || tolerance_mm <= 0.0
            || ray.dir == [0.0, 0.0, 0.0]
        {
            return None;
        }
        let origin = [
            ray.origin[0] as f64,
            ray.origin[1] as f64,
            ray.origin[2] as f64,
        ];
        let dir = [ray.dir[0] as f64, ray.dir[1] as f64, ray.dir[2] as f64];
        self.cast_rotating_box_f64(
            zone,
            half_mm,
            start_orientation_q30,
            end_orientation_q30,
            origin,
            dir,
            max_t as f64,
            tolerance_mm as f64,
            filter,
            None,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn cast_rotating_box_f64(
        &self,
        zone: u64,
        half_mm: [i64; 3],
        start_orientation_q30: [i32; 4],
        end_orientation_q30: [i32; 4],
        origin: [f64; 3],
        dir: [f64; 3],
        limit: f64,
        tolerance: f64,
        filter: Option<(u16, u16)>,
        exclude: Option<u64>,
        allow_zero_dir: bool,
    ) -> Option<RayHit> {
        let zone_ref = self.zone(zone)?;
        if half_mm.iter().any(|half| *half < 0)
            || !limit.is_finite()
            || limit < 0.0
            || !tolerance.is_finite()
            || tolerance <= 0.0
            || (!allow_zero_dir && dir == [0.0, 0.0, 0.0])
        {
            return None;
        }
        let start_q30 = normalize_quat(start_orientation_q30.map(i128::from));
        let end_q30 = normalize_quat(end_orientation_q30.map(i128::from));
        if limit == 0.0 {
            let target = overlap_target(zone_ref, half_mm, start_q30, origin, filter, exclude)?;
            return Some(RayHit {
                zone,
                target,
                t: 0.0,
            });
        }
        if start_q30 == end_q30 && exclude.is_none() && !allow_zero_dir {
            let ray = Ray {
                origin: [
                    origin[0].round() as i64,
                    origin[1].round() as i64,
                    origin[2].round() as i64,
                ],
                dir: [dir[0] as f32, dir[1] as f32, dir[2] as f32],
            };
            return match filter {
                None => self.cast_oriented_box(zone, half_mm, start_q30, &ray, limit as f32),
                Some((layer, mask)) => self.cast_oriented_box_filtered(
                    zone,
                    half_mm,
                    start_q30,
                    &ray,
                    limit as f32,
                    layer,
                    mask,
                ),
            };
        }
        let q0 = q30_to_f64(start_q30);
        let q1 = q30_to_f64(end_q30);
        let radius = (half_mm
            .iter()
            .map(|half| {
                let value = *half as f64;
                value * value
            })
            .sum::<f64>())
        .sqrt();
        let query = RotatingQuery {
            zone: zone_ref,
            origin,
            dir,
            half_mm,
            q0,
            q1,
            angle: quat_angle(q0, q1),
            radius,
            limit,
            tolerance: tolerance.max(TOLERANCE_FLOOR_MM),
            filter,
            exclude,
            max_probes: MAX_PROBES,
        };
        let (target, t) = query.search(0.0, limit)?;
        Some(RayHit {
            zone,
            target,
            t: t as f32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_budget_exhaustion_falls_back_to_a_conservative_root_hit() {
        let mut world = World::new(2_000);
        let wall = world.add_static(1, Aabb::new([-80, -1_000, -1_000], [20, 1_000, 1_000]));
        let zone = world.zone(1).expect("zone");
        let start = normalize_quat([0, 0, 0, QUAT_ONE as i128]);
        let end = normalize_quat([
            0,
            0,
            (std::f64::consts::FRAC_PI_4.sin() * QUAT_ONE as f64).round() as i128,
            (std::f64::consts::FRAC_PI_4.cos() * QUAT_ONE as f64).round() as i128,
        ]);
        let q0 = q30_to_f64(start);
        let q1 = q30_to_f64(end);
        let half = [200, 100, 100];
        let radius = (half.iter().map(|h| (*h as f64).powi(2)).sum::<f64>()).sqrt();
        let query = RotatingQuery {
            zone,
            origin: [-300.0, 0.0, 0.0],
            dir: [0.001, 0.0, 0.0],
            half_mm: half,
            q0,
            q1,
            angle: quat_angle(q0, q1),
            radius,
            limit: 1_000.0,
            tolerance: 0.05,
            filter: None,
            exclude: None,
            max_probes: 1,
        };
        let (target, t) = query.search(0.0, 1_000.0).expect("conservative fallback");
        assert_eq!(t, 0.0);
        assert_eq!(target, HitTarget::Static(wall));
    }
}
