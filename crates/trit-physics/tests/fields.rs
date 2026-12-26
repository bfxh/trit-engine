use trit_physics::{BodyDesc, FieldKind, ForceField, PhysicsWorld, Shape, WindParams};

fn approx(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

fn calm_wind(tornado: bool, drag: f64) -> WindParams {
    WindParams {
        center_x: 0.0,
        center_z: 0.0,
        time: 0.0,
        height: 100.0,
        core_radius: 20.0,
        vortex_max: 30.0,
        updraft_max: 25.0,
        ambient: 10.0,
        wind_dir: [1.0, 0.0],
        gust: 0.0,
        suction: 0.0,
        tornado,
        drag,
    }
}

fn snapshot(world: &PhysicsWorld) -> Vec<(Shape, [f64; 3], [f64; 3])> {
    world
        .bodies()
        .iter()
        .map(|body| (body.shape(), body.position(), body.linear_velocity()))
        .collect()
}

#[test]
fn no_fields_and_disabled_fields_are_bit_identical_to_baseline() {
    let run = |fields: &[ForceField]| {
        let mut world = PhysicsWorld::new([0.0, -9.81, 0.0]);
        let ball = world.add_body(
            BodyDesc::dynamic(Shape::sphere(0.5))
                .at([1.0, 4.0, -2.0])
                .with_linear_velocity([0.5, 0.0, 0.25]),
        );
        let floor = world.add_fixed(Shape::cube(5.0), [0.0, -5.0, 0.0]);
        for field in fields {
            world.add_field(*field);
        }
        for _ in 0..90 {
            world.step(1.0 / 60.0);
        }
        (snapshot(&world), ball, floor)
    };
    let base = run(&[]);
    assert!(base.0[0].1[1] > 0.4, "ball should rest on the floor");

    let disabled = ForceField::new(FieldKind::BoxAccel {
        min: [-10.0, -10.0, -10.0],
        max: [10.0, 10.0, 10.0],
        accel: [100.0, 500.0, -100.0],
    })
    .with_enabled(false);
    let invalid = ForceField::new(FieldKind::PointGravity {
        origin: [0.0, 0.0, 0.0],
        gm: -1.0,
        softening: 0.0,
        max_accel: 0.0,
    });
    let with_fields = run(&[disabled, invalid]);
    assert_eq!(
        base.0, with_fields.0,
        "disabled/invalid fields must not move anything"
    );
}

#[test]
fn point_gravity_pulls_toward_origin_and_hits_zero_at_center() {
    let field = ForceField::new(FieldKind::PointGravity {
        origin: [0.0, 0.0, 0.0],
        gm: 5.0,
        softening: 2.0,
        max_accel: 0.0,
    });
    assert_eq!(field.sample([0.0, 0.0, 0.0], [0.0; 3], 0.01), [0.0; 3]);
    let a = field.sample([3.0, 0.0, 0.0], [0.0; 3], 0.01);
    assert!(a[0] > 0.0 && a[1] == 0.0 && a[2] == 0.0, "a={a:?}");
    let below = field.sample([0.0, -3.0, 0.0], [0.0; 3], 0.01);
    assert!(
        below[1] < 0.0,
        "below the origin gravity points down: {below:?}"
    );
    // Radial symmetry: opposite points get opposite accelerations.
    let left = field.sample([-2.0, 1.0, 0.5], [0.0; 3], 0.01);
    let right = field.sample([2.0, -1.0, -0.5], [0.0; 3], 0.01);
    for axis in 0..3 {
        assert!(approx(left[axis], -right[axis], 1e-12));
    }
}

#[test]
fn point_gravity_norm_stays_within_lean_bound() {
    // softGrav_norm_bound: |a| <= (2/5) * GM / eps^2.
    for &(gm, softening) in &[(5.0_f64, 2.0_f64), (1.0, 0.05), (0.001, 10.0)] {
        let bound = 0.4 * gm / (softening * softening);
        let field = ForceField::new(FieldKind::PointGravity {
            origin: [0.0, 0.0, 0.0],
            gm,
            softening,
            max_accel: 0.0,
        });
        // Sample on and around the peak shell r = eps / sqrt(2).
        for &r in &[
            0.0_f64,
            softening * 0.25,
            softening * 0.5,
            softening * 0.707,
            softening,
            softening * 3.0,
        ] {
            let accel = field.sample([r, 0.0, 0.0], [0.0; 3], 0.01);
            let norm = (accel[0] * accel[0] + accel[1] * accel[1] + accel[2] * accel[2]).sqrt();
            assert!(
                norm <= bound * (1.0 + 1e-12),
                "gm={gm} eps={softening} r={r} |a|={norm} > bound={bound}"
            );
        }
    }
    // Peak of the Plummer kernel: u / (u + e)^3 <= 4 / (27 e^2) at u = e/2.
    let gm = 3.0;
    let softening = 1.5;
    let peak = ForceField::new(FieldKind::PointGravity {
        origin: [0.0; 3],
        gm,
        softening,
        max_accel: 0.0,
    });
    let r = softening / 2.0_f64.sqrt();
    let a = peak.sample([r, 0.0, 0.0], [0.0; 3], 0.01);
    let expected = gm * r / (r * r + softening * softening).powf(1.5);
    assert!(
        approx(a[0], expected, 1e-12),
        "a={} expected={}",
        a[0],
        expected
    );
}

#[test]
fn point_gravity_component_clamp_keeps_accel_bounded() {
    let gmax = 0.75;
    let field = ForceField::new(FieldKind::PointGravity {
        origin: [0.0, 0.0, 0.0],
        gm: 1000.0,
        softening: 1.0,
        max_accel: gmax,
    });
    for &position in &[[0.5, 0.0, 0.0], [0.0, 2.0, 0.0], [-0.1, 0.3, -0.2]] {
        let accel = field.sample(position, [0.0; 3], 0.01);
        for component in accel {
            assert!(
                (-gmax..=gmax).contains(&component),
                "component {component} escaped clamp {gmax}"
            );
        }
    }
    // A world step with the clamp accelerates less than the unclamped field.
    let mut clamped = PhysicsWorld::new([0.0; 3]);
    let a = clamped.add_dynamic(Shape::sphere(0.5), [0.5, 0.0, 0.0]);
    clamped.add_field(field);
    let mut free = PhysicsWorld::new([0.0; 3]);
    let b = free.add_dynamic(Shape::sphere(0.5), [0.5, 0.0, 0.0]);
    free.add_field(ForceField::new(FieldKind::PointGravity {
        origin: [0.0; 3],
        gm: 1000.0,
        softening: 1.0,
        max_accel: 0.0,
    }));
    clamped.step(0.05);
    free.step(0.05);
    assert!(clamped.body(a).linear_velocity()[0] <= gmax * 0.05 + 1e-12);
    assert!(free.body(b).linear_velocity()[0] > gmax * 0.05);
}

#[test]
fn buoyancy_restores_toward_reference_height() {
    let field = ForceField::new(FieldKind::Buoyancy {
        reference_height: 10.0,
        brunt_n2: 0.04,
        max_accel: 0.0,
    });
    let above = field.sample([0.0, 13.0, 0.0], [0.0; 3], 0.01);
    assert!(approx(above[1], -0.12, 1e-12), "above: {above:?}");
    assert_eq!(above[0], 0.0);
    assert_eq!(above[2], 0.0);
    let below = field.sample([0.0, 8.0, 0.0], [0.0; 3], 0.01);
    assert!(approx(below[1], 0.08, 1e-12), "below: {below:?}");
    assert_eq!(field.sample([4.0, 10.0, -7.0], [0.0; 3], 0.01)[1], 0.0);

    // Integration: a body above the reference height is pushed down, one below up.
    let mut world = PhysicsWorld::new([0.0; 3]);
    let high = world.add_dynamic(Shape::sphere(0.5), [0.0, 12.0, 0.0]);
    let low = world.add_dynamic(Shape::sphere(0.5), [0.0, 8.0, 0.0]);
    world.add_field(field);
    world.step(0.1);
    assert!(world.body(high).linear_velocity()[1] < 0.0);
    assert!(world.body(low).linear_velocity()[1] > 0.0);

    // Clamp still applies.
    let clamped = ForceField::new(FieldKind::Buoyancy {
        reference_height: 0.0,
        brunt_n2: 100.0,
        max_accel: 1.5,
    });
    let a = clamped.sample([0.0, 100.0, 0.0], [0.0; 3], 0.01);
    assert_eq!(a[1], -1.5);
}

#[test]
fn wind_sampler_matches_lean_component_bounds() {
    let base = calm_wind(true, 0.0);
    assert!(base.is_valid());
    // Tornado example with non-zero wandering axis, gust and suction.
    let wind = WindParams {
        center_x: 40.0,
        center_z: -25.0,
        time: 3.5,
        height: 800.0,
        core_radius: 25.0,
        vortex_max: 70.0,
        updraft_max: 45.0,
        ambient: 18.0,
        wind_dir: [0.6, 0.8],
        gust: 6.0,
        suction: 0.4,
        tornado: true,
        drag: 0.0,
    };
    assert!(wind.is_valid());
    let bx = wind.wind_bound_x();
    let by = wind.wind_bound_y();
    assert!(bx > 0.0 && by > 0.0);

    let mut inside_core = 0;
    for ix in -6..=6 {
        for iy in -1..=6 {
            for iz in -6..=6 {
                let position = [
                    f64::from(ix) * 15.0 + 35.0,
                    f64::from(iy) * 120.0,
                    f64::from(iz) * 15.0 - 20.0,
                ];
                let u = wind.wind_at(position);
                assert!(u.iter().all(|c| c.is_finite()), "u={u:?} at {position:?}");
                assert!(-bx <= u[0] && u[0] <= bx, "ux={} bound={bx}", u[0]);
                assert!(-by <= u[1] && u[1] <= by, "uy={} bound={by}", u[1]);
                assert!(-bx <= u[2] && u[2] <= bx, "uz={} bound={bx}", u[2]);
                if (position[0] - 40.0).abs() < 15.0
                    && (position[2] + 25.0).abs() < 15.0
                    && position[1] > 0.0
                    && position[1] < 400.0
                    && u[1] > 0.0
                {
                    inside_core += 1;
                }
            }
        }
    }
    assert!(
        inside_core > 0,
        "grid should include points with a positive updraft near the core"
    );
}

#[test]
fn wind_without_tornado_is_boundary_layer_only() {
    let wind = WindParams {
        ambient: 12.0,
        wind_dir: [0.0, 1.0],
        gust: 0.0,
        tornado: false,
        drag: 0.0,
        ..calm_wind(false, 0.0)
    };
    // High above the boundary-layer scale `max(h/4, 10)` the factor is 1.
    // `wdirOf` nudges x by 1e-4 (NsWind.lean), so x carries a tiny 0.0012 m/s bias.
    let high = wind.wind_at([5.0, 500.0, -3.0]);
    assert!(high[0] > 0.0 && high[0] < 0.01, "high={high:?}");
    assert_eq!(high[1], 0.0);
    assert!(approx(high[2], 12.0, 1e-4), "high={high:?}");
    // Below the profile the speed is smaller but never negative.
    let low = wind.wind_at([0.0, 1.0, 0.0]);
    assert!(low[2] > 0.0 && low[2] < 12.0, "low={low:?}");
    // Zero wind and no tornado is exactly zero.
    let zero = WindParams {
        ambient: 0.0,
        gust: 0.0,
        tornado: false,
        ..wind
    };
    assert_eq!(zero.wind_at([3.0, 10.0, -4.0]), [0.0; 3]);
}

#[test]
fn wind_requires_unit_direction_and_valid_parameters() {
    let mut bad = calm_wind(false, 1.0);
    bad.height = 0.0;
    assert!(!bad.is_valid());
    assert_eq!(bad.wind_at([0.0; 3]), [0.0; 3]);

    let mut bad = calm_wind(false, 1.0);
    bad.wind_dir = [1.0, 1.0];
    assert!(!bad.is_valid());

    let mut bad = calm_wind(false, 1.0);
    bad.wind_dir = [f64::NAN, 0.0];
    assert!(!bad.is_valid());

    let mut bad = calm_wind(false, 1.0);
    bad.drag = -1.0;
    assert!(!bad.is_valid());

    let mut bad = calm_wind(false, 1.0);
    bad.ambient = -0.1;
    assert!(!bad.is_valid());
}

#[test]
fn wind_drag_step_is_the_implicit_convex_blend() {
    // Wind along +x at 10 m/s, body moving at -4 m/s: one step must land on
    // (1 - s) * v + s * u with s = k*dt / (1 + k*dt), i.e. never overshoot.
    let k = 0.8;
    let dt = 1.0 / 60.0;
    let wind = WindParams {
        gust: 0.0,
        tornado: false,
        drag: k,
        ..calm_wind(false, k)
    };
    let u = wind.wind_at([0.0, 50.0, 0.0]);
    assert!(approx(u[0], 10.0, 1e-12), "u={u:?}");

    let mut world = PhysicsWorld::new([0.0; 3]);
    let sphere = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.25))
            .at([0.0, 50.0, 0.0])
            .with_linear_velocity([-4.0, 0.0, 0.0]),
    );
    world.add_field(ForceField::new(FieldKind::Wind(wind)));
    world.step(dt);
    let v = world.body(sphere).linear_velocity()[0];
    let s = k * dt / (1.0 + k * dt);
    let expected = (1.0 - s) * -4.0 + s * u[0];
    assert!(approx(v, expected, 1e-9), "v={v} expected={expected}");
    assert!(v > -4.0 && v < u[0], "no overshoot: v={v}");

    // Convexity also holds for an aggressive drag: the speed never exceeds
    // max(|v|, |u|) even with k*dt >> 1.
    for &k in &[0.5_f64, 20.0, 1.0e6] {
        let wind = WindParams { drag: k, ..wind };
        let mut world = PhysicsWorld::new([0.0; 3]);
        let sphere = world.add_body(
            BodyDesc::dynamic(Shape::sphere(0.25))
                .at([0.0, 50.0, 0.0])
                .with_linear_velocity([-4.0, 0.0, 0.0]),
        );
        world.add_field(ForceField::new(FieldKind::Wind(wind)));

        world.step(0.1);
        let v = world.body(sphere).linear_velocity()[0];
        let s = k * 0.1 / (1.0 + k * 0.1);
        let expected = (1.0 - s) * -4.0 + s * u[0];
        assert!(approx(v, expected, 1e-6), "k={k} v={v} expected={expected}");
        assert!((-4.0..=u[0]).contains(&v), "k={k} v={v}");
    }

    // drag = 0: the wind field contributes nothing at all.
    let mut world = PhysicsWorld::new([0.0; 3]);
    let sphere = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.25))
            .at([0.0, 50.0, 0.0])
            .with_linear_velocity([1.5, 0.0, -0.5]),
    );
    world.add_field(ForceField::new(FieldKind::Wind(WindParams {
        drag: 0.0,
        ..wind
    })));
    world.step(0.1);
    assert_eq!(world.body(sphere).linear_velocity(), [1.5, 0.0, -0.5]);
}

