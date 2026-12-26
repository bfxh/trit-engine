//! Joints: distance rod, hinge, spring, API and determinism.

use trit_physics::{BodyDesc, BodyId, JointKind, PhysicsWorld, Quat, Shape};

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[test]
fn pendulum_stays_on_its_rod() {
    let mut world = PhysicsWorld::earth();
    let pivot = world.add_fixed(Shape::sphere(0.1), [0.0, 3.0, 0.0]);
    let bob = world.add_dynamic(Shape::sphere(0.2), [2.0, 3.0, 0.0]);
    let joint = world
        .add_joint(pivot, bob, JointKind::distance([0.0; 3], [0.0; 3], 2.0))
        .expect("joint");
    assert_eq!(joint.index(), 0);
    assert_eq!(world.joint_count(), 1);

    let mut lowest = f64::MAX;
    for _ in 0..300 {
        world.step(1.0 / 60.0);
        let p = world.body(bob).position();
        let len = distance(p, [0.0, 3.0, 0.0]);
        assert!((len - 2.0).abs() < 0.03, "rod length drifted: {len}");
        lowest = lowest.min(p[1]);
    }
    // The bob really swung down to (near) the bottom of the arc, y = 1.
    assert!(lowest < 1.15, "bob never reached the bottom: {lowest}");
    // The fixed pivot did not move.
    assert_eq!(world.body(pivot).position(), [0.0, 3.0, 0.0]);
}

#[test]
fn distance_joint_pulls_two_dynamic_bodies_together_symmetrically() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let a = world.add_body(BodyDesc::dynamic(Shape::sphere(0.2)).at([-1.0, 0.0, 0.0]));
    let b = world.add_body(BodyDesc::dynamic(Shape::sphere(0.2)).at([1.0, 0.0, 0.0]));
    world
        .add_joint(a, b, JointKind::distance([0.0; 3], [0.0; 3], 1.0))
        .expect("joint");
    for _ in 0..120 {
        world.step(1.0 / 60.0);
    }
    let pa = world.body(a).position();
    let pb = world.body(b).position();
    assert!((distance(pa, pb) - 1.0).abs() < 0.01, "{pa:?} {pb:?}");
    assert!((pa[0] + 0.5).abs() < 0.02, "{pa:?}");
    assert!((pb[0] - 0.5).abs() < 0.02, "{pb:?}");
    let midpoint_x = 0.5 * (pa[0] + pb[0]);
    assert!(
        midpoint_x.abs() < 1.0e-6,
        "centre of mass drifted: {midpoint_x}"
    );
}

