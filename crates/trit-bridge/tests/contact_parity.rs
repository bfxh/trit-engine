//! Contact parity: the integer authoritative solver (`trit-world`) and the f64
//! contact solver (`trit-physics`) run the same simple frictionless scenes and
//! must agree within the tolerances documented per test.
//!
//! Both sides advance at 100 Hz (`dt_ns = 10_000_000`, `dt = 0.01 s`), the
//! largest step where the integer nanosecond and f64 second clocks agree
//! exactly. The integer layer is a kinematic swept solver with one inelastic
//! momentum exchange per contact, a 1 mm skin (`SKIN_MM`) on capsule statics
//! and a whole-millimetre per-tick displacement plan (rounded to the nearest
//! millimetre, half away from zero); the f64 layer is a sequential-impulse
//! solver with restitution 0, a 5 mm penetration slop
//! (`SolverConfig::penetration_slop`) and nonlinear position correction. The
//! scenes below avoid rotation, friction and stacking, where the two models
//! intentionally differ, so their answers can be compared directly.
//!
//! Velocities are multiples of 100 mm/s where a body slides freely: at 100 Hz
//! the integer `velocity · dt` plan is then an exact number of millimetres,
//! so both layers move by the same amount every tick. The
//! `sub_millimetre_step_rounds_only_in_the_integer_layer` test pins the
//! rounding behaviour for a speed that is not a multiple of 100 mm/s.

use trit_bridge::{desc_from_body, mm_to_m};
use trit_physics::{BodyDesc, PhysicsWorld, Shape as PhysicsShape};
use trit_world::{Aabb, Body, Capsule, FieldKind, FieldSpec, World, LAYER_DEFAULT};

const ZONE: u64 = 0;
const DT_NS: u64 = 10_000_000;
const DT: f64 = 0.01;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn world_body(world: &World, id: u64) -> Body {
    *world
        .zone(ZONE)
        .and_then(|zone| zone.body(id))
        .expect("world body exists")
}

/// Build a frictionless, restitution-0 f64 world from the bodies already
/// spawned in `world` (via the bridge's shape/unit conversion), plus optional
/// fixed boxes `(center_mm, half_mm)`.
fn physics_mirror(
    world: &World,
    ids: &[u64],
    gravity: [f64; 3],
    statics: &[([i64; 3], [i64; 3])],
) -> (PhysicsWorld, Vec<trit_physics::BodyId>) {
    let mut physics = PhysicsWorld::new(gravity);
    let mut handles = Vec::new();
    for &id in ids {
        let body = world_body(world, id);
        let mut desc = desc_from_body(&body);
        desc.friction = 0.0;
        desc.restitution = 0.0;
        desc.linear_damping = 0.0;
        desc.angular_damping = 0.0;
        handles.push(physics.add_body(desc));
    }
    for &(center, half) in statics {
        let mut desc = BodyDesc::fixed(PhysicsShape::Box {
            half_extents: [mm_to_m(half[0]), mm_to_m(half[1]), mm_to_m(half[2])],
        });
        desc.position = [mm_to_m(center[0]), mm_to_m(center[1]), mm_to_m(center[2])];
        desc.friction = 0.0;
        desc.restitution = 0.0;
        physics.add_body(desc);
    }
    (physics, handles)
}

fn mm3(position: [f64; 3]) -> [f64; 3] {
    [
        position[0] * 1000.0,
        position[1] * 1000.0,
        position[2] * 1000.0,
    ]
}

