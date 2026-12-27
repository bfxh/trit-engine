//! Capsules are a real body shape, and scene v8 keeps it.

use trit_spatial::{Aabb, Capsule, Shape};
use trit_world::{World, SCENE_VERSION};

fn floor() -> World {
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([-5_000, -500, -5_000], [5_000, 0, 5_000]));
    world
}

#[test]
fn a_world_capsule_falls_onto_its_hemisphere() {
    let mut world = floor();
    let body = world.spawn_capsule_filtered(
        1,
        [0, 1_500, 0],
        Capsule::new(150, 300),
        [0, -20_000, 0],
        1,
        0x0001,
        u16::MAX,
    );
    for _ in 0..120 {
        world.tick(1_000_000_000 / 120);
    }
    let body = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(body.shape, Shape::Capsule(Capsule::new(150, 300)));
    assert_eq!(body.half_mm, [150, 450, 150], "half mirrors the capsule");
    assert_eq!(body.aabb().min[1], 1, "{:?}", body.aabb());
    assert_eq!(body.aabb().max[1], 901, "{:?}", body.aabb());
}

#[test]
fn scene_version_twelve_round_trips_a_capsule() {
    assert_eq!(SCENE_VERSION, 19);
    let mut world = floor();
    let body = world.spawn_capsule_filtered(
        1,
        [0, 451, 0],
        Capsule::new(150, 300),
        [0, 0, 0],
        1,
        0x0001,
        u16::MAX,
    );
    world.tick(1_000_000_000 / 120);
    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 19\n"), "{text}");
    assert!(
        text.contains("capsule:150:300 spin:0:0:0 quat:0:0:0:1073741824"),
        "{text}"
    );

    let loaded = World::from_scene_text(&text).expect("v5 loads");
    let loaded_body = loaded
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(loaded_body.shape, Shape::Capsule(Capsule::new(150, 300)));
    assert_eq!(
        loaded_body.aabb(),
        world.zone(1).unwrap().body(body).unwrap().aabb()
    );
    assert_eq!(loaded.to_scene_text(), text);
}

#[test]
fn an_old_body_line_is_still_a_box() {
    let text = "trit-world 3\ncell_mm 2000\nticks 0\nnext 2 1 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0 0\nend\n";
    let world = World::from_scene_text(text).expect("v3 loads");
    let body = world.zone(1).and_then(|zone| zone.body(1)).expect("body");
    assert_eq!(body.shape, Shape::Box);
}

#[test]
fn a_capsule_token_must_agree_with_the_half_extents() {
    let text = "trit-world 4\ncell_mm 2000\nticks 0\nnext 2 1 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0 0 capsule:150:300\nend\n";
    let error = World::from_scene_text(text).expect_err("mismatched extents");
    assert!(
        format!("{error}").contains("does not match half extents"),
        "{error}"
    );
}
