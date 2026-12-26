//! A vertical capsule can be a moving platform, not only a wall.
//!
//! M1.113 gave static bodies a real shape but kept `move_static` and platforms
//! box-only. These tests pin the next step: a capsule static may translate while
//! keeping its shape, a capsule platform carries riders on its spherical cap,
//! and a moving capsule records the same one-tick sweep history a moving box
//! does.

use trit_spatial::{Aabb, Capsule, Shape};
use trit_world::World;

const DT: u64 = 100_000_000;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn body_aabb(world: &World, id: u64) -> Aabb {
    world.zone(7).unwrap().body(id).unwrap().aabb()
}

#[test]
fn a_capsule_platform_carries_a_capsule_rider() {
    let mut world = World::new(1_000);
    let platform = world.add_capsule_platform(
        7,
        [0, 500, 0],
        Capsule::new(200, 100),
        [0, 1_000, 0],
        1,
        u16::MAX,
    );
    // The platform's envelope top is y = 800; the rider's bottom sphere sits on it.
    let capsule = world.spawn_capsule_filtered(
        7,
        [0, 1_000, 0],
        Capsule::new(100, 100),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );

    world.tick(DT);

    let wall = &world.zones()[0].statics()[0];
    assert_eq!(
        wall.shape(),
        Shape::Capsule(Capsule::new(200, 100)),
        "the platform keeps its shape"
    );
    assert_eq!(
        wall.aabb().center(),
        [0, 600, 0],
        "the platform rose by 100"
    );
    assert_eq!(
        world.static_prev_aabb(platform).unwrap().center(),
        [0, 500, 0],
        "the previous envelope is the pre-move one"
    );
    assert!(
        (1_100..=1_102).contains(&body_aabb(&world, capsule).center()[1]),
        "capsule rider followed the top: {:?}",
        body_aabb(&world, capsule)
    );
    assert!(
        world.static_sweeps().is_empty(),
        "a carried body is not a crossing: {:?}",
        world.static_sweeps()
    );
    assert_eq!(
        world
            .zone(7)
            .unwrap()
            .body(capsule)
            .unwrap()
            .support_velocity_mm_s,
        [0, 1_000, 0],
        "the capsule rider records the platform velocity"
    );
}

#[test]
fn a_capsule_platform_carries_an_off_center_capsule_on_its_curved_top() {
    let mut world = World::new(1_000);
    world.add_capsule_platform(
        7,
        [0, 500, 0],
        Capsule::new(200, 100),
        [0, 1_000, 0],
        1,
        u16::MAX,
    );
    // Top sphere centre y = 600. With radii 200 + 100 and centres 200 apart,
    // the vertical centre gap is sqrt(300^2 - 200^2) = 223, so the rider's
    // bottom is at 723, not at the envelope top 800.
    let capsule = world.spawn_capsule_filtered(
        7,
        [200, 923, 0],
        Capsule::new(100, 100),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );

    world.tick(DT);

    let aabb = body_aabb(&world, capsule);
    assert!(
        (200..=202).contains(&aabb.center()[0]),
        "the vertical lift keeps x: {aabb:?}"
    );
    assert!(
        (1_022..=1_024).contains(&aabb.center()[1]),
        "the rider follows the curved cap, not the flat envelope top: {aabb:?}"
    );
    assert_eq!(
        world
            .zone(7)
            .unwrap()
            .body(capsule)
            .unwrap()
            .support_velocity_mm_s,
        [0, 1_000, 0],
        "the off-centre capsule records the platform velocity"
    );
}

#[test]
fn a_capsule_platform_carries_an_off_center_box_on_its_curved_top() {
    let mut world = World::new(1_000);
    world.add_capsule_platform(
        7,
        [0, 500, 0],
        Capsule::new(200, 100),
        [0, 1_000, 0],
        1,
        u16::MAX,
    );
    // The box footprint reaches x = 100, so its highest support under the cap
    // is sqrt(200^2 - 100^2) = 173 below the top: bottom = 773.
    let box_rider = world.spawn(7, cube([150, 823, 0], 50), [0, 0, 0], 1);

    world.tick(DT);

    let aabb = body_aabb(&world, box_rider);
    assert!(
        (922..=924).contains(&aabb.center()[1]),
        "the box follows the cap at its nearest footprint point: {aabb:?}"
    );
    assert_eq!(
        world
            .zone(7)
            .unwrap()
            .body(box_rider)
            .unwrap()
            .support_velocity_mm_s,
        [0, 1_000, 0],
        "the off-centre box records the platform velocity"
    );
}

