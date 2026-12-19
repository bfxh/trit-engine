//! Component schema enforcement in SceneDocument and SceneWorkspace.

mod common;

use std::error::Error as _;
use std::fs;

use common::{eid, int, scene_with, text, TempDir};
use trit_editor::{
    SceneCommandOutcome, SceneDocument, SceneDocumentError, SceneEditCommand, SceneWorkspace,
    SchemaPolicy, WorkspaceError,
};
use trit_scene::{ComponentRegistry, ComponentSchema, ComponentValue, Scene, SchemaError};

fn registry() -> ComponentRegistry {
    let mut registry = ComponentRegistry::with_builtins();
    registry
        .register(ComponentSchema::int("speed", 0, 10).unwrap())
        .unwrap();
    registry
        .register(ComponentSchema::text("label", 8).unwrap())
        .unwrap();
    registry
}

fn spawn_named(name: &str) -> SceneEditCommand {
    SceneEditCommand::Spawn {
        name: Some(name.to_owned()),
        parent: None,
        transform: None,
    }
}

fn set_component(
    entity: trit_scene::EntityId,
    name: &str,
    value: ComponentValue,
) -> SceneEditCommand {
    SceneEditCommand::SetComponent {
        entity,
        name: name.to_owned(),
        value,
    }
}

/// Asserts that applying `command` fails with a schema error and leaves every
/// observable document state untouched.
fn assert_schema_rejected(doc: &mut SceneDocument, command: SceneEditCommand) {
    let before_text = doc.scene_text();
    let before_saved = doc.saved_text().to_owned();
    let before_dirty = doc.is_dirty();
    let before_undo = doc.undo_depth();
    let before_redo = doc.redo_depth();
    let before_events = doc.scene().events();
    let before_next = doc.scene().next_id();
    let before_selection = doc.selection();
    let before_tx = doc.in_transaction();
    let error = doc.apply(command).expect_err("command must be rejected");
    assert!(
        matches!(error, SceneDocumentError::Schema(_)),
        "expected schema error, got {error:?}"
    );
    assert_eq!(doc.scene_text(), before_text);
    assert_eq!(doc.saved_text(), before_saved);
    assert_eq!(doc.is_dirty(), before_dirty);
    assert_eq!(doc.undo_depth(), before_undo);
    assert_eq!(doc.redo_depth(), before_redo);
    assert_eq!(doc.scene().events(), before_events);
    assert_eq!(doc.scene().next_id(), before_next);
    assert_eq!(doc.selection(), before_selection);
    assert_eq!(doc.in_transaction(), before_tx);
}

#[test]
fn new_with_registry_validates_initial_scene_and_policies() {
    let mut scene = scene_with(&[(
        Some("root"),
        &[("speed", int(5)), ("custom", text("anything"))],
    )]);
    let doc = SceneDocument::new_with_registry(scene.clone(), registry()).unwrap();
    assert!(doc.registry().is_some());
    assert_eq!(doc.schema_policy(), SchemaPolicy::allow_unknown());
    assert!(doc.schema_policy().allow_unknown);
    assert!(!doc.is_dirty());

    // unknown components are rejected only under the strict policy
    let error =
        SceneDocument::new_with_registry_policy(scene.clone(), registry(), SchemaPolicy::strict())
            .unwrap_err();
    match error {
        SceneDocumentError::Schema(SchemaError::Unregistered {
            component,
            entity: Some(entity),
        }) => {
            assert_eq!(component, "custom");
            assert_eq!(entity, eid(1));
        }
        other => panic!("unexpected error {other:?}"),
    }

    // registered component out of range is rejected under both policies
    let bad = scene_with(&[(Some("root"), &[("speed", int(11))])]);
    let error = SceneDocument::new_with_registry(bad.clone(), registry()).unwrap_err();
    match error {
        SceneDocumentError::Schema(SchemaError::InvalidValue {
            entity: Some(entity),
            component,
            ..
        }) => {
            assert_eq!(component, "speed");
            assert_eq!(entity, eid(1));
        }
        other => panic!("unexpected error {other:?}"),
    }
    assert!(
        SceneDocument::new_with_registry_policy(bad, registry(), SchemaPolicy::strict()).is_err()
    );

    // built-in schemas check the built-in components' types
    scene
        .set_component(eid(1), "transform", text("not a transform"))
        .unwrap();
    let error = SceneDocument::new_with_registry(scene.clone(), registry()).unwrap_err();
    assert!(matches!(
        error,
        SceneDocumentError::Schema(SchemaError::InvalidValue {
            component,
            entity: Some(entity),
            ..
        }) if component == "transform" && entity == eid(1)
    ));

    // a strict-valid scene is accepted
    let clean = scene_with(&[(Some("root"), &[("speed", int(10)), ("label", text("ok"))])]);
    let strict =
        SceneDocument::new_with_registry_policy(clean, registry(), SchemaPolicy::strict()).unwrap();
    assert_eq!(strict.schema_policy(), SchemaPolicy::strict());
}

