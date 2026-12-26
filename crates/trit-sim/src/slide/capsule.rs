//! Capsule collision helpers: box tests, TOI, slide and depenetration.
//!
//! Split out of `slide.rs` in round 107; same code, own module.

use super::*;

/// The signed distance from a vertical capsule's segment to a box.
///
/// Positive is a gap, zero is flush, negative is overlap. The normal points from
/// the box toward the capsule. When the segment is inside the box the closest
/// point is ambiguous; the AABB's least-penetration axis supplies a stable push.
pub(crate) fn capsule_box(center: [f64; 3], capsule: Capsule, boxed: &Aabb) -> (f64, [f64; 3]) {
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
    let vx = center[0] - qx;
    let vy = cy - qy;
    let vz = center[2] - qz;
    let len = (vx * vx + vy * vy + vz * vz).sqrt();
    if len > 1.0e-9 {
        let dist = len - radius;
        (dist, [vx / len, vy / len, vz / len])
    } else {
        // Deep overlap: the segment point is inside the box. Use the bounding
        // box's cheapest separating axis, which is what a depenetration pass
        // needs and is stable when the exact normal is undefined.
        let half = capsule.half_extents();
        let aabb = Aabb::new(
            [
                center[0] as i64 - half[0],
                center[1] as i64 - half[1],
                center[2] as i64 - half[2],
            ],
            [
                center[0] as i64 + half[0],
                center[1] as i64 + half[1],
                center[2] as i64 + half[2],
            ],
        );
        let Some((depth, axis, sign)) = aabb.separation(boxed) else {
            return (0.0, [0.0, 1.0, 0.0]);
        };
        let mut normal = [0.0, 0.0, 0.0];
        normal[axis] = sign as f64;
        (-(depth as f64), normal)
    }
}

/// Earliest time in `0..=1` at which the capsule would touch `boxed`.
///
/// Conservative advancement: each iteration asks how long the current closest
/// point takes to close the remaining gap, then re-evaluates the normal there.
/// The distance is convex for a box, so this converges from the safe side; it
/// never advances past a contact and therefore cannot tunnel.
pub(crate) fn capsule_toi(
    start: [f64; 3],
    capsule: Capsule,
    delta: [f64; 3],
    boxed: &Aabb,
) -> Option<(f64, [f64; 3])> {
    if delta == [0.0, 0.0, 0.0] {
        return None;
    }
    let mut t = 0.0f64;
    for _ in 0..24 {
        let mut at = start;
        for axis in 0..3 {
            at[axis] += delta[axis] * t;
        }
        let (dist, normal) = capsule_box(at, capsule, boxed);
        let approach = delta[0] * normal[0] + delta[1] * normal[1] + delta[2] * normal[2];
        if dist <= SKIN_MM as f64 {
            if approach < -1.0e-9 {
                return Some((t, normal));
            }
            return None;
        }
        if approach >= -1.0e-9 {
            return None;
        }
        let dt = (dist - SKIN_MM as f64) / -approach;
        if dt <= 1.0e-9 {
            return Some((t, normal));
        }
        t += dt;
        if t >= 1.0 {
            return None;
        }
    }
    None
}

