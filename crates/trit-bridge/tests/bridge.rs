//! Bridge contract: unit conversions, shape mapping, import and export.

use trit_bridge::{
    body_shape, desc_from_body, export_body, export_body_to_world, export_zone, import_body,
    import_static, import_zone, m_s_to_mm_s, m_to_mm, mm_s_to_m_s, mm_to_m, mrad_s_to_rad_s,
    quat_from_q30, quat_to_q30, rad_s_to_mrad_s, static_center_mm, static_shape,
};
use trit_physics::{BodyKind, PhysicsWorld, Quat, Shape as PhysicsShape};
use trit_world::{Aabb, Body, Capsule, Shape as WorldShape, StaticBox, World, LAYER_DEFAULT};

fn cube(center: [i64; 3], half: [i64; 3]) -> Aabb {
    Aabb::new(
        [
            center[0] - half[0],
            center[1] - half[1],
            center[2] - half[2],
        ],
        [
            center[0] + half[0],
            center[1] + half[1],
            center[2] + half[2],
        ],
    )
}

fn q30_quarter_turn() -> [i32; 4] {
    let s = (std::f64::consts::FRAC_PI_4.sin() * 1_073_741_824.0).round() as i32;
    [0, 0, s, s]
}

#[test]
fn units_convert_both_ways() {
    assert_eq!(mm_to_m(-2500), -2.5);
    assert_eq!(m_to_mm(1.2345), 1235);
    assert_eq!(mm_s_to_m_s(1500), 1.5);
    assert_eq!(m_s_to_mm_s(-2.0004), -2000);
    assert_eq!(mrad_s_to_rad_s(2000), 2.0);
    assert_eq!(rad_s_to_mrad_s(-0.5), -500);
}

#[test]
fn quaternion_q30_round_trip() {
    let identity = quat_to_q30(Quat::IDENTITY);
    assert_eq!(identity, [0, 0, 0, 1_073_741_824]);
    let q = quat_from_q30(q30_quarter_turn());
    let rotated = q.rotate([1.0, 0.0, 0.0]);
    assert!(
        rotated[0].abs() < 1e-6 && (rotated[1] - 1.0).abs() < 1e-6,
        "{rotated:?}"
    );
    let back = quat_to_q30(q);
    for (a, b) in back.iter().zip(q30_quarter_turn().iter()) {
        assert!((a - b).abs() <= 2, "{back:?}");
    }
    // Negative-w input is canonicalised to w >= 0.
    let flipped = quat_to_q30(Quat {
        x: 0.0,
        y: 0.0,
        z: -q.z,
        w: -q.w,
    });
    assert_eq!(flipped, back);
    // Zero quaternion falls back to identity.
    assert_eq!(
        quat_to_q30(Quat {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 0.0
        }),
        identity
    );
    assert_eq!(quat_from_q30([0, 0, 0, 0]), Quat::IDENTITY);
}