#[test]
fn apply_rejects_schema_violation_atomically() {
    let scene = scene_with(&[(Some("root"), &[("speed", int(5))])]);
    let mut doc = SceneDocument::new_with_registry(scene, registry()).unwrap();
    doc.select(eid(1)).unwrap();

    assert_schema_rejected(&mut doc, set_component(eid(1), "speed", int(11)));
    assert_schema_rejected(&mut doc, set_component(eid(1), "speed", int(-1)));
    assert_schema_rejected(
        &mut doc,
        set_component(eid(1), "label", text("too long text")),
    );
    assert_schema_rejected(&mut doc, set_component(eid(1), "speed", text("fast")));

    // boundary values succeed and record history
    doc.apply(set_component(eid(1), "speed", int(10))).unwrap();
    assert!(doc.is_dirty());
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.selection(), Some(eid(1)));

    // inside a transaction a schema failure leaves the transaction open and
    // changes nothing
    doc.begin_transaction("tx").unwrap();
    let before = doc.scene_text();
    let error = doc
        .apply(set_component(eid(1), "speed", int(99)))
        .unwrap_err();
    assert!(matches!(error, SceneDocumentError::Schema(_)));
    assert!(doc.in_transaction());
    assert_eq!(doc.scene_text(), before);
    doc.apply(set_component(eid(1), "speed", int(0))).unwrap();
    assert_eq!(doc.commit_transaction().unwrap().as_deref(), Some("tx"));
    assert_eq!(doc.undo_depth(), 2);
}

#[test]
fn apply_accepts_valid_and_unknown_paths_by_policy() {
    let mut doc = SceneDocument::new_with_registry(Scene::new(), registry()).unwrap();
    let report = doc.apply(spawn_named("root")).unwrap();
    let SceneCommandOutcome::Entity(root) = report.outcome else {
        panic!("spawn returns an entity");
    };
    assert_eq!(root, eid(1));
    // default policy allows unknown components
    doc.apply(set_component(root, "custom", text("x"))).unwrap();
    assert!(doc.scene().entity(root).unwrap().has_component("custom"));

    // strict policy rejects unknown components but accepts registered ones
    let mut strict =
        SceneDocument::new_with_registry_policy(Scene::new(), registry(), SchemaPolicy::strict())
            .unwrap();
    let root = match strict.apply(spawn_named("root")).unwrap().outcome {
        SceneCommandOutcome::Entity(id) => id,
        other => panic!("unexpected outcome {other:?}"),
    };
    assert_schema_rejected(&mut strict, set_component(root, "custom", text("x")));
    strict.apply(set_component(root, "speed", int(5))).unwrap();
    strict
        .apply(set_component(root, "label", text("ok")))
        .unwrap();
    assert_eq!(strict.undo_depth(), 3);

    // a registry without built-ins rejects `name` under strict policy
    let mut only_speed = ComponentRegistry::new();
    only_speed
        .register(ComponentSchema::int("speed", 0, 10).unwrap())
        .unwrap();
    let mut doc =
        SceneDocument::new_with_registry_policy(Scene::new(), only_speed, SchemaPolicy::strict())
            .unwrap();
    let error = doc.apply(spawn_named("root")).unwrap_err();
    assert!(matches!(
        error,
        SceneDocumentError::Schema(SchemaError::Unregistered {
            component,
            entity: Some(entity),
        }) if component == "name" && entity == eid(1)
    ));
    // rejected spawn consumed no id, text, event or history
    assert!(doc.scene().is_empty());
    assert_eq!(doc.scene().next_id(), 1);
    assert_eq!(doc.undo_depth(), 0);
    assert!(!doc.is_dirty());
    assert!(doc.scene().events().is_empty());
}

