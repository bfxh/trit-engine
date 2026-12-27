//! Editor document core: commands, history, transactions, selection and atomic files.
//!
//! No test ticks the world or asserts physics behaviour; every check reads the document's
//! text, ids and stored fields directly.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_editor::{CommandOutcome, EditCommand, EditorDocument, EditorError, Selection};
use trit_world::World;

/// A unique directory per test under the system temp dir; removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("trit-editor-{tag}-{}-{serial}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn seeded_world() -> World {
    let mut world = World::new(2_000);
    world.zone_mut(1);
    world.zone_mut(2);
    world
}

fn document() -> EditorDocument {
    EditorDocument::new(seeded_world()).expect("seeded world is reloadable")
}

fn spawn_box(zone: u64, center_mm: [i64; 3]) -> EditCommand {
    EditCommand::SpawnBox {
        zone,
        center_mm,
        half_mm: [100, 100, 100],
        velocity_mm_s: [1, 2, 3],
        mass: 2,
        asset: 5,
    }
}

fn spawn(zone: u64) -> EditCommand {
    spawn_box(zone, [0, 100, 0])
}

fn add_static(zone: u64, asset: u64) -> EditCommand {
    EditCommand::AddStatic {
        zone,
        min_mm: [-500, -10, -500],
        max_mm: [500, 10, 500],
        asset,
    }
}

fn selection(zone: u64, body: u64) -> Selection {
    Selection { zone, body }
}

/// Executes a command that must fail and asserts it left text, undo and redo untouched.
macro_rules! assert_rejected {
    ($doc:expr, $command:expr, $pattern:pat $(if $guard:expr)?) => {{
        let before_text = $doc.scene_text();
        let before_undo = $doc.undo_depth();
        let before_redo = $doc.redo_depth();
        let error = $doc.execute($command).expect_err("command must be rejected");
        assert!(matches!(error, $pattern $(if $guard)?), "unexpected error: {error}");
        assert_eq!(
            $doc.scene_text(),
            before_text,
            "rejected command changed the world text"
        );
        assert_eq!(
            $doc.undo_depth(),
            before_undo,
            "rejected command changed the undo stack"
        );
        assert_eq!(
            $doc.redo_depth(),
            before_redo,
            "rejected command changed the redo stack"
        );
    }};
}

// ---------------------------------------------------------------------------
// Construction, baseline and summaries
// ---------------------------------------------------------------------------

#[test]
fn new_document_starts_clean_with_zones_and_empty_history() {
    let mut doc = document();
    assert!(!doc.is_dirty());
    assert_eq!(doc.scene_text(), doc.saved_text());
    assert_eq!(doc.saved_text(), seeded_world().to_scene_text());
    assert_eq!(doc.world().to_scene_text(), doc.saved_text());
    assert_eq!(doc.world().zone(1).map(|zone| zone.id()), Some(1));
    assert!(doc.world().zone(3).is_none());

    let summary = doc.summary();
    assert_eq!((summary.zones, summary.bodies, summary.statics), (2, 0, 0));
    assert_eq!(summary.ticks, 0);
    assert!(!summary.dirty);
    assert!(!summary.can_undo && !summary.can_redo);
    assert_eq!((summary.undo_depth, summary.redo_depth), (0, 0));
    assert!(!summary.in_transaction);
    assert_eq!(summary.selection, None);

    assert_eq!(doc.selection(), None);
    assert!(!doc.in_transaction());
    assert_eq!(doc.transaction_label(), None);
    assert_eq!(doc.undo_label(), None);
    assert_eq!(doc.redo_label(), None);
    assert_eq!(doc.clear_selection(), None);
    assert!(matches!(doc.undo(), Err(EditorError::NothingToUndo)));
    assert!(matches!(doc.redo(), Err(EditorError::NothingToRedo)));
    assert!(matches!(
        doc.commit_transaction(),
        Err(EditorError::NoActiveTransaction)
    ));
    assert!(matches!(
        doc.rollback_transaction(),
        Err(EditorError::NoActiveTransaction)
    ));
}

#[test]
fn new_rejects_a_world_whose_text_cannot_be_reloaded() {
    let mut world = World::new(2_000);
    world.zone_mut(0);
    let error = EditorDocument::new(world).expect_err("zone 0 is not a valid scene zone");
    assert!(matches!(error, EditorError::Scene(_)), "{error}");
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[test]
fn every_command_edits_the_world_and_reports_its_outcome() {
    let mut doc = document();

    let report = doc
        .execute(EditCommand::SpawnBox {
            zone: 1,
            center_mm: [1_000, 200, -300],
            half_mm: [50, 60, 70],
            velocity_mm_s: [1, 2, 3],
            mass: 4,
            asset: 9,
        })
        .expect("spawn box");
    assert_eq!(report.outcome, CommandOutcome::Body(1));
    assert_eq!(report.selection_cleared, None);
    let body = *doc.world().zone(1).unwrap().body(1).unwrap();
    assert_eq!(body.center_mm, [1_000, 200, -300]);
    assert_eq!(body.prev_center_mm, [1_000, 200, -300]);
    assert_eq!(body.half_mm, [50, 60, 70]);
    assert_eq!(body.velocity_mm_s, [1, 2, 3]);
    assert_eq!(body.mass, 4);
    assert_eq!(body.asset, 9);
    assert_eq!(
        (body.layer, body.mask),
        (trit_world::LAYER_DEFAULT, u16::MAX)
    );

    let report = doc.execute(spawn(2)).expect("spawn in zone 2");
    assert_eq!(
        report.outcome,
        CommandOutcome::Body(2),
        "ids are world-wide"
    );
    assert!(doc.world().zone(1).unwrap().body(2).is_none());
    assert!(doc.world().zone(2).unwrap().body(2).is_some());

    let report = doc.execute(add_static(1, 7)).expect("add static");
    assert_eq!(report.outcome, CommandOutcome::Static(1));
    let wall = doc.world().zone(1).unwrap().statics()[0];
    assert_eq!(wall.id(), 1);
    assert_eq!(wall.aabb().min, [-500, -10, -500]);
    assert_eq!(wall.aabb().max, [500, 10, 500]);
    assert_eq!(doc.world().static_asset(1), Some(7));

    let report = doc
        .execute(add_static(2, 0))
        .expect("add static without asset");
    assert_eq!(report.outcome, CommandOutcome::Static(2));
    assert_eq!(
        doc.world().static_asset(2),
        None,
        "asset 0 is the frame default"
    );

    let report = doc
        .execute(EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [2_000, 300, -300],
        })
        .expect("teleport");
    assert_eq!(report.outcome, CommandOutcome::Changed);
    let body = *doc.world().zone(1).unwrap().body(1).unwrap();
    assert_eq!(body.center_mm, [2_000, 300, -300]);
    assert_eq!(body.prev_center_mm, [2_000, 300, -300]);

    let report = doc
        .execute(EditCommand::SetVelocity {
            zone: 1,
            id: 1,
            velocity_mm_s: [-4, 5, -6],
        })
        .expect("set velocity");
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().velocity_mm_s,
        [-4, 5, -6]
    );

    let report = doc
        .execute(EditCommand::SetBodyAsset {
            zone: 1,
            id: 1,
            asset: 0,
        })
        .expect("set body asset");
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert_eq!(doc.world().zone(1).unwrap().body(1).unwrap().asset, 0);

    let report = doc
        .execute(EditCommand::RemoveStatic { zone: 1, id: 1 })
        .expect("remove static");
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert_eq!(doc.world().zone(1).unwrap().statics().len(), 0);
    assert_eq!(doc.world().static_asset(1), None);
    assert_eq!(
        doc.world().zone(2).unwrap().statics().len(),
        1,
        "the other zone is untouched"
    );

    let report = doc
        .execute(EditCommand::DespawnBody { zone: 1, id: 1 })
        .expect("despawn");
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert!(doc.world().zone(1).unwrap().body(1).is_none());
    assert_eq!(doc.world().body_count(), 1);

    assert_eq!(doc.undo_depth(), 9);
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.undo_label(), Some("despawn body"));
    let summary = doc.summary();
    assert_eq!((summary.bodies, summary.statics), (1, 1));
    assert!(summary.dirty && summary.can_undo && !summary.can_redo);
}

