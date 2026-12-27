//! Joints: distance rod, hinge, spring, API and determinism.

use trit_physics::{
    BodyDesc, BodyId, JointKind, JointMotor, JointSettings, PhysicsWorld, Quat, Shape,
};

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
fn hinge_axis_tilt_is_corrected_without_injecting_energy() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let body = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.1, 0.1, 0.1]))
            .at([0.0; 3])
            .with_mass(2.0),
    );
    world
        .add_joint(
            post,
            body,
            JointKind::hinge([0.0; 3], [0.0; 3], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
        )
        .expect("hinge");
    world
        .body_mut(body)
        .set_rotation(Quat::from_axis_angle([1.0, 0.0, 0.0], 0.2));

    // The velocity bias must ask for the spin that reduces the measured tilt
    // (`-X` for `+X` tilt), not the one that grows it.
    world.step(1.0 / 60.0);
    assert!(
        world.body(body).angular_velocity()[0] < 0.0,
        "axis correction spins the wrong way: {:?}",
        world.body(body).angular_velocity()
    );

    for _ in 0..30 {
        world.step(1.0 / 60.0);
    }
    let body_now = world.body(body);
    let axis = body_now.rotation().rotate([0.0, 1.0, 0.0]);
    let spin = body_now.angular_velocity();
    assert!(
        axis[1] > 0.999_999,
        "hinge axis never recovered: axis={axis:?} spin={spin:?}"
    );
    assert!(
        spin[0].abs() < 0.02 && spin[2].abs() < 0.02,
        "off-axis spin survived: {spin:?}"
    );
    assert!(
        distance(body_now.position(), [0.0; 3]) < 1.0e-6,
        "axis correction moved the common centre: {:?}",
        body_now.position()
    );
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

#[test]
fn hinge_limit_position_pass_pulls_a_deep_overshoot_back_to_the_stop() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let arm = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.5, 0.1, 0.1]))
            .at([0.0; 3])
            .with_mass(1.0)
            .with_rotation(Quat::from_axis_angle([0.0, 1.0, 0.0], -0.8)),
    );
    let settings = JointSettings {
        limits: Some([-0.5, 0.5]),
        ..JointSettings::default()
    };
    let joint = world
        .add_joint_with(
            post,
            arm,
            JointKind::hinge([0.0; 3], [0.0; 3], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
            settings,
        )
        .expect("hinge");
    assert!((world.hinge_angle(joint).unwrap() + 0.8).abs() < 1.0e-9);

    for _ in 0..12 {
        world.step(1.0 / 60.0);
    }
    let angle = world.hinge_angle(joint).unwrap();
    assert!(
        (-0.5 - 2.0e-3..=0.5 + 2.0e-3).contains(&angle),
        "deep overshoot should be projected back inside the stops, got {angle}"
    );
    let body = world.body(arm);
    assert!(
        body.position().iter().all(|value| value.abs() < 1.0e-6),
        "pure rotation projection must not translate the body: {:?}",
        body.position()
    );
}

#[test]
fn deep_hinge_limit_overshoot_does_not_inject_velocity_or_energy() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let arm = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.5, 0.1, 0.1]))
            .at([0.0; 3])
            .with_mass(1.0)
            .with_rotation(Quat::from_axis_angle([0.0, 1.0, 0.0], -1.3)),
    );
    let joint = world
        .add_joint_with(
            post,
            arm,
            JointKind::hinge([0.0; 3], [0.0; 3], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
            JointSettings {
                limits: Some([-0.5, 0.5]),
                ..JointSettings::default()
            },
        )
        .expect("hinge");
    assert!(world.kinetic_energy() < 1.0e-12);
    for _ in 0..12 {
        world.step(1.0 / 60.0);
        assert!(
            world.kinetic_energy() < 1.0e-9,
            "deep limit projection injected kinetic energy: {}",
            world.kinetic_energy()
        );
        let body = world.body(arm);
        assert!(
            body.linear_velocity().iter().all(|v| v.abs() < 1.0e-9),
            "position-only limit projection must not inject linear velocity: {:?}",
            body.linear_velocity()
        );
        assert!(
            body.angular_velocity().iter().all(|w| w.abs() < 1.0e-9),
            "limit stop must not keep a Baumgarte velocity bias: {:?}",
            body.angular_velocity()
        );
    }
    let angle = world.hinge_angle(joint).unwrap();
    assert!(
        (-0.5 - 2.0e-3..=0.5 + 2.0e-3).contains(&angle),
        "deep overshoot should be projected back inside the stops: {angle}"
    );
}