#[test]
fn box_accel_only_touches_points_inside_the_box() {
    let field = ForceField::new(FieldKind::BoxAccel {
        min: [-1.0, 0.0, -1.0],
        max: [1.0, 2.0, 1.0],
        accel: [0.0, 4.0, 0.0],
    });
    assert_eq!(
        field.sample([0.0, 1.0, 0.0], [0.0; 3], 0.01),
        [0.0, 4.0, 0.0]
    );
    // Boundaries are inclusive.
    assert_eq!(
        field.sample([1.0, 0.0, -1.0], [0.0; 3], 0.01),
        [0.0, 4.0, 0.0]
    );
    assert_eq!(field.sample([1.01, 1.0, 0.0], [0.0; 3], 0.01), [0.0; 3]);
    assert_eq!(field.sample([0.0, -0.01, 0.0], [0.0; 3], 0.01), [0.0; 3]);

    // A box with min > max on any axis captures nothing.
    let inverted = ForceField::new(FieldKind::BoxAccel {
        min: [1.0, 0.0, 0.0],
        max: [-1.0, 1.0, 1.0],
        accel: [9.0, 9.0, 9.0],
    });
    assert_eq!(inverted.sample([0.0, 0.5, 0.5], [0.0; 3], 0.01), [0.0; 3]);

    // World step: an updraft column lifts the body inside it and nothing outside.
    let mut world = PhysicsWorld::new([0.0; 3]);
    let inside = world.add_dynamic(Shape::sphere(0.5), [0.0, 1.0, 0.0]);
    let outside = world.add_dynamic(Shape::sphere(0.5), [5.0, 1.0, 0.0]);
    let pinned = world.add_fixed(Shape::cube(0.5), [0.0, 1.0, 0.0]);
    world.add_field(field);
    world.step(0.1);
    assert!(approx(world.body(inside).linear_velocity()[1], 0.4, 1e-12));
    assert_eq!(world.body(outside).linear_velocity(), [0.0; 3]);
    assert_eq!(world.body(pinned).linear_velocity(), [0.0; 3]);
    assert_eq!(world.body(pinned).position(), [0.0, 1.0, 0.0]);
}

