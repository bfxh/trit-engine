//! Incremental broad phase: a tick patches only moved bodies, a still tick
//! skips the patch, and a spawn/despawn rebuilds the zone grid once.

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
    assert_eq!(first.grid_updates, 0);
    assert_eq!(world.grid_rebuilds(), 1);

    // Run until the body reaches the wall and stops moving. Moving ticks patch
    // the one moved box instead of rebuilding the whole zone grid.
    let mut last_center = world.zone(7).unwrap().body(id).unwrap().center_mm;
    let mut updates_while_moving = 0u64;
    for _ in 0..200 {
        let stats = world.tick(16_666_666);
        let center = world.zone(7).unwrap().body(id).unwrap().center_mm;
        if center != last_center {
            assert_eq!(stats.grid_rebuilds, 0, "a move patches, never rebuilds");
            assert_eq!(stats.grid_updates, 1, "the moved body is patched once");
            updates_while_moving += stats.grid_updates;
            last_center = center;
        } else {
            assert_eq!(stats.grid_rebuilds, 0, "a still tick skips the rebuild");
            assert_eq!(stats.grid_updates, 0, "a still tick patches nothing");
        }
    }
    assert!(
        updates_while_moving > 0,
        "the body did move before stopping"
    );
    let settled_updates = world.grid_updates();
    assert_eq!(world.grid_rebuilds(), 1, "no full rebuild after the first");

    // Fifty more ticks on the resting scene: zero rebuilds, zero patches, and
    // queries still find the body at its final position in the patched grid.
    for _ in 0..50 {
        let stats = world.tick(16_666_666);
        assert_eq!(stats.grid_rebuilds, 0);
        assert_eq!(stats.grid_updates, 0);
    }
    assert_eq!(world.grid_updates(), settled_updates);
    let hits = world.zone(7).unwrap().grid().query(box_at(last_center, 10));
    assert_eq!(hits.len(), 1);
    let old_box = world.zone(7).unwrap().grid().query(box_at([0, 0, 0], 10));
    assert!(old_box.is_empty(), "the patched body left its old cell");

    // Spawning one more body changes the body table: the next tick rebuilds
    // the whole zone grid once (and patches nothing in that tick).
    world.spawn(7, box_at([-2_000, 0, 0], 100), [0; 3], 0);
    let spawned = world.tick(16_666_666);
    assert_eq!(spawned.grid_rebuilds, 1);
    assert_eq!(spawned.grid_updates, 0);
    assert_eq!(world.grid_rebuilds(), 2);
}

#[test]
fn empty_zones_still_build_once() {
    let mut world = World::new(500);
    world.spawn(3, box_at([0, 0, 0], 100), [0; 3], 0);
    // First tick builds the grid for the zone; the second patches nothing.
    let stats = world.tick(16_666_666);
    assert_eq!(stats.grid_rebuilds, 1);
    assert_eq!(stats.grid_updates, 0);
    let stats = world.tick(16_666_666);
    assert_eq!(stats.grid_rebuilds, 0);
    assert_eq!(stats.grid_updates, 0);
}
