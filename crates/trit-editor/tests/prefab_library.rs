//! Workspace prefab library: loading, saving and `apply_library_prefab`.

mod common;

use std::fs;

use common::{eid, scene_with, text, TempDir};
use trit_editor::{
    SceneCommandOutcome, SceneDocument, SceneDocumentError, SceneWorkspace, WorkspaceError,
};
use trit_scene::{
    ComponentRegistry, ComponentSchema, Prefab, PrefabLibrary, Scene, SceneError, Transform,
};

fn sample_prefab(name: &str) -> Prefab {
    let mut source = Scene::new();
    let root = source.spawn_named("turret").unwrap();
    let barrel = source.spawn_named("barrel").unwrap();
    let base = source.spawn_named("base").unwrap();
    source.set_parent(barrel, Some(root)).unwrap();
    source.set_parent(base, Some(root)).unwrap();
    source
        .set_transform(root, Transform::from_translation([10, 0, 0]))
        .unwrap();
    source.set_component(root, "tag", text("v1")).unwrap();
    Prefab::capture(&source, root, name).unwrap()
}

fn simple_prefab(name: &str) -> Prefab {
    let mut source = Scene::new();
    let root = source.spawn_named("crate").unwrap();
    Prefab::capture(&source, root, name).unwrap()
}

fn level_workspace() -> SceneWorkspace {
    let mut workspace = SceneWorkspace::new();
    let mut scene = scene_with(&[(Some("root"), &[])]);
    // Discard setup events so failure tests can assert that a rejected command
    // emits nothing.
    let _ = scene.drain_events().count();
    workspace
        .insert_scene("level", SceneDocument::new(scene).unwrap())
        .unwrap();
    let mut library = PrefabLibrary::new();
    library.add(sample_prefab("turret")).unwrap();
    library.add(simple_prefab("crate")).unwrap();
    *workspace.prefab_library_mut() = library;
    workspace
}

#[test]
fn workspace_prefab_library_accessors_and_file_roundtrip() {
    let dir = TempDir::new("prefab-lib");
    let path = dir.join("prefabs.lib");
    let mut workspace = SceneWorkspace::new();
    assert!(workspace.prefab_library().is_empty());
    assert_eq!(workspace.prefab_library().len(), 0);
    assert!(workspace.prefab_library().names().is_empty());

    workspace
        .prefab_library_mut()
        .add(sample_prefab("turret"))
        .unwrap();
    workspace
        .prefab_library_mut()
        .add(simple_prefab("crate"))
        .unwrap();
    assert_eq!(workspace.prefab_library().names(), vec!["crate", "turret"]);
    assert!(workspace.prefab_library().contains("turret"));
    assert!(!workspace.prefab_library().contains("missing"));

    workspace.save_prefabs(&path).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.starts_with("trit-prefab-lib 1\n"), "{saved}");
    assert_eq!(saved, workspace.prefab_library().to_text());

    let mut loaded = SceneWorkspace::new();
    loaded.load_prefabs(&path).unwrap();
    assert_eq!(loaded.prefab_library(), workspace.prefab_library());

    // loading replaces the existing library
    let other_path = dir.join("other.lib");
    let mut other_ws = SceneWorkspace::new();
    other_ws
        .prefab_library_mut()
        .add(simple_prefab("crate"))
        .unwrap();
    other_ws.save_prefabs(&other_path).unwrap();
    loaded.load_prefabs(&other_path).unwrap();
    assert_eq!(loaded.prefab_library().names(), vec!["crate"]);

    // a missing or malformed file leaves the existing library unchanged
    let error = loaded.load_prefabs(dir.join("missing.lib")).unwrap_err();
    assert!(
        matches!(error, WorkspaceError::Scene(SceneError::Io(_))),
        "{error:?}"
    );
    assert_eq!(loaded.prefab_library().names(), vec!["crate"]);
    let bad_path = dir.join("bad.lib");
    fs::write(&bad_path, "not a library\n").unwrap();
    let error = loaded.load_prefabs(&bad_path).unwrap_err();
    assert!(
        matches!(error, WorkspaceError::Scene(SceneError::Parse { .. })),
        "{error:?}"
    );
    assert_eq!(loaded.prefab_library().names(), vec!["crate"]);

    // saving into a missing directory fails without touching the library
    let error = loaded
        .save_prefabs(dir.join("no-such-dir").join("out.lib"))
        .unwrap_err();
    assert!(
        matches!(error, WorkspaceError::Scene(SceneError::Io(_))),
        "{error:?}"
    );
    assert_eq!(loaded.prefab_library().names(), vec!["crate"]);
}

