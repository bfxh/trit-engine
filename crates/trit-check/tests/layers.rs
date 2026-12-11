//! Collision layers in the check set.
//!
//! The solver stopped reacting across layers in M1.78; the checker has to agree,
//! or every bullet that correctly passes a wall becomes a reported
//! interpenetration and the report stops being read. Three claims:
//!
//! 1. two overlapping bodies that ignore each other are not an interpenetration;
//! 2. a body inside geometry it ignores is not a static overlap;
//! 3. `check_world` carries the world's filters into the check, so the two
//!    layers cannot drift apart.

use trit_check::{check_with, check_world, Body, CheckConfig, Kind, Point, StaticBody};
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

#[test]
fn overlapping_bodies_on_ignored_layers_are_clean() {
    let a = Body::new(1, 7, Point::new(0, 500, 0), 300).with_filter(BULLET, 1);
    let b = Body::new(2, 7, Point::new(100, 500, 0), 300).with_filter(WALL, u16::MAX);
    let report = check_with(&[a, b], &[], None, &CheckConfig::default());
    assert_eq!(
        report.count(Kind::Interpenetration),
        0,
        "{}",
        report.summary()
    );

    // Same boxes without filters: the pair is seen.
    let a = Body::new(1, 7, Point::new(0, 500, 0), 300);
    let b = Body::new(2, 7, Point::new(100, 500, 0), 300);
    let report = check_with(&[a, b], &[], None, &CheckConfig::default());
    assert_eq!(report.count(Kind::Interpenetration), 1);
}

#[test]
fn a_bullet_inside_a_wall_it_ignores_is_clean() {
    let bullet = Body::new(1, 7, Point::new(0, 500, 0), 100).with_filter(BULLET, 1);
    let wall = StaticBody::new(9, 7, cube([0, 500, 0], 500)).with_filter(WALL, u16::MAX);
    let report = check_with(&[bullet], &[wall], None, &CheckConfig::default());
    assert_eq!(report.count(Kind::StaticOverlap), 0, "{}", report.summary());
    assert_eq!(report.static_pairs(), 0, "the pair is not even counted");
}

#[test]
fn check_world_carries_the_world_filters() {
    let mut world = World::new(2_000);
    // Both the geometry and the body are placed where they share volume; only
    // the layers keep them apart.
    world.add_static_filtered(7, cube([0, 500, 0], 500), WALL, u16::MAX);
    world.spawn_filtered(7, cube([0, 500, 0], 100), [0; 3], 1, BULLET, 1);

    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(report.count(Kind::StaticOverlap), 0, "{}", report.summary());

    let bullet = world
        .zone(7)
        .unwrap()
        .bodies()
        .iter()
        .map(|b| b.id)
        .next()
        .unwrap();
    world.set_body_filter(7, bullet, WALL, u16::MAX);
    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(report.count(Kind::StaticOverlap), 1, "{}", report.summary());
}
