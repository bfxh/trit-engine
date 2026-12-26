//! Shape queries in `trit-world`: sphere overlap and exact sphere sweeps.

use trit_spatial::{Aabb, Capsule, Ray};
use trit_world::{HitTarget, World};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn world_with_shapes() -> (World, u64, u64, u64) {
    let mut world = World::new(2_000);
    let box_body = world.spawn(1, cube([0, 0, 0], 100), [0; 3], 1);
    let sphere_body = world.spawn_capsule_filtered(
        1,
        [1_000, 0, 0],
        Capsule::new(150, 0),
        [0; 3],
        1,
        0x0001,
        u16::MAX,
    );
    let capsule_body = world.spawn_capsule_filtered(
        1,
        [0, 1_000, 0],
        Capsule::new(100, 300),
        [0; 3],
        1,
        0x0001,
        u16::MAX,
    );
    world.add_static(1, cube([2_000, 0, 0], 100));
    (world, box_body, sphere_body, capsule_body)
}

#[test]
fn overlaps_sphere_is_exact_on_boxes_and_capsules() {
    let (world, box_body, sphere_body, capsule_body) = world_with_shapes();

    // Inside the box body.
    let hit = world.overlaps_sphere(1, [0, 0, 0], 10);
    assert_eq!(hit.bodies, vec![box_body]);

    // Corner region of the box: centre at (-150, -150, -150) is 50√3 ≈ 86.6 mm
    // from the corner; radius 80 misses, radius 90 hits.
    assert!(!world
        .overlaps_sphere(1, [-150, -150, -150], 80)
        .bodies
        .contains(&box_body));
    assert!(world
        .overlaps_sphere(1, [-150, -150, -150], 90)
        .bodies
        .contains(&box_body));

    // Sphere body at (1000, 0, 0) with radius 150: a query sphere of radius 100
    // hits at distance 250, misses at 249.
    assert!(world
        .overlaps_sphere(1, [750, 0, 0], 100)
        .bodies
        .contains(&sphere_body));
    assert!(!world
        .overlaps_sphere(1, [749, 0, 0], 100)
        .bodies
        .contains(&sphere_body));

    // Capsule body at y = 1000, half height 300, radius 100. Probe over the top
    // cap: (0, 1430, 0) is 130 from the segment top (y = 1300), so the sum of
    // radii must reach 130: query radius 30 hits, 29 misses.
    assert!(world
        .overlaps_sphere(1, [0, 1_430, 0], 30)
        .bodies
        .contains(&capsule_body));
    assert!(!world
        .overlaps_sphere(1, [0, 1_430, 0], 29)
        .bodies
        .contains(&capsule_body));
    // Next to the cylindrical side.
    assert!(world
        .overlaps_sphere(1, [230, 1_100, 0], 130)
        .bodies
        .contains(&capsule_body));

    // Static at (2000, 0, 0) half 100: reaches its face at x = 1900.
    assert!(world.overlaps_sphere(1, [1_850, 0, 0], 50).statics.len() == 1);
    assert!(world
        .overlaps_sphere(1, [1_849, 0, 0], 50)
        .statics
        .is_empty());

    // Negative radius and unknown zones return nothing.
    assert!(world.overlaps_sphere(1, [0, 0, 0], -1).bodies.is_empty());
    assert!(world.overlaps_sphere(9, [0, 0, 0], 100).bodies.is_empty());
}

#[test]
fn overlaps_sphere_respects_layer_filter() {
    let (world, box_body, sphere_body, capsule_body) = world_with_shapes();
    // Everything is on layer 1 with mask u16::MAX; a query on layer 0 reacting to
    // mask 0 hits nothing, a query on layer 1 hits all.
    assert!(world
        .overlaps_sphere_filtered(1, [0, 0, 0], 10, 0, 0)
        .bodies
        .is_empty());
    let hit = world.overlaps_sphere_filtered(1, [0, 0, 0], 2_500, 1, 0xFFFF);
    assert!(hit.bodies.contains(&box_body));
    assert!(hit.bodies.contains(&sphere_body));
    assert!(hit.bodies.contains(&capsule_body));
}

