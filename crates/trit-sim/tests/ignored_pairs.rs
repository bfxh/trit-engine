//! Ignored body pairs: canonical storage and the three solver hooks that skip
//! them (push, contact observation, swept motion).

use trit_sim::Sim;
use trit_spatial::Aabb;

const DT: u64 = 1_000_000_000 / 60;

fn boxes(sim: &mut Sim, a: Aabb, b: Aabb) {
    let space = sim.space_mut(7);
    space.add_body_mass(2, a, [0, 0, 0], 1);
    space.add_body_mass(5, b, [0, 0, 0], 1);
}

#[test]
fn ignored_pairs_are_canonical_sorted_deduplicated_and_clearable() {
    let mut sim = Sim::new(2_000);
    let space = sim.space_mut(7);
    space.set_ignored_pairs([(5, 2), (2, 5), (1, 9), (3, 3), (5, 2)]);
    assert_eq!(space.ignored_pairs(), &[(1, 9), (2, 5), (3, 3)]);
    assert!(space.ignores_pair(5, 2));
    assert!(space.ignores_pair(2, 5));
    assert!(space.ignores_pair(3, 3));
    assert!(!space.ignores_pair(2, 4));
    assert!(space.ignores_pair(9, 1), "lookup is symmetric");
    assert!(!space.ignores_pair(1, 8));

    // Same id as the matching pair is different from an unrelated pair.
    space.set_ignored_pairs([(7, 7)]);
    assert!(space.ignores_pair(7, 7));
    assert!(!space.ignores_pair(7, 8));

    space.set_ignored_pairs(Vec::<(u64, u64)>::new());
    assert!(space.ignored_pairs().is_empty());
    assert!(!space.ignores_pair(5, 2));
}

#[test]
fn ignored_pair_skips_contact_observation_and_push_until_cleared() {
    let mut sim = Sim::new(2_000).with_contacts(true).with_push_passes(0);
    // Centres 0 and 40, half extents 50: 60 mm overlap on x.
    boxes(
        &mut sim,
        Aabb::new([-50, -50, -50], [50, 50, 50]),
        Aabb::new([-10, -50, -50], [90, 50, 50]),
    );
    sim.space_mut(7).set_ignored_pairs([(5, 2)]);
    sim.step(DT);
    assert!(
        sim.contacts().next().is_none(),
        "an ignored pair must not be reported as a contact"
    );
    let a = sim.space(7).unwrap().mover(2).unwrap().body().center();
    let b = sim.space(7).unwrap().mover(5).unwrap().body().center();
    assert_eq!(a, [0, 0, 0]);
    assert_eq!(b, [40, 0, 0]);

    // Clearing the table lets the observer see the overlap on the next step.
    sim.space_mut(7).set_ignored_pairs([]);
    sim.step(DT);
    assert!(
        sim.contacts().next().is_some(),
        "a normal pair is reported once no longer ignored"
    );
}

#[test]
fn ignored_pair_skips_push_and_swept_stop() {
    // Push pass: with overlap resolution on, an ignored pair stays overlapping.
    let mut sim = Sim::new(2_000).with_contacts(true);
    boxes(
        &mut sim,
        Aabb::new([-50, -50, -50], [50, 50, 50]),
        Aabb::new([-10, -50, -50], [90, 50, 50]),
    );
    sim.space_mut(7).set_ignored_pairs([(2, 5)]);
    for _ in 0..5 {
        sim.step(DT);
    }
    assert_eq!(
        sim.space(7).unwrap().mover(2).unwrap().body().center(),
        [0, 0, 0]
    );
    assert_eq!(
        sim.space(7).unwrap().mover(5).unwrap().body().center(),
        [40, 0, 0]
    );
    assert!(sim.contacts().next().is_none());

    // Swept pass: two movers crossing in one step pass through each other when
    // ignored; a normal pair is stopped at the touching face instead.
    let slow_a = Aabb::new([-20, -20, -20], [20, 20, 20]);
    let slow_b = Aabb::new([80, -20, -20], [120, 20, 20]);
    let mut control = Sim::new(2_000);
    {
        let space = control.space_mut(7);
        space.add_body_mass(2, slow_a, [1_000, 0, 0], 1);
        space.add_body_mass(5, slow_b, [-1_000, 0, 0], 1);
    }
    control.step(1_000_000_000);
    let control_a = control.space(7).unwrap().mover(2).unwrap().body();
    let control_b = control.space(7).unwrap().mover(5).unwrap().body();
    assert!(
        (control_a.max[0] - control_b.min[0]).abs() <= 2,
        "control pair stops at the faces: {control_a:?} {control_b:?}"
    );
    assert!(
        control_a.max[0] <= 50 && control_b.min[0] >= 50,
        "control pair is stopped in the middle: {control_a:?} {control_b:?}"
    );

    let mut ignored = Sim::new(2_000);
    {
        let space = ignored.space_mut(7);
        space.add_body_mass(2, slow_a, [1_000, 0, 0], 1);
        space.add_body_mass(5, slow_b, [-1_000, 0, 0], 1);
        space.set_ignored_pairs([(5, 2)]);
    }
    ignored.step(1_000_000_000);
    let ignored_a = ignored.space(7).unwrap().mover(2).unwrap().body();
    let ignored_b = ignored.space(7).unwrap().mover(5).unwrap().body();
    assert!(
        ignored_a.min[0] > 500,
        "ignored mover should pass through: {ignored_a:?}"
    );
    assert!(
        ignored_b.max[0] < -500,
        "ignored mover should pass through: {ignored_b:?}"
    );
}
