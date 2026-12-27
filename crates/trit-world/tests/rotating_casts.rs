//! Conservative swept cast for a box that translates and rotates.

use trit_world::{Aabb, HitTarget, Ray, World, QUAT_ONE};

fn turn_z(radians: f64) -> [i32; 4] {
    let scale = QUAT_ONE as f64;
    let half = 0.5 * radians;
    let s = (half.sin() * scale).round() as i32;
    let c = (half.cos() * scale).round() as i32;
    [0, 0, s, c]
}

fn turn_z_45() -> [i32; 4] {
    turn_z(std::f64::consts::FRAC_PI_4)
}

/// First `t` in `[0, limit]` where a box rotating linearly from 0 to 90 degrees
/// about z (support along +x = hx*cos + hy*sin) translates to touch `wall_left`.
fn first_rotating_contact(
    limit: f64,
    dir_x: f64,
    start_x: f64,
    wall_left: f64,
    hx: f64,
    hy: f64,
) -> f64 {
    let f = |t: f64| {
        let theta = std::f64::consts::FRAC_PI_2 * t / limit;
        start_x + dir_x * t + hx * theta.cos() + hy * theta.sin() - wall_left
    };
    assert!(f(0.0) < 0.0, "box starts clear of the wall");
    let steps = 20_000;
    let mut lo = 0.0;
    for i in 1..=steps {
        let hi = limit * i as f64 / steps as f64;
        if f(hi) >= 0.0 {
            let (mut a, mut b) = (lo, hi);
            for _ in 0..80 {
                let mid = 0.5 * (a + b);
                if f(mid) >= 0.0 {
                    b = mid;
                } else {
                    a = mid;
                }
            }
            return 0.5 * (a + b);
        }
        lo = hi;
    }
    panic!("no rotating contact within the limit");
}

