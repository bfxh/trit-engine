//! Moving a box through a static world without going through it.
//!
//! `sweep_toi` answers "when would this step first touch something". This module
//! is what a game does with that answer: stop at the contact, throw away the part
//! of the motion the surface ate, and spend the rest sliding along it. A step that
//! is several times the body's width is fine — the box is never advanced past the
//! first thing in its way.
//!
//! ```text
//! let mut grid = Grid::new(2_000);
//! grid.insert(Aabb::cube([2_000, 500, 0], 500));   // a wall
//! let moved = move_and_slide(&grid, Aabb::cube([0, 500, 0], 300), [1_800, 0, 900], 4);
//! // x is blocked by the wall, z still travels
//! ```
//!
//! Only axis-aligned boxes, only translation, no rotation, no moving obstacles, no
//! restitution or friction: this is the smallest thing that makes a character stop
//! at a wall instead of ending up behind it.

use trit_spatial::{sweep_toi, Aabb, Capsule, Grid, Ray, Shape};

use crate::sim::{capsule_capsule_distance, capsule_capsule_toi, StaticBody};

/// Gap left between a mover and the surface it stopped at, in millimetres.
///
/// Without it, the next frame starts exactly flush, `sweep_toi` reports `t = 0`,
/// and the slide code cannot tell "already touching" from "about to enter".
pub const SKIN_MM: i64 = 1;

/// What one [`move_and_slide`] did.
#[derive(Clone, Debug)]
pub struct MoveResult {
    /// Box where the mover started.
    pub from: Aabb,
    /// Box where it ended.
    pub to: Aabb,
    /// Movement actually made, millimetres. Zero along an axis a wall blocked.
    pub delta: [i64; 3],
    /// Contacts resolved (a wall counts once per approach).
    pub slides: u8,
    /// Total millimetres of depenetration applied. Normally zero; non-zero means
    /// the mover started inside something (spawned overlapping, or pushed by
    /// another body) and was pushed out.
    pub pushed_mm: i64,
    /// Whether anything was hit at all.
    pub hit: bool,
}

impl MoveResult {
    /// Whether the mover ended up clear of every obstacle in the grid.
    pub fn is_clear(&self, grid: &Grid) -> bool {
        grid.query(self.to).is_empty()
    }
}

/// How many depenetration passes a single `move_and_slide` will make.
const DEPENETRATE_PASSES: u8 = 4;

/// Move `start` by `delta`, stopping at the first contact and sliding along it.
///
/// `max_slides` bounds the contacts resolved in one call: two walls in a corner
/// need two, a wedge three. When it runs out the mover simply stops where it is —
/// it never ends up inside anything, it just does not get to finish the move.
pub fn move_and_slide(grid: &Grid, start: Aabb, delta: [i64; 3], max_slides: u8) -> MoveResult {
    let mut ids = Vec::new();
    slide_with(&mut ids, grid, start, delta, max_slides, None)
}

/// Which of a grid's boxes a mover has to care about.
///
/// The grid only stores boxes; the layers live on the [`StaticBody`] list it was
/// built from, in the same insertion order. `None` (the default everywhere) means
/// "every box", so a caller with no layers keeps the old behaviour bit for bit.
///
/// A pair interacts when each side's mask has the other side's layer:
/// `(a.layer & b.mask) != 0 && (b.layer & a.mask) != 0`. Both halves are needed —
/// a bullet that ignores walls is not a wall that ignores bullets.
#[derive(Clone, Copy, Debug)]
pub struct LayerFilter<'a> {
    statics: &'a [StaticBody],
    layer: u16,
    mask: u16,
}

impl<'a> LayerFilter<'a> {
    /// A filter for a mover on `layer` that reacts to `mask`.
    pub fn new(statics: &'a [StaticBody], layer: u16, mask: u16) -> Self {
        Self {
            statics,
            layer,
            mask,
        }
    }