#[test]
fn apply_library_prefab_instantiates_with_parent_and_override() {
    let mut workspace = level_workspace();
    let override_transform = Transform::from_translation([5, 6, 7]);
    let report = workspace
        .apply_library_prefab("level", "turret", Some(eid(1)), Some(override_transform))
        .unwrap();
    let SceneCommandOutcome::Instantiated { root, entities } = report.outcome else {
        panic!("expected instantiated outcome");
    };
    assert_eq!(root, eid(2));
    assert_eq!(entities, vec![eid(2), eid(3), eid(4)]);
    assert_eq!(report.selection_cleared, None);

    let document = workspace.scene("level").unwrap();
    assert!(document.is_dirty());
    assert_eq!(document.undo_depth(), 1);
    assert_eq!(document.undo_label(), Some("instantiate-library-prefab"));
    let scene = document.scene();
    assert_eq!(scene.parent(root), Some(eid(1)));
    assert_eq!(scene.children(eid(1)), [eid(2)]);
    assert_eq!(scene.transform(root).unwrap(), override_transform);
    assert_eq!(scene.get_component(root, "tag").unwrap(), Some(&text("v1")));
    assert_eq!(scene.children(root).len(), 2);

    // undo / redo restore the instance through the routed workspace
    workspace.undo("level").unwrap();
    assert_eq!(workspace.scene("level").unwrap().scene().len(), 1);
    assert!(!workspace.dirty("level").unwrap());
    workspace.redo("level").unwrap();
    assert_eq!(workspace.scene("level").unwrap().scene().len(), 4);

    // without parent or override the prefab root keeps its own transform
    let report = workspace
        .apply_library_prefab("level", "turret", None, None)
        .unwrap();
    let SceneCommandOutcome::Instantiated { root: second, .. } = report.outcome else {
        panic!("expected instantiated outcome");
    };
    assert_eq!(second, eid(5));
    assert_eq!(
        workspace.scene("level").unwrap().scene().parent(second),
        None
    );
    assert_eq!(
        workspace
            .scene("level")
            .unwrap()
            .scene()
            .transform(second)
            .unwrap(),
        Transform::from_translation([10, 0, 0])
    );
}

#[test]
fn apply_library_prefab_rejects_unknown_names_and_missing_parents() {
    let mut workspace = level_workspace();
    let before_text = workspace.scene("level").unwrap().scene_text();
    let error = workspace
        .apply_library_prefab("level", "missing", None, None)
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownPrefab(ref name) if name == "missing"));
    assert!(error.to_string().contains("missing"));
    assert_eq!(workspace.scene("level").unwrap().scene_text(), before_text);
    assert!(!workspace.dirty("level").unwrap());
    assert_eq!(workspace.scene("level").unwrap().undo_depth(), 0);

    let error = workspace
        .apply_library_prefab("nope", "turret", None, None)
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(name) if name == "nope"));
    assert_eq!(workspace.scene("level").unwrap().scene_text(), before_text);

    // a missing parent is rejected by the document with full rollback
    let next_before = workspace.scene("level").unwrap().scene().next_id();
    let error = workspace
        .apply_library_prefab("level", "turret", Some(eid(99)), None)
        .unwrap_err();
    assert!(
        matches!(error, WorkspaceError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)),
        "unexpected error {error:?}"
    );
    let document = workspace.scene("level").unwrap();
    assert_eq!(document.scene_text(), before_text);
    assert_eq!(document.scene().next_id(), next_before);
    assert!(document.scene().events().is_empty());
    assert_eq!(document.undo_depth(), 0);
    assert!(!document.is_dirty());
}

#[test]
fn apply_library_prefab_enforces_scene_schema() {
    let mut workspace = level_workspace();
    let mut registry = ComponentRegistry::with_builtins();
    registry
        .register(ComponentSchema::int("tag", 0, 10).unwrap())
        .unwrap();
    workspace.set_registry_for("level", registry).unwrap();
    let before_text = workspace.scene("level").unwrap().scene_text();
    let before_next = workspace.scene("level").unwrap().scene().next_id();

    // the prefab stores `tag` as text, which violates the int schema
    let error = workspace
        .apply_library_prefab("level", "turret", None, None)
        .unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Document(SceneDocumentError::Schema(_))
    ));
    let document = workspace.scene("level").unwrap();
    assert_eq!(document.scene_text(), before_text);
    assert_eq!(document.scene().next_id(), before_next);
    assert!(document.scene().events().is_empty());
    assert_eq!(document.undo_depth(), 0);
    assert!(!document.is_dirty());

    // the crate prefab has only built-in components and succeeds
    workspace
        .apply_library_prefab("level", "crate", None, None)
        .unwrap();
    assert_eq!(workspace.scene("level").unwrap().scene().len(), 2);
}

#[test]
fn prefab_library_changes_do_not_touch_scenes() {
    let mut workspace = SceneWorkspace::new();
    workspace
        .insert_scene(
            "main",
            SceneDocument::new(scene_with(&[(Some("root"), &[])])).unwrap(),
        )
        .unwrap();
    let summary_before = workspace.summary();
    workspace
        .prefab_library_mut()
        .add(sample_prefab("turret"))
        .unwrap();
    workspace
        .prefab_library_mut()
        .add(simple_prefab("crate"))
        .unwrap();
    assert_eq!(workspace.summary(), summary_before);
    assert!(!workspace.dirty("main").unwrap());
    assert_eq!(workspace.scene("main").unwrap().undo_depth(), 0);

    // replacing and removing entries only affects the library
    let previous = workspace
        .prefab_library_mut()
        .replace(simple_prefab("turret"))
        .unwrap();
    assert_eq!(previous.unwrap().len(), 3);
    assert_eq!(workspace.prefab_library().get("turret").unwrap().len(), 1);
    let removed = workspace.prefab_library_mut().remove("crate");
    assert!(removed.is_some());
    assert_eq!(workspace.prefab_library().names(), vec!["turret"]);
    assert_eq!(workspace.summary(), summary_before);

    // workspaces do not share libraries
    let other = SceneWorkspace::new();
    assert!(other.prefab_library().is_empty());

    // capture_prefab result can be added to the library and applied
    let captured = workspace.capture_prefab("main", eid(1), "single").unwrap();
    workspace.prefab_library_mut().add(captured).unwrap();
    let report = workspace
        .apply_library_prefab("main", "single", None, None)
        .unwrap();
    assert!(matches!(
        report.outcome,
        SceneCommandOutcome::Instantiated { .. }
    ));
}