#[test]
fn open_with_registry_validates_files() {
    let dir = TempDir::new("schema-open");
    let good = dir.join("good.scene");
    let bad_value = dir.join("bad-value.scene");
    let unknown = dir.join("unknown.scene");
    let good_scene = scene_with(&[(Some("root"), &[("speed", int(5))])]);
    fs::write(&good, good_scene.to_text()).unwrap();
    fs::write(
        &bad_value,
        scene_with(&[(Some("root"), &[("speed", int(42))])]).to_text(),
    )
    .unwrap();
    fs::write(
        &unknown,
        scene_with(&[(Some("root"), &[("custom", text("x"))])]).to_text(),
    )
    .unwrap();

    let doc = SceneDocument::open_with_registry(&good, registry()).unwrap();
    assert_eq!(doc.scene_text(), good_scene.to_text());
    assert_eq!(doc.saved_text(), good_scene.to_text());
    assert!(doc.registry().is_some());

    let strict_doc =
        SceneDocument::open_with_registry_policy(&good, registry(), SchemaPolicy::strict())
            .unwrap();
    assert_eq!(strict_doc.scene_text(), good_scene.to_text());

    // The default policy validates known schemas and allows unknown components.
    let error = SceneDocument::open_with_registry(&bad_value, registry()).unwrap_err();
    assert!(
        matches!(error, SceneDocumentError::Schema(_)),
        "{bad_value:?}"
    );
    let doc = SceneDocument::open_with_registry(&unknown, registry()).unwrap();
    assert_eq!(
        doc.scene_text(),
        scene_with(&[(Some("root"), &[("custom", text("x"))])]).to_text()
    );
    let error =
        SceneDocument::open_with_registry_policy(&unknown, registry(), SchemaPolicy::strict())
            .unwrap_err();
    assert!(matches!(
        error,
        SceneDocumentError::Schema(SchemaError::Unregistered { .. })
    ));
    let missing = dir.join("missing.scene");
    assert!(matches!(
        SceneDocument::open_with_registry(&missing, registry()).unwrap_err(),
        SceneDocumentError::Io(_)
    ));
}