pub(super) fn capsule_slide_with(
    ids: &mut Vec<u32>,
    grid: &Grid,
    start: [i64; 3],
    capsule: Capsule,
    delta: [i64; 3],
    max_slides: u8,
    filter: &LayerFilter,
) -> MoveResult {
    let start_box = capsule.aabb(start);
    let mut pos = [start[0] as f64, start[1] as f64, start[2] as f64];
    let mut remaining = [delta[0] as f64, delta[1] as f64, delta[2] as f64];
    let mut slides = 0u8;
    let mut hit = false;
    let mut pushed_mm = 0i64;

    pushed_mm += capsule_depenetrate(ids, grid, capsule, &mut pos, filter, 4);

    while slides < max_slides && remaining != [0.0, 0.0, 0.0] {
        let end = [
            pos[0] + remaining[0],
            pos[1] + remaining[1],
            pos[2] + remaining[2],
        ];
        let before = capsule.aabb([
            pos[0].round() as i64,
            pos[1].round() as i64,
            pos[2].round() as i64,
        ]);
        let after = capsule.aabb([
            end[0].round() as i64,
            end[1].round() as i64,
            end[2].round() as i64,
        ]);
        let swept = before.union(&after).expanded(SKIN_MM * 2 + 1);
        grid.query_into(swept, ids);
        let mut best: Option<(f64, usize, [f64; 3])> = None;
        for &id in ids.iter() {
            if !filter.allows(id) {
                continue;
            }
            let Some(obstacle) = grid.get(id) else {
                continue;
            };
            let wall_shape = filter.shape_at(id).unwrap_or(Shape::Box);
            let Some((t, normal)) = static_toi(
                Shape::Capsule(capsule),
                &before,
                pos,
                remaining,
                &obstacle,
                wall_shape,
            ) else {
                continue;
            };
            if best.is_none_or(|(best_t, _, _)| t < best_t) {
                best = Some((t, id as usize, normal));
            }
        }
        let Some((t, _, normal)) = best else {
            // No positive contact. Advance; a destination overlap is repaired by
            // the depenetration pass below, never by walking through the wall.
            pos = end;
            pushed_mm += capsule_depenetrate(ids, grid, capsule, &mut pos, filter, 4);
            break;
        };
        hit = true;
        slides += 1;
        for (slot, delta) in pos.iter_mut().zip(remaining) {
            *slot += delta * t;
        }
        let id = best.unwrap().1 as u32;
        let obstacle = grid.get(id).unwrap();
        let mover_box = capsule.aabb([
            pos[0].round() as i64,
            pos[1].round() as i64,
            pos[2].round() as i64,
        ]);
        let (dist, normal_now) = static_gap(
            Shape::Capsule(capsule),
            &mover_box,
            pos,
            &obstacle,
            filter.shape_at(id).unwrap_or(Shape::Box),
        );
        let push = SKIN_MM as f64 - dist;
        if push != 0.0 {
            for (slot, normal) in pos.iter_mut().zip(normal_now) {
                *slot += normal * push;
            }
            pushed_mm += push.abs().round() as i64;
        }
        let left = 1.0 - t;
        for slot in &mut remaining {
            *slot *= left;
        }
        let into = remaining[0] * normal[0] + remaining[1] * normal[1] + remaining[2] * normal[2];
        if into < 0.0 {
            for (slot, normal) in remaining.iter_mut().zip(normal) {
                *slot -= normal * into;
            }
        }
        if remaining.iter().all(|value| value.abs() < 1.0e-6) {
            remaining = [0.0, 0.0, 0.0];
        }
    }

    pushed_mm += capsule_depenetrate(ids, grid, capsule, &mut pos, filter, 4);
    let end_center = [
        pos[0].round() as i64,
        pos[1].round() as i64,
        pos[2].round() as i64,
    ];
    MoveResult {
        from: start_box,
        to: capsule.aabb(end_center),
        delta: [
            end_center[0] - start[0],
            end_center[1] - start[1],
            end_center[2] - start[2],
        ],
        slides,
        pushed_mm,
        hit,
    }
}

pub(super) fn aabb_center_f64(aabb: &Aabb) -> [f64; 3] {
    let center = aabb.center();
    [center[0] as f64, center[1] as f64, center[2] as f64]
}

pub(super) fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(super) fn negative(normal: [f64; 3]) -> [f64; 3] {
    [-normal[0], -normal[1], -normal[2]]
}

/// Signed gap and normal from the static box toward the mover.
///
/// Positive is a gap, zero is flush, negative is overlap. Box-box uses the
/// cheapest axis, exactly like [`Aabb::separation`]; a capsule side uses the
/// rounded closest-point distance.
pub(crate) fn static_gap(
    mover_shape: Shape,
    mover_box: &Aabb,
    mover_center: [f64; 3],
    wall_box: &Aabb,
    wall_shape: Shape,
) -> (f64, [f64; 3]) {
    match (mover_shape, wall_shape) {
        (Shape::Box, Shape::Box) => box_box_gap(mover_box, wall_box),
        (Shape::Box, Shape::Capsule(wall_capsule)) => {
            let (gap, normal) = capsule_box(aabb_center_f64(wall_box), wall_capsule, mover_box);
            (gap, negative(normal))
        }
        (Shape::Capsule(mover_capsule), Shape::Box) => {
            capsule_box(mover_center, mover_capsule, wall_box)
        }
        (Shape::Capsule(mover_capsule), Shape::Capsule(wall_capsule)) => capsule_capsule_distance(
            mover_center,
            mover_capsule,
            aabb_center_f64(wall_box),
            wall_capsule,
        ),
    }
}