    /// Whether the box at `index` is in the filter.
    ///
    /// An index the list does not have is let through: the grid and the list are
    /// built together, so a missing entry means a caller passed a bare grid, and
    /// silently dropping every obstacle would be worse than a wrong pair.
    fn allows(&self, index: u32) -> bool {
        self.statics
            .get(index as usize)
            .is_none_or(|wall| wall.interacts_with(self.layer, self.mask))
    }

    /// The shape at `index`, or `None` for a bare grid.
    fn shape_at(&self, index: u32) -> Option<Shape> {
        self.statics.get(index as usize).map(StaticBody::shape)
    }
}

/// One scratch buffer, many bodies: the per-frame path.
///
/// ```text
/// let mut slider = Slider::new();
/// for body in &mut bodies {
///     *body = slider.slide(&grid, *body, velocity, 4).to;
/// }
/// ```
#[derive(Debug, Default)]
pub struct Slider {
    ids: Vec<u32>,
}

impl Slider {
    /// An empty slider.
    pub fn new() -> Self {
        Self::default()
    }

    /// Same as [`move_and_slide`], reusing the query buffer.
    pub fn slide(
        &mut self,
        grid: &Grid,
        start: Aabb,
        delta: [i64; 3],
        max_slides: u8,
    ) -> MoveResult {
        slide_with(&mut self.ids, grid, start, delta, max_slides, None)
    }

    /// [`Slider::slide`] against only the boxes the mover interacts with.
    ///
    /// The filter carries the statics list, so this is the entry a caller with
    /// collision layers wants: a bullet can pass a wall it has no business
    /// stopping at, while the wall still stops everything that does.
    pub fn slide_filtered(
        &mut self,
        grid: &Grid,
        start: Aabb,
        delta: [i64; 3],
        max_slides: u8,
        filter: LayerFilter<'_>,
    ) -> MoveResult {
        slide_with(&mut self.ids, grid, start, delta, max_slides, Some(&filter))
    }

    /// Slide a box against statics that may be boxes or vertical capsules.
    ///
    /// The all-box path keeps the original axis-aligned slide; this one is for a
    /// space that actually contains a capsule. Broad phase is still the static
    /// AABB grid, while the narrow phase dispatches on both shapes.
    pub fn slide_filtered_shapes(
        &mut self,
        grid: &Grid,
        start: Aabb,
        delta: [i64; 3],
        max_slides: u8,
        filter: LayerFilter<'_>,
    ) -> MoveResult {
        box_shape_slide_with(&mut self.ids, grid, start, delta, max_slides, &filter)
    }

    /// Slide a vertical capsule through the same static grid.
    ///
    /// The capsule is rounded, so a corner or a floor seam no longer catches the
    /// way a box corner does. Broad phase is still the capsule's AABB; narrow
    /// phase is the closest point between the Y segment and each box.
    pub fn capsule_filtered(
        &mut self,
        grid: &Grid,
        start: [i64; 3],
        capsule: Capsule,
        delta: [i64; 3],
        max_slides: u8,
        filter: LayerFilter<'_>,
    ) -> MoveResult {
        capsule_slide_with(
            &mut self.ids,
            grid,
            start,
            capsule,
            delta,
            max_slides,
            &filter,
        )
    }
}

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