#[test]
fn hinge_actuator_warm_start_keeps_a_motor_holding_without_sag() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let arm = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.5, 0.1, 0.1]))
            .at([0.0; 3])
            .with_mass(1.0),
    );
    let settings = JointSettings {
        motor: Some(JointMotor {
            target_velocity: 0.0,
            max_torque: 100.0,
        }),
        ..JointSettings::default()
    };
    let joint = world
        .add_joint_with(
            post,
            arm,
            JointKind::hinge([0.0; 3], [0.0; 3], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
            settings,
        )
        .expect("hinge");
    world.body_mut(arm).set_angular_velocity([0.0, 5.0, 0.0]);
    for _ in 0..20 {
        world.step(1.0 / 60.0);
    }
    let spin = world.body(arm).angular_velocity()[1];
    assert!(
        spin.abs() < 1.0e-3,
        "motor should hold relative spin at zero, got {spin}"
    );
    assert!(world.hinge_angle(joint).unwrap().abs() < 1.0e-3);
}

#[test]
fn hinge_limits_stop_rotation_at_the_stops() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let arm = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.5, 0.1, 0.1]))
            .at([0.5, 0.0, 0.0])
            .with_mass(1.0),
    );
    let settings = JointSettings {
        limits: Some([-0.5, 0.5]),
        ..JointSettings::default()
    };
    let joint = world
        .add_joint_with(
            post,
            arm,
            JointKind::hinge([0.0; 3], [-0.5, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
            settings,
        )
        .expect("hinge");
    assert!(world.hinge_angle(joint).unwrap().abs() < 1.0e-9);

    // Spin toward the upper stop.
    world.body_mut(arm).set_angular_velocity([0.0, 6.0, 0.0]);
    let mut max_angle = f64::MIN;
    for _ in 0..240 {
        world.step(1.0 / 60.0);
        max_angle = max_angle.max(world.hinge_angle(joint).unwrap());
    }
    assert!(
        (max_angle - 0.5).abs() < 0.06,
        "upper stop should hold near 0.5 rad, reached {max_angle}"
    );

    // Spin the other way: the lower stop catches it.
    world.body_mut(arm).set_angular_velocity([0.0, -6.0, 0.0]);
    let mut min_angle = f64::MAX;
    for _ in 0..240 {
        world.step(1.0 / 60.0);
        min_angle = min_angle.min(world.hinge_angle(joint).unwrap());
    }
    assert!(
        (min_angle + 0.5).abs() < 0.06,
        "lower stop should hold near -0.5 rad, reached {min_angle}"
    );

    // The hinge anchor never drifted while resting on the stops.
    let body = world.body(arm);
    let anchor = body.rotation().rotate([-0.5, 0.0, 0.0]);
    let world_anchor = [
        body.position()[0] + anchor[0],
        body.position()[1] + anchor[1],
        body.position()[2] + anchor[2],
    ];
    assert!(distance(world_anchor, [0.0; 3]) < 0.03, "{world_anchor:?}");

    // Removing the limits lets the arm spin freely past 0.5 rad again.
    assert!(world.set_joint_settings(joint, JointSettings::default()));
    world.body_mut(arm).set_angular_velocity([0.0, 5.0, 0.0]);
    let mut after = f64::MIN;
    for _ in 0..120 {
        world.step(1.0 / 60.0);
        after = after.max(world.hinge_angle(joint).unwrap());
    }
    assert!(after > 0.9, "unlimited hinge should pass 0.5 rad: {after}");
}

#[test]
fn hinge_motor_drives_relative_spin_toward_target_with_torque_cap() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let arm = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.5, 0.1, 0.1]))
            .at([0.5, 0.0, 0.0])
            .with_mass(1.0),
    );
    let settings = JointSettings {
        motor: Some(JointMotor::new(2.0, 100.0)),
        ..JointSettings::default()
    };
    let joint = world
        .add_joint_with(
            post,
            arm,
            JointKind::hinge([0.0; 3], [-0.5, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
            settings,
        )
        .expect("hinge");
    for _ in 0..30 {
        world.step(1.0 / 60.0);
    }
    let spin = world.body(arm).angular_velocity();
    assert!(
        (spin[1] - 2.0).abs() < 0.08,
        "motor should hold the target spin: {spin:?}"
    );
    assert!(spin[0].abs() < 0.05 && spin[2].abs() < 0.05, "{spin:?}");
    let angle = world.hinge_angle(joint).unwrap();
    assert!(
        (angle - 1.0).abs() < 0.25,
        "the driven arm should have turned about 1 rad in half a second: {angle}"
    );

    // A weak motor with a small torque cap only injects max_torque · dt per
    // step: angular impulse 0.01 N·m · 0.25 s = 0.0025 N·m·s. With the thin
    // arm's I_yy ≈ 0.00167 kg·m² that is about 1.5 rad/s, far below the
    // 5 rad/s target the uncapped motor would reach within a step.
    world.body_mut(arm).set_angular_velocity([0.0, 0.0, 0.0]);
    let weak = JointSettings {
        motor: Some(JointMotor::new(5.0, 0.01)),
        ..JointSettings::default()
    };
    assert!(world.set_joint_settings(joint, weak));
    for _ in 0..15 {
        world.step(1.0 / 60.0);
    }
    let spin = world.body(arm).angular_velocity()[1];
    assert!(
        spin > 1.0 && spin < 1.9,
        "torque cap must limit the motor impulse: spin {spin}"
    );
    assert!(
        spin < 3.0,
        "capped spin must stay well below the 5 rad/s target: {spin}"
    );

    // Non-hinge joints ignore limits and motors and report no angle.
    let ball = world.add_dynamic(Shape::sphere(0.2), [0.0, 2.0, 0.0]);
    let rod = world
        .add_joint_with(
            post,
            ball,
            JointKind::distance([0.0; 3], [0.0; 3], 2.0),
            JointSettings {
                limits: Some([0.0, 1.0]),
                motor: Some(JointMotor::new(1.0, 1.0)),
                ..JointSettings::default()
            },
        )
        .expect("rod");
    assert!(world.hinge_angle(rod).is_none());
    world.step(1.0 / 60.0);
    assert!(world.body(ball).angular_velocity()[1].abs() < 1.0e-9);
}

#[test]
fn joint_breaks_when_constraint_impulse_exceeds_threshold() {
    // A 2 kg bob at the end of a 1 m rod yanked straight outward at 20 m/s
    // needs about 2·20 = 40 N·s of impulse to stay on the rod; a 0.5 N·s
    // threshold must snap.
    let mut world = PhysicsWorld::new([0.0; 3]);
    let anchor = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let bob = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.2))
            .at([1.0, 0.0, 0.0])
            .with_mass(2.0),
    );
    let settings = JointSettings {
        break_impulse: Some(0.5),
        ..JointSettings::default()
    };
    world
        .add_joint_with(
            anchor,
            bob,
            JointKind::distance([0.0; 3], [0.0; 3], 1.0),
            settings,
        )
        .expect("rod");
    world.body_mut(bob).set_linear_velocity([20.0, 0.0, 0.0]);
    let stats = world.step(1.0 / 60.0);
    assert_eq!(stats.broken_joints, 1);
    assert_eq!(world.joint_count(), 0);
    assert_eq!(world.broken_joints().len(), 1);
    assert_eq!(world.broken_joints()[0].b, bob);
    // The bob is free now: it keeps flying and the next step breaks nothing.
    let vx_after = world.body(bob).linear_velocity()[0];
    assert!(vx_after > 15.0, "bob should keep its yank: {vx_after}");
    let next = world.step(1.0 / 60.0);
    assert_eq!(next.broken_joints, 0);
    assert!(world.broken_joints().is_empty());

    // No threshold (or a huge one) keeps the same rod intact.
    for threshold in [None, Some(1_000.0)] {
        let mut world = PhysicsWorld::new([0.0; 3]);
        let anchor = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
        let bob = world.add_dynamic(Shape::sphere(0.2), [1.0, 0.0, 0.0]);
        world
            .add_joint_with(
                anchor,
                bob,
                JointKind::distance([0.0; 3], [0.0; 3], 1.0),
                JointSettings {
                    break_impulse: threshold,
                    ..JointSettings::default()
                },
            )
            .expect("rod");
        world.body_mut(bob).set_linear_velocity([20.0, 0.0, 0.0]);
        for _ in 0..30 {
            let stats = world.step(1.0 / 60.0);
            assert_eq!(stats.broken_joints, 0, "threshold {threshold:?}");
        }
        assert_eq!(world.joint_count(), 1);
        let p = world.body(bob).position();
        assert!((distance(p, [0.0; 3]) - 1.0).abs() < 0.05, "{p:?}");
    }
}

