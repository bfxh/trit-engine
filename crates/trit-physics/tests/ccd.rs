//! Continuous collision detection (adaptive sub-stepping) in `trit-physics`.

use trit_physics::{BodyDesc, JointKind, PhysicsWorld, Shape};

#[test]
fn fast_sphere_does_not_tunnel_through_thin_wall() {
    let build = |ccd: bool| {
        let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
        // Thin wall: x in [-0.05, 0.05], wide in y/z.
        world.add_fixed(Shape::cuboid([0.05, 2.0, 2.0]), [0.0, 0.0, 0.0]);
        let ball = world.add_body(
            BodyDesc::dynamic(Shape::sphere(0.05))
                .at([-0.2, 0.0, 0.0])
                .with_linear_velocity([30.0, 0.0, 0.0])
                .with_restitution(0.0),
        );
        world.config_mut().ccd = ccd;
        (world, ball)
    };

    // Without CCD the sphere jumps 0.5 m in one 1/60 s step, straight past the
    // 0.1 m wall: it ends up on the far side without ever touching it.
    let (mut plain, ball) = build(false);
    plain.step(1.0 / 60.0);
    assert!(
        plain.body(ball).position()[0] > 0.2,
        "without CCD the sphere tunnels: x = {}",
        plain.body(ball).position()[0]
    );

    // With CCD the step is split, the contact is found and the sphere stays
    // on the near side (or is pushed back out of the wall).
    let (mut world, ball) = build(true);
    for _ in 0..30 {
        let stats = world.step(1.0 / 60.0);
        assert!(stats.substeps > 1 || world.body(ball).linear_velocity()[0].abs() < 1.0e-3);
        let x = world.body(ball).position()[0];
        assert!(x < 0.0, "CCD sphere crossed the wall: x = {x}");
    }
    assert!(world.body(ball).position()[0] < 0.0);
}

#[test]
fn substep_count_scales_with_speed_and_is_capped() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    world.config_mut().ccd = true;
    let ball = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.0, 0.0, 0.0])
            .with_linear_velocity([1.0, 0.0, 0.0]),
    );
    // Slow: 1 m/s * 1/60 s = 0.0167 m << 0.5 * 0.5 = 0.25 m -> one pass.
    assert_eq!(world.step(1.0 / 60.0).substeps, 1);

    // 36 m/s: travel 0.6 m; allowed per sub-step 0.25 m -> ceil(2.4) = 3.
    world.body_mut(ball).set_linear_velocity([36.0, 0.0, 0.0]);
    assert_eq!(world.step(1.0 / 60.0).substeps, 3);

    // A huge speed is clamped to ccd_max_substeps.
    world.body_mut(ball).set_linear_velocity([600.0, 0.0, 0.0]);
    assert_eq!(world.step(1.0 / 60.0).substeps, 8);

    // Raising the cap lets the split follow the speed.
    world.config_mut().ccd_max_substeps = 64;
    assert_eq!(world.step(1.0 / 60.0).substeps, 40);

    // Disabling CCD always runs a single pass.
    world.config_mut().ccd = false;
    assert_eq!(world.step(1.0 / 60.0).substeps, 1);

    // CCD is opt-in: the default configuration never splits a step.
    assert!(!PhysicsWorld::earth().config().ccd);

    // Ordinary gravity scenes do not pay for sub-steps: a ball falling at
    // 9.81 m/s² moves 0.0027 m in its first 1/60 s step.
    let mut fall = PhysicsWorld::earth();
    let ball = fall.add_dynamic(Shape::sphere(0.5), [0.0, 5.0, 0.0]);
    let stats = fall.step(1.0 / 60.0);
    assert_eq!(stats.substeps, 1);
    assert!(fall.body(ball).position()[1] < 5.0);
}

#[test]
fn spinning_long_box_is_split_and_keeps_rotating() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    world.config_mut().ccd = true;
    let bar = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.05, 0.5, 0.05]))
            .at([0.0, 0.0, 0.0])
            .with_angular_velocity([0.0, 0.0, 300.0]),
    );
    // Bounding radius |half| = sqrt(0.0025 + 0.25 + 0.0025) = 0.505 m; the tip
    // travels 300 * 0.505 / 60 = 2.525 m vs allowed 0.05 * 0.5 = 0.025 m ->
    // far beyond the cap of 8 sub-steps.
    let stats = world.step(1.0 / 60.0);
    assert_eq!(stats.substeps, 8);
    // Free spin: 300 rad/s for 1/60 s is 5 rad about z; with sub-steps the
    // orientation integration stays exact (constant angular velocity).
    let expected = 5.0_f64;
    let rotated = world.body(bar).rotation().rotate([1.0, 0.0, 0.0]);
    let error = (rotated[0] - expected.cos()).abs() + (rotated[1] - expected.sin()).abs();
    assert!(error < 1.0e-6, "rotated = {rotated:?}, error = {error}");

    world.config_mut().ccd = false;
    assert_eq!(world.step(1.0 / 60.0).substeps, 1);
}