/// Signed gap between two boxes and the normal from `wall` toward `mover`.
pub(super) fn box_box_gap(mover: &Aabb, wall: &Aabb) -> (f64, [f64; 3]) {
    let mut separated = false;
    let mut gap = i64::MIN;
    let mut normal = [0.0; 3];
    for axis in 0..3 {
        let overlap = mover.max[axis].min(wall.max[axis]) - mover.min[axis].max(wall.min[axis]);
        if overlap <= 0 {
            separated = true;
            if overlap > gap {
                gap = overlap;
                normal = [0.0; 3];
                let sign = if mover.center()[axis] <= wall.center()[axis] {
                    -1.0
                } else {
                    1.0
                };
                normal[axis] = sign;
            }
        }
    }
    if separated {
        return (gap as f64, normal);
    }
    let mut depth = i64::MAX;
    let mut axis_best = 0usize;
    for axis in 0..3 {
        let overlap = mover.max[axis].min(wall.max[axis]) - mover.min[axis].max(wall.min[axis]);
        if overlap < depth {
            depth = overlap;
            axis_best = axis;
        }
    }
    normal[axis_best] = if mover.center()[axis_best] <= wall.center()[axis_best] {
        -1.0
    } else {
        1.0
    };
    (-(depth as f64), normal)
}

/// Earliest time a mover reaches the static shape, and the normal from the
/// static body toward the mover.
pub(super) fn static_toi(
    mover_shape: Shape,
    start_box: &Aabb,
    start_center: [f64; 3],
    delta: [f64; 3],
    wall_box: &Aabb,
    wall_shape: Shape,
) -> Option<(f64, [f64; 3])> {
    match (mover_shape, wall_shape) {
        (Shape::Box, Shape::Box) => {
            let step = [
                delta[0].round() as i64,
                delta[1].round() as i64,
                delta[2].round() as i64,
            ];
            let t = sweep_toi(start_box, step, wall_box)? as f64;
            let at = start_box.translated([
                (delta[0] * t).round() as i64,
                (delta[1] * t).round() as i64,
                (delta[2] * t).round() as i64,
            ]);
            let (_, normal) = box_box_gap(&at, wall_box);
            let approach = dot(delta, normal);
            (approach < -1.0e-9).then_some((t, normal))
        }
        (Shape::Capsule(capsule), Shape::Box) => {
            capsule_toi(start_center, capsule, delta, wall_box)
        }
        (Shape::Capsule(capsule), Shape::Capsule(wall_capsule)) => capsule_capsule_toi(
            start_center,
            capsule,
            aabb_center_f64(wall_box),
            wall_capsule,
            delta,
        ),
        (Shape::Box, Shape::Capsule(_)) => {
            let delta_f = delta;
            let mut t = 0.0f64;
            for _ in 0..24 {
                let at = start_box.translated([
                    (delta_f[0] * t).round() as i64,
                    (delta_f[1] * t).round() as i64,
                    (delta_f[2] * t).round() as i64,
                ]);
                let center = aabb_center_f64(&at);
                let (gap, normal) = static_gap(Shape::Box, &at, center, wall_box, wall_shape);
                let approach = dot(delta_f, normal);
                if gap <= SKIN_MM as f64 {
                    if approach < -1.0e-9 {
                        return Some((t, normal));
                    }
                    return None;
                }
                if approach >= -1.0e-9 {
                    return None;
                }
                let dt = (gap - SKIN_MM as f64) / -approach;
                if dt <= 1.0e-9 {
                    return Some((t, normal));
                }
                t += dt;
                if t >= 1.0 {
                    return None;
                }
            }
            None
        }
    }
}

pub(super) fn capsule_depenetrate(
    ids: &mut Vec<u32>,
    grid: &Grid,
    capsule: Capsule,
    pos: &mut [f64; 3],
    filter: &LayerFilter,
    passes: u8,
) -> i64 {
    let mut pushed = 0i64;
    for _ in 0..passes {
        let boxed = capsule.aabb([
            pos[0].round() as i64,
            pos[1].round() as i64,
            pos[2].round() as i64,
        ]);
        grid.query_into(boxed.expanded(SKIN_MM * 2 + 1), ids);
        let mut worst: Option<(f64, [f64; 3])> = None;
        for &id in ids.iter() {
            if !filter.allows(id) {
                continue;
            }
            let Some(obstacle) = grid.get(id) else {
                continue;
            };
            let (dist, normal) = static_gap(
                Shape::Capsule(capsule),
                &boxed,
                *pos,
                &obstacle,
                filter.shape_at(id).unwrap_or(Shape::Box),
            );
            if dist < SKIN_MM as f64 && worst.is_none_or(|(best, _)| dist < best) {
                worst = Some((dist, normal));
            }
        }
        let Some((dist, normal)) = worst else {
            break;
        };
        let push = SKIN_MM as f64 - dist;
        for (slot, normal) in pos.iter_mut().zip(normal) {
            *slot += normal * push;
        }
        pushed += push.round() as i64;
    }
    pushed
}
