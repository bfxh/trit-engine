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

use trit_spatial::{Aabb, Grid, Ray};

use crate::sim::StaticBox;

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
/// The grid only stores boxes; the layers live on the [`StaticBox`] list it was
/// built from, in the same insertion order. `None` (the default everywhere) means
/// "every box", so a caller with no layers keeps the old behaviour bit for bit.
///
/// A pair interacts when each side's mask has the other side's layer:
/// `(a.layer & b.mask) != 0 && (b.layer & a.mask) != 0`. Both halves are needed —
/// a bullet that ignores walls is not a wall that ignores bullets.
#[derive(Clone, Copy, Debug)]
pub struct LayerFilter<'a> {
    statics: &'a [StaticBox],
    layer: u16,
    mask: u16,
}

impl<'a> LayerFilter<'a> {
    /// A filter for a mover on `layer` that reacts to `mask`.
    pub fn new(statics: &'a [StaticBox], layer: u16, mask: u16) -> Self {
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
