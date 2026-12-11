//! The gate reads the solver's counters, not just the geometry.
//!
//! A world can end every tick with zero overlap for two very different reasons:
//! nothing ever overlapped, or the solver quietly separated bodies. The gate names
//! the difference, and calls out the two states that are never acceptable —
//! overlap that survived a push, and overlap no push accounts for.

use trit_check::{CheckConfig, Gate, GateVerdict};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// Bodies born `spacing` apart, all with half-extent 100: 200 - spacing overlap.
fn heap(spacing: i64, count: i64, passes: u8) -> World {
    let mut world = World::new(2_000).with_push_passes(passes);
    for i in 0..count {
        world.spawn(1, cube([i * spacing, 100, 0], 100), [0, 0, 0], 1);
    }
    world
}

#[test]
fn a_tick_with_nothing_to_do_is_clean() {
    let mut world = heap(400, 8, 16);
    let mut gate = Gate::new(CheckConfig::default());
    let stats = world.tick(16_666_667);
    assert_eq!(stats.solver.pushed, 0, "nothing overlaps");
    assert_eq!(gate.observe(&world, &stats), GateVerdict::Clean);
    assert_eq!(gate.ticks(), 1);
    assert_eq!(gate.resolved(), 0);
    assert_eq!(gate.unexplained(), 0);
    assert!(gate.is_ok());
}

#[test]
fn a_tick_the_solver_fixed_is_resolved_not_clean() {
    let mut world = heap(150, 2, 16);
    let mut gate = Gate::new(CheckConfig::default());
    let stats = world.tick(16_666_667);
    assert_eq!(stats.solver.pushed, 2, "both bodies were separated");
    assert!(stats.solver.pushed_mm > 0, "the millimetres are reported");
    assert_eq!(
        gate.observe(&world, &stats),
        GateVerdict::Resolved,
        "geometry is clean, but only because the solver worked"
    );
    assert_eq!(gate.resolved(), 1);
    assert!(gate.is_ok());
}

#[test]
fn overlap_that_survives_a_push_is_residual() {
    // Ten bodies born 10 mm apart: sixteen Jacobi rounds separate most, not all.
    let mut world = heap(10, 10, 16);
    let mut gate = Gate::new(CheckConfig::default());
    let stats = world.tick(16_666_667);
    let verdict = gate.observe(&world, &stats);
    let GateVerdict::Residual { pairs, depth_mm } = verdict else {
        panic!("expected residual, got {verdict:?}");
    };
    assert!(pairs > 0);
    assert!(depth_mm > 0, "the depth is reported");
    assert_eq!(gate.residual(), 1);
    assert_eq!(gate.worst_residual_mm(), depth_mm);
    assert!(!gate.is_ok(), "a residual tick fails the gate");
}

#[test]
fn overlap_no_push_explains_is_unexplained() {
    // Same heap with the separation pass switched off: the solver reports no push
    // while the geometry overlaps, which is exactly the state a "clean" report
    // could otherwise hide.
    let mut world = heap(10, 10, 0);
    let mut gate = Gate::new(CheckConfig::default());
    let stats = world.tick(16_666_667);
    assert_eq!(stats.solver.pushed, 0, "separation is off");
    let GateVerdict::Unexplained { pairs, depth_mm } = gate.observe(&world, &stats) else {
        panic!("expected unexplained");
    };
    assert_eq!(pairs, 45, "all pairs: 10 mm apart, 200 mm wide");
    assert!(depth_mm > 0);
    assert_eq!(gate.unexplained(), 1);
    assert_eq!(gate.worst_unexplained_mm(), depth_mm);
    assert!(!gate.is_ok());
}

#[test]
fn a_heap_settles_into_clean_ticks() {
    let mut world = heap(10, 10, 16);
    let mut gate = Gate::new(CheckConfig::default());
    let mut verdicts = Vec::new();
    for _ in 0..10 {
        let stats = world.tick(16_666_667);
        verdicts.push(gate.observe(&world, &stats).name().to_string());
    }
    assert_eq!(verdicts.last().map(String::as_str), Some("clean"));
    assert!(verdicts.iter().any(|v| v == "residual"), "{verdicts:?}");
    assert!(verdicts.iter().any(|v| v == "resolved"), "{verdicts:?}");
    // The gate is a history, not a snapshot: an early residual keeps `is_ok`
    // false even after the world settles. That is the point of a CI gate.
    assert!(!gate.is_ok(), "{}", gate.summary());
}

#[test]
fn the_gate_reuses_its_scratch() {
    let mut world = heap(400, 32, 16);
    let mut gate = Gate::new(CheckConfig::default());
    let stats = world.tick(16_666_667);
    let _ = gate.observe(&world, &stats);
    let capacity = gate.scratch_capacity();
    assert!(capacity >= 32);
    let stats = world.tick(16_666_667);
    let _ = gate.observe(&world, &stats);
    assert_eq!(gate.scratch_capacity(), capacity);
}
