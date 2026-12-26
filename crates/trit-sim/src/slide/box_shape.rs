//! Box-shape slide / depenetration helpers, sliding passes and park flushing.
//!
//! Split out of `slide.rs` in round 107; same code, own module.

use super::*;

pub(super) fn box_shape_slide_with(
    ids: &mut Vec<u32>,
    grid: &Grid,
    start: Aabb,
    delta: [i64; 3],
    max_slides: u8,
    filter: &LayerFilter,
) -> MoveResult {
    let mut pos = start;
    let mut remaining = delta;
    let mut slides = 0u8;
    let mut hit = false;
    let mut pushed_mm = box_shape_depenetrate(ids, grid, &mut pos, filter, 4);

    while slides < max_slides && remaining != [0, 0, 0] {
        let destination = pos.translated(remaining);
        let swept = pos.union(&destination).expanded(SKIN_MM * 2 + 1);
        grid.query_into(swept, ids);
        let center = aabb_center_f64(&pos);
        let mut best: Option<(f64, usize, [f64; 3])> = None;
        for &id in ids.iter() {
            if !filter.allows(id) {
                continue;
            }
            let Some(obstacle) = grid.get(id) else {
                continue;
            };
            let wall_shape = filter.shape_at(id).unwrap_or(Shape::Box);
            let remaining_f = [
                remaining[0] as f64,
                remaining[1] as f64,
                remaining[2] as f64,
            ];
            let Some((t, normal)) =
                static_toi(Shape::Box, &pos, center, remaining_f, &obstacle, wall_shape)
            else {
                continue;
            };
            if best.is_none_or(|(best_t, _, _)| t < best_t) {
                best = Some((t, id as usize, normal));
            }
        }

        let Some((t, id, normal)) = best else {
            // No positive contact. If the destination already overlaps a shaped
            // static, remove the motion into it instead of walking through.
            let mut blocked: Option<(f64, [f64; 3])> = None;
            grid.query_into(destination, ids);
            for &query_id in ids.iter() {
                if !filter.allows(query_id) {
                    continue;
                }
                let Some(obstacle) = grid.get(query_id) else {
                    continue;
                };
                let wall_shape = filter.shape_at(query_id).unwrap_or(Shape::Box);
                let center = aabb_center_f64(&destination);
                let (gap, normal) =
                    static_gap(Shape::Box, &destination, center, &obstacle, wall_shape);
                if gap < 0.0 && blocked.is_none_or(|(best, _)| gap < best) {
                    blocked = Some((gap, normal));
                }
            }
            if let Some((_, normal)) = blocked {
                hit = true;
                project_out(&mut remaining, normal);
                slides += 1;
                pushed_mm += box_shape_depenetrate(ids, grid, &mut pos, filter, 4);
            } else {
                pos = destination;
                remaining = [0, 0, 0];
            }
            continue;
        };

        hit = true;
        let step = [
            (remaining[0] as f64 * t).round() as i64,
            (remaining[1] as f64 * t).round() as i64,
            (remaining[2] as f64 * t).round() as i64,
        ];
        if step == [0, 0, 0] {
            project_out(&mut remaining, normal);
            slides += 1;
            continue;
        }
        pos = pos.translated(step);
        for axis in 0..3 {
            remaining[axis] -= step[axis];
        }
        let obstacle = grid.get(id as u32).unwrap();
        let wall_shape = filter.shape_at(id as u32).unwrap_or(Shape::Box);
        let center = aabb_center_f64(&pos);
        let (gap, normal_now) = static_gap(Shape::Box, &pos, center, &obstacle, wall_shape);
        let push = SKIN_MM as f64 - gap;
        if push > 0.0 {
            pos = pos.translated([
                (normal_now[0] * push).round() as i64,
                (normal_now[1] * push).round() as i64,
                (normal_now[2] * push).round() as i64,
            ]);
            pushed_mm += push.round() as i64;
        }
        project_out(&mut remaining, normal_now);
        slides += 1;
        pushed_mm += box_shape_depenetrate(ids, grid, &mut pos, filter, 4);
    }
    pushed_mm += box_shape_depenetrate(ids, grid, &mut pos, filter, 4);
    MoveResult {
        from: start,
        to: pos,
        delta: [
            pos.min[0] - start.min[0],
            pos.min[1] - start.min[1],
            pos.min[2] - start.min[2],
        ],
        slides,
        pushed_mm,
        hit,
    }
}

