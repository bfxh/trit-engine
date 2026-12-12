use trit_spatial::{Aabb, Capsule, Ray};

#[test]
fn a_capsule_ray_can_miss_the_envelope_at_its_rounded_corner() {
    let capsule = Capsule::new(100, 100);
    let aabb = capsule.aabb([0, 0, 0]);
    let ray = Ray::new([150, 100, 0], [-1.0, 1.0, 0.0]);
    // The line x + y = 250 crosses the box corner but stays outside the sphere.
    assert!(ray.hit(&aabb).is_some(), "the envelope does see the ray");
    assert_eq!(capsule.ray_hit([0, 0, 0], &ray), None);
}

#[test]
fn a_capsule_ray_hits_its_side_at_the_radius() {
    let capsule = Capsule::new(100, 100);
    let ray = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    let t = capsule.ray_hit([0, 0, 0], &ray).expect("side hit");
    assert!((t - 400.0).abs() < 1e-3, "{t}");
}

#[test]
fn a_box_in_the_rounded_corner_does_not_overlap_the_capsule() {
    let capsule = Capsule::new(100, 100);
    let corner = Aabb::new([65, 180, -10], [95, 210, 10]);
    assert!(capsule.aabb([0, 0, 0]).overlaps(&corner));
    assert!(!capsule.overlaps_aabb([0, 0, 0], &corner));
    let side = Aabb::new([65, 100, -10], [95, 130, 10]);
    assert!(capsule.overlaps_aabb([0, 0, 0], &side));
}

#[test]
fn contains_point_follows_the_rounded_cap() {
    let capsule = Capsule::new(100, 100);
    assert!(capsule.contains_point([0, 0, 0], [0, 190, 0]));
    assert!(!capsule.contains_point([0, 0, 0], [90, 190, 0]));
}

#[test]
fn two_capsules_overlap_by_their_segment_distance() {
    let a = Capsule::new(100, 100);
    let b = Capsule::new(100, 100);
    // Envelopes overlap at (90..100, 180..200), but the segments are
    // sqrt(180^2 + 90^2) = 201.2 mm apart.
    let corner = [180, 290, 0];
    assert!(a.aabb([0, 0, 0]).overlaps(&b.aabb(corner)));
    assert!(!a.overlaps_capsule([0, 0, 0], &b, corner));

    let touching = [170, 270, 0];
    assert!(a.overlaps_capsule([0, 0, 0], &b, touching));
}