#[test]
fn fields_add_up_in_id_order_and_world_is_deterministic() {
    let build = || {
        let mut world = PhysicsWorld::new([0.0, -2.0, 0.0]);
        let ball = world.add_body(
            BodyDesc::dynamic(Shape::sphere(0.5))
                .at([0.0, 20.0, 0.0])
                .with_linear_velocity([1.0, 0.0, 0.0]),
        );
        world.add_field(ForceField::new(FieldKind::Buoyancy {
            reference_height: 0.0,
            brunt_n2: 0.05,
            max_accel: 30.0,
        }));
        world.add_field(ForceField::new(FieldKind::Wind(WindParams {
            gust: 2.0,
            drag: 0.6,
            ..calm_wind(true, 0.6)
        })));
        world.add_field(ForceField::new(FieldKind::PointGravity {
            origin: [0.0, 0.0, 0.0],
            gm: 50.0,
            softening: 5.0,
            max_accel: 10.0,
        }));
        world.add_field(ForceField::new(FieldKind::BoxAccel {
            min: [-50.0, 0.0, -50.0],
            max: [50.0, 100.0, 50.0],
            accel: [0.3, 1.2, -0.4],
        }));
        (world, ball)
    };

    let (mut a, ball_a) = build();
    let (mut b, ball_b) = build();
    for _ in 0..240 {
        a.step(1.0 / 120.0);
        b.step(1.0 / 120.0);
    }
    assert_eq!(a.body(ball_a).position(), b.body(ball_b).position());
    assert_eq!(
        a.body(ball_a).linear_velocity(),
        b.body(ball_b).linear_velocity()
    );
    assert_eq!(a.body(ball_a).rotation().x, b.body(ball_b).rotation().x);
    assert_eq!(a.body(ball_a).rotation().y, b.body(ball_b).rotation().y);

    // set_field replaces parameters in place, clear_fields drops them all.
    let mut world = PhysicsWorld::new([0.0; 3]);
    let sphere = world.add_dynamic(Shape::sphere(0.5), [0.0, 0.0, 0.0]);
    let id = world.add_field(ForceField::new(FieldKind::BoxAccel {
        min: [-1.0; 3],
        max: [1.0; 3],
        accel: [1.0, 0.0, 0.0],
    }));
    assert_eq!(id.index(), 0);
    assert!(world.field(id).is_some());
    assert!(world.set_field(
        id,
        ForceField::new(FieldKind::BoxAccel {
            min: [-1.0; 3],
            max: [1.0; 3],
            accel: [2.0, 0.0, 0.0],
        })
    ));
    assert!(!world.set_field(
        trit_physics::FieldId(99),
        ForceField::new(FieldKind::BoxAccel {
            min: [-1.0; 3],
            max: [1.0; 3],
            accel: [0.0; 3],
        })
    ));
    world.step(0.1);
    assert!(approx(world.body(sphere).linear_velocity()[0], 0.2, 1e-12));
    world.clear_fields();
    assert!(world.fields().is_empty());
    world.step(0.1);
    assert!(approx(world.body(sphere).linear_velocity()[0], 0.2, 1e-12));
}

