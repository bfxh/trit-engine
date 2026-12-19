//! Multi-scene workspace: naming, routing, active scene, transactions, saving and errors.

use std::error::Error as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_editor::{
    is_valid_scene_name, SceneCommandOutcome, SceneCommandReport, SceneDocument,
    SceneDocumentError, SceneEditCommand, SceneWorkspace, WorkspaceError, WorkspaceSummary,
    MAX_WORKSPACE_SCENES,
};
use trit_scene::{ComponentValue, EntityId, Prefab, Scene, SceneError, Transform};

/// A unique directory per test under `D:/tmp` (or the system temp dir); removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = if Path::new("D:/tmp").is_dir() {
            PathBuf::from("D:/tmp")
        } else {
            std::env::temp_dir()
        };
        let path = root.join(format!(
            "trit-editor-workspace-{tag}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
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

fn eid(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero entity id")
}

fn empty_doc() -> SceneDocument {
    SceneDocument::new(Scene::new()).expect("empty scene is reloadable")
}

fn spawn_named(name: &str) -> SceneEditCommand {
    SceneEditCommand::Spawn {
        name: Some(name.to_owned()),
        parent: None,
        transform: None,
    }
}

fn expect_entity(report: SceneCommandReport) -> EntityId {
    match report.outcome {
        SceneCommandOutcome::Entity(id) => id,
        other => panic!("expected an entity outcome, got {other:?}"),
    }
}

#[test]
fn insert_lookup_order_and_active_scene() {
    let mut workspace = SceneWorkspace::new();
    assert!(workspace.is_empty());
    assert_eq!(workspace.len(), 0);
    assert_eq!(workspace.active_name(), None);
    assert!(workspace.active_scene().is_none());
    assert_eq!(
        workspace.summary(),
        WorkspaceSummary {
            scenes: 0,
            dirty_scenes: 0,
            entities: 0,
            components: 0,
            active: None,
        }
    );

    workspace.insert_scene("menu", empty_doc()).unwrap();
    workspace.insert_scene("arena", empty_doc()).unwrap();
    assert_eq!(workspace.scene_names(), vec!["arena", "menu"]);
    assert_eq!(workspace.len(), 2);
    assert!(!workspace.is_empty());
    assert!(workspace.contains("arena"));
    assert!(!workspace.contains("missing"));
    assert_eq!(
        workspace.active_name(),
        Some("menu"),
        "the first inserted scene becomes active"
    );
    assert!(workspace.active_scene().is_some());
    assert!(workspace.scene("menu").is_some());
    assert!(workspace.scene("nope").is_none());
    assert!(workspace.scene_mut("nope").is_none());
    assert!(workspace.entry("menu").unwrap().path.is_none());
    assert!(workspace.path("menu").is_none());

    workspace.set_active("arena").unwrap();
    assert_eq!(workspace.active_name(), Some("arena"));
    assert_eq!(
        workspace.active_scene().unwrap().scene_text(),
        Scene::new().to_text()
    );
    let error = workspace.set_active("nope").unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(name) if name == "nope"));
    assert_eq!(
        workspace.active_name(),
        Some("arena"),
        "a failed set_active keeps the old active scene"
    );
}

