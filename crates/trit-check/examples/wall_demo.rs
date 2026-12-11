//! What the checker could not see before M1.76: the level.
//!
//! Three scenes, in the order a real bug shows up:
//!
//! 1. a prop spawned inside a wall — the scene has one body, no other body near
//!    it, and every check said "clean";
//! 2. the same tick judged by the gate: overlap with nothing pushing is not
//!    "resolved", it is unaccounted;
//! 3. a body that crossed a wall between two ticks and ended outside it at both
//!    ends — an overlap test at either end cannot see this, only the sweep can.
//!
//! Run: `cargo run --release -p trit-check --example wall_demo`

use std::time::Instant;

use trit_check::{
    bodies_of, check_with, check_world, statics_of, Body, CheckConfig, Gate, GateVerdict, Kind,
    Point, StaticBody,
};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn main() {
    // A 200 mm wall at x = 0, 3 m tall, 2 m deep.
    let wall = Aabb::new([-100, 0, -1_000], [100, 3_000, 1_000]);
    let config = CheckConfig::default();

    let mut world = World::new(2_000);
    let wall_id = world.add_static(1, wall);
    // A 200 mm crate whose centre is the wall's centre: fully inside the geometry.
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);

    let report = check_world(&world, None, &config);
    println!("spawned inside wall {wall_id}: {}", report.summary());
    let overlap = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::StaticOverlap)
        .expect("a crate inside a wall is a static overlap");
    println!(
        "  {} body {} vs geometry {:?} by {} mm",
        overlap.kind.name(),
        overlap.id,
        overlap.other,
        overlap.amount_mm
    );

    let mut gate = Gate::new(config);
    match gate.judge(&world) {
        GateVerdict::Unexplained {
            pairs, depth_mm, ..
        } => println!(
            "gate: unexplained — {pairs} overlap(s), {depth_mm} mm, no push to account for it",
        ),
        other => panic!("a world that never ticked cannot have resolved anything: {other:?}"),
    }

    // The same crate, one tick later: the solver separates it from the wall, so
    // the overlap is gone and the reason it is gone is the push.
    for tick in 1..=4 {
        let stats = world.tick(16_666_667);
        let report = check_world(&world, None, &config);
        println!(
            "tick {tick}: {} geoms, pushed {} mm, {}",
            report.statics(),
            stats.solver.pushed_mm,
            report.summary()
        );
        if report.is_clean() {
            break;
        }
    }

    // A body on the far side of the wall with no overlap at either end. Its tick
    // moved it 1 000 mm; at 120 Hz that is 120 m/s, which is exactly how a fast
    // projectile ends up inside a room it never entered.
    let crossing =
        Body::new(2, 1, Point::new(500, 100, 0), 100).moved_from(Point::new(-500, 100, 0));
    let report = check_with(
        &[crossing],
        &[StaticBody::new(wall_id, 1, wall)],
        None,
        &config,
    );
    let through = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::StaticPassThrough)
        .expect("a crossing is a static pass-through");
    println!(
        "crossed: {} body {} through geometry {:?}, first contact at {} mm",
        through.kind.name(),
        through.id,
        through.other,
        through.amount_mm
    );

    // What the geometry pass costs at the size this engine runs: 8 zones x 16
    // bodies, 4 walls each. The body list is built once, so the difference
    // between the two arms is the geometry pass and nothing else.
    let mut roomy = World::new(2_000);
    for zone in 1..=8 {
        for i in 0..16 {
            roomy.spawn(zone, cube([i * 400, 100, 0], 100), [0, 0, 0], 1);
        }
        for w in 0..4 {
            let x = w * 2_000;
            roomy.add_static(
                zone,
                Aabb::new([x - 100, 0, 2_000], [x + 100, 3_000, 3_000]),
            );
        }
    }
    let bodies = bodies_of(&roomy);
    let geometry = statics_of(&roomy);
    let bench = |statics: &[StaticBody]| {
        // Best of five rounds; a single round on a desktop is ±3 µs of noise, which
        // is the whole effect being measured.
        let mut best = f64::MAX;
        for _ in 0..5 {
            let runs = 2_000;
            let started = Instant::now();
            for _ in 0..runs {
                std::hint::black_box(check_with(&bodies, statics, None, &config));
            }
            best = best.min(started.elapsed().as_secs_f64() * 1e6 / runs as f64);
        }
        best
    };
    let without = bench(&[]);
    let with = bench(&geometry);
    println!(
        "128 bodies: {without:.1} us without geometry, {with:.1} us with {} boxes (+{:.2} us)",
        geometry.len(),
        with - without
    );
}
