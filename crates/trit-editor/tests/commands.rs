//! New prefab and component commands: compose, capture, batch component edits and rich spawn.

use std::collections::BTreeMap;

use trit_editor::{
    SceneCommandOutcome, SceneCommandReport, SceneDocument, SceneDocumentError, SceneEditCommand,
};
use trit_scene::{
    ComponentValue, EntityId, Scene, SceneError, SceneEvent, SceneLimits, Transform, Q16_ONE,
    Q30_ONE,
};

fn eid(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero entity id")
}

fn empty_doc() -> SceneDocument {
    SceneDocument::new(Scene::new()).expect("empty scene is reloadable")
}

fn spawn(
    name: Option<&str>,
    parent: Option<EntityId>,
    transform: Option<Transform>,
) -> SceneEditCommand {
    SceneEditCommand::Spawn {
        name: name.map(str::to_owned),
        parent,
        transform,
    }
}

fn spawn_named(name: &str) -> SceneEditCommand {
    spawn(Some(name), None, None)
}

fn translation(x: i64, y: i64, z: i64) -> Transform {
    Transform::from_translation([x, y, z])
}

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

fn int(value: i64) -> ComponentValue {
    ComponentValue::Int(value)
}

fn expect_entity(report: SceneCommandReport) -> EntityId {
    match report.outcome {
        SceneCommandOutcome::Entity(id) => id,
        other => panic!("expected an entity outcome, got {other:?}"),
    }
}

/// Executes a command that must fail and asserts it left the whole document untouched.
macro_rules! assert_rejected {
    ($doc:expr, $command:expr, $pattern:pat $(if $guard:expr)?) => {{
        let before_text = $doc.scene_text();
        let before_saved = $doc.saved_text().to_owned();
        let before_undo = $doc.undo_depth();
        let before_redo = $doc.redo_depth();
        let before_events = $doc.scene().events();
        let before_next = $doc.scene().next_id();
        let before_selection = $doc.selection();
        let before_in_transaction = $doc.in_transaction();
        let error = $doc.apply($command).expect_err("command must be rejected");
        let message = error.to_string();
        assert!(matches!(error, $pattern $(if $guard)?), "unexpected error: {message}");
        assert_eq!(
            $doc.scene_text(),
            before_text,
            "rejected command changed the scene text"
        );
        assert_eq!($doc.saved_text(), before_saved);
        assert_eq!($doc.undo_depth(), before_undo);
        assert_eq!($doc.redo_depth(), before_redo);
        assert_eq!($doc.scene().events(), before_events);
        assert_eq!(
            $doc.scene().next_id(),
            before_next,
            "rejected command consumed an id"
        );
        assert_eq!($doc.selection(), before_selection);
        assert_eq!($doc.in_transaction(), before_in_transaction);
    }};
}

