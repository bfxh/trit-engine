//! Integer angular dynamics: inertia tensor, angular impulses, orientation
//! integration for boxes and capsules, and static-surface grip response.

use trit_world::{Aabb, Capsule, World, IDENTITY_ORIENTATION_Q30, QUAT_ONE};

fn cube(center: [i64; 3], half: [i64; 3]) -> Aabb {
    Aabb::new(
        [
            center[0] - half[0],
            center[1] - half[1],
            center[2] - half[2],
        ],
        [
            center[0] + half[0],
            center[1] + half[1],
            center[2] + half[2],
        ],
    )
}

fn floor(world: &mut World) -> u64 {
    world.add_static(1, Aabb::new([-50_000, -500, -50_000], [50_000, 0, 50_000]))
}

fn body(world: &World, id: u64) -> trit_world::Body {
    *world.zone(1).and_then(|zone| zone.body(id)).expect("body")
}

#[test]
fn inertia_diagonal_matches_shape_formulas() {
    let mut world = World::new(2_000);
    let box_id = world.spawn(1, cube([0, 500, 0], [100, 200, 300]), [0; 3], 6);
    // m/3·(hy²+hz²), m/3·(hx²+hz²), m/3·(hx²+hy²)
    assert_eq!(
        world.body_inertia_diagonal(1, box_id),
        Some([260_000, 200_000, 100_000])
    );

    let ball = world.spawn_capsule_filtered(
        1,
        [2_000, 500, 0],
        Capsule::new(100, 0),
        [0; 3],
        10,
        1,
        u16::MAX,
    );
    assert_eq!(
        world.body_inertia_diagonal(1, ball),
        Some([40_000, 40_000, 40_000])
    );

    let pill = world.spawn_capsule_filtered(
        1,
        [4_000, 500, 0],
        Capsule::new(100, 200),
        [0; 3],
        14,
        1,
        u16::MAX,
    );
    // d = 3·200 + 2·100 = 800; Iy = 14·100²·(3000+800)/(10·800) = 66_500;
    // Ix = Iz = 14·(15·200·10⁴ + 20·200³ + 16·100³)/(20·800) = 180_250.
    assert_eq!(
        world.body_inertia_diagonal(1, pill),
        Some([180_250, 66_500, 180_250])
    );

    let wall = world.spawn(1, cube([0, -500, 0], [50, 50, 50]), [0; 3], 0);
    assert_eq!(world.body_inertia_diagonal(1, wall), Some([0; 3]));
    assert_eq!(world.body_inertia_diagonal(1, 999), None);
}

#[test]
fn angular_impulse_scales_with_each_axis_inertia() {
    let mut world = World::new(2_000);
    let box_id = world.spawn(1, cube([0, 500, 0], [100, 200, 300]), [0; 3], 6);

    assert!(world.apply_body_angular_impulse(1, box_id, [10_000, 0, 0]));
    // 1000·10_000/260_000 = 38.46 → 38.
    assert_eq!(world.body_spin(1, box_id), Some([38, 0, 0]));
    assert!(world.apply_body_angular_impulse(1, box_id, [0, 10_000, 0]));
    // 1000·10_000/200_000 = 50.
    assert_eq!(world.body_spin(1, box_id), Some([38, 50, 0]));
    assert!(world.apply_body_angular_impulse(1, box_id, [0, 0, 10_000]));
    // 1000·10_000/100_000 = 100: the short axis spins fastest.
    assert_eq!(world.body_spin(1, box_id), Some([38, 50, 100]));

    world.tick(100_000_000);
    let spun = body(&world, box_id);
    assert_eq!(spun.angular_velocity_mrad_s, [38, 50, 100]);
    assert_ne!(spun.orientation_q30, IDENTITY_ORIENTATION_Q30);
    assert_ne!(spun.prev_orientation_q30, spun.orientation_q30);

    let wall = world.spawn(1, cube([0, -500, 0], [50, 50, 50]), [0; 3], 0);
    assert!(!world.apply_body_angular_impulse(1, wall, [10_000, 0, 0]));
    assert!(!world.apply_body_angular_impulse(1, 999, [10_000, 0, 0]));
}

