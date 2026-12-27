//! Resting stacks: warm starting, the nonlinear position pass and stability.

use trit_physics::{BodyDesc, BodyId, PhysicsWorld, Shape};

const HALF: f64 = 0.25;

/// A column of `count` 0.5 m cubes on a fixed floor, each cube placed exactly
/// on the one below it (zero initial gap, so the first steps drop onto each
/// other and load the stack).
fn cube_stack(count: usize) -> (PhysicsWorld, Vec<BodyId>) {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(20.0), [0.0, -20.0, 0.0]);
    let ids = (0..count)
        .map(|i| {
            let y = HALF + 2.0 * HALF * i as f64;
            world.add_body(
                BodyDesc::dynamic(Shape::cuboid([HALF, HALF, HALF]))
                    .at([0.0, y, 0.0])
                    .with_friction(0.8)
                    .with_restitution(0.0),
            )
        })
        .collect();
    (world, ids)
}

/// Largest horizontal distance any cube drifted from the column axis so far.
fn track_lateral_drift(world: &PhysicsWorld, ids: &[BodyId], worst: &mut f64) {
    for id in ids {
        let p = world.body(*id).position();
        *worst = worst.max((p[0] * p[0] + p[2] * p[2]).sqrt());
    }
}

#[test]
fn eight_cube_stack_stays_standing_for_a_minute() {
    let (mut world, ids) = cube_stack(8);
    let mut worst = 0.0_f64;
    for _ in 0..3600 {
        world.step(1.0 / 60.0);
        track_lateral_drift(&world, &ids, &mut worst);
    }
    let top = world.body(*ids.last().expect("stack")).position();
    assert!(
        worst < 0.5,
        "8-cube stack leaned {worst:.3} m sideways (toppled)"
    );
    assert!(
        top[1] > 3.6,
        "top cube fell: y={} (expected about 3.71)",
        top[1]
    );
    assert!(
        world.kinetic_energy() < 1.0e-3,
        "stack never settled: E={}",
        world.kinetic_energy()
    );
}

#[test]
fn ten_cube_stack_stays_standing_for_a_minute() {
    let (mut world, ids) = cube_stack(10);
    let mut worst = 0.0_f64;
    for _ in 0..3600 {
        world.step(1.0 / 60.0);
        track_lateral_drift(&world, &ids, &mut worst);
    }
    let top = world.body(*ids.last().expect("stack")).position();
    assert!(
        worst < 0.6,
        "10-cube stack leaned {worst:.3} m sideways (toppled)"
    );
    assert!(
        top[1] > 4.5,
        "top cube fell: y={} (expected about 4.70)",
        top[1]
    );
    assert!(
        world.kinetic_energy() < 0.05,
        "stack never settled: E={}",
        world.kinetic_energy()
    );
}

#[test]
fn twelve_cube_stack_stays_standing_for_a_minute() {
    let (mut world, ids) = cube_stack(12);
    let mut worst = 0.0_f64;
    for _ in 0..3600 {
        world.step(1.0 / 60.0);
        track_lateral_drift(&world, &ids, &mut worst);
    }
    let top = world.body(*ids.last().expect("stack")).position();
    assert!(
        worst < 0.5,
        "12-cube stack leaned {worst:.3} m sideways (toppled)"
    );
    assert!(
        top[1] > 5.5,
        "top cube fell: y={} (expected about 5.69)",
        top[1]
    );
    assert!(
        world.kinetic_energy() < 1.0e-3,
        "stack never settled: E={}",
        world.kinetic_energy()
    );
}

#[test]
fn fourteen_cube_stack_stays_standing_for_a_minute() {
    let (mut world, ids) = cube_stack(14);
    let mut worst = 0.0_f64;
    for _ in 0..3600 {
        world.step(1.0 / 60.0);
        track_lateral_drift(&world, &ids, &mut worst);
    }
    let top = world.body(*ids.last().expect("stack")).position();
    assert!(
        worst < 0.6,
        "14-cube stack leaned {worst:.3} m sideways (toppled)"
    );
    assert!(
        top[1] > 6.5,
        "top cube fell: y={} (expected about 6.68)",
        top[1]
    );
    assert!(
        world.kinetic_energy() < 1.0e-2,
        "stack never settled: E={}",
        world.kinetic_energy()
    );
}