pub(super) fn project_out(remaining: &mut [i64; 3], normal: [f64; 3]) {
    let into = remaining[0] as f64 * normal[0]
        + remaining[1] as f64 * normal[1]
        + remaining[2] as f64 * normal[2];
    if into < 0.0 {
        for axis in 0..3 {
            remaining[axis] -= (into * normal[axis]).round() as i64;
        }
    }
}

pub(super) fn box_shape_depenetrate(
    ids: &mut Vec<u32>,
    grid: &Grid,
    pos: &mut Aabb,
    filter: &LayerFilter,
    passes: u8,
) -> i64 {
    let mut pushed = 0i64;
    for _ in 0..passes {
        grid.query_into(pos.expanded(SKIN_MM * 2 + 1), ids);
        let center = aabb_center_f64(pos);
        let mut worst: Option<(f64, [f64; 3])> = None;
        for &id in ids.iter() {
            if !filter.allows(id) {
                continue;
            }
            let Some(obstacle) = grid.get(id) else {
                continue;
            };
            let wall_shape = filter.shape_at(id).unwrap_or(Shape::Box);
            let (gap, normal) = static_gap(Shape::Box, pos, center, &obstacle, wall_shape);
            if gap < SKIN_MM as f64 && worst.is_none_or(|(best, _)| gap < best) {
                worst = Some((gap, normal));
            }
        }
        let Some((gap, normal)) = worst else {
            break;
        };
        let push = SKIN_MM as f64 - gap;
        *pos = pos.translated([
            (normal[0] * push).round() as i64,
            (normal[1] * push).round() as i64,
            (normal[2] * push).round() as i64,
        ]);
        pushed += push.round() as i64;
    }
    pushed
}

pub(super) fn slide_with(
    ids: &mut Vec<u32>,
    grid: &Grid,
    start: Aabb,
    delta: [i64; 3],
    max_slides: u8,
    filter: Option<&LayerFilter>,
) -> MoveResult {
    let mut pos = start;
    let mut remaining = delta;
    let mut slides = 0u8;
    let mut pushed_mm = 0i64;
    let mut hit = false;

    while remaining != [0, 0, 0] && slides < max_slides {
        let swept = pos.union(&pos.translated(remaining)).expanded(SKIN_MM);
        let mut best: Option<(f32, usize)> = None;
        grid.query_into(swept, ids);
        for &id in ids.iter() {
            if filter.is_some_and(|filter| !filter.allows(id)) {
                continue;
            }
            let Some(obstacle) = grid.get(id) else {
                continue;
            };
            // Already inside: leave it to the depenetration pass, sweeping out of
            // a box you are in reads as t = 0 with an arbitrary axis.
            if pos.overlaps(&obstacle) {
                continue;
            }
            let Some((t, axis)) = sweep_hit(&pos, remaining, &obstacle) else {
                continue;
            };
            if t <= 0.0 {
                // Flush contact reports zero: the box is exactly on the face.
                // It blocks only when the motion points into the obstacle —
                // walking away from a wall must not pin the mover to it. Without
                // this, a body spawned flush could walk straight through: the
                // cast starts on the surface, sees no positive time, and the
                // "is the destination clear" fallback also finds nothing because
                // the destination is past the wall.
                let into = (remaining[axis] > 0 && pos.min[axis] < obstacle.min[axis])
                    || (remaining[axis] < 0 && pos.max[axis] > obstacle.max[axis]);
                if !into {
                    continue;
                }
            }
            if best.is_none_or(|(best_t, _)| t < best_t) {
                best = Some((t, axis));
            }
        }

        let Some((t, axis)) = best else {
            // No positive-time contact. Either the way is clear, or the destination
            // already overlaps something the sweep cannot report (one axis parked
            // flush against a wall, motion along it): never walk into that.
            let destination = pos.translated(remaining);
            let mut blocked: Option<(i64, usize)> = None;
            grid.query_into(destination, ids);
            for &id in ids.iter() {
                if filter.is_some_and(|filter| !filter.allows(id)) {
                    continue;
                }
                let Some(obstacle) = grid.get(id) else {
                    continue;
                };
                if let Some((depth, axis, _)) = destination.separation(&obstacle) {
                    if remaining[axis] != 0 && blocked.is_none_or(|(best, _)| depth < best) {
                        blocked = Some((depth, axis));
                    }
                }
            }
            match blocked {
                Some((_, axis)) => {
                    hit = true;
                    remaining[axis] = 0;
                    slides += 1;
                    pushed_mm += depenetrate(ids, grid, &mut pos, filter);
                }
                None => {
                    pos = destination;
                    remaining = [0, 0, 0];
                }
            }
            continue;
        };

        hit = true;
        let step = scale(remaining, t);
        if step == [0, 0, 0] {
            // Contact this frame is closer than one millimetre: give up the axis
            // rather than loop forever.
            remaining[axis] = 0;
            slides += 1;
            continue;
        }
        pos = pos.translated(step);
        remaining = [
            remaining[0] - step[0],
            remaining[1] - step[1],
            remaining[2] - step[2],
        ];
        // Park one skin short of every face that just became flush, not only the
        // one the sweep named: a diagonal into a corner touches two at once.
        park_flush(ids, grid, &mut pos, &mut remaining, filter);
        remaining[axis] = 0;
        slides += 1;
        pushed_mm += depenetrate(ids, grid, &mut pos, filter);
    }

    // Anything left after the last slide still cannot be walked into: if the mover
    // is overlapping, push it out; never advance it through.
    pushed_mm += depenetrate(ids, grid, &mut pos, filter);

    MoveResult {
        from: start,
        to: pos,
        delta: [
            pos.min[0] - start.min[0],
            pos.min[1] - start.min[1],
            pos.min[2] - start.min[2],
        ],
        slides,
        pushed_mm,
        hit,
    }
}

