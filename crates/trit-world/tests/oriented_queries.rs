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