#[test]
fn desc_maps_box_sphere_and_capsule_bodies() {
    let mut world = World::new(2_000);
    let box_id = world.spawn(
        1,
        cube([1_000, 500, -300], [100, 200, 300]),
        [1_500, -2_000, 0],
        5,
    );
    let sphere_id = world.spawn_capsule_filtered(
        1,
        [0, 800, 0],
        Capsule::new(250, 0),
        [0; 3],
        2,
        LAYER_DEFAULT,
        u16::MAX,
    );
    assert!(world.set_body_orientation_q30(1, sphere_id, q30_quarter_turn()));
    assert!(world.set_body_spin(1, sphere_id, [0, 0, 1_000]));
    let capsule_id = world.spawn_capsule_filtered(
        1,
        [0, 1_000, 0],
        Capsule::new(100, 300),
        [0, 0, 0],
        3,
        LAYER_DEFAULT,
        u16::MAX,
    );
    let stone_id = world.spawn(1, cube([0, -500, 0], [50, 50, 50]), [0; 3], 0);

    // Every shape accepts orientation and spin; only a missing body fails.
    assert!(world.set_body_orientation_q30(1, box_id, q30_quarter_turn()));
    assert!(world.set_body_orientation_q30(1, capsule_id, q30_quarter_turn()));
    assert!(!world.set_body_orientation_q30(1, 999, q30_quarter_turn()));
    // Put the box back upright so the rest of the test sees the plain body.
    assert!(world.set_body_orientation_q30(1, box_id, [0, 0, 0, 1_073_741_824]));

    let zone = world.zone(1).unwrap();
    let box_body = zone.body(box_id).unwrap();
    let box_desc = desc_from_body(box_body);
    assert_eq!(box_desc.kind, BodyKind::Dynamic);
    assert_eq!(box_desc.mass, Some(5.0));
    assert_eq!(box_desc.position, [1.0, 0.5, -0.3]);
    assert_eq!(box_desc.linear_velocity, [1.5, -2.0, 0.0]);
    assert_eq!(box_desc.rotation, Quat::IDENTITY);
    assert_eq!(box_desc.shape, PhysicsShape::cuboid([0.1, 0.2, 0.3]));
    assert_eq!(body_shape(box_body), box_desc.shape);

    let sphere_body = zone.body(sphere_id).unwrap();
    assert!(sphere_body.is_sphere());
    let sphere_desc = desc_from_body(sphere_body);
    assert_eq!(sphere_desc.shape, PhysicsShape::Sphere { radius: 0.25 });
    assert_eq!(sphere_desc.position, [0.0, 0.8, 0.0]);
    assert_eq!(sphere_desc.mass, Some(2.0));
    assert_eq!(sphere_desc.angular_velocity, [0.0, 0.0, 1.0]);
    assert!((sphere_desc.rotation.z - sphere_desc.rotation.w).abs() < 1e-9);
    assert_eq!(sphere_desc.rotation.w, sphere_desc.rotation.z);
    let rotated = sphere_desc.rotation.rotate([1.0, 0.0, 0.0]);
    assert!(rotated[0].abs() < 1e-6 && (rotated[1] - 1.0).abs() < 1e-6);

    let capsule_body = zone.body(capsule_id).unwrap();
    let capsule_desc = desc_from_body(capsule_body);
    assert_eq!(
        capsule_desc.shape,
        PhysicsShape::Capsule {
            radius: 0.1,
            half_height: 0.3
        }
    );
    // A rotated capsule imports its orientation too.
    assert!((capsule_desc.rotation.z - capsule_desc.rotation.w).abs() < 1e-9);
    assert_eq!(capsule_desc.angular_velocity, [0.0; 3]);
    assert_eq!(capsule_desc.mass, Some(3.0));

    let stone_body = zone.body(stone_id).unwrap();
    let stone_desc = desc_from_body(stone_body);
    assert_eq!(stone_desc.kind, BodyKind::Fixed);
    assert_eq!(stone_desc.mass, None);
    assert_eq!(stone_desc.position, [0.0, -0.5, 0.0]);

    let mut physics = PhysicsWorld::earth();
    let handles: Vec<_> = [box_body, sphere_body, capsule_body, stone_body]
        .iter()
        .map(|body| import_body(&mut physics, body))
        .collect();
    assert_eq!(physics.len(), 4);
    assert_eq!(physics.body(handles[0]).kind(), BodyKind::Dynamic);
    assert!((physics.body(handles[0]).mass() - 5.0).abs() < 1e-12);
    assert_eq!(
        physics.body(handles[1]).shape(),
        PhysicsShape::Sphere { radius: 0.25 }
    );
    assert_eq!(physics.body(handles[2]).shape(), capsule_desc.shape);
    assert_eq!(physics.body(handles[3]).kind(), BodyKind::Fixed);
    assert_eq!(physics.body(handles[3]).mass(), 0.0);
}

