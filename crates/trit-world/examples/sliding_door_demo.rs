//! A door moves, its id does not: the contact ends, the body walks, and a ray
//! still names the same door.

use trit_world::{Aabb, ContactOther, HitTarget, Ray, World};

fn wall(min_x: i64, max_x: i64) -> Aabb {
    Aabb::new([min_x, -500, -500], [max_x, 500, 500])
}

fn main() {
    let mut world = World::new(1_000).with_contacts(true);
    let door = world.add_static(0, wall(200, 260));
    let far_wall = world.add_static(0, wall(1_200, 1_260));
    let body = world.spawn(
        0,
        Aabb::new([-50, -50, -50], [50, 50, 50]),
        [150_000, 0, 0],
        1,
    );
    world.tick(1_000_000_000);
    let stopped = world
        .bodies()
        .find(|b| b.id == body)
        .expect("body")
        .center_mm[0];
    println!("door {door} stops body {body} at x = {stopped}");
    for event in world.contact_events() {
        if let ContactOther::Static(id) = event.contact.other {
            println!("contact {:?} with Static({id})", event.phase);
        }
    }

    assert!(world.move_static(0, door, wall(800, 860)));
    world.set_velocity(0, body, [300, 0, 0]);
    world.tick(1_000_000_000);
    let moved = world
        .bodies()
        .find(|b| b.id == body)
        .expect("body")
        .center_mm[0];
    println!("door {door} slid to x = 800; body walks to x = {moved}");
    for event in world.contact_events() {
        if let ContactOther::Static(id) = event.contact.other {
            println!("contact {:?} with Static({id})", event.phase);
        }
    }

    let ray = Ray::new([-1_000, 200, 0], [1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &ray, 5_000.0).expect("moved door");
    println!(
        "ray hits {} at t = {:.0} mm (far wall is {far_wall})",
        match hit.target {
            HitTarget::Body(id) => format!("Body({id})"),
            HitTarget::Static(id) => format!("Static({id})"),
        },
        hit.t
    );
    assert_eq!(hit.target, HitTarget::Static(door));
}