#[test]
fn head_on_equal_mass_inelastic_impact_stops_both_solvers() {
    let mut world = World::new(2_000);
    let a = world.spawn(ZONE, cube([-500, 0, 0], 100), [1_000, 0, 0], 1);
    let b = world.spawn(ZONE, cube([500, 0, 0], 100), [-1_000, 0, 0], 1);
    let (mut physics, handles) = physics_mirror(&world, &[a, b], [0.0; 3], &[]);

    for _ in 0..80 {
        world.tick(DT_NS);
        physics.step(DT);
    }

    let wa = world_body(&world, a);
    let wb = world_body(&world, b);
    let pa = physics.body(handles[0]).position();
    let pb = physics.body(handles[1]).position();
    let va = physics.body(handles[0]).linear_velocity();
    let vb = physics.body(handles[1]).linear_velocity();
    let world_gap = wb.center_mm[0] - wa.center_mm[0];
    let physics_gap = (pb[0] - pa[0]) * 1000.0;
    println!(
        "equal mass: world a={:?} b={:?} gap={world_gap}; physics a={:?} b={:?} gap={physics_gap:.3}",
        wa.center_mm,
        wb.center_mm,
        mm3(pa),
        mm3(pb)
    );

    // Both solvers remove the whole relative velocity (e = 0) and rest at
    // ±100 mm: the two boxes end up touching at the 200 mm centre distance.
    assert!(
        wa.velocity_mm_s.iter().all(|&v| v == 0),
        "{:?}",
        wa.velocity_mm_s
    );
    assert!(
        wb.velocity_mm_s.iter().all(|&v| v == 0),
        "{:?}",
        wb.velocity_mm_s
    );
    assert!(va.iter().all(|&v| v.abs() < 1.0e-6), "{va:?}");
    assert!(vb.iter().all(|&v| v.abs() < 1.0e-6), "{vb:?}");
    assert_eq!(wa.center_mm, [-100, 0, 0]);
    assert_eq!(wb.center_mm, [100, 0, 0]);
    assert_eq!(world_gap, 200);
    assert!((physics_gap - 200.0).abs() <= 1.0e-6, "{physics_gap}");
    assert!((world_gap as f64 - physics_gap).abs() <= 1.0e-3);
}

#[test]
fn head_on_unequal_mass_matches_momentum_exchange_within_rounding() {
    // Physics: (1·1.0 + 2·0) / 3 = 0.3333.. m/s. Integer: total momentum
    // 1·1000 + 2·0 = 1000 kg·mm/s over mass 3 truncates to 333 mm/s.
    let mut world = World::new(2_000);
    let a = world.spawn(ZONE, cube([-400, 0, 0], 100), [1_000, 0, 0], 1);
    let b = world.spawn(ZONE, cube([400, 0, 0], 100), [0, 0, 0], 2);
    let (mut physics, handles) = physics_mirror(&world, &[a, b], [0.0; 3], &[]);
    for _ in 0..80 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let wa = world_body(&world, a);
    let wb = world_body(&world, b);
    let va = physics.body(handles[0]).linear_velocity()[0];
    let vb = physics.body(handles[1]).linear_velocity()[0];
    println!(
        "unequal mass: world va={:?} vb={:?}; physics va={va} vb={vb}",
        wa.velocity_mm_s, wb.velocity_mm_s
    );
    // Integer momentum is conserved up to its per-body truncation:
    // 1·333 + 2·333 = 999 vs 1000 before (one kg·mm/s lost to truncation).
    let after = wa.velocity_mm_s[0] + 2 * wb.velocity_mm_s[0];
    assert_eq!(after, 999, "integer momentum after");
    assert_eq!(wa.velocity_mm_s[0] + wb.velocity_mm_s[0], 666);
    assert!((va - 1.0 / 3.0).abs() < 1.0e-6, "{va}");
    assert!((vb - 1.0 / 3.0).abs() < 1.0e-6, "{vb}");
    // Cross-layer agreement is within the integer's 1 mm/s truncation.
    assert!((wa.velocity_mm_s[0] as f64 - va * 1000.0).abs() <= 1.0);
    assert!((wb.velocity_mm_s[0] as f64 - vb * 1000.0).abs() <= 1.0);
    // Both bodies share one velocity in both layers; other axes stay zero.
    assert_eq!(wa.velocity_mm_s, wb.velocity_mm_s);
    assert_eq!(wa.velocity_mm_s[1], 0);
    assert_eq!(wb.velocity_mm_s[2], 0);
}

