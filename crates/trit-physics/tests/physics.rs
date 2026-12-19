use trit_physics::{meters_to_mm, mm_to_meters, BodyDesc, BodyKind, PhysicsWorld, Quat, Shape};

fn approx(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn free_fall_matches_semi_implicit_euler() {
    let mut world = PhysicsWorld::new([0.0, -10.0, 0.0]);
    let body = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.0, 10.0, 0.0])
            .with_mass(2.0),
    );
    for _ in 0..5 {
        let stats = world.step(0.1);
        assert_eq!(stats.dynamic_bodies, 1);
    }
    let state = world.body(body);
    // v = g*t = -5; y = 10 - g*dt^2 * (1+2+3+4+5) = 8.5.
    assert!(approx(state.linear_velocity()[1], -5.0, 1e-9));
    assert!(approx(state.position()[1], 8.5, 1e-9));
    assert_eq!(state.kind(), BodyKind::Dynamic);
    // Invalid dt is ignored.
    let before = world.body(body).position();
    assert_eq!(world.step(0.0), Default::default());
    assert_eq!(world.step(f64::NAN), Default::default());
    assert_eq!(world.body(body).position(), before);
}

#[test]
fn sphere_rests_on_ground_without_sinking() {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(5.0), [0.0, -5.0, 0.0]);
    let ball = world.add_dynamic(Shape::sphere(0.5), [0.0, 2.0, 0.0]);
    world.body_mut(ball).set_restitution(0.0);
    world.body_mut(ball).set_friction(0.6);
    for _ in 0..360 {
        world.step(1.0 / 60.0);
    }
    let state = world.body(ball);
    let y = state.position()[1];
    assert!(y > 0.47 && y < 0.56, "ball settled at y={y}");
    assert!(state.linear_velocity()[1].abs() < 0.05);
    assert!(state.position()[0].abs() < 1e-6);
    assert!(!world.contacts().is_empty(), "resting ball keeps a contact");
}

#[test]
fn equal_spheres_swap_velocities_with_full_restitution() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let a = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([-0.55, 0.0, 0.0])
            .with_linear_velocity([2.0, 0.0, 0.0])
            .with_restitution(1.0),
    );
    let b = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.55, 0.0, 0.0])
            .with_linear_velocity([-2.0, 0.0, 0.0])
            .with_restitution(1.0),
    );
    for _ in 0..40 {
        world.step(1.0 / 120.0);
    }
    let va = world.body(a).linear_velocity()[0];
    let vb = world.body(b).linear_velocity()[0];
    assert!(approx(va, -2.0, 0.25), "va={va}");
    assert!(approx(vb, 2.0, 0.25), "vb={vb}");
    // Separating afterwards.
    assert!(world.body(b).position()[0] > world.body(a).position()[0] + 1.0);
}

#[test]
fn inelastic_collision_conserves_momentum_with_different_masses() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let a = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([-0.55, 0.0, 0.0])
            .with_mass(1.0)
            .with_linear_velocity([3.0, 0.0, 0.0])
            .with_restitution(0.0),
    );
    let b = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.55, 0.0, 0.0])
            .with_mass(3.0)
            .with_linear_velocity([-1.0, 0.0, 0.0])
            .with_restitution(0.0),
    );
    for _ in 0..60 {
        world.step(1.0 / 120.0);
    }
    let va = world.body(a).linear_velocity()[0];
    let vb = world.body(b).linear_velocity()[0];
    let momentum = 1.0 * va + 3.0 * vb;
    assert!(
        approx(momentum, 0.0, 0.05),
        "momentum={momentum} va={va} vb={vb}"
    );
    // Frictionless inelastic contact equalises velocities.
    assert!(approx(va, vb, 0.25), "va={va} vb={vb}");
}

