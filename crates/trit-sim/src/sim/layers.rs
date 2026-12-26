//! `layers` for `sim.rs`, split out in round 106: same tests,
//! same module path, the production file stays readable.

use trit_spatial::Aabb;

use crate::{Sim, LAYER_DEFAULT};

const WALL: u16 = 2;
const BULLET: u16 = 4;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// One tick of 100 ms at 60 m/s: 6 m, several times the wall.
fn fly(sim: &mut Sim) {
    sim.step(100_000_000);
}

fn arena() -> Sim {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_static_id(9, cube([3_000, 500, 0], 250));
    assert!(sim.space_mut(7).set_static_filter(9, WALL, u16::MAX));
    // Flush against the wall face at 2 750: a held key makes no progress
    // from the first tick, which is what the blocked-tick tests assert.
    sim.space_mut(7)
        .add_body(1, cube([2_450, 500, 0], 300), [60_000, 0, 0]);
    sim
}

#[test]
fn a_bullet_passes_a_wall_it_ignores() {
    let mut sim = arena();
    assert!(sim.space_mut(7).set_body_filter(1, BULLET, LAYER_DEFAULT));
    fly(&mut sim);
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    assert!(body.min[0] > 3_000, "bullet stopped at {:?}", body);
}

#[test]
fn a_body_on_a_layer_the_wall_reacts_to_is_stopped() {
    let mut sim = arena();
    fly(&mut sim);
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    assert!(body.max[0] <= 2_750, "body reached {:?}", body);
}

#[test]
fn one_side_ignoring_is_not_enough() {
    // The bullet reacts to the wall, the wall does not react to the bullet:
    // the pair still does not interact. Otherwise the outcome would depend
    // on which body the solver visited first.
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_static_id(9, cube([3_000, 500, 0], 250));
    assert!(sim.space_mut(7).set_static_filter(9, WALL, 1));
    sim.space_mut(7)
        .add_body(1, cube([0, 500, 0], 300), [60_000, 0, 0]);
    assert!(sim.space_mut(7).set_body_filter(1, BULLET, u16::MAX));
    fly(&mut sim);
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    assert!(body.min[0] > 3_000, "bullet stopped at {:?}", body);
}

#[test]
fn ignored_pairs_do_not_touch() {
    let mut sim = Sim::new(2_000).with_contacts(true);
    sim.space_mut(7)
        .add_body_mass(1, cube([500, 500, 0], 300), [0; 3], 0);
    sim.space_mut(7)
        .add_body_mass(2, cube([700, 500, 0], 300), [0; 3], 0);
    assert!(sim.space_mut(7).set_body_filter(1, 1, 1));
    assert!(sim.space_mut(7).set_body_filter(2, 2, 2));
    sim.step(8_333_333);
    assert!(sim.space(7).unwrap().contacts().is_empty());
}

#[test]
fn a_body_held_against_a_wall_counts_blocked_ticks() {
    let mut sim = arena();
    for _ in 0..5 {
        assert!(sim.space_mut(7).set_velocity(1, [60_000, 0, 0]));
        sim.step(100_000_000);
    }
    assert_eq!(sim.space(7).unwrap().mover(1).unwrap().blocked_ticks(), 5);
}

#[test]
fn releasing_the_key_resets_the_count() {
    let mut sim = arena();
    for _ in 0..3 {
        assert!(sim.space_mut(7).set_velocity(1, [60_000, 0, 0]));
        sim.step(100_000_000);
    }
    assert_eq!(sim.space(7).unwrap().mover(1).unwrap().blocked_ticks(), 3);
    assert!(sim.space_mut(7).set_velocity(1, [-60_000, 0, 0]));
    sim.step(100_000_000);
    assert_eq!(sim.space(7).unwrap().mover(1).unwrap().blocked_ticks(), 0);
}

#[test]
fn ignored_pairs_do_not_push() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_body_mass(1, cube([500, 500, 0], 300), [0; 3], 1);
    sim.space_mut(7)
        .add_body_mass(2, cube([700, 500, 0], 300), [0; 3], 1);
    assert!(sim.space_mut(7).set_body_filter(1, 1, 1));
    assert!(sim.space_mut(7).set_body_filter(2, 2, 2));
    sim.step(8_333_333);
    let space = sim.space(7).unwrap();
    assert_eq!(space.mover(1).unwrap().body().center(), [500, 500, 0]);
    assert_eq!(space.mover(2).unwrap().body().center(), [700, 500, 0]);
}