#[test]
fn static_shapes_and_centers() {
    let wall = StaticBox::new(7, Aabb::new([-500, -200, 0], [1_500, 0, 400]));
    assert_eq!(
        static_shape(&wall),
        PhysicsShape::Box {
            half_extents: [1.0, 0.1, 0.2]
        }
    );
    assert_eq!(static_center_mm(&wall), [500, -100, 200]);

    let capsule_wall = StaticBox::new_capsule_filtered(
        8,
        [100, 900, -200],
        Capsule::new(150, 300),
        LAYER_DEFAULT,
        u16::MAX,
    );
    assert_eq!(
        static_shape(&capsule_wall),
        PhysicsShape::Capsule {
            radius: 0.15,
            half_height: 0.3
        }
    );
    assert_eq!(static_center_mm(&capsule_wall), [100, 900, -200]);

    let ball_wall = StaticBox::new_capsule_filtered(
        9,
        [0, 0, 0],
        Capsule::new(200, 0),
        LAYER_DEFAULT,
        u16::MAX,
    );
    assert_eq!(
        static_shape(&ball_wall),
        PhysicsShape::Sphere { radius: 0.2 }
    );

    let mut physics = PhysicsWorld::earth();
    let handle = import_static(&mut physics, &wall);
    let body = physics.body(handle);
    assert_eq!(body.kind(), BodyKind::Fixed);
    assert_eq!(body.position(), [0.5, -0.1, 0.2]);
    assert_eq!(
        body.shape(),
        PhysicsShape::Box {
            half_extents: [1.0, 0.1, 0.2]
        }
    );
}

#[test]
fn import_zone_and_export_zone_move_the_world_bodies() {
    let mut world = World::new(2_000);
    let floor = world.add_static(1, Aabb::new([-5_000, -200, -5_000], [5_000, 0, 5_000]));
    let ball = world.spawn_capsule_filtered(
        1,
        [0, 2_000, 0],
        Capsule::new(200, 0),
        [0; 3],
        1,
        LAYER_DEFAULT,
        u16::MAX,
    );

    let mut physics = PhysicsWorld::earth();
    let imported = import_zone(&mut physics, &world, 1);
    assert_eq!(imported.bodies.len(), 1);
    assert_eq!(imported.bodies[0].0, ball);
    assert_eq!(imported.statics.len(), 1);
    assert_eq!(imported.statics[0].0, floor);
    assert_eq!(physics.len(), 2);
    assert!(import_zone(&mut physics, &world, 42).bodies.is_empty());

    // Let the ball fall onto the floor (the static top is at y = 0, ball
    // radius 0.2 m, so it should rest with its centre near y = 0.2 m).
    for _ in 0..180 {
        physics.step(1.0 / 60.0);
    }
    let written = export_zone(&mut world, 1, &imported.bodies, &physics);
    assert_eq!(written, 1);
    let body = world.zone(1).unwrap().body(ball).unwrap();
    let y_m = body.center_mm[1] as f64 / 1000.0;
    assert!(y_m < 0.5, "ball fell: y = {y_m}");
    assert!((y_m - 0.2).abs() < 0.05, "ball rests on floor: y = {y_m}");

    // The integer solver's copy moved with the export: stepping the world
    // from here starts the body at the exported centre instead of y = 2000.
    world.tick(16_666_667);
    let after = world.zone(1).unwrap().body(ball).unwrap();
    assert!((after.prev_center_mm[1] as f64 / 1000.0 - y_m).abs() < 0.1);
    assert!(after.prev_center_mm[1] < 600);
}