#[test]
fn compose_scene_copies_external_scene_under_parent_and_undoes() {
    let mut external = Scene::new();
    let turret = external.spawn_named("turret").unwrap();
    let barrel = external.spawn_named("barrel").unwrap();
    external.spawn_named("crate").unwrap();
    external.set_parent(barrel, Some(turret)).unwrap();
    external
        .set_transform(barrel, translation(5, 6, 7))
        .unwrap();
    external.set_component(turret, "tag", text("v1")).unwrap();
    let external_before = external.to_text();

    let mut doc = empty_doc();
    let anchor = expect_entity(doc.apply(spawn_named("anchor")).unwrap());
    // anchor is id 1; composed ids start at 2: turret=2, barrel=3, crate=4
    let report = doc
        .apply(SceneEditCommand::ComposeScene {
            scene: external.clone(),
            parent: Some(anchor),
        })
        .unwrap();
    assert_eq!(
        report.outcome,
        SceneCommandOutcome::Composed {
            roots: vec![eid(2), eid(4)],
            entities: vec![eid(2), eid(3), eid(4)],
        }
    );
    assert_eq!(report.selection_cleared, None);
    let scene = doc.scene();
    assert_eq!(scene.name(eid(2)), Some("turret"));
    assert_eq!(scene.name(eid(3)), Some("barrel"));
    assert_eq!(scene.name(eid(4)), Some("crate"));
    assert_eq!(scene.parent(eid(2)), Some(anchor));
    assert_eq!(scene.parent(eid(3)), Some(eid(2)));
    assert_eq!(scene.parent(eid(4)), Some(anchor));
    assert_eq!(scene.children(anchor), &[eid(2), eid(4)]);
    assert_eq!(scene.children(eid(2)), &[eid(3)]);
    assert_eq!(scene.transform(eid(3)).unwrap(), translation(5, 6, 7));
    assert_eq!(
        scene.get_component(eid(2), "tag").unwrap(),
        Some(&text("v1"))
    );
    assert_eq!(
        external.to_text(),
        external_before,
        "the source scene must not change"
    );
    let spawned = doc
        .scene()
        .events()
        .into_iter()
        .filter(|event| matches!(event, SceneEvent::Spawned { .. }))
        .count();
    assert_eq!(spawned, 4, "anchor plus the three composed entities");
    assert_eq!(doc.undo_label(), Some("compose-scene"));

    let after = doc.scene_text();
    let history = doc.undo().unwrap();
    assert_eq!(history.label, "compose-scene");
    assert_eq!(doc.scene().len(), 1);
    assert!(doc.scene().name(eid(2)).is_none());
    assert!(doc.scene().children(anchor).is_empty());
    doc.redo().unwrap();
    assert_eq!(doc.scene_text(), after);
    assert_eq!(doc.scene().children(anchor), &[eid(2), eid(4)]);
}