#[test]
fn cast_sphere_hits_flat_face_at_face_distance() {
    let mut world = World::new(2_000);
    // Floor static: top face at y = 0.
    world.add_static(1, Aabb::new([-5_000, -200, -5_000], [5_000, 0, 5_000]));
    let ray = Ray::new([0, 500, 0], [0.0, -1.0, 0.0]);
    // Sphere radius 200: touches when its centre reaches y = 200 -> t = 300.
    let hit = world
        .cast_sphere(1, 200, &ray, 1_000.0)
        .expect("hits floor");
    assert_eq!(hit.target, HitTarget::Static(1));
    assert!((hit.t - 300.0).abs() < 0.01, "t = {}", hit.t);
    // Out of range.
    assert!(world.cast_sphere(1, 200, &ray, 299.0).is_none());
    // Starting inside the floor reports 0.
    let inside = Ray::new([0, -100, 0], [0.0, -1.0, 0.0]);
    let hit = world.cast_sphere(1, 200, &inside, 100.0).unwrap();
    assert_eq!(hit.t, 0.0);
    // Invalid inputs find nothing.
    assert!(world.cast_sphere(1, -1, &ray, 1_000.0).is_none());
    assert!(world.cast_sphere(1, 200, &ray, -1.0).is_none());
    let zero = Ray {
        origin: [0, 500, 0],
        dir: [0.0, 0.0, 0.0],
    };
    assert!(world.cast_sphere(1, 200, &zero, 1_000.0).is_none());
}

#[test]
fn cast_sphere_rounds_box_corners_exactly() {
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([0, 0, 0], [200, 200, 200]));
    // Sphere radius 100 travels diagonally toward the corner edge at (0, 0, 100).
    let s = std::f32::consts::FRAC_1_SQRT_2;
    let ray = Ray::new([-500, -500, 100], [s, s, 0.0]);
    let hit = world.cast_sphere(1, 100, &ray, 2_000.0).expect("hits edge");
    // Touch when each axis gap is 100/√2 ≈ 70.71: centre at (-70.71, -70.71, 100).
    // Start is 429.29 mm away on each axis -> t = 429.289 * √2 ≈ 607.11 mm.
    let expected = (500.0 - 100.0 * s as f64) * std::f64::consts::SQRT_2;
    assert!(
        (hit.t as f64 - expected).abs() < 0.2,
        "t = {} expected {expected}",
        hit.t
    );
    // A box inflated by the radius instead of rounded would report 400·√2 ≈ 565.7.
    assert!(hit.t as f64 > expected - 1.0);
}

#[test]
fn cast_sphere_hits_sphere_and_capsule_bodies() {
    let (world, box_body, sphere_body, capsule_body) = world_with_shapes();

    // Sphere body at (1000, 0, 0), radius 150: cast radius 50 from the left.
    // First touches the box body at x = -100 - 50 = -150 -> t = 350.
    let ray = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.cast_sphere(1, 50, &ray, 2_000.0).expect("hits box");
    assert_eq!(hit.target, HitTarget::Body(box_body));
    assert!((hit.t - 350.0).abs() < 0.01, "t = {}", hit.t);
    // Cast from above the sphere body: it touches at y = 150 + 50 = 200 -> t = 300.
    let ray = Ray::new([1_000, 500, 0], [0.0, -1.0, 0.0]);
    let hit = world
        .cast_sphere(1, 50, &ray, 2_000.0)
        .expect("hits sphere body");
    assert_eq!(hit.target, HitTarget::Body(sphere_body));
    assert!((hit.t - 300.0).abs() < 0.01, "t = {}", hit.t);

    // Vertical capsule body at (0, 1000, 0) radius 100 half height 300: the cap
    // top is at y = 1400. Cast a radius 50 sphere down from y = 2000.
    let ray = Ray::new([0, 2_000, 0], [0.0, -1.0, 0.0]);
    let hit = world
        .cast_sphere(1, 50, &ray, 2_000.0)
        .expect("hits capsule");
    assert_eq!(hit.target, HitTarget::Body(capsule_body));
    assert!((hit.t - 550.0).abs() < 0.01, "t = {}", hit.t);

    // A body wins a tie against a static at the same distance.
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([100, -100, -100], [200, 100, 100]));
    let body = world.spawn(1, cube([0, 0, 0], 100), [0; 3], 1);
    let ray = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.cast_sphere(1, 0, &ray, 1_000.0).unwrap();
    assert_eq!(hit.target, HitTarget::Body(body));
    assert!((hit.t - 400.0).abs() < 0.01, "t = {}", hit.t);
    let _ = box_body;
}