#[test]
fn frictionless_wall_stop_keeps_tangential_velocity_in_both() {
    let mut world = World::new(2_000);
    let wall = world.add_static(ZONE, Aabb::new([400, -500, -500], [600, 500, 500]));
    // The world statics default to full rolling grip (1000‰, i.e. a friction
    // model); zeroing it makes the wall frictionless like the f64 mirror.
    assert!(world.set_static_rolling_grip(ZONE, wall, 0));
    let body = world.spawn(ZONE, cube([0, 0, 0], 100), [1_200, 200, 0], 1);
    let (mut physics, handles) =
        physics_mirror(&world, &[body], [0.0; 3], &[([500, 0, 0], [100, 500, 500])]);
    for _ in 0..80 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let w = world_body(&world, body);
    let p = physics.body(handles[0]).position();
    let v = physics.body(handles[0]).linear_velocity();
    println!(
        "wall: world center={:?} vel={:?}; physics center={:?} vel={:?}",
        w.center_mm,
        w.velocity_mm_s,
        mm3(p),
        mm3(v)
    );
    // The normal velocity is gone; the frictionless tangential part survives.
    assert_eq!(w.velocity_mm_s[0], 0);
    assert_eq!(w.velocity_mm_s[1], 200);
    assert!(v[0].abs() < 1.0e-6, "{v:?}");
    assert!((v[1] - 0.20).abs() < 1.0e-6, "{v:?}");
    // Wall face at x = 400, box half 100: both stop with the centre at 300 mm
    // (integer stops flush against the face, f64 at zero penetration because
    // the contact is resolved before gravity can press it back in).
    assert_eq!(w.center_mm[0], 300);
    assert!((p[0] * 1000.0 - 300.0).abs() <= 1.0e-3, "{}", p[0]);
    // The body slid in +y the whole 80 ticks at 200 mm/s (2 mm/tick).
    let expected_y = 200.0 * DT * 80.0;
    assert_eq!(w.center_mm[1] as f64, expected_y);
    assert!((p[1] * 1000.0 - expected_y).abs() <= 1.0e-3, "{}", p[1]);
}

#[test]
fn free_fall_under_constant_accel_then_rest_matches() {
    // Integer gravity is a constant BoxAccel of -10_000 mm/s² over the scene;
    // f64 gravity is -10 m/s². Box half 100 mm, floor top at y = 0.
    let mut world = World::new(2_000);
    world.add_static(ZONE, Aabb::new([-5_000, -500, -5_000], [5_000, 0, 5_000]));
    let body = world.spawn(ZONE, cube([0, 1_000, 0], 100), [0, 0, 0], 1);
    world.add_field(
        ZONE,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-100_000; 3],
            max_mm: [100_000; 3],
            accel_mm_s2: [0, -10_000, 0],
        }),
    );
    let (mut physics, handles) = physics_mirror(
        &world,
        &[body],
        [0.0, -10.0, 0.0],
        &[([0, -250, 0], [5_000, 250, 5_000])],
    );
    let mut max_flight_error_mm = 0.0_f64;
    let mut resting_tick = None;
    let mut rest_y_world = Vec::new();
    let mut rest_y_physics = Vec::new();
    for tick in 1..=120 {
        world.tick(DT_NS);
        physics.step(DT);
        let w = world_body(&world, body);
        let p = physics.body(handles[0]).position();
        let wy = w.center_mm[1] as f64;
        let py = p[1] * 1000.0;
        if tick <= 40 {
            max_flight_error_mm = max_flight_error_mm.max((wy - py).abs());
        }
        if resting_tick.is_none() && w.velocity_mm_s[1] == 0 {
            resting_tick = Some(tick);
        }
        if tick >= 50 {
            rest_y_world.push(wy);
            rest_y_physics.push(py);
        }
    }
    let w = world_body(&world, body);
    let p = physics.body(handles[0]);
    let py = p.position()[1] * 1000.0;
    println!(
        "free fall: resting tick={resting_tick:?} max flight error={max_flight_error_mm:.3} mm; rest world y={} physics y={py:.3}",
        w.center_mm[1]
    );
    // Free-flight integration (ticks before touchdown at 42) agrees tick by
    // tick: both are semi-implicit Euler with -0.1 m/s per tick, so positions
    // match to the millimetre.
    assert!(max_flight_error_mm < 1.0e-9, "{max_flight_error_mm}");
    assert_eq!(resting_tick, Some(42));
    // After touchdown both stay put: no jitter or sink over 70 more ticks.
    assert!(rest_y_world.iter().all(|&y| y == 100.0), "{rest_y_world:?}");
    assert!(
        rest_y_physics.iter().all(|&y| (y - 97.0).abs() < 1.0e-6),
        "{rest_y_physics:?}"
    );
    // Both come to rest on the floor: integer at 100 mm (flush with the face),
    // f64 3 mm inside its 5 mm slop.
    assert_eq!(w.center_mm[1], 100, "{:?}", w.center_mm);
    assert_eq!(w.velocity_mm_s, [0, 0, 0]);
    assert!((94.0..=101.0).contains(&py), "{py}");
    assert!(
        p.linear_velocity()[1].abs() < 1.0e-6,
        "{:?}",
        p.linear_velocity()
    );
    assert!((w.center_mm[1] as f64 - py).abs() <= 8.0);
}