#[test]
fn compose_scene_rejects_missing_parent_and_empty_source_is_a_no_op() {
    let mut external = Scene::new();
    let root = external.spawn_named("root").unwrap();
    let child = external.spawn_named("child").unwrap();
    external.set_parent(child, Some(root)).unwrap();

    let mut doc = empty_doc();
    expect_entity(doc.apply(spawn_named("only")).unwrap());
    assert_rejected!(
        doc,
        SceneEditCommand::ComposeScene {
            scene: external.clone(),
            parent: Some(eid(99)),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert!(!doc.scene().contains(eid(2)));

    // without a parent the source roots stay roots
    let report = doc
        .apply(SceneEditCommand::ComposeScene {
            scene: external,
            parent: None,
        })
        .unwrap();
    assert_eq!(
        report.outcome,
        SceneCommandOutcome::Composed {
            roots: vec![eid(2)],
            entities: vec![eid(2), eid(3)],
        }
    );
    assert_eq!(doc.scene().parent(eid(2)), None);
    assert_eq!(doc.scene().parent(eid(3)), Some(eid(2)));

    // an empty source scene composes nothing: empty outcome, no history, no events
    let undo_before = doc.undo_depth();
    let text_before = doc.scene_text();
    let events_before = doc.scene().events();
    let report = doc
        .apply(SceneEditCommand::ComposeScene {
            scene: Scene::new(),
            parent: None,
        })
        .unwrap();
    assert_eq!(
        report.outcome,
        SceneCommandOutcome::Composed {
            roots: Vec::new(),
            entities: Vec::new(),
        }
    );
    assert_eq!(doc.scene_text(), text_before);
    assert_eq!(doc.undo_depth(), undo_before);
    assert_eq!(doc.scene().events(), events_before);
}

#[test]
fn compose_scene_reports_limits_without_partial_copies() {
    let mut external = Scene::new();
    external.spawn_named("a").unwrap();
    external.spawn_named("b").unwrap();

    let limits = SceneLimits {
        max_entities: 2,
        ..SceneLimits::default()
    };
    let mut doc = SceneDocument::new(Scene::with_limits(limits)).unwrap();
    expect_entity(doc.apply(spawn_named("one")).unwrap());
    assert_rejected!(
        doc,
        SceneEditCommand::ComposeScene {
            scene: external.clone(),
            parent: None,
        },
        SceneDocumentError::Scene(SceneError::LimitExceeded { what, limit })
            if what == "entities" && limit == 2
    );
    assert!(!doc.scene().contains(eid(2)));

    // one entity still fits
    let mut single = Scene::new();
    single.spawn_named("single").unwrap();
    let report = doc
        .apply(SceneEditCommand::ComposeScene {
            scene: single,
            parent: None,
        })
        .unwrap();
    assert_eq!(
        report.outcome,
        SceneCommandOutcome::Composed {
            roots: vec![eid(2)],
            entities: vec![eid(2)],
        }
    );
    assert_eq!(doc.scene().name(eid(2)), Some("single"));
}

#[test]
fn capture_prefab_command_returns_snapshot_without_history_or_dirty_changes() {
    let mut doc = empty_doc();
    let root = expect_entity(doc.apply(spawn_named("root")).unwrap());
    let child = expect_entity(
        doc.apply(SceneEditCommand::Spawn {
            name: Some("child".to_owned()),
            parent: Some(root),
            transform: Some(translation(1, 2, 3)),
        })
        .unwrap(),
    );
    doc.apply(SceneEditCommand::SetComponent {
        entity: root,
        name: "tag".to_owned(),
        value: text("v1"),
    })
    .unwrap();
    // leave a redo entry behind so we can prove capture keeps it
    doc.apply(spawn_named("temp")).unwrap();
    doc.undo().unwrap();

    let text_before = doc.scene_text();
    let saved_before = doc.saved_text().to_owned();
    let undo_before = doc.undo_depth();
    let redo_before = doc.redo_depth();
    let events_before = doc.scene().events();
    let selection_before = doc.selection();
    let dirty_before = doc.is_dirty();

    let report = doc
        .apply(SceneEditCommand::CapturePrefab {
            entity: root,
            name: "rig".to_owned(),
        })
        .unwrap();
    let SceneCommandOutcome::Prefab(prefab) = report.outcome else {
        panic!("capture must return a prefab outcome");
    };
    assert_eq!(report.selection_cleared, None);
    assert_eq!(prefab, doc.capture_prefab(root, "rig").unwrap());
    assert_eq!(prefab.name, "rig");
    assert_eq!(prefab.len(), 2);
    assert_eq!(prefab.root().component("name"), Some(&text("root")));
    assert_eq!(prefab.root().component("tag"), Some(&text("v1")));
    assert_eq!(prefab.entity(1).unwrap().parent(), Some(0));
    assert_eq!(
        prefab.entity(1).unwrap().component("name"),
        Some(&text("child"))
    );

    // capture is read-only: no text, baseline, history, redo, event or selection change
    assert_eq!(doc.scene_text(), text_before);
    assert_eq!(doc.saved_text(), saved_before);
    assert_eq!(doc.undo_depth(), undo_before);
    assert_eq!(doc.redo_depth(), redo_before);
    assert_eq!(doc.is_dirty(), dirty_before);
    assert_eq!(doc.scene().events(), events_before);
    assert_eq!(doc.selection(), selection_before);

    // invalid roots and names are rejected with scene errors and no side effects
    assert_rejected!(
        doc,
        SceneEditCommand::CapturePrefab {
            entity: eid(99),
            name: "rig".to_owned(),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_rejected!(
        doc,
        SceneEditCommand::CapturePrefab {
            entity: root,
            name: String::new(),
        },
        SceneDocumentError::Scene(SceneError::InvalidPrefabName(_))
    );
    assert_rejected!(
        doc,
        SceneEditCommand::CapturePrefab {
            entity: root,
            name: "bad\nname".to_owned(),
        },
        SceneDocumentError::Scene(SceneError::InvalidPrefabName(_))
    );
    let long_name = "x".repeat(65);
    assert_rejected!(
        doc,
        SceneEditCommand::CapturePrefab {
            entity: root,
            name: long_name,
        },
        SceneDocumentError::Scene(SceneError::InvalidPrefabName(_))
    );

    // inside a transaction a capture changes nothing and the commit records nothing
    doc.begin_transaction("capture only").unwrap();
    doc.apply(SceneEditCommand::CapturePrefab {
        entity: child,
        name: "leaf".to_owned(),
    })
    .unwrap();
    assert!(doc.in_transaction());
    assert_eq!(doc.commit_transaction().unwrap(), None);
    assert_eq!(doc.scene_text(), text_before);
    assert_eq!(doc.undo_depth(), undo_before);
    assert_eq!(doc.redo_depth(), redo_before);
}

#[test]
fn set_components_batch_is_atomic_ordered_and_undoable() {
    let mut doc = empty_doc();
    let entity = expect_entity(doc.apply(spawn_named("hero")).unwrap());
    let events_before = doc.scene().events().len();
    let undo_before = doc.undo_depth();

    let mut values = BTreeMap::new();
    values.insert("b".to_owned(), int(2));
    values.insert("a".to_owned(), text("alpha"));
    values.insert("visible".to_owned(), ComponentValue::Bool(false));
    let report = doc
        .apply(SceneEditCommand::SetComponents { entity, values })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(report.selection_cleared, None);

    let scene = doc.scene();
    assert_eq!(
        scene.get_component(entity, "a").unwrap(),
        Some(&text("alpha"))
    );
    assert_eq!(scene.get_component(entity, "b").unwrap(), Some(&int(2)));
    assert_eq!(scene.visible(entity), Ok(false));
    let new_events = doc.scene().events()[events_before..].to_vec();
    assert_eq!(
        new_events,
        vec![
            SceneEvent::ComponentSet {
                entity,
                component: "a".to_owned(),
            },
            SceneEvent::ComponentSet {
                entity,
                component: "b".to_owned(),
            },
            SceneEvent::ComponentSet {
                entity,
                component: "visible".to_owned(),
            },
        ],
        "events follow ascending component name order"
    );
    assert_eq!(doc.undo_depth(), undo_before + 1);
    assert_eq!(doc.undo_label(), Some("set-components"));

    let after = doc.scene_text();
    let history = doc.undo().unwrap();
    assert_eq!(history.label, "set-components");
    assert_eq!(doc.undo_depth(), undo_before);
    for name in ["a", "b", "visible"] {
        assert!(doc.scene().get_component(entity, name).unwrap().is_none());
    }
    assert_eq!(doc.scene().name(entity), Some("hero"));
    doc.redo().unwrap();
    assert_eq!(doc.scene_text(), after);
}

#[test]
fn set_components_rejects_bad_batches_atomically() {
    let mut doc = empty_doc();
    let entity = expect_entity(doc.apply(spawn_named("hero")).unwrap());
    let mut good = BTreeMap::new();
    good.insert("alpha".to_owned(), int(1));

    // one bad value rejects the whole batch: "alpha" is not stored
    let mut bad_value = good.clone();
    bad_value.insert("beta".to_owned(), ComponentValue::Float(f64::NAN));
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponents {
            entity,
            values: bad_value,
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentValue(_))
    );
    assert!(doc
        .scene()
        .get_component(entity, "alpha")
        .unwrap()
        .is_none());

    // an invalid name rejects the whole batch
    let mut bad_name = good.clone();
    bad_name.insert("Bad Name".to_owned(), int(2));
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponents {
            entity,
            values: bad_name,
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentName(name)) if name == "Bad Name"
    );
    assert!(doc
        .scene()
        .get_component(entity, "alpha")
        .unwrap()
        .is_none());

    // a missing entity is rejected even for an empty map
    let missing = eid(99);
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponents {
            entity: missing,
            values: BTreeMap::new(),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == missing
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponents {
            entity: missing,
            values: good.clone(),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == missing
    );

    // an empty map on a live entity is a no-op: no text, event or history change
    let text_before = doc.scene_text();
    let events_before = doc.scene().events();
    let undo_before = doc.undo_depth();
    let report = doc
        .apply(SceneEditCommand::SetComponents {
            entity,
            values: BTreeMap::new(),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.scene_text(), text_before);
    assert_eq!(doc.scene().events(), events_before);
    assert_eq!(doc.undo_depth(), undo_before);

    // a rejected batch keeps redo intact
    doc.apply(SceneEditCommand::SetComponents {
        entity,
        values: good.clone(),
    })
    .unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.redo_depth(), 1);
    let mut bad = BTreeMap::new();
    bad.insert("gamma".to_owned(), int(1));
    bad.insert("BAD".to_owned(), int(2));
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponents {
            entity,
            values: bad,
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentName(_))
    );
    assert_eq!(doc.redo_depth(), 1);
    assert!(doc
        .scene()
        .get_component(entity, "gamma")
        .unwrap()
        .is_none());

    // identical values leave the text unchanged: no undo entry, redo preserved, event emitted
    doc.redo().unwrap();
    let stable_text = doc.scene_text();
    doc.apply(spawn_named("other")).unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), stable_text);
    let undo_before = doc.undo_depth();
    let redo_before = doc.redo_depth();
    let events_before = doc.scene().events().len();
    let mut same = BTreeMap::new();
    same.insert("alpha".to_owned(), int(1));
    let report = doc
        .apply(SceneEditCommand::SetComponents {
            entity,
            values: same,
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.scene_text(), stable_text);
    assert_eq!(
        doc.undo_depth(),
        undo_before,
        "unchanged text records no undo entry"
    );
    assert_eq!(doc.redo_depth(), redo_before, "unchanged text keeps redo");
    assert_eq!(
        doc.scene().events()[events_before..].to_vec(),
        vec![SceneEvent::ComponentSet {
            entity,
            component: "alpha".to_owned(),
        }]
    );
}

#[test]
fn set_components_respects_the_component_limit_atomically() {
    let limits = SceneLimits {
        max_components_per_entity: 2,
        ..SceneLimits::default()
    };
    let mut doc = SceneDocument::new(Scene::with_limits(limits)).unwrap();
    let entity = expect_entity(doc.apply(spawn_named("hero")).unwrap());

    // "hero" already uses one of the two component slots
    let mut too_many = BTreeMap::new();
    too_many.insert("a".to_owned(), int(1));
    too_many.insert("b".to_owned(), int(2));
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponents {
            entity,
            values: too_many,
        },
        SceneDocumentError::Scene(SceneError::LimitExceeded { what, limit })
            if what == "components" && limit == 2
    );
    assert!(doc.scene().get_component(entity, "a").unwrap().is_none());

    // overwriting the existing "name" plus one new component fits exactly
    let mut fits = BTreeMap::new();
    fits.insert("a".to_owned(), int(1));
    fits.insert("name".to_owned(), text("renamed"));
    doc.apply(SceneEditCommand::SetComponents {
        entity,
        values: fits,
    })
    .unwrap();
    assert_eq!(doc.scene().name(entity), Some("renamed"));
    assert_eq!(
        doc.scene().get_component(entity, "a").unwrap(),
        Some(&int(1))
    );
    assert_eq!(doc.scene().entity(entity).unwrap().components().len(), 2);
}