#[test]
fn invalid_duplicate_and_over_limit_names_are_rejected() {
    let mut workspace = SceneWorkspace::new();
    let too_long = "a".repeat(65);
    for bad in [
        "",
        "Main",
        "has space",
        "a/b",
        "UPPER",
        "tab\tname",
        "line\nname",
        "é",
        too_long.as_str(),
    ] {
        let error = workspace
            .insert_scene(bad, empty_doc())
            .expect_err("invalid name must be rejected");
        assert!(
            matches!(error, WorkspaceError::Name(ref name) if name == bad),
            "unexpected error: {error}"
        );
        assert!(error.to_string().contains("invalid scene name"));
    }
    assert!(workspace.is_empty());

    assert!(is_valid_scene_name("level_01.a-b"));
    assert!(is_valid_scene_name("9"));
    assert!(!is_valid_scene_name("Level"));
    assert!(!is_valid_scene_name(""));
    assert!(!is_valid_scene_name(&"a".repeat(65)));

    workspace.insert_scene("main", empty_doc()).unwrap();
    let error = workspace.insert_scene("main", empty_doc()).unwrap_err();
    assert!(matches!(error, WorkspaceError::Duplicate(ref name) if name == "main"));
    assert!(!workspace.is_any_dirty());
    assert_eq!(
        workspace.len(),
        1,
        "duplicate insert left the workspace unchanged"
    );

    let long_name = "b".repeat(64);
    for name in ["a", long_name.as_str(), "x.y-z_9"] {
        workspace.insert_scene(name, empty_doc()).unwrap();
    }
    assert_eq!(workspace.len(), 4);

    while workspace.len() < MAX_WORKSPACE_SCENES {
        let name = format!("s{:02}", workspace.len());
        workspace.insert_scene(name, empty_doc()).unwrap();
    }
    let before: Vec<String> = workspace
        .scene_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let error = workspace.insert_scene("overflow", empty_doc()).unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Limit { limit } if limit == MAX_WORKSPACE_SCENES
    ));
    let after: Vec<String> = workspace
        .scene_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(after, before);
    assert_eq!(workspace.len(), MAX_WORKSPACE_SCENES);
}

#[test]
fn open_scene_and_open_existing_record_paths_and_validate_before_replacing() {
    let dir = TempDir::new("open");
    let first = dir.join("first.trt");
    let second = dir.join("second.trt");
    let broken = dir.join("broken.trt");

    let mut doc = empty_doc();
    expect_entity(doc.apply(spawn_named("alpha")).unwrap());
    doc.save(&first).unwrap();

    let mut doc2 = empty_doc();
    expect_entity(doc2.apply(spawn_named("beta")).unwrap());
    expect_entity(doc2.apply(spawn_named("gamma")).unwrap());
    doc2.save(&second).unwrap();
    fs::write(&broken, "trit-scene 1\nnext_id 0\n").unwrap();

    let mut workspace = SceneWorkspace::new();
    workspace.open_scene("level", &first).unwrap();
    assert_eq!(workspace.path("level"), Some(first.as_path()));
    assert_eq!(workspace.active_name(), Some("level"));
    assert!(!workspace.dirty("level").unwrap());
    assert_eq!(workspace.scene("level").unwrap().scene().len(), 1);

    let error = workspace.open_scene("level", &second).unwrap_err();
    assert!(matches!(error, WorkspaceError::Duplicate(_)));
    assert_eq!(workspace.path("level"), Some(first.as_path()));
    assert_eq!(workspace.scene("level").unwrap().scene().len(), 1);

    let error = workspace
        .open_scene("missing", dir.join("nope.trt"))
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::Io(_)), "{error}");
    assert!(!workspace.contains("missing"));

    let error = workspace.open_scene("bad", &broken).unwrap_err();
    assert!(matches!(error, WorkspaceError::Scene(_)), "{error}");
    assert!(!workspace.contains("bad"));

    let error = workspace.open_scene("BadName", &first).unwrap_err();
    assert!(matches!(error, WorkspaceError::Name(_)));
    assert!(!workspace.contains("BadName"));

    // open_existing replaces the document in place, keeps it active and records the new path
    workspace.set_active("level").unwrap();
    workspace.apply("level", spawn_named("temp")).unwrap();
    assert!(workspace.dirty("level").unwrap());
    workspace.open_existing("level", &second).unwrap();
    assert_eq!(workspace.path("level"), Some(second.as_path()));
    assert_eq!(workspace.scene("level").unwrap().scene().len(), 2);
    assert!(!workspace.dirty("level").unwrap());
    assert_eq!(workspace.active_name(), Some("level"));
    assert!(!workspace.scene("level").unwrap().can_undo());

    // a failing open_existing leaves the current document and recorded path untouched
    let text_before = workspace.scene("level").unwrap().scene_text();
    let error = workspace.open_existing("level", &broken).unwrap_err();
    assert!(matches!(error, WorkspaceError::Scene(_)));
    let error = workspace
        .open_existing("level", dir.join("missing.trt"))
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::Io(_)));
    let error = workspace.open_existing("nope", &first).unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
    assert_eq!(workspace.path("level"), Some(second.as_path()));
    assert_eq!(workspace.scene("level").unwrap().scene_text(), text_before);
}

