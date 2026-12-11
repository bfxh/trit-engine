//! The owned world gets checked by `trit-check` every frame.
//!
//! Run with `cargo run --release -p trit-runtime --example world_health_demo`.
//! `TRIT_WORLD_ZONES` / `TRIT_WORLD_PER_ZONE` set the shape (default 4 x 8).
//!
//! Phase 1 runs 120 frames through `frame_owned_dt` and checks the world after
//! each one; a clean world must stay clean. Phase 2 plants two defects (an
//! overlap and a body moving eight widths in a tick) and shows what the checker
//! says. Phase 3 times the check itself.

use std::time::Instant;

use trit_check::{check_world, CheckConfig, Checker, Health, Kind};
use trit_kernel::prelude::*;
use trit_runtime::{Runtime, World};
use trit_spatial::Aabb;
use trit_view_adapter::HashBackend;

const FRAME_NS: u64 = 1_000_000_000 / 120;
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

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// A row of cubes standing on the ground, one row per zone.
fn world(config: &CheckConfig, zones: u64, per_zone: u64) -> World {
    let ground = config.ground_mm;
    let mut world = World::new(2_000);
    for zone in 0..zones {
        for body in 0..per_zone {
            // 250 mm apart: neighbours share a grid cell, so the broad phase
            // really visits pairs instead of skipping the whole row.
            let x = body as i64 * 250;
            let center = [x, ground + 100, 0];
            world.spawn(zone, cube(center, 100), [0, 0, 0], 1);
        }
    }
    world
}

fn main() {
    let config = CheckConfig::default();
    let zones = env_u64("TRIT_WORLD_ZONES", 4);
    let per_zone = env_u64("TRIT_WORLD_PER_ZONE", 8);
    let mut rt = runtime().with_world(world(&config, zones, per_zone));
    let mut backend = HashBackend::default();
    let mut health = Health::default();

    // 1. A clean world, 120 frames, checked after every frame.
    for _ in 0..120 {
        rt.frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
            .expect("frame")
            .expect("drawn");
        let report = check_world(rt.world().expect("world"), None, &config);
        health.observe(&report);
    }
    println!(
        "world_health_demo: {zones} zones x {per_zone} bodies, {} frames checked",
        health.frames()
    );
    println!("clean run: {}", health.summary());
    assert!(
        health.is_clean(),
        "a clean world reported {}",
        health.summary()
    );

    // 2. Two defects, planted on purpose.
    //
    // The overlap is checked *before* a tick: the solver separates overlapping
    // bodies inside the step, so a check after the tick would see the fix rather
    // than the mistake.
    {
        let world = rt.world_mut().expect("world");
        world.spawn(0, cube([0, 100, 3_000], 100), [0, 0, 0], 1);
        world.spawn(0, cube([150, 100, 3_000], 100), [0, 0, 0], 1);
    }
    let report = check_world(rt.world().expect("world"), None, &config);
    println!(
        "planted overlap: {} interpenetration, worst {} mm",
        report.count(Kind::Interpenetration),
        report
            .findings()
            .iter()
            .filter(|f| f.kind == Kind::Interpenetration)
            .map(|f| f.amount_mm)
            .max()
            .unwrap_or(0)
    );
    assert_eq!(report.count(Kind::Interpenetration), 1);

    // A body moving eight widths in one tick: caught by the swept pass even
    // though neither end of the tick overlaps anything.
    {
        let world = rt.world_mut().expect("world");
        let id = world.spawn(1, cube([0, 100, 3_000], 100), [0, 0, 0], 1);
        world.set_velocity(1, id, [100_000, 0, 0]);
        world.tick(FRAME_NS);
    }
    let report = check_world(rt.world().expect("world"), None, &config);
    println!(
        "planted speed: {} tunneling, worst {} mm",
        report.count(Kind::Tunneling),
        report
            .findings()
            .iter()
            .filter(|f| f.kind == Kind::Tunneling)
            .map(|f| f.amount_mm)
            .max()
            .unwrap_or(0)
    );
    assert!(report.count(Kind::Tunneling) >= 1);

    // 3. What the bridge costs per frame.
    let world = rt.world().expect("world");
    let checks = 600;
    let mut adapter_ns = 0u128;
    let mut check_ns = 0u128;
    for _ in 0..checks {
        let start = Instant::now();
        let bodies = trit_check::bodies_of(world);
        adapter_ns += start.elapsed().as_nanos();
        let start = Instant::now();
        std::hint::black_box(trit_check::check(&bodies, None, &config));
        check_ns += start.elapsed().as_nanos();
    }
    let mean_us = (adapter_ns + check_ns) as f64 / checks as f64 / 1_000.0;
    let adapter_us = adapter_ns as f64 / checks as f64 / 1_000.0;
    let check_us = check_ns as f64 / checks as f64 / 1_000.0;
    println!(
        "check_world over {} bodies: {mean_us:.2} us/frame (adapter {adapter_us:.2} + checks {check_us:.2})",
        world.body_count()
    );

    // 4. The watchdog: one zone per frame, scratch reused, coverage per cycle.
    let zones = rt.world().expect("world").zones().len() as u64;
    let mut checker = Checker::new();
    checker.observe_next(rt.world().expect("world"), None, &config);
    let capacity = checker.scratch_capacity();
    let mut total_us = 0.0f64;
    let mut worst_us = 0.0f64;
    for _ in 0..checks {
        let start = Instant::now();
        checker.observe_next(rt.world().expect("world"), None, &config);
        let us = start.elapsed().as_nanos() as f64 / 1_000.0;
        total_us += us;
        worst_us = worst_us.max(us);
    }
    let rotating_us = total_us / checks as f64;
    println!(
        "watchdog over {zones} zones: mean {rotating_us:.2} us/frame, worst {worst_us:.2}, \
         {:.1}x cheaper than the full audit, scratch {} slots (reused)",
        mean_us / rotating_us,
        capacity
    );
    assert_eq!(checker.scratch_capacity(), capacity, "scratch grew");
    assert_eq!(checker.zone_checks(), checks + 1);
    assert_eq!(checker.cycles(), (checks + 1) / zones);

    // 5. A defect in the last zone is caught on its turn, within one cycle.
    let last = zones - 1;
    {
        let world = rt.world_mut().expect("world");
        world.spawn(last, cube([0, 100, 6_000], 100), [0, 0, 0], 1);
        world.spawn(last, cube([150, 100, 6_000], 100), [0, 0, 0], 1);
    }
    let mut caught = None;
    for turn in 1..=zones {
        let found = checker
            .observe_next(rt.world().expect("world"), None, &config)
            .count(Kind::Interpenetration);
        if found > 0 {
            caught = Some(turn);
            break;
        }
    }
    let caught = caught.expect("watchdog missed the defect");
    println!("planted overlap in zone {last}: caught on zone turn {caught} (of {zones})");
    assert!(caught <= zones);
}
