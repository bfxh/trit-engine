//! A vertical capsule uses the same grid, but a rounded narrow phase.

use trit_sim::Sim;
use trit_spatial::{Aabb, Capsule, Shape};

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

#[test]
fn a_capsule_pushes_a_box_body_instead_of_passing_through_it() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 451, 0], Capsule::new(150, 300), [2_400, 0, 0], 1);
    sim.space_mut(7).add_body_mass(
        2,
        Aabb::new([2_000, 0, -200], [2_200, 900, 200]),
        [0, 0, 0],
        1,
    );
    for _ in 0..120 {
        sim.step(DT);
    }
    let space = sim.space(7).unwrap();
    let capsule = space.mover(1).unwrap().body();
    let boxed = space.mover(2).unwrap().body();
    assert!(
        capsule.max[0] <= boxed.min[0] + 1,
        "capsule passed into the box: {capsule:?} {boxed:?}"
    );
    assert!(boxed.center()[0] > 2_200, "the box never moved: {boxed:?}");
    assert_eq!(
        space.mover(1).unwrap().velocity()[0],
        1_200,
        "capsule velocity"
    );
    assert_eq!(space.mover(2).unwrap().velocity()[0], 1_200, "box velocity");
}

#[test]
fn a_box_body_pushes_a_capsule_instead_of_passing_through_it() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7).add_body_mass(
        1,
        Aabb::new([0, 0, -200], [200, 900, 200]),
        [2_400, 0, 0],
        1,
    );
    sim.space_mut(7)
        .add_capsule_mass(2, [1_500, 451, 0], Capsule::new(150, 300), [0, 0, 0], 1);
    for _ in 0..120 {
        sim.step(DT);
    }
    let space = sim.space(7).unwrap();
    let boxed = space.mover(1).unwrap().body();
    let capsule = space.mover(2).unwrap().body();
    assert!(
        boxed.max[0] <= capsule.min[0] + 1,
        "box passed into the capsule: {boxed:?} {capsule:?}"
    );
    assert!(
        capsule.center()[0] > 1_500,
        "the capsule never moved: {capsule:?}"
    );
}

#[test]
fn a_fast_capsule_cannot_tunnel_a_thin_body() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 451, 0], Capsule::new(150, 300), [600_000, 0, 0], 1);
    sim.space_mut(7).add_body_mass(
        2,
        Aabb::new([2_950, 0, -500], [3_000, 900, 500]),
        [0, 0, 0],
        1,
    );
    sim.step(100_000_000);
    let space = sim.space(7).unwrap();
    let capsule = space.mover(1).unwrap().body();
    let boxed = space.mover(2).unwrap().body();
    assert!(
        capsule.max[0] <= boxed.min[0] + 2,
        "tunnelled: {capsule:?} {boxed:?}"
    );
}

#[test]
fn a_capsule_contact_reports_the_rounded_normal() {
    let mut sim = Sim::new(2_000).with_contacts(true);
    sim.space_mut(7)
        .add_static_id(1, Aabb::new([-5_000, -1_000, -5_000], [5_000, 0, 5_000]));
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 700, 0], Capsule::new(150, 300), [0, -10_000, 0], 1);
    for _ in 0..60 {
        sim.step(DT);
    }
    let contact = sim
        .space(7)
        .unwrap()
        .contacts()
        .iter()
        .find(|contact| contact.body == 1)
        .expect("capsule-floor contact");
    assert_eq!(contact.axis, 1, "{contact:?}");
    assert_eq!(contact.normal, [0, 1_000, 0], "{contact:?}");
    assert!(
        contact.depth_mm <= 0 && contact.depth_mm >= -1,
        "{contact:?}"
    );
}

#[test]
fn two_capsules_stop_each_other_at_their_rounded_surfaces() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 451, 0], Capsule::new(150, 300), [2_400, 0, 0], 1);
    sim.space_mut(7).add_capsule_mass(
        2,
        [2_000, 451, 0],
        Capsule::new(150, 300),
        [-2_400, 0, 0],
        1,
    );
    for _ in 0..120 {
        sim.step(DT);
    }
    let space = sim.space(7).unwrap();
    let a = space.mover(1).unwrap().body();
    let b = space.mover(2).unwrap().body();
    assert!(a.max[0] <= b.min[0] + 1, "capsules overlapped: {a:?} {b:?}");
    assert_eq!(space.mover(1).unwrap().velocity()[0], 0);
    assert_eq!(space.mover(2).unwrap().velocity()[0], 0);
}

#[test]
fn a_capsule_stops_at_a_static_capsule_by_both_radii() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_static_capsule_id(1, [3_000, 450, 0], Capsule::new(200, 300));
    sim.space_mut(7)
        .add_capsule_mass(1, [0, 450, 0], Capsule::new(150, 300), [60_000, 0, 0], 1);
    for _ in 0..90 {
        sim.step(DT);
    }
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    assert!(
        body.max[0] <= 2_800,
        "capsule entered the static capsule: {body:?}"
    );
    assert!(
        body.max[0] >= 2_798,
        "capsule stopped short of the static capsule: {body:?}"
    );
}

#[test]
fn a_box_stops_at_a_static_capsule_by_its_radius() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_static_capsule_id(1, [3_000, 450, 0], Capsule::new(200, 300));
    sim.space_mut(7).add_body_mass(
        1,
        Aabb::new([-100, 0, -100], [100, 900, 100]),
        [60_000, 0, 0],
        1,
    );
    for _ in 0..90 {
        sim.step(DT);
    }
    let body = sim.space(7).unwrap().mover(1).unwrap().body();
    assert!(
        body.max[0] <= 2_800,
        "box entered the static capsule: {body:?}"
    );
    assert!(
        body.max[0] >= 2_798,
        "box stopped short of the static capsule: {body:?}"
    );
}

#[test]
fn a_capsule_rests_on_a_static_capsule_without_sinking() {
    let mut sim = Sim::new(2_000);
    sim.space_mut(7)
        .add_static_capsule_id(1, [0, 450, 0], Capsule::new(150, 300));
    // Bottom sphere at y = 900, exactly on the static capsule's top.
    sim.space_mut(7)
        .add_capsule_mass(2, [0, 1_350, 0], Capsule::new(150, 300), [0, 0, 0], 1);

    sim.step(DT);

    let body = sim.space(7).unwrap().mover(2).unwrap().body();
    assert!(
        (body.min[1] - 900).abs() <= 1,
        "vertical capsule normal pushed the rider into the platform: {body:?}"
    );
}

#[test]
fn a_static_capsule_can_translate_but_not_resize() {
    let mut sim = Sim::new(2_000);
    let capsule = Capsule::new(150, 300);
    sim.space_mut(7)
        .add_static_capsule_id(1, [0, 450, 0], capsule);
    let moved = capsule.aabb([400, 450, 0]);

    assert!(sim.space_mut(7).set_static_aabb(1, moved));
    let wall = &sim.space(7).unwrap().statics()[0];
    assert_eq!(wall.shape(), Shape::Capsule(capsule));
    assert_eq!(wall.aabb(), moved);

    assert!(!sim
        .space_mut(7)
        .set_static_aabb(1, Aabb::new([0, 0, -150], [150, 300, 150])));
    assert_eq!(sim.space(7).unwrap().statics()[0].aabb(), moved);
}
