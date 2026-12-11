//! Contacts are an observation: turning them on must not move a body, and the
//! pairs must be the ones the solver actually left touching.

use trit_spatial::Aabb;
use trit_world::{ContactOther, World};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn a_body_stopped_by_a_wall_reports_a_static_contact() {
    let mut world = World::new(1_000).with_contacts(true);
    let wall = world.add_static(0, cube([500, 0, 0], 100));
    let body = world.spawn(0, cube([0, 0, 0], 50), [1_000, 0, 0], 1);
    world.tick(1_000_000_000);

    let contacts = world.contacts();
    assert_eq!(contacts.len(), 1, "one wall, one pair: {contacts:?}");
    let contact = contacts[0];
    assert_eq!(contact.space, 0);
    assert_eq!(contact.body, body);
    assert_eq!(contact.other, ContactOther::Static(wall));
    assert_eq!(contact.axis, 0);
    assert!(
        (-trit_sim::SKIN_MM..=0).contains(&contact.depth_mm),
        "stopped one skin short, got {}",
        contact.depth_mm
    );
}

#[test]
fn two_bodies_closing_report_one_body_contact() {
    let mut world = World::new(1_000).with_contacts(true);
    let left = world.spawn(0, cube([-100, 0, 0], 50), [1_000, 0, 0], 1);
    let right = world.spawn(0, cube([100, 0, 0], 50), [-1_000, 0, 0], 1);
    world.tick(100_000_000);

    let contacts = world.contacts();
    assert_eq!(contacts.len(), 1, "the pair is reported once: {contacts:?}");
    let contact = contacts[0];
    assert_eq!(contact.body, left.min(right));
    assert_eq!(contact.other, ContactOther::Body(left.max(right)));
}

#[test]
fn contacts_are_off_by_default() {
    let mut off = World::new(1_000).with_push_passes(0);
    off.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);
    off.spawn(0, cube([40, 0, 0], 50), [0, 0, 0], 1);
    off.tick(100_000_000);
    assert!(off.contacts().is_empty(), "default is off");

    let mut on = World::new(1_000).with_push_passes(0).with_contacts(true);
    on.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);
    on.spawn(0, cube([40, 0, 0], 50), [0, 0, 0], 1);
    on.tick(100_000_000);
    assert_eq!(on.contacts().len(), 1, "overlap is a contact when enabled");
    assert!(on.contacts()[0].depth_mm > 0);
}

#[test]
fn far_apart_bodies_report_nothing() {
    let mut world = World::new(1_000).with_contacts(true);
    world.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);
    world.spawn(0, cube([1_000, 0, 0], 50), [0, 0, 0], 1);
    world.tick(100_000_000);
    assert!(world.contacts().is_empty());
}

#[test]
fn contacts_are_sorted_and_do_not_change_the_step() {
    let build = || {
        let mut world = World::new(1_000);
        world.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);
        world.spawn(0, cube([80, 0, 0], 50), [0, 0, 0], 1);
        world.spawn(0, cube([160, 0, 0], 50), [0, 0, 0], 1);
        world
    };
    let mut plain = build();
    let mut observed = build().with_contacts(true);
    plain.tick(100_000_000);
    observed.tick(100_000_000);

    for zone in plain.zones() {
        let other = observed.zone(zone.id()).unwrap();
        for (a, b) in zone.bodies().iter().zip(other.bodies()) {
            assert_eq!(a.center_mm, b.center_mm, "contacts must not move bodies");
            assert_eq!(a.velocity_mm_s, b.velocity_mm_s);
        }
    }

    let keys: Vec<(u64, u8, u64)> = observed
        .contacts()
        .iter()
        .map(|contact| {
            let rank = match contact.other {
                ContactOther::Body(_) => 0,
                ContactOther::Static(_) => 1,
            };
            (contact.body, rank, contact.other.id())
        })
        .collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(keys, sorted, "body, then body before static, then id");
    assert_eq!(keys.len(), 2, "two touching pairs in a row of three");
}
