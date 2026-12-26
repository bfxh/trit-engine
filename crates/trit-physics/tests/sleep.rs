//! Sleeping islands in `trit-physics`.

use trit_physics::{BodyDesc, JointKind, PhysicsWorld, Shape};

#[test]
fn resting_ball_falls_asleep_and_stays_put() {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(5.0), [0.0, -5.0, 0.0]);
    let ball = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.0, 2.0, 0.0])
            .with_restitution(0.0)
            .with_friction(0.6),
    );
    world.config_mut().sleep = true;
    let mut slept_at = None;
    for step in 0..600 {
        let stats = world.step(1.0 / 60.0);
        if world.is_sleeping(ball) {
            slept_at = Some(step);
            assert_eq!(stats.sleeping_bodies, 1);
            break;
        }
    }
    let slept_at = slept_at.expect("resting ball should fall asleep");
    assert!(slept_at < 420, "slept at step {slept_at}");
    assert_eq!(world.sleeping_count(), 1);
    assert!(world.body(ball).is_sleeping() && !world.body(ball).is_active());
    // Asleep: zero velocity, and many more steps leave the position bit-identical.
    assert_eq!(world.body(ball).linear_velocity(), [0.0; 3]);
    assert_eq!(world.body(ball).angular_velocity(), [0.0; 3]);
    let resting = world.body(ball).position();
    for _ in 0..120 {
        let stats = world.step(1.0 / 60.0);
        assert_eq!(stats.sleeping_bodies, 1);
        assert_eq!(stats.dynamic_bodies, 0);
    }
    assert_eq!(world.body(ball).position(), resting);
    assert_eq!(world.kinetic_energy(), 0.0);
}

#[test]
fn sleep_is_opt_in_and_impulse_wakes() {
    // Default configuration: the same resting ball never sleeps.
    let mut plain = PhysicsWorld::earth();
    plain.add_fixed(Shape::cube(5.0), [0.0, -5.0, 0.0]);
    let ball = plain.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.0, 2.0, 0.0])
            .with_restitution(0.0),
    );
    for _ in 0..400 {
        plain.step(1.0 / 60.0);
    }
    assert!(!plain.is_sleeping(ball));
    assert_eq!(plain.sleeping_count(), 0);

    // Sleep enabled: sleeps, then an impulse wakes it and it moves.
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(5.0), [0.0, -5.0, 0.0]);
    let ball = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.0, 2.0, 0.0])
            .with_restitution(0.0),
    );
    world.config_mut().sleep = true;
    for _ in 0..400 {
        world.step(1.0 / 60.0);
        if world.is_sleeping(ball) {
            break;
        }
    }
    assert!(world.is_sleeping(ball), "ball should sleep");
    let y0 = world.body(ball).position()[1];
    world.body_mut(ball).apply_central_impulse([0.0, 3.0, 0.0]);
    assert!(!world.is_sleeping(ball), "impulse wakes the body");
    assert!((world.body(ball).linear_velocity()[1] - 3.0).abs() < 1.0e-9);
    world.step(1.0 / 60.0);
    assert!(world.body(ball).position()[1] > y0 + 0.02);

    // wake_body reports out-of-range handles and is a no-op on awake bodies.
    assert!(world.wake_body(ball));
    assert!(!world.wake_body(trit_physics::BodyId(99)));
}

#[test]
fn falling_body_wakes_the_sleeping_ball_it_hits() {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(5.0), [0.0, -5.0, 0.0]);
    let sleeper = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.0, 0.5, 0.0])
            .with_restitution(0.0)
            .with_friction(0.0),
    );
    world.config_mut().sleep = true;
    for _ in 0..300 {
        world.step(1.0 / 60.0);
        if world.is_sleeping(sleeper) {
            break;
        }
    }
    assert!(world.is_sleeping(sleeper), "bottom ball should sleep");

    // Drop a second ball from above: it touches the sleeper and wakes it.
    let dropper = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.25))
            .at([0.0, 2.0, 0.0])
            .with_restitution(0.0),
    );
    let mut woke_at = None;
    for step in 0..120 {
        world.step(1.0 / 60.0);
        if !world.is_sleeping(sleeper) {
            woke_at = Some(step);
            break;
        }
    }
    assert!(
        woke_at.is_some(),
        "contact with the falling ball must wake the sleeper"
    );
    // The sleeper is pushed down while the dropper rests on it.
    world.step(1.0 / 60.0);
    assert!(world.body(sleeper).position()[1] <= 0.5);
    let _ = dropper;
}

#[test]
fn joint_island_sleeps_and_wakes_as_a_whole() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    world.config_mut().sleep = true;
    let anchor = world.add_fixed(Shape::sphere(0.1), [0.0, 0.0, 0.0]);
    let a = world.add_dynamic(Shape::sphere(0.1), [1.0, 0.0, 0.0]);
    let b = world.add_dynamic(Shape::sphere(0.1), [2.0, 0.0, 0.0]);
    world
        .add_joint(anchor, a, JointKind::distance([0.0; 3], [0.0; 3], 1.0))
        .unwrap();
    world
        .add_joint(a, b, JointKind::distance([0.0; 3], [0.0; 3], 1.0))
        .unwrap();
    for _ in 0..60 {
        world.step(1.0 / 60.0);
    }
    assert!(
        world.is_sleeping(a) && world.is_sleeping(b),
        "chain sleeps as one island"
    );
    assert_eq!(world.sleeping_count(), 2);

    // An impulse on the far end wakes that body immediately and its jointed
    // partner on the next step through the island.
    world.body_mut(b).apply_central_impulse([0.0, 0.5, 0.0]);
    assert!(!world.is_sleeping(b));
    assert!(world.is_sleeping(a));
    world.step(1.0 / 60.0);
    assert!(!world.is_sleeping(a), "joint partner wakes with the island");
    assert!(world.body(a).position()[1] > 0.0 || world.body(b).position()[1] > 0.0);
}

#[test]
fn moving_member_keeps_the_whole_island_awake() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    world.config_mut().sleep = true;
    // Two touching balls: a slow one that would sleep on its own and a fast
    // one that keeps the shared island awake.
    let slow = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.0, 0.0, 0.0])
            .with_linear_velocity([0.0, 0.0, 0.0]),
    );
    let fast = world.add_body(
        BodyDesc::dynamic(Shape::sphere(0.5))
            .at([0.95, 0.0, 0.0])
            .with_linear_velocity([0.0, 0.6, 0.0]),
    );
    for _ in 0..30 {
        world.step(1.0 / 60.0);
    }
    assert!(
        !world.is_sleeping(slow),
        "slow ball must not sleep while touching a moving one"
    );
    assert!(!world.is_sleeping(fast));
    assert_eq!(world.sleeping_count(), 0);

    // Once both are at rest, the island sleeps together.
    world.body_mut(slow).set_linear_velocity([0.0; 3]);
    world.body_mut(fast).set_linear_velocity([0.0; 3]);
    for _ in 0..60 {
        world.step(1.0 / 60.0);
    }
    assert!(world.is_sleeping(slow) && world.is_sleeping(fast));
}
