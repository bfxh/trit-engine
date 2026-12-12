//! A vertical capsule uses the same grid, but a rounded narrow phase.

use trit_sim::Sim;
use trit_spatial::{Aabb, Capsule};

const DT: u64 = 16_666_667;

fn wall() -> Sim {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_static_id(1, Aabb::new([3_000, 0, -2_000], [3_200, 2_000, 2_000]));
    sim
}

#[test]
fn a_capsule_stops_at_the_wall_by_its_radius() {
    let mut sim = wall();
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 450, 0], Capsule::new(150, 300), [60_000, 0, 0], 1);
    for _ in 0..60 {
        sim.step(DT);
    }
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    assert!(
        body.max[0] <= 3_000,
        "capsule centre passed the wall: {:?}",
        body
    );
    assert!(body.max[0] >= 2_998, "capsule stopped short: {:?}", body);
}

#[test]
fn a_capsule_lands_on_its_bottom_hemisphere() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_static_id(1, Aabb::new([-5_000, -1_000, -5_000], [5_000, 0, 5_000]));
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 1_500, 0], Capsule::new(150, 300), [0, -20_000, 0], 1);
    for _ in 0..120 {
        sim.step(DT);
    }
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    assert_eq!(
        body.min[1], 1,
        "feet rest one skin above the floor: {:?}",
        body
    );
    assert_eq!(body.max[1], 901, "{:?}", body);
}

#[test]
fn a_fast_capsule_cannot_tunnel_a_thin_wall() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_static_id(1, Aabb::new([2_950, 0, -500], [3_000, 2_000, 500]));
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 450, 0], Capsule::new(150, 300), [600_000, 0, 0], 1);
    sim.step(100_000_000);
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    assert!(body.max[0] <= 3_000, "tunnelled: {:?}", body);
}

#[test]
fn a_capsule_respects_the_static_layer_filter() {
    let mut sim = wall();
    assert!(sim.space_mut(7).set_static_filter(1, 0x0001, 0x0001));
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 450, 0], Capsule::new(150, 300), [60_000, 0, 0], 1);
    assert!(sim.space_mut(7).set_body_filter(1, 0x0002, 0x0002));
    for _ in 0..60 {
        sim.step(DT);
    }
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    assert!(
        body.min[0] > 3_000,
        "capsule should ignore the wall: {:?}",
        body
    );
}

#[test]
fn a_capsule_rounds_over_a_low_lip_instead_of_stopping_like_a_box() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_static_id(1, Aabb::new([-5_000, -1_000, -5_000], [5_000, 0, 5_000]));
    sim.space_mut(7)
        .add_static_id(2, Aabb::new([1_000, 0, -1_000], [4_000, 100, 1_000]));
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 451, 0], Capsule::new(150, 300), [2_400, 0, 0], 1);
    for _ in 0..120 {
        sim.step(DT);
    }
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    // A box with half 150 would stop with its centre at x = 850. The bottom
    // hemisphere leans over the 100 mm lip, lifts 7 mm and reaches x = 860.
    assert!(body.center()[0] > 852, "not rounded: {:?}", body);
    assert!(body.max[0] > 1_000, "no overhang: {:?}", body);
    assert!(body.center()[1] > 452, "did not ride the lip: {:?}", body);
}
