//! Contacts as edges: a pair begins once, stays while it persists, and ends with
//! the state it was last seen in.

use trit_spatial::Aabb;
use trit_world::{ContactOther, ContactPhase, World};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn wall_world() -> (World, u64, u64) {
    let mut world = World::new(1_000).with_contacts(true);
    let wall = world.add_static(0, Aabb::new([200, -500, -500], [400, 500, 500]));
    let body = world.spawn(0, cube([0, 0, 0], 50), [150_000, 0, 0], 1);
    (world, body, wall)
}

#[test]
fn a_wall_contact_begins_stays_and_ends() {
    let (mut world, body, wall) = wall_world();

    world.tick(1_000_000_000);
    assert_eq!(world.contact_events().len(), 1);
    let begin = world.contact_events()[0];
    assert_eq!(begin.phase, ContactPhase::Begin);
    assert_eq!(begin.contact.body, body);
    assert_eq!(begin.contact.other, ContactOther::Static(wall));
    assert!(
        (-2 * trit_sim::SKIN_MM..=0).contains(&begin.contact.depth_mm),
        "stopped within the skin, got {}",
        begin.contact.depth_mm
    );
    let last_depth = begin.contact.depth_mm;

    world.tick(1_000_000_000);
    assert_eq!(world.contact_events().len(), 1);
    assert_eq!(world.contact_events()[0].phase, ContactPhase::Stay);

    world.set_velocity(0, body, [-150_000, 0, 0]);
    world.tick(1_000_000_000);
    assert!(world.contacts().is_empty(), "the body left the wall");
    assert_eq!(world.contact_events().len(), 1);
    let end = world.contact_events()[0];
    assert_eq!(end.phase, ContactPhase::End);
    assert_eq!(end.contact.body, body);
    assert_eq!(end.contact.other, ContactOther::Static(wall));
    assert_eq!(end.contact.depth_mm, last_depth, "End keeps the last state");
    assert_eq!(end.contact.axis, 0);

    world.tick(1_000_000_000);
    assert!(
        world.contact_events().is_empty(),
        "edges are the last tick's only"
    );
}

#[test]
fn two_bodies_begin_once_and_then_stay() {
    let mut world = World::new(1_000).with_contacts(true);
    let left = world.spawn(0, cube([-100, 0, 0], 50), [1_000, 0, 0], 1);
    let right = world.spawn(0, cube([100, 0, 0], 50), [-1_000, 0, 0], 1);

    world.tick(100_000_000);
    assert_eq!(world.contact_events().len(), 1, "one pair, one event");
    let begin = world.contact_events()[0];
    assert_eq!(begin.phase, ContactPhase::Begin);
    assert_eq!(begin.contact.body, left.min(right));
    assert_eq!(begin.contact.other, ContactOther::Body(left.max(right)));

    world.tick(100_000_000);
    assert_eq!(world.contact_events().len(), 1);
    assert_eq!(world.contact_events()[0].phase, ContactPhase::Stay);
    assert_eq!(world.contact_events()[0].contact.body, left.min(right));
}

#[test]
fn turning_contacts_off_forgets_the_history() {
    let (mut world, _, _) = wall_world();
    world.tick(1_000_000_000);
    assert_eq!(world.contact_events()[0].phase, ContactPhase::Begin);

    world = world.with_contacts(false);
    world.tick(1_000_000_000);
    assert!(world.contacts().is_empty());
    assert!(world.contact_events().is_empty());

    world = world.with_contacts(true);
    world.tick(1_000_000_000);
    assert_eq!(
        world.contact_events()[0].phase,
        ContactPhase::Begin,
        "with no history there is nothing to stay from"
    );
}

#[test]
fn despawning_a_touching_body_ends_the_pair() {
    let (mut world, body, _wall) = wall_world();
    world.tick(1_000_000_000);
    assert_eq!(world.contact_events()[0].phase, ContactPhase::Begin);

    assert!(world.despawn(0, body));
    world.tick(0);
    assert!(world.contacts().is_empty());
    assert_eq!(world.contact_events().len(), 1);
    assert_eq!(world.contact_events()[0].phase, ContactPhase::End);
    assert_eq!(world.contact_events()[0].contact.body, body);
}

#[test]
fn two_pairs_are_ordered_by_space_body_and_other() {
    let mut world = World::new(1_000).with_contacts(true);
    let a = world.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);
    let b = world.spawn(0, cube([60, 0, 0], 50), [0, 0, 0], 1);
    let c = world.spawn(1, cube([60, 0, 0], 50), [0, 0, 0], 1);
    world.spawn(1, cube([0, 0, 0], 50), [0, 0, 0], 1);
    world.tick(0);

    let events = world.contact_events();
    assert_eq!(events.len(), 2, "two overlapping pairs: {events:?}");
    assert_eq!((events[0].contact.space, events[0].contact.body), (0, a));
    assert_eq!(events[0].contact.other, ContactOther::Body(b));
    assert_eq!((events[1].contact.space, events[1].contact.body), (1, c));
    assert_eq!(events[1].contact.other, ContactOther::Body(c + 1));
}