#[test]
fn spawn_box_rejects_bad_half_overflow_and_missing_zone_without_side_effects() {
    let mut doc = document();
    let base = doc.scene_text();

    for half in [[0, 1, 1], [1, -1, 1], [1, 1, 0], [0, 0, 0], [-5, -5, -5]] {
        assert_rejected!(
            doc,
            EditCommand::SpawnBox {
                zone: 1,
                center_mm: [0, 0, 0],
                half_mm: half,
                velocity_mm_s: [0; 3],
                mass: 1,
                asset: 0,
            },
            EditorError::NonPositiveHalf(h) if h == half
        );
    }

    for axis in 0..3 {
        let mut too_wide = [1i64; 3];
        too_wide[axis] = 10;

        let mut center = [0i64; 3];
        center[axis] = i64::MAX;
        assert_rejected!(
            doc,
            EditCommand::SpawnBox {
                zone: 1,
                center_mm: center,
                half_mm: [1, 1, 1],
                velocity_mm_s: [0; 3],
                mass: 1,
                asset: 0,
            },
            EditorError::CoordinateOverflow { axis: a } if a == axis
        );

        let mut center = [0i64; 3];
        center[axis] = i64::MIN;
        assert_rejected!(
            doc,
            EditCommand::SpawnBox {
                zone: 1,
                center_mm: center,
                half_mm: [1, 1, 1],
                velocity_mm_s: [0; 3],
                mass: 1,
                asset: 0,
            },
            EditorError::CoordinateOverflow { axis: a } if a == axis
        );

        // center + half is five millimetres past i64::MAX.
        let mut center = [0i64; 3];
        center[axis] = i64::MAX - 5;
        assert_rejected!(
            doc,
            EditCommand::SpawnBox {
                zone: 1,
                center_mm: center,
                half_mm: too_wide,
                velocity_mm_s: [0; 3],
                mass: 1,
                asset: 0,
            },
            EditorError::CoordinateOverflow { axis: a } if a == axis
        );

        // center - half is five millimetres below i64::MIN.
        let mut center = [0i64; 3];
        center[axis] = i64::MIN + 5;
        assert_rejected!(
            doc,
            EditCommand::SpawnBox {
                zone: 1,
                center_mm: center,
                half_mm: too_wide,
                velocity_mm_s: [0; 3],
                mass: 1,
                asset: 0,
            },
            EditorError::CoordinateOverflow { axis: a } if a == axis
        );
    }

    for zone in [0, 3, u64::MAX] {
        assert_rejected!(
            doc,
            EditCommand::SpawnBox {
                zone,
                center_mm: [0, 0, 0],
                half_mm: [1, 1, 1],
                velocity_mm_s: [0; 3],
                mass: 1,
                asset: 0,
            },
            EditorError::ZoneNotFound(z) if z == zone
        );
    }

    // Arithmetically valid but astronomically large boxes are refused before the world
    // grid would have to allocate their cells.
    assert_rejected!(
        doc,
        EditCommand::SpawnBox {
            zone: 1,
            center_mm: [0, 0, 0],
            half_mm: [i64::MAX / 2, 1, 1],
            velocity_mm_s: [0; 3],
            mass: 1,
            asset: 0,
        },
        EditorError::BoundsTooLarge { .. }
    );
    assert_rejected!(
        doc,
        EditCommand::SpawnBox {
            zone: 1,
            center_mm: [0, 0, 0],
            half_mm: [1_000_000_000, 1, 1],
            velocity_mm_s: [0; 3],
            mass: 1,
            asset: 0,
        },
        EditorError::BoundsTooLarge { .. }
    );
    // A long thin box is fine: 1 km x 2 mm x 2 mm touches a couple of thousand cells.
    let mut bar_doc = document();
    let report = bar_doc
        .execute(EditCommand::SpawnBox {
            zone: 1,
            center_mm: [0, 0, 0],
            half_mm: [500_000, 1, 1],
            velocity_mm_s: [0; 3],
            mass: 1,
            asset: 0,
        })
        .expect("a 1 km thin bar touches few cells");
    assert_eq!(report.outcome, CommandOutcome::Body(1));

    assert_eq!(doc.scene_text(), base);
    assert!(!doc.is_dirty());
    assert_eq!(doc.undo_depth(), 0);
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.world().body_count(), 0);

    // Rejected spawns consumed no body id.
    let report = doc.execute(spawn(1)).expect("valid spawn after rejects");
    assert_eq!(report.outcome, CommandOutcome::Body(1));
    assert_eq!(doc.undo_depth(), 1);
}