#[test]
fn remove_components_batch_is_strict_ordered_and_undoable() {
    let mut doc = empty_doc();
    let entity = expect_entity(doc.apply(spawn_named("hero")).unwrap());
    let mut values = BTreeMap::new();
    values.insert("a".to_owned(), int(1));
    values.insert("b".to_owned(), int(2));
    values.insert("c".to_owned(), int(3));
    doc.apply(SceneEditCommand::SetComponents { entity, values })
        .unwrap();

    let events_before = doc.scene().events().len();
    let undo_before = doc.undo_depth();
    let text_before = doc.scene_text();
    let report = doc
        .apply(SceneEditCommand::RemoveComponents {
            entity,
            names: vec!["c".to_owned(), "name".to_owned(), "a".to_owned()],
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    let new_events = doc.scene().events()[events_before..].to_vec();
    assert_eq!(
        new_events,
        vec![
            SceneEvent::ComponentRemoved {
                entity,
                component: "c".to_owned(),
            },
            SceneEvent::ComponentRemoved {
                entity,
                component: "name".to_owned(),
            },
            SceneEvent::ComponentRemoved {
                entity,
                component: "a".to_owned(),
            },
        ],
        "removals follow the list order, not name order"
    );
    for name in ["a", "c", "name"] {
        assert!(doc.scene().get_component(entity, name).unwrap().is_none());
    }
    assert_eq!(
        doc.scene().get_component(entity, "b").unwrap(),
        Some(&int(2))
    );
    assert_eq!(doc.undo_depth(), undo_before + 1);
    assert_eq!(doc.undo_label(), Some("remove-components"));

    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), text_before);
    assert_eq!(
        doc.scene().get_component(entity, "a").unwrap(),
        Some(&int(1))
    );
    doc.redo().unwrap();
    assert!(doc.scene().get_component(entity, "a").unwrap().is_none());
    assert_eq!(
        doc.scene().get_component(entity, "b").unwrap(),
        Some(&int(2))
    );
}

