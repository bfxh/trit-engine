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

/// Small deterministic xorshift so the randomized sweep test is reproducible.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        let unit = (self.next_u64() >> 11) as f64 / (1_u64 << 53) as f64;
        lo + unit * (hi - lo)
    }
}

/// Earliest root of `f(t) = 0` on `[0, limit]` by dense scanning then
/// bisection. `f(0)` must be negative.
fn first_root(limit: f64, f: impl Fn(f64) -> f64) -> Option<f64> {
    let steps = 4_000;
    let mut previous = 0.0;
    assert!(f(previous) < 0.0, "oracle starts clear");
    for index in 1..=steps {
        let t = limit * index as f64 / steps as f64;
        let value = f(t);
        if value >= 0.0 {
            let (mut lo, mut hi) = (previous, t);
            for _ in 0..70 {
                let mid = 0.5 * (lo + hi);
                if f(mid) >= 0.0 {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            return Some(0.5 * (lo + hi));
        }
        previous = t;
    }
    None
}

#[test]
fn randomized_rotating_casts_never_report_late_or_miss_a_contact() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut hits = 0;
    let mut checked = 0;
    for _ in 0..40 {
        let mut world = World::new(2_000);
        let hx = rng.range(60.0, 240.0).round();
        let hy = rng.range(60.0, 240.0).round();
        let hz = rng.range(60.0, 240.0).round();
        let half = [hx as i64, hy as i64, hz as i64];
        let angle = rng.range(0.25, 1.35_f64);
        let limit = rng.range(600.0, 1_200.0);
        let dir_x = rng.range(0.3, 1.3);
        let start_x = -300.0;
        let u = rng.range(0.15, 0.85);
        let reach_at = |t: f64| {
            let theta = angle * t / limit;
            hx * theta.cos() + hy * theta.sin()
        };
        let wall_left_f = start_x + dir_x * u * limit + reach_at(u * limit);
        let wall_left_i = wall_left_f.round() as i64;
        let wall_left = wall_left_i as f64;
        let f0 = start_x + reach_at(0.0) - wall_left;
        if f0 >= 0.0 {
            continue;
        }
        let wall = world.add_static(
            1,
            Aabb::new(
                [wall_left_i, -2_000, -2_000],
                [wall_left_i + 200, 2_000, 2_000],
            ),
        );
        let ray = Ray::new([start_x as i64, 0, 0], [dir_x as f32, 0.0, 0.0]);
        let start = [0, 0, 0, QUAT_ONE];
        let end = turn_z(angle);
        let tolerance = 0.5_f64;
        let oracle = first_root(limit, |t| start_x + dir_x * t + reach_at(t) - wall_left)
            .expect("constructed path crosses the wall");
        let hit = world
            .cast_rotating_box(1, half, start, end, &ray, limit as f32, tolerance as f32)
            .unwrap_or_else(|| panic!("missed a real contact at t={oracle}"));
        assert_eq!(hit.target, HitTarget::Static(wall));
        assert!(
            (hit.t as f64) <= oracle + 0.05,
            "rotating cast reported late: hit={} oracle={oracle} half={half:?} angle={angle} limit={limit} dir_x={dir_x} wall_left={wall_left}",
            hit.t
        );
        assert!(
            (hit.t as f64) >= oracle - tolerance - 2.0,
            "rotating cast reported absurdly early: hit={} oracle={oracle}",
            hit.t
        );
        hits += 1;

        // A wall beyond the rotation radius envelope and the full travel must
        // be pruned to None (no false positive).
        let radius = (hx * hx + hy * hy + hz * hz).sqrt();
        let far_left = (start_x + dir_x * limit + radius + 100.0).ceil() as i64;
        let mut far_world = World::new(2_000);
        far_world.add_static(
            1,
            Aabb::new([far_left, -2_000, -2_000], [far_left + 200, 2_000, 2_000]),
        );
        let far_ray = Ray::new([start_x as i64, 0, 0], [dir_x as f32, 0.0, 0.0]);
        assert_eq!(
            far_world.cast_rotating_box(
                1,
                half,
                start,
                end,
                &far_ray,
                limit as f32,
                tolerance as f32,
            ),
            None,
            "far wall must be pruned"
        );
        checked += 1;
    }
    // Random inputs should produce plenty of hit cases.
    assert!(checked >= 35 && hits >= 30, "checked={checked} hits={hits}");
}

#[test]
fn body_motion_sweep_handles_translation_pure_spin_and_self_exclusion() {
    let mut world = World::new(2_000);
    let wall = world.add_static(1, Aabb::new([-80, -2_000, -2_000], [20, 2_000, 2_000]));

    // Translation: 1000 mm/s over 0.5 s = 500 mm; the gap is 20 mm, so contact
    // is at about 20 / 500 = 0.04 of the tick.
    let id = world.spawn(
        1,
        Aabb::new([-500, -100, -100], [-100, 100, 100]),
        [1_000, 0, 0],
        1,
    );
    let hit = world
        .cast_body_motion(1, id, 500_000_000, 0.001)
        .expect("translating body hits wall");
    assert_eq!(hit.target, HitTarget::Static(wall));
    assert!((hit.t - 0.04).abs() < 0.005, "contact fraction {}", hit.t);

    // Pure spin: the box overlaps itself at t=0, so the body must be excluded.
    let spinner = world.spawn(1, Aabb::cube([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_half_keep_feet(1, spinner, [200, 100, 100]));
    assert!(world.teleport_body(1, spinner, [-300, 800, 0]));
    assert!(world.set_body_spin(1, spinner, [0, 0, 1_000]));
    let before_center = world.zone(1).unwrap().body(spinner).unwrap().center_mm;
    let before_q = world
        .zone(1)
        .unwrap()
        .body(spinner)
        .unwrap()
        .orientation_q30;
    let spin_hit = world
        .cast_body_motion(1, spinner, 1_000_000_000, 0.01)
        .expect("pure spin drives a corner into the wall");
    assert_eq!(spin_hit.target, HitTarget::Static(wall));
    assert!(
        spin_hit.t > 0.0 && spin_hit.t < 1.0,
        "fraction {}",
        spin_hit.t
    );
    // Pure query: no state was mutated.
    let after = world.zone(1).unwrap().body(spinner).unwrap();
    assert_eq!(after.center_mm, before_center);
    assert_eq!(after.orientation_q30, before_q);

    // Capsule bodies are not box colliders for this query.
    let capsule = world.spawn_capsule_filtered(
        1,
        [500, 0, 0],
        trit_world::Capsule::new(50, 100),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    assert!(world
        .cast_body_motion(1, capsule, 1_000_000_000, 0.01)
        .is_none());
    assert!(world
        .cast_body_motion(1, 999_999, 1_000_000_000, 0.01)
        .is_none());
}