#[test]
fn export_writes_orientation_and_spin_for_sphere_and_box() {
    let mut world = World::new(2_000);
    let ball = world.spawn_capsule_filtered(
        1,
        [0, 1_000, 0],
        Capsule::new(200, 0),
        [0; 3],
        1,
        LAYER_DEFAULT,
        u16::MAX,
    );
    let box_body = world.spawn(1, cube([2_000, 0, 0], [100, 100, 100]), [0; 3], 1);

    let mut physics = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let ball_handle = import_body(&mut physics, world.zone(1).unwrap().body(ball).unwrap());
    let box_handle = import_body(&mut physics, world.zone(1).unwrap().body(box_body).unwrap());

    let q = Quat::from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2);
    physics
        .body_mut(ball_handle)
        .set_position([1.5, -0.25, 0.75]);
    physics.body_mut(ball_handle).set_rotation(q);
    physics
        .body_mut(ball_handle)
        .set_linear_velocity([0.5, 0.0, 0.0]);
    physics
        .body_mut(ball_handle)
        .set_angular_velocity([0.0, 0.0, 2.0]);

    physics.body_mut(box_handle).set_position([3.5, 1.0, -1.0]);
    physics.body_mut(box_handle).set_rotation(q);
    physics
        .body_mut(box_handle)
        .set_linear_velocity([0.0, -1.5, 0.0]);

    assert!(export_body_to_world(
        &mut world,
        1,
        ball,
        physics.body(ball_handle)
    ));
    assert!(export_body_to_world(
        &mut world,
        1,
        box_body,
        physics.body(box_handle)
    ));
    assert!(!export_body_to_world(
        &mut world,
        1,
        999,
        physics.body(box_handle)
    ));

    let zone = world.zone(1).unwrap();
    let written_ball = zone.body(ball).unwrap();
    assert_eq!(written_ball.center_mm, [1_500, -250, 750]);
    assert_eq!(written_ball.velocity_mm_s, [500, 0, 0]);
    assert_eq!(written_ball.angular_velocity_mrad_s, [0, 0, 2_000]);
    let expected = quat_to_q30(q);
    for (a, b) in written_ball.orientation_q30.iter().zip(expected.iter()) {
        assert!(
            (a - b).abs() <= 1,
            "{:?} vs {:?}",
            written_ball.orientation_q30,
            expected
        );
    }
    assert_eq!(
        written_ball.prev_orientation_q30,
        written_ball.orientation_q30
    );
    assert_eq!(written_ball.sphere_radius_mm(), Some(200));

    let written_box = zone.body(box_body).unwrap();
    assert_eq!(written_box.center_mm, [3_500, 1_000, -1_000]);
    assert_eq!(written_box.velocity_mm_s, [0, -1_500, 0]);
    // A box now carries its physics rotation back into the world too.
    for (a, b) in written_box.orientation_q30.iter().zip(expected.iter()) {
        assert!(
            (a - b).abs() <= 1,
            "{:?} vs {:?}",
            written_box.orientation_q30,
            expected
        );
    }
    assert_eq!(
        written_box.prev_orientation_q30,
        written_box.orientation_q30
    );
    assert_eq!(written_box.angular_velocity_mrad_s, [0; 3]);
}

#[test]
fn export_body_into_plain_value_leaves_interpolation_fields_alone() {
    let mut body = Body {
        id: 3,
        half_mm: [100, 100, 100],
        center_mm: [10, 20, 30],
        prev_center_mm: [-10, -20, -30],
        velocity_mm_s: [1, 2, 3],
        orientation_q30: trit_world::IDENTITY_ORIENTATION_Q30,
        prev_orientation_q30: trit_world::IDENTITY_ORIENTATION_Q30,
        angular_velocity_mrad_s: [0; 3],
        support_velocity_mm_s: [7, 8, 9],
        mass: 1,
        layer: LAYER_DEFAULT,
        mask: u16::MAX,
        stuck_ticks: 4,
        shape: WorldShape::Capsule(Capsule::new(100, 0)),
        asset: 0,
        friction_permille: trit_world::DEFAULT_BODY_FRICTION_PERMILLE,
    };
    let mut physics = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let handle = physics.add_dynamic(PhysicsShape::sphere(0.1), [1.0, 2.0, 3.0]);
    let rigid = physics.body(handle);
    export_body(rigid, &mut body);
    assert_eq!(body.center_mm, [1_000, 2_000, 3_000]);
    assert_eq!(body.velocity_mm_s, [0, 0, 0]);
    assert_eq!(body.prev_center_mm, [-10, -20, -30]);
    assert_eq!(body.support_velocity_mm_s, [7, 8, 9]);
    assert_eq!(body.stuck_ticks, 4);
}

#[test]
fn per_body_friction_round_trips_through_import_and_export() {
    let mut world = World::new(2_000);
    let id = world.spawn(1, cube([0, 100, 0], [100, 100, 100]), [0, 0, 0], 2);
    for (permille, coefficient) in [(0u16, 0.0), (250, 0.25), (1_000, 1.0)] {
        assert!(world.set_body_friction(1, id, permille));
        let body = *world.zone(1).unwrap().body(id).unwrap();
        let desc = desc_from_body(&body);
        assert!(
            (desc.friction - coefficient).abs() < 1e-12,
            "{permille}‰ -> {}",
            desc.friction
        );
    }

    // Exporting the solved pose preserves the material fields untouched.
    let mut physics = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let handle = physics.add_body(desc_from_body(world.zone(1).unwrap().body(id).unwrap()));
    let rigid = physics.body(handle);
    assert!(export_body_to_world(&mut world, 1, id, rigid));
    assert_eq!(
        world.zone(1).unwrap().body(id).unwrap().friction_permille,
        1_000
    );
}

