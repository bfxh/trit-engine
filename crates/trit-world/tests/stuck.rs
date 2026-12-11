//! Stuck: a body that keeps asking to move and keeps not moving.
//!
//! The count lives in the solver, is copied onto the body every tick, and is read
//! back with a threshold. Three claims:
//!
//! 1. pressing into a wall raises the count once per tick;
//! 2. walking away resets it;
//! 3. the query filters by threshold and is ordered by zone then body.

use trit_spatial::Aabb;
use trit_world::{StuckBody, World};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn arena() -> (World, u64) {
    let mut world = World::new(2_000);
    // Wall face at x = 2750, body half 300: a 6 m request is stopped immediately.
    world.add_static(7, cube([3_000, 500, 0], 250));
    // Flush against the wall face at x = 2750: every tick asks and gets zero.
    let body = world.spawn(7, cube([2_450, 500, 0], 300), [0; 3], 1);
    (world, body)
}

fn press(world: &mut World, body: u64, ticks: u32) {
    for _ in 0..ticks {
        assert!(world.set_velocity(7, body, [60_000, 0, 0]));
        world.tick(100_000_000);
    }
}

#[test]
fn pressing_into_a_wall_raises_the_count() {
    let (mut world, body) = arena();
    press(&mut world, body, 5);
    assert_eq!(world.zone(7).unwrap().body(body).unwrap().stuck_ticks, 5);
    assert_eq!(
        world.stuck_bodies(3),
        [StuckBody {
            zone: 7,
            body,
            ticks: 5
        }]
    );
    assert!(world.stuck_bodies(6).is_empty());
}

#[test]
fn walking_away_resets_the_count() {
    let (mut world, body) = arena();
    press(&mut world, body, 4);
    assert!(world.set_velocity(7, body, [-60_000, 0, 0]));
    world.tick(100_000_000);
    assert_eq!(world.zone(7).unwrap().body(body).unwrap().stuck_ticks, 0);
    assert!(world.stuck_bodies(1).is_empty());
}

#[test]
fn the_query_is_ordered_by_zone_then_body() {
    let mut world = World::new(2_000);
    world.add_static(9, cube([3_000, 500, 0], 250));
    world.add_static(7, cube([3_000, 500, 0], 250));
    let a = world.spawn(9, cube([2_450, 500, 0], 300), [0; 3], 1);
    let b = world.spawn(7, cube([2_450, 500, 0], 300), [0; 3], 1);
    for _ in 0..2 {
        assert!(world.set_velocity(9, a, [60_000, 0, 0]));
        assert!(world.set_velocity(7, b, [60_000, 0, 0]));
        world.tick(100_000_000);
    }
    let stuck = world.stuck_bodies(2);
    assert_eq!(
        stuck.iter().map(|s| s.zone).collect::<Vec<_>>(),
        [7, 9],
        "zone order, not spawn order"
    );
}