#[test]
fn off_centre_impulse_moves_and_tumbles_a_box() {
    let mut world = World::new(2_000);
    let box_id = world.spawn(1, cube([0, 500, 0], [100, 100, 100]), [0; 3], 2);

    // Centre kick: linear only.
    assert!(world.apply_body_impulse_at_point(1, box_id, [0, 0, 200], [0; 3]));
    assert_eq!(body(&world, box_id).velocity_mm_s, [0, 0, 100]);
    assert_eq!(world.body_spin(1, box_id), Some([0; 3]));

    // Same impulse at the bottom face: r × J = (-100, 0, 0) × (0, 0, 200)
    // = (-20_000, 0, 0); I_x = 2·(100²+100²)/3 = 13_333; Δω_x ≈ -1500.
    assert!(world.apply_body_impulse_at_point(1, box_id, [0, 0, 200], [0, -100, 0]));
    let hit = body(&world, box_id);
    assert_eq!(hit.velocity_mm_s, [0, 0, 200]);
    let spin = hit.angular_velocity_mrad_s;
    assert!(spin[0] < -1_400 && spin[0] > -1_600, "{spin:?}");
    assert_eq!(spin[1], 0);
    assert_eq!(spin[2], 0);

    world.tick(50_000_000);
    let tumbled = body(&world, box_id);
    assert!(
        tumbled.orientation_q30[0] < -10_000_000,
        "the bottom-face hit tips the box about -x: {:?}",
        tumbled.orientation_q30
    );

    let wall = world.spawn(1, cube([0, -500, 0], [50, 50, 50]), [0; 3], 0);
    assert!(!world.apply_body_impulse_at_point(1, wall, [0, 0, 200], [0, -100, 0]));
}

#[test]
fn free_box_spin_keeps_turning_across_ticks() {
    let mut world = World::new(2_000);
    let box_id = world.spawn(1, cube([0, 500, 0], [100, 100, 100]), [0; 3], 1);
    assert!(world.set_body_spin(1, box_id, [0, 0, 1_000]));

    world.tick(100_000_000);
    let first = body(&world, box_id);
    assert_eq!(first.prev_orientation_q30, IDENTITY_ORIENTATION_Q30);
    assert_eq!(first.angular_velocity_mrad_s, [0, 0, 1_000]);
    // 0.1 s at 1 rad/s = 0.1 rad → q_z ≈ sin(0.05) = 0.04998 → 53.7M in Q30.
    assert!(
        first.orientation_q30[2] > 40_000_000,
        "a spinning box turns its local x toward +y: {:?}",
        first.orientation_q30
    );

    world.tick(100_000_000);
    let second = body(&world, box_id);
    assert_eq!(second.angular_velocity_mrad_s, [0, 0, 1_000]);
    assert!(
        second.orientation_q30[2] > first.orientation_q30[2] + 30_000_000,
        "the spin is not wiped between ticks: {:?} -> {:?}",
        first.orientation_q30,
        second.orientation_q30
    );

    // A box with no spin keeps its orientation.
    let still = world.spawn(1, cube([1_000, 500, 0], [100, 100, 100]), [0; 3], 1);
    world.tick(100_000_000);
    assert_eq!(
        body(&world, still).orientation_q30,
        IDENTITY_ORIENTATION_Q30
    );
}

#[test]
fn rotated_box_uses_its_rotated_inertia() {
    let mut world = World::new(2_000);
    let upright = world.spawn(1, cube([0, 500, 0], [100, 200, 300]), [0; 3], 6);
    let turned = world.spawn(1, cube([1_000, 500, 0], [100, 200, 300]), [0; 3], 6);
    // Quarter turn about z: the box's local y axis now lies along world ±x.
    let s = (std::f64::consts::FRAC_PI_4.sin() * QUAT_ONE as f64).round() as i32;
    assert!(world.set_body_orientation_q30(1, turned, [0, 0, s, s]));

    assert!(world.apply_body_angular_impulse(1, upright, [2_600_000, 0, 0]));
    assert!(world.apply_body_angular_impulse(1, turned, [2_600_000, 0, 0]));
    // Upright: world x is local x → 1000·2_600_000/260_000 = 10_000 mrad/s.
    // Turned: world x is local y → 1000·2_600_000/200_000 = 13_000 mrad/s.
    assert_eq!(world.body_spin(1, upright), Some([10_000, 0, 0]));
    let spun = world.body_spin(1, turned).unwrap()[0];
    assert!(
        (spun - 13_000).abs() <= 10,
        "rotated inertia must redirect the impulse: {spun}"
    );
}