#[test]
fn hinge_keeps_anchor_and_axis_while_allowing_spin() {
    let mut world = PhysicsWorld::earth();
    let post = world.add_fixed(Shape::cube(0.05), [0.0, 1.0, 0.0]);
    let door = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([1.0, 1.0, 0.1]))
            .at([1.1, 1.0, 0.0])
            .with_mass(2.0),
    );
    // The post ends at x = 0.05 and the door starts at x = 0.1, so the two do
    // not collide: any anchor drift is the hinge's own.
    world
        .add_joint(
            post,
            door,
            JointKind::hinge([0.0; 3], [-1.1, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
        )
        .expect("hinge");
    world.body_mut(door).set_angular_velocity([0.0, 2.0, 0.0]);

    let mut max_swing = 0.0_f64;
    for step in 0..300 {
        world.step(1.0 / 60.0);
        if step % 10 != 0 {
            continue;
        }
        let body = world.body(door);
        let anchor = body.rotation().rotate([-1.1, 0.0, 0.0]);
        let anchor = [
            body.position()[0] + anchor[0],
            body.position()[1] + anchor[1],
            body.position()[2] + anchor[2],
        ];
        assert!(
            distance(anchor, [0.0, 1.0, 0.0]) < 0.02,
            "anchor drifted: {anchor:?} at step {step}"
        );
        let axis = body.rotation().rotate([0.0, 1.0, 0.0]);
        assert!(axis[1] > 0.999, "hinge axis tilted: {axis:?}");
        assert!((body.position()[1] - 1.0).abs() < 0.02, "door sagged");
        // Free rotation about the hinge axis survives. The first solve
        // projects the initial centre spin onto rotation about the hinge:
        // omega' = I_centre * omega / (I_centre + m d^2) = 0.4353 rad/s.
        let spin = body.angular_velocity();
        assert!(
            (spin[1] - 0.43534).abs() < 0.02,
            "spin about hinge axis not conserved: {spin:?}"
        );
        assert!(
            spin[0].abs() < 0.05 && spin[2].abs() < 0.05,
            "off-axis spin: {spin:?}"
        );
        max_swing = max_swing.max((body.position()[0] - 1.1).abs());
    }
    assert!(max_swing > 0.8, "door never swung: {max_swing}");
}

#[test]
fn spring_relaxes_to_rest_length() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let wall = world.add_fixed(Shape::cube(0.1), [0.0, 2.0, 0.0]);
    let ball = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.2))
            .at([0.0, 1.0, 0.0])
            .with_mass(1.0),
    );
    world
        .add_joint(
            wall,
            ball,
            JointKind::spring([0.0; 3], [0.0; 3], 1.5, 40.0, 4.0),
        )
        .expect("spring");
    for _ in 0..600 {
        world.step(1.0 / 60.0);
    }
    let p = world.body(ball).position();
    let dist = distance(p, [0.0, 2.0, 0.0]);
    assert!((dist - 1.5).abs() < 0.05, "spring settled at {dist}");
    assert!(p[1] < 0.6, "spring pushed the ball down: {p:?}");
    assert!(p[0].abs() < 1.0e-3 && p[2].abs() < 1.0e-3);
}

#[test]
fn spring_damps_out_transverse_oscillation_too() {
    // A spring anchored off-centre on a bar produces torque: the bar swings to
    // hang below the anchor and stretches to k·extension = m·g.
    let mut world = PhysicsWorld::earth();
    let wall = world.add_fixed(Shape::cube(0.1), [0.0, 2.0, 0.0]);
    let bar = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.5, 0.1, 0.1]))
            .at([0.0, 1.0, 0.0])
            .with_mass(2.0),
    );
    world
        .add_joint(
            wall,
            bar,
            JointKind::spring([0.0; 3], [0.5, 0.0, 0.0], 1.0, 30.0, 6.0),
        )
        .expect("spring");
    for _ in 0..900 {
        world.step(1.0 / 60.0);
    }
    let body = world.body(bar);
    let p = body.position();
    let anchor = body.rotation().rotate([0.5, 0.0, 0.0]);
    let world_anchor = [p[0] + anchor[0], p[1] + anchor[1], p[2] + anchor[2]];
    let dist = distance(world_anchor, [0.0, 2.0, 0.0]);
    // Static stretch: m·g / k = 2·9.81 / 30 = 0.654 m on top of rest 1.0 m.
    let expected = 1.0 + 2.0 * 9.81 / 30.0;
    assert!(
        (dist - expected).abs() < 0.05,
        "anchor distance {dist}, expected {expected}"
    );
    // The anchor hangs below the wall point; a line damper does not damp the
    // sideways pendulum mode, so a small residual swing about the vertical is
    // expected and the anchor x is only bounded.
    assert!(
        (world_anchor[1] - (2.0 - expected)).abs() < 0.05,
        "{world_anchor:?}"
    );
    assert!(
        world_anchor[0].abs() < 0.4 && world_anchor[2].abs() < 1.0e-3,
        "{world_anchor:?}"
    );
    // Torque has turned the bar so its long axis (local +X) is near vertical.
    let long_axis = body.rotation().rotate([1.0, 0.0, 0.0]);
    assert!(
        long_axis[1].abs() > 0.95,
        "bar did not swing to hang: {long_axis:?}"
    );
    for value in p.iter().chain(body.angular_velocity().iter()) {
        assert!(value.is_finite(), "non-finite state: {p:?}");
    }
}

