//! Level bounds: a volume bodies must stay inside that is *not* geometry.
//!
//! Two claims: bounds are stored and read back per zone, and `bounds_all` hands
//! them to the checker in zone order so a report can name the zone.

use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn bounds_are_set_read_and_cleared() {
    let mut world = World::new(1_000);
    assert_eq!(world.bounds(7), None);
    let aabb = cube([0, 1_000, 0], 1_000);
    world.set_bounds(7, Some(aabb));
    assert_eq!(world.bounds(7), Some(aabb));
    world.set_bounds(7, None);
    assert_eq!(world.bounds(7), None);
}

#[test]
fn bounds_all_is_in_zone_order() {
    let mut world = World::new(1_000);
    world.set_bounds(9, Some(cube([9_000, 0, 0], 1_000)));
    world.set_bounds(2, Some(cube([2_000, 0, 0], 1_000)));
    let all = world.bounds_all();
    assert_eq!(
        all.iter().map(|(zone, _)| *zone).collect::<Vec<_>>(),
        [2, 9]
    );
}