#[test]
fn friction_slows_sliding_box_but_frictionless_keeps_speed() {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(10.0), [0.0, -10.0, 0.0]);
    let box_id = world.add_body(
        BodyDesc::dynamic(Shape::cube(0.5))
            .at([0.0, 0.5, 0.0])
            .with_linear_velocity([4.0, 0.0, 0.0])
            .with_friction(1.0)
            .with_restitution(0.0),
    );
    let start = world.body(box_id).position();
    for _ in 0..120 {
        world.step(1.0 / 60.0);
    }
    let end = world.body(box_id).position();
    let vx = world.body(box_id).linear_velocity()[0];
    assert!(
        vx < 3.0 && vx > -0.5,
        "friction should slow the box: vx={vx}"
    );
    assert!(
        end[0] > start[0] + 0.3,
        "box still slides forward: {start:?} -> {end:?}"
    );
    assert!(
        approx(end[1], 0.5, 0.12),
        "box stays on the floor: y={}",
        end[1]
    );

    let mut ice = PhysicsWorld::earth();
    ice.add_fixed(Shape::cube(10.0), [0.0, -10.0, 0.0]);
    let ice_box = ice.add_body(
        BodyDesc::dynamic(Shape::cube(0.5))
            .at([0.0, 0.5, 0.0])
            .with_linear_velocity([4.0, 0.0, 0.0])
            .with_friction(0.0)
            .with_restitution(0.0),
    );
    for _ in 0..120 {
        ice.step(1.0 / 60.0);
    }
    let vx_ice = ice.body(ice_box).linear_velocity()[0];
    let omega_ice = ice.body(ice_box).angular_velocity();
    assert!(
        approx(vx_ice, 4.0, 0.15),
        "frictionless keeps speed: {vx_ice}"
    );
    assert!(
        omega_ice.iter().all(|w| w.abs() < 0.05),
        "frictionless box must not spin: omega={omega_ice:?} pos={:?}",
        ice.body(ice_box).position()
    );
}

#[test]
fn stacked_boxes_settle_without_sinking() {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(10.0), [0.0, -10.0, 0.0]);
    let bottom = world.add_body(
        BodyDesc::dynamic(Shape::cube(0.5))
            .at([0.0, 0.5, 0.0])
            .with_restitution(0.0)
            .with_friction(0.8),
    );
    let top = world.add_body(
        BodyDesc::dynamic(Shape::cube(0.5))
            .at([0.0, 1.5, 0.0])
            .with_restitution(0.0)
            .with_friction(0.8),
    );
    for _ in 0..300 {
        world.step(1.0 / 60.0);
    }
    let yb = world.body(bottom).position()[1];
    let yt = world.body(top).position()[1];
    assert!(approx(yb, 0.5, 0.08), "bottom y={yb}");
    assert!(approx(yt, 1.5, 0.12), "top y={yt}");
    assert!(world.body(top).position()[0].abs() < 0.08);
    assert!(world
        .body(bottom)
        .angular_velocity()
        .iter()
        .all(|w| w.abs() < 0.2));
    // Top box contacts both the bottom box and gravity is balanced.
    assert!(!world.contacts().is_empty());
    let top_contacts: Vec<_> = world
        .contacts()
        .iter()
        .filter(|c| {
            c.body_a.index() == bottom.index()
                || c.body_b.index() == top.index()
                || c.body_a.index() == top.index()
        })
        .collect();
    assert!(!top_contacts.is_empty());
}

#[test]
fn rotated_box_box_contacts_and_resting_height() {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(10.0), [0.0, -10.0, 0.0]);
    // Yaw 45 degrees around world Y keeps the vertical half extent at 0.25 for
    // a [0.9,0.25,0.9] box.
    let yaw = Quat::from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_4);
    let tilted = world.add_body(
        BodyDesc::dynamic(Shape::cuboid([0.9, 0.25, 0.9]))
            .at([0.0, 1.0, 0.0])
            .with_rotation(yaw)
            .with_restitution(0.0)
            .with_friction(0.9),
    );
    for _ in 0..240 {
        world.step(1.0 / 60.0);
    }
    let state = world.body(tilted);
    let y = state.position()[1];
    assert!(approx(y, 0.25, 0.06), "rotated box rests at y={y}");
    assert!(
        state.position()[0].abs() < 0.05 && state.position()[2].abs() < 0.05,
        "rotated box drifted: pos={:?} rot={:?}",
        state.position(),
        state.rotation()
    );
    // Yaw should stay close to 45 degrees (no tumbling).
    let rotated = state.rotation().rotate([1.0, 0.0, 0.0]);
    assert!(approx(rotated[0], std::f64::consts::FRAC_1_SQRT_2, 0.05));
}