#[test]
fn body_and_static_commands_validate_targets_without_side_effects() {
    let mut doc = document();
    doc.execute(spawn(1)).expect("spawn body 1 in zone 1");
    doc.execute(add_static(1, 3)).expect("static 1 in zone 1");
    let base = doc.scene_text();
    let undo_before = doc.undo_depth();

    // Teleport: missing zone, missing body, body in another zone, overflow.
    assert_rejected!(
        doc,
        EditCommand::TeleportBody {
            zone: 9,
            id: 1,
            center_mm: [0, 0, 0]
        },
        EditorError::ZoneNotFound(9)
    );
    assert_rejected!(
        doc,
        EditCommand::TeleportBody {
            zone: 0,
            id: 1,
            center_mm: [0, 0, 0]
        },
        EditorError::ZoneNotFound(0)
    );
    assert_rejected!(
        doc,
        EditCommand::TeleportBody {
            zone: 2,
            id: 1,
            center_mm: [0, 0, 0]
        },
        EditorError::BodyNotFound { zone: 2, id: 1 }
    );
    assert_rejected!(
        doc,
        EditCommand::TeleportBody {
            zone: 1,
            id: 99,
            center_mm: [0, 0, 0]
        },
        EditorError::BodyNotFound { zone: 1, id: 99 }
    );
    assert_rejected!(
        doc,
        EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [i64::MAX, 100, 0]
        },
        EditorError::CoordinateOverflow { axis: 0 }
    );
    assert_rejected!(
        doc,
        EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [0, 100, i64::MIN]
        },
        EditorError::CoordinateOverflow { axis: 2 }
    );
    assert_rejected!(
        doc,
        EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [i64::MIN + 99, 100, 0]
        },
        EditorError::CoordinateOverflow { axis: 0 }
    );
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [0, 100, 0],
        "failed teleports did not move the body"
    );

    // Velocity, asset and despawn need a live body in an existing zone.
    assert_rejected!(
        doc,
        EditCommand::SetVelocity {
            zone: 2,
            id: 1,
            velocity_mm_s: [1, 1, 1]
        },
        EditorError::BodyNotFound { zone: 2, id: 1 }
    );
    assert_rejected!(
        doc,
        EditCommand::SetVelocity {
            zone: 1,
            id: 7,
            velocity_mm_s: [1, 1, 1]
        },
        EditorError::BodyNotFound { zone: 1, id: 7 }
    );
    assert_rejected!(
        doc,
        EditCommand::SetVelocity {
            zone: 9,
            id: 1,
            velocity_mm_s: [1, 1, 1]
        },
        EditorError::ZoneNotFound(9)
    );
    assert_rejected!(
        doc,
        EditCommand::SetBodyAsset {
            zone: 1,
            id: 7,
            asset: 1
        },
        EditorError::BodyNotFound { zone: 1, id: 7 }
    );
    assert_rejected!(
        doc,
        EditCommand::SetBodyAsset {
            zone: 2,
            id: 1,
            asset: 1
        },
        EditorError::BodyNotFound { zone: 2, id: 1 }
    );
    assert_rejected!(
        doc,
        EditCommand::DespawnBody { zone: 1, id: 7 },
        EditorError::BodyNotFound { zone: 1, id: 7 }
    );
    assert_rejected!(
        doc,
        EditCommand::DespawnBody { zone: 0, id: 1 },
        EditorError::ZoneNotFound(0)
    );

    // AddStatic: inverted corners, overflowing width, missing zone.
    assert_rejected!(
        doc,
        EditCommand::AddStatic {
            zone: 1,
            min_mm: [0, 0, 0],
            max_mm: [-1, 0, 0],
            asset: 0
        },
        EditorError::InvertedBounds { axis: 0 }
    );
    assert_rejected!(
        doc,
        EditCommand::AddStatic {
            zone: 1,
            min_mm: [0, 5, 0],
            max_mm: [0, 4, 0],
            asset: 0
        },
        EditorError::InvertedBounds { axis: 1 }
    );
    assert_rejected!(
        doc,
        EditCommand::AddStatic {
            zone: 1,
            min_mm: [0, 0, 2],
            max_mm: [0, 0, 1],
            asset: 0
        },
        EditorError::InvertedBounds { axis: 2 }
    );
    assert_rejected!(
        doc,
        EditCommand::AddStatic {
            zone: 1,
            min_mm: [i64::MIN, 0, 0],
            max_mm: [i64::MAX, 0, 0],
            asset: 0,
        },
        EditorError::CoordinateOverflow { axis: 0 }
    );
    assert_rejected!(
        doc,
        EditCommand::AddStatic {
            zone: 1,
            min_mm: [0, i64::MIN, 0],
            max_mm: [0, i64::MAX, 0],
            asset: 0,
        },
        EditorError::CoordinateOverflow { axis: 1 }
    );
    assert_rejected!(
        doc,
        EditCommand::AddStatic {
            zone: 1,
            min_mm: [-5, -5, 0],
            max_mm: [5, 5, i64::MAX],
            asset: 0,
        },
        EditorError::BoundsTooLarge { .. }
    );
    assert_rejected!(
        doc,
        EditCommand::AddStatic {
            zone: 1,
            min_mm: [0, 0, 0],
            max_mm: [i64::MAX, i64::MAX, i64::MAX],
            asset: 0,
        },
        EditorError::BoundsTooLarge { .. }
    );
    assert_rejected!(
        doc,
        EditCommand::AddStatic {
            zone: 8,
            min_mm: [0, 0, 0],
            max_mm: [10, 10, 10],
            asset: 0
        },
        EditorError::ZoneNotFound(8)
    );

    // RemoveStatic: missing static, static in another zone, missing zone.
    assert_rejected!(
        doc,
        EditCommand::RemoveStatic { zone: 1, id: 99 },
        EditorError::StaticNotFound { zone: 1, id: 99 }
    );
    assert_rejected!(
        doc,
        EditCommand::RemoveStatic { zone: 2, id: 1 },
        EditorError::StaticNotFound { zone: 2, id: 1 }
    );
    assert_rejected!(
        doc,
        EditCommand::RemoveStatic { zone: 8, id: 1 },
        EditorError::ZoneNotFound(8)
    );

    assert_eq!(doc.scene_text(), base);
    assert_eq!(doc.undo_depth(), undo_before);
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.world().body_count(), 1);
    assert_eq!(doc.world().zone(1).unwrap().statics().len(), 1);

    // Rejected attempts consumed neither a static id nor a body id.
    assert_eq!(
        doc.execute(add_static(1, 0)).unwrap().outcome,
        CommandOutcome::Static(2)
    );
    assert_eq!(
        doc.execute(spawn(2)).unwrap().outcome,
        CommandOutcome::Body(2)
    );
}

#[test]
fn rejected_command_preserves_redo_stack() {
    let mut doc = document();
    doc.execute(spawn(1)).unwrap(); // body 1
    doc.execute(spawn_box(1, [600, 100, 0])).unwrap(); // body 2
    doc.undo().unwrap();
    let text = doc.scene_text();
    assert_eq!(doc.redo_depth(), 1);

    let error = doc
        .execute(EditCommand::SpawnBox {
            zone: 1,
            center_mm: [0, 0, 0],
            half_mm: [0, 1, 1],
            velocity_mm_s: [0; 3],
            mass: 1,
            asset: 0,
        })
        .expect_err("zero half extent");
    assert!(matches!(error, EditorError::NonPositiveHalf(_)));
    assert_eq!(doc.scene_text(), text);
    assert_eq!(
        doc.redo_depth(),
        1,
        "a rejected command must not clear redo"
    );
    assert_eq!(doc.redo_label(), Some("spawn box"));

    let report = doc.redo().unwrap();
    assert_eq!(report.label, "spawn box");
    assert_eq!(
        doc.world().zone(1).unwrap().body(2).unwrap().center_mm,
        [600, 100, 0]
    );
}