#[test]
fn apply_is_routed_by_name_and_histories_stay_independent() {
    let mut workspace = SceneWorkspace::new();
    workspace.insert_scene("alpha", empty_doc()).unwrap();
    workspace.insert_scene("beta", empty_doc()).unwrap();
    let beta_before = workspace.scene("beta").unwrap().scene_text();

    let first = expect_entity(workspace.apply("alpha", spawn_named("a1")).unwrap());
    assert_eq!(workspace.scene("alpha").unwrap().scene().len(), 1);
    assert_eq!(workspace.scene("beta").unwrap().scene_text(), beta_before);
    assert!(workspace.dirty("alpha").unwrap());
    assert!(!workspace.dirty("beta").unwrap());
    assert_eq!(workspace.scene("alpha").unwrap().undo_depth(), 1);
    assert_eq!(workspace.scene("beta").unwrap().undo_depth(), 0);

    // undoing a scene with no history fails without touching the other scene
    let error = workspace.undo("beta").unwrap_err();
    assert!(
        matches!(
            error,
            WorkspaceError::Document(SceneDocumentError::NothingToUndo)
        ),
        "{error}"
    );
    assert!(workspace.dirty("alpha").unwrap());
    let error = workspace.redo("beta").unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Document(SceneDocumentError::NothingToRedo)
    ));

    let hero = expect_entity(
        workspace
            .apply_labeled("beta", "add hero", spawn_named("hero"))
            .unwrap(),
    );
    assert_eq!(
        workspace.scene("beta").unwrap().undo_label(),
        Some("add hero")
    );
    assert_eq!(
        workspace.scene("alpha").unwrap().undo_label(),
        Some("spawn")
    );

    let beta_text = workspace.scene("beta").unwrap().scene_text();
    let history = workspace.undo("alpha").unwrap();
    assert_eq!(history.label, "spawn");
    assert!(workspace.scene("alpha").unwrap().scene().is_empty());
    assert!(!workspace.dirty("alpha").unwrap());
    assert_eq!(workspace.scene("beta").unwrap().scene_text(), beta_text);
    assert!(workspace.scene("alpha").unwrap().can_redo());
    assert!(!workspace.scene("beta").unwrap().can_redo());

    workspace.redo("alpha").unwrap();
    assert_eq!(
        workspace.scene("alpha").unwrap().scene().name(first),
        Some("a1")
    );
    assert_eq!(
        workspace.scene("beta").unwrap().scene().name(hero),
        Some("hero")
    );

    // apply_active routes to the active scene
    workspace.set_active("alpha").unwrap();
    let report = workspace.apply_active(spawn_named("a2")).unwrap();
    assert_eq!(expect_entity(report), eid(2));
    assert!(workspace
        .scene("alpha")
        .unwrap()
        .scene()
        .name(eid(2))
        .is_some());
    assert!(workspace
        .scene("beta")
        .unwrap()
        .scene()
        .name(eid(2))
        .is_none());

    let error = workspace.apply("nope", spawn_named("x")).unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
    let error = workspace
        .apply_labeled("nope", "label", spawn_named("x"))
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));

    let mut empty = SceneWorkspace::new();
    let error = empty.apply_active(spawn_named("x")).unwrap_err();
    assert!(matches!(error, WorkspaceError::NoActiveScene));

    // direct mutable access still goes through the document's tracked API
    let beta_doc = workspace.scene_mut("beta").unwrap();
    assert_eq!(beta_doc.scene().name(hero), Some("hero"));
    workspace
        .active_scene_mut()
        .unwrap()
        .apply(spawn_named("a3"))
        .unwrap();
    assert!(workspace
        .scene("alpha")
        .unwrap()
        .scene()
        .name(eid(3))
        .is_some());
    assert_eq!(workspace.scene("beta").unwrap().undo_depth(), 1);
}

