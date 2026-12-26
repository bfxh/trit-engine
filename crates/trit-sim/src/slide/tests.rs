//! `tests` for `slide.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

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
