//! Triggers are gameplay volumes, not obstacles: crossing in and out must be
//! reported once, per zone, in a deterministic order.

use trit_spatial::Aabb;
use trit_world::{TriggerPhase, World};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// A body starting at `-200` on x, moving 100 mm per 100 ms tick, through a
/// trigger spanning `[-100, 100]`: enters on tick 1, leaves on tick 4.
fn walker() -> (World, u64, u64) {
    let mut world = World::new(1_000);
    let trigger = world.add_trigger(0, cube([0, 0, 0], 100));
    let body = world.spawn(0, cube([-200, 0, 0], 50), [1_000, 0, 0], 1);
    (world, trigger, body)
}

fn phases(world: &World, trigger: u64) -> Vec<(u64, TriggerPhase)> {
    world
        .trigger_events()
        .iter()
        .filter(|event| event.trigger == trigger)
        .map(|event| (event.body, event.phase))
        .collect()
}

#[test]
fn crossing_in_and_out_is_reported_once() {
    let (mut world, trigger, body) = walker();
    let mut entered = 0;
    let mut exited = 0;
    let mut inside_after = Vec::new();
    for _ in 0..5 {
        world.tick(100_000_000);
        for (seen_body, phase) in phases(&world, trigger) {
            assert_eq!(seen_body, body);
            match phase {
                TriggerPhase::Enter => entered += 1,
                TriggerPhase::Exit => exited += 1,
            }
        }
        inside_after.push(world.trigger_bodies(trigger).unwrap().to_vec());
    }
    assert_eq!(entered, 1);
    assert_eq!(exited, 1);
    assert_eq!(
        inside_after,
        vec![vec![body], vec![body], vec![body], vec![], vec![]],
        "inside on ticks 1-3, gone from tick 4"
    );
}

#[test]
fn a_body_exactly_on_the_boundary_is_outside() {
    let mut world = World::new(1_000);
    let trigger = world.add_trigger(0, cube([0, 0, 0], 100));
    world.spawn(0, cube([-150, 0, 0], 50), [0, 0, 0], 1);
    world.tick(100_000_000);
    assert!(
        world.trigger_events().is_empty(),
        "touching is not overlapping"
    );
    assert!(world.trigger_bodies(trigger).unwrap().is_empty());
}

#[test]
fn two_entering_bodies_are_reported_in_id_order() {
    let mut world = World::new(1_000);
    let trigger = world.add_trigger(0, cube([0, 0, 0], 200));
    // Right body first (lower id), then left: output must be by id, not by
    // whichever box the broad phase happened to visit first.
    let first = world.spawn(0, cube([50, 0, 0], 10), [0, 0, 0], 1);
    let second = world.spawn(0, cube([-50, 0, 0], 10), [0, 0, 0], 1);
    assert!(first < second);
    world.tick(100_000_000);
    let entered: Vec<u64> = world
        .trigger_events()
        .iter()
        .filter(|event| event.trigger == trigger && event.phase == TriggerPhase::Enter)
        .map(|event| event.body)
        .collect();
    assert_eq!(entered, vec![first, second]);
}

#[test]
fn a_despawned_body_reports_exit_on_the_next_tick() {
    let (mut world, trigger, body) = walker();
    world.tick(100_000_000);
    assert_eq!(phases(&world, trigger), vec![(body, TriggerPhase::Enter)]);
    assert!(world.despawn(0, body));
    world.tick(100_000_000);
    assert_eq!(phases(&world, trigger), vec![(body, TriggerPhase::Exit)]);
    assert!(world.trigger_bodies(trigger).unwrap().is_empty());
}

#[test]
fn a_trigger_only_sees_its_own_zone() {
    let mut world = World::new(1_000);
    let trigger = world.add_trigger(0, cube([0, 0, 0], 100));
    world.spawn(1, cube([0, 0, 0], 50), [0, 0, 0], 1);
    world.tick(100_000_000);
    assert!(world.trigger_events().is_empty());
    assert!(world.trigger_bodies(trigger).unwrap().is_empty());
}

#[test]
fn removing_a_trigger_stops_events_and_state() {
    let (mut world, trigger, body) = walker();
    world.tick(100_000_000);
    assert_eq!(phases(&world, trigger), vec![(body, TriggerPhase::Enter)]);
    assert!(world.remove_trigger(trigger));
    assert!(world.trigger(trigger).is_none());
    assert!(world.trigger_bodies(trigger).is_none());
    world.tick(100_000_000);
    assert!(
        world.trigger_events().is_empty(),
        "no exit for a removed volume"
    );
    assert!(!world.remove_trigger(trigger), "second removal is a no-op");
}
