//! M1.123: a platform's horizontal motion can pull a sphere into its own
//! velocity and spin, and an existing spin can push the sphere back. This is
//! the first place rolling changes translation instead of only drawing a spin.

use trit_spatial::{Aabb, Capsule};
use trit_world::{World, IDENTITY_ORIENTATION_Q30};

fn sphere(world: &mut World, center: [i64; 3], radius: i64) -> u64 {
    world.spawn_capsule_filtered(1, center, Capsule::new(radius, 0), [0; 3], 1, 1, u16::MAX)
}

fn box_platform(world: &mut World, velocity_mm_s: [i64; 3]) -> u64 {
    world.add_platform(
        1,
        Aabb::new([-500, 100, -500], [500, 200, 500]),
        velocity_mm_s,
        2,
        u16::MAX,
    )
}

#[test]
fn a_gripped_sphere_keeps_the_platform_position_but_gets_a_contact_impulse() {
    let mut world = World::new(1_000);
    let platform = box_platform(&mut world, [500, 0, 0]);
    assert!(world.set_platform_rolling_grip(platform, 1_000));
    let body = sphere(&mut world, [0, 300, 0], 100);

    world.tick(100_000_000);

    let body = world.zone(1).and_then(|z| z.body(body)).expect("body");
    assert!(
        (45..=55).contains(&body.center_mm[0]),
        "the platform carries the sphere 50 mm: {:?}",
        body.center_mm
    );
    assert_eq!(body.velocity_mm_s, [142, 0, 0]);
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, 3_550]);
    assert_eq!(body.support_velocity_mm_s, [0; 3]);
    assert!(
        body.orientation_q30[2] > 150_000_000,
        "the impulse spins the sphere: {:?}",
        body.orientation_q30
    );
}

#[test]
fn a_half_grip_impulse_leaves_half_the_slip() {
    let mut world = World::new(1_000);
    let platform = box_platform(&mut world, [500, 0, 0]);
    assert!(world.set_platform_rolling_grip(platform, 500));
    let body = sphere(&mut world, [0, 300, 0], 100);

    world.tick(100_000_000);

    let body = world.zone(1).and_then(|z| z.body(body)).expect("body");
    assert!(
        (45..=55).contains(&body.center_mm[0]),
        "the residual carry still covers the platform delta: {:?}",
        body.center_mm
    );
    assert_eq!(body.velocity_mm_s, [71, 0, 0]);
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, 1_775]);
}

#[test]
fn a_half_friction_platform_limits_the_impulse_without_squaring_it() {
    let mut world = World::new(1_000);
    let platform = box_platform(&mut world, [500, 0, 0]);
    assert!(world.set_platform_friction(platform, 500));
    assert!(world.set_platform_rolling_grip(platform, 1_000));
    let body = sphere(&mut world, [0, 300, 0], 100);

    world.tick(100_000_000);

    let body = world.zone(1).and_then(|z| z.body(body)).expect("body");
    assert!(
        (45..=55).contains(&body.center_mm[0]),
        "the residual carry still covers the platform delta: {:?}",
        body.center_mm
    );
    assert_eq!(body.velocity_mm_s, [71, 0, 0]);
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, 1_775]);
}

#[test]
fn a_vertical_lift_is_still_carried_and_does_not_launch_the_sphere() {
    let mut world = World::new(1_000);
    let platform = box_platform(&mut world, [0, 500, 0]);
    assert!(world.set_platform_rolling_grip(platform, 1_000));
    let body = sphere(&mut world, [0, 300, 0], 100);

    world.tick(100_000_000);

    let body = world.zone(1).and_then(|z| z.body(body)).expect("body");
    assert!(
        (350..=351).contains(&body.center_mm[1]),
        "the lift carries the sphere without vertical velocity: {:?}",
        body.center_mm
    );
    assert_eq!(body.velocity_mm_s, [0; 3]);
    assert_eq!(body.support_velocity_mm_s, [0; 3]);
    assert_eq!(body.angular_velocity_mrad_s, [0; 3]);
    assert_eq!(body.orientation_q30, IDENTITY_ORIENTATION_Q30);
}

#[test]
fn a_gripped_sphere_rolls_on_a_capsule_cap_too() {
    let mut world = World::new(1_000);
    let platform = world.add_capsule_platform(
        1,
        [0, 500, 0],
        Capsule::new(200, 100),
        [500, 0, 0],
        2,
        u16::MAX,
    );
    assert!(world.set_platform_rolling_grip(platform, 1_000));
    let body = sphere(&mut world, [0, 900, 0], 100);

    world.tick(100_000_000);

    let body = world.zone(1).and_then(|z| z.body(body)).expect("body");
    assert!(
        (45..=55).contains(&body.center_mm[0]),
        "the sphere follows the cap: {:?}",
        body.center_mm
    );
    assert_eq!(body.velocity_mm_s, [142, 0, 0]);
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, 3_550]);
    assert_eq!(body.support_velocity_mm_s, [0; 3]);
}

#[test]
fn an_existing_spin_pushes_a_sphere_across_a_stationary_platform() {
    let mut world = World::new(1_000);
    let platform = box_platform(&mut world, [0; 3]);
    assert!(world.set_platform_rolling_grip(platform, 1_000));
    let body = sphere(&mut world, [0, 300, 0], 100);
    assert!(world.set_body_spin(1, body, [0, 0, -5_000]));

    world.tick(100_000_000);

    let body = world.zone(1).and_then(|z| z.body(body)).expect("body");
    assert!(
        (10..=20).contains(&body.center_mm[0]),
        "the spin rolls the sphere forward: {:?}",
        body.center_mm
    );
    assert_eq!(body.velocity_mm_s, [142, 0, 0]);
    assert_eq!(body.angular_velocity_mrad_s, [0, 0, -1_450]);
    assert_eq!(body.support_velocity_mm_s, [0; 3]);
    assert!(
        body.orientation_q30[2] < -50_000_000,
        "the remaining spin is visible: {:?}",
        body.orientation_q30
    );
}

#[test]
fn scene_version_twelve_keeps_the_rolling_grip() {
    let mut world = World::new(2_000);
    let platform = box_platform(&mut world, [0; 3]);
    assert!(world.set_platform_rolling_grip(platform, 600));

    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 14\n"), "{text}");
    assert!(text.contains("friction:1000 grip:600"), "{text}");
    let loaded = World::from_scene_text(&text).expect("v9 loads");
    assert_eq!(
        loaded
            .platform(platform)
            .expect("platform")
            .rolling_grip_permille,
        600
    );
    assert_eq!(loaded.to_scene_text(), text);
}

#[test]
fn rolling_grip_setter_clamps_and_the_parser_rejects_overflow() {
    let mut world = World::new(2_000);
    let platform = box_platform(&mut world, [0; 3]);
    assert!(world.set_platform_rolling_grip(platform, 4_000));
    assert_eq!(
        world
            .platform(platform)
            .expect("platform")
            .rolling_grip_permille,
        1_000
    );

    let text = world.to_scene_text().replace("grip:1000", "grip:1001");
    let error = World::from_scene_text(&text).expect_err("grip over 1000");
    assert!(
        format!("{error}").contains("exceeds 1000"),
        "unexpected error: {error}"
    );
}
