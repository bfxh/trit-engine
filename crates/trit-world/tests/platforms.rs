//! Moving platforms: the first thing in the world that moves without being
//! pushed, and the first that carries something.
//!
//! Five claims:
//!
//! 1. a body standing on a platform is lifted by exactly the platform's delta;
//! 2. the same body is carried sideways;
//! 3. a body not standing on it is not carried;
//! 4. a platform that sweeps through a body records the crossing — being carried
//!    is not the same as being run over;
//! 5. a plain static box cannot be given a velocity, and removing the box
//!    removes the platform.

use trit_spatial::{Aabb, Capsule};
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// A 200 x 40 x 200 platform with its top at y = 40.
fn slab() -> Aabb {
    Aabb::new([-100, 0, -100], [100, 40, 100])
}

/// A 200 mm cube standing flush on the slab.
fn rider() -> Aabb {
    cube([0, 140, 0], 100)
}

fn body_aabb(world: &World, id: u64) -> Aabb {
    world.zone(7).unwrap().body(id).unwrap().aabb()
}

#[test]
fn a_rider_is_lifted_by_the_platform_delta() {
    let mut world = World::new(1_000);
    let body = world.spawn(7, rider(), [0; 3], 1);
    world.add_platform(7, slab(), [0, 1_000, 0], 1, u16::MAX);
    // 100 ms at 1 m/s: 100 mm up.
    world.tick(100_000_000);
    let aabb = body_aabb(&world, body);
    assert_eq!(aabb.min[1], 140, "bottom follows the platform top");
    assert_eq!(aabb.center()[1], 240);
}

#[test]
fn a_rider_is_carried_sideways() {
    let mut world = World::new(1_000);
    let body = world.spawn(7, rider(), [0; 3], 1);
    world.add_platform(7, slab(), [500, 0, 0], 1, u16::MAX);
    world.tick(1_000_000_000);
    let aabb = body_aabb(&world, body);
    assert_eq!(aabb.center()[0], 500);
    assert_eq!(aabb.min[1], 40, "still standing on the slab");
}

#[test]
fn a_body_above_the_platform_is_not_carried() {
    let mut world = World::new(1_000);
    let body = world.spawn(7, cube([0, 1_000, 0], 100), [0; 3], 1);
    world.add_platform(7, slab(), [500, 0, 0], 1, u16::MAX);
    world.tick(1_000_000_000);
    assert_eq!(body_aabb(&world, body).center()[0], 0);
}

#[test]
fn a_platform_that_runs_a_body_over_records_the_sweep() {
    let mut world = World::new(1_000);
    let body = world.spawn(7, cube([0, 300, 0], 100), [0; 3], 1);
    // The slab is 40 mm tall at y 0..40 and moves up through the body's 200..400.
    world.add_platform(7, slab(), [0, 2_000, 0], 1, u16::MAX);
    world.tick(250_000_000);
    assert_eq!(body_aabb(&world, body).center()[1], 300, "not carried");
    let sweeps = world.static_sweeps();
    assert_eq!(sweeps.len(), 1, "{sweeps:?}");
    assert_eq!(sweeps[0].body, body);
    assert!(sweeps[0].travelled_mm > 0);
}

#[test]
fn only_platforms_move_and_removal_forgets_them() {
    let mut world = World::new(1_000);
    let wall = world.add_static(7, slab());
    assert!(!world.set_platform_velocity(wall, [1_000, 0, 0]));
    let platform = world.add_platform(7, slab(), [1_000, 0, 0], 1, u16::MAX);
    assert!(world.platform(platform).is_some());
    assert!(world.set_platform_velocity(platform, [0, 0, 1_000]));
    assert!(world.remove_static(7, platform));
    assert!(world.platform(platform).is_none());
}

#[test]
fn a_capsule_standing_on_its_bottom_point_is_lifted() {
    let mut world = World::new(1_000);
    // Radius 100, half height 100: the envelope bottom is centre_y - 200.
    // Centre 240 puts the bottom exactly on the slab's y = 40 top.
    let body = world.spawn_capsule_filtered(
        7,
        [0, 240, 0],
        Capsule::new(100, 100),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    world.add_platform(7, slab(), [0, 1_000, 0], 1, u16::MAX);
    world.tick(100_000_000);

    let aabb = body_aabb(&world, body);
    assert!(
        (140..=142).contains(&aabb.min[1]),
        "bottom follows the platform top, got {}",
        aabb.min[1]
    );
    assert!((340..=342).contains(&aabb.center()[1]));
    assert!(
        world.static_sweeps().is_empty(),
        "a carried capsule is not a crossing: {:?}",
        world.static_sweeps()
    );
}

#[test]
fn a_capsule_leaning_past_the_edge_is_not_carried() {
    let mut world = World::new(1_000);
    // Centre x = 140 is outside the slab's x = -100..100, but the capsule
    // envelope reaches x = 40..240, so the old footprint test saw an overlap.
    // The real closest point is the slab's top corner at (100, 40): 107.7 mm
    // away from the bottom sphere's centre, more than the 100 mm radius.
    let body = world.spawn_capsule_filtered(
        7,
        [140, 240, 0],
        Capsule::new(100, 100),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    world.add_platform(7, slab(), [500, 0, 0], 1, u16::MAX);
    world.tick(1_000_000_000);

    assert_eq!(
        body_aabb(&world, body).center()[0],
        140,
        "the capsule is leaning past the top face, not standing on it"
    );
}
