//! Moving a static is an edit, not a delete + add: the id stays, the query sees
//! the new box immediately, and the solver follows on the next step.

use trit_spatial::Aabb;
use trit_world::{ContactOther, ContactPhase, HitTarget, Ray, World};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn wall(min_x: i64, max_x: i64) -> Aabb {
    Aabb::new([min_x, -500, -500], [max_x, 500, 500])
}

#[test]
fn moving_a_static_keeps_its_id_and_the_query_follows() {
    let mut world = World::new(1_000);
    let id = world.add_static(0, wall(200, 300));
    let ray = Ray::new([-1_000, 0, 0], [1.0, 0.0, 0.0]);
    assert!((world.raycast(0, &ray, 5_000.0).unwrap().t - 1_200.0).abs() < 1e-3);

    assert!(world.move_static(0, id, wall(500, 600)));
    let hit = world.raycast(0, &ray, 5_000.0).expect("moved wall");
    assert_eq!(hit.target, HitTarget::Static(id));
    assert!((hit.t - 1_500.0).abs() < 1e-3, "t = {}", hit.t);
    assert!(world.overlaps(0, wall(200, 300)).statics.is_empty());
    assert_eq!(world.overlaps(0, wall(500, 600)).statics, vec![id]);
}

#[test]
fn a_sliding_door_lets_the_body_through_and_ends_the_contact() {
    let mut world = World::new(1_000).with_contacts(true);
    let door = world.add_static(0, wall(200, 260));
    let body = world.spawn(0, cube([0, 0, 0], 50), [150_000, 0, 0], 1);
    world.tick(1_000_000_000);
    assert_eq!(world.contact_events()[0].phase, ContactPhase::Begin);
    assert_eq!(
        world.contact_events()[0].contact.other,
        ContactOther::Static(door)
    );

    assert!(world.move_static(0, door, wall(800, 860)));
    world.set_velocity(0, body, [300, 0, 0]); // 300 mm in this tick, short of the new slot
    world.tick(1_000_000_000);

    let moved = world.bodies().find(|b| b.id == body).expect("body");
    assert!(moved.center_mm[0] > 260, "through the old door slot");
    assert!(world.contacts().is_empty());
    assert_eq!(world.contact_events().len(), 1);
    assert_eq!(world.contact_events()[0].phase, ContactPhase::End);
    assert_eq!(
        world.contact_events()[0].contact.other,
        ContactOther::Static(door)
    );
}

#[test]
fn moving_a_static_into_a_body_pushes_it_out() {
    let mut world = World::new(1_000);
    let wall_id = world.add_static(0, wall(1_000, 1_100));
    let body = world.spawn(0, cube([0, 0, 0], 50), [0, 0, 0], 1);
    assert!(world.move_static(0, wall_id, wall(40, 140)));
    world.tick(0);

    let pushed = world.bodies().find(|b| b.id == body).expect("body");
    assert!(
        pushed.center_mm[0] + 50 <= 41,
        "body max {} should be at or left of the wall face 40",
        pushed.center_mm[0] + 50
    );
}

#[test]
fn moving_an_unknown_static_reports_false() {
    let mut world = World::new(1_000);
    assert!(!world.move_static(0, 99, wall(0, 10)));
    let known = world.add_static(0, wall(0, 10));
    assert!(!world.move_static(1, known, wall(20, 30)));
}