#[test]
fn a_capsule_platform_carries_a_box_rider() {
    let mut world = World::new(1_000);
    world.add_capsule_platform(
        7,
        [0, 500, 0],
        Capsule::new(200, 100),
        [0, 1_000, 0],
        1,
        u16::MAX,
    );
    let box_rider = world.spawn(7, cube([0, 850, 0], 50), [0, 0, 0], 1);

    world.tick(DT);

    assert!(
        (950..=952).contains(&body_aabb(&world, box_rider).center()[1]),
        "box rider followed the top: {:?}",
        body_aabb(&world, box_rider)
    );
    assert_eq!(
        world
            .zone(7)
            .unwrap()
            .body(box_rider)
            .unwrap()
            .support_velocity_mm_s,
        [0, 1_000, 0],
        "the box rider records the capsule platform velocity"
    );
}

#[test]
fn a_capsule_platform_does_not_carry_a_box_centre_past_its_radius() {
    let mut world = World::new(1_000);
    // Radius 200, so the top disc ends at x = 200. The box's envelope reaches
    // x = 150..350 and overlaps the disc, but its centre is outside the top.
    world.add_capsule_platform(
        7,
        [0, 500, 0],
        Capsule::new(200, 100),
        [500, 0, 0],
        1,
        u16::MAX,
    );
    let box_rider = world.spawn(7, cube([250, 850, 0], 50), [0, 0, 0], 1);

    world.tick(DT);

    assert_eq!(
        body_aabb(&world, box_rider).center()[0],
        250,
        "leaning past the top disc is not standing on it"
    );
}

#[test]
fn a_static_capsule_translates_but_cannot_change_its_envelope() {
    let mut world = World::new(1_000);
    let id = world.add_static_capsule_asset(7, [0, 500, 0], Capsule::new(100, 200), 0);
    let old = Aabb::new([-100, 200, -100], [100, 800, 100]);
    let moved = Aabb::new([300, 200, -100], [500, 800, 100]);

    assert!(world.move_static(7, id, moved));
    assert_eq!(
        world.zones()[0].statics()[0].shape(),
        Shape::Capsule(Capsule::new(100, 200))
    );
    assert_eq!(world.zones()[0].statics()[0].aabb().center(), [400, 500, 0]);
    assert!(world.overlaps(7, old).statics.is_empty());
    assert_eq!(world.overlaps(7, moved).statics, vec![id]);

    // A different envelope would no longer be the same capsule.
    let resized = Aabb::new([0, 0, -100], [100, 100, 100]);
    assert!(!world.move_static(7, id, resized));
    assert_eq!(world.zones()[0].statics()[0].aabb().center(), [400, 500, 0]);

    // Changing layers must not quietly rebuild the capsule as a box.
    assert!(world.set_static_filter(7, id, 2, 3));
    assert_eq!(
        world.zones()[0].statics()[0].shape(),
        Shape::Capsule(Capsule::new(100, 200))
    );
}

#[test]
fn a_moving_capsule_records_a_sweep_through_a_box() {
    let mut world = World::new(2_000);
    // Envelope x/z = -150..150, y = 0..900; moving to x = 1050..1350.
    let id = world.add_static_capsule_asset(1, [0, 450, 0], Capsule::new(150, 300), 0);
    let body = world.spawn(1, cube([800, 100, 0], 100), [0, 0, 0], 1);
    let moved = Aabb::new([1_050, 0, -150], [1_350, 900, 150]);

    assert!(world.move_static(1, id, moved));
    world.tick(16_666_667);

    let sweeps = world.static_sweeps();
    assert_eq!(sweeps.len(), 1, "{sweeps:?}");
    assert_eq!(sweeps[0].geometry, id);
    assert_eq!(sweeps[0].body, body);
    // The capsule's surface reaches the box's near face at x = 700 after the
    // centre has travelled 700 - 150 = 550 mm.
    assert!(
        (548..=552).contains(&sweeps[0].travelled_mm),
        "first contact near 550 mm, got {}",
        sweeps[0].travelled_mm
    );
}

