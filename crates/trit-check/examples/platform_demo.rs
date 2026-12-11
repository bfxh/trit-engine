//! Three game-shaped facts the engine could not say before M1.78–M1.80:
//! layers, level bounds, and a platform that carries a rider.
//!
//! 1. a bullet passes a wall it ignores, and the checker agrees (no
//!    interpenetration, no static overlap) — the solver and the report use one
//!    rule, not two;
//! 2. a body walks off the edge: `out-of-bounds`, and the gate names it;
//! 3. a lift carries the body standing on it, and the same tick records no sweep
//!    for the rider — being carried is not being run over.
//!
//! Run: `cargo run --release -p trit-check --example platform_demo`

use trit_check::{check_world, CheckConfig, Gate, Kind};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

const WALL: u16 = 2;
const BULLET: u16 = 4;

fn main() {
    let config = CheckConfig::default();

    // 1. Layers: the bullet ignores the wall's layer, so it is not in the wall
    //    even though the two boxes share volume for one tick.
    let mut world = World::new(2_000);
    world.add_static_filtered(7, cube([0, 500, 0], 500), WALL, u16::MAX);
    world.spawn_filtered(7, cube([0, 500, 0], 100), [0; 3], 1, BULLET, 1);
    let report = check_world(&world, None, &config);
    println!(
        "bullet inside a wall it ignores: static-overlap x{} (static pairs {})",
        report.count(Kind::StaticOverlap),
        report.static_pairs()
    );

    // 2. Bounds: a body 400 mm past the edge.
    world.set_bounds(
        7,
        Some(Aabb::new([-1_000, 0, -1_000], [1_000, 2_000, 1_000])),
    );
    world.spawn(7, cube([1_300, 500, 0], 100), [0; 3], 1);
    world.tick(8_333_333);
    let report = check_world(&world, None, &config);
    println!(
        "body past the edge: out-of-bounds x{} ({} mm out)",
        report.count(Kind::OutOfBounds),
        report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::OutOfBounds)
            .map_or(0, |f| f.amount_mm)
    );
    let mut gate = Gate::default();
    println!("gate: {}", gate.judge(&world).name());

    // 3. A lift: the slab's top at y = 40, the body standing flush on it.
    let mut world = World::new(1_000);
    let body = world.spawn(7, cube([0, 140, 0], 100), [0; 3], 1);
    world.add_platform(
        7,
        Aabb::new([-100, 0, -100], [100, 40, 100]),
        [0, 1_000, 0],
        1,
        u16::MAX,
    );
    world.tick(100_000_000);
    let carried = world.zone(7).unwrap().body(body).unwrap().aabb();
    println!(
        "lift after 100 ms at 1 m/s: body bottom {} mm, platform top {} mm, sweeps {}",
        carried.min[1],
        world.zone(7).unwrap().statics()[0].aabb().max[1],
        world.static_sweeps().len()
    );

    // The same tick without the carry would be a sweep: prove the record still
    // works when the platform passes through something it cannot carry.
    let mut world = World::new(1_000);
    let body = world.spawn(7, cube([0, 300, 0], 100), [0; 3], 1);
    world.add_platform(
        7,
        Aabb::new([-100, 0, -100], [100, 40, 100]),
        [0, 2_000, 0],
        1,
        u16::MAX,
    );
    world.tick(250_000_000);
    println!(
        "platform through a body: sweeps x{}, first contact after {} mm",
        world.static_sweeps().len(),
        world.static_sweeps()[0].travelled_mm
    );
    let report = check_world(&world, None, &config);
    println!(
        "check after the pass: static-sweep x{}, interpenetration x{}",
        report.count(Kind::StaticSweep),
        report.count(Kind::Interpenetration)
    );
    assert!(body != 0);
}
