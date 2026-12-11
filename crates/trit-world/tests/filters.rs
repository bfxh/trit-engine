//! Collision layers: a pair reacts only when both sides' masks include the
//! other's layer.
//!
//! The solver already knew this (M1.78's `LayerFilter`); the world is where a
//! game actually places bodies, so this file is about the world-level claim:
//! filters survive spawning, ticking, moving a static box, and queries. Four
//! claims:
//!
//! 1. a body whose mask excludes a wall's layer passes through it;
//! 2. a body whose mask includes the wall is stopped, and the wall's own mask
//!    must include the body too;
//! 3. `overlaps_filtered` / `raycast_filtered` answer for a given layer, not for
//!    "everything the grid can see";
//! 4. moving a static box keeps its filter, so a sweeping door does not report a
//!    crossing of a body it cannot touch.

use trit_spatial::{Aabb, Ray};
use trit_world::World;

const WALL: u16 = 2;
const BULLET: u16 = 4;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// 100 ms at 60 m/s: 6 m, several times the wall.
const FLY: u64 = 100_000_000;

fn arena() -> (World, u64, u64) {
    let mut world = World::new(2_000);
    let body = world.spawn(7, cube([0, 500, 0], 300), [60_000, 0, 0], 1);
    let wall = world.add_static_filtered(7, cube([3_000, 500, 0], 250), WALL, u16::MAX);
    (world, body, wall)
}

#[test]
fn a_bullet_passes_a_wall_it_ignores() {
    let (mut world, body, _) = arena();
    assert!(world.set_body_filter(7, body, BULLET, 1));
    world.tick(FLY);
    let aabb = world.zone(7).unwrap().body(body).unwrap().aabb();
    assert!(aabb.min[0] > 3_000, "bullet stopped at {aabb:?}");
}

#[test]
fn a_body_the_wall_reacts_to_is_stopped() {
    let (mut world, body, _) = arena();
    assert!(world.set_body_filter(7, body, 1, u16::MAX));
    world.tick(FLY);
    let aabb = world.zone(7).unwrap().body(body).unwrap().aabb();
    assert!(aabb.max[0] <= 2_750, "body reached {aabb:?}");
}

#[test]
fn one_side_ignoring_is_not_enough() {
    // The bullet reacts to the wall, the wall does not react to the bullet.
    let mut world = World::new(2_000);
    let body = world.spawn_filtered(
        7,
        cube([0, 500, 0], 300),
        [60_000, 0, 0],
        1,
        BULLET,
        u16::MAX,
    );
    world.add_static_filtered(7, cube([3_000, 500, 0], 250), WALL, 1);
    world.tick(FLY);
    let aabb = world.zone(7).unwrap().body(body).unwrap().aabb();
    assert!(aabb.min[0] > 3_000, "bullet stopped at {aabb:?}");
}

#[test]
fn queries_answer_for_a_layer() {
    // A bullet body that only reacts to layer 1, and a wall on layer 2. A query
    // on the wall's layer sees the wall and not the bullet; the unfiltered query
    // sees both.
    let mut world = World::new(2_000);
    let bullet = world.spawn_filtered(7, cube([1_000, 500, 0], 300), [0; 3], 1, BULLET, 1);
    let wall = world.add_static_filtered(7, cube([3_000, 500, 0], 250), WALL, u16::MAX);

    let everything = world.overlaps(7, cube([1_000, 500, 0], 300));
    assert!(everything.bodies.contains(&bullet));
    let from_wall_side = world.overlaps_filtered(7, cube([1_000, 500, 0], 300), WALL, u16::MAX);
    assert!(from_wall_side.bodies.is_empty());

    let on_wall = world.overlaps(7, cube([3_000, 500, 0], 250));
    assert!(on_wall.statics.contains(&wall));
    let bullet_sees_wall = world.overlaps_filtered(7, cube([3_000, 500, 0], 250), BULLET, 1);
    assert!(bullet_sees_wall.statics.is_empty());

    let ray = Ray::new([-2_000, 500, 0], [1.0, 0.0, 0.0]);
    let first = world.raycast(7, &ray, 10_000.0).unwrap();
    assert_eq!(format!("{:?}", first.target), format!("Body({bullet})"));
    let wall_only = world
        .raycast_filtered(7, &ray, 10_000.0, WALL, u16::MAX)
        .unwrap();
    assert_eq!(format!("{:?}", wall_only.target), format!("Static({wall})"));
}

#[test]
fn moving_a_static_keeps_its_filter() {
    let mut world = World::new(2_000);
    let body = world.spawn_filtered(7, cube([0, 500, 0], 300), [0; 3], 1, BULLET, 1);
    let door = world.add_static_filtered(7, cube([-1_500, 500, 0], 250), WALL, u16::MAX);
    // From the left of the body to its right: a crossing for anything the door
    // can touch, nothing for a bullet.
    assert!(world.move_static(7, door, cube([1_500, 500, 0], 250)));
    world.tick(FLY);
    assert!(world.static_sweeps().is_empty());
    assert!(world
        .zone(7)
        .unwrap()
        .statics()
        .iter()
        .any(|wall| wall.id() == door && wall.layer() == WALL));
    let _ = body;
}
