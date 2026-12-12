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
    world.tick(16_666_667);
    assert_eq!(gate.judge(&world), GateVerdict::Clean);
    assert_eq!(gate.ticks(), 1);
    assert_eq!(gate.resolved(), 0);
    assert_eq!(gate.unexplained(), 0);
    assert!(gate.is_ok());
}

#[test]
fn a_tick_the_solver_fixed_is_resolved_not_clean() {
    let mut world = heap(150, 2, 16);
    let mut gate = Gate::new(CheckConfig::default());
    world.tick(16_666_667);
    let solve = world.zone_solve(1).expect("zone 1");
    assert_eq!(solve.pushed, 2, "both bodies were separated");
    assert!(solve.pushed_mm > 0, "the millimetres are reported");
    assert_eq!(
        gate.judge(&world),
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
    world.tick(16_666_667);
    let verdict = gate.judge(&world);
    let GateVerdict::Residual {
        pairs,
        depth_mm,
        zone,
    } = verdict
    else {
        panic!("expected residual, got {verdict:?}");
    };
    assert!(pairs > 0);
    assert!(depth_mm > 0, "the depth is reported");
    assert_eq!(zone, Some(1), "the zone is reported");
    assert_eq!(gate.residual(), 1);
    assert_eq!(gate.worst_residual_mm(), depth_mm);
    assert_eq!(gate.worst_residual_zone(), Some(1));
    assert!(!gate.is_ok(), "a residual tick fails the gate");
}

#[test]
fn overlap_no_push_explains_is_unexplained() {
    // Same heap with the separation pass switched off: the solver reports no push
    // while the geometry overlaps, which is exactly the state a "clean" report
    // could otherwise hide.
    let mut world = heap(10, 10, 0);
    let mut gate = Gate::new(CheckConfig::default());
    world.tick(16_666_667);
    assert_eq!(
        world.zone_solve(1).expect("zone 1").pushed,
        0,
        "separation is off"
    );
    let GateVerdict::Unexplained {
        pairs,
        depth_mm,
        zone,
    } = gate.judge(&world)
    else {
        panic!("expected unexplained");
    };
    assert_eq!(pairs, 45, "all pairs: 10 mm apart, 200 mm wide");
    assert!(depth_mm > 0);
    assert_eq!(zone, Some(1));
    assert_eq!(gate.unexplained(), 1);
    assert_eq!(gate.worst_unexplained_mm(), depth_mm);
    assert_eq!(gate.worst_unexplained_zone(), Some(1));
    assert!(!gate.is_ok());
}

#[test]
fn a_heap_settles_into_clean_ticks() {
    let mut world = heap(10, 10, 16);
    let mut gate = Gate::new(CheckConfig::default());
    let mut verdicts = Vec::new();
    for _ in 0..10 {
        world.tick(16_666_667);
        verdicts.push(gate.judge(&world).name().to_string());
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
    world.tick(16_666_667);
    let _ = gate.judge(&world);
    let capacity = gate.scratch_capacity();
    assert!(capacity >= 32);
    world.tick(16_666_667);
    let _ = gate.judge(&world);
    assert_eq!(gate.scratch_capacity(), capacity);
}

// The typed entry: `observe` reads the world's own last stats, so it cannot be
// fed another tick's numbers, and it notices when it was not called every tick.

#[test]
fn observe_judges_the_worlds_own_last_tick() {
    let mut world = heap(150, 2, 16);
    let mut gate = Gate::new(CheckConfig::default());
    world.tick(16_666_667);
    assert_eq!(gate.observe(&world), Some(GateVerdict::Resolved));
    assert_eq!(gate.ticks(), 1);
    assert_eq!(gate.skipped(), 0);
    assert!(gate.is_ok());
}

#[test]
fn observe_before_the_first_tick_is_none() {
    let world = heap(150, 2, 16);
    let mut gate = Gate::new(CheckConfig::default());
    assert_eq!(gate.observe(&world), None);
    assert_eq!(gate.ticks(), 0, "nothing was judged");
}

#[test]
fn observing_the_same_tick_twice_changes_nothing() {
    let mut world = heap(400, 8, 16);
    let mut gate = Gate::new(CheckConfig::default());
    world.tick(16_666_667);
    assert_eq!(gate.observe(&world), Some(GateVerdict::Clean));
    assert_eq!(gate.observe(&world), None, "same tick, nothing new");
    assert_eq!(gate.ticks(), 1);
    assert_eq!(gate.skipped(), 0);
}

#[test]
fn ticks_between_observations_are_counted_as_skipped() {
    let mut world = heap(400, 8, 16);
    let mut gate = Gate::new(CheckConfig::default());
    for _ in 0..3 {
        world.tick(16_666_667);
    }
    assert_eq!(gate.observe(&world), Some(GateVerdict::Clean));
    assert_eq!(
        gate.skipped(),
        0,
        "the first observation cannot know history"
    );
    for _ in 0..3 {
        world.tick(16_666_667);
    }
    assert_eq!(gate.observe(&world), Some(GateVerdict::Clean));
    assert_eq!(gate.skipped(), 2, "three ticks, one judged, two missed");
    assert!(!gate.is_ok(), "a gate that missed ticks cannot certify");
    assert!(gate.summary().contains("2 skipped"), "{}", gate.summary());
}

#[test]
fn a_gate_born_mid_run_does_not_invent_skips() {
    let mut world = heap(400, 8, 16);
    for _ in 0..50 {
        world.tick(16_666_667);
    }
    let mut gate = Gate::new(CheckConfig::default());
    world.tick(16_666_667);
    assert_eq!(gate.observe(&world), Some(GateVerdict::Clean));
    assert_eq!(gate.skipped(), 0);
    assert_eq!(gate.ticks(), 1);
}

// Per-zone judging: each zone is compared with its own solver counters, so a
// push in one zone cannot excuse an overlap in another, and the verdict names
// the zone that is actually dirty.

#[test]
fn per_zone_verdicts_name_the_dirty_zone() {
    let mut world = World::new(2_000).with_push_passes(0);
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    world.spawn(2, cube([0, 100, 0], 100), [0, 0, 0], 1);
    world.spawn(2, cube([150, 100, 0], 100), [0, 0, 0], 1);
    let mut gate = Gate::new(CheckConfig::default());
    world.tick(16_666_667);
    let verdict = gate.judge(&world);
    assert_eq!(
        verdict,
        GateVerdict::Unexplained {
            pairs: 1,
            depth_mm: 50,
            zone: Some(2)
        }
    );
    assert_eq!(gate.zones().len(), 2);
    assert_eq!(gate.zones()[0].zone, 1);
    assert_eq!(gate.zones()[0].verdict, GateVerdict::Clean);
    assert_eq!(gate.zones()[1].zone, 2);
    assert!(!gate.zones()[1].verdict.is_ok());
    assert_eq!(gate.dirty_zones(), 1, "zone 1 is clean");
}

#[test]
fn a_push_in_one_zone_does_not_excuse_overlap_in_another() {
    // Zone 1: two bodies 150 mm apart — the solver separates them, clean after.
    // Zone 2: ten bodies born 10 mm apart — one tick leaves a residual.
    let mut world = World::new(2_000);
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    world.spawn(1, cube([150, 100, 0], 100), [0, 0, 0], 1);
    for i in 0..10 {
        world.spawn(2, cube([i * 10, 100, 0], 100), [0, 0, 0], 1);
    }
    let mut gate = Gate::new(CheckConfig::default());
    world.tick(16_666_667);
    let verdict = gate.judge(&world);
    assert_eq!(gate.zones()[0].verdict, GateVerdict::Resolved);
    let GateVerdict::Residual { zone, .. } = verdict else {
        panic!("zone 2 still overlaps: {verdict:?}");
    };
    assert_eq!(zone, Some(2), "the residual belongs to zone 2");
    assert_eq!(gate.worst_zone(), Some(2), "the worst line names its zone");
    assert_eq!(gate.dirty_zones(), 1);
    assert_eq!(gate.residual(), 1, "one tick, counted once");

    // Each line carries the counters it was judged against, so "zone 2 is dirty"
    // can be read next to "zone 2 pushed 0 mm" without asking the world again.
    let one = gate.zone(0, 1).expect("zone 1");
    assert!(one.solve.pushed > 0, "zone 1 separated its pair");
    assert!(one.pushed_mm() > 0);
    let two = gate.zone(0, 2).expect("zone 2");
    assert_eq!(
        two.solve.pushed,
        world.zone_solve(2).expect("zone 2").pushed
    );
    assert_eq!(
        two.pushed_mm(),
        world.zone_solve(2).expect("zone 2").pushed_mm
    );
    assert!(gate.zone(0, 9).is_none());
}

#[test]
fn a_world_with_no_zones_is_clean() {
    let mut world = World::new(2_000);
    let mut gate = Gate::new(CheckConfig::default());
    world.tick(16_666_667);
    assert_eq!(gate.judge(&world), GateVerdict::Clean);
    assert!(gate.zones().is_empty());
    assert_eq!(gate.ticks(), 1);
}

#[test]
fn a_platform_that_runs_a_body_over_is_crossed_not_clean() {
    let mut world = World::new(2_000);
    let body = world.spawn(1, cube([0, 300, 0], 100), [0, 0, 0], 1);
    // A 40 mm slab starts at y 0..40 and moves up 500 mm through the body's
    // 200..400. The body is not standing on it, so it is run over, not carried.
    world.add_platform(
        1,
        Aabb::new([-100, 0, -100], [100, 40, 100]),
        [0, 2_000, 0],
        1,
        u16::MAX,
    );
    world.tick(250_000_000);
    let sweep = world.static_sweeps()[0];
    assert_eq!(sweep.body, body);

    let mut gate = Gate::default();
    let verdict = gate.judge(&world);
    let GateVerdict::Crossed {
        crossings,
        travel_mm,
        zone,
    } = verdict
    else {
        panic!("expected crossed, got {verdict:?}");
    };
    assert_eq!(crossings, 1);
    assert_eq!(travel_mm, sweep.travelled_mm);
    assert_eq!(zone, Some(1));
    assert_eq!(gate.crossed(), 1);
    assert_eq!(gate.worst_crossed_mm(), travel_mm);
    assert_eq!(gate.worst_crossed_zone(), Some(1));
    assert!(!gate.is_ok(), "{}", gate.summary());
}
