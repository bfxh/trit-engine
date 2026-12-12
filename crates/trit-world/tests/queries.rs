//! Queries answer "what is here" and "what does this ray hit" from the same
//! grids the tick maintains, without waiting for a tick.

use trit_spatial::Aabb;
use trit_world::{Capsule, HitTarget, Ray, World, LAYER_DEFAULT};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn box3(min: [i64; 3], max: [i64; 3]) -> Aabb {
    Aabb::new(min, max)
}

#[test]
fn overlap_separates_bodies_from_statics() {
    let mut world = World::new(1_000);
    let wall = world.add_static(0, box3([500, -500, -500], [600, 500, 500]));
    let body = world.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);

    let around_body = world.overlaps(0, cube([0, 0, 0], 60));
    assert_eq!(around_body.bodies, vec![body]);
    assert!(around_body.statics.is_empty());

    let around_wall = world.overlaps(0, box3([450, -10, -10], [700, 10, 10]));
    assert!(around_wall.bodies.is_empty(), "body ends at x = 50");
    assert_eq!(around_wall.statics, vec![wall]);

    let both = world.overlaps(0, box3([-100, -100, -100], [700, 100, 100]));
    assert_eq!(both.bodies, vec![body]);
    assert_eq!(both.statics, vec![wall]);
    assert!(!both.is_empty());
}

#[test]
fn overlap_does_not_cross_zones() {
    let mut world = World::new(1_000);
    world.add_static(1, box3([0, -10, -10], [10, 10, 10]));
    world.spawn(1, cube([0, 0, 0], 50), [0, 0, 0], 1);

    let zone_zero = world.overlaps(0, box3([-100, -100, -100], [100, 100, 100]));
    assert!(zone_zero.is_empty());
    assert_eq!(zone_zero.zone, 0);

    let unknown = world.overlaps(7, cube([0, 0, 0], 100));
    assert!(unknown.is_empty());
    assert_eq!(unknown.zone, 7);
}

#[test]
fn raycast_returns_the_nearest_body_and_static() {
    let mut world = World::new(1_000);
    let body = world.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);
    let wall = world.add_static(0, box3([200, -500, -500], [300, 500, 500]));

    let forward = Ray::new([-1_000, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &forward, 5_000.0).expect("body first");
    assert_eq!(hit.target, HitTarget::Body(body));
    assert!((hit.t - 950.0).abs() < 1e-3, "t = {}", hit.t);

    let backward = Ray::new([1_000, 0, 0], [-1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &backward, 5_000.0).expect("wall first");
    assert_eq!(hit.target, HitTarget::Static(wall));
    assert!((hit.t - 700.0).abs() < 1e-3, "t = {}", hit.t);
}

#[test]
fn raycast_respects_max_t_and_unknown_zones() {
    let mut world = World::new(1_000);
    world.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);
    let ray = Ray::new([-1_000, 0, 0], [1.0, 0.0, 0.0]);
    assert!(
        world.raycast(0, &ray, 500.0).is_none(),
        "body starts at 950"
    );
    assert!(world.raycast(9, &ray, 5_000.0).is_none());
}