#[test]
fn transactions_are_per_scene_and_routed_by_name() {
    let mut workspace = SceneWorkspace::new();
    workspace.insert_scene("alpha", empty_doc()).unwrap();
    workspace.insert_scene("beta", empty_doc()).unwrap();

    workspace.begin_transaction("alpha", "build level").unwrap();
    assert!(workspace.scene("alpha").unwrap().in_transaction());
    assert!(!workspace.scene("beta").unwrap().in_transaction());
    let a1 = expect_entity(workspace.apply_active(spawn_named("a1")).unwrap());
    workspace.apply("alpha", spawn_named("a2")).unwrap();

    // beta is not in a transaction: its edit records its own undo entry
    expect_entity(workspace.apply("beta", spawn_named("b1")).unwrap());
    assert_eq!(workspace.scene("beta").unwrap().undo_depth(), 1);
    let error = workspace.undo("alpha").unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Document(SceneDocumentError::TransactionActive)
    ));

    let label = workspace.commit_transaction("alpha").unwrap();
    assert_eq!(label.as_deref(), Some("build level"));
    assert_eq!(workspace.scene("alpha").unwrap().undo_depth(), 1);
    let history = workspace.undo("alpha").unwrap();
    assert_eq!(history.label, "build level");
    assert!(workspace.scene("alpha").unwrap().scene().is_empty());
    assert!(workspace
        .scene("beta")
        .unwrap()
        .scene()
        .name(eid(1))
        .is_some());
    workspace.redo("alpha").unwrap();
    assert!(workspace.scene("alpha").unwrap().scene().name(a1).is_some());

    // rollback restores only the named scene
    workspace.begin_transaction("beta", "temp").unwrap();
    workspace.apply("beta", spawn_named("b2")).unwrap();
    workspace.rollback_transaction("beta").unwrap();
    assert!(!workspace.scene("beta").unwrap().in_transaction());
    assert_eq!(workspace.scene("beta").unwrap().scene().len(), 1);
    let error = workspace.commit_transaction("beta").unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Document(SceneDocumentError::NoActiveTransaction)
    ));
    let error = workspace.rollback_transaction("beta").unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Document(SceneDocumentError::NoActiveTransaction)
    ));
    let error = workspace.begin_transaction("nope", "x").unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
    let error = workspace.undo("nope").unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
    let error = workspace.redo("nope").unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
}

