//! Statics have stable ids and can leave: doors open, walls break, and neither
//! renames the wall behind them.

use trit_spatial::Aabb;
use trit_world::{ContactOther, ContactPhase, HitTarget, Ray, World};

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
fn static_ids_are_distinct_and_kept_in_the_zone_table() {
    let mut world = World::new(1_000);
    let a = world.add_static(0, cube([100, 0, 0], 50));
    let b = world.add_static(0, cube([300, 0, 0], 50));

    assert_ne!(a, b);
    let ids: Vec<u64> = world
        .zone(0)
        .expect("zone")
        .statics()
        .iter()
        .map(|wall| wall.id())
        .collect();
    assert_eq!(ids, vec![a, b]);
}

#[test]
fn static_assets_are_scoped_to_the_wall_and_leave_with_it() {
    let mut world = World::new(1_000);
    let wall = world.add_static_asset(0, cube([100, 0, 0], 50), 9);
    let plain = world.add_static(0, cube([300, 0, 0], 50));

    assert_eq!(world.static_asset(wall), Some(9));
    assert_eq!(world.static_asset(plain), None);
    assert!(!world.set_static_asset(1, wall, 1), "the zone must match");
    assert!(world.set_static_asset(0, wall, 0));
    assert_eq!(world.static_asset(wall), None, "zero clears the asset");
    assert!(world.set_static_asset(0, wall, 4));
    assert_eq!(world.static_asset(wall), Some(4));

    assert!(world.remove_static(0, wall));
    assert_eq!(world.static_asset(wall), None);
    assert!(!world.set_static_asset(0, wall, 1), "the wall is gone");
}

#[test]
fn removing_a_static_unblocks_the_body_and_the_query_immediately() {
    let mut world = World::new(1_000);
    let wall = world.add_static(0, box3([200, -500, -500], [400, 500, 500]));
    let body = world.spawn(0, cube([0, 0, 0], 50), [150_000, 0, 0], 1);
    world.tick(1_000_000_000);

    let stopped = world.bodies().find(|b| b.id == body).expect("body");
    assert!(stopped.center_mm[0] < 200, "the wall stopped it");

    assert!(world.remove_static(0, wall));
    assert!(
        world
            .overlaps(0, box3([200, -500, -500], [400, 500, 500]))
            .statics
            .is_empty(),
        "the query grid drops it now"
    );

    // The wall stop zeroed the velocity; ask the body to move again.
    world.set_velocity(0, body, [150_000, 0, 0]);
    world.tick(1_000_000_000);
    let moved = world.bodies().find(|b| b.id == body).expect("body");
    assert!(moved.center_mm[0] > 200, "the solver dropped it too");
}

#[test]
fn removing_one_static_keeps_the_next_ones_id() {
    let mut world = World::new(1_000);
    let first = world.add_static(0, box3([200, -500, -500], [300, 500, 500]));
    let second = world.add_static(0, box3([400, -500, -500], [500, 500, 500]));

    assert!(world.remove_static(0, first));
    let ray = Ray::new([-1_000, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &ray, 5_000.0).expect("the second wall");
    assert_eq!(hit.target, HitTarget::Static(second));
    assert!((hit.t - 1_400.0).abs() < 1e-3, "t = {}", hit.t);

    let around = world.overlaps(0, box3([150, -10, -10], [550, 10, 10]));
    assert_eq!(around.statics, vec![second]);
}

#[test]
fn removing_a_touched_static_ends_the_contact() {
    let mut world = World::new(1_000).with_contacts(true);
    let wall = world.add_static(0, box3([200, -500, -500], [400, 500, 500]));
    world.spawn(0, cube([0, 0, 0], 50), [150_000, 0, 0], 1);
    world.tick(1_000_000_000);
    assert_eq!(world.contact_events()[0].phase, ContactPhase::Begin);
    assert_eq!(
        world.contact_events()[0].contact.other,
        ContactOther::Static(wall)
    );

    assert!(world.remove_static(0, wall));
    world.tick(0);
    assert_eq!(world.contact_events().len(), 1);
    assert_eq!(world.contact_events()[0].phase, ContactPhase::End);
    assert_eq!(
        world.contact_events()[0].contact.other,
        ContactOther::Static(wall)
    );
}

#[test]
fn ids_are_not_reused_after_a_removal() {
    let mut world = World::new(1_000);
    let first = world.add_static(0, cube([100, 0, 0], 50));
    let second = world.add_static(0, cube([300, 0, 0], 50));
    assert!(world.remove_static(0, first));
    let third = world.add_static(0, cube([500, 0, 0], 50));

    assert!(third > second);
    let ids: Vec<u64> = world
        .zone(0)
        .expect("zone")
        .statics()
        .iter()
        .map(|wall| wall.id())
        .collect();
    assert_eq!(ids, vec![second, third]);
}
