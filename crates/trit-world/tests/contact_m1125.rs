//! M1.125: static side walls and sphere-sphere tangential contacts.
//!
//! The normal response and depenetration stay in `trit-sim`; these tests pin
//! only the extra tangential impulse that turns slip into spin.

use trit_spatial::{Aabb, Capsule};
use trit_world::World;

fn sphere(world: &mut World, center: [i64; 3], velocity: [i64; 3]) -> u64 {
    world.spawn_capsule_filtered(1, center, Capsule::new(100, 0), velocity, 1, 1, u16::MAX)
}

#[test]
fn sliding_along_a_static_side_wall_becomes_rolling() {
    let mut world = World::new(1_000);
    let wall = world.add_static(1, Aabb::new([500, -500, -500], [600, 500, 500]));
    assert_eq!(world.static_rolling_grip(wall), Some(1_000));
    let body = sphere(&mut world, [400, 0, 0], [0, 0, 1_000]);

    world.tick(100_000_000);

    let body = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(body.velocity_mm_s, [0, 0, 715], "{:?}", body.velocity_mm_s);
    assert_eq!(
        body.angular_velocity_mrad_s,
        [0, 7_125, 0],
        "{:?}",
        body.angular_velocity_mrad_s
    );
}

#[test]
fn a_frictionless_static_side_wall_leaves_the_sphere_sliding() {
    let mut world = World::new(1_000);
    let wall = world.add_static(1, Aabb::new([500, -500, -500], [600, 500, 500]));
    assert!(world.set_static_rolling_grip(1, wall, 0));
    let body = sphere(&mut world, [400, 0, 0], [0, 0, 1_000]);

    world.tick(100_000_000);

    let body = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(
        body.velocity_mm_s,
        [0, 0, 1_000],
        "{:?}",
        body.velocity_mm_s
    );
    assert_eq!(
        body.angular_velocity_mrad_s,
        [0, 0, 0],
        "{:?}",
        body.angular_velocity_mrad_s
    );
}

#[test]
fn two_spheres_exchange_tangential_momentum() {
    let mut world = World::new(1_000);
    let left = sphere(&mut world, [0, 0, 0], [0, 0, 1_000]);
    let right = sphere(&mut world, [200, 0, 0], [0; 3]);

    world.tick(100_000_000);

    let left = world
        .zone(1)
        .and_then(|zone| zone.body(left))
        .expect("left");
    let right = world
        .zone(1)
        .and_then(|zone| zone.body(right))
        .expect("right");
    assert_eq!(left.velocity_mm_s, [0, 0, 858], "{:?}", left.velocity_mm_s);
    assert_eq!(
        right.velocity_mm_s,
        [0, 0, 142],
        "{:?}",
        right.velocity_mm_s
    );
    assert_eq!(
        left.angular_velocity_mrad_s,
        [0, 3_550, 0],
        "{:?}",
        left.angular_velocity_mrad_s
    );
    assert_eq!(
        right.angular_velocity_mrad_s,
        [0, 3_550, 0],
        "{:?}",
        right.angular_velocity_mrad_s
    );
}

#[test]
fn a_fast_sphere_pair_uses_the_start_of_step_contact() {
    let mut world = World::new(1_000);
    let left = sphere(&mut world, [0, 0, 0], [0, 0, 5_000]);
    let right = sphere(&mut world, [200, 0, 0], [0, 0, 3_000]);

    world.tick(100_000_000);

    let left = world
        .zone(1)
        .and_then(|zone| zone.body(left))
        .expect("left");
    let right = world
        .zone(1)
        .and_then(|zone| zone.body(right))
        .expect("right");
    assert_eq!(
        left.velocity_mm_s,
        [0, 0, 4_715],
        "{:?}",
        left.velocity_mm_s
    );
    assert_eq!(
        right.velocity_mm_s,
        [0, 0, 3_285],
        "{:?}",
        right.velocity_mm_s
    );
    assert_eq!(
        left.angular_velocity_mrad_s,
        [0, 7_125, 0],
        "{:?}",
        left.angular_velocity_mrad_s
    );
    assert_eq!(
        right.angular_velocity_mrad_s,
        [0, 7_125, 0],
        "{:?}",
        right.angular_velocity_mrad_s
    );
}
