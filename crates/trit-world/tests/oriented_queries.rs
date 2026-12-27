//! Oriented-box query narrow phase: rotated boxes are keyed in the broad-phase
//! grid by their rotated envelope and tested exactly by OBB SAT, ray-OBB slabs,
//! sphere-OBB distance and capsule-OBB segment distance.

use trit_world::{Aabb, Capsule, HitTarget, Ray, World, QUAT_ONE};

fn turn_z_45() -> [i32; 4] {
    let scale = QUAT_ONE as f64;
    let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
    let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;
    [0, 0, s, c]
}

/// A 800 x 200 x 200 box turned 45 degrees about z. Its rotated envelope
/// reaches about +/-354 mm on x and y (not the unrotated +/-400, +/-100).
fn rotated_world() -> (World, u64) {
    let mut world = World::new(2_000);
    let id = world.spawn(1, Aabb::cube([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_half_keep_feet(1, id, [400, 100, 100]));
    assert!(world.set_body_orientation_q30(1, id, turn_z_45()));
    assert!(world.teleport_body(1, id, [0, 0, 0]));
    (world, id)
}

#[test]
fn broad_aabb_tracks_the_rotated_envelope() {
    let (world, id) = rotated_world();
    let body = *world.zone(1).unwrap().body(id).unwrap();
    let aabb = body.aabb();
    let broad = body.broad_aabb();
    assert_eq!(aabb.max, [400, 100, 100], "sim envelope stays unrotated");
    assert!(
        broad.max[0] >= 354 && broad.max[1] >= 354 && broad.max[2] >= 100,
        "rotated envelope must cover the turned corners: {broad:?}"
    );
    // The 45-degree corner local (400, 100, 0) lands near (212, 354, 0).
    assert!(broad.max[0] >= 212 && broad.max[1] >= 354);
}

#[test]
fn overlaps_find_the_rotated_corner_and_reject_the_envelope_corner() {
    let (world, id) = rotated_world();
    // Near the real rotated corner (local x=396, y=99): inside the OBB. This
    // point is above the unrotated envelope's y=100 top, so the old grid missed it.
    let corner = world.overlaps(1, Aabb::cube([210, 350, 0], 5));
    assert_eq!(corner.bodies, vec![id]);
    let box_hit = world.overlaps_box(1, [210, 350, 0], [5, 5, 5]);
    assert_eq!(box_hit.bodies, vec![id]);

    // Inside the rotated broad envelope (x,y < 354) but outside the oriented
    // box: local x is about 481 mm, well past the 400 mm face.
    let envelope_corner = world.overlaps(1, Aabb::cube([340, 340, 0], 5));
    assert!(envelope_corner.bodies.is_empty());
    let box_miss = world.overlaps_box(1, [340, 340, 0], [5, 5, 5]);
    assert!(box_miss.bodies.is_empty());

    // AABB query far below the rotated corner but inside the old unrotated
    // envelope is also a miss.
    let old_envelope = world.overlaps_box(1, [390, 0, 0], [5, 5, 5]);
    assert!(old_envelope.bodies.is_empty());
}

#[test]
fn sphere_and_capsule_overlaps_use_the_oriented_box_shape() {
    let (world, id) = rotated_world();
    // A small sphere at the rotated corner overlaps.
    let hit = world.overlaps_sphere(1, [210, 350, 0], 5);
    assert_eq!(hit.bodies, vec![id]);
    // A sphere in the envelope corner is 60+ mm from the oriented box.
    let miss = world.overlaps_sphere(1, [340, 340, 0], 25);
    assert!(miss.bodies.is_empty());
    // A second sphere just outside the x face near y = 0 (unrotated envelope
    // reaches x=400, the rotated face at y=0 is at x=353.5): radius 5 at x=365
    // is outside the rotated box and inside the old AABB.
    let face_miss = world.overlaps_sphere(1, [365, 0, 0], 5);
    assert!(face_miss.bodies.is_empty());

    // Vertical capsule at the rotated corner (segment y = 250..450, r=5).
    let capsule = Capsule::new(5, 100);
    let cap_hit = world.overlaps_capsule(1, [210, 350, 0], capsule);
    assert_eq!(cap_hit.bodies, vec![id]);
    // A small capsule at the envelope corner stays clear of the oriented box.
    let cap_miss = world.overlaps_capsule(1, [340, 340, 0], Capsule::new(10, 20));
    assert!(cap_miss.bodies.is_empty());
}

#[test]
fn raycast_hits_exact_rotated_box_and_ignores_old_or_envelope_corners() {
    let (world, id) = rotated_world();
    // Downward ray at x=210 enters the rotated box at about y=351.4.
    let ray = Ray::new([210, 1_000, 0], [0.0, -1.0, 0.0]);
    let hit = world.raycast(1, &ray, 2_000.0).expect("rotated box hit");
    assert_eq!(hit.target, HitTarget::Body(id));
    assert!(
        (640.0..=656.0).contains(&hit.t),
        "entry must be the rotated top face, not the unrotated y=100 face: t={}",
        hit.t
    );
    let filtered = world
        .raycast_filtered(1, &ray, 2_000.0, u16::from(u8::MAX), u16::MAX)
        .expect("filtered hit");
    assert_eq!(filtered, hit);

    // x=390 is inside the old unrotated x extent (400) but outside the turned
    // box (max x about 354): neither path may report a hit.
    let miss = Ray::new([390, 1_000, 0], [0.0, -1.0, 0.0]);
    assert!(world.raycast(1, &miss, 2_000.0).is_none());
    assert!(world
        .raycast_filtered(1, &miss, 2_000.0, 0, u16::MAX)
        .is_none());

    // Origin inside the rotated box but outside the unrotated envelope reports
    // the starting point (t=0).
    let inside = Ray::new([210, 350, 0], [1.0, 0.0, 0.0]);
    let hit = world.raycast(1, &inside, 100.0).expect("inside hit");
    assert_eq!(hit.target, HitTarget::Body(id));
    assert_eq!(hit.t, 0.0);
}

fn assert_near(actual: f32, expected: f64, what: &str) {
    assert!(
        (actual as f64 - expected).abs() < 0.25,
        "{what}: got {actual}, expected {expected}"
    );
}

#[test]
fn casts_sweep_the_oriented_box_exactly() {
    let (world, id) = rotated_world();
    // At x=0 the turned top face is at y = 100 * sqrt(2) = 141.42, while the
    // rotated envelope's top is 354. A downward sweep from y=1000 must meet the
    // real face, not the envelope.
    let face = 100.0 * std::f64::consts::SQRT_2;
    let ray = Ray::new([0, 1_000, 0], [0.0, -1.0, 0.0]);

    let point = world
        .cast_box(1, [0, 0, 0], &ray, 2_000.0)
        .expect("point hit");
    assert_eq!(point.target, HitTarget::Body(id));
    assert_near(point.t, 1_000.0 - face, "box point cast");

    let sphere = world.cast_sphere(1, 20, &ray, 2_000.0).expect("sphere hit");
    assert_eq!(sphere.target, HitTarget::Body(id));
    assert_near(
        sphere.t,
        1_000.0 - (face + 20.0 * std::f64::consts::SQRT_2),
        "sphere cast",
    );

    let capsule = world
        .cast_capsule(1, Capsule::new(20, 50), &ray, 2_000.0)
        .expect("capsule hit");
    assert_eq!(capsule.target, HitTarget::Body(id));
    assert_near(
        capsule.t,
        1_000.0 - 50.0 - (face + 20.0 * std::f64::consts::SQRT_2),
        "capsule cast",
    );

    // At x=340, z=0 the envelope reaches down to 354..354 but the real box is
    // only near the right vertex (353.55, 212.13). A sweep that stops at
    // y=340 (660 mm of travel) crosses the envelope yet misses the box.
    let corner_ray = Ray::new([340, 1_000, 0], [0.0, -1.0, 0.0]);
    assert!(world.cast_box(1, [0, 0, 0], &corner_ray, 660.0).is_none());
    assert!(world.cast_sphere(1, 20, &corner_ray, 660.0).is_none());
    assert!(world
        .cast_capsule(1, Capsule::new(20, 50), &corner_ray, 660.0)
        .is_none());
}

#[test]
fn oriented_box_cast_sweeps_rotated_box_exactly() {
    let (world, id) = rotated_world();
    // Move an identically oriented box along that orientation's local x axis
    // from (-2000, -2000, 0) (which lies exactly on the y=x line): in the
    // shared local frame both boxes are axis-aligned with half 400, so the
    // Minkowski sum has half 800 and the approach enters at local x = -800.
    let c = std::f64::consts::FRAC_1_SQRT_2;
    let expected = 2_000.0 * std::f64::consts::SQRT_2 - 800.0;
    let ray = Ray::new([-2_000, -2_000, 0], [c as f32, c as f32, 0.0]);
    let hit = world
        .cast_oriented_box(1, [400, 100, 100], turn_z_45(), &ray, 3_000.0)
        .expect("oriented box hit");
    assert_eq!(hit.target, HitTarget::Body(id));
    assert_near(hit.t, expected, "oriented box vs rotated box");
    assert!(world
        .cast_oriented_box(1, [400, 100, 100], turn_z_45(), &ray, expected as f32 - 1.0)
        .is_none());

    // Along world x the rotated Minkowski cross-section at y=0 is narrower;
    // the identity-oriented API must still agree bit-for-bit with cast_box.
    let axis = Ray::new([-2_000, 0, 0], [1.0, 0.0, 0.0]);
    let plain = world
        .cast_box(1, [400, 100, 100], &axis, 3_000.0)
        .expect("plain cast_box");
    let identity = world
        .cast_oriented_box(1, [400, 100, 100], [0, 0, 0, QUAT_ONE], &axis, 3_000.0)
        .expect("identity oriented cast");
    assert_eq!(identity, plain);

    // A non-unit quaternion is normalised to the same rotation.
    let doubled = turn_z_45().map(|v| v * 2);
    let normalised = world
        .cast_oriented_box(1, [400, 100, 100], doubled, &ray, 3_000.0)
        .expect("normalised oriented cast");
    assert_eq!(normalised.target, HitTarget::Body(id));
    assert_near(normalised.t, hit.t as f64, "normalised quaternion cast");
}

#[test]
fn oriented_box_cast_handles_capsule_sphere_and_static_box() {
    let ray = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    let cube = [100, 100, 100];

    // Vertical capsule target (r=50, half height=100): the 45-degree cube's
    // leading corner sits at y=0, where its x reach is 100*sqrt(2), so contact
    // is at 500 - (100*sqrt(2) + 50).
    let mut capsule_world = World::new(2_000);
    capsule_world.spawn_capsule_filtered(
        1,
        [0, 0, 0],
        Capsule::new(50, 100),
        [0, 0, 0],
        0,
        1,
        u16::MAX,
    );
    let straight = capsule_world
        .cast_oriented_box(1, cube, [0, 0, 0, QUAT_ONE], &ray, 1_000.0)
        .expect("straight cube vs capsule");
    assert_near(straight.t, 350.0, "axis-aligned cube vs capsule");
    assert_eq!(
        straight,
        capsule_world
            .cast_box(1, cube, &ray, 1_000.0)
            .expect("cast_box")
    );
    let turned = capsule_world
        .cast_oriented_box(1, cube, turn_z_45(), &ray, 1_000.0)
        .expect("turned cube vs capsule");
    assert_near(
        turned.t,
        500.0 - 100.0 * std::f64::consts::SQRT_2 - 50.0,
        "45-degree cube vs capsule",
    );
    assert!(capsule_world
        .cast_oriented_box_filtered(1, cube, turn_z_45(), &ray, 1_000.0, 0, 0)
        .is_none());
    assert!(capsule_world
        .cast_oriented_box(1, [-1, 100, 100], turn_z_45(), &ray, 1_000.0)
        .is_none());

    // Sphere target (capsule with zero half height, r=20).
    let mut sphere_world = World::new(2_000);
    sphere_world.add_static_capsule_asset(1, [0, 0, 0], Capsule::new(20, 0), 0);
    let sphere = sphere_world
        .cast_oriented_box(1, cube, turn_z_45(), &ray, 1_000.0)
        .expect("turned cube vs sphere");
    assert_near(
        sphere.t,
        500.0 - 100.0 * std::f64::consts::SQRT_2 - 20.0,
        "45-degree cube vs sphere",
    );

    // Static axis-aligned box target (half 50); same leading corner contact.
    let mut wall_world = World::new(2_000);
    wall_world.add_static(1, Aabb::cube([0, 0, 0], 50));
    let wall = wall_world
        .cast_oriented_box(1, cube, turn_z_45(), &ray, 1_000.0)
        .expect("turned cube vs static box");
    assert_near(
        wall.t,
        500.0 - 100.0 * std::f64::consts::SQRT_2 - 50.0,
        "45-degree cube vs static box",
    );
}

#[test]
fn static_edit_sweeps_use_the_oriented_box_shape() {
    // A door sweeping across y=300 where the rotated diamond only reaches
    // x=158..266: ending at x=100 it crosses the rotated envelope but not the
    // oriented box, so no crossing may be recorded.
    let (mut world, _body_id) = rotated_world();
    let door = Aabb::cube([-800, 300, 0], 10);
    let id = world.add_static(1, door);
    assert!(world.move_static(1, id, Aabb::cube([100, 300, 0], 10)));
    world.tick(16_666_667);
    assert!(
        world.static_sweeps().is_empty(),
        "the rotated envelope was crossed, the oriented box was not: {:?}",
        world.static_sweeps()
    );

    // A door at y=0 crosses the real diamond. The door spans y = -10..10, and
    // the diamond's left edge at y=-10 is x = -(100*sqrt(2) + 10); the door's
    // right face (x = centre+10) first touches it at centre x = -161.42, i.e.
    // after 638.58 mm of travel from x=-800. The broad envelope reports ~436.
    let (mut world, body_id) = rotated_world();
    let id = world.add_static(1, Aabb::cube([-800, 0, 0], 10));
    assert!(world.move_static(1, id, Aabb::cube([400, 0, 0], 10)));
    world.tick(16_666_667);
    let sweeps = world.static_sweeps();
    assert_eq!(sweeps.len(), 1, "{sweeps:?}");
    assert_eq!(sweeps[0].geometry, id);
    assert_eq!(sweeps[0].body, body_id);
    let expected = 800.0 - 10.0 - 10.0 - 100.0 * std::f64::consts::SQRT_2;
    assert!(
        (sweeps[0].travelled_mm as f64 - expected).abs() <= 2.0,
        "exact swept SAT entry near {expected}, got {}",
        sweeps[0].travelled_mm
    );
}

#[test]
fn orientation_and_teleport_refresh_queries_before_the_next_tick() {
    let mut world = World::new(2_000);
    let id = world.spawn(1, Aabb::cube([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_half_keep_feet(1, id, [400, 100, 100]));
    // Before rotation the corner query is outside the upright box.
    assert!(world
        .overlaps_box(1, [210, 350, 0], [5, 5, 5])
        .bodies
        .is_empty());
    assert!(world.set_body_orientation_q30(1, id, turn_z_45()));
    // No tick yet: the grid was rebuilt by the setter.
    assert_eq!(
        world.overlaps_box(1, [210, 350, 0], [5, 5, 5]).bodies,
        vec![id]
    );
    // Teleporting away also refreshes the grid immediately.
    assert!(world.teleport_body(1, id, [5_000, 0, 0]));
    assert!(world
        .overlaps_box(1, [210, 350, 0], [5, 5, 5])
        .bodies
        .is_empty());
    assert_eq!(
        world.overlaps_box(1, [5_210, 350, 0], [5, 5, 5]).bodies,
        vec![id]
    );
}
