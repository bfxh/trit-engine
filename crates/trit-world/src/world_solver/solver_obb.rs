//! `World`: integer OBB contact resolution after the swept axis-aligned step.
//!
//! `trit-sim` resolves motion on axis-aligned envelopes. A rotated box whose
//! oriented corner actually clears an obstacle is stopped early by that
//! envelope, and a rotated box overlapping another box or a static wall after
//! the sweep needs the real separating axis. This pass visits rotated boxes
//! (always paired with static boxes, and with other dynamic boxes when either
//! is rotated), takes the integer SAT contact from [`crate::obb`], corrects
//! the overlap along the normal by inverse-mass weights, builds one constraint
//! row per contact with the point effective mass (linear + lever-arm angular
//! term), and solves the rows iteratively with Coulomb friction on two tangent
//! directions. Face contacts carry up to four clipped contact points, so a
//! resting face gets a stable multi-point support polygon instead of one
//! corner; edge contacts carry up to two points along the overlapping edge
//! span. The friction cone combines the
//! two surfaces with `isqrt(fa · fb)` (a static wall uses the default 500‰),
//! matching the `sqrt(fa · fb)` rule of `trit-physics`. Accumulated impulses
//! warm-start the next tick's matching contact points. Upright box pairs are
//! untouched: the AABB solver already solved them.

use std::collections::BTreeMap;

use super::*;
use crate::joints::{isqrt, point_axis_inv_scaled, tangent_basis_q30};
use crate::obb::{
    axes_millionths, body_body_manifold, body_static_manifold, is_rotated, rotated_extents_mm,
    ObbManifold, OBB_CONTACT_SKIN_MM,
};

const MILLION: i128 = 1_000_000;
const Q30: i128 = 1 << 30;
/// Scalar impulse fixed-point scale (`kg·mm/s × 1000`).
const OBB_IMPULSE_SCALE: i128 = 1_000;
/// Sequential-impulse velocity iterations per OBB contact.
const OBB_VELOCITY_ITERATIONS: usize = 16;
/// Warm-start cache reuse threshold: cached normal must stay within ~18° of
/// the current contact normal (`dot >= 0.95` for unit vectors).
const OBB_WARM_NORMAL_COS_PERCENT: i128 = 95;
/// Maximum world-space distance (mm) for reusing a cached contact point.
const OBB_WARM_POINT_MATCH_MM: i128 = 20;

/// One cached contact point inside an OBB pair's warm-start manifold.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ObbWarmContact {
    point_mm: [i64; 3],
    jn_scaled: i128,
    impulse_scaled: [i128; 3],
}

/// Warm-start impulses cached from the previous tick for one OBB pair
/// (up to four face-clipped points). Runtime solver state only; the fixed
/// array keeps the per-tick solver path allocation-free.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ObbWarmManifold {
    normal_millionths: [i128; 3],
    points: [ObbWarmContact; 4],
    point_count: usize,
}

impl ObbWarmManifold {
    fn points(&self) -> &[ObbWarmContact] {
        &self.points[..self.point_count.min(4)]
    }

    fn push(&mut self, contact: ObbWarmContact) {
        if self.point_count < 4 {
            self.points[self.point_count] = contact;
            self.point_count += 1;
        }
    }
}

struct ObbConstraint {
    key: (u64, u64, u64),
    point_mm: [i64; 3],
    a: Option<usize>,
    b: usize,
    normal: [i128; 3],
    tangents: [[i128; 3]; 2],
    radius_a: Option<[i128; 3]>,
    radius_b: [i128; 3],
    k_n: i128,
    k_t: [i128; 2],
    friction_permille: i128,
    jn: i128,
    jt: [i128; 2],
    warm_impulse: [i128; 3],
}

