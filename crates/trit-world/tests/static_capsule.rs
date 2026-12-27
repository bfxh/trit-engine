use trit_spatial::{Aabb, Capsule, Ray, Shape};
use trit_world::{HitTarget, World};

#[test]
fn a_static_capsule_round_trips_scene_version_twelve() {
    let mut world = World::new(1_000);
    let id = world.add_static_capsule_asset(1, [1_000, 1_000, 0], Capsule::new(200, 300), 7);
    assert_eq!(id, 1);

    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 20\n"), "{text}");
    assert!(
        text.contains("static 1 1 800 500 -200 1200 1500 200 1 65535 7 capsule:200:300 grip:1000"),
        "{text}"
    );

    let back = World::from_scene_text(&text).expect("parse");
    let wall = &back.zones()[0].statics()[0];
    assert_eq!(wall.id(), 1);
    assert_eq!(wall.shape(), Shape::Capsule(Capsule::new(200, 300)));
    assert_eq!(back.static_asset(1), Some(7));
    assert_eq!(back.to_scene_text(), text);
}

#[test]
fn a_static_capsule_is_not_a_box_for_queries() {
    let mut world = World::new(1_000);
    world.add_static_capsule_asset(1, [0, 0, 0], Capsule::new(100, 100), 0);

    // The box sits inside the capsule's envelope corner but outside the sphere.
    let corner = Aabb::new([65, 180, -10], [95, 210, 10]);
    assert!(corner.overlaps(&Capsule::new(100, 100).aabb([0, 0, 0])));
    assert!(world.overlaps(1, corner).is_empty());

    // Same line: the envelope sees it, the capsule does not.
    let ray = Ray::new([150, 100, 0], [-1.0, 1.0, 0.0]);
    assert_eq!(world.raycast(1, &ray, 1_000.0), None);
    assert_eq!(world.raycast_filtered(1, &ray, 1_000.0, 0, u16::MAX), None);

    let side = Ray::new([-500, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world.raycast(1, &side, 1_000.0).expect("side hit");
    assert_eq!(hit.target, HitTarget::Static(1));
    assert!((hit.t - 400.0).abs() < 1e-3, "{}", hit.t);
}

#[test]
fn a_static_capsule_stops_a_body_and_rejects_a_shape_change() {
    let mut world = World::new(2_000);
    world.add_static_capsule_asset(1, [3_000, 450, 0], Capsule::new(200, 300), 0);
    let body = world.spawn_capsule_filtered(
        1,
        [0, 450, 0],
        Capsule::new(150, 300),
        [60_000, 0, 0],
        1,
        1,
        u16::MAX,
    );
    for _ in 0..90 {
        world.tick(16_666_667);
    }
    let body = world.zones()[0].body(body).expect("body");
    assert!(
        (2_750..=2_850).contains(&body.aabb().max[0]),
        "{:?}",
        body.aabb()
    );
    // A different envelope would have to turn the capsule into a box; the
    // translation path is covered in capsule_platform.rs.
    assert!(!world.move_static(1, 1, Aabb::new([0, 0, -100], [100, 100, 100])));
}