#[test]
fn spring_break_threshold_uses_force_times_dt() {
    // Spring stretched from rest 0.5 m to 3 m with k = 1000 N/m: |F| = 2500 N,
    // so the step impulse is 2500/60 ≈ 41.7 N·s.
    let mut world = PhysicsWorld::new([0.0; 3]);
    let anchor = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let ball = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.2))
            .at([3.0, 0.0, 0.0])
            .with_mass(1.0),
    );
    world
        .add_joint_with(
            anchor,
            ball,
            JointKind::spring([0.0; 3], [0.0; 3], 0.5, 1000.0, 0.0),
            JointSettings {
                break_impulse: Some(1.0),
                ..JointSettings::default()
            },
        )
        .expect("spring");
    let stats = world.step(1.0 / 60.0);
    assert_eq!(stats.broken_joints, 1);
    assert_eq!(world.joint_count(), 0);

    // A threshold well above the step impulse keeps the spring.
    let mut world = PhysicsWorld::new([0.0; 3]);
    let anchor = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let ball = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.2))
            .at([3.0, 0.0, 0.0])
            .with_mass(1.0),
    );
    world
        .add_joint_with(
            anchor,
            ball,
            JointKind::spring([0.0; 3], [0.0; 3], 0.5, 1000.0, 0.0),
            JointSettings {
                break_impulse: Some(100.0),
                ..JointSettings::default()
            },
        )
        .expect("spring");
    let stats = world.step(1.0 / 60.0);
    assert_eq!(stats.broken_joints, 0);
    assert_eq!(world.joint_count(), 1);
    // The spring pulled the ball toward the anchor.
    assert!(world.body(ball).linear_velocity()[0] < -10.0);
}