#[test]
fn remove_components_rejects_missing_duplicate_and_invalid_names_atomically() {
    let mut doc = empty_doc();
    let entity = expect_entity(doc.apply(spawn_named("hero")).unwrap());
    let mut values = BTreeMap::new();
    values.insert("a".to_owned(), int(1));
    values.insert("b".to_owned(), int(2));
    doc.apply(SceneEditCommand::SetComponents { entity, values })
        .unwrap();

    // a missing component rejects the whole batch: "a" stays even though it was listed first
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponents {
            entity,
            names: vec!["a".to_owned(), "missing".to_owned()],
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentValue(message))
            if message.contains("missing")
    );
    assert_eq!(
        doc.scene().get_component(entity, "a").unwrap(),
        Some(&int(1))
    );
    assert_eq!(
        doc.scene().get_component(entity, "b").unwrap(),
        Some(&int(2))
    );

    // duplicates are rejected before anything is removed
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponents {
            entity,
            names: vec!["a".to_owned(), "a".to_owned()],
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentValue(message))
            if message.contains("more than once")
    );
    assert_eq!(
        doc.scene().get_component(entity, "a").unwrap(),
        Some(&int(1))
    );

    // an invalid name rejects the batch
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponents {
            entity,
            names: vec!["a".to_owned(), "BAD".to_owned()],
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentName(name)) if name == "BAD"
    );
    assert_eq!(
        doc.scene().get_component(entity, "a").unwrap(),
        Some(&int(1))
    );

    // a missing entity is rejected even for an empty list
    let missing = eid(99);
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponents {
            entity: missing,
            names: Vec::new(),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == missing
    );
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponents {
            entity: missing,
            names: vec!["a".to_owned()],
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == missing
    );

    // an empty list on a live entity is a no-op
    let text_before = doc.scene_text();
    let events_before = doc.scene().events();
    let undo_before = doc.undo_depth();
    let report = doc
        .apply(SceneEditCommand::RemoveComponents {
            entity,
            names: Vec::new(),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.scene_text(), text_before);
    assert_eq!(doc.scene().events(), events_before);
    assert_eq!(doc.undo_depth(), undo_before);

    // a rejected removal keeps redo intact
    doc.apply(SceneEditCommand::RemoveComponents {
        entity,
        names: vec!["a".to_owned()],
    })
    .unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.redo_depth(), 1);
    let error = doc
        .apply(SceneEditCommand::RemoveComponents {
            entity,
            names: vec!["a".to_owned(), "nope".to_owned()],
        })
        .unwrap_err();
    assert!(matches!(
        error,
        SceneDocumentError::Scene(SceneError::InvalidComponentValue(_))
    ));
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(
        doc.scene().get_component(entity, "a").unwrap(),
        Some(&int(1))
    );
}

