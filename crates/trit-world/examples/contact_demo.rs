//! Contacts after the step: a wall stop and a body pair, with the same geometry
//! that moved them.
//!
//! Run: `cargo run --release -p trit-world --example contact_demo`

use trit_spatial::Aabb;
use trit_world::{ContactOther, World};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn main() {
    let mut walled = World::new(1_000).with_contacts(true);
    let wall = 0;
    walled.add_static(0, cube([500, 0, 0], 100));
    let body = walled.spawn(0, cube([0, 0, 0], 50), [1_000, 0, 0], 1);
    walled.tick(1_000_000_000);
    for contact in walled.contacts() {
        println!(
            "wall: body {} -> {:?}, depth {} mm on axis {}",
            contact.body, contact.other, contact.depth_mm, contact.axis
        );
        assert_eq!(contact.body, body);
        assert_eq!(contact.other, ContactOther::Static(wall));
        assert!((-2..=0).contains(&contact.depth_mm));
    }

    let mut pair = World::new(1_000).with_contacts(true);
    let left = pair.spawn(0, cube([-100, 0, 0], 50), [1_000, 0, 0], 1);
    let right = pair.spawn(0, cube([100, 0, 0], 50), [-1_000, 0, 0], 1);
    pair.tick(100_000_000);
    for contact in pair.contacts() {
        println!(
            "pair: body {} <-> {:?}, depth {} mm on axis {}",
            contact.body, contact.other, contact.depth_mm, contact.axis
        );
        assert_eq!(contact.body, left);
        assert_eq!(contact.other, ContactOther::Body(right));
    }
    assert_eq!(pair.contacts().len(), 1, "one pair, reported once");
}