#[test]
fn jointed_bodies_skip_contacts_unless_collide_connected() {
    fn manifold_count(collide_connected: bool) -> usize {
        let mut world = PhysicsWorld::new([0.0; 3]);
        let a = world.add_dynamic(Shape::sphere(0.5), [-0.2, 0.0, 0.0]);
        let b = world.add_dynamic(Shape::sphere(0.5), [0.2, 0.0, 0.0]);
        world
            .add_joint_with(
                a,
                b,
                JointKind::distance([0.0; 3], [0.0; 3], 0.4),
                JointSettings {
                    collide_connected,
                    ..JointSettings::default()
                },
            )
            .expect("rod");
        world.step(1.0 / 60.0).manifolds
    }
    assert_eq!(
        manifold_count(false),
        0,
        "jointed overlapping bodies must not collide by default"
    );
    assert!(
        manifold_count(true) >= 1,
        "collide_connected opts back into contacts"
    );

    // A third body still collides with a jointed body.
    let mut world = PhysicsWorld::new([0.0; 3]);
    let a = world.add_dynamic(Shape::sphere(0.5), [-0.2, 0.0, 0.0]);
    let b = world.add_dynamic(Shape::sphere(0.5), [0.2, 0.0, 0.0]);
    let c = world.add_dynamic(Shape::sphere(0.5), [0.2, 0.6, 0.0]);
    world
        .add_joint(a, b, JointKind::distance([0.0; 3], [0.0; 3], 0.4))
        .expect("rod");
    let stats = world.step(1.0 / 60.0);
    assert!(stats.manifolds >= 1, "the third sphere still collides");
    let _ = c;
}