fn capsule_slide_with(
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

fn aabb_center_f64(aabb: &Aabb) -> [f64; 3] {
    let center = aabb.center();
    [center[0] as f64, center[1] as f64, center[2] as f64]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn negative(normal: [f64; 3]) -> [f64; 3] {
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
fn box_box_gap(mover: &Aabb, wall: &Aabb) -> (f64, [f64; 3]) {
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
fn static_toi(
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

fn capsule_depenetrate(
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

fn box_shape_slide_with(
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

fn project_out(remaining: &mut [i64; 3], normal: [f64; 3]) {
    let into = remaining[0] as f64 * normal[0]
        + remaining[1] as f64 * normal[1]
        + remaining[2] as f64 * normal[2];
    if into < 0.0 {
        for axis in 0..3 {
            remaining[axis] -= (into * normal[axis]).round() as i64;
        }
    }
}

fn box_shape_depenetrate(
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

fn slide_with(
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
fn park_flush(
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
fn sweep_hit(a: &Aabb, delta: [i64; 3], b: &Aabb) -> Option<(f32, usize)> {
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

/// `delta * t`, rounded to whole millimetres.
fn scale(delta: [i64; 3], t: f32) -> [i64; 3] {
    let t = t as f64;
    [
        (delta[0] as f64 * t).round() as i64,
        (delta[1] as f64 * t).round() as i64,
        (delta[2] as f64 * t).round() as i64,
    ]
}

fn axis_offset(axis: usize, amount: i64) -> [i64; 3] {
    let mut offset = [0; 3];
    offset[axis] = amount;
    offset
}

/// Push `pos` out of anything it overlaps, cheapest axis first.
fn depenetrate(
    ids: &mut Vec<u32>,
    grid: &Grid,
    pos: &mut Aabb,
    filter: Option<&LayerFilter>,
) -> i64 {
    let mut pushed = 0i64;
    for _ in 0..DEPENETRATE_PASSES {
        let mut moved = false;
        grid.query_into(*pos, ids);
        for &id in ids.iter() {
            if filter.is_some_and(|filter| !filter.allows(id)) {
                continue;
            }
            let Some(obstacle) = grid.get(id) else {
                continue;
            };
            if let Some((depth, axis, sign)) = (*pos).separation(&obstacle) {
                *pos = (*pos).translated(axis_offset(axis, sign * depth));
                pushed += depth;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    pushed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wall(grid: &mut Grid, x: i64, half: i64) -> u32 {
        grid.insert(Aabb::cube([x, 500, 0], half))
    }

    #[test]
    fn a_body_flush_against_a_wall_cannot_walk_through_it() {
        let mut grid = Grid::new(2_000);
        wall(&mut grid, 2_000, 500);
        // Exactly flush: max x == wall min x == 1_500.
        let start = Aabb::cube([1_200, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [1_800, 0, 0], 4);
        assert_eq!(moved.to.max[0], 1_500, "stopped on the face");
        assert_eq!(moved.pushed_mm, 0);
    }

    #[test]
    fn a_body_flush_can_walk_away_from_the_wall() {
        let mut grid = Grid::new(2_000);
        wall(&mut grid, 2_000, 500);
        let start = Aabb::cube([1_200, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [-500, 0, 0], 4);
        assert_eq!(moved.to.max[0], 1_000);
        assert!(!moved.hit);
    }

    #[test]
    fn a_wall_stops_the_whole_step() {
        let mut grid = Grid::new(2_000);
        wall(&mut grid, 2_000, 500);
        let start = Aabb::cube([0, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [1_800, 0, 0], 4);

        // The wall's face is at x = 1_500; the mover's half is 300, plus the skin.
        assert_eq!(moved.to.max[0], 2_000 - 500 - SKIN_MM);
        assert!(moved.hit);
        assert_eq!(moved.pushed_mm, 0, "stopped short, never inside");
        assert_eq!(moved.delta, [1_199, 0, 0]);
        assert!(moved.is_clear(&grid));

        // Pressing on: no progress, still no penetration.
        let again = move_and_slide(&grid, moved.to, [1_800, 0, 0], 4);
        assert_eq!(again.delta, [0, 0, 0]);
        assert_eq!(again.pushed_mm, 0);
    }

    #[test]
    fn the_blocked_axis_is_eaten_and_the_rest_slides() {
        let mut grid = Grid::new(2_000);
        wall(&mut grid, 2_000, 500);
        let start = Aabb::cube([0, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [1_800, 0, 900], 4);

        assert_eq!(moved.to.max[0], 1_500 - SKIN_MM, "x blocked by the face");
        assert!(
            moved.delta[2] >= 890,
            "z should keep almost all of its 900 mm, got {}",
            moved.delta[2]
        );
        assert!(moved.is_clear(&grid));
        assert_eq!(moved.pushed_mm, 0);
    }

    #[test]
    fn a_thin_fast_mover_does_not_end_up_behind_the_wall() {
        let mut grid = Grid::new(2_000);
        // 40 mm thick, 2 m tall: the M1.52 case a per-frame overlap check misses.
        grid.insert(Aabb::new([1_000, 0, -1_000], [1_040, 2_000, 1_000]));
        let start = Aabb::cube([0, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [1_800, 0, 0], 4);

        assert!(
            moved.to.max[0] <= 1_000,
            "stopped in front of the wall: max {}",
            moved.to.max[0]
        );
        assert_eq!(moved.to.max[0], 1_000 - SKIN_MM, "parked one skin short");
        assert!(moved.is_clear(&grid));
        assert_eq!(moved.slides, 1);
    }

    #[test]
    fn a_corner_stops_both_axes_without_jitter() {
        let mut grid = Grid::new(2_000);
        // Long enough that the diagonal cannot slip around either end.
        grid.insert(Aabb::new([2_000, 0, -6_000], [3_000, 2_000, 6_000])); // +x wall
        grid.insert(Aabb::new([-6_000, 0, 2_000], [6_000, 2_000, 3_000])); // +z wall
        let start = Aabb::cube([0, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [1_800, 0, 1_800], 4);

        assert!(
            moved.to.max[0] <= 2_000 - SKIN_MM,
            "x {} z {} slides {}",
            moved.to.max[0],
            moved.to.max[2],
            moved.slides
        );
        assert!(moved.to.max[2] <= 2_000 - SKIN_MM);
        assert!(moved.is_clear(&grid));
        // One sweep contact can resolve two axes when both faces arrive at the
        // same time, so this counts contacts, not axes.
        assert!(moved.slides >= 1);
        assert_eq!(moved.pushed_mm, 0);

        // Pressing into the corner again does not oscillate or push through.
        let again = move_and_slide(&grid, moved.to, [1_800, 0, 1_800], 4);
        assert!(again.to.max[0] <= 2_000 - SKIN_MM);
        assert!(again.to.max[2] <= 2_000 - SKIN_MM);
        assert!(again.is_clear(&grid));
    }

    #[test]
    fn a_diagonal_can_slip_around_the_end_of_a_short_wall() {
        // A diagonal that reaches the wall's line after the wall has ended in z is
        // not a hit: the mover goes around, and must be clear afterwards.
        let mut grid = Grid::new(2_000);
        grid.insert(Aabb::new([2_000, 0, -1_000], [3_000, 2_000, 1_000]));
        let start = Aabb::cube([0, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [1_800, 0, 1_800], 4);
        assert!(moved.to.max[0] > 2_000, "should be past the wall's line");
        assert!(moved.is_clear(&grid), "and clear of it");
    }

    #[test]
    fn empty_space_keeps_the_move_exact() {
        let grid = Grid::new(2_000);
        let start = Aabb::cube([0, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [1_800, -200, 900], 4);
        assert_eq!(moved.delta, [1_800, -200, 900]);
        assert!(!moved.hit);
        assert_eq!(moved.pushed_mm, 0);
    }

    #[test]
    fn sliding_along_a_wall_you_are_not_pressing_into_is_free() {
        let mut grid = Grid::new(2_000);
        wall(&mut grid, 2_000, 500);
        // Parked 1 mm from the face, moving purely along z: no hit, full move.
        let start = Aabb::cube([1_500 - 300 - SKIN_MM, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [0, 0, 500], 4);
        assert!(!moved.hit, "tangential move must not count as a contact");
        assert_eq!(moved.delta, [0, 0, 500]);
    }

    #[test]
    fn starting_inside_something_pushes_out_instead_of_tunnelling() {
        let mut grid = Grid::new(2_000);
        wall(&mut grid, 2_000, 500);
        // Half the mover is inside the wall.
        let start = Aabb::cube([1_600, 500, 0], 300);
        let moved = move_and_slide(&grid, start, [100, 0, 0], 4);
        assert!(moved.pushed_mm > 0, "must be pushed out");
        assert!(moved.is_clear(&grid));
        assert!(moved.to.max[0] <= 1_500, "ended in front of the face");
    }
}