#[test]
fn cast_sphere_respects_layer_filter() {
    let (world, ..) = world_with_shapes();
    let ray = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    // Nothing interacts with layer 0 / mask 0.
    assert!(world
        .cast_sphere_filtered(1, 50, &ray, 2_000.0, 0, 0)
        .is_none());
    assert!(world
        .cast_sphere_filtered(1, 50, &ray, 2_000.0, 1, 0xFFFF)
        .is_some());
}

#[test]
fn overlaps_box_is_exact_on_boxes_and_capsules() {
    let (world, box_body, sphere_body, capsule_body) = world_with_shapes();

    // Query box inside the box body.
    let hit = world.overlaps_box(1, [0, 0, 0], [10, 10, 10]);
    assert_eq!(hit.bodies, vec![box_body]);

    // Query box touching the box body only through its AABB: the box body is
    // axis aligned, so [90..130] on every axis overlaps [.. 100] -> hit.
    let hit = world.overlaps_box(1, [110, 110, 110], [20, 20, 20]);
    assert!(hit.bodies.contains(&box_body));
    // One axis clear of the box body.
    let hit = world.overlaps_box(1, [131, 110, 110], [20, 20, 20]);
    assert!(!hit.bodies.contains(&box_body));

    // Capsule body at y = 1000, half height 300, radius 100: its envelope is
    // x/z in [-100, 100], y in [600, 1400]. A query box at (85, 1385, 0)
    // half 15 spans [70..100] x [1370..1400]: inside the envelope, but the
    // nearest point of the segment top (0, 1300, 0) is 70 mm in x and 70 mm in
    // y away -> 98.99 mm < 100 -> still touching. Move it out to (100, 1395, 0)
    // half 15: the box is [85..115] x [1380..1410], still inside the envelope
    // corner, but the corner (85, 1380) is 80 in x and 80 in y from the cap ->
    // 113.1 mm > 100 -> a miss even though the AABBs overlap.
    let hit = world.overlaps_box(1, [85, 1_385, 0], [15, 15, 15]);
    assert!(hit.bodies.contains(&capsule_body));
    let hit = world.overlaps_box(1, [100, 1_395, 0], [15, 15, 15]);
    assert!(!hit.bodies.contains(&capsule_body));

    // Sphere-equivalent capsule body at (1000, 0, 0) radius 150: a query box
    // half 10 centred at (1140, 0, 0) has its nearest face 130 from the centre
    // -> hit; the same box in the envelope corner (1140, 140, 140) has its
    // nearest point 130*sqrt(3) = 225.2 away -> a miss even though the AABBs
    // overlap.
    assert!(world
        .overlaps_box(1, [1_140, 0, 0], [10, 10, 10])
        .bodies
        .contains(&sphere_body));
    assert!(!world
        .overlaps_box(1, [1_140, 140, 140], [10, 10, 10])
        .bodies
        .contains(&sphere_body));

    // Static box at (2000, 0, 0) half 100.
    assert_eq!(
        world.overlaps_box(1, [1_950, 0, 0], [10, 10, 10]).statics,
        vec![1]
    );

    // Negative half extent and unknown zones find nothing.
    assert!(world.overlaps_box(1, [0, 0, 0], [10, -1, 10]).is_empty());
    assert!(world.overlaps_box(9, [0, 0, 0], [10, 10, 10]).is_empty());

    // Layer filter: nothing reacts to layer 0 / mask 0.
    assert!(world
        .overlaps_box_filtered(1, [0, 0, 0], [2_500, 2_500, 2_500], 0, 0)
        .is_empty());
    let all = world.overlaps_box_filtered(1, [0, 0, 0], [2_500, 2_500, 2_500], 1, 0xFFFF);
    assert!(all.bodies.contains(&box_body));
    assert!(all.bodies.contains(&capsule_body));
    assert!(!all.statics.is_empty());
}

