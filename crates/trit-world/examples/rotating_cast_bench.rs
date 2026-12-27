//! Rotating-box conservative sweep benchmark for the authority world.
//!
//! Run with `cargo run -p trit-world --example rotating_cast_bench --release`.
//!
//! Five scenarios share a zone with 64 axis-aligned static walls arranged in
//! a vertical grid in front of a box starting at x = -300:
//!
//! 1. `no_rotation_64_statics` — identical start/end orientation (delegates to
//!    the exact `cast_oriented_box`);
//! 2. `rotating_hit_64_statics` — 0 -> 90 degrees around z while translating
//!    1000 mm; the first wall is hit and bisected to tolerance 0.25;
//! 3. `rotating_miss_64_statics` — the walls sit beyond the rotation radius
//!    and travel envelope, so the root probe prunes immediately;
//! 4. `rotating_grazing_64_statics` — the wall is 0.4 mm past the peak reach,
//!    so the inflated envelope keeps probing around the grazing instant until
//!    the shell shrinks below the gap (or the budget cuts it off);
//! 5. `spinning_body_motion_64_statics` — `cast_body_motion` on a spinning box
//!    body with the same 64-wall zone, reporting tick-fraction contact.
//!
//! Rounds interleave the scenarios and report the best round per scenario to
//! reduce host-frequency / scheduling noise.

use std::time::Instant;

use trit_world::{Aabb, HitTarget, Ray, World, QUAT_ONE};

const WARMUP: usize = 100;
const ITERATIONS: usize = 600;
const ROUNDS: usize = 11;

type Scenario<'a> = (&'static str, Box<dyn Fn() -> usize + 'a>);

fn turn_z(radians: f64) -> [i32; 4] {
    let scale = QUAT_ONE as f64;
    let half = 0.5 * radians;
    [
        0,
        0,
        (half.sin() * scale).round() as i32,
        (half.cos() * scale).round() as i32,
    ]
}

fn build_walls(wall_x: i64) -> World {
    let mut world = World::new(2_000);
    // 64 walls in an 8x8 grid over y,z so every probe scans all of them and
    // the wall at y=0,z=0 is the one the box reaches first.
    for iy in 0..8_i64 {
        for iz in 0..8_i64 {
            let y = (iy - 4) * 1_000;
            let z = (iz - 4) * 1_000;
            world.add_static(
                1,
                Aabb::new([wall_x, y - 400, z - 400], [wall_x + 200, y + 400, z + 400]),
            );
        }
    }
    world
}

fn build_spinner(wall_x: i64) -> (World, u64) {
    let mut world = build_walls(wall_x);
    let body = world.spawn(1, Aabb::cube([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_half_keep_feet(1, body, [200, 100, 100]));
    assert!(world.teleport_body(1, body, [-300, 0, 0]));
    assert!(world.set_body_spin(1, body, [0, 0, 1_571]));
    (world, body)
}

fn main() {
    let start = [0, 0, 0, QUAT_ONE];
    let end = turn_z(std::f64::consts::FRAC_PI_2);
    let ray = Ray::new([-300, 0, 0], [1.0, 0.0, 0.0]);
    let half = [200, 100, 100];

    // Wall left faces: in range (550), far beyond reach (2000), and 0.4 mm
    // past the peak reach 300 + 1000 + sqrt(200^2 + 100^2) ≈ 923.6.
    let hit_world = build_walls(550);
    let miss_world = build_walls(2_000);
    let graze_world = build_walls(924);
    let (spin_world, spinner) = build_spinner(-80);

    let hit_rotating = hit_world
        .cast_rotating_box(1, half, start, end, &ray, 1_000.0, 0.25)
        .expect("rotating hit scenario must hit");
    assert!(matches!(hit_rotating.target, HitTarget::Static(_)));
    assert_eq!(
        miss_world.cast_rotating_box(1, half, start, end, &ray, 1_000.0, 0.25),
        None
    );
    let spin_hit = spin_world
        .cast_body_motion(1, spinner, 1_000_000_000, 0.001)
        .expect("spinning body must reach the wall");
    assert!(matches!(spin_hit.target, HitTarget::Static(_)));

    let scenarios: Vec<Scenario> = vec![
        (
            "no_rotation_64_statics",
            Box::new(|| {
                hit_world
                    .cast_rotating_box(1, half, start, start, &ray, 1_000.0, 0.25)
                    .map_or(0, |hit| hit.t.to_bits() as usize & 1)
            }),
        ),
        (
            "rotating_hit_64_statics",
            Box::new(|| {
                hit_world
                    .cast_rotating_box(1, half, start, end, &ray, 1_000.0, 0.25)
                    .map_or(0, |hit| hit.t.to_bits() as usize & 1)
            }),
        ),
        (
            "rotating_miss_64_statics",
            Box::new(|| {
                miss_world
                    .cast_rotating_box(1, half, start, end, &ray, 1_000.0, 0.25)
                    .map_or(0, |hit| hit.t.to_bits() as usize & 1)
            }),
        ),
        (
            "rotating_grazing_64_statics",
            Box::new(|| {
                graze_world
                    .cast_rotating_box(1, half, start, end, &ray, 1_000.0, 0.002)
                    .map_or(0, |hit| hit.t.to_bits() as usize & 1)
            }),
        ),
        (
            "spinning_body_motion_64_statics",
            Box::new(|| {
                spin_world
                    .cast_body_motion(1, spinner, 1_000_000_000, 0.001)
                    .map_or(0, |hit| hit.t.to_bits() as usize & 1)
            }),
        ),
    ];

    let mut best = vec![f64::INFINITY; scenarios.len()];
    let mut sink = 0usize;
    for _ in 0..WARMUP {
        for (_, scenario) in &scenarios {
            sink = sink.wrapping_add(scenario());
        }
    }
    for _ in 0..ROUNDS {
        for (index, (_, scenario)) in scenarios.iter().enumerate() {
            let start = Instant::now();
            for _ in 0..ITERATIONS {
                sink = sink.wrapping_add(scenario());
            }
            let micros = start.elapsed().as_secs_f64() * 1_000_000.0 / ITERATIONS as f64;
            if micros < best[index] {
                best[index] = micros;
            }
        }
    }
    println!("rotating cast bench: 64 static walls, {ITERATIONS} calls/round, {ROUNDS} rounds");
    for (index, (name, _)) in scenarios.iter().enumerate() {
        println!("{name:<36} {:>9.2} us/call", best[index]);
    }
    println!("sink={sink}");
}