#[test]
fn a_moving_capsule_records_a_sweep_through_a_capsule() {
    let mut world = World::new(2_000);
    let id = world.add_static_capsule_asset(1, [0, 450, 0], Capsule::new(200, 200), 0);
    let body = world.spawn_capsule_filtered(
        1,
        [800, 450, 0],
        Capsule::new(150, 150),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    let moved = Aabb::new([1_050, 50, -200], [1_450, 850, 200]);

    assert!(world.move_static(1, id, moved));
    world.tick(16_666_667);

    let sweeps = world.static_sweeps();
    assert_eq!(sweeps.len(), 1, "{sweeps:?}");
    assert_eq!(sweeps[0].geometry, id);
    assert_eq!(sweeps[0].body, body);
    // Capsule surfaces touch when their centres are 200 + 150 mm apart:
    // 800 - 350 = 450 mm of travel.
    assert!(
        (448..=452).contains(&sweeps[0].travelled_mm),
        "first contact near 450 mm, got {}",
        sweeps[0].travelled_mm
    );
}

#[test]
fn a_capsule_platform_projects_a_horizontal_push_onto_the_cap() {
    let mut world = World::new(1_000);
    world.add_capsule_platform(
        7,
        [0, 500, 0],
        Capsule::new(200, 100),
        [500, 0, 0],
        1,
        u16::MAX,
    );
    let rider = world.spawn_capsule_filtered(
        7,
        [200, 923, 0],
        Capsule::new(100, 100),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );

    world.tick(DT);

    let aabb = body_aabb(&world, rider);
    assert!(
        (250..=252).contains(&aabb.center()[0]),
        "the carry is still the platform delta: {aabb:?}"
    );
    let support = world
        .zone(7)
        .unwrap()
        .body(rider)
        .unwrap()
        .support_velocity_mm_s;
    assert!(
        (270..=285).contains(&support[0]),
        "the horizontal push loses its normal component: {support:?}"
    );
    assert!(
        (-255..=-240).contains(&support[1]),
        "the tangent points down the cap: {support:?}"
    );
    assert_eq!(support[2], 0);
}

#[test]
fn a_partial_friction_capsule_platform_carries_half_the_push() {
    let mut world = World::new(1_000);
    let platform = world.add_capsule_platform(
        7,
        [0, 500, 0],
        Capsule::new(200, 100),
        [200, 0, 0],
        1,
        u16::MAX,
    );
    assert!(world.set_platform_friction(platform, 500));
    let rider = world.spawn_capsule_filtered(
        7,
        [200, 923, 0],
        Capsule::new(100, 100),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );

    world.tick(DT);

    let aabb = body_aabb(&world, rider);
    assert!(
        (210..=220).contains(&aabb.center()[0]),
        "half of the 20 mm platform delta: {aabb:?}"
    );
    let support = world
        .zone(7)
        .unwrap()
        .body(rider)
        .unwrap()
        .support_velocity_mm_s;
    assert!(
        (50..=65).contains(&support[0]),
        "half the tangent push: {support:?}"
    );
    assert!(
        (-55..=-45).contains(&support[1]),
        "the cap tangent still points down-slope: {support:?}"
    );
    assert_eq!(support[2], 0);
}

#[test]
fn a_capsule_platform_projects_a_box_push_onto_the_nearest_cap_point() {
    let mut world = World::new(1_000);
    world.add_capsule_platform(
        7,
        [0, 500, 0],
        Capsule::new(200, 100),
        [500, 0, 0],
        1,
        u16::MAX,
    );
    let rider = world.spawn(7, cube([150, 823, 0], 50), [0, 0, 0], 1);

    world.tick(DT);

    let aabb = body_aabb(&world, rider);
    assert!(
        (200..=202).contains(&aabb.center()[0]),
        "the box is carried by the platform delta: {aabb:?}"
    );
    let support = world
        .zone(7)
        .unwrap()
        .body(rider)
        .unwrap()
        .support_velocity_mm_s;
    assert!(
        (365..=385).contains(&support[0]),
        "the box push is projected at its nearest footprint point: {support:?}"
    );
    assert!(
        (-225..=-205).contains(&support[1]),
        "the flat bottom inherits a down-slope component: {support:?}"
    );
    assert_eq!(support[2], 0);
}

#[test]
fn a_capsule_platform_releases_a_rider_with_its_tangent_velocity() {
    let mut world = World::new(1_000);
    let platform = world.add_capsule_platform(
        7,
        [0, 500, 0],
        Capsule::new(200, 100),
        [500, 0, 0],
        1,
        u16::MAX,
    );
    let rider = world.spawn_capsule_filtered(
        7,
        [200, 923, 0],
        Capsule::new(100, 100),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    world.tick(DT);

    world.remove_static(7, platform);
    world.tick(DT);

    let velocity = world.zone(7).unwrap().body(rider).unwrap().velocity_mm_s;
    assert!(
        (270..=285).contains(&velocity[0]),
        "the horizontal part is inherited after projection: {velocity:?}"
    );
    assert!(
        (-255..=-240).contains(&velocity[1]),
        "the rider leaves down the cap, not on the flat top: {velocity:?}"
    );
    assert_eq!(velocity[2], 0);
}

#[test]
fn a_capsule_platform_round_trips_scene_version_twelve() {
    let mut world = World::new(1_000);
    let id = world.add_capsule_platform(
        1,
        [0, 500, 0],
        Capsule::new(200, 100),
        [0, 1_000, 0],
        1,
        u16::MAX,
    );
    assert!(world.set_platform_friction(id, 250));

    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 14\n"), "{text}");
    assert!(
        text.contains("static 1 1 -200 200 -200 200 800 200 1 65535 0 capsule:200:100 grip:1000"),
        "{text}"
    );
    assert!(
        text.contains("platform 1 1 0 1000 0 friction:250 grip:0"),
        "{text}"
    );

    let back = World::from_scene_text(&text).expect("parse");
    let platform = back.platform(id).expect("platform");
    assert_eq!(platform.friction_permille, 250);
    assert_eq!(
        back.zones()[0].statics()[0].shape(),
        Shape::Capsule(Capsule::new(200, 100))
    );
}