#[test]
fn sliding_box_on_static_floor_picks_up_roll_spin() {
    let mut world = World::new(2_000);
    floor(&mut world);
    let box_id = world.spawn(1, cube([0, 100, 0], [100, 100, 100]), [500, 0, 0], 2);

    world.tick(10_000_000);
    let rolled = body(&world, box_id);
    assert!(
        rolled.velocity_mm_s[0] < 500 && rolled.velocity_mm_s[0] > 200,
        "grip must slow the slide: {:?}",
        rolled.velocity_mm_s
    );
    // Bottom contact point at r = (0, -100, 0), slip along +x gives torque
    // about -z: the box starts rolling forward.
    assert!(
        rolled.angular_velocity_mrad_s[2] < -1_500,
        "the slide turns into roll spin: {:?}",
        rolled.angular_velocity_mrad_s
    );
    assert!(
        rolled.orientation_q30[2] < 0,
        "the new spin integrates in the same tick: {:?}",
        rolled.orientation_q30
    );

    // The same slide on a frictionless floor keeps velocity and no spin.
    let mut slick = World::new(2_000);
    let ground = floor(&mut slick);
    assert!(slick.set_static_rolling_grip(1, ground, 0));
    let id = slick.spawn(1, cube([0, 100, 0], [100, 100, 100]), [500, 0, 0], 2);
    slick.tick(10_000_000);
    let free = body(&slick, id);
    assert_eq!(free.velocity_mm_s, [500, 0, 0]);
    assert_eq!(free.angular_velocity_mrad_s, [0; 3]);
}

#[test]
fn tumbling_box_on_static_floor_is_slowed_by_friction() {
    let mut world = World::new(2_000);
    floor(&mut world);
    let box_id = world.spawn(1, cube([0, 100, 0], [100, 100, 100]), [0; 3], 2);
    assert!(world.set_body_spin(1, box_id, [0, 0, -3_000]));

    world.tick(10_000_000);
    let after = body(&world, box_id);
    assert!(
        after.angular_velocity_mrad_s[2] > -2_900,
        "the surface grip damps the roll: {:?}",
        after.angular_velocity_mrad_s
    );
    assert!(
        after.velocity_mm_s[0] > 0,
        "damping the roll pushes the box forward: {:?}",
        after.velocity_mm_s
    );
}

#[test]
fn sliding_capsule_on_static_floor_picks_up_roll_spin() {
    let mut world = World::new(2_000);
    floor(&mut world);
    let pill = world.spawn_capsule_filtered(
        1,
        [0, 200, 0],
        Capsule::new(100, 100),
        [500, 0, 0],
        2,
        1,
        u16::MAX,
    );

    world.tick(10_000_000);
    let rolled = body(&world, pill);
    assert!(
        rolled.velocity_mm_s[0] < 500 && rolled.velocity_mm_s[0] > 0,
        "capsule grip slows the slide: {:?}",
        rolled.velocity_mm_s
    );
    assert!(
        rolled.angular_velocity_mrad_s[2] < -500,
        "the capsule picks up roll spin: {:?}",
        rolled.angular_velocity_mrad_s
    );
    assert!(rolled.orientation_q30[2] < 0);
}

#[test]
fn a_resting_box_stays_at_rest_on_the_floor() {
    let mut world = World::new(2_000);
    floor(&mut world);
    let box_id = world.spawn(1, cube([0, 100, 0], [100, 100, 100]), [0; 3], 2);
    world.tick(16_666_667);
    let resting = body(&world, box_id);
    assert_eq!(resting.velocity_mm_s, [0; 3]);
    assert_eq!(resting.angular_velocity_mrad_s, [0; 3]);
    assert_eq!(resting.orientation_q30, IDENTITY_ORIENTATION_Q30);
    assert_eq!(resting.center_mm, [0, 100, 0]);
}