#[test]
fn sphere_drop_lands_at_the_same_height_within_skin_and_slop() {
    let mut world = World::new(2_000);
    let floor = world.add_static(ZONE, Aabb::new([-5_000, -500, -5_000], [5_000, 0, 5_000]));
    assert!(world.set_static_rolling_grip(ZONE, floor, 0));
    let body = world.spawn_capsule_filtered(
        ZONE,
        [0, 800, 0],
        Capsule::new(50, 0),
        [0, 0, 0],
        1,
        LAYER_DEFAULT,
        u16::MAX,
    );
    world.add_field(
        ZONE,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-100_000; 3],
            max_mm: [100_000; 3],
            accel_mm_s2: [0, -10_000, 0],
        }),
    );
    let (mut physics, handles) = physics_mirror(
        &world,
        &[body],
        [0.0, -10.0, 0.0],
        &[([0, -250, 0], [5_000, 250, 5_000])],
    );
    let mut mid_flight_error_mm = 0.0f64;
    for tick in 1..=120 {
        world.tick(DT_NS);
        physics.step(DT);
        if tick <= 20 {
            let w = world_body(&world, body);
            let p = physics.body(handles[0]).position();
            mid_flight_error_mm =
                mid_flight_error_mm.max((w.center_mm[1] as f64 - p[1] * 1000.0).abs());
        }
    }
    let w = world_body(&world, body);
    let p = physics.body(handles[0]);
    let py = p.position()[1] * 1000.0;
    println!(
        "sphere drop: mid flight error={mid_flight_error_mm:.3} mm; rest world y={} physics y={py:.3}",
        w.center_mm[1]
    );
    // Both spheres fall identically tick by tick until the floor stops them.
    assert!(mid_flight_error_mm < 1.0, "{mid_flight_error_mm}");
    assert_eq!(w.velocity_mm_s, [0, 0, 0]);
    assert!(p.linear_velocity().iter().all(|v| v.abs() < 1.0e-6));
    // Rest height is the radius (50 mm) above the floor: the integer capsule
    // stops one skin higher (51 mm), the f64 sphere sits at the full 5 mm
    // slop (45 mm); the 6 mm gap is exactly skin + slop.
    assert_eq!(w.center_mm[1], 51, "radius 50 + 1 mm skin");
    assert!((py - 45.0).abs() < 1.0e-6, "radius 50 - 5 mm slop: {py}");
    assert!((w.center_mm[1] as f64 - py - 6.0).abs() < 1.0e-6);
}

#[test]
fn sub_millimetre_step_rounds_only_in_the_integer_layer() {
    // 250 mm/s at 100 Hz is a 2.5 mm step. The integer solver plans movement
    // in whole millimetres and rounds half away from zero to 3 mm/tick
    // (300 mm/s effective); the f64 solver keeps 2.5 mm/tick. This documents
    // the alignment boundary the other tests avoid by using multiples of
    // 100 mm/s.
    let mut world = World::new(2_000);
    let body = world.spawn(ZONE, cube([0, 5_000, 0], 100), [250, 0, 0], 1);
    let (mut physics, handles) = physics_mirror(&world, &[body], [0.0; 3], &[]);
    for _ in 0..10 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let w = world_body(&world, body);
    let px = physics.body(handles[0]).position()[0] * 1000.0;
    println!(
        "rounding: world x={} mm ({:?} mm/s); physics x={px:.3} mm",
        w.center_mm[0], w.velocity_mm_s
    );
    assert_eq!(w.center_mm[0], 30, "10 ticks x 3 mm rounded plan");
    assert!((px - 25.0).abs() < 1.0e-6, "{px}");
    // The velocity state is not quantized in either layer.
    assert_eq!(w.velocity_mm_s[0], 250);
    assert!((physics.body(handles[0]).linear_velocity()[0] - 0.25).abs() < 1.0e-9);
}

fn turn_z_45() -> [i32; 4] {
    let scale = trit_world::QUAT_ONE as f64;
    let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
    let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;
    [0, 0, s, c]
}