fn dot3(a: [i128; 3], b: [i128; 3]) -> i128 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [i128; 3], b: [i128; 3]) -> [i128; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn scale_vec(v: [i128; 3], scalar: i128, divisor: i128) -> [i128; 3] {
    [
        v[0] * scalar / divisor,
        v[1] * scalar / divisor,
        v[2] * scalar / divisor,
    ]
}

fn millionths_to_q30(v: [i128; 3]) -> [i128; 3] {
    v.map(|component| component * Q30 / MILLION)
}

fn q30_to_millionths(v: [i128; 3]) -> [i128; 3] {
    v.map(|component| component * MILLION / Q30)
}

/// Move `mm` millimetres along a unit vector in millionths, component-wise
/// rounded towards zero; a positive move never collapses to zero on a unit
/// axis (the dominant component gets at least one millimetre).
fn shift_along(normal_millionths: [i128; 3], mm: i128) -> [i64; 3] {
    if mm == 0 {
        return [0; 3];
    }
    let mut shift = [
        (normal_millionths[0] * mm / MILLION) as i64,
        (normal_millionths[1] * mm / MILLION) as i64,
        (normal_millionths[2] * mm / MILLION) as i64,
    ];
    if shift == [0; 3] {
        let mut dominant = 0usize;
        for axis in 1..3 {
            if normal_millionths[axis].abs() > normal_millionths[dominant].abs() {
                dominant = axis;
            }
        }
        shift[dominant] = (if normal_millionths[dominant] < 0 {
            -mm
        } else {
            mm
        }) as i64;
    }
    shift
}

fn add_shift(center: [i64; 3], shift: [i64; 3]) -> [i64; 3] {
    [
        center[0].saturating_add(shift[0]),
        center[1].saturating_add(shift[1]),
        center[2].saturating_add(shift[2]),
    ]
}

fn sub_shift(center: [i64; 3], shift: [i64; 3]) -> [i64; 3] {
    [
        center[0].saturating_sub(shift[0]),
        center[1].saturating_sub(shift[1]),
        center[2].saturating_sub(shift[2]),
    ]
}

fn radius_from(center: [i64; 3], point: [i64; 3]) -> [i128; 3] {
    [
        point[0] as i128 - center[0] as i128,
        point[1] as i128 - center[1] as i128,
        point[2] as i128 - center[2] as i128,
    ]
}

fn contact_velocity(body: &Body, radius_mm: [i128; 3]) -> [i128; 3] {
    let omega = body.angular_velocity_mrad_s.map(i128::from);
    // omega (mrad/s) x r (mm) / 1000 = mm/s.
    [
        body.velocity_mm_s[0] as i128 + (omega[1] * radius_mm[2] - omega[2] * radius_mm[1]) / 1_000,
        body.velocity_mm_s[1] as i128 + (omega[2] * radius_mm[0] - omega[0] * radius_mm[2]) / 1_000,
        body.velocity_mm_s[2] as i128 + (omega[0] * radius_mm[1] - omega[1] * radius_mm[0]) / 1_000,
    ]
}

fn overlaps_aabb(center_a: [i64; 3], ext_a: [i64; 3], center_b: [i64; 3], ext_b: [i64; 3]) -> bool {
    (0..3).all(|axis| {
        let reach = ext_a[axis] as i128 + ext_b[axis] as i128;
        (center_b[axis] as i128 - center_a[axis] as i128).abs() <= reach
    })
}

fn overlaps_static(center: [i64; 3], ext: [i64; 3], wall: &StaticBox) -> bool {
    let aabb = wall.aabb();
    (0..3).all(|axis| {
        center[axis] as i128 + ext[axis] as i128 >= aabb.min[axis] as i128
            && center[axis] as i128 - ext[axis] as i128 <= aabb.max[axis] as i128
    })
}

/// Applies a scaled world impulse at `radius` to one body (`sign = +1` pushes,
/// `-1` pulls). Returns true when a nonzero impulse reached the body.
fn apply_body_impulse(
    body: &mut Body,
    radius: [i128; 3],
    impulse_scaled: [i128; 3],
    sign: i128,
) -> bool {
    if body.mass == 0 || impulse_scaled == [0; 3] {
        return false;
    }
    let mass = i128::from(body.mass);
    for axis in 0..3 {
        let delta = sign * impulse_scaled[axis] / (OBB_IMPULSE_SCALE * mass);
        body.velocity_mm_s[axis] = (i128::from(body.velocity_mm_s[axis]) + delta) as i64;
    }
    let mut torque_scaled = cross3(radius, impulse_scaled);
    if sign < 0 {
        torque_scaled = [-torque_scaled[0], -torque_scaled[1], -torque_scaled[2]];
    }
    if torque_scaled != [0; 3] {
        let delta = angular_delta_mrad_scaled(body, torque_scaled, OBB_IMPULSE_SCALE);
        let omega = [
            i128::from(body.angular_velocity_mrad_s[0]) + delta[0],
            i128::from(body.angular_velocity_mrad_s[1]) + delta[1],
            i128::from(body.angular_velocity_mrad_s[2]) + delta[2],
        ];
        body.angular_velocity_mrad_s = clamp_spin(omega);
    }
    true
}

fn build_constraint(
    key: (u64, u64, u64),
    static_body: Option<(usize, &Body)>,
    dynamic_body: (usize, &Body),
    point_mm: [i64; 3],
    normal_millionths: [i64; 3],
    wall_friction_permille: u16,
    warm: Option<&ObbWarmContact>,
) -> Option<ObbConstraint> {
    let normal = normal_millionths.map(i128::from);
    if normal == [0; 3] {
        return None;
    }
    let normal_q30 = millionths_to_q30(normal);
    let tangents_q30 = tangent_basis_q30(normal_q30);
    let tangents = tangents_q30.map(q30_to_millionths);

    let radius_b = radius_from(dynamic_body.1.center_mm, point_mm);
    let radius_a = static_body.map(|(_, body)| radius_from(body.center_mm, point_mm));

    let mut k_n = point_axis_inv_scaled(dynamic_body.1, radius_b, normal_q30);
    let mut k_t = [
        point_axis_inv_scaled(dynamic_body.1, radius_b, tangents_q30[0]),
        point_axis_inv_scaled(dynamic_body.1, radius_b, tangents_q30[1]),
    ];
    if let Some((_, a)) = static_body {
        let arm_a = radius_a.expect("static arm is computed for the same body");
        k_n += point_axis_inv_scaled(a, arm_a, normal_q30);
        for tangent in 0..2 {
            k_t[tangent] += point_axis_inv_scaled(a, arm_a, tangents_q30[tangent]);
        }
    }
    if k_n <= 0 {
        return None;
    }

    let friction_permille = match &static_body {
        Some((_, a_body)) => i128::from(combine_friction_permille(
            a_body.friction_permille,
            dynamic_body.1.friction_permille,
        )),
        None => i128::from(combine_friction_permille(
            dynamic_body.1.friction_permille,
            wall_friction_permille,
        )),
    };
    let mut constraint = ObbConstraint {
        key,
        point_mm,
        a: static_body.map(|(index, _)| index),
        b: dynamic_body.0,
        normal,
        tangents,
        radius_a,
        radius_b,
        k_n,
        k_t,
        friction_permille,
        jn: 0,
        jt: [0; 2],
        warm_impulse: [0; 3],
    };

    if let Some(cached) = warm {
        let jn = cached.jn_scaled.max(0);
        let normal_part = scale_vec(normal, jn, MILLION);
        let mut tangent_part = [
            cached.impulse_scaled[0] - normal_part[0],
            cached.impulse_scaled[1] - normal_part[1],
            cached.impulse_scaled[2] - normal_part[2],
        ];
        let max_tangent = constraint.friction_permille * jn / 1_000;
        let len = isqrt(dot3(tangent_part, tangent_part));
        if len > max_tangent && len > 0 {
            tangent_part = scale_vec(tangent_part, max_tangent, len);
        }
        let jt0 = dot3(tangent_part, tangents[0]) / MILLION;
        let jt1 = dot3(tangent_part, tangents[1]) / MILLION;
        constraint.jn = jn;
        constraint.jt = [jt0, jt1];
        let warm = [
            normal_part[0] + tangents[0][0] * jt0 / MILLION + tangents[1][0] * jt1 / MILLION,
            normal_part[1] + tangents[0][1] * jt0 / MILLION + tangents[1][1] * jt1 / MILLION,
            normal_part[2] + tangents[0][2] * jt0 / MILLION + tangents[1][2] * jt1 / MILLION,
        ];
        if jn > 0 || jt0 != 0 || jt1 != 0 {
            constraint.warm_impulse = warm;
        }
    }
    Some(constraint)
}

fn relative_contact_velocity(bodies: &[Body], constraint: &ObbConstraint) -> [i128; 3] {
    let vb = contact_velocity(&bodies[constraint.b], constraint.radius_b);
    match constraint.a {
        Some(index) => {
            let va = contact_velocity(
                &bodies[index],
                constraint
                    .radius_a
                    .expect("dynamic A arm matches body index"),
            );
            [vb[0] - va[0], vb[1] - va[1], vb[2] - va[2]]
        }
        None => vb,
    }
}

fn apply_constraint_impulse(
    constraint: &ObbConstraint,
    impulse_scaled: [i128; 3],
    bodies: &mut [Body],
    changed: &mut [bool],
) {
    if impulse_scaled == [0; 3] {
        return;
    }
    if let Some(index) = constraint.a {
        let radius = constraint
            .radius_a
            .expect("dynamic A arm matches body index");
        if apply_body_impulse(&mut bodies[index], radius, impulse_scaled, -1) {
            changed[index] = true;
        }
    }
    if apply_body_impulse(
        &mut bodies[constraint.b],
        constraint.radius_b,
        impulse_scaled,
        1,
    ) {
        changed[constraint.b] = true;
    }
}

/// Pick the nearest unused cached contact point for `point_mm` when the
/// cached normal is still aligned with the current normal.
fn matching_warm_point(
    cached: Option<&ObbWarmManifold>,
    normal: [i128; 3],
    point_mm: [i64; 3],
    used: &[bool; 4],
) -> Option<(usize, ObbWarmContact)> {
    let cached = cached?;
    let alignment = MILLION * MILLION * OBB_WARM_NORMAL_COS_PERCENT / 100;
    if dot3(cached.normal_millionths, normal) < alignment {
        return None;
    }
    let max_sq = OBB_WARM_POINT_MATCH_MM * OBB_WARM_POINT_MATCH_MM;
    let mut best: Option<(i128, usize, ObbWarmContact)> = None;
    for (slot, candidate) in cached.points().iter().enumerate() {
        if used.get(slot).copied().unwrap_or(false) {
            continue;
        }
        let dx = point_mm[0] as i128 - candidate.point_mm[0] as i128;
        let dy = point_mm[1] as i128 - candidate.point_mm[1] as i128;
        let dz = point_mm[2] as i128 - candidate.point_mm[2] as i128;
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if dist_sq > max_sq {
            continue;
        }
        if best.is_none_or(|(best_sq, _, _)| dist_sq < best_sq) {
            best = Some((dist_sq, slot, *candidate));
        }
    }
    best.map(|(_, slot, contact)| (slot, contact))
}

/// Position-project one manifold once, then build one scaled constraint row
/// per contact point (matching cached points to warm-start each row).
#[allow(clippy::too_many_arguments)]
fn project_and_add_manifold(
    key: (u64, u64, u64),
    static_body: Option<(usize, &mut Body)>,
    dynamic_body: (usize, &mut Body),
    force_pair_split: bool,
    wall_friction_permille: u16,
    mut manifold: ObbManifold,
    warm: Option<&ObbWarmManifold>,
    constraints: &mut Vec<ObbConstraint>,
    dirty: &mut [bool],
) {
    let normal = manifold.normal_millionths.map(i128::from);
    let depth = i128::from(manifold.depth_mm);
    let point_count = manifold.point_count.min(4);
    match static_body {
        None => {
            let (body_index, body) = dynamic_body;
            if manifold.depth_mm > 0 {
                let shift = shift_along(normal, depth);
                body.center_mm = add_shift(body.center_mm, shift);
                for point in manifold.points.iter_mut().take(point_count) {
                    *point = add_shift(*point, shift);
                }
                dirty[body_index] = true;
            }
            let mut used = [false; 4];
            for point_mm in manifold.points[..point_count].iter().copied() {
                let cached = matching_warm_point(warm, normal, point_mm, &used);
                let warm_point = if let Some((slot, contact)) = cached {
                    if slot < 4 {
                        used[slot] = true;
                    }
                    Some(contact)
                } else {
                    None
                };
                if let Some(constraint) = build_constraint(
                    key,
                    None,
                    (body_index, body),
                    point_mm,
                    manifold.normal_millionths,
                    wall_friction_permille,
                    warm_point.as_ref(),
                ) {
                    constraints.push(constraint);
                }
            }
        }
        Some((a_index, a_body)) => {
            let (b_index, b_body) = dynamic_body;
            let mass_a = a_body.mass as i128;
            let mass_b = b_body.mass as i128;
            if force_pair_split && manifold.depth_mm > 0 && mass_a > 0 && mass_b > 0 {
                let inv_a = MILLION / mass_a;
                let inv_b = MILLION / mass_b;
                let some = inv_a + inv_b;
                if some > 0 {
                    let shift_a = depth * inv_a / some;
                    let shift_b = depth - shift_a;
                    a_body.center_mm = sub_shift(a_body.center_mm, shift_along(normal, shift_a));
                    b_body.center_mm = add_shift(b_body.center_mm, shift_along(normal, shift_b));
                    let interface_shift = shift_along(normal, (shift_b - shift_a) / 2);
                    for point in manifold.points.iter_mut().take(point_count) {
                        *point = add_shift(*point, interface_shift);
                    }
                    dirty[a_index] = true;
                    dirty[b_index] = true;
                }
            }
            let mut used = [false; 4];
            for point_mm in manifold.points[..point_count].iter().copied() {
                let cached = matching_warm_point(warm, normal, point_mm, &used);
                let warm_point = if let Some((slot, contact)) = cached {
                    if slot < 4 {
                        used[slot] = true;
                    }
                    Some(contact)
                } else {
                    None
                };
                if let Some(constraint) = build_constraint(
                    key,
                    Some((a_index, &*a_body)),
                    (b_index, &*b_body),
                    point_mm,
                    manifold.normal_millionths,
                    wall_friction_permille,
                    warm_point.as_ref(),
                ) {
                    constraints.push(constraint);
                }
            }
        }
    }
}

impl World {
    /// Resolve oriented-box overlaps left after the swept step.
    ///
    /// Runs after the AABB step and joint projection; each zone is visited in
    /// body-table order, contacts are collected after their overlap is
    /// position-projected, and the resulting rows are solved with four
    /// sequential-impulse iterations (point effective mass, two-axis Coulomb
    /// friction) warm-started from the previous tick's matching contacts.
    /// Only rotated boxes take part in body/body pairs; rotated boxes always
    /// test statics.
    pub(super) fn resolve_obb_contacts(&mut self) {
        struct Update {
            zone: u64,
            id: u64,
            moved: bool,
            center: [i64; 3],
            velocity: [i64; 3],
            omega: [i64; 3],
        }
        let prev_warm = std::mem::take(&mut self.obb_warm);
        let mut next_warm: BTreeMap<(u64, u64, u64), ObbWarmManifold> = BTreeMap::new();
        let mut updates: Vec<Update> = Vec::new();
        for zone in &self.zones {
            let mut local = zone.bodies.clone();
            let mut dirty = vec![false; local.len()];
            let mut changed = vec![false; local.len()];
            let mut constraints: Vec<ObbConstraint> = Vec::new();
            // Rotated dynamic boxes against static boxes.
            for (index, body_slot) in local.iter_mut().enumerate() {
                let body = *body_slot;
                if body.mass == 0
                    || self.is_sleeping(zone.id, body.id)
                    || !matches!(body.shape, Shape::Box)
                    || !is_rotated(body.orientation_q30)
                {
                    continue;
                }
                let axes = axes_millionths(body.orientation_q30);
                let extents = rotated_extents_mm(body.half_mm, &axes)
                    .map(|e| e.saturating_add(OBB_CONTACT_SKIN_MM));
                for wall in &zone.statics {
                    if !matches!(wall.shape(), Shape::Box)
                        || !interacts(body.layer, body.mask, wall.layer(), wall.mask())
                        || !overlaps_static(body.center_mm, extents, wall)
                    {
                        continue;
                    }
                    if let Some(manifold) = body_static_manifold(&*body_slot, wall) {
                        let key = (zone.id, 0, body.id);
                        let wall_friction = self.static_friction_value(wall.id());
                        project_and_add_manifold(
                            key,
                            None,
                            (index, &mut *body_slot),
                            false,
                            wall_friction,
                            manifold,
                            prev_warm.get(&key),
                            &mut constraints,
                            &mut dirty,
                        );
                    }
                }
            }
            // Rotated dynamic boxes against other dynamic boxes (either side
            // rotated); iterate in ascending index order so it is deterministic.
            for i in 0..local.len() {
                if local[i].mass == 0 || !matches!(local[i].shape, Shape::Box) {
                    continue;
                }
                for j in (i + 1)..local.len() {
                    if local[j].mass == 0
                        || self.is_sleeping(zone.id, local[j].id)
                        || !matches!(local[j].shape, Shape::Box)
                    {
                        continue;
                    }
                    if self.is_sleeping(zone.id, local[i].id) {
                        continue;
                    }
                    if !is_rotated(local[i].orientation_q30)
                        && !is_rotated(local[j].orientation_q30)
                    {
                        continue;
                    }
                    if !interacts(local[i].layer, local[i].mask, local[j].layer, local[j].mask) {
                        continue;
                    }
                    if self.joint_blocks_pair(zone.id, local[i].id, local[j].id) {
                        continue;
                    }
                    let axes_a = axes_millionths(local[i].orientation_q30);
                    let ext_a = rotated_extents_mm(local[i].half_mm, &axes_a)
                        .map(|e| e.saturating_add(OBB_CONTACT_SKIN_MM));
                    let axes_b = axes_millionths(local[j].orientation_q30);
                    let ext_b = rotated_extents_mm(local[j].half_mm, &axes_b)
                        .map(|e| e.saturating_add(OBB_CONTACT_SKIN_MM));
                    if !overlaps_aabb(local[i].center_mm, ext_a, local[j].center_mm, ext_b) {
                        continue;
                    }
                    if let Some(manifold) = body_body_manifold(&local[i], &local[j]) {
                        let id_a = local[i].id;
                        let id_b = local[j].id;
                        let key = (zone.id, id_a.min(id_b), id_a.max(id_b));
                        let (left, right) = local.split_at_mut(j);
                        project_and_add_manifold(
                            key,
                            Some((i, &mut left[i])),
                            (j, &mut right[0]),
                            true,
                            DEFAULT_BODY_FRICTION_PERMILLE,
                            manifold,
                            prev_warm.get(&key),
                            &mut constraints,
                            &mut dirty,
                        );
                    }
                }
            }

            // Warm start and iterate the zone's accumulated contact rows.
            for constraint in &constraints {
                if constraint.warm_impulse != [0; 3] {
                    apply_constraint_impulse(
                        constraint,
                        constraint.warm_impulse,
                        &mut local,
                        &mut changed,
                    );
                }
            }
            for _ in 0..OBB_VELOCITY_ITERATIONS {
                for constraint in &mut constraints {
                    if constraint.k_n > 0 {
                        let relative = relative_contact_velocity(&local, constraint);
                        let vn = dot3(relative, constraint.normal) / MILLION;
                        let delta = -vn * OBB_IMPULSE_SCALE * Q30 / constraint.k_n;
                        let new_jn = (constraint.jn + delta).max(0);
                        let applied = new_jn - constraint.jn;
                        if applied != 0 {
                            constraint.jn = new_jn;
                            let impulse = scale_vec(constraint.normal, applied, MILLION);
                            apply_constraint_impulse(constraint, impulse, &mut local, &mut changed);
                        }
                    }
                    for tangent in 0..2 {
                        let k_t = constraint.k_t[tangent];
                        if k_t <= 0 {
                            continue;
                        }
                        let relative = relative_contact_velocity(&local, constraint);
                        let vt = dot3(relative, constraint.tangents[tangent]) / MILLION;
                        let delta = -vt * OBB_IMPULSE_SCALE * Q30 / k_t;
                        let old = constraint.jt[tangent];
                        let new = old + delta;
                        let applied = new - old;
                        if applied != 0 {
                            constraint.jt[tangent] = new;
                            let impulse = scale_vec(constraint.tangents[tangent], applied, MILLION);
                            apply_constraint_impulse(constraint, impulse, &mut local, &mut changed);
                        }
                    }
                    // Clamp the accumulated tangent impulse to the Coulomb cone.
                    let max_tangent = constraint.friction_permille * constraint.jn / 1_000;
                    let len_sq =
                        constraint.jt[0] * constraint.jt[0] + constraint.jt[1] * constraint.jt[1];
                    if len_sq > max_tangent * max_tangent {
                        let len = isqrt(len_sq);
                        let new_jt0 = if len > 0 {
                            constraint.jt[0] * max_tangent / len
                        } else {
                            0
                        };
                        let new_jt1 = if len > 0 {
                            constraint.jt[1] * max_tangent / len
                        } else {
                            0
                        };
                        let delta0 = new_jt0 - constraint.jt[0];
                        let delta1 = new_jt1 - constraint.jt[1];
                        constraint.jt = [new_jt0, new_jt1];
                        if delta0 != 0 || delta1 != 0 {
                            let mut impulse = scale_vec(constraint.tangents[0], delta0, MILLION);
                            let second = scale_vec(constraint.tangents[1], delta1, MILLION);
                            for axis in 0..3 {
                                impulse[axis] += second[axis];
                            }
                            apply_constraint_impulse(constraint, impulse, &mut local, &mut changed);
                        }
                    }
                }
            }
            // Persist every active row, including a separating or resting row
            // whose solved normal impulse is zero, so the pair and its contact
            // points stay matched across ticks instead of dropping the cache as
            // soon as one tick needs no push.
            for constraint in &constraints {
                let normal_part = scale_vec(constraint.normal, constraint.jn, MILLION);
                let t0_part = scale_vec(constraint.tangents[0], constraint.jt[0], MILLION);
                let t1_part = scale_vec(constraint.tangents[1], constraint.jt[1], MILLION);
                let impulse_scaled = [
                    normal_part[0] + t0_part[0] + t1_part[0],
                    normal_part[1] + t0_part[1] + t1_part[1],
                    normal_part[2] + t0_part[2] + t1_part[2],
                ];
                let entry = next_warm
                    .entry(constraint.key)
                    .or_insert_with(|| ObbWarmManifold {
                        normal_millionths: constraint.normal,
                        ..Default::default()
                    });
                entry.push(ObbWarmContact {
                    point_mm: constraint.point_mm,
                    jn_scaled: constraint.jn,
                    impulse_scaled,
                });
            }

            for (index, body) in local.iter().enumerate() {
                if dirty[index] || changed[index] {
                    updates.push(Update {
                        zone: zone.id,
                        id: body.id,
                        moved: dirty[index],
                        center: body.center_mm,
                        velocity: body.velocity_mm_s,
                        omega: body.angular_velocity_mrad_s,
                    });
                }
            }
        }
        self.obb_warm = next_warm;
        for update in updates {
            if update.moved {
                self.teleport_body(update.zone, update.id, update.center);
            }
            if let Some(zone) = self.zones.iter_mut().find(|zone| zone.id == update.zone) {
                if let Some(body) = zone.bodies.iter_mut().find(|body| body.id == update.id) {
                    body.velocity_mm_s = update.velocity;
                    body.angular_velocity_mrad_s = update.omega;
                }
            }
            self.sim
                .space_mut(update.zone)
                .set_velocity(update.id, update.velocity);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Aabb, QUAT_ONE};

    fn turn_z_45() -> [i32; 4] {
        let scale = QUAT_ONE as f64;
        let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
        let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;
        [0, 0, s, c]
    }

    fn turn_y_45() -> [i32; 4] {
        let scale = QUAT_ONE as f64;
        let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
        let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;
        [0, s, 0, c]
    }

    #[test]
    fn obb_warm_cache_persists_on_flat_resting_box() {
        let mut world = World::new(2_000);
        world.add_static(1, Aabb::new([-4_000, -500, -4_000], [4_000, 0, 4_000]));
        let id = world.spawn(1, Aabb::cube([0, 100, 0], 100), [0, 0, 0], 1);
        assert!(world.set_body_half_keep_feet(1, id, [200, 100, 100]));
        assert!(world.set_body_orientation_q30(1, id, turn_y_45()));
        assert!(world.teleport_body(1, id, [0, 100, 0]));
        for _ in 0..4 {
            world.tick(16_666_666);
            assert_eq!(world.obb_warm.len(), 1);
            assert_eq!(world.obb_warm.values().next().unwrap().point_count, 4);
            let body = world.zones[0].bodies.iter().find(|b| b.id == id).unwrap();
            assert_eq!(body.center_mm, [0, 100, 0]);
            assert_eq!(body.velocity_mm_s, [0, 0, 0]);
            assert_eq!(body.angular_velocity_mrad_s, [0, 0, 0]);
        }
    }

    #[test]
    fn obb_warm_cache_is_populated_reused_and_pruned() {
        let mut world = World::new(2_000);
        world.add_static(1, Aabb::new([-4_000, -500, -4_000], [4_000, 0, 4_000]));
        let id = world.spawn(1, Aabb::cube([0, 150, 0], 100), [0, -400, 0], 1);
        assert!(world.set_body_half_keep_feet(1, id, [200, 100, 100]));
        assert!(world.set_body_orientation_q30(1, id, turn_z_45()));
        assert!(world.teleport_body(1, id, [0, 150, 0]));
        world.tick(16_666_666);
        assert_eq!(world.obb_warm.len(), 1);
        let first = world.obb_warm.values().next().unwrap();
        assert_eq!(first.point_count, 2);
        assert_eq!(first.points().len(), 2);
        assert!(first.points().iter().any(|point| point.jn_scaled > 0));
        assert!(first
            .points()
            .iter()
            .any(|point| point.impulse_scaled != [0; 3]));

        // The rounded projection leaves a sub-millimetre gap: the contact
        // skin must keep the same two warm points alive on the next tick
        // instead of alternating between hit and clear.
        world.tick(16_666_666);
        assert_eq!(world.obb_warm.len(), 1);
        let warm = world.obb_warm.values().next().unwrap();
        assert_eq!(warm.normal_millionths, [0, 1_000_000, 0]);
        assert_eq!(warm.point_count, 2);
        assert_eq!(warm.points().len(), 2);

        world.teleport_body(1, id, [0, 5_000, 0]);
        world.tick(16_666_666);
        assert!(
            world.obb_warm.is_empty(),
            "stale contact impulses must be pruned once the pair separates"
        );
    }
}
