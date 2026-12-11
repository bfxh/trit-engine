//! Gating several scenes as one tick: one ledger, per-scene rows.
//!
//! A set is one game tick over eight worlds. The gate must judge each scene
//! against its own solver (a push in scene 1 cannot excuse scene 2), and it must
//! say which scene a dirty line belongs to — zone ids repeat across scenes.

use trit_check::{CheckConfig, Checker, Gate, GateVerdict};
use trit_spatial::Aabb;
use trit_world::WorldSet;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

/// Eight scenes: scene `dirty` gets a ten-body heap the solver cannot settle in
/// one tick, the rest get a pair 150 mm apart that it separates cleanly.
fn eight_scenes(dirty: usize) -> WorldSet {
    let mut set = WorldSet::new();
    for scene in 0..8 {
        let index = set.add_scene(2_000);
        let world = set.get_mut(index).expect("scene");
        if scene == dirty {
            for i in 0..10 {
                world.spawn(1, cube([i * 10, 100, 0], 100), [0, 0, 0], 1);
            }
        } else {
            world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
            world.spawn(1, cube([150, 100, 0], 100), [0, 0, 0], 1);
        }
    }
    set
}

#[test]
fn a_dirty_scene_is_named_not_just_a_zone() {
    let mut set = eight_scenes(5);
    let mut gate = Gate::new(CheckConfig::default());
    set.tick(16_666_667);
    let verdict = gate.observe_set(&set).expect("one tick to judge");
    let GateVerdict::Residual { zone, .. } = verdict else {
        panic!("scene 5 heap should survive: {verdict:?}");
    };
    assert_eq!(zone, Some(1), "every scene numbers its zones from 1");
    assert_eq!(gate.worst_scene(), Some(5));
    assert_eq!(gate.worst_at(), Some((5, 1)));
    assert_eq!(gate.scenes().len(), 8);
    assert_eq!(gate.scene(5).expect("scene 5").verdict.name(), "residual");
    assert_eq!(
        gate.scene(0).expect("scene 0").verdict,
        GateVerdict::Resolved
    );
    assert_eq!(gate.dirty_zones(), 1, "one dirty zone across eight scenes");
    assert_eq!(
        gate.ticks(),
        1,
        "a set tick is judged once, not eight times"
    );
}

#[test]
fn a_push_in_one_scene_does_not_excuse_another() {
    let mut set = eight_scenes(7);
    let mut gate = Gate::new(CheckConfig::default());
    set.tick(16_666_667);
    let verdict = gate.judge_set(&set);
    assert!(matches!(verdict, GateVerdict::Residual { .. }));
    assert_eq!(gate.worst_scene(), Some(7));
    let clean = gate.scene(0).expect("scene 0");
    assert_eq!(clean.verdict, GateVerdict::Resolved);
    assert!(clean.pushed > 0, "scene 0's own push is on its row");
    let dirty = gate.scene(7).expect("scene 7");
    assert!(dirty.pushed_mm > 0);
    assert_eq!(gate.zones().len(), 8);
    assert_eq!(gate.zones()[7].scene, 7);
    assert_eq!(
        gate.zone(7, 1).expect("scene 7 zone 1").verdict.name(),
        "residual"
    );
    assert!(gate.zone(0, 1).is_some());
}

#[test]
fn a_checker_keeps_one_report_per_scene() {
    // Ids collide on purpose: both scenes have zone 1, body 1 and body 2.
    let mut set = WorldSet::new();
    for _ in 0..2 {
        let index = set.add_scene(2_000);
        let world = set.get_mut(index).expect("scene");
        world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
        world.spawn(1, cube([100, 100, 0], 100), [0, 0, 0], 1);
    }
    let mut checker = Checker::new();
    let reports = checker.observe_set(&set, &CheckConfig::default());
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|report| !report.is_clean()));
    assert_eq!(checker.scene_reports().len(), 2);
    assert_eq!(checker.full_sweeps(), 2, "one sweep per scene");
}

#[test]
fn a_set_rotation_visits_every_scene_zone_once() {
    let mut set = WorldSet::new();
    for scene in 0..2 {
        let index = set.add_scene(2_000);
        let world = set.get_mut(index).expect("scene");
        world.spawn(1, cube([scene * 10_000, 100, 0], 100), [0, 0, 0], 1);
        world.spawn(2, cube([scene * 10_000 + 3_000, 100, 0], 100), [0, 0, 0], 1);
        if scene == 1 {
            // Only scene 1 zone 2 is dirty: its two bodies overlap by 100 mm.
            world.spawn(2, cube([scene * 10_000 + 3_100, 100, 0], 100), [0, 0, 0], 1);
        }
    }

    let mut checker = Checker::new();
    let config = CheckConfig::default();
    let mut seen = Vec::new();
    for _ in 0..4 {
        checker.observe_next_set(&set, &config);
        seen.push(checker.last_audit().expect("an audit"));
    }
    assert_eq!(seen, vec![(0, 0), (0, 1), (1, 0), (1, 1)]);
    assert_eq!(checker.zone_checks(), 4);
    assert_eq!(
        checker.cycles(),
        1,
        "four turns cover two scenes by two zones"
    );
    assert_eq!(checker.scene_cursor(), 0);
    assert_eq!(checker.cursor(), 0);
    assert!(
        !checker.report().is_clean(),
        "the dirty zone of scene 1 must be caught on its turn"
    );

    checker.observe_next_set(&set, &config);
    assert_eq!(checker.last_audit(), Some((0, 0)));
    assert_eq!(checker.cycles(), 1, "a new cycle has not finished yet");
}

#[test]
fn a_set_rotation_skips_empty_scenes() {
    let mut set = WorldSet::new();
    let empty = set.add_scene(2_000);
    let full = set.add_scene(2_000);
    set.get_mut(full)
        .expect("scene")
        .spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    assert_eq!(set.get(empty).expect("empty").zones().len(), 0);

    let mut checker = Checker::new();
    let config = CheckConfig::default();
    for _ in 0..2 {
        checker.observe_next_set(&set, &config);
    }
    assert_eq!(checker.last_audit(), Some((1, 0)));
    assert_eq!(checker.zone_checks(), 2, "the empty scene cost no audit");
    assert_eq!(
        checker.cycles(),
        2,
        "one live zone is one complete coverage per turn"
    );
}
