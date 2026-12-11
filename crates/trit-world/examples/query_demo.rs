//! What is in a box, and what does a ray hit first.

use trit_world::{Aabb, HitTarget, Ray, World};

fn main() {
    let mut world = World::new(1_000);
    let body = world.spawn(0, Aabb::new([-50, -50, -50], [50, 50, 50]), [0, 0, 0], 1);
    world.add_static(0, Aabb::new([200, -500, -500], [300, 500, 500]));

    let around = world.overlaps(0, Aabb::new([-100, -100, -100], [100, 100, 100]));
    println!(
        "overlap body: bodies {:?} statics {:?}",
        around.bodies, around.statics
    );

    let forward = Ray::new([-1_000, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &forward, 5_000.0).expect("body");
    println!(
        "forward: {} at t = {:.0} mm",
        match hit.target {
            HitTarget::Body(id) => format!("Body({id})"),
            HitTarget::Static(index) => format!("Static({index})"),
        },
        hit.t
    );

    let backward = Ray::new([1_000, 0, 0], [-1.0, 0.0, 0.0]);
    let hit = world.raycast(0, &backward, 5_000.0).expect("wall");
    println!(
        "backward: {} at t = {:.0} mm (body {body} is behind it)",
        match hit.target {
            HitTarget::Body(id) => format!("Body({id})"),
            HitTarget::Static(index) => format!("Static({index})"),
        },
        hit.t
    );
}
