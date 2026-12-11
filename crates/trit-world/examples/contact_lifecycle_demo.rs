//! A contact is an edge: begin once, stay while it lasts, end with its last state.

use trit_spatial::Aabb;
use trit_world::World;

fn main() {
    let mut world = World::new(1_000).with_contacts(true);
    world.add_static(0, Aabb::new([200, -500, -500], [400, 500, 500]));
    let body = world.spawn(
        0,
        Aabb::new([-50, -50, -50], [50, 50, 50]),
        [150_000, 0, 0],
        1,
    );

    for tick in 1..=3 {
        if tick == 3 {
            world.set_velocity(0, body, [-150_000, 0, 0]);
        }
        world.tick(1_000_000_000);
        for event in world.contact_events() {
            println!(
                "tick {tick}: {:?} body {} -> {} depth {} mm",
                event.phase,
                event.contact.body,
                match event.contact.other {
                    trit_world::ContactOther::Body(id) => format!("Body({id})"),
                    trit_world::ContactOther::Static(index) => format!("Static({index})"),
                },
                event.contact.depth_mm
            );
        }
    }
}