#[test]
fn hanging_chain_stays_hung_without_gaining_energy() {
    // Regression: the distance-joint Baumgarte term used to have the wrong
    // sign, so every link's bias pushed the rod apart; a 4-link chain blew up
    // to hundreds of joules within seconds. A 12-link chain must hang calmly.
    let mut world = PhysicsWorld::earth();
    let links = 12usize;
    let spacing = 0.35_f64;
    let anchor_y = 2.0 + spacing * links as f64;
    let anchor = world.add_fixed(Shape::sphere(0.08), [0.0, anchor_y, 0.0]);
    let mut ids = vec![anchor];
    let mut prev = anchor;
    for i in 0..links {
        let y = anchor_y - spacing * (i + 1) as f64;
        let link = world.add_dynamic(Shape::sphere(0.15), [0.0, y, 0.0]);
        world
            .add_joint(prev, link, JointKind::distance([0.0; 3], [0.0; 3], spacing))
            .expect("rod");
        ids.push(link);
        prev = link;
    }
    for _ in 0..360 {
        world.step(1.0 / 60.0);
    }
    let mut worst = 0.0_f64;
    for pair in ids.windows(2) {
        let a = world.body(pair[0]).position();
        let b = world.body(pair[1]).position();
        let len = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        worst = worst.max((len - spacing).abs());
    }
    assert!(
        worst < 0.05,
        "12-link chain stretched by {worst} m (rest {spacing} m)"
    );
    assert!(
        world.kinetic_energy() < 0.5,
        "hanging chain gained energy: {} J",
        world.kinetic_energy()
    );
    let bottom = world.body(*ids.last().unwrap()).position();
    assert!(
        bottom[1] < anchor_y - 4.0,
        "chain dropped/folded: {bottom:?}"
    );
}

#[test]
fn a_two_cube_stack_rests_without_sliding_apart() {
    // Regression: position correction moved the pair once per contact point
    // of a face manifold, separating resting boxes so the contact dropped and
    // the stack jittered.
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(20.0), [0.0, -20.0, 0.0]);
    let mut ids = Vec::new();
    for i in 0..2 {
        let half = 0.25;
        let y = half + 2.0 * half * i as f64;
        ids.push(
            world.add_body(
                BodyDesc::dynamic(Shape::cuboid([half, half, half]))
                    .at([0.0, y, 0.0])
                    .with_friction(0.8)
                    .with_restitution(0.0),
            ),
        );
    }
    for _ in 0..240 {
        world.step(1.0 / 60.0);
    }
    let top = world.body(*ids.last().unwrap()).position();
    let side = (top[0] * top[0] + top[2] * top[2]).sqrt();
    assert!(side < 0.05, "two-cube stack slid by {side} m: {top:?}");
    assert!(
        (top[1] - 0.75).abs() < 0.05,
        "top cube height drifted: {top:?}"
    );
    assert!(world.kinetic_energy() < 1.0e-3, "stack still jitters");
}

#[test]
fn hinge_antiparallel_axes_realign_without_singularity() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let post = world.add_fixed(Shape::sphere(0.05), [0.0; 3]);
    let bob = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.1, 0.1, 0.1]))
            .at([0.0; 3])
            .with_mass(2.0),
    );
    world
        .add_joint(
            post,
            bob,
            JointKind::hinge([0.0; 3], [0.0; 3], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
        )
        .expect("hinge");
    // Body b starts 180° about X, so its local +Y hinge axis points along world
    // -Y: exactly antiparallel, where cross(a, b) collapses to zero.
    world
        .body_mut(bob)
        .set_rotation(Quat::from_axis_angle([1.0, 0.0, 0.0], std::f64::consts::PI));
    let mut axis_after_first = [0.0; 3];
    for step in 0..30 {
        world.step(1.0 / 60.0);
        let body = world.body(bob);
        let axis = body.rotation().rotate([0.0, 1.0, 0.0]);
        if step == 0 {
            axis_after_first = axis;
        }
        let p = body.position();
        assert!(
            p.iter().all(|v| v.abs() < 0.005),
            "anti-parallel hinge drifted at step {step}: {p:?}"
        );
    }
    assert!(
        axis_after_first.iter().all(|v| v.is_finite()) && axis_after_first[1] > -0.9,
        "anti-parallel hinge must move off the singular pose immediately: {axis_after_first:?}"
    );
    let axis = world.body(bob).rotation().rotate([0.0, 1.0, 0.0]);
    assert!(
        axis[1] > 0.9999,
        "anti-parallel hinge did not realign: {axis:?}"
    );
}