#[test]
fn joint_kinds_convert_both_ways() {
    use trit_bridge::{
        axis_from_micro, axis_to_micro, joint_kind_from_physics, joint_kind_to_physics,
    };
    use trit_physics::JointKind as PhysicsJoint;
    use trit_world::JointKind as WorldJoint;

    let distance = WorldJoint::Distance {
        anchor_a_mm: [1_000, -250, 500],
        anchor_b_mm: [-2_000, 0, 750],
        rest_mm: 1_500,
    };
    match joint_kind_to_physics(&distance) {
        PhysicsJoint::Distance {
            local_anchor_a,
            local_anchor_b,
            rest_length,
        } => {
            assert_eq!(local_anchor_a, [1.0, -0.25, 0.5]);
            assert_eq!(local_anchor_b, [-2.0, 0.0, 0.75]);
            assert_eq!(rest_length, 1.5);
        }
        other => panic!("expected a distance joint, got {other:?}"),
    }
    assert_eq!(
        joint_kind_from_physics(&joint_kind_to_physics(&distance)),
        distance
    );

    let hinge = WorldJoint::Hinge {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [100, 0, 0],
        axis_a_micro: [0, 600_000, 800_000],
        axis_b_micro: [0, 0, 1_000_000],
    };
    match joint_kind_to_physics(&hinge) {
        PhysicsJoint::Hinge {
            local_axis_a,
            local_axis_b,
            ..
        } => {
            assert_eq!(local_axis_a, [0.0, 0.6, 0.8]);
            assert_eq!(local_axis_b, [0.0, 0.0, 1.0]);
        }
        other => panic!("expected a hinge joint, got {other:?}"),
    }
    assert_eq!(
        joint_kind_from_physics(&joint_kind_to_physics(&hinge)),
        hinge
    );
    assert_eq!(
        axis_to_micro([0.0, -2.0, 0.0]),
        [0, -1_000_000, 0],
        "non-unit physics axes are clamped to the world domain"
    );
    assert_eq!(axis_from_micro([0, -1_000_000, 0]), [0.0, -1.0, 0.0]);

    let spring = WorldJoint::Spring {
        anchor_a_mm: [0, 0, 0],
        anchor_b_mm: [0, 500, 0],
        rest_mm: 400,
        stiffness_n_m: 40,
        damping_ns_m: 4,
    };
    match joint_kind_to_physics(&spring) {
        PhysicsJoint::Spring {
            rest_length,
            stiffness,
            damping,
            ..
        } => {
            assert_eq!(rest_length, 0.4);
            assert_eq!(stiffness, 40.0);
            assert_eq!(damping, 4.0);
        }
        other => panic!("expected a spring joint, got {other:?}"),
    }
    assert_eq!(
        joint_kind_from_physics(&joint_kind_to_physics(&spring)),
        spring
    );

    // Values outside the world domain come back clamped but valid.
    let wild = PhysicsJoint::spring([0.0015, 0.0, 0.0], [0.0; 3], -1.0, 1.0e12, 1.0e12);
    let converted = joint_kind_from_physics(&wild);
    assert!(converted.is_valid());
    match converted {
        WorldJoint::Spring {
            anchor_a_mm,
            rest_mm,
            stiffness_n_m,
            damping_ns_m,
            ..
        } => {
            assert_eq!(anchor_a_mm, [2, 0, 0]);
            assert_eq!(rest_mm, 0);
            assert_eq!(stiffness_n_m, trit_world::MAX_SPRING_STIFFNESS_N_M);
            assert_eq!(damping_ns_m, trit_world::MAX_SPRING_DAMPING_NS_M);
        }
        other => panic!("expected a spring joint, got {other:?}"),
    }
}