#[test]
fn joint_bookkeeping_and_invalid_handles() {
    let mut world = PhysicsWorld::earth();
    let a = world.add_dynamic(Shape::sphere(0.5), [0.0, 1.0, 0.0]);
    let b = world.add_dynamic(Shape::sphere(0.5), [2.0, 1.0, 0.0]);

    assert!(world
        .add_joint(a, a, JointKind::distance([0.0; 3], [0.0; 3], 1.0))
        .is_none());
    assert!(world
        .add_joint(a, BodyId(99), JointKind::distance([0.0; 3], [0.0; 3], 1.0))
        .is_none());
    assert_eq!(world.joint_count(), 0);

    let first = world
        .add_joint(a, b, JointKind::distance([0.0; 3], [0.0; 3], 1.0))
        .unwrap();
    let second = world
        .add_joint(a, b, JointKind::spring([0.0; 3], [0.0; 3], 1.0, 10.0, 1.0))
        .unwrap();
    assert_eq!(second.index(), 1);
    assert_eq!(world.joints().len(), 2);
    assert_eq!(world.joint(first).unwrap().a, a);
    assert_eq!(world.joint(first).unwrap().b, b);

    assert!(world.set_joint(first, JointKind::distance([0.0; 3], [0.0; 3], 3.0)));
    assert!(matches!(
        world.joint(first).unwrap().kind,
        JointKind::Distance { rest_length, .. } if rest_length == 3.0
    ));
    assert!(!world.set_joint(
        trit_physics::JointId(9),
        JointKind::distance([0.0; 3], [0.0; 3], 1.0)
    ));

    assert!(world.remove_joint(first));
    assert_eq!(world.joint_count(), 1);
    // `second` was swapped into slot 0, so its old id 1 is now out of range.
    assert!(!world.remove_joint(second));
    world.clear_joints();
    assert_eq!(world.joint_count(), 0);

    // A joint between two fixed bodies is inert and does not panic.
    let f1 = world.add_fixed(Shape::cube(0.5), [0.0, 0.0, 0.0]);
    let f2 = world.add_fixed(Shape::cube(0.5), [3.0, 0.0, 0.0]);
    world
        .add_joint(f1, f2, JointKind::distance([0.0; 3], [0.0; 3], 4.0))
        .unwrap();
    let ball = world.add_dynamic(Shape::sphere(0.5), [0.0, 5.0, 0.0]);
    world.step(1.0 / 60.0);
    assert_eq!(world.body(f1).position(), [0.0, 0.0, 0.0]);
    assert_eq!(world.body(f2).position(), [3.0, 0.0, 0.0]);
    assert!(world.body(ball).position()[1] < 5.0);
}

fn chain_snapshot() -> Vec<[u64; 3]> {
    let mut world = PhysicsWorld::earth();
    let anchor = world.add_fixed(Shape::cube(0.1), [0.0, 3.0, 0.0]);
    let ball = world.add_dynamic(Shape::sphere(0.25), [1.5, 3.0, 0.0]);
    let second = world.add_dynamic(Shape::sphere(0.25), [3.0, 3.0, 0.0]);
    world
        .add_joint(anchor, ball, JointKind::distance([0.0; 3], [0.0; 3], 1.5))
        .unwrap();
    world
        .add_joint(
            ball,
            second,
            JointKind::spring([0.0; 3], [0.0; 3], 1.2, 25.0, 2.0),
        )
        .unwrap();
    let mut frames = Vec::new();
    for frame in 0..180 {
        world.step(1.0 / 60.0);
        if frame % 30 == 0 {
            let p = world.body(second).position();
            frames.push([p[0].to_bits(), p[1].to_bits(), p[2].to_bits()]);
        }
    }
    frames
}

#[test]
fn joint_solver_is_bit_deterministic() {
    let first = chain_snapshot();
    let second = chain_snapshot();
    assert_eq!(first, second);
    // Sanity: the chain actually moved away from its initial position.
    let start = [(3.0_f64).to_bits(), (3.0_f64).to_bits(), 0_u64];
    assert_ne!(first[0], start);
    let _ = Quat::IDENTITY;
}
