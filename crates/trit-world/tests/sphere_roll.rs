//! M1.122: a sphere is the first shape that can really spin.
//!
//! The collider is a capsule with `half_height_mm == 0`; a sphere is
//! rotationally symmetric, so the orientation does not describe a shape the
//! solver cannot handle. Boxes and segmented capsules stay at identity.

use trit_spatial::{Aabb, Capsule};
use trit_world::{World, IDENTITY_ORIENTATION_Q30, QUAT_ONE, SCENE_VERSION};

fn free_sphere(world: &mut World, center: [i64; 3], radius: i64) -> (u64, u64) {
    let body = world.spawn_capsule_filtered(
        1,
        center,
        Capsule::new(radius, 0),
        [0; 3],
        1,
        0x0001,
        u16::MAX,
    );
    (1, body)
}

#[test]
fn a_free_sphere_integrates_its_spin_into_orientation() {
    let mut world = World::new(2_000);
    let (zone, body) = free_sphere(&mut world, [0, 1_000, 0], 100);
    assert!(world.set_body_spin(zone, body, [0, 0, 5_000]));

    world.tick(100_000_000);

    let body = world.zone(zone).and_then(|z| z.body(body)).expect("body");
    assert_eq!(body.prev_orientation_q30, IDENTITY_ORIENTATION_Q30);
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, 5_000]);
    assert!(
        body.orientation_q30[2] > 200_000_000,
        "a positive z spin must turn the local x axis toward +y: {:?}",
        body.orientation_q30
    );
    assert!(
        body.orientation_q30[3] > 1_000_000_000,
        "quarter-turn keeps w positive: {:?}",
        body.orientation_q30
    );
}

#[test]
fn a_box_and_a_segmented_capsule_accept_spin_and_tumble() {
    let mut world = World::new(2_000);
    let box_id = world.spawn(1, Aabb::cube([0, 100, 0], 100), [0; 3], 1);
    assert!(world.set_body_spin(1, box_id, [0, 0, 1_000]));
    assert_eq!(world.body_spin(1, box_id), Some([0, 0, 1_000]));
    let capsule_id = world.spawn_capsule_filtered(
        1,
        [500, 500, 0],
        Capsule::new(100, 100),
        [0; 3],
        1,
        0x0001,
        u16::MAX,
    );
    assert!(world.set_body_spin(1, capsule_id, [0, 0, 1_000]));
    assert_eq!(world.body_spin(1, capsule_id), Some([0, 0, 1_000]));

    world.tick(100_000_000);
    let cube = world.zone(1).unwrap().body(box_id).unwrap();
    assert_eq!(cube.angular_velocity_mrad_s, [0, 0, 1_000]);
    assert!(
        cube.orientation_q30[2] > 40_000_000,
        "a spinning box integrates its orientation: {:?}",
        cube.orientation_q30
    );
    let pill = world.zone(1).unwrap().body(capsule_id).unwrap();
    assert!(
        pill.orientation_q30[2] > 40_000_000,
        "a spinning capsule integrates its orientation: {:?}",
        pill.orientation_q30
    );
}

#[test]
fn a_sphere_on_a_moving_capsule_platform_rolls_with_its_carry() {
    let mut world = World::new(1_000);
    let platform = world.add_capsule_platform(
        1,
        [0, 500, 0],
        Capsule::new(200, 100),
        [500, 0, 0],
        2,
        u16::MAX,
    );
    assert!(world.set_platform_friction(platform, 1_000));
    let (zone, body) = free_sphere(&mut world, [0, 900, 0], 100);

    world.tick(100_000_000);

    let body = world.zone(zone).and_then(|z| z.body(body)).expect("body");
    assert!(
        (45..=55).contains(&body.center_mm[0]),
        "full friction carries the sphere 50 mm: {:?}",
        body.center_mm
    );
    assert_eq!(body.support_velocity_mm_s, [500, 0, 0]);
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, -5_000]);
    assert!(
        body.orientation_q30[2] < -200_000_000,
        "the sphere must roll, not slide: {:?}",
        body.orientation_q30
    );
}

#[test]
fn a_frictionless_platform_leaves_the_sphere_still_and_unrotated() {
    let mut world = World::new(1_000);
    let platform = world.add_capsule_platform(
        1,
        [0, 500, 0],
        Capsule::new(200, 100),
        [500, 0, 0],
        2,
        u16::MAX,
    );
    assert!(world.set_platform_friction(platform, 0));
    let (zone, body) = free_sphere(&mut world, [0, 900, 0], 100);

    world.tick(100_000_000);

    let body = world.zone(zone).and_then(|z| z.body(body)).expect("body");
    assert_eq!(body.center_mm[0], 0);
    assert_eq!(body.support_velocity_mm_s, [0; 3]);
    assert_eq!(body.angular_velocity_mrad_s, [0; 3]);
    assert_eq!(body.orientation_q30, IDENTITY_ORIENTATION_Q30);
}

#[test]
fn scene_version_twelve_keeps_a_rolling_sphere() {
    assert_eq!(SCENE_VERSION, 18);
    let mut world = World::new(2_000);
    let (zone, body) = free_sphere(&mut world, [0, 1_000, 0], 100);
    assert!(world.set_body_spin(zone, body, [0, 0, 5_000]));
    world.tick(100_000_000);

    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 18\n"), "{text}");
    assert!(text.contains("sphere:100 spin:0:0:5000 quat:"), "{text}");

    let loaded = World::from_scene_text(&text).expect("v8 loads");
    let before = world.zone(zone).unwrap().body(body).unwrap();
    let after = loaded.zone(zone).and_then(|z| z.body(body)).expect("body");
    assert_eq!(after.shape, before.shape);
    assert_eq!(after.orientation_q30, before.orientation_q30);
    assert_eq!(after.prev_orientation_q30, before.orientation_q30);
    assert_eq!(after.angular_velocity_mrad_s, [0, 0, 5_000]);
    assert_eq!(loaded.to_scene_text(), text);
}

#[test]
fn a_scene_line_keeps_spin_and_orientation_on_a_box() {
    let text = "trit-world 14\ncell_mm 2000\nticks 0\nnext 2 1 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0 0 box spin:0:0:1000 quat:0:0:0:1073741824\nend\n";
    let world = World::from_scene_text(text).expect("v14 allows box spin");
    let body = world.zone(1).unwrap().body(1).unwrap();
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, 1_000]);
    assert_eq!(body.shape, trit_world::Shape::Box);
    assert_eq!(world.to_scene_text().lines().next(), Some("trit-world 18"));
}

#[test]
fn a_scene_line_rejects_a_non_unit_quaternion() {
    let text = "trit-world 10\ncell_mm 2000\nticks 0\nnext 2 1 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0 0 sphere:100 spin:0:0:0 quat:0:0:0:1\nend\n";
    let error = World::from_scene_text(text).expect_err("short quaternion");
    assert!(
        format!("{error}").contains("not unit length"),
        "unexpected error: {error}"
    );
}

#[test]
fn the_identity_quaternion_is_one_in_q30() {
    assert_eq!(IDENTITY_ORIENTATION_Q30, [0, 0, 0, QUAT_ONE]);
}