#[test]
fn import_zone_brings_joints_into_physics() {
    use trit_bridge::joint_kind_to_physics;
    use trit_world::JointKind as WorldJoint;

    let mut world = World::new(2_000);
    let a = world.spawn(1, cube([0, 1_000, 0], [100, 100, 100]), [0; 3], 1);
    let b = world.spawn(1, cube([800, 1_000, 0], [100, 100, 100]), [0; 3], 1);
    let c = world.spawn(2, cube([0, 1_000, 0], [100, 100, 100]), [0; 3], 1);
    let d = world.spawn(2, cube([800, 1_000, 0], [100, 100, 100]), [0; 3], 1);
    let rod = WorldJoint::Distance {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm: 800,
    };
    let world_joint = world.add_joint(1, a, b, rod).expect("joint added");
    let other_zone = WorldJoint::Spring {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm: 800,
        stiffness_n_m: 40,
        damping_ns_m: 4,
    };
    world
        .add_joint(2, c, d, other_zone)
        .expect("second joint added");

    let mut physics = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let imported = import_zone(&mut physics, &world, 1);
    assert_eq!(imported.bodies.len(), 2);
    assert_eq!(imported.joints.len(), 1, "only zone 1 joints are imported");
    assert_eq!(imported.joints[0].0, world_joint);
    assert_eq!(physics.joint_count(), 1);

    let handle = imported.joints[0].1;
    let joint = physics.joint(handle).expect("imported joint exists");
    assert_eq!(joint.a, imported.bodies[0].1);
    assert_eq!(joint.b, imported.bodies[1].1);
    assert_eq!(joint.kind, joint_kind_to_physics(&rod));

    // Pull body B away and let the imported rod pull it back to 0.8 m.
    physics
        .body_mut(imported.bodies[1].1)
        .set_position([1.8, 1.0, 0.0]);
    for _ in 0..120 {
        physics.step(1.0 / 60.0);
    }
    let a_pos = physics.body(imported.bodies[0].1).position();
    let b_pos = physics.body(imported.bodies[1].1).position();
    let distance = ((b_pos[0] - a_pos[0]).powi(2)
        + (b_pos[1] - a_pos[1]).powi(2)
        + (b_pos[2] - a_pos[2]).powi(2))
    .sqrt();
    assert!(
        (distance - 0.8).abs() < 0.05,
        "physics rod holds the imported rest length: {distance}"
    );

    // A joint whose bodies are missing from the table is skipped, not invented.
    let stray = trit_world::WorldJoint {
        id: 99,
        zone: 1,
        a,
        b: 123_456,
        kind: rod,
        settings: trit_world::WorldJointSettings::default(),
        angle_urad: 0,
    };
    assert!(trit_bridge::import_joint(&mut physics, &imported.bodies, &stray).is_none());
    assert_eq!(physics.joint_count(), 1);
}

#[test]
fn cumulative_hinge_angle_maps_between_world_and_physics() {
    use trit_bridge::{
        export_joint_angle_to_world, export_zone_joints, joint_angle_from_physics,
        joint_angle_to_physics,
    };
    use trit_world::JointKind as WorldJoint;

    assert_eq!(joint_angle_to_physics(1_500_000), 1.5);
    assert_eq!(joint_angle_from_physics(-1.5), -1_500_000);
    assert_eq!(joint_angle_from_physics(f64::NAN), 0);

    let mut world = World::new(2_000);
    let post = world.spawn(1, cube([0, 1_000, 0], [100, 100, 100]), [0; 3], 0);
    let arm = world.spawn(1, cube([800, 1_000, 0], [100, 100, 100]), [0; 3], 1);
    let hinge = WorldJoint::Hinge {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [-800, 0, 0],
        axis_a_micro: [0, 1_000_000, 0],
        axis_b_micro: [0, 1_000_000, 0],
    };
    let world_joint = world.add_joint(1, post, arm, hinge).expect("hinge");
    // Bodies stay on wrapped 0; select turn 1 (2π).
    assert!(world.set_joint_angle(world_joint, 6_283_186));
    let mut physics = PhysicsWorld::new([0.0; 3]);
    let imported = import_zone(&mut physics, &world, 1);
    assert_eq!(imported.joints.len(), 1);
    let (imported_world_id, handle) = imported.joints[0];
    assert_eq!(imported_world_id, world_joint);
    let carried = physics.hinge_angle_cumulative(handle).expect("hinge angle");
    assert!(
        (carried - std::f64::consts::TAU).abs() < 1.0e-4,
        "import carries the selected turn: {carried}"
    );

    // Rotate physics body B by 0.5 rad and declare turn 1 + 0.5 rad; the
    // export writes the full cumulative angle back, not just 0.5.
    physics
        .body_mut(imported.bodies[1].1)
        .set_rotation(Quat::from_axis_angle([0.0, 1.0, 0.0], 0.5));
    assert!(physics.set_joint_angle(handle, std::f64::consts::TAU + 0.5));
    assert!(export_joint_angle_to_world(
        &mut world,
        world_joint,
        &physics,
        handle
    ));
    let exported = world.joint(world_joint).expect("world joint").angle_urad;
    let expected = ((std::f64::consts::TAU + 0.5) * 1_000_000.0).round() as i64;
    assert!(
        (exported - expected).abs() <= 50,
        "export carries cumulative angle: {exported} vs {expected}"
    );
    assert_eq!(
        export_zone_joints(&mut world, &imported.joints, &physics),
        1
    );
    assert!(!export_joint_angle_to_world(
        &mut world, 99, &physics, handle
    ));
}