/// Retract one skin from every face the mover is flush against while still
/// pushing into it, and drop that axis from `remaining`.
pub(super) fn park_flush(
    ids: &mut Vec<u32>,
    grid: &Grid,
    pos: &mut Aabb,
    remaining: &mut [i64; 3],
    filter: Option<&LayerFilter>,
) {
    for _ in 0..DEPENETRATE_PASSES {
        let mut nudged = false;
        grid.query_into(pos.expanded(SKIN_MM), ids);
        for &id in ids.iter() {
            if filter.is_some_and(|filter| !filter.allows(id)) {
                continue;
            }
            let Some(obstacle) = grid.get(id) else {
                continue;
            };
            if pos.overlaps(&obstacle) {
                continue;
            }
            for axis in 0..3 {
                if remaining[axis] == 0 {
                    continue;
                }
                // Only faces that actually line up on the other two axes count.
                let aligned = (0..3)
                    .filter(|&a| a != axis)
                    .all(|a| pos.max[a] > obstacle.min[a] && obstacle.max[a] > pos.min[a]);
                if !aligned {
                    continue;
                }
                if remaining[axis] > 0 && pos.max[axis] == obstacle.min[axis] {
                    *pos = pos.translated(axis_offset(axis, -SKIN_MM));
                    remaining[axis] = 0;
                    nudged = true;
                } else if remaining[axis] < 0 && pos.min[axis] == obstacle.max[axis] {
                    *pos = pos.translated(axis_offset(axis, SKIN_MM));
                    remaining[axis] = 0;
                    nudged = true;
                }
            }
        }
        if !nudged {
            break;
        }
    }
}

/// Sweep `a` along `delta` against `b`, returning the fraction and the face axis.
pub(super) fn sweep_hit(a: &Aabb, delta: [i64; 3], b: &Aabb) -> Option<(f32, usize)> {
    let grown = Aabb::new(
        [
            b.min[0] - a.half(0),
            b.min[1] - a.half(1),
            b.min[2] - a.half(2),
        ],
        [
            b.max[0] + a.half(0),
            b.max[1] + a.half(1),
            b.max[2] + a.half(2),
        ],
    );
    let ray = Ray {
        origin: a.center(),
        dir: [delta[0] as f32, delta[1] as f32, delta[2] as f32],
    };
    let (t, axis) = ray.hit_axis(&grown)?;
    (t <= 1.0).then_some((t, axis))
}