#[test]
fn boundary_coordinates_survive_history_and_file_round_trip() {
    let dir = TempDir::new("boundary");
    let path = dir.join("edge.trit");
    let mut doc = document();

    let report = doc
        .execute(EditCommand::SpawnBox {
            zone: 1,
            center_mm: [i64::MAX - 5, i64::MIN + 5, 0],
            half_mm: [5, 5, 1],
            velocity_mm_s: [i64::MAX, i64::MIN, 0],
            mass: u32::MAX,
            asset: u64::MAX,
        })
        .expect("extreme box still fits i64");
    assert_eq!(report.outcome, CommandOutcome::Body(1));

    let report = doc
        .execute(EditCommand::AddStatic {
            zone: 1,
            min_mm: [i64::MIN, 0, -1],
            max_mm: [i64::MIN + 10, 0, 1],
            asset: u64::MAX,
        })
        .expect("narrow static at the low edge");
    assert_eq!(report.outcome, CommandOutcome::Static(1));

    let report = doc
        .execute(EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [i64::MIN + 5, i64::MAX - 5, 0],
        })
        .expect("teleport to the opposite edge");
    assert_eq!(report.outcome, CommandOutcome::Changed);
    let text = doc.scene_text();
    doc.save(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);

    doc.undo().unwrap();
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [i64::MAX - 5, i64::MIN + 5, 0]
    );
    doc.redo().unwrap();
    assert_eq!(doc.scene_text(), text);

    let opened = EditorDocument::open(&path).unwrap();
    assert_eq!(opened.scene_text(), text);
    let body = *opened.world().zone(1).unwrap().body(1).unwrap();
    assert_eq!(body.center_mm, [i64::MIN + 5, i64::MAX - 5, 0]);
    assert_eq!(body.velocity_mm_s, [i64::MAX, i64::MIN, 0]);
    assert_eq!(body.mass, u32::MAX);
    assert_eq!(body.asset, u64::MAX);
    let wall = opened.world().zone(1).unwrap().statics()[0];
    assert_eq!(wall.aabb().min, [i64::MIN, 0, -1]);
    assert_eq!(wall.aabb().max, [i64::MIN + 10, 0, 1]);
    assert_eq!(opened.world().static_asset(1), Some(u64::MAX));
}

// ---------------------------------------------------------------------------
// Undo / redo and saved baseline
// ---------------------------------------------------------------------------

#[test]
fn undo_redo_walk_text_ids_and_saved_boundary_dirty() {
    let dir = TempDir::new("history");
    let path = dir.join("level.trit");
    let mut doc = document();
    let t0 = doc.scene_text();
    assert!(!doc.is_dirty());

    assert_eq!(
        doc.execute(spawn(1)).unwrap().outcome,
        CommandOutcome::Body(1)
    );
    let t1 = doc.scene_text();
    assert_eq!(
        doc.execute(spawn_box(1, [500, 100, 0])).unwrap().outcome,
        CommandOutcome::Body(2)
    );
    let t2 = doc.scene_text();
    assert!(doc.is_dirty(), "never saved, dirty after the first edit");

    doc.save(&path).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.saved_text(), t2);

    let report = doc
        .execute(EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [5_000, 100, 0],
        })
        .unwrap();
    assert_eq!(report.selection_cleared, None);
    let t3 = doc.scene_text();
    assert!(doc.is_dirty());
    assert_eq!(
        doc.execute(add_static(2, 4)).unwrap().outcome,
        CommandOutcome::Static(1)
    );
    let t4 = doc.scene_text();
    assert!(doc.is_dirty());
    assert_eq!(doc.undo_depth(), 4);

    // Undo to the saved boundary: clean.
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "add static");
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.scene_text(), t3);
    assert!(doc.is_dirty());
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "teleport body");
    assert_eq!(doc.scene_text(), t2);
    assert!(!doc.is_dirty(), "undo landing on the saved text is clean");
    assert_eq!(doc.saved_text(), t2);

    // Undo past the saved boundary: dirty again, body 2 and its id are gone.
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "spawn box");
    assert_eq!(doc.scene_text(), t1);
    assert!(
        doc.is_dirty(),
        "older than the saved baseline is still dirty"
    );
    assert!(doc.world().zone(1).unwrap().body(2).is_none());
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [0, 100, 0]
    );

    // Undo before the first edit: initial text, still dirty because the baseline is t2.
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "spawn box");
    assert_eq!(doc.scene_text(), t0);
    assert!(
        doc.is_dirty(),
        "the baseline is the last save, not the first state"
    );
    assert_eq!(doc.world().body_count(), 0);
    assert_eq!(doc.redo_depth(), 4);
    assert!(matches!(doc.undo(), Err(EditorError::NothingToUndo)));
    assert_eq!(doc.undo_depth(), 0);

    // Redo forward through every state: texts and ids come back exactly.
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "spawn box");
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [0, 100, 0]
    );

    let report = doc.redo().unwrap();
    assert_eq!(report.label, "spawn box");
    assert_eq!(doc.scene_text(), t2);
    assert!(!doc.is_dirty(), "redo landing on the saved text is clean");
    let restored = *doc.world().zone(1).unwrap().body(2).unwrap();
    assert_eq!(restored.center_mm, [500, 100, 0]);
    assert_eq!(
        restored.velocity_mm_s,
        [1, 2, 3],
        "redo preserves the spawned body's fields"
    );

    let report = doc.redo().unwrap();
    assert_eq!(report.label, "teleport body");
    assert_eq!(doc.scene_text(), t3);
    assert!(doc.is_dirty());
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [5_000, 100, 0]
    );

    let report = doc.redo().unwrap();
    assert_eq!(report.label, "add static");
    assert_eq!(doc.scene_text(), t4);
    assert!(doc.is_dirty());
    let statics = doc.world().zone(2).unwrap().statics();
    assert_eq!(statics.len(), 1);
    assert_eq!(statics[0].id(), 1, "redo preserves the static id");
    assert_eq!(doc.world().static_asset(1), Some(4));

    assert!(matches!(doc.redo(), Err(EditorError::NothingToRedo)));
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.undo_depth(), 4);
}

#[test]
fn despawn_undo_redo_keeps_ids_usable_for_later_commands() {
    let live_ids = |doc: &EditorDocument| -> Vec<u64> {
        doc.world()
            .zone(1)
            .unwrap()
            .bodies()
            .iter()
            .map(|body| body.id)
            .collect()
    };
    let mut doc = document();
    doc.execute(spawn_box(1, [0, 100, 0])).unwrap(); // body 1
    doc.execute(spawn_box(1, [500, 100, 0])).unwrap(); // body 2
    doc.execute(spawn_box(1, [1_000, 100, 0])).unwrap(); // body 3
    let before_despawn = doc.scene_text();
    doc.execute(EditCommand::DespawnBody { zone: 1, id: 2 })
        .unwrap();
    let after_despawn = doc.scene_text();
    assert_eq!(live_ids(&doc), vec![1, 3]);

    // Undo restores body 2 with its id and fields; redo brings back the identical text.
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), before_despawn);
    assert_eq!(live_ids(&doc), vec![1, 2, 3]);
    assert_eq!(
        doc.world().zone(1).unwrap().body(2).unwrap().center_mm,
        [500, 100, 0]
    );
    doc.redo().unwrap();
    assert_eq!(doc.scene_text(), after_despawn);
    assert_eq!(
        live_ids(&doc),
        vec![1, 3],
        "redo preserves the surviving ids"
    );

    // The surviving ids keep accepting commands after the redo.
    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 3,
        center_mm: [1_300, 100, 0],
    })
    .unwrap();
    assert_eq!(
        doc.world().zone(1).unwrap().body(3).unwrap().center_mm,
        [1_300, 100, 0]
    );
    assert_eq!(live_ids(&doc), vec![1, 3]);

    // Undo the teleport, then undo the despawn again: the restored id 2 accepts commands.
    doc.undo().unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), before_despawn);
    assert_eq!(live_ids(&doc), vec![1, 2, 3]);
    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 2,
        center_mm: [550, 100, 0],
    })
    .unwrap();
    assert_eq!(
        doc.world().zone(1).unwrap().body(2).unwrap().center_mm,
        [550, 100, 0]
    );
    doc.execute(EditCommand::SetVelocity {
        zone: 1,
        id: 1,
        velocity_mm_s: [9, 0, 0],
    })
    .unwrap();
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().velocity_mm_s,
        [9, 0, 0]
    );

    // Undo everything: the spawn counters are restored, so the next spawn starts at id 1.
    doc.undo().unwrap(); // set velocity on 1
    doc.undo().unwrap(); // teleport on 2
    doc.undo().unwrap(); // spawn 3
    doc.undo().unwrap(); // spawn 2
    doc.undo().unwrap(); // spawn 1
    assert_eq!(live_ids(&doc), Vec::<u64>::new());
    assert_eq!(doc.undo_depth(), 0);
    let report = doc.execute(spawn_box(1, [10, 100, 0])).unwrap();
    assert_eq!(
        report.outcome,
        CommandOutcome::Body(1),
        "pristine counters are restored"
    );
}

