//! Integer OBB narrow phase: rotated boxes overlapping statics or each other
//! are separated along the SAT normal, with normal and angular impulses.

use trit_world::{Aabb, World, QUAT_ONE};

fn floor() -> Aabb {
    Aabb::new([-4_000, -500, -4_000], [4_000, 0, 4_000])
}

fn turn_z_45() -> [i32; 4] {
    let scale = QUAT_ONE as f64;
    let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
    let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;
    [0, 0, s, c]
}

#[test]
fn rotated_box_corner_into_floor_is_pushed_out_to_touch() {
    let mut world = World::new(2_000);
    world.add_static(1, floor());
    // Upright envelope: half height 100, centre y = 150 -> bottom at y = 50,
    // clear of the floor. Turned 45 degrees about z its true half height is
    // (200 + 100) * sin(45) = 212 mm, so the corner reaches y = -62.
    let id = world.spawn(1, Aabb::cube([0, 150, 0], 100), [0, 0, 0], 1);
    // Raise the half extents while keeping the old feet, then place it back at
    // centre y = 150 so the rotated corner reaches into the floor.
    assert!(world.set_body_half_keep_feet(1, id, [200, 100, 100]));
    assert!(world.set_body_orientation_q30(1, id, turn_z_45()));
    assert!(world.teleport_body(1, id, [0, 150, 0]));
    world.tick(16_666_666);
    let body = *world.zone(1).unwrap().body(id).unwrap();
    // Centre moves up to about y = 212 so the corner rests on the floor.
    assert!(
        (205..=220).contains(&body.center_mm[1]),
        "rotated corner must rest on the floor: y={}",
        body.center_mm[1]
    );
    // A second tick leaves it there: the SAT contact is flush, not jittering.
    let before = body.center_mm;
    world.tick(16_666_666);
    let after = *world.zone(1).unwrap().body(id).unwrap();
    assert!(
        (after.center_mm[1] - before[1]).abs() <= 2,
        "{:?} -> {:?}",
        before,
        after.center_mm
    );
}

#[test]
fn downward_velocity_into_rotated_corner_gains_spin() {
    let mut world = World::new(2_000);
    world.add_static(1, floor());
    let id = world.spawn(1, Aabb::cube([0, 150, 0], 100), [0, -1_000, 0], 1);
    assert!(world.set_body_half_keep_feet(1, id, [200, 100, 100]));
    assert!(world.set_body_orientation_q30(1, id, turn_z_45()));
    // Restore the overlap of the rotated corner (half_keep_feet kept the old
    // half height's feet, so place the body explicitly).
    assert!(world.teleport_body(1, id, [0, 150, 0]));
    assert!(world.set_velocity(1, id, [0, -1_000, 0]));
    world.tick(16_666_666);
    let body = *world.zone(1).unwrap().body(id).unwrap();
    assert!(
        body.center_mm[1] >= 205,
        "corner pushed clear of the floor: y={}",
        body.center_mm[1]
    );
    // The face manifold yields two points along the box's z edge, so the
    // centre may keep a small spin-coupled downward component while both
    // contact points are stopped; the closing speed is still almost gone.
    assert!(
        body.velocity_mm_s[1].abs() <= 120,
        "normal impulse cancels most downward speed: v={:?}",
        body.velocity_mm_s
    );
    // The floor contact is off-centre for a 45-degree box, so the impulse
    // torques it about z.
    assert!(
        body.angular_velocity_mrad_s[2].abs() > 100,
        "off-centre normal impulse must spin the box: w={:?}",
        body.angular_velocity_mrad_s
    );
}

