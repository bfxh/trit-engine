//! Two game checks that are not "two boxes overlap": the camera inside a wall,
//! and a body that keeps asking to move and keeps not moving.
//!
//! Also prints the flush case that made `stuck` possible to test: a body spawned
//! exactly on a wall face used to walk through it, because the sweep reported
//! zero time and the mover treated that as "nothing in the way".
//!
//! Run: `cargo run --release -p trit-check --example stuck_demo`

use trit_check::{check_world, Camera, CheckConfig, Kind, Point};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn main() {
    let config = CheckConfig::default();

    // 1. Camera inside a wall: the eye is a point, the wall's nearest face is
    //    400 mm away.
    let mut world = World::new(1_000);
    world.add_static(7, cube([0, 1_500, 0], 500));
    let camera = Camera {
        space: 7,
        eye_mm: Point::new(100, 1_500, 0),
    };
    let report = check_world(&world, Some(&camera), &config);
    println!(
        "camera inside a wall: camera-inside x{} ({} mm to the nearest face)",
        report.count(Kind::CameraInside),
        report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::CameraInside)
            .map_or(0, |f| f.amount_mm)
    );

    // 2. Stuck: a body spawned flush against the wall, holding a key into it.
    let mut world = World::new(2_000);
    world.add_static(7, cube([3_000, 500, 0], 250));
    let body = world.spawn(7, cube([2_450, 300, 0], 300), [0; 3], 1);
    for tick in 1..=config.stuck_ticks + 5 {
        assert!(world.set_velocity(7, body, [60_000, 0, 0]));
        world.tick(100_000_000);
        if tick == config.stuck_ticks - 1 || tick == config.stuck_ticks {
            println!(
                "tick {tick}: stuck for {} ticks",
                world.zone(7).unwrap().body(body).unwrap().stuck_ticks
            );
        }
    }
    let report = check_world(&world, None, &config);
    println!(
        "check after half a second: stuck x{}, floating x{}",
        report.count(Kind::Stuck),
        report.count(Kind::Floating)
    );

    // 3. The regression this uncovered: the same flush body used to pass the wall
    //    in one 6 m tick. It now reports zero progress on every tick.
    let body_now = world.zone(7).unwrap().body(body).unwrap().aabb();
    println!(
        "flush body after {} ticks: x {}..{} (wall face 2750)",
        config.stuck_ticks + 5,
        body_now.min[0],
        body_now.max[0]
    );
}
