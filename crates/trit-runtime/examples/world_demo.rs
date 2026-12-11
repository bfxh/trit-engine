//! The world the loop owns: zones, bodies, grids, and what a tick costs.
//!
//! Run with `cargo run --release -p trit-runtime --example world_demo`.
//!
//! Three phases:
//!   1. 600 headless ticks over 8 zones × 16 bodies, timed per tick;
//!   2. 120 rendered frames at 120 Hz over the same world, 1 step each;
//!   3. 30 paused frames, which must not tick the world at all.

use std::time::Instant;

use trit_kernel::prelude::*;
use trit_runtime::{GameState, Runtime, World};
use trit_spatial::Aabb;
use trit_view_adapter::HashBackend;

const DEFAULT_ZONES: u64 = 8;
const DEFAULT_PER_ZONE: u64 = 16;
const FRAME_NS: u64 = 1_000_000_000 / 120;
const HEADLESS_TICKS: usize = 600;
const CLEAR: [f32; 4] = [0.02, 0.02, 0.03, 1.0];

fn runtime() -> Runtime {
    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let world = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");
    Runtime::new(frames, WorldPos::new(world, Vec3Mm::ZERO), 0.022, 89.0).with_fixed_step_hz(120.0)
}

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// 8 zones, 16 bodies each: a wall at x = 6 000 mm and a row of cubes walking
/// into it at 200 mm/s. The row wraps in z so the grid spans several cells.
fn world(zones: u64, per_zone: u64) -> World {
    let mut world = World::new(2_000);
    for zone in 0..zones {
        world.add_static(zone, cube([6_000, 0, 0], 100));
        for body in 0..per_zone {
            let x = body as i64 * 300;
            let z = (body % 4) as i64 * 600;
            world.spawn(zone, cube([x, 0, z], 100), [200, 0, 0], 1);
        }
    }
    world
}

fn env_or(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn main() {
    let zones = env_or("TRIT_WORLD_ZONES", DEFAULT_ZONES);
    let per_zone = env_or("TRIT_WORLD_PER_ZONE", DEFAULT_PER_ZONE);
    let mut rt = runtime().with_world(world(zones, per_zone));

    // 1. Headless: what does a tick cost when nothing is drawn?
    let mut total_ns = 0u128;
    let mut worst_ns = 0u128;
    {
        let world = rt.world_mut().expect("world");
        for _ in 0..HEADLESS_TICKS {
            let start = Instant::now();
            world.tick(FRAME_NS);
            let elapsed = start.elapsed().as_nanos();
            total_ns += elapsed;
            worst_ns = worst_ns.max(elapsed);
        }
    }
    let mean_us = total_ns as f64 / HEADLESS_TICKS as f64 / 1_000.0;
    println!(
        "world_demo: {zones} zones x {per_zone} bodies = {} bodies, cell 2 000 mm",
        zones * per_zone
    );
    println!(
        "headless {HEADLESS_TICKS} ticks: {mean_us:.2} us/tick mean, {:.2} us worst",
        worst_ns as f64 / 1_000.0
    );

    // 2. Rendered: the loop ticks the world once per fixed step and draws it.
    let mut backend = HashBackend::default();
    let mut steps = 0u32;
    for _ in 0..120 {
        let outcome = rt
            .frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
            .expect("frame")
            .expect("drawn");
        steps += outcome.steps;
    }
    let ticks_after_render = rt.world().expect("world").ticks();
    println!(
        "rendered 120 frames @120 Hz: {steps} steps, world ticks {ticks_after_render}, \
         submits {}",
        backend.submits()
    );

    // 3. Paused: the world must not move.
    rt.set_state(GameState::Paused).expect("pause");
    for _ in 0..30 {
        assert!(rt
            .frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
            .expect("paused frame")
            .is_none());
    }
    let world = rt.world().expect("world");
    println!(
        "paused 30 frames: world ticks still {}, grid rebuilds {}, skipped {}",
        world.ticks(),
        world.grid_rebuilds(),
        rt.skipped_frames()
    );

    let zone = world.zone(0).expect("zone");
    let moved = zone.bodies().iter().filter(|b| b.center_mm[0] > 0).count();
    let travelled: i64 = zone.bodies().iter().map(|b| b.center_mm[0]).sum();
    println!("zone 0: {moved}/{per_zone} bodies moved, {travelled} mm travelled in total");
}