#[test]
fn two_overlapping_boxes_separate_along_sat_normal() {
    let mut world = World::new(2_000);
    let a = world.spawn(1, Aabb::cube([-60, 0, 0], 100), [0, 0, 0], 1);
    let b = world.spawn(1, Aabb::cube([60, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_orientation_q30(1, b, turn_z_45()));
    // Rotated b has horizontal half extent 141 mm; A's face is at x = 40, so
    // the boxes overlap by about 81 mm before the tick.
    world.tick(16_666_666);
    let pa = world.zone(1).unwrap().body(a).unwrap().center_mm;
    let pb = world.zone(1).unwrap().body(b).unwrap().center_mm;
    let separation = pb[0] - pa[0];
    assert!(
        separation >= 235,
        "SAT normal must push the pair apart: separation={separation}, a={pa:?} b={pb:?}"
    );
    assert!(pa[0] < -60 && pb[0] > 60, "both see half of the correction");
    assert_eq!(pa[1], 0);
    assert_eq!(pb[1], 0);
}

#[test]
fn rotated_box_contact_friction_damps_tangential_slide() {
    let mut world = World::new(2_000);
    world.add_static(1, floor());
    let id = world.spawn(1, Aabb::cube([0, 150, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_half_keep_feet(1, id, [200, 100, 100]));
    assert!(world.set_body_orientation_q30(1, id, turn_z_45()));
    assert!(world.teleport_body(1, id, [0, 150, 0]));
    assert!(world.set_velocity(1, id, [1_000, -1_000, 0]));
    world.tick(16_666_666);
    let body = *world.zone(1).unwrap().body(id).unwrap();
    assert!(
        body.velocity_mm_s[0] < 960,
        "Coulomb friction must damp tangential slide: v={:?}",
        body.velocity_mm_s
    );
    assert!(
        body.velocity_mm_s[0] > 700,
        "friction cone is bounded (0.5), not sticking unconditionally: v={:?}",
        body.velocity_mm_s
    );
    // Linear vertical velocity stays negative because the off-centre normal
    // impulse turns part of the closing speed into spin; the contact point's
    // relative normal velocity is what the row drives to zero.
    assert!(
        body.velocity_mm_s[1] > -400,
        "normal impulse participates in the coupled response: v={:?}",
        body.velocity_mm_s
    );
}

#[test]
fn rotated_box_resting_contact_is_stable_across_ticks() {
    let mut world = World::new(2_000);
    world.add_static(1, floor());
    let id = world.spawn(1, Aabb::cube([0, 150, 0], 100), [0, -400, 0], 1);
    assert!(world.set_body_half_keep_feet(1, id, [200, 100, 100]));
    assert!(world.set_body_orientation_q30(1, id, turn_z_45()));
    assert!(world.teleport_body(1, id, [0, 150, 0]));
    assert!(world.set_velocity(1, id, [0, -400, 0]));
    for _ in 0..6 {
        world.tick(16_666_666);
    }
    let body = *world.zone(1).unwrap().body(id).unwrap();
    assert!(
        (205..=220).contains(&body.center_mm[1]),
        "contact stays resting: y={}",
        body.center_mm[1]
    );
    assert!(
        body.velocity_mm_s[1].abs() <= 50,
        "warm-started contact keeps vertical velocity small: v={:?}",
        body.velocity_mm_s
    );
    assert!(
        body.angular_velocity_mrad_s[2].abs() <= 600,
        "resting edge does not keep injecting unbounded spin: w={:?}",
        body.angular_velocity_mrad_s
    );
}

fn slide_vx_after_one_tick(friction_permille: u16) -> i64 {
    slide_vx_with_frictions(500, friction_permille)
}

fn slide_vx_with_frictions(static_friction_permille: u16, body_friction_permille: u16) -> i64 {
    let mut world = World::new(2_000);
    let wall = world.add_static(1, floor());
    assert!(world.set_static_friction(1, wall, static_friction_permille));
    let id = world.spawn(1, Aabb::cube([0, 150, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_friction(1, id, body_friction_permille));
    assert!(world.set_body_half_keep_feet(1, id, [200, 100, 100]));
    assert!(world.set_body_orientation_q30(1, id, turn_z_45()));
    assert!(world.teleport_body(1, id, [0, 150, 0]));
    assert!(world.set_velocity(1, id, [1_000, -200, 0]));
    world.tick(16_666_666);
    world.zone(1).unwrap().body(id).unwrap().velocity_mm_s[0]
}

#[test]
fn per_body_friction_scales_obb_static_contact_cone() {
    let ice = slide_vx_after_one_tick(0);
    let default = slide_vx_after_one_tick(500);
    let grip = slide_vx_after_one_tick(1_000);
    assert!(
        ice >= 995,
        "zero friction leaves the slide almost untouched: {ice}"
    );
    assert!(
        default < 995,
        "default 500‰ contact damps the slide: {default}"
    );
    assert!(
        grip < default,
        "full body friction (static wall 500‰ -> 707‰) damps more than default: grip={grip}, default={default}"
    );
}

#[test]
fn per_static_friction_scales_obb_contact_cone() {
    let ice = slide_vx_with_frictions(0, 500);
    let default = slide_vx_with_frictions(500, 500);
    let grip = slide_vx_with_frictions(1_000, 500);
    assert!(
        ice >= 995,
        "frictionless static leaves the slide almost untouched: {ice}"
    );
    assert!(
        default < ice,
        "default static+body friction damps the slide: {default} vs {ice}"
    );
    assert!(
        grip < default,
        "rough static wall raises pair friction to 707‰: grip={grip}, default={default}"
    );
}

#[test]
fn combine_friction_matches_geometric_mean_and_helper_clamps() {
    use trit_world::combine_friction_permille;
    assert_eq!(combine_friction_permille(500, 500), 500);
    assert_eq!(combine_friction_permille(500, 1_000), 707);
    assert_eq!(combine_friction_permille(250, 1_000), 500);
    assert_eq!(combine_friction_permille(100, 400), 200);
    assert_eq!(combine_friction_permille(0, 1_000), 0);
    assert_eq!(combine_friction_permille(1_000, 0), 0);
    assert_eq!(combine_friction_permille(2_000, 2_000), 1_000);

    let mut world = World::new(2_000);
    let id = world.spawn(1, Aabb::cube([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_friction(1, id, 1_200));
    assert_eq!(
        world.zone(1).unwrap().body(id).unwrap().friction_permille,
        1_000
    );
    assert!(!world.set_body_friction(1, id + 1, 500));
    assert!(!world.set_body_friction(2, id, 500));
}