#[test]
fn sixteen_cube_stack_stays_standing_with_ninety_six_iterations() {
    let (mut world, ids) = cube_stack(16);
    world.config_mut().velocity_iterations = 96;
    let mut worst = 0.0_f64;
    for _ in 0..1_800 {
        world.step(1.0 / 60.0);
        track_lateral_drift(&world, &ids, &mut worst);
    }
    let top = world.body(*ids.last().expect("stack")).position();
    assert!(
        worst < 0.8,
        "16-cube stack leaned {worst:.3} m sideways (toppled)"
    );
    assert!(
        top[1] > 7.4,
        "top cube fell: y={} (expected about 7.70)",
        top[1]
    );
    assert!(
        world.kinetic_energy() < 5.0e-2,
        "stack never settled: E={}",
        world.kinetic_energy()
    );
}

#[test]
fn resting_contacts_hold_at_the_penetration_slop() {
    let (mut world, ids) = cube_stack(4);
    for _ in 0..600 {
        world.step(1.0 / 60.0);
    }
    let slop = world.config().penetration_slop;
    let contacts = world.contacts();
    assert_eq!(contacts.len(), 4, "expected floor + 3 cube interfaces");
    for manifold in contacts {
        assert_eq!(manifold.points.len(), 4, "one face contact = four points");
        for point in &manifold.points {
            assert!(
                point.penetration <= slop + 1.0e-9,
                "penetration {} exceeds slop {slop}",
                point.penetration
            );
        }
    }
    // Four cubes at 0.5 m with one slop each under the top cube.
    let top = world.body(*ids.last().expect("stack")).position();
    let ideal = HALF + 2.0 * HALF * 3.0;
    assert!(
        top[1] > ideal - 4.0 * slop - 5.0e-3 && top[1] <= ideal,
        "stack height {} not at the slop equilibrium ({ideal} ideal)",
        top[1]
    );
}

#[test]
fn resting_stack_transfers_its_weight_through_cached_impulses() {
    let (mut world, ids) = cube_stack(8);
    let floor = BodyId(0);
    for _ in 0..900 {
        world.step(1.0 / 60.0);
    }
    let dt = 1.0 / 60.0;
    let total_weight_impulse = 8.0 * 9.81 * dt;
    let floor_contacts: Vec<_> = world
        .contacts()
        .iter()
        .filter(|manifold| manifold.body_a == floor)
        .collect();
    assert_eq!(floor_contacts.len(), 1, "only the bottom cube touches");
    let normal_impulse: f64 = floor_contacts[0]
        .points
        .iter()
        .map(|point| point.normal_impulse)
        .sum();
    let error = (normal_impulse - total_weight_impulse).abs();
    assert!(
        error < 0.02 * total_weight_impulse,
        "floor carries {normal_impulse:.4} N·s, weight is {total_weight_impulse:.4}"
    );
    // The stack did not teleport or explode while holding still.
    for id in &ids {
        let p = world.body(*id).position();
        assert!(p[0].abs() < 0.3 && p[2].abs() < 0.3, "cube drifted: {p:?}");
    }
}

#[test]
fn without_warm_starting_the_same_stack_rocks_over() {
    let (mut world, ids) = cube_stack(8);
    world.config_mut().warm_start = false;
    let mut worst = 0.0_f64;
    for _ in 0..1800 {
        world.step(1.0 / 60.0);
        track_lateral_drift(&world, &ids, &mut worst);
    }
    assert!(
        worst > 0.8,
        "expected the non-warm-started stack to topple, drift was only {worst:.3} m"
    );
}

#[test]
fn warm_started_stacks_are_bit_deterministic() {
    let (mut left, left_ids) = cube_stack(6);
    let (mut right, right_ids) = cube_stack(6);
    for _ in 0..300 {
        left.step(1.0 / 60.0);
        right.step(1.0 / 60.0);
    }
    for (a, b) in left_ids.iter().zip(&right_ids) {
        let pa = left.body(*a).position();
        let pb = right.body(*b).position();
        assert_eq!(pa.map(f64::to_bits), pb.map(f64::to_bits));
        let va = left.body(*a).linear_velocity();
        let vb = right.body(*b).linear_velocity();
        assert_eq!(va.map(f64::to_bits), vb.map(f64::to_bits));
        let wa = left.body(*a).angular_velocity();
        let wb = right.body(*b).angular_velocity();
        assert_eq!(wa.map(f64::to_bits), wb.map(f64::to_bits));
    }
}