#[test]
fn redo_clears_on_effective_new_edit_and_survives_noop_edits() {
    let mut doc = document();
    let t0 = doc.scene_text();
    doc.execute(spawn(1)).unwrap(); // body 1
    let t1 = doc.scene_text();
    doc.execute(spawn_box(1, [600, 100, 0])).unwrap(); // body 2
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.redo_label(), Some("spawn box"));

    // A successful command that leaves the text unchanged is not an edit.
    let report = doc
        .execute(EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [0, 100, 0],
        })
        .unwrap();
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(doc.undo_depth(), 1, "a no-op edit is not recorded");
    assert_eq!(doc.redo_depth(), 1, "a no-op edit does not clear redo");

    // An effective new edit clears redo and discards the undone branch.
    let report = doc
        .execute(EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [700, 100, 0],
        })
        .unwrap();
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.redo_label(), None);
    assert!(matches!(doc.redo(), Err(EditorError::NothingToRedo)));
    assert_eq!(doc.undo_depth(), 2);
    assert!(
        doc.world().zone(1).unwrap().body(2).is_none(),
        "undone spawn is gone"
    );
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [700, 100, 0]
    );

    // Undo everything: back to the pristine initial baseline, clean.
    doc.undo().unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), t0);
    assert!(!doc.is_dirty());
    assert!(matches!(doc.undo(), Err(EditorError::NothingToUndo)));
    assert_eq!(doc.redo_depth(), 2);
}

// ---------------------------------------------------------------------------
// Transactions
// ---------------------------------------------------------------------------

#[test]
fn transaction_groups_commands_into_one_undo_entry() {
    let mut doc = document();
    let t0 = doc.scene_text();
    assert!(!doc.is_dirty());

    doc.begin_transaction("build room").unwrap();
    assert!(doc.in_transaction());
    assert_eq!(doc.transaction_label(), Some("build room"));
    assert!(doc.summary().in_transaction);

    let report = doc.execute(spawn(1)).unwrap();
    assert_eq!(report.outcome, CommandOutcome::Body(1));
    let report = doc.execute(add_static(1, 2)).unwrap();
    assert_eq!(report.outcome, CommandOutcome::Static(1));
    let report = doc
        .execute(EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [900, 100, 0],
        })
        .unwrap();
    assert_eq!(report.outcome, CommandOutcome::Changed);
    let t_mid = doc.scene_text();
    assert_eq!(doc.undo_depth(), 0, "nothing is recorded before commit");
    assert!(
        doc.is_dirty(),
        "dirty already reflects the open transaction"
    );

    let label = doc.commit_transaction().unwrap();
    assert_eq!(label.as_deref(), Some("build room"));
    assert!(!doc.in_transaction());
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.undo_label(), Some("build room"));
    assert_eq!(doc.scene_text(), t_mid);
    assert!(doc.is_dirty());

    // One undo removes all three commands and restores the exact starting text.
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "build room");
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.scene_text(), t0);
    assert_eq!(doc.world().body_count(), 0);
    assert_eq!(doc.world().zone(1).unwrap().statics().len(), 0);
    assert!(!doc.is_dirty());
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.redo_label(), Some("build room"));

    // One redo reapplies all three commands with the same ids and fields.
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "build room");
    assert_eq!(doc.scene_text(), t_mid);
    let body = *doc.world().zone(1).unwrap().body(1).unwrap();
    assert_eq!(body.center_mm, [900, 100, 0]);
    assert_eq!(body.velocity_mm_s, [1, 2, 3]);
    let statics = doc.world().zone(1).unwrap().statics();
    assert_eq!(statics.len(), 1);
    assert_eq!(statics[0].id(), 1);
    assert_eq!(doc.world().static_asset(1), Some(2));
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 0);
}

#[test]
fn transaction_rollback_restores_world_history_and_selection() {
    let mut doc = document();
    doc.execute(spawn(1)).unwrap(); // body 1
    doc.execute(spawn_box(1, [500, 100, 0])).unwrap(); // body 2
    let before = doc.scene_text();
    let undo_before = doc.undo_depth();
    let one = selection(1, 1);
    doc.select(1, 1).unwrap();

    doc.begin_transaction("risky").unwrap();
    let report = doc
        .execute(EditCommand::DespawnBody { zone: 1, id: 1 })
        .unwrap();
    assert_eq!(report.selection_cleared, Some(one));
    assert_eq!(doc.selection(), None);
    doc.select(1, 2).unwrap();
    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 2,
        center_mm: [-800, 100, 0],
    })
    .unwrap();
    assert_ne!(doc.scene_text(), before);
    assert_eq!(
        doc.undo_depth(),
        undo_before,
        "open transaction records nothing"
    );

    doc.rollback_transaction().unwrap();
    assert!(!doc.in_transaction());
    assert_eq!(doc.scene_text(), before);
    assert_eq!(doc.undo_depth(), undo_before);
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.world().body_count(), 2);
    assert_eq!(
        doc.world().zone(1).unwrap().body(2).unwrap().center_mm,
        [500, 100, 0]
    );
    assert_eq!(
        doc.selection(),
        Some(one),
        "rollback restores the selection captured at begin"
    );
    assert_eq!(doc.summary().selection, Some(one));

    assert!(matches!(
        doc.rollback_transaction(),
        Err(EditorError::NoActiveTransaction)
    ));
    assert!(matches!(
        doc.commit_transaction(),
        Err(EditorError::NoActiveTransaction)
    ));

    // The document is fully usable after rollback: a new transaction works, and undo from
    // before the rolled-back transaction is unaffected.
    doc.begin_transaction("after rollback").unwrap();
    doc.execute(EditCommand::SetVelocity {
        zone: 1,
        id: 1,
        velocity_mm_s: [4, 0, 0],
    })
    .unwrap();
    assert_eq!(
        doc.commit_transaction().unwrap().as_deref(),
        Some("after rollback")
    );
    assert_eq!(doc.undo_depth(), undo_before + 1);
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "after rollback");
    assert!(matches!(
        doc.rollback_transaction(),
        Err(EditorError::NoActiveTransaction)
    ));
}

