//! M1.124: a sphere rolls on a static support, not only on a moving platform.
//!
//! The contact geometry is a static top (box or capsule cap); the surface
//! velocity is zero, so the M1.123 tangential impulse turns sliding into
//! rolling and lets an existing spin push the sphere across the floor.

use trit_spatial::{Aabb, Capsule};
use trit_world::{World, IDENTITY_ORIENTATION_Q30, SCENE_VERSION};

fn box_floor(world: &mut World) -> u64 {
    world.add_static(1, Aabb::new([-5_000, -200, -5_000], [5_000, 0, 5_000]))
}

fn sphere(world: &mut World, center: [i64; 3], velocity: [i64; 3]) -> u64 {
    world.spawn_capsule_filtered(1, center, Capsule::new(100, 0), velocity, 1, 1, u16::MAX)
}

#[test]
fn sliding_on_a_static_floor_becomes_rolling() {
    let mut world = World::new(1_000);
    let floor = box_floor(&mut world);
    assert_eq!(world.static_rolling_grip(floor), Some(1_000));
    let body = sphere(&mut world, [0, 100, 0], [1_000, 0, 0]);

    world.tick(100_000_000);

    let body = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(body.velocity_mm_s, [715, 0, 0]);
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, -7_125]);
    assert!(
        body.orientation_q30[2] < -100_000_000,
        "the sphere must roll: {:?}",
        body.orientation_q30
    );
}

#[test]
fn an_existing_spin_pushes_a_sphere_across_a_static_floor() {
    let mut world = World::new(1_000);
    box_floor(&mut world);
    let body = sphere(&mut world, [0, 100, 0], [0; 3]);
    assert!(world.set_body_spin(1, body, [0, 0, -5_000]));

    world.tick(100_000_000);
    world.tick(100_000_000);

    let body = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert!(
        (10..=20).contains(&body.center_mm[0]),
        "the spin rolls the sphere forward: {:?}",
        body.center_mm
    );
    assert!(body.velocity_mm_s[0] > 100, "{:?}", body.velocity_mm_s);
    assert!(
        body.angular_velocity_mrad_s[2] < -1_000,
        "{:?}",
        body.angular_velocity_mrad_s
    );
}

#[test]
fn a_frictionless_static_floor_leaves_the_sphere_sliding() {
    let mut world = World::new(1_000);
    let floor = box_floor(&mut world);
    assert!(world.set_static_rolling_grip(1, floor, 0));
    let body = sphere(&mut world, [0, 100, 0], [1_000, 0, 0]);

    world.tick(100_000_000);

    let body = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(body.velocity_mm_s, [1_000, 0, 0]);
    assert_eq!(body.angular_velocity_mrad_s, [0; 3]);
    assert_eq!(body.orientation_q30, IDENTITY_ORIENTATION_Q30);
}

#[test]
fn a_static_capsule_cap_also_turns_sliding_into_rolling() {
    let mut world = World::new(1_000);
    let cap = world.add_static_capsule_asset(1, [0, 500, 0], Capsule::new(200, 100), 0);
    let body = sphere(&mut world, [0, 900, 0], [1_000, 0, 0]);

    world.tick(100_000_000);

    assert_eq!(world.static_rolling_grip(cap), Some(1_000));
    let body = world
        .zone(1)
        .and_then(|zone| zone.body(body))
        .expect("body");
    assert_eq!(body.velocity_mm_s, [715, 0, 0]);
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, -7_125]);
}

#[test]
fn scene_version_twelve_keeps_the_static_rolling_grip() {
    assert_eq!(SCENE_VERSION, 20);
    let mut world = World::new(2_000);
    let floor = box_floor(&mut world);
    assert!(world.set_static_rolling_grip(1, floor, 600));

    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 20\n"), "{text}");
    assert!(text.contains("box grip:600"), "{text}");

    let loaded = World::from_scene_text(&text).expect("v10 loads");
    assert_eq!(loaded.static_rolling_grip(floor), Some(600));
    assert_eq!(loaded.to_scene_text(), text);
}

#[test]
fn a_version_nine_static_line_defaults_to_full_grip() {
    let old = "trit-world 9\ncell_mm 2000\nticks 0\nnext 1 2 1\n\
static 1 1 -5000 -200 -5000 5000 0 5000 1 65535 0 box\nend\n";
    let mut world = World::from_scene_text(old).expect("v9 loads");
    assert_eq!(world.static_rolling_grip(1), Some(1_000));
    let upgraded = world.to_scene_text();
    assert!(upgraded.starts_with("trit-world 20\n"), "{upgraded}");
    assert!(upgraded.contains("box grip:1000"), "{upgraded}");
    world.tick(100_000_000);
}

#[test]
fn static_grip_clamps_and_the_parser_rejects_overflow() {
    let mut world = World::new(2_000);
    let floor = box_floor(&mut world);
    assert!(world.set_static_rolling_grip(1, floor, 4_000));
    assert_eq!(world.static_rolling_grip(floor), Some(1_000));
    assert!(!world.set_static_rolling_grip(1, 99, 500));

    let text = world.to_scene_text().replace("grip:1000", "grip:1001");
    let error = World::from_scene_text(&text).expect_err("grip over 1000");
    assert!(
        format!("{error}").contains("exceeds 1000"),
        "unexpected error: {error}"
    );
}