#[test]
fn remove_rename_and_active_fallback() {
    let mut workspace = SceneWorkspace::new();
    for name in ["a", "b", "c"] {
        workspace.insert_scene(name, empty_doc()).unwrap();
    }
    assert_eq!(workspace.active_name(), Some("a"));

    let mut doc = empty_doc();
    expect_entity(doc.apply(spawn_named("saved")).unwrap());
    workspace.insert_scene("d", doc).unwrap();
    workspace.apply("d", spawn_named("later")).unwrap();
    workspace.rename_scene("d", "delta").unwrap();
    assert!(!workspace.contains("d"));
    assert_eq!(workspace.scene("delta").unwrap().scene().len(), 2);
    assert_eq!(workspace.scene_names(), vec!["a", "b", "c", "delta"]);

    let error = workspace.rename_scene("missing", "x").unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
    let error = workspace.rename_scene("a", "Bad Name").unwrap_err();
    assert!(matches!(error, WorkspaceError::Name(_)));
    let error = workspace.rename_scene("a", "b").unwrap_err();
    assert!(matches!(error, WorkspaceError::Duplicate(_)));
    let error = workspace.rename_scene("a", "a").unwrap_err();
    assert!(matches!(error, WorkspaceError::Duplicate(_)));
    assert_eq!(workspace.scene_names(), vec!["a", "b", "c", "delta"]);
    assert_eq!(workspace.active_name(), Some("a"));

    // removing the active scene activates the first remaining scene
    let removed = workspace.remove_scene("a").unwrap();
    assert!(removed.scene().is_empty());
    assert_eq!(workspace.active_name(), Some("b"));
    let removed = workspace.remove_scene("delta").unwrap();
    assert_eq!(removed.scene().len(), 2);
    assert_eq!(workspace.active_name(), Some("b"));

    // renaming the active scene keeps it active
    workspace.set_active("c").unwrap();
    workspace.rename_scene("c", "charlie").unwrap();
    assert_eq!(workspace.active_name(), Some("charlie"));
    let error = workspace.remove_scene("nope").unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));

    workspace.remove_scene("charlie").unwrap();
    assert_eq!(workspace.active_name(), Some("b"));
    workspace.remove_scene("b").unwrap();
    assert_eq!(workspace.active_name(), None);
    assert!(workspace.is_empty());
    assert!(workspace.active_scene().is_none());
    assert!(workspace.active_scene_mut().is_none());
    assert_eq!(
        workspace.summary(),
        WorkspaceSummary {
            scenes: 0,
            dirty_scenes: 0,
            entities: 0,
            components: 0,
            active: None,
        }
    );
}

#[test]
fn save_uses_explicit_then_recorded_paths() {
    let dir = TempDir::new("save");
    let path_a = dir.join("a.trt");
    let path_b = dir.join("b.trt");
    let mut workspace = SceneWorkspace::new();
    workspace.insert_scene("main", empty_doc()).unwrap();

    let error = workspace.save("main", None).unwrap_err();
    assert!(matches!(error, WorkspaceError::NoPath(ref name) if name == "main"));
    assert!(!path_a.exists());

    workspace.apply("main", spawn_named("one")).unwrap();
    assert!(workspace.dirty("main").unwrap());
    let written = workspace.save("main", Some(&path_a)).unwrap();
    assert_eq!(written, path_a);
    assert_eq!(workspace.path("main"), Some(path_a.as_path()));
    assert!(!workspace.dirty("main").unwrap());
    assert_eq!(
        fs::read_to_string(&path_a).unwrap(),
        workspace.scene("main").unwrap().scene_text()
    );

    // a later save without a path reuses the recorded path
    workspace.apply("main", spawn_named("two")).unwrap();
    let written = workspace.save("main", None).unwrap();
    assert_eq!(written, path_a);
    assert_eq!(
        fs::read_to_string(&path_a).unwrap(),
        workspace.scene("main").unwrap().scene_text()
    );
    assert!(!workspace.dirty("main").unwrap());

    // an explicit path is written and becomes the recorded path
    workspace.apply("main", spawn_named("three")).unwrap();
    workspace.save("main", Some(&path_b)).unwrap();
    assert_eq!(workspace.path("main"), Some(path_b.as_path()));
    assert_eq!(
        fs::read_to_string(&path_b).unwrap(),
        workspace.scene("main").unwrap().scene_text()
    );
    assert!(!workspace.dirty("main").unwrap());

    // save_as is the explicit-path shorthand
    workspace.apply("main", spawn_named("four")).unwrap();
    workspace.save_as("main", &path_a).unwrap();
    assert_eq!(workspace.path("main"), Some(path_a.as_path()));
    assert_eq!(
        fs::read_to_string(&path_a).unwrap(),
        workspace.scene("main").unwrap().scene_text()
    );

    let error = workspace.save("nope", None).unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
    let error = workspace.save_as("nope", &path_a).unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
}