#[test]
fn empty_and_net_zero_transactions_record_nothing_and_keep_redo() {
    let mut doc = document();
    doc.execute(spawn(1)).unwrap(); // body 1 at [0, 100, 0]
    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 1,
        center_mm: [600, 100, 0],
    })
    .unwrap();
    doc.undo().unwrap(); // redo holds the teleport; body is back at [0, 100, 0]
    assert_eq!(doc.redo_depth(), 1);
    let before = doc.scene_text();
    let undo_before = doc.undo_depth();

    // Completely empty transaction.
    doc.begin_transaction("empty").unwrap();
    assert_eq!(doc.commit_transaction().unwrap(), None);
    assert!(!doc.in_transaction());
    assert_eq!(doc.undo_depth(), undo_before);
    assert_eq!(doc.redo_depth(), 1, "an empty commit leaves redo alone");
    assert_eq!(doc.scene_text(), before);

    // Commands executed, but the net text is identical to the start text.
    doc.begin_transaction("round trip").unwrap();
    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 1,
        center_mm: [5_000, 100, 0],
    })
    .unwrap();
    assert_ne!(doc.scene_text(), before);
    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 1,
        center_mm: [0, 100, 0],
    })
    .unwrap();
    assert_eq!(doc.scene_text(), before);
    assert_eq!(doc.commit_transaction().unwrap(), None);
    assert_eq!(doc.undo_depth(), undo_before);
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.scene_text(), before);
    assert_eq!(doc.undo_label(), Some("spawn box"));

    // The previously undone teleport is still redoable.
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "teleport body");
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [600, 100, 0]
    );
    assert_eq!(doc.redo_depth(), 0);
}

#[test]
fn active_transaction_rejects_nesting_undo_redo_and_save_without_damage() {
    let dir = TempDir::new("tx-reject");
    let path = dir.join("scene.trit");
    let mut doc = document();
    doc.execute(spawn(1)).unwrap(); // body 1
    let t1 = doc.scene_text();

    doc.begin_transaction("first").unwrap();
    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 1,
        center_mm: [300, 100, 0],
    })
    .unwrap();
    let t_in = doc.scene_text();

    // Nested begin, undo, redo and save are all refused and change nothing.
    assert!(matches!(
        doc.begin_transaction("second"),
        Err(EditorError::TransactionActive)
    ));
    assert_eq!(doc.transaction_label(), Some("first"));
    assert!(doc.in_transaction());
    assert!(matches!(doc.undo(), Err(EditorError::TransactionActive)));
    assert!(matches!(doc.redo(), Err(EditorError::TransactionActive)));
    assert!(matches!(
        doc.save(&path),
        Err(EditorError::TransactionActive)
    ));
    assert!(!path.exists(), "a refused save touches nothing");
    assert_eq!(doc.scene_text(), t_in);
    assert_eq!(
        doc.undo_depth(),
        1,
        "the first spawn is still the only undo entry"
    );
    assert_eq!(doc.redo_depth(), 0);

    // The open transaction still accepts commands and commits normally.
    let report = doc
        .execute(EditCommand::SetVelocity {
            zone: 1,
            id: 1,
            velocity_mm_s: [5, 6, 7],
        })
        .unwrap();
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert!(matches!(doc.undo(), Err(EditorError::TransactionActive)));
    assert_eq!(doc.commit_transaction().unwrap().as_deref(), Some("first"));
    let t_committed = doc.scene_text();
    assert_ne!(t_committed, t_in);
    assert_eq!(doc.undo_depth(), 2);
    assert!(!doc.in_transaction());

    // Undo is possible again; opening a transaction from a redone state refuses undo until
    // rolled back, after which undo/redo still work on the old stacks.
    doc.save(&path).unwrap();
    assert!(!doc.is_dirty());
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "first");
    assert_eq!(doc.scene_text(), t1);
    assert!(doc.is_dirty());

    doc.begin_transaction("temp").unwrap();
    doc.execute(EditCommand::SetBodyAsset {
        zone: 1,
        id: 1,
        asset: 3,
    })
    .unwrap();
    assert!(matches!(doc.undo(), Err(EditorError::TransactionActive)));
    assert!(matches!(doc.redo(), Err(EditorError::TransactionActive)));
    doc.rollback_transaction().unwrap();
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);

    let report = doc.redo().unwrap();
    assert_eq!(report.label, "first");
    assert_eq!(doc.scene_text(), t_committed);
    assert!(
        !doc.is_dirty(),
        "redo back to the saved transaction text is clean"
    );
    assert_eq!(doc.undo_depth(), 2);
    assert_eq!(doc.redo_depth(), 0);
}

#[test]
fn failed_commands_inside_transaction_change_nothing() {
    let mut doc = document();
    let t0 = doc.scene_text();
    doc.begin_transaction("mixed").unwrap();
    doc.execute(spawn(1)).unwrap(); // body 1
    let t1 = doc.scene_text();

    assert_rejected!(
        doc,
        EditCommand::DespawnBody { zone: 1, id: 99 },
        EditorError::BodyNotFound { zone: 1, id: 99 }
    );
    assert_rejected!(
        doc,
        EditCommand::SpawnBox {
            zone: 1,
            center_mm: [0, 0, 0],
            half_mm: [0, 1, 1],
            velocity_mm_s: [0; 3],
            mass: 1,
            asset: 0,
        },
        EditorError::NonPositiveHalf(_)
    );
    assert_rejected!(
        doc,
        EditCommand::AddStatic {
            zone: 1,
            min_mm: [5, 0, 0],
            max_mm: [4, 0, 0],
            asset: 0,
        },
        EditorError::InvertedBounds { axis: 0 }
    );
    assert!(
        doc.in_transaction(),
        "a failed command does not close the transaction"
    );
    assert_eq!(doc.scene_text(), t1, "failed commands changed nothing");
    assert_eq!(doc.undo_depth(), 0);

    assert_eq!(doc.commit_transaction().unwrap().as_deref(), Some("mixed"));
    assert_eq!(doc.undo_depth(), 1);
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), t0);
    assert_eq!(doc.world().body_count(), 0);
}

// ---------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------

