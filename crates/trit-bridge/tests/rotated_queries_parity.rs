//! Cross-layer parity for oriented-box queries, orientation/spin import and
//! `export_zone` refreshing the integer grid before the next tick.

use trit_bridge::{export_zone, import_zone, quat_from_q30, quat_to_q30};
use trit_physics::{PhysicsWorld, Quat, Shape};
use trit_world::{Aabb, Capsule, HitTarget, Ray, World, QUAT_ONE};

const ZONE: u64 = 1;

fn turn_z_45() -> [i32; 4] {
    let scale = QUAT_ONE as f64;
    let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
    let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;
    [0, 0, s, c]
}

fn turn_z_90() -> [i32; 4] {
    let scale = QUAT_ONE as f64;
    let s = (std::f64::consts::FRAC_PI_4.sin() * scale).round() as i32;
    let c = (std::f64::consts::FRAC_PI_4.cos() * scale).round() as i32;
    [0, 0, s, c]
}

fn rotated_world() -> (World, u64) {
    let mut world = World::new(2_000);
    let id = world.spawn(ZONE, Aabb::cube([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_half_keep_feet(ZONE, id, [400, 100, 100]));
    assert!(world.set_body_orientation_q30(ZONE, id, turn_z_45()));
    assert!(world.teleport_body(ZONE, id, [0, 0, 0]));
    (world, id)
}

#[test]
fn rotated_box_raycast_matches_physics_exactly() {
    let (world, id) = rotated_world();
    let mut physics = PhysicsWorld::new([0.0; 3]);
    let imported = import_zone(&mut physics, &world, ZONE);
    assert_eq!(imported.bodies.len(), 1);

    // Through the rotated top face: about 648.6 mm down from y=1000.
    let ray = Ray::new([210, 1_000, 0], [0.0, -1.0, 0.0]);
    let world_hit = world.raycast(ZONE, &ray, 2_000.0).expect("world hit");
    assert_eq!(world_hit.target, HitTarget::Body(id));
    let physics_hit = physics
        .raycast([0.210, 1.0, 0.0], [0.0, -1.0, 0.0], 2.0)
        .expect("physics hit");
    let physics_mm = physics_hit.distance * 1_000.0;
    assert!(
        (world_hit.t as f64 - physics_mm).abs() <= 2.0,
        "ray-OBB parity: world={} physics={physics_mm}",
        world_hit.t
    );

    // x=390 mm is outside the turned box (max x about 354) but inside the old
    // unrotated x extent; both layers must miss.
    let miss = Ray::new([390, 1_000, 0], [0.0, -1.0, 0.0]);
    assert!(world.raycast(ZONE, &miss, 2_000.0).is_none());
    assert!(physics
        .raycast([0.390, 1.0, 0.0], [0.0, -1.0, 0.0], 2.0)
        .is_none());
}

#[test]
fn shape_casts_match_physics_against_a_rotated_box() {
    let (world, id) = rotated_world();
    let mut physics = PhysicsWorld::new([0.0; 3]);
    let imported = import_zone(&mut physics, &world, ZONE);
    assert_eq!(imported.bodies.len(), 1);

    let origin = [0.0, 1.0, 0.0];
    let dir = [0.0_f64, -1.0, 0.0];
    let ray = Ray::new([0, 1_000, 0], [0.0_f32, -1.0, 0.0]);

    // 5 mm cube: world swept SAT vs physics box cast through the top face.
    let world_box = world
        .cast_box(ZONE, [5, 5, 5], &ray, 2_000.0)
        .expect("world box cast");
    assert_eq!(world_box.target, HitTarget::Body(id));
    let physics_box = physics
        .cast_shape(
            Shape::cuboid([0.005, 0.005, 0.005]),
            Quat::IDENTITY,
            origin,
            dir,
            2.0,
        )
        .expect("physics box cast");
    let physics_box_mm = physics_box.distance * 1_000.0;
    assert!(
        (world_box.t as f64 - physics_box_mm).abs() <= 2.0,
        "swept box parity: world={} physics={physics_box_mm}",
        world_box.t
    );

    // Sphere radius 20 mm: local-frame sphere sweep.
    let world_sphere = world
        .cast_sphere(ZONE, 20, &ray, 2_000.0)
        .expect("world sphere cast");
    assert_eq!(world_sphere.target, HitTarget::Body(id));
    let physics_sphere = physics
        .cast_shape(Shape::sphere(0.020), Quat::IDENTITY, origin, dir, 2.0)
        .expect("physics sphere cast");
    let physics_sphere_mm = physics_sphere.distance * 1_000.0;
    assert!(
        (world_sphere.t as f64 - physics_sphere_mm).abs() <= 2.0,
        "sphere cast parity: world={} physics={physics_sphere_mm}",
        world_sphere.t
    );

    // Vertical capsule radius 20 mm, half height 50 mm: capsule-OBB gap root.
    let world_capsule = world
        .cast_capsule(ZONE, Capsule::new(20, 50), &ray, 2_000.0)
        .expect("world capsule cast");
    assert_eq!(world_capsule.target, HitTarget::Body(id));
    let physics_capsule = physics
        .cast_shape(
            Shape::capsule(0.020, 0.050),
            Quat::IDENTITY,
            origin,
            dir,
            2.0,
        )
        .expect("physics capsule cast");
    let physics_capsule_mm = physics_capsule.distance * 1_000.0;
    assert!(
        (world_capsule.t as f64 - physics_capsule_mm).abs() <= 2.0,
        "capsule cast parity: world={} physics={physics_capsule_mm}",
        world_capsule.t
    );

    // All three shapes stop short of the real box at x=340, though the
    // rotated envelope would have been crossed within 660 mm.
    let corner_ray = Ray::new([340, 1_000, 0], [0.0_f32, -1.0, 0.0]);
    assert!(world
        .cast_box(ZONE, [5, 5, 5], &corner_ray, 660.0)
        .is_none());
    assert!(world.cast_sphere(ZONE, 20, &corner_ray, 660.0).is_none());
    assert!(world
        .cast_capsule(ZONE, Capsule::new(20, 50), &corner_ray, 660.0)
        .is_none());
    assert!(physics
        .cast_shape(
            Shape::cuboid([0.005, 0.005, 0.005]),
            Quat::IDENTITY,
            [0.340, 1.0, 0.0],
            dir,
            0.660,
        )
        .is_none());
    assert!(physics
        .cast_shape(
            Shape::sphere(0.020),
            Quat::IDENTITY,
            [0.340, 1.0, 0.0],
            dir,
            0.660,
        )
        .is_none());
    assert!(physics
        .cast_shape(
            Shape::capsule(0.020, 0.050),
            Quat::IDENTITY,
            [0.340, 1.0, 0.0],
            dir,
            0.660,
        )
        .is_none());
}

#[test]
fn oriented_box_casts_match_physics_against_a_rotated_box() {
    let (world, _id) = rotated_world();
    let mut physics = PhysicsWorld::new([0.0; 3]);
    let imported = import_zone(&mut physics, &world, ZONE);
    assert_eq!(imported.bodies.len(), 1);

    // Same orientation (45 degrees about z) along its local x axis: exact
    // world entry is 2000*sqrt(2) - 800 mm; physics must agree.
    let c = std::f64::consts::FRAC_1_SQRT_2;
    let ray = Ray::new([-2_000, -2_000, 0], [c as f32, c as f32, 0.0]);
    let world_hit = world
        .cast_oriented_box(ZONE, [400, 100, 100], turn_z_45(), &ray, 3_000.0)
        .expect("world oriented box hit");
    let physics_hit = physics
        .cast_shape(
            Shape::cuboid([0.400, 0.100, 0.100]),
            quat_from_q30(turn_z_45()),
            [-2.0, -2.0, 0.0],
            [c, c, 0.0],
            3.0,
        )
        .expect("physics oriented box hit");
    let physics_mm = physics_hit.distance * 1_000.0;
    assert!(
        (world_hit.t as f64 - physics_mm).abs() <= 2.0,
        "oriented box parity: world={} physics={physics_mm}",
        world_hit.t
    );

    // A different sweep orientation (90 degrees about z) against the 45-degree
    // target exercises distinct face axes on the two boxes.
    let cross_ray = Ray::new([-3_000, 0, 0], [1.0_f32, 0.0, 0.0]);
    let world_cross = world
        .cast_oriented_box(ZONE, [400, 100, 100], turn_z_90(), &cross_ray, 4_000.0)
        .expect("world cross-orientation hit");
    let physics_cross = physics
        .cast_shape(
            Shape::cuboid([0.400, 0.100, 0.100]),
            quat_from_q30(turn_z_90()),
            [-3.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            4.0,
        )
        .expect("physics cross-orientation hit");
    let physics_cross_mm = physics_cross.distance * 1_000.0;
    assert!(
        (world_cross.t as f64 - physics_cross_mm).abs() <= 2.0,
        "cross-orientation parity: world={} physics={physics_cross_mm}",
        world_cross.t
    );

    // Both layers stop short at the same limit.
    assert!(world
        .cast_oriented_box(ZONE, [400, 100, 100], turn_z_45(), &ray, 2_027.0)
        .is_none());
    assert!(physics
        .cast_shape(
            Shape::cuboid([0.400, 0.100, 0.100]),
            quat_from_q30(turn_z_45()),
            [-2.0, -2.0, 0.0],
            [c, c, 0.0],
            2.027,
        )
        .is_none());
}

#[test]
fn export_refreshes_orientation_and_world_queries_before_next_tick() {
    let (mut world, id) = rotated_world();
    assert!(world.set_body_spin(ZONE, id, [0, 0, 900]));
    let mut physics = PhysicsWorld::new([0.0; 3]);
    let imported = import_zone(&mut physics, &world, ZONE);
    // Import carries the Q30 orientation into the f64 rigid body.
    let physics_rotation = physics.body(imported.bodies[0].1).rotation();
    let expected = quat_from_q30(turn_z_45());
    assert!(
        (physics_rotation.x - expected.x).abs() < 1.0e-9
            && (physics_rotation.y - expected.y).abs() < 1.0e-9
            && (physics_rotation.z - expected.z).abs() < 1.0e-9
            && (physics_rotation.w - expected.w).abs() < 1.0e-9
    );

    for _ in 0..30 {
        physics.step(0.01);
    }
    let physics_rotation = physics.body(imported.bodies[0].1).rotation();
    assert_eq!(export_zone(&mut world, ZONE, &imported.bodies, &physics), 1);
    let body = *world.zone(ZONE).unwrap().body(id).unwrap();
    let exported = quat_to_q30(physics_rotation);
    for axis in 0..4 {
        assert!(
            (body.orientation_q30[axis] - exported[axis]).abs() <= 2,
            "Q30 export rounding: world={:?} physics={exported:?}",
            body.orientation_q30
        );
    }
    assert!(body.prev_orientation_q30 == body.orientation_q30);

    // A point on the newly exported corner (body local x=400, y=100) lands in
    // the body; the setter inside export_zone rebuilt the grid, so the query is
    // correct before any tick runs.
    let corner_m = quat_from_q30(body.orientation_q30).rotate([0.400, 0.100, 0.0]);
    let corner_mm = corner_m.map(|v| (v * 1_000.0).round() as i64);
    let query_center = [
        body.center_mm[0] + corner_mm[0],
        body.center_mm[1] + corner_mm[1],
        body.center_mm[2] + corner_mm[2],
    ];
    let hit = world.overlaps_box(ZONE, query_center, [5, 5, 5]);
    assert_eq!(
        hit.bodies,
        vec![id],
        "exported corner query {query_center:?}"
    );

    // Body moved away by teleport in physics and exported: the grid follows
    // without a tick, and both layers agree on a ray through the new position.
    physics
        .body_mut(imported.bodies[0].1)
        .set_position([2.0, 0.0, 0.0]);
    assert_eq!(export_zone(&mut world, ZONE, &imported.bodies, &physics), 1);
    let moved = *world.zone(ZONE).unwrap().body(id).unwrap();
    assert_eq!(moved.center_mm, [2_000, 0, 0]);
    assert!(world
        .overlaps_box(ZONE, query_center, [5, 5, 5])
        .bodies
        .is_empty());
    assert_eq!(
        world.overlaps_box(ZONE, [2_000, 0, 0], [5, 5, 5]).bodies,
        vec![id]
    );
}

fn turn_z_at(radians: f64) -> [i32; 4] {
    let scale = QUAT_ONE as f64;
    let half = 0.5 * radians;
    [
        0,
        0,
        (half.sin() * scale).round() as i32,
        (half.cos() * scale).round() as i32,
    ]
}

#[test]
fn rotating_cast_is_never_later_than_dense_physics_sampling() {
    let mut world = World::new(2_000);
    world.add_static(ZONE, Aabb::new([550, -1_000, -1_000], [750, 1_000, 1_000]));
    let mut physics = PhysicsWorld::new([0.0; 3]);
    let imported = import_zone(&mut physics, &world, ZONE);
    assert_eq!(imported.statics.len(), 1);

    let half_mm = [200, 100, 100];
    let ray = Ray::new([-300, 0, 0], [1.0, 0.0, 0.0]);
    let angle = std::f64::consts::FRAC_PI_2;
    let limit_mm = 1_000.0_f64;
    let world_hit = world
        .cast_rotating_box(
            ZONE,
            half_mm,
            [0, 0, 0, QUAT_ONE],
            turn_z_at(angle),
            &ray,
            limit_mm as f32,
            0.25,
        )
        .expect("world rotating cast hits");

    // Sample the same rotating motion in the f64 physics world: each slice
    // keeps the midpoint orientation fixed and casts over that slice. This is
    // an independent numerical oracle, not a copy of the interval pruning.
    const SLICES: usize = 512;
    let slice_mm = limit_mm / SLICES as f64;
    let mut physics_first_mm = None;
    for slice in 0..SLICES {
        let t0 = slice as f64 * slice_mm;
        let mid_angle = angle * (slice as f64 + 0.5) / SLICES as f64;
        let origin_m = [(-300.0 + t0) / 1_000.0, 0.0, 0.0];
        if let Some(hit) = physics.cast_shape(
            Shape::cuboid([0.2, 0.1, 0.1]),
            quat_from_q30(turn_z_at(mid_angle)),
            origin_m,
            [1.0, 0.0, 0.0],
            slice_mm / 1_000.0,
        ) {
            physics_first_mm = Some(t0 + hit.distance * 1_000.0);
            break;
        }
    }
    let physics_t = physics_first_mm.expect("dense physics sampling finds the wall");
    assert_eq!(world_hit.target, HitTarget::Static(imported.statics[0].0));
    assert!(
        (world_hit.t as f64) <= physics_t + slice_mm * 1.5 + 0.5,
        "world reported later than physics: world={} physics={physics_t}",
        world_hit.t
    );

    // A wall beyond the envelope and full travel is a miss in both layers.
    let mut far_world = World::new(2_000);
    far_world.add_static(
        ZONE,
        Aabb::new([2_000, -1_000, -1_000], [2_200, 1_000, 1_000]),
    );
    let mut far_physics = PhysicsWorld::new([0.0; 3]);
    let far_imported = import_zone(&mut far_physics, &far_world, ZONE);
    assert_eq!(far_imported.statics.len(), 1);
    assert_eq!(
        far_world.cast_rotating_box(
            ZONE,
            half_mm,
            [0, 0, 0, QUAT_ONE],
            turn_z_at(angle),
            &ray,
            limit_mm as f32,
            0.25,
        ),
        None
    );
    for slice in 0..SLICES {
        let t0 = slice as f64 * slice_mm;
        let mid_angle = angle * (slice as f64 + 0.5) / SLICES as f64;
        assert!(far_physics
            .cast_shape(
                Shape::cuboid([0.2, 0.1, 0.1]),
                quat_from_q30(turn_z_at(mid_angle)),
                [(-300.0 + t0) / 1_000.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                slice_mm / 1_000.0,
            )
            .is_none());
    }
}