#[test]
fn sphere_and_box_obb_contact_uses_rotated_box() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let yaw = Quat::from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_4);
    let box_id = world.add_body(
        BodyDesc::fixed(Shape::cuboid([1.0, 0.2, 1.0]))
            .at([0.0, 0.0, 0.0])
            .with_rotation(yaw),
    );
    // Approach along the rotated box's local +X axis so the sphere hits the
    // flat face centre; a world-axis-aligned test would wrongly see an
    // unrotated box stop it at local x = 1.25.
    let ex = yaw.rotate([1.0, 0.0, 0.0]);
    let ez = yaw.rotate([0.0, 0.0, 1.0]);
    let dot3 = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let start = [ex[0] * 2.2, 0.0, ex[2] * 2.2];
    let sphere = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.25))
            .at(start)
            .with_linear_velocity([-ex[0] * 3.0, 0.0, -ex[2] * 3.0])
            .with_restitution(0.0),
    );
    for _ in 0..80 {
        world.step(1.0 / 120.0);
    }
    let pos = world.body(sphere).position();
    let local_x = dot3(pos, ex);
    let local_z = dot3(pos, ez);
    let local_v = dot3(world.body(sphere).linear_velocity(), ex);
    assert!(
        local_x > 1.23,
        "sphere stops at the rotated face: local_x={local_x}"
    );
    assert!(
        local_x < 1.31,
        "sphere does not float away: local_x={local_x}"
    );
    assert!(local_z.abs() < 0.05, "no sideways drift: local_z={local_z}");
    assert!(local_v > -0.1, "sphere stops at the face: v={local_v}");
    assert_eq!(world.body(box_id).kind(), BodyKind::Fixed);
    assert!(!world.contacts().is_empty());
}

#[test]
fn capsule_contacts_with_ground_sphere_and_capsule() {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(10.0), [0.0, -10.0, 0.0]);
    // Vertical capsule: bottom is center.y - (half_height + radius).
    let cap = world.add_body(
        BodyDesc::dynamic(Shape::capsule(0.3, 0.7))
            .at([0.0, 2.0, 0.0])
            .with_restitution(0.0)
            .with_friction(0.7),
    );
    for _ in 0..240 {
        world.step(1.0 / 60.0);
    }
    let y = world.body(cap).position()[1];
    assert!(approx(y, 1.0, 0.08), "capsule rests at y={y}");
    assert_eq!(world.body(cap).shape(), Shape::capsule(0.3, 0.7));

    // Zero-gravity sphere-capsule and capsule-capsule pushes.
    let mut zero = PhysicsWorld::new([0.0, 0.0, 0.0]);
    zero.add_fixed(Shape::capsule(0.3, 1.0), [0.0, 0.0, 0.0]);
    let orb = zero.add_body(
        BodyDesc::dynamic(Shape::sphere(0.3))
            .at([0.55, 0.0, 0.0])
            .with_linear_velocity([-2.0, 0.0, 0.0])
            .with_restitution(0.0),
    );
    for _ in 0..60 {
        zero.step(1.0 / 120.0);
    }
    let x = zero.body(orb).position()[0];
    assert!(x >= 0.59, "sphere stops at capsule radius: x={x}");

    let mut caps = PhysicsWorld::new([0.0, 0.0, 0.0]);
    caps.add_fixed(Shape::capsule(0.25, 1.0), [0.0, 0.0, 0.0]);
    let mover = caps.add_body(
        BodyDesc::dynamic(Shape::capsule(0.25, 0.4))
            .at([0.45, 0.8, 0.0])
            .with_linear_velocity([-1.5, 0.0, 0.0])
            .with_restitution(0.0),
    );
    for _ in 0..80 {
        caps.step(1.0 / 120.0);
    }
    let pos = caps.body(mover).position();
    // Parallel vertical capsules: lateral separation stays >= 0.5.
    assert!(pos[0] >= 0.49, "capsule-capsule separation: pos={pos:?}");
}

