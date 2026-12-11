//! Eight scenes, one tick, one ledger.
//!
//! Scene 5 carries a ten-body heap the solver cannot settle in one tick; the other
//! seven carry a pair it separates cleanly. The gate must judge all eight in one
//! pass, name scene 5, and not let the seven resolved scenes hide it.

use trit_check::{CheckConfig, Checker, Gate};
use trit_spatial::Aabb;
use trit_world::WorldSet;

const FRAME_NS: u64 = 16_666_667;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn main() {
    let mut set = WorldSet::new();
    for scene in 0..8 {
        let index = set.add_scene(2_000);
        let world = set.get_mut(index).expect("scene");
        if scene == 5 {
            for i in 0..10 {
                world.spawn(1, cube([i * 10, 100, 0], 100), [0, 0, 0], 1);
            }
        } else {
            world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
            world.spawn(1, cube([150, 100, 0], 100), [0, 0, 0], 1);
        }
    }

    let stats = set.tick(FRAME_NS);
    println!(
        "{} scenes, one tick: {} bodies in {} zones, solver pushed {} bodies / {} mm",
        stats.scenes, stats.bodies, stats.zones, stats.solver.pushed, stats.solver.pushed_mm
    );

    let mut gate = Gate::new(CheckConfig::default());
    let verdict = gate.observe_set(&set).expect("one tick to judge");
    for row in gate.scenes() {
        println!(
            "  scene {}: {} ({} zones, {} dirty, pushed {} bodies / {} mm)",
            row.scene,
            row.verdict.name(),
            row.zones,
            row.dirty_zones,
            row.pushed,
            row.pushed_mm
        );
    }
    let (scene, zone) = gate.worst_at().expect("a dirty scene");
    println!(
        "overall {}: worst in scene {scene} zone {zone}, {} zone(s) dirty across the set",
        verdict.name(),
        gate.dirty_zones()
    );

    // The checker keeps one report per scene because zone ids repeat: merging them
    // would alias scene 0's zone 1 with scene 5's zone 1.
    let mut checker = Checker::new();
    let reports = checker.observe_set(&set, &CheckConfig::default());
    let dirty: Vec<usize> = reports
        .iter()
        .enumerate()
        .filter(|(_, report)| !report.is_clean())
        .map(|(scene, _)| scene)
        .collect();
    println!(
        "checker: {} reports in one pass, dirty scenes {:?}",
        reports.len(),
        dirty
    );

    // The watchdog variant audits one (scene, zone) per turn. Eight scenes with
    // one zone each need eight turns; scene 5's heap must surface on its turn.
    let mut rotation = Checker::new();
    let mut dirty_turn = None;
    for _ in 0..8 {
        rotation.observe_next_set(&set, &CheckConfig::default());
        if dirty_turn.is_none() && !rotation.report().is_clean() {
            dirty_turn = rotation.last_audit();
        }
    }
    println!(
        "rotation: 8 turns covered 8 scenes ({} zone checks, {} cycle), dirty at {:?}",
        rotation.zone_checks(),
        rotation.cycles(),
        dirty_turn
    );

    assert_eq!(gate.worst_at(), Some((5, 1)));
    assert_eq!(dirty_turn, Some((5, 0)), "scene 5 zone 1 is its only zone");
    assert_eq!(gate.dirty_zones(), 1);
    assert_eq!(dirty, vec![5]);
}