#[test]
fn set_registry_with_registry_policy_and_clear() {
    // set_registry on a document whose scene violates the registry fails and
    // keeps the previous registry
    let bad = scene_with(&[(Some("root"), &[("speed", int(50))])]);
    let mut doc = SceneDocument::new(bad).unwrap();
    let error = doc.set_registry(registry()).unwrap_err();
    assert!(matches!(error, SceneDocumentError::Schema(_)));
    assert!(doc.registry().is_none());

    // with_registry builder
    let ok_scene = scene_with(&[(Some("root"), &[("speed", int(5)), ("custom", text("x"))])]);
    let mut doc = SceneDocument::new(ok_scene.clone())
        .unwrap()
        .with_registry(registry())
        .unwrap();
    assert!(doc.registry().is_some());
    let err = SceneDocument::new(scene_with(&[(Some("r"), &[("speed", int(77))])]))
        .unwrap()
        .with_registry(registry())
        .unwrap_err();
    assert!(matches!(err, SceneDocumentError::Schema(_)));

    // strict policy change validates the current scene and fails atomically
    let error = doc.set_schema_policy(SchemaPolicy::strict()).unwrap_err();
    assert!(matches!(
        error,
        SceneDocumentError::Schema(SchemaError::Unregistered { .. })
    ));
    assert_eq!(doc.schema_policy(), SchemaPolicy::allow_unknown());
    doc.apply(SceneEditCommand::RemoveComponent {
        entity: eid(1),
        name: "custom".to_owned(),
    })
    .unwrap();
    doc.set_schema_policy(SchemaPolicy::strict()).unwrap();
    assert_eq!(doc.schema_policy(), SchemaPolicy::strict());
    let before = doc.scene_text();
    let error = doc
        .apply(set_component(eid(1), "custom", int(1)))
        .unwrap_err();
    assert!(matches!(error, SceneDocumentError::Schema(_)));
    assert_eq!(doc.scene_text(), before);

    // replacing the registry validates first and keeps the old registry on error
    let mut narrow = ComponentRegistry::with_builtins();
    narrow
        .register(ComponentSchema::int("speed", 0, 3).unwrap())
        .unwrap();
    let error = doc.set_registry(narrow).unwrap_err();
    assert!(matches!(error, SceneDocumentError::Schema(_)));
    assert!(doc.registry().unwrap().contains("label"));

    // clearing the registry disables schema validation
    let removed = doc.clear_registry();
    assert!(removed.is_some());
    assert!(doc.registry().is_none());
    doc.apply(set_component(eid(1), "custom", int(999)))
        .unwrap();
}

#[test]
fn undo_and_redo_revalidate_restored_scenes() {
    // undo: an old state that violates the current strict policy is put back
    let mut doc = SceneDocument::new_with_registry(Scene::new(), registry()).unwrap();
    doc.apply(spawn_named("root")).unwrap();
    doc.apply(set_component(eid(1), "custom", text("x")))
        .unwrap();
    doc.apply(SceneEditCommand::RemoveComponent {
        entity: eid(1),
        name: "custom".to_owned(),
    })
    .unwrap();
    assert_eq!(doc.undo_depth(), 3);
    doc.set_schema_policy(SchemaPolicy::strict()).unwrap();
    let before_text = doc.scene_text();
    let before_dirty = doc.is_dirty();
    let before_selection = doc.selection();
    let error = doc.undo().unwrap_err();
    assert!(matches!(
        error,
        SceneDocumentError::Schema(SchemaError::Unregistered { .. })
    ));
    assert_eq!(doc.scene_text(), before_text);
    assert_eq!(doc.is_dirty(), before_dirty);
    assert_eq!(doc.undo_depth(), 3, "the offending entry is put back");
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.selection(), before_selection);
    doc.set_schema_policy(SchemaPolicy::allow_unknown())
        .unwrap();
    doc.undo().unwrap();
    assert!(doc.scene().entity(eid(1)).unwrap().has_component("custom"));

    // redo: an undone state that violates the current strict policy is put back
    let mut doc = SceneDocument::new_with_registry(Scene::new(), registry()).unwrap();
    doc.apply(spawn_named("root")).unwrap();
    doc.apply(set_component(eid(1), "custom", text("x")))
        .unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.redo_depth(), 1);
    doc.set_schema_policy(SchemaPolicy::strict()).unwrap();
    let before_text = doc.scene_text();
    let error = doc.redo().unwrap_err();
    assert!(matches!(
        error,
        SceneDocumentError::Schema(SchemaError::Unregistered { .. })
    ));
    assert_eq!(doc.scene_text(), before_text);
    assert_eq!(doc.redo_depth(), 1, "the offending entry is put back");
    assert_eq!(doc.undo_depth(), 1);
    doc.set_schema_policy(SchemaPolicy::allow_unknown())
        .unwrap();
    doc.redo().unwrap();
    assert!(doc.scene().entity(eid(1)).unwrap().has_component("custom"));

    // rollback with registry restores the validated start scene
    let scene = scene_with(&[(Some("root"), &[("speed", int(5))])]);
    let mut doc = SceneDocument::new_with_registry(scene, registry()).unwrap();
    doc.begin_transaction("tx").unwrap();
    doc.apply(set_component(eid(1), "speed", int(4))).unwrap();
    doc.rollback_transaction().unwrap();
    assert_eq!(
        doc.scene().get_component(eid(1), "speed").unwrap(),
        Some(&int(5))
    );
    assert!(!doc.in_transaction());
    assert_eq!(doc.undo_depth(), 0);
}