#[test]
fn save_all_saves_in_name_order_and_stops_at_the_first_failure() {
    let dir = TempDir::new("save-all");
    let path_a = dir.join("a.trt");
    let path_b = dir.join("b.trt");
    let path_c = dir.join("c.trt");
    let mut workspace = SceneWorkspace::new();
    for name in ["a", "b", "c"] {
        workspace.insert_scene(name, empty_doc()).unwrap();
    }
    workspace.apply("a", spawn_named("a1")).unwrap();
    workspace.apply("b", spawn_named("b1")).unwrap();
    workspace.apply("c", spawn_named("c1")).unwrap();
    workspace.save_as("a", &path_a).unwrap();
    workspace.save_as("c", &path_c).unwrap();
    workspace.apply("a", spawn_named("a2")).unwrap();
    workspace.apply("c", spawn_named("c2")).unwrap();

    // b has no path: a is saved first, then b fails and c is never attempted
    let error = workspace.save_all().unwrap_err();
    assert!(matches!(error, WorkspaceError::NoPath(ref name) if name == "b"));
    assert!(
        !workspace.dirty("a").unwrap(),
        "a was saved before the failure"
    );
    assert_eq!(
        fs::read_to_string(&path_a).unwrap(),
        workspace.scene("a").unwrap().scene_text()
    );
    assert!(workspace.dirty("c").unwrap(), "c was not reached");
    assert!(!path_b.exists());

    workspace.save_as("b", &path_b).unwrap();
    workspace.apply("b", spawn_named("b2")).unwrap();
    let saved = workspace.save_all().unwrap();
    assert_eq!(
        saved,
        vec![
            ("a".to_owned(), path_a.clone()),
            ("b".to_owned(), path_b.clone()),
            ("c".to_owned(), path_c.clone()),
        ]
    );
    assert!(!workspace.is_any_dirty());
    assert_eq!(workspace.summary().dirty_scenes, 0);
    for (name, path) in &saved {
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            workspace.scene(name).unwrap().scene_text()
        );
    }
    assert!(SceneWorkspace::new().save_all().unwrap().is_empty());
}

#[test]
fn failed_save_keeps_the_recorded_path_and_never_moves_the_baseline() {
    let dir = TempDir::new("save-fail");
    let good = dir.join("good.trt");
    let blocker = dir.join("not-a-directory");
    fs::write(&blocker, "file in the way").unwrap();
    let bad = blocker.join("scene.trt");

    let mut workspace = SceneWorkspace::new();
    workspace.insert_scene("main", empty_doc()).unwrap();
    workspace.apply("main", spawn_named("one")).unwrap();
    workspace.save_as("main", &good).unwrap();
    workspace.apply("main", spawn_named("two")).unwrap();
    let text = workspace.scene("main").unwrap().scene_text();

    let error = workspace.save("main", Some(&bad)).unwrap_err();
    assert!(
        matches!(error, WorkspaceError::Io(_)),
        "unexpected error: {error}"
    );
    assert_eq!(
        workspace.path("main"),
        Some(good.as_path()),
        "a failed save must not record the bad path"
    );
    assert!(
        workspace.dirty("main").unwrap(),
        "a failed save must not move the baseline"
    );
    assert_eq!(workspace.scene("main").unwrap().scene_text(), text);
    let on_disk = fs::read_to_string(&good).unwrap();
    assert!(
        !on_disk.contains("two"),
        "the old file keeps the old baseline"
    );
    assert_eq!(on_disk, workspace.scene("main").unwrap().saved_text());

    // the recorded path still works afterwards
    workspace.save("main", None).unwrap();
    assert!(!workspace.dirty("main").unwrap());

    // an open transaction blocks save without side effects
    workspace.apply("main", spawn_named("three")).unwrap();
    let text_with_three = workspace.scene("main").unwrap().scene_text();
    workspace.begin_transaction("main", "hold").unwrap();
    let error = workspace.save("main", None).unwrap_err();
    assert!(
        matches!(
            error,
            WorkspaceError::Document(SceneDocumentError::TransactionActive)
        ),
        "{error}"
    );
    assert!(workspace.dirty("main").unwrap());
    assert_eq!(
        workspace.scene("main").unwrap().scene_text(),
        text_with_three
    );
    workspace.rollback_transaction("main").unwrap();
    assert_eq!(
        workspace.scene("main").unwrap().scene_text(),
        text_with_three,
        "rollback restores the text captured at begin_transaction"
    );
    assert!(workspace.dirty("main").unwrap());
    workspace.undo("main").unwrap();
    assert_eq!(workspace.scene("main").unwrap().scene_text(), text);
    assert!(!workspace.dirty("main").unwrap());
}

