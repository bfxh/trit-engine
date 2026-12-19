//! Headless physics playground: box stack, bouncing sphere, tilted OBB and
//! capsule on a floor. Run with:
//! `cargo run -p trit-physics --example physics_demo --offline`.

use trit_physics::{meters_to_mm, BodyDesc, PhysicsWorld, Quat, Shape};

fn main() {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(10.0), [0.0, -10.0, 0.0]);
    let bottom = world.add_body(
        BodyDesc::dynamic(Shape::cube(0.5))
            .at([0.0, 0.55, 0.0])
            .with_friction(0.8)
            .with_restitution(0.05),
    );
    let top = world.add_body(
        BodyDesc::dynamic(Shape::cube(0.5))
            .at([0.02, 1.65, -0.01])
            .with_rotation(Quat::from_axis_angle([0.0, 1.0, 0.0], 0.3))
            .with_friction(0.8)
            .with_restitution(0.05),
    );
    let ball = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.4))
            .at([2.2, 3.0, 0.0])
            .with_linear_velocity([-0.8, 0.0, 0.0])
            .with_restitution(0.65),
    );
    let capsule = world.add_body(
        BodyDesc::dynamic(Shape::capsule(0.25, 0.6))
            .at([-2.0, 2.0, 0.4])
            .with_linear_velocity([0.3, 0.0, 0.0])
            .with_friction(0.6)
            .with_restitution(0.1),
    );
    let tilted = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.7, 0.2, 0.4]))
            .at([-0.8, 3.5, -1.2])
            .with_rotation(Quat::from_euler_xyz(0.2, 0.5, 0.1))
            .with_friction(0.7),
    );

    let dt = 1.0 / 60.0;
    for _ in 0..360 {
        world.step(dt);
    }
    println!("trit-physics demo: {} bodies after 6 s", world.len());
    for (name, id) in [
        ("bottom box", bottom),
        ("top box", top),
        ("bouncing sphere", ball),
        ("capsule", capsule),
        ("tilted box", tilted),
    ] {
        let body = world.body(id);
        println!(
            "  {name:16} pos_mm={:?} |v|={:.3} m/s |w|={:.3} rad/s",
            meters_to_mm(body.position()),
            (body.linear_velocity()[0].powi(2)
                + body.linear_velocity()[1].powi(2)
                + body.linear_velocity()[2].powi(2))
            .sqrt(),
            (body.angular_velocity()[0].powi(2)
                + body.angular_velocity()[1].powi(2)
                + body.angular_velocity()[2].powi(2))
            .sqrt()
        );
    }
    println!(
        "  contacts={} manifolds kinetic_energy={:.3} J",
        world
            .contacts()
            .iter()
            .map(|m| m.points.len())
            .sum::<usize>(),
        world.kinetic_energy()
    );
}