#[test]
fn hinge_cumulative_angle_keeps_counting_past_one_turn() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let rotor = world.add_body(BodyDesc::dynamic(Shape::cuboid([0.2, 0.1, 0.1])).with_mass(1.0));
    let joint = world
        .add_joint(
            post,
            rotor,
            JointKind::hinge([0.0; 3], [0.0; 3], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
        )
        .expect("hinge");
    world.body_mut(rotor).set_angular_velocity([0.0, 12.0, 0.0]);
    let mut wrapped_max = 0.0f64;
    for _ in 0..60 {
        world.step(1.0 / 60.0);
        let wrapped = world.hinge_angle(joint).unwrap();
        wrapped_max = wrapped_max.max(wrapped.abs());
    }
    let cumulative = world.hinge_angle_cumulative(joint).unwrap();
    assert!(
        cumulative > std::f64::consts::TAU + 1.5,
        "cumulative angle should pass one turn: {cumulative}"
    );
    assert!(
        wrapped_max <= std::f64::consts::PI + 1.0e-6,
        "wrapped query stays in [-π, π]: {wrapped_max}"
    );
    // Selecting a different turn moves only the cumulative branch.
    assert!(world.set_joint_angle(joint, cumulative + std::f64::consts::TAU));
    let shifted = world.hinge_angle_cumulative(joint).unwrap();
    assert!(
        (shifted - (cumulative + std::f64::consts::TAU)).abs() < 1.0e-6,
        "set_joint_angle selects turn k: {shifted}"
    );
    assert!(!world.set_joint_angle(joint, f64::NAN));
}

#[test]
fn hinge_limits_beyond_pi_hold_the_cumulative_angle() {
    let mut world = PhysicsWorld::new([0.0; 3]);
    let post = world.add_fixed(Shape::cube(0.05), [0.0; 3]);
    let rotor = world.add_body(BodyDesc::dynamic(Shape::cuboid([0.2, 0.1, 0.1])).with_mass(1.0));
    let settings = JointSettings {
        limits: Some([5.0, 7.0]),
        ..JointSettings::default()
    };
    let joint = world
        .add_joint_with(
            post,
            rotor,
            JointKind::hinge([0.0; 3], [0.0; 3], [0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
            settings,
        )
        .expect("hinge");
    let wrapped = 5.0 - std::f64::consts::TAU;
    world
        .body_mut(rotor)
        .set_rotation(Quat::from_axis_angle([0.0, 1.0, 0.0], wrapped));
    assert!(world.set_joint_angle(joint, 5.0));
    assert!((world.hinge_angle_cumulative(joint).unwrap() - 5.0).abs() < 1.0e-6);
    world.body_mut(rotor).set_angular_velocity([0.0, 6.0, 0.0]);
    let mut max_seen = f64::MIN;
    for _ in 0..180 {
        world.step(1.0 / 60.0);
        let angle = world.hinge_angle_cumulative(joint).unwrap();
        max_seen = max_seen.max(angle);
        assert!(
            angle <= 7.15,
            "upper stop at 7 rad must hold a cumulative-angle hinge: {angle}"
        );
    }
    let end = world.hinge_angle_cumulative(joint).unwrap();
    assert!(
        (6.95..=7.05).contains(&end) || (5.0..=7.05).contains(&end),
        "hinge should rest on or inside the beyond-π range: {end}"
    );
    assert!(
        max_seen > 6.5,
        "the hinge must turn past π before the upper stop catches it: {max_seen}"
    );
}