#[test]
fn invalid_inputs_sample_as_zero() {
    let nan_origin = ForceField::new(FieldKind::PointGravity {
        origin: [f64::NAN, 0.0, 0.0],
        gm: 5.0,
        softening: 1.0,
        max_accel: 0.0,
    });
    assert!(!nan_origin.is_active());
    assert_eq!(nan_origin.sample([1.0, 0.0, 0.0], [0.0; 3], 0.01), [0.0; 3]);

    let zero_softening = ForceField::new(FieldKind::PointGravity {
        origin: [0.0; 3],
        gm: 5.0,
        softening: 0.0,
        max_accel: 0.0,
    });
    assert_eq!(
        zero_softening.sample([1.0, 0.0, 0.0], [0.0; 3], 0.01),
        [0.0; 3]
    );

    let unstable = ForceField::new(FieldKind::Buoyancy {
        reference_height: 0.0,
        brunt_n2: -1.0,
        max_accel: 0.0,
    });
    assert!(!unstable.is_active());
    assert_eq!(unstable.sample([0.0, 1.0, 0.0], [0.0; 3], 0.01), [0.0; 3]);

    let good = ForceField::new(FieldKind::BoxAccel {
        min: [-1.0; 3],
        max: [1.0; 3],
        accel: [1.0, 2.0, 3.0],
    });
    assert_eq!(good.sample([0.0; 3], [0.0; 3], f64::NAN), [0.0; 3]);
    assert_eq!(good.sample([0.0; 3], [0.0; 3], 0.0), [0.0; 3]);
    assert_eq!(good.sample([0.0; 3], [0.0; 3], -0.1), [0.0; 3]);
    assert_eq!(good.sample([f64::NAN, 0.0, 0.0], [0.0; 3], 0.01), [0.0; 3]);
    assert_eq!(
        good.sample([0.0; 3], [f64::INFINITY, 0.0, 0.0], 0.01),
        [0.0; 3]
    );
}