#[test]
fn spawn_rich_creates_entity_with_components_and_undoes() {
    let mut doc = empty_doc();
    let root = expect_entity(doc.apply(spawn_named("root")).unwrap());
    let mut components = BTreeMap::new();
    components.insert("health".to_owned(), int(10));
    components.insert("tag".to_owned(), text("hero"));
    components.insert("name".to_owned(), text("override"));

    let transform = translation(4, 5, 6);
    let report = doc
        .apply(SceneEditCommand::SpawnRich {
            name: Some("hero".to_owned()),
            parent: Some(root),
            transform: Some(transform),
            components,
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Entity(eid(2)));
    assert_eq!(report.selection_cleared, None);

    let scene = doc.scene();
    assert_eq!(
        scene.name(eid(2)),
        Some("override"),
        "components are applied last and override the name argument"
    );
    assert_eq!(scene.parent(eid(2)), Some(root));
    assert_eq!(scene.children(root), &[eid(2)]);
    assert_eq!(scene.transform(eid(2)).unwrap(), transform);
    assert_eq!(
        scene.get_component(eid(2), "health").unwrap(),
        Some(&int(10))
    );
    assert_eq!(
        scene.get_component(eid(2), "tag").unwrap(),
        Some(&text("hero"))
    );
    assert_eq!(doc.undo_label(), Some("spawn-rich"));

    let after = doc.scene_text();
    doc.undo().unwrap();
    assert!(doc.scene().name(eid(2)).is_none());
    assert!(doc.scene().children(root).is_empty());
    doc.redo().unwrap();
    assert_eq!(doc.scene_text(), after);
    assert_eq!(doc.scene().name(eid(2)), Some("override"));
    assert_eq!(
        doc.scene().get_component(eid(2), "health").unwrap(),
        Some(&int(10))
    );
}

#[test]
fn spawn_rich_failures_roll_back_the_spawn_completely() {
    let mut doc = empty_doc();
    let root = expect_entity(doc.apply(spawn_named("root")).unwrap());

    // missing parent: the fresh id is rolled back and nothing survives
    assert_rejected!(
        doc,
        SceneEditCommand::SpawnRich {
            name: Some("hero".to_owned()),
            parent: Some(eid(99)),
            transform: None,
            components: BTreeMap::new(),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );

    // a bad component after a valid one rolls back the valid one too
    let mut components = BTreeMap::new();
    components.insert("alpha".to_owned(), int(1));
    components.insert("beta".to_owned(), ComponentValue::Float(f64::INFINITY));
    assert_rejected!(
        doc,
        SceneEditCommand::SpawnRich {
            name: Some("hero".to_owned()),
            parent: Some(root),
            transform: None,
            components,
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentValue(_))
    );

    // invalid component name
    let mut bad_name = BTreeMap::new();
    bad_name.insert("Bad Name".to_owned(), int(1));
    assert_rejected!(
        doc,
        SceneEditCommand::SpawnRich {
            name: None,
            parent: None,
            transform: None,
            components: bad_name,
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentName(_))
    );

    // invalid transform (zero scale)
    let zero_scale = Transform::from_trs([0, 0, 0], [0, 0, 0, Q30_ONE], [0, Q16_ONE, Q16_ONE]);
    assert_rejected!(
        doc,
        SceneEditCommand::SpawnRich {
            name: None,
            parent: None,
            transform: Some(zero_scale),
            components: BTreeMap::new(),
        },
        SceneDocumentError::Scene(SceneError::InvalidTransform(_))
    );

    // the failed spawns consumed no ids: the next spawn still gets id 2
    let undo_before = doc.undo_depth();
    let report = doc
        .apply(SceneEditCommand::SpawnRich {
            name: Some("ok".to_owned()),
            parent: Some(root),
            transform: None,
            components: BTreeMap::new(),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Entity(eid(2)));
    assert_eq!(doc.scene().name(eid(2)), Some("ok"));
    assert_eq!(doc.undo_depth(), undo_before + 1);
    let events = doc.scene().events();
    assert!(events.contains(&SceneEvent::Spawned { entity: eid(2) }));
    assert_eq!(
        events.last(),
        Some(&SceneEvent::Reparented {
            entity: eid(2),
            old_parent: None,
            new_parent: Some(root),
        })
    );
}

#[test]
fn compose_and_batch_commands_participate_in_transactions() {
    let mut doc = empty_doc();
    let root = expect_entity(doc.apply(spawn_named("root")).unwrap());
    let baseline_text = doc.scene_text();
    let baseline_undo = doc.undo_depth();

    let mut external = Scene::new();
    external.spawn_named("ext").unwrap();
    doc.begin_transaction("bulk").unwrap();
    let report = doc
        .apply(SceneEditCommand::ComposeScene {
            scene: external.clone(),
            parent: Some(root),
        })
        .unwrap();
    assert_eq!(
        report.outcome,
        SceneCommandOutcome::Composed {
            roots: vec![eid(2)],
            entities: vec![eid(2)],
        }
    );
    let mut values = BTreeMap::new();
    values.insert("a".to_owned(), int(1));
    doc.apply(SceneEditCommand::SetComponents {
        entity: root,
        values,
    })
    .unwrap();

    // a failed command inside the transaction changes nothing and leaves it open
    let mut bad = BTreeMap::new();
    bad.insert("BAD".to_owned(), int(1));
    let error = doc
        .apply(SceneEditCommand::SetComponents {
            entity: root,
            values: bad,
        })
        .unwrap_err();
    assert!(matches!(
        error,
        SceneDocumentError::Scene(SceneError::InvalidComponentName(_))
    ));
    assert!(doc.in_transaction());
    assert_eq!(doc.scene().get_component(root, "a").unwrap(), Some(&int(1)));
    assert_eq!(doc.scene().name(eid(2)), Some("ext"));

    // rollback restores the starting text exactly
    doc.rollback_transaction().unwrap();
    assert_eq!(doc.scene_text(), baseline_text);
    assert!(doc.scene().name(eid(2)).is_none());
    assert!(doc.scene().get_component(root, "a").unwrap().is_none());
    assert_eq!(doc.undo_depth(), baseline_undo);

    // commit groups compose and batch edits into one undo entry
    doc.begin_transaction("compose batch").unwrap();
    doc.apply(SceneEditCommand::ComposeScene {
        scene: external,
        parent: Some(root),
    })
    .unwrap();
    let mut values = BTreeMap::new();
    values.insert("a".to_owned(), int(1));
    doc.apply(SceneEditCommand::SetComponents {
        entity: root,
        values,
    })
    .unwrap();
    assert_eq!(
        doc.commit_transaction().unwrap().as_deref(),
        Some("compose batch")
    );
    let committed = doc.scene_text();
    assert_eq!(doc.undo_depth(), baseline_undo + 1);
    let history = doc.undo().unwrap();
    assert_eq!(history.label, "compose batch");
    assert_eq!(doc.scene_text(), baseline_text);
    doc.redo().unwrap();
    assert_eq!(doc.scene_text(), committed);
    assert_eq!(doc.scene().name(eid(2)), Some("ext"));
}

#[test]
fn new_command_labels_are_stable() {
    assert_eq!(
        SceneEditCommand::SpawnRich {
            name: None,
            parent: None,
            transform: None,
            components: BTreeMap::new(),
        }
        .label(),
        "spawn-rich"
    );
    assert_eq!(
        SceneEditCommand::SetComponents {
            entity: eid(1),
            values: BTreeMap::new(),
        }
        .label(),
        "set-components"
    );
    assert_eq!(
        SceneEditCommand::RemoveComponents {
            entity: eid(1),
            names: Vec::new(),
        }
        .label(),
        "remove-components"
    );
    assert_eq!(
        SceneEditCommand::ComposeScene {
            scene: Scene::new(),
            parent: None,
        }
        .label(),
        "compose-scene"
    );
    assert_eq!(
        SceneEditCommand::CapturePrefab {
            entity: eid(1),
            name: "p".to_owned(),
        }
        .label(),
        "capture-prefab"
    );
    // existing labels are unchanged
    assert_eq!(
        SceneEditCommand::Despawn { entity: eid(1) }.label(),
        "despawn"
    );
    assert_eq!(
        SceneEditCommand::SetComponent {
            entity: eid(1),
            name: "a".to_owned(),
            value: int(1),
        }
        .label(),
        "set-component"
    );
}
