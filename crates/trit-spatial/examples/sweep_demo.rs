//! What a sweep sees that a per-tick overlap test cannot: bodies moving fast
//! enough to cross a thin wall between two ticks.
//!
//! ```text
//! cargo run --release -p trit-spatial --example sweep_demo
//! TRIT_SWEEP_MOVERS=5000 cargo run --release -p trit-spatial --example sweep_demo
//! ```
//!
//! The scene is 500 mm-thick walls and bodies stepping 300 mm per tick, so at the
//! end of every tick nothing overlaps; every crossing only exists in the swept
//! volume. The demo prints both counts and prices the sweep against testing all
//! pairs.

use std::hint::black_box;
use std::time::Instant;

use trit_spatial::{sweep_toi, Aabb, Grid};

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn main() {
    let movers = env_u64("TRIT_SWEEP_MOVERS", 2_000);
    let walls_wanted = env_u64("TRIT_SWEEP_WALLS", 500);
    let step_mm = 1_800;
    // Walls on a 4 m lattice so they cannot overlap each other: 25 x 20 = 500.
    let cols = walls_wanted.div_ceil(20).max(1);
    let walls: Vec<Aabb> = (0..walls_wanted)
        .map(|i| {
            let x = (i % cols) as i64 * 4_000 + 2_000;
            let z = (i / cols) as i64 * 4_000 + 2_000;
            Aabb::new([x - 250, 0, z - 1_500], [x + 250, 4_000, z + 1_500])
        })
        .collect();

    // Movers: 300 mm bodies that start 900 mm before a wall and step 1.8 m along
    // x, so they begin clear of it and end clear past it. Nothing overlaps at
    // either end of the tick.
    let start: Vec<Aabb> = (0..movers)
        .map(|i| {
            let wall = &walls[(i % walls_wanted) as usize];
            Aabb::cube([wall.min[0] - 900, 2_000, wall.center()[2]], 150)
        })
        .collect();
    let moved: Vec<Aabb> = start
        .iter()
        .map(|a| {
            Aabb::new(
                [a.min[0] + step_mm, a.min[1], a.min[2]],
                [a.max[0] + step_mm, a.max[1], a.max[2]],
            )
        })
        .collect();

    // Overlap at the end of the tick: the answer a game loop normally gets.
    let end_overlaps = noise(&start, &moved, &walls);

    // Swept: same bodies, whole path. Broad phase on each mover's swept box, so
    // only movers that could possibly reach a wall are tested.
    let swept_boxes: Vec<Aabb> = start.iter().zip(&moved).map(|(a, b)| a.union(b)).collect();
    let widest = swept_boxes
        .iter()
        .map(|b| b.half(0).max(b.half(1)).max(b.half(2)))
        .max()
        .unwrap_or(1);
    let mut grid = Grid::new(widest * 2);
    for &b in &walls {
        grid.insert(b);
    }

    let started = Instant::now();
    let mut crossings = 0u64;
    let mut tested = 0u64;
    for (index, swept) in swept_boxes.iter().enumerate() {
        for wall_id in grid.query(*swept) {
            tested += 1;
            let wall = grid.get(wall_id).expect("wall");
            if moved[index].overlaps(&wall) {
                continue;
            }
            if let Some(toi) = sweep_toi(&start[index], [step_mm, 0, 0], &wall) {
                if toi > 0.0 && toi < 1.0 {
                    crossings += 1;
                }
            }
        }
    }
    let grid_ms = started.elapsed().as_secs_f64() * 1e3;

    let started = Instant::now();
    let mut brute_crossings = 0u64;
    for (index, _) in start.iter().enumerate() {
        for wall in &walls {
            if moved[index].overlaps(wall) {
                continue;
            }
            if let Some(toi) = sweep_toi(black_box(&start[index]), [step_mm, 0, 0], black_box(wall))
            {
                if toi > 0.0 && toi < 1.0 {
                    brute_crossings += 1;
                }
            }
        }
    }
    let brute_ms = started.elapsed().as_secs_f64() * 1e3;

    println!(
        "{movers} bodies stepping {step_mm} mm/tick through {} thin walls, 300 x 300 mm bodies",
        walls.len()
    );
    println!(
        "overlap at either end of the tick: {end_overlaps} pairs — the crossing happens in between"
    );
    println!(
        "swept: {crossings} crossings, {tested} candidate wall tests, {grid_ms:.2} ms with the grid"
    );
    println!(
        "swept: {brute_crossings} crossings, {:.2} ms testing every pair{}",
        brute_ms,
        if brute_crossings == crossings {
            String::new()
        } else {
            format!(" (MISMATCH: {brute_crossings} != {crossings})")
        }
    );
    assert_eq!(brute_crossings, crossings, "grid and brute force disagree");
}

/// Pairs that overlap at either end of the tick: what the per-tick test reports.
fn noise(start: &[Aabb], moved: &[Aabb], walls: &[Aabb]) -> u64 {
    let mut hits = 0;
    for (a, b) in start.iter().zip(moved) {
        for wall in walls {
            if a.overlaps(wall) || b.overlaps(wall) {
                hits += 1;
            }
        }
    }
    hits
}