/// Build an f64 mirror that keeps each world body's per-body friction and gives
/// the fixed floor the default 500‰ surface of the integer OBB solver.
fn physics_friction_mirror(
    world: &World,
    ids: &[u64],
    gravity: [f64; 3],
    statics: &[([i64; 3], [i64; 3])],
) -> (PhysicsWorld, Vec<trit_physics::BodyId>) {
    let mut physics = PhysicsWorld::new(gravity);
    let mut handles = Vec::new();
    for &id in ids {
        let body = world_body(world, id);
        let mut desc = desc_from_body(&body);
        desc.restitution = 0.0;
        desc.linear_damping = 0.0;
        desc.angular_damping = 0.0;
        handles.push(physics.add_body(desc));
    }
    for &(center, half) in statics {
        let mut desc = BodyDesc::fixed(PhysicsShape::Box {
            half_extents: [mm_to_m(half[0]), mm_to_m(half[1]), mm_to_m(half[2])],
        });
        desc.position = [mm_to_m(center[0]), mm_to_m(center[1]), mm_to_m(center[2])];
        desc.friction = 0.5;
        desc.restitution = 0.0;
        physics.add_body(desc);
    }
    (physics, handles)
}

fn rotated_slide_after_ticks(
    friction_permille: u16,
    ticks: usize,
) -> (i64, f64, [i64; 3], [f64; 3]) {
    let mut world = World::new(2_000);
    world.add_static(ZONE, Aabb::new([-5_000, -250, -5_000], [5_000, 0, 5_000]));
    let body = world.spawn(
        ZONE,
        Aabb::new([-200, 110, -100], [200, 310, 100]),
        [1_000, 0, 0],
        1,
    );
    assert!(world.set_body_friction(ZONE, body, friction_permille));
    assert!(world.set_body_orientation_q30(ZONE, body, turn_z_45()));
    world.add_field(
        ZONE,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-100_000; 3],
            max_mm: [100_000; 3],
            accel_mm_s2: [0, -10_000, 0],
        }),
    );
    let (mut physics, handles) = physics_friction_mirror(
        &world,
        &[body],
        [0.0, -10.0, 0.0],
        &[([0, -250, 0], [5_000, 250, 5_000])],
    );
    for _ in 0..ticks {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let w = world_body(&world, body);
    let p = physics.body(handles[0]);
    (
        w.center_mm[0],
        p.position()[0] * 1000.0,
        w.velocity_mm_s,
        p.linear_velocity(),
    )
}

#[test]
fn rotated_slide_friction_orders_match_across_layers() {
    for ticks in [1usize, 10] {
        let ice = rotated_slide_after_ticks(0, ticks);
        let default = rotated_slide_after_ticks(500, ticks);
        let grip = rotated_slide_after_ticks(1_000, ticks);
        println!(
            "ticks={ticks}: ice=(x={}, v={:?}; px={:.2}, pv={:?}) default=(x={}, v={:?}; px={:.2}, pv={:?}) grip=(x={}, v={:?}; px={:.2}, pv={:?})",
            ice.0, ice.2, ice.1, ice.3,
            default.0, default.2, default.1, default.3,
            grip.0, grip.2, grip.1, grip.3
        );
        // The integer step plans whole millimetres and applies whole mm/s velocity
        // impulses, so centre and velocity orders can differ by one rounding
        // step; both layers land within 100 mm/s of each other.
        assert!(
            default.0 <= ice.0 + 1 && grip.0 <= default.0 + 1,
            "integer slide ordering: ice={} default={} grip={}",
            ice.0,
            default.0,
            grip.0
        );
        assert!(
            default.2[0] <= ice.2[0] + 1 && grip.2[0] <= default.2[0] + 1,
            "integer velocity ordering: ice={:?} default={:?} grip={:?}",
            ice.2,
            default.2,
            grip.2
        );
        assert!(
            default.1 <= ice.1 + 1.0e-6 && grip.1 <= default.1 + 1.0e-6,
            "physics slide ordering: ice={} default={} grip={}",
            ice.1,
            default.1,
            grip.1
        );
        assert!(
            default.3[0] <= ice.3[0] + 1.0e-9 && grip.3[0] <= default.3[0] + 1.0e-9,
            "physics velocity ordering: ice={:?} default={:?} grip={:?}",
            ice.3,
            default.3,
            grip.3
        );
        for (label, world_v, physics_v) in [
            ("ice", ice.2[0], ice.3[0]),
            ("default", default.2[0], default.3[0]),
            ("grip", grip.2[0], grip.3[0]),
        ] {
            assert!(
                (world_v as f64 - physics_v * 1000.0).abs() <= 100.0,
                "{label}: world {world_v} mm/s vs physics {} mm/s",
                physics_v * 1000.0
            );
        }
    }
}