#[test]
fn selection_survives_live_edits_and_clears_when_its_body_disappears() {
    let mut doc = document();
    doc.execute(spawn(1)).unwrap(); // body 1
    doc.execute(spawn_box(1, [800, 100, 0])).unwrap(); // body 2

    assert!(matches!(
        doc.select(9, 1),
        Err(EditorError::ZoneNotFound(9))
    ));
    assert!(matches!(
        doc.select(2, 1),
        Err(EditorError::BodyNotFound { zone: 2, id: 1 })
    ));
    assert!(matches!(
        doc.select(1, 99),
        Err(EditorError::BodyNotFound { zone: 1, id: 99 })
    ));
    assert_eq!(doc.selection(), None, "failed selects leave no selection");

    let one = selection(1, 1);
    doc.select(1, 1).unwrap();
    assert_eq!(doc.selection(), Some(one));
    assert_eq!(doc.summary().selection, Some(one));
    assert!(matches!(
        doc.select(1, 99),
        Err(EditorError::BodyNotFound { zone: 1, id: 99 })
    ));
    assert_eq!(
        doc.selection(),
        Some(one),
        "a failed select keeps the previous selection"
    );

    // Teleport and edits on other bodies keep the selection.
    let report = doc
        .execute(EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [300, 100, 0],
        })
        .unwrap();
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.selection(), Some(one));
    let report = doc
        .execute(EditCommand::SetBodyAsset {
            zone: 1,
            id: 2,
            asset: 9,
        })
        .unwrap();
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.selection(), Some(one));

    // Undo/redo of an edit that leaves body 1 alive keeps the selection.
    doc.undo().unwrap();
    assert_eq!(doc.selection(), Some(one));
    doc.redo().unwrap();
    assert_eq!(doc.selection(), Some(one));

    // Despawning the selected body clears it and reports it.
    let report = doc
        .execute(EditCommand::DespawnBody { zone: 1, id: 1 })
        .unwrap();
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert_eq!(report.selection_cleared, Some(one));
    assert_eq!(doc.selection(), None);
    assert_eq!(doc.summary().selection, None);

    // Undo restores the same body id, but a cleared selection is not restored automatically.
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "despawn body");
    assert_eq!(report.selection_cleared, None);
    let body = *doc.world().zone(1).unwrap().body(1).unwrap();
    assert_eq!(
        body.center_mm,
        [300, 100, 0],
        "the same id is back with its fields"
    );
    assert_eq!(
        doc.selection(),
        None,
        "the selection was cleared and must be chosen again"
    );

    // Re-selecting the restored body works, and redo of the despawn clears it again.
    doc.select(1, 1).unwrap();
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "despawn body");
    assert_eq!(report.selection_cleared, Some(one));
    assert_eq!(doc.selection(), None);
    assert!(doc.world().zone(1).unwrap().body(1).is_none());

    // Undo once more: body 1 returns with the same id and accepts new commands.
    doc.undo().unwrap();
    doc.select(1, 1).unwrap();
    let report = doc
        .execute(EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [1_200, 100, 0],
        })
        .unwrap();
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.selection(), Some(one));
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [1_200, 100, 0]
    );

    // Undo the teleport: body 1 still exists, so the selection is kept.
    let report = doc.undo().unwrap();
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.selection(), Some(one));

    // Select body 2; undo edits that keep it alive, then undo its spawn.
    let two = selection(1, 2);
    doc.select(1, 2).unwrap();
    let report = doc.undo().unwrap(); // set body asset on body 2
    assert_eq!(report.label, "set body asset");
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.selection(), Some(two));
    let report = doc.undo().unwrap(); // teleport of body 1
    assert_eq!(report.label, "teleport body");
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.selection(), Some(two));
    let report = doc.undo().unwrap(); // spawn of body 2
    assert_eq!(report.label, "spawn box");
    assert_eq!(report.selection_cleared, Some(two));
    assert_eq!(doc.selection(), None);
    assert!(doc.world().zone(1).unwrap().body(2).is_none());
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [0, 100, 0],
        "body 1 kept its id and state through undo"
    );

    // Redo brings body 2 back with the same id; the cleared selection stays cleared.
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "spawn box");
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.selection(), None);
    let body = *doc.world().zone(1).unwrap().body(2).unwrap();
    assert_eq!(body.center_mm, [800, 100, 0]);
    assert_eq!(body.asset, 5);

    // The restored id keeps accepting commands; the new edit clears redo.
    doc.select(1, 2).unwrap();
    let report = doc
        .execute(EditCommand::SetVelocity {
            zone: 1,
            id: 2,
            velocity_mm_s: [7, 8, 9],
        })
        .unwrap();
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert_eq!(report.selection_cleared, None);
    assert_eq!(
        doc.world().zone(1).unwrap().body(2).unwrap().velocity_mm_s,
        [7, 8, 9]
    );
    assert!(matches!(doc.redo(), Err(EditorError::NothingToRedo)));
}

#[test]
fn selection_clears_on_spawn_undo_and_clear_selection_reports_it() {
    let mut doc = document();
    doc.execute(spawn(1)).unwrap(); // body 1
    doc.execute(spawn_box(1, [400, 100, 0])).unwrap(); // body 2
    let two = selection(1, 2);
    doc.select(1, 2).unwrap();

    // Undoing the spawn of the selected body clears and reports the selection.
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "spawn box");
    assert_eq!(report.selection_cleared, Some(two));
    assert_eq!(doc.selection(), None);

    // Explicit clear returns the selection.
    doc.select(1, 1).unwrap();
    assert_eq!(doc.clear_selection(), Some(selection(1, 1)));
    assert_eq!(doc.clear_selection(), None);
    assert_eq!(doc.selection(), None);
}

// ---------------------------------------------------------------------------
// Files: open / save / baseline
// ---------------------------------------------------------------------------

#[test]
fn save_open_roundtrip_keeps_baseline_and_text_stable() {
    let dir = TempDir::new("roundtrip");
    let path = dir.join("level scene.trit");
    let copy = dir.join("copy.trit");

    let mut doc = document();
    doc.execute(spawn(1)).unwrap(); // body 1 in zone 1
    doc.execute(spawn_box(2, [50, 60, 70])).unwrap(); // body 2 in zone 2
    doc.execute(add_static(1, 4)).unwrap(); // static 1
    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 1,
        center_mm: [200, 100, 0],
    })
    .unwrap();
    doc.select(1, 1).unwrap();
    let text = doc.scene_text();
    assert!(doc.is_dirty());

    doc.save(&path).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.saved_text(), text);
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    assert_eq!(
        World::from_scene_text(&text).unwrap().to_scene_text(),
        text,
        "the saved file is the world's canonical scene text"
    );

    let mut opened = EditorDocument::open(&path).unwrap();
    assert!(!opened.is_dirty());
    assert_eq!(opened.saved_text(), text);
    assert_eq!(opened.scene_text(), text);
    assert_eq!(opened.world().to_scene_text(), text);
    assert_eq!(
        opened.selection(),
        None,
        "a freshly opened document has no selection"
    );
    assert_eq!(opened.undo_depth(), 0);
    assert_eq!(opened.redo_depth(), 0);
    let summary = opened.summary();
    assert_eq!((summary.bodies, summary.statics), (2, 1));
    assert_eq!(
        opened.world().zone(1).unwrap().body(1).unwrap().center_mm,
        [200, 100, 0]
    );
    let second = *opened.world().zone(2).unwrap().body(2).unwrap();
    assert_eq!(second.center_mm, [50, 60, 70]);
    assert_eq!(second.asset, 5);
    assert_eq!(opened.world().static_asset(1), Some(4));

    // Saving an unchanged opened document writes identical bytes and stays clean.
    opened.save(&copy).unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), text);
    assert!(!opened.is_dirty());
    assert_eq!(opened.saved_text(), text);

    // open -> save -> open is stable.
    let again = EditorDocument::open(&copy).unwrap();
    assert_eq!(again.scene_text(), text);
    assert_eq!(again.saved_text(), text);
    assert!(!again.is_dirty());

    // Commands and undo work on the opened document, with the saved ids and counters.
    let report = opened
        .execute(EditCommand::TeleportBody {
            zone: 1,
            id: 1,
            center_mm: [50, 100, 0],
        })
        .unwrap();
    assert_eq!(report.outcome, CommandOutcome::Changed);
    assert!(opened.is_dirty());
    let report = opened.undo().unwrap();
    assert_eq!(report.label, "teleport body");
    assert!(!opened.is_dirty());
    assert_eq!(opened.scene_text(), text);

    let report = opened
        .execute(EditCommand::SpawnBox {
            zone: 1,
            center_mm: [0, 0, 0],
            half_mm: [1, 1, 1],
            velocity_mm_s: [0; 3],
            mass: 1,
            asset: 0,
        })
        .unwrap();
    assert_eq!(
        report.outcome,
        CommandOutcome::Body(3),
        "the next-body counter survived save and open"
    );
}