#[test]
fn ccd_is_deterministic_and_keeps_joints_together() {
    let run = || {
        let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
        world.config_mut().ccd = true;
        let anchor = world.add_fixed(Shape::sphere(0.1), [0.0, 0.0, 0.0]);
        let bob = world.add_body(
            BodyDesc::dynamic(Shape::sphere(0.1))
                .at([1.0, 0.0, 0.0])
                .with_linear_velocity([0.0, 30.0, 0.0]),
        );
        world
            .add_joint(anchor, bob, JointKind::distance([0.0; 3], [0.0; 3], 1.0))
            .expect("joint");
        let stats = world.step(1.0 / 60.0);
        (world, bob, stats)
    };
    let (world_a, bob_a, stats_a) = run();
    let (world_b, bob_b, stats_b) = run();
    assert!(stats_a.substeps > 1, "fast bob must be split");
    let pos_a = world_a.body(bob_a).position();
    let pos_b = world_b.body(bob_b).position();
    assert_eq!(pos_a, pos_b, "CCD must be deterministic");
    assert_eq!(stats_a, stats_b);
    // The distance rod keeps the bob on the sphere of radius 1 around the
    // anchor even though it tried to move 0.5 m in this step.
    let distance = (pos_a[0] * pos_a[0] + pos_a[1] * pos_a[1] + pos_a[2] * pos_a[2]).sqrt();
    assert!(
        (distance - 1.0).abs() < 0.05,
        "rod length drifted: {distance} at {pos_a:?}"
    );
    assert!(pos_a[1] > 0.2, "bob should have swung up: {pos_a:?}");
}

#[test]
fn speculative_contacts_stop_a_fast_sphere_without_substeps() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    world.add_fixed(Shape::cuboid([0.05, 2.0, 2.0]), [0.0, 0.0, 0.0]);
    let ball = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.05))
            .at([-0.2, 0.0, 0.0])
            .with_linear_velocity([30.0, 0.0, 0.0])
            .with_restitution(0.0),
    );
    world.config_mut().speculative_contacts = true;
    // Speculation does the work inside one step: no sub-stepping needed.
    let stats = world.step(1.0 / 60.0);
    assert_eq!(stats.substeps, 1);
    assert!(
        world.body(ball).position()[0] <= -0.099,
        "speculative bias must stop the sphere at the wall face: x = {}",
        world.body(ball).position()[0]
    );
    for _ in 0..30 {
        let stats = world.step(1.0 / 60.0);
        assert_eq!(stats.substeps, 1);
        let x = world.body(ball).position()[0];
        assert!(x < 0.0, "speculative sphere crossed the wall: x = {x}");
    }
    let x = world.body(ball).position()[0];
    assert!(
        (x + 0.1).abs() < 0.02,
        "resting against the near face: x = {x}"
    );
}

#[test]
fn speculative_contacts_stop_a_fast_box_against_a_thin_plate() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    world.add_fixed(Shape::cuboid([0.02, 2.0, 2.0]), [0.0, 0.0, 0.0]);
    let boxed = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.05, 0.05, 0.05]))
            .at([-0.25, 0.0, 0.0])
            .with_linear_velocity([40.0, 0.0, 0.0])
            .with_restitution(0.0),
    );
    world.config_mut().speculative_contacts = true;
    world.config_mut().ccd = false;
    let stats = world.step(1.0 / 60.0);
    assert_eq!(stats.substeps, 1);
    for _ in 0..30 {
        world.step(1.0 / 60.0);
        let x = world.body(boxed).position()[0];
        assert!(x < 0.0, "speculative box crossed the plate: x = {x}");
    }
    let x = world.body(boxed).position()[0];
    assert!((x + 0.07).abs() < 0.03, "box rests at plate face: x = {x}");
}

#[test]
fn speculative_contacts_are_opt_in() {
    assert!(!PhysicsWorld::earth().config().speculative_contacts);
}