#[test]
fn dirty_tracking_and_summary_counts() {
    let dir = TempDir::new("summary");
    let path_beta = dir.join("beta.trt");
    let mut workspace = SceneWorkspace::new();
    for name in ["alpha", "beta", "gamma"] {
        workspace.insert_scene(name, empty_doc()).unwrap();
    }
    assert_eq!(
        workspace.summary(),
        WorkspaceSummary {
            scenes: 3,
            dirty_scenes: 0,
            entities: 0,
            components: 0,
            active: Some("alpha".to_owned()),
        }
    );

    workspace.apply("beta", spawn_named("b1")).unwrap();
    expect_entity(workspace.apply("beta", spawn_named("b2")).unwrap());
    workspace.apply("gamma", spawn_named("g1")).unwrap();
    workspace
        .apply(
            "gamma",
            SceneEditCommand::SetComponent {
                entity: eid(1),
                name: "tag".to_owned(),
                value: ComponentValue::Text("x".to_owned()),
            },
        )
        .unwrap();
    assert!(workspace.dirty("beta").unwrap());
    assert!(workspace.dirty("gamma").unwrap());
    assert!(!workspace.dirty("alpha").unwrap());
    assert!(workspace.is_any_dirty());
    let summary = workspace.summary();
    assert_eq!(summary.scenes, 3);
    assert_eq!(summary.dirty_scenes, 2);
    assert_eq!(summary.entities, 3);
    assert_eq!(summary.components, 4);
    assert_eq!(summary.active.as_deref(), Some("alpha"));

    workspace.save_as("beta", &path_beta).unwrap();
    assert!(!workspace.dirty("beta").unwrap());
    assert_eq!(workspace.summary().dirty_scenes, 1);
    assert!(workspace.is_any_dirty());

    workspace.undo("gamma").unwrap();
    workspace.undo("gamma").unwrap();
    assert!(!workspace.dirty("gamma").unwrap());
    assert!(!workspace.is_any_dirty());
    assert_eq!(workspace.summary().dirty_scenes, 0);
    assert_eq!(workspace.summary().entities, 2);
    assert_eq!(workspace.summary().components, 2);

    let error = workspace.dirty("nope").unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
}

