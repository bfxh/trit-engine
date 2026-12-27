//! Sleeping islands in the integer authority layer (`trit-world`).

use trit_spatial::Aabb;
use trit_world::{JointKind, World, SLEEP_TICKS};

fn box_at(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

const DT: u64 = 16_666_666;
const ZONE: u64 = 7;

#[test]
fn resting_body_sleeps_only_when_opt_in_and_skips_the_solver() {
    // Default world: the same still body never falls asleep.
    let mut plain = World::new(500);
    let ball = plain.spawn(ZONE, box_at([0, 0, 0], 100), [0; 3], 1);
    for _ in 0..(SLEEP_TICKS + 20) {
        let stats = plain.tick(DT);
        assert_eq!(stats.sleeping_bodies, 0);
    }
    assert!(!plain.is_sleeping(ZONE, ball));
    assert_eq!(plain.sleeping_count(), 0);

    // Opt-in: after SLEEP_TICKS slow ticks the body sleeps and its box stops
    // receiving solver work.
    let mut world = World::new(500).with_sleeping(true);
    assert!(world.sleep_enabled());
    let body = world.spawn(ZONE, box_at([0, 0, 0], 100), [0; 3], 1);
    for _ in 0..(SLEEP_TICKS - 1) {
        world.tick(DT);
        assert!(!world.is_sleeping(ZONE, body));
    }
    let slept = world.tick(DT);
    assert!(world.is_sleeping(ZONE, body), "resting body should sleep");
    assert_eq!(slept.sleeping_bodies, 1);
    assert_eq!(world.sleeping_count(), 1);
    let resting = world.zone(ZONE).unwrap().body(body).unwrap().center_mm;
    let resting_orientation = world
        .zone(ZONE)
        .unwrap()
        .body(body)
        .unwrap()
        .orientation_q30;
    for _ in 0..120 {
        let stats = world.tick(DT);
        assert_eq!(stats.sleeping_bodies, 1);
        assert!(
            stats.solver_skipped >= 6,
            "sleeping stage iterations skipped"
        );
    }
    let body_now = world.zone(ZONE).unwrap().body(body).unwrap();
    assert_eq!(body_now.center_mm, resting, "asleep body stays put");
    assert_eq!(body_now.prev_center_mm, resting, "no interpolation smear");
    assert_eq!(body_now.orientation_q30, resting_orientation);
    assert_eq!(body_now.velocity_mm_s, [0; 3]);
    assert_eq!(body_now.angular_velocity_mrad_s, [0; 3]);

    // Waking through the public API returns true even when already awake;
    // an impulse wakes the body and it moves on the next tick.
    assert!(world.wake_body(ZONE, body));
    assert!(!world.wake_body(ZONE, 999));
    assert!(world.apply_body_impulse_at_point(ZONE, body, [0, 0, 30_000], [0; 3]));
    world.tick(DT);
    let moved = world.zone(ZONE).unwrap().body(body).unwrap().center_mm;
    assert!(moved[2] > resting[2] + 10, "impulse moves the woken body");
    assert!(!world.is_sleeping(ZONE, body));

    // Turning sleep off wakes everything and removes the skipped passes.
    assert!(world.sleep_body(ZONE, body));
    assert!(world.is_sleeping(ZONE, body));
    world.set_sleeping_enabled(false);
    assert!(!world.is_sleeping(ZONE, body));
    let stats = world.tick(DT);
    assert_eq!(stats.sleeping_bodies, 0);
    assert_eq!(stats.solver_skipped, 0);
}

#[test]
fn joint_island_sleeps_and_wakes_as_one() {
    let mut world = World::new(500).with_sleeping(true);
    let anchor = world.spawn(ZONE, box_at([0, 0, 0], 50), [0; 3], 0);
    let a = world.spawn(ZONE, box_at([1_000, 0, 0], 50), [0; 3], 1);
    let b = world.spawn(ZONE, box_at([2_000, 0, 0], 50), [0; 3], 1);
    world
        .add_joint(
            ZONE,
            anchor,
            a,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_000,
            },
        )
        .expect("anchor rod");
    world
        .add_joint(
            ZONE,
            a,
            b,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_000,
            },
        )
        .expect("rod");
    for _ in 0..(SLEEP_TICKS + 5) {
        world.tick(DT);
    }
    assert!(
        world.is_sleeping(ZONE, a) && world.is_sleeping(ZONE, b),
        "chain sleeps as one island"
    );
    assert!(
        !world.is_sleeping(ZONE, anchor),
        "immovable anchor never sleeps"
    );
    assert_eq!(world.sleeping_count(), 2);

    // An impulse on the far end wakes that body and its jointed partner through
    // the shared island (including the fixed anchor in the middle of the chain).
    assert!(world.apply_body_impulse_at_point(ZONE, b, [0, 60_000, 0], [0; 3]));
    assert!(!world.is_sleeping(ZONE, b));
    assert!(
        !world.is_sleeping(ZONE, a),
        "joint partner wakes with the island"
    );
    world.tick(DT);
    let moved = world.zone(ZONE).unwrap().body(b).unwrap().center_mm;
    assert!(moved[1] > 0, "woken island moves under the impulse");
}

