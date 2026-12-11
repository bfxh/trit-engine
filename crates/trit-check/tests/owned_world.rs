//! The checker sees the world the loop owns.
//!
//! Four claims, all of them about the bridge rather than the checks themselves:
//! a clean world stays clean, two overlapping bodies report the depth, a body that
//! moved several widths in one tick is caught, and zone ids keep two zones at the
//! same coordinates from being compared as if they shared a space.

use trit_check::{bodies_of, check_world, CheckConfig, Kind};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// A row of cubes sitting on the ground (centre y = half, so the bottom is 0).
fn row(count: i64) -> World {
    let mut world = World::new(2_000);
    for i in 0..count {
        world.spawn(7, cube([i * 400, 100, 0], 100), [0, 0, 0], 1);
    }
    world
}

#[test]
fn a_clean_world_produces_no_findings() {
    let world = row(8);
    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(report.bodies(), 8);
    assert!(report.is_clean(), "{}", report.summary());
    assert_eq!(bodies_of(&world).len(), 8);
}

#[test]
fn overlapping_bodies_report_the_penetration_depth() {
    let mut world = World::new(2_000);
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    world.spawn(1, cube([150, 100, 0], 100), [0, 0, 0], 1);
    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(
        report.count(Kind::Interpenetration),
        1,
        "{}",
        report.summary()
    );
    let finding = &report.findings()[0];
    assert_eq!(finding.amount_mm, 50, "x overlap 200 - 150");
}

#[test]
fn a_body_that_moved_several_widths_in_one_tick_is_caught() {
    let mut world = World::new(2_000);
    let id = world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    // 100 000 mm/s for 16.7 ms ≈ 1 666 mm, eight body widths.
    world.set_velocity(1, id, [100_000, 0, 0]);
    world.tick(16_666_666);

    let report = check_world(&world, None, &CheckConfig::default());
    let body = world.zone(1).expect("zone").body(id).expect("body");
    assert!(
        body.center_mm[0] > 1_000,
        "body moved {}",
        body.center_mm[0]
    );
    assert_eq!(report.count(Kind::Tunneling), 1, "{}", report.summary());
}

#[test]
fn zone_ids_keep_spaces_apart() {
    let mut world = World::new(2_000);
    // Same coordinates, two zones: overlapping in world space, but a body in zone
    // 1 is never compared with a body in zone 2.
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    world.spawn(2, cube([0, 100, 0], 100), [0, 0, 0], 1);

    let bodies = bodies_of(&world);
    let spaces: Vec<u64> = bodies.iter().map(|body| body.space).collect();
    assert_eq!(spaces, vec![1, 2], "zone id is the space");

    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(
        report.count(Kind::Interpenetration),
        0,
        "{}",
        report.summary()
    );
    assert_eq!(report.cross_space_pairs(), 1);
}

#[test]
fn a_body_at_rest_has_no_previous_position() {
    let world = row(2);
    for body in bodies_of(&world) {
        assert!(body.prev_center_mm.is_none());
    }
}

#[test]
fn a_thin_slab_is_checked_as_the_cube_that_fits_inside_it() {
    // The adapter keeps the smallest half-extent; this is the documented
    // limitation, pinned so it cannot change silently.
    let mut world = World::new(2_000);
    let slab = Aabb::new([-500, 0, -500], [500, 20, 500]);
    world.spawn(1, slab, [0, 0, 0], 1);
    let bodies = bodies_of(&world);
    assert_eq!(bodies[0].half_mm, 10);
}
