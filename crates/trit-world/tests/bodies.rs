//! Body placement and resize are explicit operations, not velocities.

use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn teleport_forgets_the_old_box_and_the_next_tick_starts_there() {
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([-5_000, -500, -5_000], [5_000, 0, 5_000]));
    let body = world.spawn(1, cube([0, 500, 0], 100), [0, 0, 0], 1);
    world.tick(1_000_000_000 / 120);

    assert!(world.teleport_body(1, body, [2_000, 500, 0]));
    let moved = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(moved.center_mm, [2_000, 500, 0]);
    assert_eq!(moved.prev_center_mm, [2_000, 500, 0]);

    // A velocity written after the teleport is applied from the new box, not
    // swept from the old one.
    world.set_velocity(1, body, [600, 0, 0]);
    world.tick(1_000_000_000 / 120);
    let after = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(after.center_mm[0], 2_005, "5 mm at 600 mm/s and 120 Hz");
    assert_eq!(after.center_mm[1], 500);
}

#[test]
fn resizing_keeps_the_feet_where_they_were() {
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([-5_000, -500, -5_000], [5_000, 0, 5_000]));
    let body = world.spawn(1, cube([0, 450, 0], 450), [0, 0, 0], 1);
    world.tick(1_000_000_000 / 120);

    assert!(world.set_body_half_keep_feet(1, body, [150, 250, 150]));
    let short = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(short.center_mm, [0, 250, 0]);
    assert_eq!(short.half_mm, [150, 250, 150]);
    assert_eq!(short.aabb().min[1], 0);

    assert!(world.set_body_half_keep_feet(1, body, [150, 450, 150]));
    let tall = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(tall.center_mm, [0, 450, 0]);
    assert_eq!(tall.aabb().min[1], 0);
}

#[test]
fn a_negative_resize_is_refused_without_touching_the_body() {
    let mut world = World::new(2_000);
    let body = world.spawn(1, cube([0, 450, 0], 450), [0, 0, 0], 1);
    assert!(!world.set_body_half_keep_feet(1, body, [150, -1, 150]));
    assert_eq!(
        world
            .zone(1)
            .and_then(|zone| zone.body(body))
            .unwrap()
            .half_mm,
        [450, 450, 450]
    );
}
