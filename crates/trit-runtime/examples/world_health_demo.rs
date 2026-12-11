//! The owned world gets checked by `trit-check` every frame.
//!
//! Run with `cargo run --release -p trit-runtime --example world_health_demo`.
//! `TRIT_WORLD_ZONES` / `TRIT_WORLD_PER_ZONE` set the shape (default 4 x 8).
//!
//! Phase 1 runs 120 frames through `frame_owned_dt` and checks the world after
//! each one; a clean world must stay clean. Phase 2 plants two defects (an
//! overlap and a body moving eight widths in a tick) and shows what the checker
//! says. Phase 3 times the check itself.

use std::time::Instant;

use trit_check::{
    check_world, CheckConfig, Checker, Gate, GateVerdict, Health, InspectionMode, Inspector, Kind,
};
use trit_kernel::prelude::*;
use trit_runtime::{Runtime, World};
use trit_spatial::Aabb;
use trit_view_adapter::HashBackend;
use trit_world::World as OwnedWorld;

const FRAME_NS: u64 = 1_000_000_000 / 120;
const CLEAR: [f32; 4] = [0.02, 0.02, 0.03, 1.0];

fn runtime() -> Runtime {
    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let world = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");
    Runtime::new(frames, WorldPos::new(world, Vec3Mm::ZERO), 0.022, 89.0).with_fixed_step_hz(120.0)
}

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// A row of cubes standing on the ground, one row per zone.
fn world(config: &CheckConfig, zones: u64, per_zone: u64) -> World {
    let ground = config.ground_mm;
    let mut world = World::new(2_000);
    for zone in 0..zones {
        for body in 0..per_zone {
            // 250 mm apart: neighbours share a grid cell, so the broad phase
            // really visits pairs instead of skipping the whole row.
            let x = body as i64 * 250;
            let center = [x, ground + 100, 0];
            world.spawn(zone, cube(center, 100), [0, 0, 0], 1);
        }
    }
    world
}