#[test]
fn workspace_routing_and_registry_helpers() {
    let bad_scene = scene_with(&[(Some("root"), &[("speed", int(50))])]);
    let mut workspace = SceneWorkspace::new();
    workspace
        .insert_scene("main", SceneDocument::new(bad_scene).unwrap())
        .unwrap();

    // set_registry_for fails atomically and keeps no registry
    let error = workspace.set_registry_for("main", registry()).unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Document(SceneDocumentError::Schema(_))
    ));
    assert!(workspace.scene("main").unwrap().registry().is_none());
    let error = workspace
        .set_registry_for("missing", registry())
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::UnknownScene(name) if name == "missing"));

    // routed apply enforces the registry of the target scene
    let mut workspace = SceneWorkspace::new();
    let scene = scene_with(&[(Some("root"), &[("speed", int(5))])]);
    workspace
        .insert_scene("main", SceneDocument::new(scene).unwrap())
        .unwrap();
    workspace.set_registry_for("main", registry()).unwrap();
    let before_text = workspace.scene("main").unwrap().scene_text();
    let error = workspace
        .apply("main", set_component(eid(1), "speed", int(20)))
        .unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Document(SceneDocumentError::Schema(_))
    ));
    assert_eq!(workspace.scene("main").unwrap().scene_text(), before_text);
    assert!(!workspace.dirty("main").unwrap());
    assert_eq!(workspace.scene("main").unwrap().undo_depth(), 0);
    workspace
        .apply("main", set_component(eid(1), "speed", int(7)))
        .unwrap();
    assert_eq!(workspace.scene("main").unwrap().undo_depth(), 1);

    // open_scene_with_registry validates before inserting
    let dir = TempDir::new("schema-ws-open");
    let good = dir.join("good.scene");
    let bad = dir.join("bad.scene");
    fs::write(
        &good,
        scene_with(&[(Some("r"), &[("speed", int(1))])]).to_text(),
    )
    .unwrap();
    fs::write(
        &bad,
        scene_with(&[(Some("r"), &[("speed", int(100))])]).to_text(),
    )
    .unwrap();
    let mut workspace = SceneWorkspace::new();
    let error = workspace
        .open_scene_with_registry("bad", &bad, registry())
        .unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Document(SceneDocumentError::Schema(_))
    ));
    assert!(!workspace.contains("bad"));
    workspace
        .open_scene_with_registry("good", &good, registry())
        .unwrap();
    assert!(workspace.scene("good").unwrap().registry().is_some());
}

#[test]
fn schema_error_display_source_and_policy_helpers() {
    let error = SceneDocumentError::from(SchemaError::Unregistered {
        component: "speed".to_owned(),
        entity: Some(eid(1)),
    });
    assert!(matches!(error, SceneDocumentError::Schema(_)));
    assert!(error.to_string().contains("component schema"));
    assert!(error.to_string().contains("speed"));
    assert!(error.source().is_some());

    let allow = SchemaPolicy::default();
    assert_eq!(allow, SchemaPolicy::allow_unknown());
    assert!(allow.allow_unknown);
    assert!(!SchemaPolicy::strict().allow_unknown);
    assert_ne!(SchemaPolicy::allow_unknown(), SchemaPolicy::strict());
}