#[test]
fn cast_capsule_sweeps_its_segment_and_radius() {
    let mut world = World::new(2_000);
    // Floor static: top face at y = 0.
    world.add_static(1, Aabb::new([-5_000, -200, -5_000], [5_000, 0, 5_000]));
    let floor_ray = Ray::new([0, 1_000, 0], [0.0, -1.0, 0.0]);
    // Capsule radius 100, half height 300: its foot is 400 below the centre,
    // so it touches when the centre reaches y = 400 -> t = 600.
    let query = Capsule::new(100, 300);
    let hit = world
        .cast_capsule(1, query, &floor_ray, 1_000.0)
        .expect("hits floor");
    assert_eq!(hit.target, HitTarget::Static(1));
    assert!((hit.t - 600.0).abs() < 0.01, "t = {}", hit.t);
    assert!(world.cast_capsule(1, query, &floor_ray, 599.0).is_none());
    // Starting inside the floor reports 0.
    let inside = Ray::new([0, -100, 0], [0.0, -1.0, 0.0]);
    assert_eq!(world.cast_capsule(1, query, &inside, 100.0).unwrap().t, 0.0);

    // Against the rounded box corner: static box [0, 200]^3, capsule half 100
    // radius 50 centred at y = 250 (its segment spans 150..350, reaching into
    // the box's extended y range [-100, 300]). Moving along -x from x = 500,
    // it rounds the edge at x = 200 with its radius -> touch at x = 250, t = 250.
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([0, 0, 0], [200, 200, 200]));
    let ray = Ray::new([500, 250, 100], [-1.0, 0.0, 0.0]);
    let hit = world
        .cast_capsule(1, Capsule::new(50, 100), &ray, 1_000.0)
        .expect("hits rounded edge");
    assert!((hit.t - 250.0).abs() < 0.01, "t = {}", hit.t);

    // Against bodies: the box body at the origin is reached when the centre
    // is at x = -100 - 100 = -200 -> t = 300 from x = -500.
    let (world, box_body, _, capsule_body) = world_with_shapes();
    let ray = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world
        .cast_capsule(1, Capsule::new(100, 200), &ray, 2_000.0)
        .expect("hits box");
    assert_eq!(hit.target, HitTarget::Body(box_body));
    assert!((hit.t - 300.0).abs() < 0.01, "t = {}", hit.t);

    // Capsule body at (0, 1000, 0) radius 100 half 300: the Minkowski sum of
    // the two vertical segments is half height 300 + 100 = 400 and radius
    // 100 + 50 = 150, so its top is 1000 + 400 + 150 = 1550. Casting down from
    // y = 2000 touches at t = 450.
    let ray = Ray::new([0, 2_000, 0], [0.0, -1.0, 0.0]);
    let hit = world
        .cast_capsule(1, Capsule::new(50, 100), &ray, 2_000.0)
        .expect("hits capsule");
    assert_eq!(hit.target, HitTarget::Body(capsule_body));
    assert!((hit.t - 450.0).abs() < 0.01, "t = {}", hit.t);

    // Invalid inputs find nothing.
    assert!(world
        .cast_capsule(
            1,
            Capsule {
                radius_mm: -1,
                half_height_mm: 0
            },
            &ray,
            1_000.0
        )
        .is_none());
    assert!(world
        .cast_capsule(1, Capsule::new(100, 0), &ray, -1.0)
        .is_none());
    assert!(world
        .cast_capsule_filtered(1, Capsule::new(100, 100), &ray, 2_000.0, 0, 0)
        .is_none());
    assert!(world
        .cast_capsule_filtered(1, Capsule::new(100, 100), &ray, 2_000.0, 1, 0xFFFF)
        .is_some());
}