#[test]
fn selection_and_prefab_capture_are_routed_by_scene() {
    let mut workspace = SceneWorkspace::new();
    workspace.insert_scene("main", empty_doc()).unwrap();
    workspace.insert_scene("other", empty_doc()).unwrap();

    let root = expect_entity(workspace.apply("main", spawn_named("root")).unwrap());
    let child = expect_entity(
        workspace
            .apply(
                "main",
                SceneEditCommand::Spawn {
                    name: Some("child".to_owned()),
                    parent: Some(root),
                    transform: Some(Transform::from_translation([1, 2, 3])),
                },
            )
            .unwrap(),
    );
    workspace
        .apply(
            "main",
            SceneEditCommand::SetComponent {
                entity: root,
                name: "tag".to_owned(),
                value: ComponentValue::Int(9),
            },
        )
        .unwrap();

    workspace.select("main", child).unwrap();
    assert_eq!(workspace.scene("main").unwrap().selection(), Some(child));
    assert_eq!(workspace.scene("other").unwrap().selection(), None);
    let error = workspace.select("main", eid(99)).unwrap_err();
    assert!(
        matches!(error, WorkspaceError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)),
        "{error}"
    );
    assert_eq!(
        workspace.scene("main").unwrap().selection(),
        Some(child),
        "a failed select keeps the old selection"
    );
    let error = workspace.select("nope", child).unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));
    let error = workspace.clear_selection("nope").unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(_)));

    let prefab = workspace.capture_prefab("main", root, "rig").unwrap();
    assert_eq!(prefab.name, "rig");
    assert_eq!(prefab.len(), 2);
    assert_eq!(
        prefab.entity(0).unwrap().component("tag"),
        Some(&ComponentValue::Int(9))
    );
    assert_eq!(prefab.entity(1).unwrap().parent(), Some(0));
    assert_eq!(
        prefab.entity(1).unwrap().component("name"),
        Some(&ComponentValue::Text("child".to_owned()))
    );
    let error = workspace
        .capture_prefab("main", eid(99), "rig")
        .unwrap_err();
    assert!(
        matches!(error, WorkspaceError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)),
        "{error}"
    );
    let error = workspace.capture_prefab("main", root, "").unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Scene(SceneError::InvalidPrefabName(_))
    ));

    // capture never edits or dirties a scene
    let before = workspace.scene("main").unwrap().scene_text();
    let captured = workspace.capture_prefab("main", root, "again").unwrap();
    assert_eq!(
        captured,
        Prefab::capture(workspace.scene("main").unwrap().scene(), root, "again").unwrap()
    );
    assert_eq!(workspace.scene("main").unwrap().scene_text(), before);

    // despawning the selected entity clears the selection and reports it
    let report = workspace
        .apply("main", SceneEditCommand::Despawn { entity: child })
        .unwrap();
    assert_eq!(report.selection_cleared, Some(child));
    assert_eq!(workspace.scene("main").unwrap().selection(), None);

    // clear_selection returns the cleared entity
    workspace.select("main", root).unwrap();
    assert_eq!(workspace.clear_selection("main").unwrap(), Some(root));
    assert_eq!(workspace.clear_selection("main").unwrap(), None);
}

#[test]
fn workspace_error_display_source_and_conversions() {
    let name = WorkspaceError::Name("Bad Name".to_owned());
    assert!(name.to_string().contains("invalid scene name"));
    assert!(name.source().is_none());

    let duplicate = WorkspaceError::Duplicate("main".to_owned());
    assert!(duplicate.to_string().contains("already exists"));
    let unknown = WorkspaceError::UnknownScene("main".to_owned());
    assert!(unknown.to_string().contains("does not exist"));
    let limit = WorkspaceError::Limit {
        limit: MAX_WORKSPACE_SCENES,
    };
    assert!(limit.to_string().contains("64"));
    let no_path = WorkspaceError::NoPath("main".to_owned());
    assert!(no_path.to_string().contains("no file path"));
    assert_eq!(WorkspaceError::NoActiveScene.to_string(), "no active scene");

    let io_error = WorkspaceError::from(SceneDocumentError::Io(io::Error::new(
        io::ErrorKind::NotFound,
        "gone",
    )));
    assert!(matches!(io_error, WorkspaceError::Io(_)));
    assert!(io_error.to_string().contains("gone"));
    assert!(io_error.source().is_some());

    let scene_error = WorkspaceError::from(SceneDocumentError::Scene(SceneError::EntityNotFound(
        eid(7),
    )));
    assert!(matches!(
        scene_error,
        WorkspaceError::Scene(SceneError::EntityNotFound(id)) if id == eid(7)
    ));
    assert!(scene_error.source().is_some());

    let document_error = WorkspaceError::from(SceneDocumentError::TransactionActive);
    assert!(matches!(
        document_error,
        WorkspaceError::Document(SceneDocumentError::TransactionActive)
    ));
    assert!(document_error.to_string().contains("transaction"));
    assert!(document_error.source().is_some());

    let direct: WorkspaceError = SceneError::Cycle(eid(3)).into();
    assert!(matches!(
        direct,
        WorkspaceError::Scene(SceneError::Cycle(id)) if id == eid(3)
    ));
    let from_io: WorkspaceError = io::Error::new(io::ErrorKind::PermissionDenied, "denied").into();
    assert!(matches!(from_io, WorkspaceError::Io(_)));
    assert!(from_io.source().is_some());
}
