//! Statics have ids: open a door and the wall behind it keeps its name.

use trit_world::{Aabb, HitTarget, Ray, World};

fn main() {
    let mut world = World::new(1_000);
    let door = world.add_static(0, Aabb::new([200, -500, -500], [260, 500, 500]));
    let wall = world.add_static(0, Aabb::new([500, -500, -500], [560, 500, 500]));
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

    // Offset in y so the ray misses the body and asks about the statics.
    let ray = Ray::new([-1_000, 200, 0], [1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &ray, 5_000.0).expect("door first");
    println!(
        "before: {} at t = {:.0} mm",
        match hit.target {
            HitTarget::Body(id) => format!("Body({id})"),
            HitTarget::Static(id) => format!("Static({id})"),
        },
        hit.t
    );

    assert!(world.remove_static(0, door));
    let hit = world.raycast(0, &ray, 5_000.0).expect("wall next");
    println!(
        "after removing {door}: {} at t = {:.0} mm",
        match hit.target {
            HitTarget::Body(id) => format!("Body({id})"),
            HitTarget::Static(id) => format!("Static({id})"),
        },
        hit.t
    );
    assert_eq!(hit.target, HitTarget::Static(wall));

    world.set_velocity(0, body, [150_000, 0, 0]);
    world.tick(1_000_000_000);
    let moved = world
        .bodies()
        .find(|b| b.id == body)
        .expect("body")
        .center_mm[0];
    println!("body walks through the open door to x = {moved}, then wall {wall} stops it");
}
