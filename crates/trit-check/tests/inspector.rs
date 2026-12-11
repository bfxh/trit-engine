//! One switch, three policies: the inspector is only worth having if choosing a
//! mode really chooses the behaviour underneath.

use trit_check::{CheckConfig, GateVerdict, InspectionMode, Inspector};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// Four zones, two bodies each; zones `dirty` get a 50 mm overlap.
fn four_zones(dirty: &[u64]) -> World {
    let mut world = World::new(2_000);
    for zone in 0..4u64 {
        world.spawn(zone, cube([0, 100, 0], 100), [0, 0, 0], 1);
        let x = if dirty.contains(&zone) { 150 } else { 400 };
        world.spawn(zone, cube([x, 100, 0], 100), [0, 0, 0], 1);
    }
    world
}

#[test]
fn audit_mode_checks_every_zone_in_one_frame() {
    let world = four_zones(&[1, 3]);
    let mut inspector = Inspector::new(CheckConfig::default());
    assert_eq!(inspector.mode(), InspectionMode::Audit);
    let frame = inspector.frame(&world, None);
    assert_eq!(frame.mode, InspectionMode::Audit);
    assert_eq!(frame.zone, None);
    assert_eq!(frame.findings(), 2, "one per dirty zone");
    assert!(!frame.is_clean());
    assert_eq!(inspector.checker().zone_checks(), 4, "all four zones");
}

#[test]
fn rotate_mode_audits_one_zone_per_frame() {
    let world = four_zones(&[2]);
    let mut inspector = Inspector::with_mode(CheckConfig::default(), InspectionMode::Rotate);
    let mut seen = Vec::new();
    let mut dirty = Vec::new();
    for _ in 0..4 {
        let frame = inspector.frame(&world, None);
        seen.push(frame.zone.expect("a zone per turn"));
        if frame.findings() > 0 {
            dirty.push(frame.zone);
        }
    }
    assert_eq!(seen, vec![0, 1, 2, 3], "cursor order");
    assert_eq!(dirty, vec![Some(2)], "only zone 2's turn sees it");
    assert_eq!(inspector.checker().zone_checks(), 4);
    assert_eq!(inspector.checker().cycles(), 1, "one full coverage");
}

#[test]
fn gate_mode_needs_a_tick_and_reads_the_books() {
    let mut world = World::new(2_000).with_push_passes(0);
    world.spawn(2, cube([0, 100, 0], 100), [0, 0, 0], 1);
    world.spawn(2, cube([150, 100, 0], 100), [0, 0, 0], 1);
    let mut inspector = Inspector::with_mode(CheckConfig::default(), InspectionMode::Gate);
    let frame = inspector.frame(&world, None);
    assert_eq!(frame.gate, None, "nothing has ticked yet");
    assert!(frame.report.is_none());
    world.tick(16_666_667);
    let frame = inspector.frame(&world, None);
    let Some(GateVerdict::Unexplained { zone, .. }) = frame.gate else {
        panic!("expected unexplained, got {:?}", frame.gate);
    };
    assert_eq!(zone, Some(2));
    assert!(!frame.is_clean());
}

#[test]
fn switching_into_gate_starts_a_fresh_history() {
    let mut world = four_zones(&[]);
    let mut inspector = Inspector::new(CheckConfig::default());
    for _ in 0..3 {
        let _ = inspector.frame(&world, None);
    }
    inspector.set_mode(InspectionMode::Gate);
    world.tick(16_666_667);
    let frame = inspector.frame(&world, None);
    assert_eq!(frame.gate, Some(GateVerdict::Clean));
    assert_eq!(inspector.gate().ticks(), 1, "only the frame in gate mode");
    assert_eq!(inspector.gate().skipped(), 0);
}

#[test]
fn an_empty_world_is_clean_in_every_mode() {
    let mut world = World::new(2_000);
    let mut inspector = Inspector::new(CheckConfig::default());
    assert!(inspector.frame(&world, None).is_clean());
    inspector.set_mode(InspectionMode::Rotate);
    let frame = inspector.frame(&world, None);
    assert!(frame.is_clean());
    assert_eq!(frame.zone, None, "no zones to rotate through");
    inspector.set_mode(InspectionMode::Gate);
    world.tick(16_666_667);
    assert!(inspector.frame(&world, None).is_clean());
}