fn main() {
    let config = CheckConfig::default();
    let zones = env_u64("TRIT_WORLD_ZONES", 4);
    let per_zone = env_u64("TRIT_WORLD_PER_ZONE", 8);
    let mut rt = runtime().with_world(world(&config, zones, per_zone));
    let mut backend = HashBackend::default();
    let mut health = Health::default();

    // 1. A clean world, 120 frames, checked after every frame.
    for _ in 0..120 {
        rt.frame_owned_dt(&mut backend, CLEAR, 1, FRAME_NS, |_, _| {})
            .expect("frame")
            .expect("drawn");
        let report = check_world(rt.world().expect("world"), None, &config);
        health.observe(&report);
    }
    println!(
        "world_health_demo: {zones} zones x {per_zone} bodies, {} frames checked",
        health.frames()
    );
    println!("clean run: {}", health.summary());
    assert!(
        health.is_clean(),
        "a clean world reported {}",
        health.summary()
    );

    // 2. Two defects, planted on purpose.
    //
    // The overlap is checked *before* a tick: the solver separates overlapping
    // bodies inside the step, so a check after the tick would see the fix rather
    // than the mistake.
    {
        let world = rt.world_mut().expect("world");
        world.spawn(0, cube([0, 100, 3_000], 100), [0, 0, 0], 1);
        world.spawn(0, cube([150, 100, 3_000], 100), [0, 0, 0], 1);
    }
    let report = check_world(rt.world().expect("world"), None, &config);
    println!(
        "planted overlap: {} interpenetration, worst {} mm",
        report.count(Kind::Interpenetration),
        report
            .findings()
            .iter()
            .filter(|f| f.kind == Kind::Interpenetration)
            .map(|f| f.amount_mm)
            .max()
            .unwrap_or(0)
    );
    assert_eq!(report.count(Kind::Interpenetration), 1);

    // A body moving eight widths in one tick: caught by the swept pass even
    // though neither end of the tick overlaps anything.
    {
        let world = rt.world_mut().expect("world");
        let id = world.spawn(1, cube([0, 100, 3_000], 100), [0, 0, 0], 1);
        world.set_velocity(1, id, [100_000, 0, 0]);
        world.tick(FRAME_NS);
    }
    let report = check_world(rt.world().expect("world"), None, &config);
    println!(
        "planted speed: {} tunneling, worst {} mm",
        report.count(Kind::Tunneling),
        report
            .findings()
            .iter()
            .filter(|f| f.kind == Kind::Tunneling)
            .map(|f| f.amount_mm)
            .max()
            .unwrap_or(0)
    );
    assert!(report.count(Kind::Tunneling) >= 1);

    // 3. What the bridge costs per frame.
    let world = rt.world().expect("world");
    let checks = 600;
    let mut adapter_ns = 0u128;
    let mut check_ns = 0u128;
    for _ in 0..checks {
        let start = Instant::now();
        let bodies = trit_check::bodies_of(world);
        adapter_ns += start.elapsed().as_nanos();
        let start = Instant::now();
        std::hint::black_box(trit_check::check(&bodies, None, &config));
        check_ns += start.elapsed().as_nanos();
    }
    let mean_us = (adapter_ns + check_ns) as f64 / checks as f64 / 1_000.0;
    let adapter_us = adapter_ns as f64 / checks as f64 / 1_000.0;
    let check_us = check_ns as f64 / checks as f64 / 1_000.0;
    println!(
        "check_world over {} bodies: {mean_us:.2} us/frame (adapter {adapter_us:.2} + checks {check_us:.2})",
        world.body_count()
    );

    // 4. The watchdog: one zone per frame, scratch reused, coverage per cycle.
    let zones = rt.world().expect("world").zones().len() as u64;
    let mut checker = Checker::new();
    checker.observe_next(rt.world().expect("world"), None, &config);
    let capacity = checker.scratch_capacity();
    let mut total_us = 0.0f64;
    let mut worst_us = 0.0f64;
    for _ in 0..checks {
        let start = Instant::now();
        checker.observe_next(rt.world().expect("world"), None, &config);
        let us = start.elapsed().as_nanos() as f64 / 1_000.0;
        total_us += us;
        worst_us = worst_us.max(us);
    }
    let rotating_us = total_us / checks as f64;
    println!(
        "watchdog over {zones} zones: mean {rotating_us:.2} us/frame, worst {worst_us:.2}, \
         {:.1}x cheaper than the full audit, scratch {} slots (reused)",
        mean_us / rotating_us,
        capacity
    );
    assert_eq!(checker.scratch_capacity(), capacity, "scratch grew");
    assert_eq!(checker.zone_checks(), checks + 1);
    assert_eq!(checker.cycles(), (checks + 1) / zones);

    // 5. A defect in the last zone is caught on its turn, within one cycle.
    let last = zones - 1;
    {
        let world = rt.world_mut().expect("world");
        world.spawn(last, cube([0, 100, 6_000], 100), [0, 0, 0], 1);
        world.spawn(last, cube([150, 100, 6_000], 100), [0, 0, 0], 1);
    }
    let mut caught = None;
    for turn in 1..=zones {
        let found = checker
            .observe_next(rt.world().expect("world"), None, &config)
            .count(Kind::Interpenetration);
        if found > 0 {
            caught = Some(turn);
            break;
        }
    }
    let caught = caught.expect("watchdog missed the defect");
    println!("planted overlap in zone {last}: caught on zone turn {caught} (of {zones})");
    assert!(caught <= zones);

    // 6. The gate: geometry plus the solver's own counters.
    //
    // Ten bodies born 10 mm apart all overlap each other. A plain audit says
    // "overlap" and stops there; the gate says whether the solver is closing it.
    let mut heap = OwnedWorld::new(2_000);
    for i in 0..10 {
        heap.spawn(1, cube([i * 10, 100, 0], 100), [0, 0, 0], 1);
    }
    let mut gate = Gate::new(config);
    let mut sequence = String::new();
    for _ in 0..12 {
        heap.tick(FRAME_NS);
        let verdict = gate.observe(&heap).expect("a tick was run");
        sequence.push(' ');
        match verdict {
            GateVerdict::Residual { depth_mm, .. } => sequence.push_str(&format!("r{depth_mm}")),
            other => sequence.push_str(other.name()),
        }
    }
    println!("gate over a 10-body heap born 10 mm apart:{sequence}");
    println!("gate: {}", gate.summary());
    println!(
        "gate worst residual: {} mm in {}",
        gate.worst_residual_mm(),
        match gate.worst_residual_zone() {
            Some(zone) => format!("zone {zone}"),
            None => "no zone".to_string(),
        }
    );
    let clean = gate.ticks() - gate.resolved() - gate.residual() - gate.unexplained();
    assert_eq!(clean, 6, "every tick is classified: {sequence}");
    assert!(gate.resolved() > 0, "the solver did separate the heap");
    assert_eq!(gate.unexplained(), 0, "nothing happened without a push");
    assert!(
        !gate.is_ok(),
        "an early residual stays on the record: {}",
        gate.summary()
    );
    assert_eq!(gate.skipped(), 0, "the gate saw every tick");

    // Three ticks, one observation. The gate counts what it did not see, and a
    // gate that skipped ticks cannot certify the run.
    for _ in 0..3 {
        heap.tick(FRAME_NS);
    }
    let _ = gate.observe(&heap).expect("a tick was run");
    println!(
        "gate after a 3-tick gap: skipped {} ({} ticks judged)",
        gate.skipped(),
        gate.ticks()
    );
    assert_eq!(gate.skipped(), 2);
    assert!(!gate.is_ok(), "skipped ticks keep the gate red");

    // The same overlap with separation switched off. Now nothing pushed, yet the
    // geometry overlaps: `Unexplained`, the state that must never pass a gate.
    let mut stuck = OwnedWorld::new(2_000).with_push_passes(0);
    stuck.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    stuck.spawn(1, cube([150, 100, 0], 100), [0, 0, 0], 1);
    let mut gate = Gate::new(config);
    stuck.tick(FRAME_NS);
    let verdict = gate.observe(&stuck).expect("a tick was run");
    let GateVerdict::Unexplained {
        pairs,
        depth_mm,
        zone,
    } = verdict
    else {
        panic!("expected unexplained, got {verdict:?}");
    };
    println!(
        "gate with separation off: unexplained {pairs} pair, {depth_mm} mm deep in {}",
        match zone {
            Some(zone) => format!("zone {zone}"),
            None => "no zone".to_string(),
        }
    );
    assert!(!gate.is_ok());

    // What the gate costs, when it is used as a CI/debug gate.
    let world = rt.world().expect("world");
    let mut gate = Gate::new(config);
    let start = Instant::now();
    for _ in 0..checks {
        // `observe` would return `None` after the first call (same tick) and
        // measure a branch; time the judging itself.
        std::hint::black_box(gate.judge(world));
    }
    let gate_us = start.elapsed().as_nanos() as f64 / checks as f64 / 1_000.0;
    println!(
        "gate judge over {} bodies: {gate_us:.2} us/tick ({:.1}x the check alone)",
        world.body_count(),
        gate_us / check_us
    );

    // 7. Per-zone judging: a push in one zone cannot excuse a residual in another.
    //
    // Zone 1's overlap is gone after one tick (the solver separated it); zone 2's
    // ten-body heap still overlaps. The overall verdict must be zone 2's.
    let mut mixed = OwnedWorld::new(2_000);
    mixed.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    mixed.spawn(1, cube([150, 100, 0], 100), [0, 0, 0], 1);
    for i in 0..10 {
        mixed.spawn(2, cube([i * 10, 100, 0], 100), [0, 0, 0], 1);
    }
    let mut gate = Gate::new(config);
    mixed.tick(FRAME_NS);
    let verdict = gate.judge(&mixed);
    for zone in gate.zones() {
        let detail = match zone.verdict {
            GateVerdict::Residual { depth_mm, .. } => format!(", {depth_mm} mm left"),
            GateVerdict::Unexplained { depth_mm, .. } => format!(", {depth_mm} mm untouched"),
            _ => String::new(),
        };
        println!(
            "  zone {}: {}{detail} (pushed {} bodies, {} mm)",
            zone.zone,
            zone.verdict.name(),
            zone.solve.pushed,
            zone.pushed_mm()
        );
    }
    println!(
        "  worst zone: {}",
        gate.worst_zone()
            .map_or("none".to_string(), |zone| zone.to_string())
    );
    let zone_text = match verdict {
        GateVerdict::Residual {
            zone: Some(zone), ..
        }
        | GateVerdict::Unexplained {
            zone: Some(zone), ..
        } => format!("zone {zone}"),
        _ => "no zone".to_string(),
    };
    println!(
        "per-zone gate: overall {} in {zone_text}, {} zone(s) dirty",
        verdict.name(),
        gate.dirty_zones()
    );
    assert_eq!(gate.zones()[0].verdict, GateVerdict::Resolved);
    assert_eq!(gate.zones()[1].verdict.name(), "residual");
    assert_eq!(gate.dirty_zones(), 1);
    assert_eq!(gate.residual(), 1, "one tick, counted once");

    // 8. One switch, three policies.
    //
    // Four zones, two bodies each; zones 1 and 3 overlap by 50 mm. Audit sees both
    // in one frame; rotate sees one dirty turn per cycle; gate needs a tick and
    // reads each zone's solver counters.
    let mut planted = OwnedWorld::new(2_000);
    for zone in 0..4u64 {
        planted.spawn(zone, cube([0, 100, 0], 100), [0, 0, 0], 1);
        let x = if zone == 1 || zone == 3 { 150 } else { 400 };
        planted.spawn(zone, cube([x, 100, 0], 100), [0, 0, 0], 1);
    }
    let mut inspector = Inspector::new(config);
    let audit = inspector.frame(&planted, None);
    println!(
        "inspector audit: {} findings in one frame over {} zones",
        audit.findings(),
        planted.zones().len()
    );
    assert_eq!(audit.findings(), 2);

    inspector.set_mode(InspectionMode::Rotate);
    let mut dirty_turns = 0;
    for _ in 0..planted.zones().len() {
        let frame = inspector.frame(&planted, None);
        if frame.findings() > 0 {
            dirty_turns += 1;
            println!(
                "inspector rotate turn: zone {:?}, {} findings",
                frame.zone,
                frame.findings()
            );
        }
    }
    println!(
        "inspector rotate: {} zones covered in {} frames, {} dirty turn(s)",
        planted.zones().len(),
        planted.zones().len(),
        dirty_turns
    );
    assert_eq!(dirty_turns, 2, "one turn per dirty zone");

    let mut stuck = OwnedWorld::new(2_000).with_push_passes(0);
    stuck.spawn(2, cube([0, 100, 0], 100), [0, 0, 0], 1);
    stuck.spawn(2, cube([150, 100, 0], 100), [0, 0, 0], 1);
    inspector.set_mode(InspectionMode::Gate);
    stuck.tick(FRAME_NS);
    let frame = inspector.frame(&stuck, None);
    let GateVerdict::Unexplained { zone, .. } = frame.gate.expect("a tick was run") else {
        panic!("expected unexplained, got {:?}", frame.gate);
    };
    println!(
        "inspector gate: unexplained in zone {zone:?}, gate skipped {}",
        inspector.gate().skipped()
    );
    assert_eq!(zone, Some(2));
    assert_eq!(inspector.gate().skipped(), 0, "switched in, saw every tick");
}
