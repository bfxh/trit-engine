//! Incremental broad phase: a tick that moves nothing skips the grid rebuild.

use trit_spatial::Aabb;
use trit_world::World;

fn box_at(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn resting_scene_skips_the_grid_rebuild() {
    let mut world = World::new(500);
    world.add_static(7, box_at([900, 0, 0], 100)); // inner face at x = 800
    let id = world.spawn(7, box_at([0, 0, 0], 100), [1_000, 0, 0], 1);

    // The first tick always builds the grid.
    let first = world.tick(16_666_666);
    assert_eq!(first.grid_rebuilds, 1);
    assert_eq!(world.grid_rebuilds(), 1);

    // Run until the body reaches the wall and stops moving.
    let mut last_center = world.zone(7).unwrap().body(id).unwrap().center_mm;
    let mut rebuilds_while_moving = 0u64;
    for _ in 0..200 {
        let stats = world.tick(16_666_666);
        let center = world.zone(7).unwrap().body(id).unwrap().center_mm;
        if center != last_center {
            assert_eq!(
                stats.grid_rebuilds, 1,
                "a moving body rebuilds its zone grid"
            );
            rebuilds_while_moving += stats.grid_rebuilds;
            last_center = center;
        } else {
            assert_eq!(stats.grid_rebuilds, 0, "a still tick skips the rebuild");
        }
    }
    assert!(
        rebuilds_while_moving > 0,
        "the body did move before stopping"
    );
    let settled_rebuilds = world.grid_rebuilds();

    // Fifty more ticks on the resting scene: zero rebuilds, and queries still
    // find the body at its final position in the preserved grid.
    for _ in 0..50 {
        assert_eq!(world.tick(16_666_666).grid_rebuilds, 0);
    }
    assert_eq!(world.grid_rebuilds(), settled_rebuilds);
    let hits = world.zone(7).unwrap().grid().query(box_at(last_center, 10));
    assert_eq!(hits.len(), 1);

    // Spawning one more body changes the signature: the next tick rebuilds.
    world.spawn(7, box_at([-2_000, 0, 0], 100), [0; 3], 0);
    assert_eq!(world.tick(16_666_666).grid_rebuilds, 1);
    assert_eq!(world.grid_rebuilds(), settled_rebuilds + 1);
}

#[test]
fn empty_zones_still_build_once() {
    let mut world = World::new(500);
    world.spawn(3, box_at([0, 0, 0], 100), [0; 3], 0);
    // First tick builds the grid for the zone; the second finds the same
    // signature and keeps it.
    let stats = world.tick(16_666_666);
    assert_eq!(stats.grid_rebuilds, 1);
    let stats = world.tick(16_666_666);
    assert_eq!(stats.grid_rebuilds, 0);
}
