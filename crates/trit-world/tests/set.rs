//! A set ticks several worlds as one game tick, without merging their spaces.
//!
//! The contract: one `tick` advances every scene exactly once, the ledger is the
//! sum of what the scenes did, and two scenes at the same coordinates are still
//! two different games — bodies in one never touch bodies in the other.

use trit_spatial::Aabb;
use trit_world::{World, WorldSet};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn a_set_ticks_every_scene_exactly_once() {
    let mut set = WorldSet::new();
    for _ in 0..3 {
        let index = set.add_scene(2_000);
        let world = set.get_mut(index).expect("scene");
        world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
        world.spawn(1, cube([400, 100, 0], 100), [0, 0, 0], 1);
    }
    let stats = set.tick(16_666_667);
    assert_eq!(stats.scenes, 3);
    assert_eq!(stats.zones, 3);
    assert_eq!(stats.ticks, 1);
    assert_eq!(stats.bodies, 6);
    assert_eq!(stats.solver.bodies, 6);
    assert_eq!(set.ticks(), 1);
    for world in set.worlds() {
        assert_eq!(world.ticks(), 1, "one set tick is one scene tick");
    }
    set.tick(16_666_667);
    assert_eq!(set.ticks(), 2);
    assert_eq!(set.last_stats().expect("stats").ticks, 2);
}

#[test]
fn an_empty_set_still_counts_its_ticks() {
    let mut set = WorldSet::new();
    let stats = set.tick(16_666_667);
    assert_eq!(stats.scenes, 0);
    assert_eq!(stats.zones, 0);
    assert_eq!(stats.bodies, 0);
    assert_eq!(set.ticks(), 1);
    assert!(set.is_empty());
}

#[test]
fn scenes_at_the_same_coordinates_do_not_touch() {
    // One body per scene, both at the origin: if the set merged spaces, the two
    // would overlap and the solver would have something to push. It must not.
    let mut set = WorldSet::new();
    for _ in 0..2 {
        let index = set.add_scene(2_000);
        let world = set.get_mut(index).expect("scene");
        world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    }
    let stats = set.tick(16_666_667);
    assert_eq!(
        stats.solver.pushed, 0,
        "a body in one scene never pushes one in another"
    );
    for scene in 0..2 {
        let world = set.get(scene).expect("scene");
        assert_eq!(world.body_count(), 1);
        assert_eq!(world.zone_solve(1).expect("zone 1").pushed, 0);
    }
}

#[test]
fn adopting_a_world_keeps_its_history() {
    let mut world = World::new(2_000);
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    world.tick(16_666_667);
    let mut set = WorldSet::new();
    assert_eq!(set.add(world), 0);
    assert_eq!(set.ticks(), 1, "the set clock covers the adopted history");
    assert_eq!(set.get(0).expect("scene").ticks(), 1);
    let stats = set.tick(16_666_667);
    assert_eq!(set.ticks(), 2);
    assert_eq!(set.get(0).expect("scene").ticks(), 2);
    assert_eq!(stats.bodies, 1);
}

#[test]
fn removing_a_scene_shifts_the_rest_without_rewinding_the_clock() {
    let mut set = WorldSet::new();
    for bodies in 1..=3 {
        let index = set.add_scene(2_000);
        let world = set.get_mut(index).expect("scene");
        for i in 0..bodies {
            world.spawn(1, cube([i * 400, 100, 0], 100), [0, 0, 0], 1);
        }
    }
    set.tick(16_666_667);
    let removed = set.remove(1).expect("scene 1");
    assert_eq!(removed.body_count(), 2);
    assert_eq!(removed.ticks(), 1);
    assert_eq!(set.len(), 2);
    assert_eq!(set.get(0).expect("first").body_count(), 1);
    assert_eq!(set.get(1).expect("second").body_count(), 3);
    assert!(set.remove(9).is_none());
    assert_eq!(set.ticks(), 1, "removal does not rewind the loop clock");

    set.tick(16_666_667);
    assert_eq!(set.ticks(), 2);
    assert_eq!(set.get(0).expect("first").ticks(), 2);
    assert_eq!(set.get(1).expect("second").ticks(), 2);
    assert_eq!(removed.ticks(), 1, "a removed world keeps its own history");
}