#[test]
fn cast_box_sweeps_half_extents_exactly() {
    let mut world = World::new(2_000);
    // Floor static: top face at y = 0.
    world.add_static(1, Aabb::new([-5_000, -200, -5_000], [5_000, 0, 5_000]));
    // Box half [100, 50, 100] cast down from y = 500: touches when its bottom
    // reaches y = 0, i.e. centre at y = 50 -> t = 450.
    let ray = Ray::new([0, 500, 0], [0.0, -1.0, 0.0]);
    let hit = world.cast_box(1, [100, 50, 100], &ray, 1_000.0).unwrap();
    assert_eq!(hit.target, HitTarget::Static(1));
    assert!((hit.t - 450.0).abs() < 0.01, "t = {}", hit.t);
    assert!(world.cast_box(1, [100, 50, 100], &ray, 449.0).is_none());
    // Touching at the start reports 0.
    let inside = Ray::new([0, 20, 0], [0.0, -1.0, 0.0]);
    assert_eq!(
        world.cast_box(1, [100, 50, 100], &inside, 100.0).unwrap().t,
        0.0
    );

    // Against the rounded capsule corner: box [0, 200]^3 and a box half
    // [50, 100, 50] moving along -x at y = 250. The static box's y range grows
    // by the moving box's y half (100) to [-100, 300]; y = 250 sits inside,
    // so touch at x = 200 + 50 = 250 -> t = 250 from x = 500.
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([0, 0, 0], [200, 200, 200]));
    let ray = Ray::new([500, 250, 100], [-1.0, 0.0, 0.0]);
    let hit = world.cast_box(1, [50, 100, 50], &ray, 1_000.0).unwrap();
    assert!((hit.t - 250.0).abs() < 0.01, "t = {}", hit.t);

    // Box versus capsule body: capsule at (0, 1000, 0) radius 100 half 300 has
    // its top at 1000 + 300 + 100 = 1400. A box half [50, 100, 50] cast down
    // from y = 2000 touches when its bottom (centre - 100) reaches 1400 ->
    // centre at 1500 -> t = 500.
    let (world, box_body, _, capsule_body) = world_with_shapes();
    let ray = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.cast_box(1, [50, 50, 50], &ray, 2_000.0).unwrap();
    assert_eq!(hit.target, HitTarget::Body(box_body));
    assert!((hit.t - 350.0).abs() < 0.01, "t = {}", hit.t);
    let ray = Ray::new([0, 2_000, 0], [0.0, -1.0, 0.0]);
    let hit = world.cast_box(1, [50, 100, 50], &ray, 2_000.0).unwrap();
    assert_eq!(hit.target, HitTarget::Body(capsule_body));
    assert!((hit.t - 500.0).abs() < 0.01, "t = {}", hit.t);

    // Zero half extents behave like a point (AABB) cast.
    let ray = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.cast_box(1, [0, 0, 0], &ray, 2_000.0).unwrap();
    assert_eq!(hit.target, HitTarget::Body(box_body));
    assert!((hit.t - 400.0).abs() < 0.01, "t = {}", hit.t);

    // A body wins a tie against a static at the same distance.
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([100, -100, -100], [200, 100, 100]));
    let body = world.spawn(1, cube([0, 0, 0], 100), [0; 3], 1);
    let ray = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.cast_box(1, [0, 0, 0], &ray, 1_000.0).unwrap();
    assert_eq!(hit.target, HitTarget::Body(body));
    assert!((hit.t - 400.0).abs() < 0.01, "t = {}", hit.t);

    // Negative half extent finds nothing; layer filter applies.
    assert!(world.cast_box(1, [10, -1, 10], &ray, 1_000.0).is_none());
    assert!(world
        .cast_box_filtered(1, [50, 50, 50], &ray, 1_000.0, 0, 0)
        .is_none());
    assert!(world
        .cast_box_filtered(1, [50, 50, 50], &ray, 1_000.0, 1, 0xFFFF)
        .is_some());
}