#[test]
fn moving_joint_member_keeps_the_whole_island_awake() {
    let mut world = World::new(500).with_sleeping(true);
    let a = world.spawn(ZONE, box_at([0, 0, 0], 50), [0; 3], 1);
    let b = world.spawn(ZONE, box_at([1_000, 0, 0], 50), [0; 3], 1);
    world
        .add_joint(
            ZONE,
            a,
            b,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_000,
            },
        )
        .expect("rod");
    // `a` itself stays slow; its fast joint partner must keep the island awake.
    assert!(world.set_velocity(ZONE, b, [0, 300, 0]));
    for _ in 0..30 {
        world.tick(DT);
    }
    assert!(
        !world.is_sleeping(ZONE, a),
        "slow body must not sleep beside a moving joint partner"
    );
    assert!(!world.is_sleeping(ZONE, b));
    assert_eq!(world.sleeping_count(), 0);

    // Both stopped: the whole island settles together.
    assert!(world.set_velocity(ZONE, a, [0; 3]));
    assert!(world.set_velocity(ZONE, b, [0; 3]));
    for _ in 0..(SLEEP_TICKS + 10) {
        world.tick(DT);
    }
    assert!(world.is_sleeping(ZONE, a) && world.is_sleeping(ZONE, b));
    assert_eq!(world.sleeping_count(), 2);
}

#[test]
fn awake_body_hitting_a_sleeper_wakes_it() {
    let mut world = World::new(500).with_sleeping(true);
    let sleeper = world.spawn(ZONE, box_at([0, 0, 0], 100), [0; 3], 1);
    for _ in 0..(SLEEP_TICKS + 5) {
        world.tick(DT);
    }
    assert!(world.is_sleeping(ZONE, sleeper), "sleeper should be asleep");
    let resting = world.zone(ZONE).unwrap().body(sleeper).unwrap().center_mm;

    // A fast body sweeps into the sleeper; the step must wake it rather than
    // leaving it frozen as an immovable wall.
    let hitter = world.spawn(ZONE, box_at([700, 0, 0], 100), [-3_000, 0, 0], 1);
    assert!(!world.is_sleeping(ZONE, hitter));
    let mut woke = false;
    for _ in 0..60 {
        world.tick(DT);
        if !world.is_sleeping(ZONE, sleeper) {
            woke = true;
            break;
        }
    }
    assert!(woke, "contact with an awake body must wake the sleeper");
    let after = world.zone(ZONE).unwrap().body(sleeper).unwrap().center_mm;
    let hitter_now = world.zone(ZONE).unwrap().body(hitter).unwrap().center_mm;
    assert!(
        after != resting || hitter_now[0] < 700,
        "the collision actually resolved: sleeper={after:?} hitter={hitter_now:?}"
    );
}

#[test]
fn balancing_gravity_field_does_not_prevent_sleep_but_editing_it_wakes() {
    use trit_world::{FieldKind, FieldSpec};
    let mut world = World::new(500).with_sleeping(true);
    world.add_static(ZONE, box_at([0, -100, 0], 100)); // floor top at y = 0
    let body = world.spawn(ZONE, box_at([0, 100, 0], 100), [0; 3], 1);
    let field = world.add_field(
        ZONE,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-5_000, -5_000, -5_000],
            max_mm: [5_000, 5_000, 5_000],
            accel_mm_s2: [0, -1_000, 0],
        }),
    );
    // Under gravity each tick tries to add downward velocity, the floor stops
    // the body, and the settled body still reaches sleep.
    let mut slept = false;
    for _ in 0..200 {
        world.tick(DT);
        if world.is_sleeping(ZONE, body) {
            slept = true;
            break;
        }
    }
    assert!(slept, "body resting on a floor under gravity should sleep");
    let resting = world.zone(ZONE).unwrap().body(body).unwrap().center_mm;
    for _ in 0..60 {
        world.tick(DT);
    }
    assert_eq!(
        world.zone(ZONE).unwrap().body(body).unwrap().center_mm,
        resting,
        "asleep body ignores the already-balanced gravity field"
    );
    // Editing the field wakes it so the new force is applied.
    assert!(world.set_field(
        field,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-5_000, -5_000, -5_000],
            max_mm: [5_000, 5_000, 5_000],
            accel_mm_s2: [0, 5_000, 0],
        })
    ));
    assert!(!world.is_sleeping(ZONE, body), "field edit wakes the body");
    for _ in 0..10 {
        world.tick(DT);
    }
    let moved = world.zone(ZONE).unwrap().body(body).unwrap().center_mm;
    assert!(
        moved[1] > resting[1] + 10,
        "new upward acceleration moves it"
    );
}