#[test]
fn off_center_impulse_spins_box_and_orientation_integrates() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let box_id = world.add_dynamic(Shape::cube(0.5), [0.0, 0.0, 0.0]);
    world
        .body_mut(box_id)
        .apply_impulse([0.0, 0.0, 2.0], [0.5, 0.0, 0.0]);
    let state = *world.body(box_id);
    assert!(approx(state.linear_velocity()[2], 2.0, 1e-9));
    // r x J = [0.5,0,0] x [0,0,2] = [0,-1,0] -> negative Y spin.
    assert!(
        state.angular_velocity()[1] < -0.5,
        "w={:?}",
        state.angular_velocity()
    );
    for _ in 0..10 {
        world.step(1.0 / 60.0);
    }
    let rotated = world.body(box_id).rotation().rotate([1.0, 0.0, 0.0]);
    assert!(rotated[0] < 0.99, "orientation changed: {rotated:?}");
    assert!(world.kinetic_energy() > 1.0);
}

#[test]
fn simulation_is_bit_deterministic() {
    fn build() -> PhysicsWorld {
        let mut world = PhysicsWorld::earth();
        world.add_fixed(Shape::cube(10.0), [0.0, -10.0, 0.0]);
        world.add_body(
            BodyDesc::dynamic(Shape::sphere(0.4))
                .at([-0.3, 2.3, 0.0])
                .with_linear_velocity([0.2, 0.0, 0.1])
                .with_restitution(0.4)
                .with_friction(0.6),
        );
        world.add_body(
            BodyDesc::dynamic(Shape::cuboid([0.4, 0.4, 0.4]))
                .at([0.1, 0.4, 0.0])
                .with_rotation(Quat::from_euler_xyz(0.1, 0.2, 0.3))
                .with_restitution(0.1),
        );
        world.add_body(
            BodyDesc::dynamic(Shape::capsule(0.25, 0.5))
                .at([0.6, 2.5, 0.2])
                .with_restitution(0.2),
        );
        world
    }
    let mut a = build();
    let mut b = build();
    for _ in 0..120 {
        a.step(1.0 / 60.0);
        b.step(1.0 / 60.0);
    }
    assert_eq!(a.bodies(), b.bodies());
    assert_eq!(a.contacts(), b.contacts());
    assert_eq!(a.kinetic_energy().to_bits(), b.kinetic_energy().to_bits());
    assert_eq!(a.step_index(), 120);
}

#[test]
fn unit_conversion_and_shape_validation() {
    let mm = meters_to_mm([1.25, -0.5, 3.0]);
    assert_eq!(mm, [1250, -500, 3000]);
    assert_eq!(mm_to_meters(mm), [1.25, -0.5, 3.0]);
    assert!(Shape::sphere(1.0).is_valid());
    assert!(Shape::cube(0.5).is_valid());
    assert!(Shape::capsule(0.2, 0.0).is_valid());
    assert!(!Shape::sphere(0.0).is_valid());
    assert!(!Shape::cube(-1.0).is_valid());
    assert!(!Shape::capsule(0.2, -0.1).is_valid());
    // Invalid inputs are sanitised when added.
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let id = world.add_body(
        BodyDesc::dynamic(Shape::sphere(-1.0))
            .at([f64::NAN, 1.0, 0.0])
            .with_restitution(5.0)
            .with_friction(-3.0),
    );
    let body = world.body(id);
    assert!(body.shape().is_valid());
    assert_eq!(body.position(), [0.0, 1.0, 0.0]);
    assert_eq!(body.restitution(), 1.0);
    assert_eq!(body.friction(), 0.0);
}