#[test]
fn joint_settings_map_between_world_and_physics_units() {
    use trit_bridge::{joint_settings_from_physics, joint_settings_to_physics};
    use trit_physics::{JointMotor, JointSettings as PhysicsJointSettings};
    use trit_world::{WorldJointMotor, WorldJointSettings};

    let defaults = WorldJointSettings::default();
    assert_eq!(
        joint_settings_to_physics(&defaults),
        PhysicsJointSettings::default(),
        "defaults match: unlimited, no motor, non-breaking, connected pair filtered"
    );
    assert_eq!(
        joint_settings_from_physics(&PhysicsJointSettings::default()),
        defaults
    );

    // kg·mm/s ↔ N·s is 1000:1; limits are µrad ↔ rad (1e6:1), motor target
    // mrad/s ↔ rad/s (1000:1) and torque mN·m ↔ N·m (1000:1).
    let world_settings = WorldJointSettings {
        limits_urad: Some([-500_000, 750_000]),
        motor: Some(WorldJointMotor {
            target_velocity_mrad_s: 1_500,
            max_torque_mnm: 2_500,
        }),
        break_impulse: Some(2_500),
        collide_connected: true,
    };
    let physics_settings = joint_settings_to_physics(&world_settings);
    assert_eq!(physics_settings.limits, Some([-0.5, 0.75]));
    let motor = physics_settings.motor.expect("motor");
    assert_eq!(motor.target_velocity, 1.5);
    assert_eq!(motor.max_torque, 2.5);
    assert_eq!(physics_settings.break_impulse, Some(2.5));
    assert!(physics_settings.collide_connected);
    assert_eq!(
        joint_settings_from_physics(&physics_settings),
        world_settings
    );
    for value in [0i64, 1, 12_345, 1_000_000] {
        let round = WorldJointSettings {
            limits_urad: Some([-value, value]),
            motor: Some(WorldJointMotor {
                target_velocity_mrad_s: value,
                max_torque_mnm: value,
            }),
            break_impulse: Some(value),
            collide_connected: value % 2 == 1,
        };
        assert_eq!(
            joint_settings_from_physics(&joint_settings_to_physics(&round)),
            round,
            "integral units round-trip exactly: {value}"
        );
    }

    // Thresholds round to the nearest kg·mm/s; zero is a real threshold, while
    // negative and non-finite values become unlimited.
    let from_physics = |threshold: Option<f64>| {
        joint_settings_from_physics(&PhysicsJointSettings {
            break_impulse: threshold,
            collide_connected: false,
            ..PhysicsJointSettings::default()
        })
        .break_impulse
    };
    assert_eq!(from_physics(Some(0.0)), Some(0));
    assert_eq!(from_physics(Some(0.0004)), Some(0));
    assert_eq!(from_physics(Some(0.0005)), Some(1));
    assert_eq!(from_physics(Some(-1.0)), None);
    assert_eq!(from_physics(Some(f64::NAN)), None);
    assert_eq!(from_physics(Some(f64::INFINITY)), None);
    assert_eq!(from_physics(Some(1.0e30)), Some(i64::MAX));

    // Limits round in microradians; non-finite or reversed limits are dropped.
    let limits = |value: Option<[f64; 2]>| {
        joint_settings_from_physics(&PhysicsJointSettings {
            limits: value,
            ..PhysicsJointSettings::default()
        })
        .limits_urad
    };
    assert_eq!(
        limits(Some([-0.1234567, 0.7654321])),
        Some([-123_457, 765_432])
    );
    assert_eq!(limits(Some([1.0, 0.5])), None);
    assert_eq!(limits(Some([f64::NAN, 1.0])), None);
    assert_eq!(limits(Some([f64::NEG_INFINITY, 1.0])), None);
    assert_eq!(limits(Some([-2.0, 2.0])), Some([-2_000_000, 2_000_000]));

    // Motor targets round to mrad/s and torques to mN·m; invalid motors drop.
    let motor = |value: Option<JointMotor>| {
        joint_settings_from_physics(&PhysicsJointSettings {
            motor: value,
            ..PhysicsJointSettings::default()
        })
        .motor
    };
    assert_eq!(
        motor(Some(JointMotor::new(1.2345, 0.0067))),
        Some(WorldJointMotor {
            target_velocity_mrad_s: 1_235,
            max_torque_mnm: 7,
        })
    );
    // `JointMotor::new` sanitizes invalid values, so build the raw fields here
    // to verify the bridge itself drops them.
    assert_eq!(
        motor(Some(JointMotor {
            target_velocity: f64::NAN,
            max_torque: 1.0,
        })),
        None
    );
    assert_eq!(
        motor(Some(JointMotor {
            target_velocity: 1.0,
            max_torque: -0.5,
        })),
        None
    );
    assert_eq!(
        motor(Some(JointMotor {
            target_velocity: 1.0,
            max_torque: f64::INFINITY,
        })),
        None
    );

    let physics_only = PhysicsJointSettings {
        limits: Some([-0.5, 0.5]),
        motor: Some(JointMotor::new(2.0, 8.0)),
        break_impulse: Some(0.75),
        collide_connected: true,
    };
    assert_eq!(
        joint_settings_from_physics(&physics_only),
        WorldJointSettings {
            limits_urad: Some([-500_000, 500_000]),
            motor: Some(WorldJointMotor {
                target_velocity_mrad_s: 2_000,
                max_torque_mnm: 8_000,
            }),
            break_impulse: Some(750),
            collide_connected: true,
        }
    );
}

