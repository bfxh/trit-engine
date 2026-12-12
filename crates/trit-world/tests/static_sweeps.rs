//! Geometry that moves *through* a body in one edit.
//!
//! `move_static` is a teleport (M1.75), so nothing blocks it: a door can slide
//! from one side of a player to the other and the player is never touched. The
//! only place that knows both boxes is the edit, so the record is made there and
//! the next tick takes responsibility for it. Five claims:
//!
//! 1. a door sliding through a body records the crossing, with the distance to
//!    first contact;
//! 2. a door that ends *on* a body records no crossing — that is an overlap, and
//!    the checker has its own kind for it;
//! 3. a door moving in empty air records nothing;
//! 4. the record lasts one tick: a tick with no edits reports none;
//! 5. geometry only sweeps the bodies of its own zone.

use trit_spatial::{Aabb, Capsule};
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// A 200 mm door standing on the ground at x = 0.
fn door() -> Aabb {
    Aabb::new([-100, 0, -1_000], [100, 3_000, 1_000])
}

const DT: u64 = 16_666_667;

#[test]
fn a_door_sliding_through_a_body_records_the_crossing() {
    let mut world = World::new(2_000);
    let door_id = world.add_static(1, door());
    let body_id = world.spawn(1, cube([500, 100, 0], 100), [0, 0, 0], 1);

    // 0 -> 800: the box's path goes straight through the body at 400..600.
    assert!(world.move_static(1, door_id, Aabb::new([700, 0, -1_000], [900, 3_000, 1_000])));
    world.tick(DT);

    let sweeps = world.static_sweeps();
    assert_eq!(sweeps.len(), 1, "{sweeps:?}");
    assert_eq!(sweeps[0].zone, 1);
    assert_eq!(sweeps[0].geometry, door_id);
    assert_eq!(sweeps[0].body, body_id);
    // The door's face reaches the body after 300 mm (the sweep grows the target by
    // the door's half extents, so contact is at x = 300, not x = 400).
    assert_eq!(sweeps[0].travelled_mm, 300, "{sweeps:?}");
}

#[test]
fn a_door_that_ends_on_a_body_is_an_overlap_not_a_crossing() {
    let mut world = World::new(2_000);
    let door_id = world.add_static(1, door());
    world.spawn(1, cube([500, 100, 0], 100), [0, 0, 0], 1);

    // 300..500 overlaps the body's 400..600: it stopped inside it.
    assert!(world.move_static(1, door_id, Aabb::new([300, 0, -1_000], [500, 3_000, 1_000])));
    world.tick(DT);

    assert!(
        world.static_sweeps().is_empty(),
        "{:?}",
        world.static_sweeps()
    );
}

#[test]
fn a_door_moving_in_empty_air_records_nothing() {
    let mut world = World::new(2_000);
    let door_id = world.add_static(1, door());
    world.spawn(1, cube([5_000, 100, 0], 100), [0, 0, 0], 1);

    assert!(world.move_static(1, door_id, Aabb::new([700, 0, -1_000], [900, 3_000, 1_000])));
    world.tick(DT);

    assert!(
        world.static_sweeps().is_empty(),
        "{:?}",
        world.static_sweeps()
    );
}

#[test]
fn the_record_lasts_exactly_one_tick() {
    let mut world = World::new(2_000);
    let door_id = world.add_static(1, door());
    world.spawn(1, cube([500, 100, 0], 100), [0, 0, 0], 1);
    world.move_static(1, door_id, Aabb::new([700, 0, -1_000], [900, 3_000, 1_000]));

    world.tick(DT);
    assert_eq!(world.static_sweeps().len(), 1);
    world.tick(DT);
    assert!(
        world.static_sweeps().is_empty(),
        "a tick with no edits is not responsible for the previous tick's: {:?}",
        world.static_sweeps()
    );
}

#[test]
fn geometry_only_sweeps_its_own_zone() {
    let mut world = World::new(2_000);
    let door_id = world.add_static(1, door());
    // Same coordinates, another scene: a door on level 1 does not hit level 2.
    world.spawn(2, cube([500, 100, 0], 100), [0, 0, 0], 1);

    assert!(world.move_static(1, door_id, Aabb::new([700, 0, -1_000], [900, 3_000, 1_000])));
    world.tick(DT);

    assert!(
        world.static_sweeps().is_empty(),
        "{:?}",
        world.static_sweeps()
    );
}

#[test]
fn a_box_grazing_a_capsule_envelope_but_not_the_capsule_records_nothing() {
    let mut world = World::new(2_000);
    // 300 mm wide, 900 mm tall: envelope x/z = +/-150, y = 0..900.
    world.spawn_capsule_filtered(
        1,
        [0, 450, 0],
        Capsule::new(150, 300),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    // The 100 mm box passes at y = -50..50, z = 130..230. Its envelope overlaps
    // the capsule's envelope in y (0..50) and z (130..150) along the whole path,
    // but the closest real gap is 164 mm — more than the 150 mm radius.
    let start = Aabb::new([-550, -50, 130], [-450, 50, 230]);
    let id = world.add_static(1, start);
    let end = Aabb::new([450, -50, 130], [550, 50, 230]);
    assert!(world.move_static(1, id, end));
    world.tick(DT);

    assert!(
        world.static_sweeps().is_empty(),
        "the envelope grazed, the capsule did not: {:?}",
        world.static_sweeps()
    );
}

#[test]
fn a_capsule_corner_does_not_hide_a_real_crossing() {
    let mut world = World::new(2_000);
    world.spawn_capsule_filtered(
        1,
        [0, 450, 0],
        Capsule::new(150, 300),
        [0, 0, 0],
        1,
        1,
        u16::MAX,
    );
    // A 160 mm box at y = 0..160, z = 140..300 travels from x = -500 to +220.
    // The destination's envelope overlaps the capsule by 10 mm in x and z, so
    // the old endpoint test skipped the whole edit. The real closest gap at the
    // destination is 198 mm; the path crossed the capsule at x = -134.
    let start = Aabb::new([-580, 0, 140], [-420, 160, 300]);
    let id = world.add_static(1, start);
    let end = Aabb::new([140, 0, 140], [300, 160, 300]);
    assert!(world.move_static(1, id, end));
    world.tick(DT);

    let sweeps = world.static_sweeps();
    assert_eq!(sweeps.len(), 1, "{sweeps:?}");
    assert_eq!(sweeps[0].geometry, id);
    assert!(
        (360..=372).contains(&sweeps[0].travelled_mm),
        "first contact is near 366 mm, got {}",
        sweeps[0].travelled_mm
    );
}