#[test]
fn open_accepts_non_canonical_text_and_stabilizes_it_on_save() {
    let dir = TempDir::new("canonical");
    let path = dir.join("commented.trit");
    let canonical = seeded_world().to_scene_text();
    let commented = format!("# hand-written header\n\n{canonical}");
    fs::write(&path, &commented).unwrap();

    let mut doc = EditorDocument::open(&path).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(
        doc.saved_text(),
        canonical,
        "the baseline is the world's canonical text, not the raw file"
    );
    assert_eq!(doc.scene_text(), canonical);

    // Undo back to the baseline restores the canonical text and is clean.
    doc.execute(spawn(1)).unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), canonical);
    assert!(!doc.is_dirty());

    // Saving rewrites the file canonically; reopening is stable.
    doc.save(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), canonical);
    let reopened = EditorDocument::open(&path).unwrap();
    assert_eq!(reopened.saved_text(), canonical);
    assert!(!reopened.is_dirty());
}

const BODY_LINE_1: &str =
    "body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824";

#[test]
fn open_reports_missing_and_malformed_files() {
    let dir = TempDir::new("open");
    let missing = dir.join("missing.trit");
    assert!(matches!(
        EditorDocument::open(&missing),
        Err(EditorError::Io(_))
    ));
    let bad = dir.join("bad.trit");
    fs::write(&bad, "trit-world 10\ncell_mm 2000\n").unwrap();
    assert!(matches!(
        EditorDocument::open(&bad),
        Err(EditorError::Scene(_))
    ));
    fs::write(&bad, "not a scene\n").unwrap();
    assert!(matches!(
        EditorDocument::open(&bad),
        Err(EditorError::Scene(_))
    ));

    // The world parser rejects a `next` counter that does not exceed a live id; open
    // surfaces that as a scene error instead of returning a document that cannot grow.
    let collision = dir.join("collision.trit");
    let collision_text =
        format!("trit-world 10\ncell_mm 2000\nticks 0\nnext 1 1 1\nzone 1\n{BODY_LINE_1}\nend\n");
    fs::write(&collision, &collision_text).unwrap();
    let error = EditorDocument::open(&collision).expect_err("counter collision is rejected");
    assert!(matches!(error, EditorError::Scene(_)), "{error}");

    // With a consistent counter the hand-written file opens clean, and the next spawn
    // continues from the saved counter instead of re-deriving ids.
    let hand = dir.join("hand.trit");
    let hand_text = format!(
        "trit-world 20\ncell_mm 2000\nticks 0\nnext 2 1 1 1 1\nsolver 16 1 3 1 4 0\nzone 1\n{BODY_LINE_1}\nend\n"
    );
    fs::write(&hand, &hand_text).unwrap();
    let mut doc = EditorDocument::open(&hand).expect("hand-written scene parses");
    assert_eq!(doc.scene_text(), hand_text);
    assert!(!doc.is_dirty());
    let report = doc.execute(spawn(1)).unwrap();
    assert_eq!(report.outcome, CommandOutcome::Body(2));
    assert_eq!(doc.world().body_count(), 2);
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), hand_text);
    assert!(!doc.is_dirty());
}

#[test]
fn failed_save_keeps_old_file_baseline_and_cleans_staging() {
    let dir = TempDir::new("failed-save");
    let target = dir.join("scene.trit");
    let mut doc = document();
    doc.execute(spawn(1)).unwrap();
    let text1 = doc.scene_text();

    doc.save(&target).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(fs::read_to_string(&target).unwrap(), text1);

    // Replacing an existing file works and updates the baseline.
    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 1,
        center_mm: [500, 100, 0],
    })
    .unwrap();
    let text2 = doc.scene_text();
    doc.save(&target).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), text2);
    assert!(!doc.is_dirty());

    // Saving onto a directory fails; the directory, the old file and the baseline survive.
    let blocked = dir.join("blocked");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("keep.txt"), b"keep me").unwrap();
    doc.execute(EditCommand::SetVelocity {
        zone: 1,
        id: 1,
        velocity_mm_s: [9, 9, 9],
    })
    .unwrap();
    let dirty_text = doc.scene_text();
    assert_ne!(dirty_text, text2);

    let error = doc
        .save(&blocked)
        .expect_err("a directory is not a file destination");
    assert!(matches!(error, EditorError::Io(_)), "{error}");
    assert_eq!(fs::read(blocked.join("keep.txt")).unwrap(), b"keep me");
    assert!(blocked.is_dir());
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        text2,
        "the previous saved file is untouched"
    );
    assert!(doc.is_dirty(), "a failed save does not move the baseline");
    assert_eq!(doc.saved_text(), text2);
    assert_eq!(doc.scene_text(), dirty_text);
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        2,
        "the staging file was removed ({:?})",
        fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>()
    );

    // A missing parent directory fails the same way.
    let missing = dir.join("no-such-dir").join("scene.trit");
    let error = doc.save(&missing).expect_err("missing parent");
    assert!(matches!(error, EditorError::Io(_)), "{error}");
    assert!(doc.is_dirty());
    assert_eq!(doc.saved_text(), text2);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);

    // A later valid save works, writes the current text, and clears dirty.
    let final_path = dir.join("final.trit");
    doc.save(&final_path).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.saved_text(), dirty_text);
    assert_eq!(fs::read_to_string(&final_path).unwrap(), dirty_text);
    assert_eq!(
        doc.world().zone(1).unwrap().body(1).unwrap().velocity_mm_s,
        [9, 9, 9]
    );
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        3,
        "only target, blocked and final remain"
    );
}

#[cfg(windows)]
#[test]
fn windows_locked_destination_preserves_old_file_and_baseline() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = TempDir::new("locked");
    let path = dir.join("scene.trit");
    let mut doc = document();
    doc.execute(spawn(1)).unwrap();
    let original = doc.scene_text();
    doc.save(&path).unwrap();
    assert!(!doc.is_dirty());

    doc.execute(EditCommand::TeleportBody {
        zone: 1,
        id: 1,
        center_mm: [400, 100, 0],
    })
    .unwrap();
    let edited = doc.scene_text();
    assert_ne!(original, edited);

    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .expect("open destination without sharing");
    let error = doc
        .save(&path)
        .expect_err("locked destination must fail deterministically");
    assert!(matches!(error, EditorError::Io(_)), "{error}");
    drop(lock);

    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original,
        "the old file survives the failed replacement"
    );
    assert!(doc.is_dirty());
    assert_eq!(doc.saved_text(), original);
    assert_eq!(doc.scene_text(), edited);
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        1,
        "the staging file was removed"
    );

    // The caller can load the old file, and retrying the save after unlocking succeeds.
    let reopened = EditorDocument::open(&path).unwrap();
    assert_eq!(reopened.scene_text(), original);
    assert!(!reopened.is_dirty());
    doc.save(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    assert!(!doc.is_dirty());
    assert_eq!(doc.saved_text(), edited);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
