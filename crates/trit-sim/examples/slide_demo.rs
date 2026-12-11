//! Collision response: stop at the wall instead of ending up behind it.
//!
//! ```text
//! cargo run --release -p trit-spatial --example slide_demo
//! TRIT_SLIDE_MOVERS=5000 TRIT_SLIDE_FRAMES=60 cargo run --release -p trit-spatial --example slide_demo
//! ```
//!
//! Three things are printed:
//!
//! 1. the M1.52 scene — 2 000 bodies stepping 1.8 m through 500 mm walls — moved
//!    naively (they pass through, and the per-frame overlap check sees nothing)
//!    and moved with [`move_and_slide`] (every one of them stops in front);
//! 2. the same scene run for a few frames, priced per frame;
//! 3. bodies pushing diagonally along a long wall for 60 frames: blocked on one
//!    axis, sliding on the other, never inside.

use std::hint::black_box;
use std::time::Instant;

use trit_sim::{move_and_slide, Slider};
use trit_spatial::{Aabb, Grid};

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn walls(count: u64) -> Vec<Aabb> {
    let cols = count.div_ceil(20).max(1);
    (0..count)
        .map(|i| {
            let x = (i % cols) as i64 * 4_000 + 2_000;
            let z = (i / cols) as i64 * 4_000 + 2_000;
            Aabb::new([x - 250, 0, z - 1_500], [x + 250, 4_000, z + 1_500])
        })
        .collect()
}

/// Whether `box` overlaps any wall: the per-frame answer a game loop normally has.
fn inside_any(walls: &[Aabb], boxed: &Aabb) -> bool {
    walls.iter().any(|wall| boxed.overlaps(wall))
}

fn main() {
    let movers = env_u64("TRIT_SLIDE_MOVERS", 2_000);
    let wall_count = env_u64("TRIT_SLIDE_WALLS", 500);
    let frames = env_u64("TRIT_SLIDE_FRAMES", 60);
    let walk_mm = 1_800;

    let walls = walls(wall_count);
    let mut grid = Grid::new(2_000);
    for wall in &walls {
        grid.insert(*wall);
    }

    // Start 900 mm clear in front of a wall, one step of 1.8 m: the mover would
    // end up 900 mm clear behind it, touching nothing at either end.
    let start: Vec<Aabb> = (0..movers)
        .map(|i| {
            let wall = &walls[(i % wall_count) as usize];
            Aabb::cube([wall.min[0] - 900, 2_000, wall.center()[2]], 150)
        })
        .collect();

    // 1. Naive integration.
    let naive: Vec<Aabb> = start
        .iter()
        .map(|a| a.translated([walk_mm, 0, 0]))
        .collect();
    let naive_past = naive
        .iter()
        .zip(&start)
        .zip((0..movers).map(|i| &walls[(i % wall_count) as usize]))
        .filter(|((moved, _), wall)| moved.max[0] > wall.max[0])
        .count();
    let naive_overlap = naive
        .iter()
        .filter(|boxed| inside_any(&walls, boxed))
        .count();

    // 2. move_and_slide, once with a fresh buffer per body and once with the
    // reusable one a frame loop would actually use.
    let started = Instant::now();
    let slid: Vec<_> = start
        .iter()
        .map(|a| move_and_slide(&grid, *a, [walk_mm, 0, 0], 4))
        .collect();
    let alloc_ns = started.elapsed().as_nanos() as f64 / movers as f64;

    let started = Instant::now();
    let mut slider = Slider::new();
    let reused: Vec<_> = start
        .iter()
        .map(|a| slider.slide(&grid, *a, [walk_mm, 0, 0], 4))
        .collect();
    let one_step_ns = started.elapsed().as_nanos() as f64 / movers as f64;
    black_box(&reused);

    let slid_past = slid
        .iter()
        .zip(&start)
        .zip((0..movers).map(|i| &walls[(i % wall_count) as usize]))
        .filter(|((moved, _), wall)| moved.to.max[0] > wall.max[0])
        .count();
    let slid_overlap = slid.iter().filter(|m| !m.is_clear(&grid)).count();
    let slid_pushed: i64 = slid.iter().map(|m| m.pushed_mm).sum();
    let gave_up = slid
        .iter()
        .zip(&start)
        .map(|(moved, a)| (a.max[0] + walk_mm) - moved.to.max[0])
        .max()
        .unwrap_or(0);
    black_box(&slid);

    println!(
        "{movers} movers, {wall_count} walls (500 mm thick), one step of {walk_mm} mm: start and end both clear"
    );
    println!(
        "  naive integrate : {naive_past} past their wall, {naive_overlap} overlapping at the end (a per-frame check sees nothing)"
    );
    println!(
        "  move_and_slide  : {slid_past} past their wall, {slid_overlap} overlapping, {slid_pushed} mm depenetration total"
    );
    println!(
        "  one step costs {one_step_ns:.0} ns/mover with a reused buffer ({alloc_ns:.0} ns with a fresh one per body)"
    );
    println!(
        "  every mover gives up {gave_up} mm of the {walk_mm} mm step — the part the wall ate"
    );

    // 3. Sliding: 60 frames of diagonal motion along a long wall.
    let mut grid = Grid::new(2_000);
    let wall = Aabb::new([3_000, 0, -20_000], [3_500, 4_000, 20_000]);
    grid.insert(wall);
    let mut bodies: Vec<Aabb> = (0..movers.min(200))
        .map(|i| Aabb::cube([0, 2_000, -18_000 + i as i64 * 40], 150))
        .collect();
    let mut slider = Slider::new();
    let delta = [600, 0, 500];
    let started = Instant::now();
    let mut penetrations = 0u64;
    let mut pushed = 0i64;
    for _ in 0..frames {
        for body in &mut bodies {
            let moved = slider.slide(&grid, *body, delta, 4);
            *body = moved.to;
            pushed += moved.pushed_mm;
        }
        if bodies.iter().any(|body| body.overlaps(&wall)) {
            penetrations += 1;
        }
    }
    let slide_frame_ns = started.elapsed().as_nanos() as f64 / frames as f64;
    black_box(&bodies);

    let travelled_z = bodies[0].center()[2] + 18_000;
    let stopped_x = bodies[0].max[0];
    println!();
    println!(
        "{} bodies pushing [600, 0, 500] mm/frame along a 40 m wall for {frames} frames:",
        bodies.len()
    );
    println!(
        "  {penetrations} frames with any body inside the wall, {pushed} mm depenetration total"
    );
    println!(
        "  x stops at {stopped_x} (wall face 3 000), z travelled {travelled_z} mm of {} asked for",
        frames as i64 * delta[2]
    );
    println!(
        "  {slide_frame_ns:.0} ns per frame for {} bodies",
        bodies.len()
    );
}
