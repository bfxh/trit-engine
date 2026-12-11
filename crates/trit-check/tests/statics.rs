//! Level geometry in the check set.
//!
//! Before M1.76 the checker only knew bodies, so the most common "穿模" in a real
//! game — a prop standing inside a wall, or a fast body on the far side of one —
//! produced a clean report. These six claims are about that gap:
//!
//! 1. a body inside geometry is reported, with the geometry's own id;
//! 2. flush is not inside;
//! 3. a body that crossed a wall between two ticks is reported even though
//!    neither end overlaps;
//! 4. geometry in another zone is not compared;
//! 5. the body-only entry stays blind, on purpose, so callers that never had
//!    geometry keep their old meaning;
//! 6. the gate treats geometry overlap as overlap: unaccounted by any push.

use trit_check::{
    check, check_with, check_world, Body, CheckConfig, Gate, GateVerdict, Kind, Point, Scene,
    StaticBody, World as SceneWorld,
};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// A 200 mm-thick wall standing on the ground at x = 0, tall and deep.
fn wall() -> Aabb {
    Aabb::new([-100, 0, -1_000], [100, 3_000, 1_000])
}

#[test]
fn a_body_inside_a_wall_is_a_static_overlap() {
    let mut world = World::new(2_000);
    let wall_id = world.add_static(1, wall());
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);

    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(report.count(Kind::StaticOverlap), 1, "{}", report.summary());
    let finding = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::StaticOverlap)
        .expect("static overlap");
    assert_eq!(finding.other, Some(wall_id), "the wall's own id");
    assert_eq!(finding.amount_mm, 200, "the body is fully inside 200 mm");
    assert_eq!(report.count(Kind::Interpenetration), 0);
}

#[test]
fn flush_against_a_wall_is_not_inside_it() {
    let mut world = World::new(2_000);
    world.add_static(1, wall());
    // x spans 200..400: touching the wall's +x face, sharing no volume.
    world.spawn(1, cube([300, 100, 0], 100), [0, 0, 0], 1);

    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(report.count(Kind::StaticOverlap), 0, "{}", report.summary());
    assert_eq!(report.static_pairs(), 1, "the pair was tested, not skipped");
    assert!(report.is_clean(), "{}", report.summary());
}

#[test]
fn a_body_that_crossed_a_wall_between_ticks_is_a_static_pass_through() {
    let geometry = StaticBody::new(9, 1, wall());
    // -600..-400 to 400..600: no overlap with the wall at either end.
    let mover = Body::new(1, 1, Point::new(500, 100, 0), 100).moved_from(Point::new(-500, 100, 0));

    let report = check_with(&[mover], &[geometry], None, &CheckConfig::default());
    assert_eq!(
        report.count(Kind::StaticPassThrough),
        1,
        "{}",
        report.summary()
    );
    assert_eq!(report.count(Kind::StaticOverlap), 0, "{}", report.summary());
    let finding = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::StaticPassThrough)
        .expect("static pass-through");
    assert_eq!(finding.other, Some(9));
    // From x = -500 to the grown wall face at x = -200 (the wall grown by the
    // body's half extent): 300 mm before first contact, not the full 1000 mm.
    assert_eq!(finding.amount_mm, 300);
}

#[test]
fn geometry_in_another_zone_is_not_compared() {
    let mut world = World::new(2_000);
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    // Same coordinates, different zone: a doorway between two levels, not a bug.
    world.add_static(2, wall());

    let report = check_world(&world, None, &CheckConfig::default());
    assert!(report.is_clean(), "{}", report.summary());
    assert_eq!(report.statics(), 1, "geometry is counted");
    assert_eq!(report.static_pairs(), 0, "but never compared across zones");
}

#[test]
fn the_body_only_entry_stays_blind() {
    let body = Body::new(1, 1, Point::new(0, 100, 0), 100);
    let geometry = StaticBody::new(9, 1, wall());

    let blind = check(&[body], None, &CheckConfig::default());
    assert!(blind.is_clean(), "{}", blind.summary());
    assert_eq!(blind.statics(), 0);
    assert!(
        !blind.summary().contains("statics"),
        "a body-only summary keeps its old wording: {}",
        blind.summary()
    );

    let seeing = check_with(&[body], &[geometry], None, &CheckConfig::default());
    assert_eq!(seeing.count(Kind::StaticOverlap), 1, "{}", seeing.summary());
}

#[test]
fn the_gate_calls_geometry_overlap_unaccounted_when_nothing_pushed() {
    let mut world = World::new(2_000);
    world.add_static(1, wall());
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);

    let mut gate = Gate::default();
    // No tick has run: nothing can have pushed, so this is not "resolved".
    let verdict = gate.judge(&world);
    match verdict {
        GateVerdict::Unexplained {
            pairs,
            depth_mm,
            zone,
        } => {
            assert_eq!(pairs, 1);
            assert_eq!(depth_mm, 200);
            assert_eq!(zone, Some(1));
        }
        other => panic!("expected unexplained, got {other:?}"),
    }
    assert!(!gate.is_ok(), "{}", gate.summary());
    assert_eq!(gate.dirty_zones(), 1);
    assert_eq!(gate.zones()[0].zone, 1);
}

#[test]
fn a_streamed_scene_brings_its_own_geometry() {
    let mut scenes = SceneWorld::new(CheckConfig::default());
    scenes.add(
        Scene::new(1, Point::ZERO)
            .with_bodies(vec![Body::new(1, 1, Point::new(0, 100, 0), 100)])
            .with_statics(vec![StaticBody::new(9, 1, wall())]),
    );
    // A level 60 m away with a body at its own origin: not this bug.
    scenes.add(
        Scene::new(2, Point::new(60_000, 0, 0)).with_bodies(vec![Body::new(
            2,
            2,
            Point::new(0, 100, 0),
            100,
        )]),
    );

    let report = scenes.check();
    let scene = report.scene(1).expect("scene 1 report");
    assert_eq!(scene.count(Kind::StaticOverlap), 1, "{}", scene.summary());
    assert_eq!(scene.statics(), 1);
    assert!(report.scene(2).expect("scene 2 report").is_clean());

    // Geometry unloads like anything else in a streamed level, and the cached
    // report must not keep saying "a body is in a wall" after it is gone.
    scenes
        .scene_mut(1)
        .expect("scene 1")
        .set_statics(Vec::new());
    let after = scenes.check();
    assert!(after.is_clean(), "{}", after.summary());
    assert_eq!(after.dirty_scenes(), 1);
}

#[test]
fn the_world_bridge_reports_a_moved_wall_crossing_a_body() {
    let mut world = World::new(2_000);
    let door_id = world.add_static(1, wall());
    let body_id = world.spawn(1, cube([500, 100, 0], 100), [0, 0, 0], 1);
    // 0 -> 800: the wall's path goes through the crate, which never gets a frame
    // in which it is touching anything.
    assert!(world.move_static(1, door_id, Aabb::new([700, 0, -1_000], [900, 3_000, 1_000])));
    world.tick(16_666_667);

    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(report.count(Kind::StaticSweep), 1, "{}", report.summary());
    let finding = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::StaticSweep)
        .expect("static sweep");
    assert_eq!(finding.id, body_id);
    assert_eq!(finding.other, Some(door_id));
    assert_eq!(finding.amount_mm, 300, "first contact after 300 mm");
    assert_eq!(report.count(Kind::StaticOverlap), 0, "{}", report.summary());
}