#[test]
fn import_zone_carries_joint_settings_into_physics() {
    let mut world = World::new(2_000);
    let a = world.spawn(1, cube([0, 1_000, 0], [100, 100, 100]), [0; 3], 1);
    let b = world.spawn(1, cube([800, 1_000, 0], [100, 100, 100]), [0; 3], 1);
    let kind = trit_world::JointKind::Hinge {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [-800, 0, 0],
        axis_a_micro: [0, 1_000_000, 0],
        axis_b_micro: [0, 1_000_000, 0],
    };
    let settings = trit_world::WorldJointSettings {
        limits_urad: Some([-250_000, 250_000]),
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 4_000,
        }),
        break_impulse: Some(4_200),
        collide_connected: true,
    };
    let world_joint = world
        .add_joint_with_settings(1, a, b, kind, settings)
        .expect("joint added");
    let mut physics = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let imported = import_zone(&mut physics, &world, 1);
    assert_eq!(
        imported.joints,
        vec![(world_joint, trit_physics::JointId(0))]
    );
    let joint = physics.joint(imported.joints[0].1).expect("joint exists");
    assert_eq!(joint.settings.limits, Some([-0.25, 0.25]));
    let motor = joint.settings.motor.expect("motor");
    assert_eq!(motor.target_velocity, 1.0);
    assert_eq!(motor.max_torque, 4.0);
    assert_eq!(joint.settings.break_impulse, Some(4.2));
    assert!(joint.settings.collide_connected);
}
