//! The checker sees the world the loop owns.
//!
//! Four claims, all of them about the bridge rather than the checks themselves:
//! a clean world stays clean, two overlapping bodies report the depth, a body that
//! moved several widths in one tick is caught, and zone ids keep two zones at the
//! same coordinates from being compared as if they shared a space.

use trit_check::{bodies_of, check_world, CheckConfig, Checker, Kind};
use trit_spatial::{Aabb, Capsule};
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
fn a_thin_slab_keeps_all_three_half_extents() {
    // The bridge used to fold every box into the cube of its smallest
    // half-extent. A 1000 x 20 x 1000 slab became 20 x 20 x 20, so a body
    // standing on its far edge was invisible.
    let mut world = World::new(2_000);
    let slab = Aabb::new([-500, 0, -500], [500, 20, 500]);
    world.spawn(1, slab, [0, 0, 0], 1);
    let bodies = bodies_of(&world);
    assert_eq!(bodies[0].half_mm, [500, 10, 500]);
    assert_eq!(bodies[0].aabb(), slab);
}

fn zoned_world(zones: u64, per_zone: i64) -> World {
    let mut world = World::new(2_000);
    for zone in 0..zones {
        for i in 0..per_zone {
            world.spawn(zone, cube([i * 400, 100, 0], 100), [0, 0, 0], 1);
        }
    }
    world
}

#[test]
fn the_checker_reuses_its_scratch() {
    let world = zoned_world(4, 2);
    let mut checker = Checker::new();
    checker.observe(&world, None, &CheckConfig::default());
    let capacity = checker.scratch_capacity();
    for _ in 0..50 {
        checker.observe(&world, None, &CheckConfig::default());
    }
    assert_eq!(checker.scratch_capacity(), capacity, "capacity grew");
    assert!(capacity >= world.body_count());
    assert_eq!(checker.full_sweeps(), 51);
    assert_eq!(checker.cycles(), 51);
}

#[test]
fn rotating_check_visits_each_zone_once_per_cycle() {
    let world = zoned_world(4, 2);
    let mut checker = Checker::new();
    for _ in 0..8 {
        checker.observe_next(&world, None, &CheckConfig::default());
    }
    assert_eq!(checker.zone_checks(), 8);
    assert_eq!(checker.cycles(), 2);
    assert_eq!(checker.cursor(), 0);
    assert!(checker.health().is_clean());
}

#[test]
fn a_defect_is_caught_on_its_zone_turn() {
    let mut world = zoned_world(4, 2);
    world.spawn(2, cube([0, 100, 3_000], 100), [0, 0, 0], 1);
    world.spawn(2, cube([150, 100, 3_000], 100), [0, 0, 0], 1);

    let mut checker = Checker::new();
    let mut caught = None;
    for turn in 0..4 {
        let report = checker.observe_next(&world, None, &CheckConfig::default());
        let found = report.count(Kind::Interpenetration);
        if found > 0 && caught.is_none() {
            caught = Some(turn);
        }
        if turn < 2 {
            assert_eq!(found, 0, "turn {turn} saw zone {}", turn);
        }
    }
    assert_eq!(caught, Some(2), "zone 2 is audited on the third turn");
}

#[test]
fn a_whole_world_audit_sees_every_zone_at_once() {
    let mut world = zoned_world(4, 2);
    world.spawn(1, cube([0, 100, 3_000], 100), [0, 0, 0], 1);
    world.spawn(1, cube([150, 100, 3_000], 100), [0, 0, 0], 1);

    let mut checker = Checker::new();
    let report = checker.observe(&world, None, &CheckConfig::default());
    assert_eq!(report.count(Kind::Interpenetration), 1);
    assert_eq!(report.bodies(), world.body_count() as u64);
    assert_eq!(checker.zone_checks(), 4);
}

#[test]
fn rotating_check_on_an_empty_world_is_quiet() {
    let world = World::new(2_000);
    let mut checker = Checker::new();
    let report = checker.observe_next(&world, None, &CheckConfig::default());
    assert_eq!(report.bodies(), 0);
    assert_eq!(checker.zone_checks(), 0);
    assert!(checker.health().is_clean());
}
#[test]
fn the_world_bridge_carries_a_capsule_shape() {
    // Same corner geometry as the unit test, but the capsule comes from a real
    // world body: if the bridge folded it into a cube, the envelopes would
    // overlap by 10 mm and this would report an interpenetration.
    let mut world = World::new(2_000);
    world.spawn_capsule_filtered(
        1,
        [0, 450, 0],
        Capsule::new(150, 300),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    world.spawn(1, cube([220, 80, 220], 80), [0, 0, 0], 1);

    let bodies = bodies_of(&world);
    let capsule = bodies
        .iter()
        .find(|body| body.shape.is_capsule())
        .expect("the shape was lost at the bridge");
    assert_eq!(capsule.half_mm, [150; 3]);
    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(
        report.count(Kind::Interpenetration),
        0,
        "{}",
        report.summary()
    );
    assert!(report.is_clean(), "{}", report.summary());
}