#[test]
fn raycast_sees_a_static_before_any_tick() {
    let mut world = World::new(1_000);
    let wall = world.add_static(0, box3([200, -500, -500], [300, 500, 500]));
    let ray = Ray::new([-1_000, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world
        .raycast(0, &ray, 5_000.0)
        .expect("the static grid is live");
    assert_eq!(hit.target, HitTarget::Static(wall));
    assert!((hit.t - 1_200.0).abs() < 1e-3, "t = {}", hit.t);
}

#[test]
fn despawn_removes_the_body_from_queries_without_a_tick() {
    let mut world = World::new(1_000);
    let body = world.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);
    assert_eq!(world.overlaps(0, cube([0, 0, 0], 60)).bodies, vec![body]);
    assert!(world.despawn(0, body));
    assert!(
        world.overlaps(0, cube([0, 0, 0], 60)).bodies.is_empty(),
        "the grid must not keep the dead box"
    );
    let ray = Ray::new([-1_000, 0, 0], [1.0, 0.0, 0.0]);
    assert!(world.raycast(0, &ray, 5_000.0).is_none());
}

#[test]
fn raycast_follows_a_body_after_a_tick() {
    let mut world = World::new(1_000);
    let body = world.spawn(0, cube([0, 0, 0], 50), [100_000, 0, 0], 1);
    world.tick(1_000_000); // 1 ms at 100 m/s = 100 mm
    let moved = world.bodies().find(|b| b.id == body).expect("body");
    assert_eq!(moved.center_mm[0], 100);

    let ray = Ray::new([-1_000, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &ray, 5_000.0).expect("moved body");
    assert_eq!(hit.target, HitTarget::Body(body));
    assert!((hit.t - 1_050.0).abs() < 1e-3, "t = {}", hit.t);
}

#[test]
fn overlap_tests_a_capsule_body_by_its_rounded_shape() {
    let mut world = World::new(1_000);
    let capsule = Capsule::new(100, 300);
    let body =
        world.spawn_capsule_filtered(0, [0, 0, 0], capsule, [0; 3], 1, LAYER_DEFAULT, u16::MAX);

    // The query is inside the capsule's envelope but 133 mm from its top
    // hemisphere: an AABB overlap, not a shape overlap.
    let corner = world.overlaps(0, box3([80, 370, 80], [95, 390, 95]));
    assert!(corner.bodies.is_empty(), "corner query hit the envelope");

    let cylinder = world.overlaps(0, box3([80, 0, 0], [95, 10, 10]));
    assert_eq!(cylinder.bodies, vec![body]);
}

#[test]
fn raycast_tests_a_capsule_body_by_its_rounded_shape() {
    let mut world = World::new(1_000);
    let capsule = Capsule::new(100, 300);
    let body =
        world.spawn_capsule_filtered(0, [0, 0, 0], capsule, [0; 3], 1, LAYER_DEFAULT, u16::MAX);
    let wall = world.add_static(0, box3([500, -1_000, -1_000], [600, 1_000, 1_000]));

    // y = 390, z = 95 is inside the envelope (top 400, side 100) but the
    // closest point on the top hemisphere is 131 mm away. The ray must reach
    // the wall behind it, not stop at the envelope.
    let corner = Ray::new([-1_000, 390, 95], [1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &corner, 5_000.0).expect("wall behind");
    assert_eq!(hit.target, HitTarget::Static(wall));
    assert!((hit.t - 1_500.0).abs() < 1e-3, "t = {}", hit.t);

    let cylinder = Ray::new([-1_000, 0, 95], [1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &cylinder, 5_000.0).expect("capsule side");
    assert_eq!(hit.target, HitTarget::Body(body));
    assert!((hit.t - 968.78).abs() < 0.05, "t = {}", hit.t);
}

#[test]
fn a_capsule_query_tests_a_box_by_the_round_shape() {
    let mut world = World::new(1_000);
    let corner = world.spawn(0, cube([80, 370, 80], 10), [0; 3], 1);
    let side = world.spawn(0, cube([80, 0, 0], 10), [0; 3], 1);

    let hit = world.overlaps_capsule(0, [0, 0, 0], Capsule::new(100, 300));
    assert_eq!(hit.bodies, vec![side]);
    assert!(
        !hit.bodies.contains(&corner),
        "the envelope corner is not a hit"
    );
}

#[test]
fn a_capsule_query_tests_a_capsule_by_the_segment_gap() {
    let mut world = World::new(1_000);
    let body = world.spawn_capsule_filtered(
        0,
        [180, 290, 0],
        Capsule::new(100, 100),
        [0; 3],
        1,
        LAYER_DEFAULT,
        u16::MAX,
    );

    // The envelopes overlap at x 90..100, y 190..200, but the segments are
    // sqrt(180^2 + 90^2) = 201.2 mm apart against a 200 mm reach.
    let corner = world.overlaps_capsule(0, [0, 0, 0], Capsule::new(100, 100));
    assert!(corner.bodies.is_empty(), "the envelope corner is not a hit");

    let hit = world.overlaps_capsule(0, [100, 180, 0], Capsule::new(100, 100));
    assert_eq!(hit.bodies, vec![body]);
}

#[test]
fn a_capsule_query_honours_layers() {
    let mut world = World::new(1_000);
    let ignored =
        world.spawn_capsule_filtered(0, [0, 0, 0], Capsule::new(100, 100), [0; 3], 1, 0b01, 0b10);
    let seen =
        world.spawn_capsule_filtered(0, [80, 0, 0], Capsule::new(100, 100), [0; 3], 1, 0b10, 0b01);

    let all = world.overlaps_capsule(0, [0, 0, 0], Capsule::new(100, 100));
    assert_eq!(all.bodies, vec![ignored, seen]);

    let filtered =
        world.overlaps_capsule_filtered(0, [0, 0, 0], Capsule::new(100, 100), 0b01, 0b10);
    assert_eq!(filtered.bodies, vec![seen]);
}

#[test]
fn a_capsule_query_tests_static_boxes_and_capsules_by_shape() {
    let mut world = World::new(1_000);
    let corner_box = world.add_static(0, box3([80, 370, 80], [95, 390, 95]));
    let side_box = world.add_static(0, box3([80, 0, 0], [95, 10, 10]));
    let capsule_wall = world.add_static_capsule_asset(0, [180, 290, 0], Capsule::new(100, 100), 0);

    let side = world.overlaps_capsule(0, [0, 0, 0], Capsule::new(100, 100));
    assert_eq!(side.statics, vec![side_box]);

    let cap = world.overlaps_capsule(0, [100, 180, 0], Capsule::new(100, 100));
    assert!(cap.statics.contains(&capsule_wall));
    assert!(!cap.statics.contains(&corner_box));
}