fn rotated_target_world() -> (World, u64) {
    let mut world = World::new(2_000);
    let id = world.spawn(1, Aabb::cube([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_half_keep_feet(1, id, [400, 100, 100]));
    assert!(world.set_body_orientation_q30(1, id, turn_z_45()));
    assert!(world.teleport_body(1, id, [0, 0, 0]));
    (world, id)
}

#[test]
fn no_rotation_matches_the_exact_oriented_box_cast() {
    let (world, id) = rotated_target_world();
    let c = std::f64::consts::FRAC_1_SQRT_2 as f32;
    let ray = Ray::new([-2_000, -2_000, 0], [c, c, 0.0]);
    let exact = world
        .cast_oriented_box(1, [400, 100, 100], turn_z_45(), &ray, 3_000.0)
        .expect("exact oriented cast");
    let rotating = world
        .cast_rotating_box(
            1,
            [400, 100, 100],
            turn_z_45(),
            turn_z_45(),
            &ray,
            3_000.0,
            0.25,
        )
        .expect("rotating cast with identical endpoints");
    assert_eq!(rotating, exact);
    assert_eq!(rotating.target, HitTarget::Body(id));

    // Same miss as the exact cast when the limit stops before the target.
    let short = Ray::new([-2_000, -2_000, 0], [c, c, 0.0]);
    assert_eq!(
        world.cast_rotating_box(
            1,
            [400, 100, 100],
            turn_z_45(),
            turn_z_45(),
            &short,
            2_000.0,
            0.25
        ),
        world.cast_oriented_box(1, [400, 100, 100], turn_z_45(), &short, 2_000.0)
    );
    assert!(world
        .cast_rotating_box(
            1,
            [400, 100, 100],
            turn_z_45(),
            turn_z_45(),
            &short,
            2_000.0,
            0.25
        )
        .is_none());
}

#[test]
fn overlap_at_start_and_zero_limit_report_zero() {
    let mut world = World::new(2_000);
    let wall = world.add_static(1, Aabb::cube([0, 0, 0], 50));
    let ray = Ray::new([0, 0, 0], [1.0, 0.0, 0.0]);
    let hit = world
        .cast_rotating_box(
            1,
            [400, 100, 100],
            [0, 0, 0, QUAT_ONE],
            turn_z(std::f64::consts::FRAC_PI_2),
            &ray,
            100.0,
            0.25,
        )
        .expect("start overlap");
    assert_eq!(hit.t, 0.0);
    assert_eq!(hit.target, HitTarget::Static(wall));

    let zero = world
        .cast_rotating_box(
            1,
            [400, 100, 100],
            [0, 0, 0, QUAT_ONE],
            turn_z(std::f64::consts::FRAC_PI_2),
            &ray,
            0.0,
            0.25,
        )
        .expect("zero travel overlap");
    assert_eq!(zero.t, 0.0);
    assert_eq!(zero.target, HitTarget::Static(wall));

    let away = Ray::new([2_000, 0, 0], [1.0, 0.0, 0.0]);
    assert!(world
        .cast_rotating_box(
            1,
            [400, 100, 100],
            [0, 0, 0, QUAT_ONE],
            turn_z(std::f64::consts::FRAC_PI_2),
            &away,
            0.0,
            0.25,
        )
        .is_none());
}

#[test]
fn rotation_alone_brings_a_corner_into_a_static_wall() {
    let mut world = World::new(2_000);
    // Wall's left face is at x = -80; the box starts with its right face at
    // x = -100 (gap 20) and translates only 1 mm over the whole cast while
    // turning 90 degrees. At the peak of the turn its +x reach is 223.6 mm, so
    // the rotating corner reaches x = -76.4 and touches the wall.
    let wall = world.add_static(1, Aabb::new([-80, -1_000, -1_000], [20, 1_000, 1_000]));
    let ray = Ray::new([-300, 0, 0], [0.001, 0.0, 0.0]);
    let true_t = first_rotating_contact(1_000.0, 0.001, -300.0, -80.0, 200.0, 100.0);
    let hit = world
        .cast_rotating_box(
            1,
            [200, 100, 100],
            [0, 0, 0, QUAT_ONE],
            turn_z(std::f64::consts::FRAC_PI_2),
            &ray,
            1_000.0,
            0.05,
        )
        .expect("rotation must create the contact");
    assert_eq!(hit.target, HitTarget::Static(wall));
    assert!(
        (hit.t as f64) >= true_t - 0.5 && (hit.t as f64) <= true_t + 0.02,
        "rotating cast t={} true={true_t}",
        hit.t
    );

    // With a fixed identity orientation that 1 mm translation never reaches
    // the wall: the contact exists only because of the rotation.
    assert!(world
        .cast_oriented_box(1, [200, 100, 100], [0, 0, 0, QUAT_ONE], &ray, 1_000.0,)
        .is_none());
}

#[test]
fn translating_and_rotating_box_matches_the_analytic_wall_contact() {
    let mut world = World::new(2_000);
    // Left wall face at x = 550. The box starts at x = 0 with +x reach 200
    // and turns 90 degrees over 1000 mm of travel along +x.
    let wall = world.add_static(1, Aabb::new([550, -1_000, -1_000], [650, 1_000, 1_000]));
    let ray = Ray::new([0, 0, 0], [1.0, 0.0, 0.0]);
    let true_t = first_rotating_contact(1_000.0, 1.0, 0.0, 550.0, 200.0, 100.0);
    let hit = world
        .cast_rotating_box(
            1,
            [200, 100, 100],
            [0, 0, 0, QUAT_ONE],
            turn_z(std::f64::consts::FRAC_PI_2),
            &ray,
            1_000.0,
            0.25,
        )
        .expect("translating/rotating hit");
    assert_eq!(hit.target, HitTarget::Static(wall));
    assert!(
        (hit.t as f64) >= true_t - 1.0 && (hit.t as f64) <= true_t + 0.05,
        "cast t={} true={true_t}",
        hit.t
    );

    // A limit that stops well before the wall is pruned to None.
    assert!(world
        .cast_rotating_box(
            1,
            [200, 100, 100],
            [0, 0, 0, QUAT_ONE],
            turn_z(std::f64::consts::FRAC_PI_2),
            &ray,
            200.0,
            0.25,
        )
        .is_none());
}

#[test]
fn invalid_inputs_and_filters_are_rejected() {
    let mut world = World::new(2_000);
    let wall = world.add_static(1, Aabb::new([-80, -1_000, -1_000], [20, 1_000, 1_000]));
    let ray = Ray::new([-300, 0, 0], [0.001, 0.0, 0.0]);
    let end = turn_z(std::f64::consts::FRAC_PI_2);
    let start = [0, 0, 0, QUAT_ONE];

    assert!(world
        .cast_rotating_box(1, [-1, 100, 100], start, end, &ray, 1_000.0, 0.25)
        .is_none());
    assert!(world
        .cast_rotating_box(1, [200, 100, 100], start, end, &ray, -1.0, 0.25)
        .is_none());
    assert!(world
        .cast_rotating_box(1, [200, 100, 100], start, end, &ray, f32::NAN, 0.25)
        .is_none());
    assert!(world
        .cast_rotating_box(1, [200, 100, 100], start, end, &ray, 1_000.0, 0.0)
        .is_none());
    assert!(world
        .cast_rotating_box(1, [200, 100, 100], start, end, &ray, 1_000.0, f32::NAN)
        .is_none());
    let zero_dir = Ray {
        origin: [-300, 0, 0],
        dir: [0.0, 0.0, 0.0],
    };
    assert!(world
        .cast_rotating_box(1, [200, 100, 100], start, end, &zero_dir, 1_000.0, 0.25)
        .is_none());

    // Filter (0,0) cannot interact with the default-layer static wall.
    assert!(world
        .cast_rotating_box_filtered(1, [200, 100, 100], start, end, &ray, 1_000.0, 25.0, 0, 0)
        .is_none());
    assert_eq!(
        world
            .cast_rotating_box_filtered(
                1,
                [200, 100, 100],
                start,
                end,
                &ray,
                1_000.0,
                25.0,
                1,
                u16::MAX
            )
            .map(|hit| hit.target),
        Some(HitTarget::Static(wall))
    );
}
