//! Generic scene document core: commands, history, transactions, selection and atomic files.
//!
//! Every check reads the document's scene text, entities, events and ids directly; no
//! test ticks a world or touches the legacy `EditorDocument` path.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_editor::{
    SceneCommandOutcome, SceneCommandReport, SceneDocument, SceneDocumentError, SceneEditCommand,
};
use trit_scene::{
    ComponentValue, EntityId, Prefab, PrefabEntity, Scene, SceneError, SceneEvent, SceneLimits,
    Transform, MAX_STRING_BYTES, Q16_ONE, Q30_ONE,
};

/// A unique directory per test under the system temp dir; removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "trit-editor-scene-{tag}-{}-{serial}",
            std::process::id()
        ));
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

const S45: i32 = 759_250_125;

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

fn spawn_plain() -> SceneEditCommand {
    spawn(None, None, None)
}

fn spawn_named(name: &str) -> SceneEditCommand {
    spawn(Some(name), None, None)
}

fn translation(x: i64, y: i64, z: i64) -> Transform {
    Transform::from_translation([x, y, z])
}

fn sample_transform() -> Transform {
    translation(10, -20, 30)
        .with_rotation_q30([0, 0, S45, S45])
        .with_scale_q16([Q16_ONE, 2 * Q16_ONE, Q16_ONE])
}

fn zero_rotation() -> Transform {
    Transform::from_trs([0, 0, 0], [0, 0, 0, 0], [Q16_ONE; 3])
}

fn zero_scale() -> Transform {
    Transform::from_trs([1, 2, 3], [0, 0, 0, Q30_ONE], [0, Q16_ONE, Q16_ONE])
}

fn expect_entity(report: SceneCommandReport) -> EntityId {
    match report.outcome {
        SceneCommandOutcome::Entity(id) => id,
        other => panic!("expected an entity outcome, got {other:?}"),
    }
}

fn expect_instantiated(report: SceneCommandReport) -> (EntityId, Vec<EntityId>) {
    match report.outcome {
        SceneCommandOutcome::Instantiated { root, entities } => (root, entities),
        other => panic!("expected an instantiated outcome, got {other:?}"),
    }
}

fn sample_prefab() -> Prefab {
    let mut source = Scene::new();
    let root = source.spawn_named("turret").unwrap();
    let barrel = source.spawn_named("barrel").unwrap();
    let base = source.spawn_named("base").unwrap();
    source.set_parent(barrel, Some(root)).unwrap();
    source.set_parent(base, Some(root)).unwrap();
    source.set_transform(root, translation(10, 0, 0)).unwrap();
    source.set_transform(barrel, translation(1, 2, 3)).unwrap();
    source
        .set_component(root, "tag", ComponentValue::Text("v1".to_owned()))
        .unwrap();
    Prefab::capture(&source, root, "turret").unwrap()
}

/// Executes a command that must fail and asserts it left text, baseline, history,
/// events, id counter, selection and transaction state untouched.
macro_rules! assert_rejected {
    ($doc:expr, $command:expr, $pattern:pat $(if $guard:expr)?) => {{
        let before_text = $doc.scene_text();
        let before_saved = $doc.saved_text().to_owned();
        let before_undo = $doc.undo_depth();
        let before_redo = $doc.redo_depth();
        let before_events = $doc.scene().events();
        let before_queued = $doc.scene().queued_event_count();
        let before_dropped = $doc.scene().dropped_events();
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
        assert_eq!(
            $doc.saved_text(),
            before_saved,
            "rejected command changed the saved baseline"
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
        assert_eq!(
            $doc.scene().events(),
            before_events,
            "rejected command changed the event queue"
        );
        assert_eq!($doc.scene().queued_event_count(), before_queued);
        assert_eq!($doc.scene().dropped_events(), before_dropped);
        assert_eq!(
            $doc.scene().next_id(),
            before_next,
            "rejected command consumed an id"
        );
        assert_eq!(
            $doc.selection(),
            before_selection,
            "rejected command changed the selection"
        );
        assert_eq!($doc.in_transaction(), before_in_transaction);
    }};
}

// ---------------------------------------------------------------------------
// Construction and summaries
// ---------------------------------------------------------------------------

#[test]
fn new_starts_clean_with_empty_summary_and_history() {
    let mut doc = empty_doc();
    let canonical = Scene::new().to_text();
    assert!(!doc.is_dirty());
    assert_eq!(doc.scene_text(), canonical);
    assert_eq!(doc.saved_text(), canonical);
    assert_eq!(doc.scene().to_text(), canonical);
    assert!(doc.scene().is_empty());
    assert_eq!(doc.selection(), None);

    let summary = doc.summary();
    assert_eq!(
        (summary.entities, summary.roots, summary.components),
        (0, 0, 0)
    );
    assert!(!summary.dirty);
    assert!(!summary.can_undo && !summary.can_redo);
    assert_eq!((summary.undo_depth, summary.redo_depth), (0, 0));
    assert!(!summary.in_transaction);
    assert_eq!(summary.selection, None);

    assert!(!doc.in_transaction());
    assert_eq!(doc.transaction_label(), None);
    assert_eq!(doc.undo_label(), None);
    assert_eq!(doc.redo_label(), None);
    assert!(!doc.can_undo() && !doc.can_redo());
    assert_eq!(doc.clear_selection(), None);
    assert!(matches!(doc.undo(), Err(SceneDocumentError::NothingToUndo)));
    assert!(matches!(doc.redo(), Err(SceneDocumentError::NothingToRedo)));
    assert!(matches!(
        doc.commit_transaction(),
        Err(SceneDocumentError::NoActiveTransaction)
    ));
    assert!(matches!(
        doc.rollback_transaction(),
        Err(SceneDocumentError::NoActiveTransaction)
    ));
}

#[test]
fn new_validates_canonical_roundtrip_and_accepts_smaller_limits() {
    // 65 components on one entity exceed the default per-entity limit, so the canonical
    // text cannot be reloaded with `Scene::from_text`.
    let mut oversized = Scene::with_limits(SceneLimits {
        max_components_per_entity: 65,
        ..SceneLimits::default()
    });
    let root = oversized.try_spawn().unwrap();
    for index in 0..65 {
        oversized
            .set_component(root, &format!("c{index}"), ComponentValue::Int(index))
            .unwrap();
    }
    let error = SceneDocument::new(oversized).expect_err("65 components exceed default limit");
    assert!(matches!(error, SceneDocumentError::Scene(_)), "{error}");

    // Smaller limits still round-trip because the reload uses default limits.
    let mut small = Scene::with_limits(SceneLimits {
        max_entities: 2,
        ..SceneLimits::default()
    });
    let only = small.spawn_named("only").unwrap();
    let canonical = small.to_text();
    let doc = SceneDocument::new(small).expect("small scene is reloadable");
    assert_eq!(doc.saved_text(), canonical);
    assert_eq!(doc.scene_text(), canonical);
    assert!(!doc.is_dirty());
    assert_eq!(doc.scene().name(only), Some("only"));
    let summary = doc.summary();
    assert_eq!(
        (summary.entities, summary.roots, summary.components),
        (1, 1, 1)
    );
}

#[test]
fn summary_reports_entities_roots_components_and_flags() {
    let mut doc = empty_doc();
    let root = expect_entity(doc.apply(spawn_plain()).unwrap());
    let named = expect_entity(
        doc.apply(spawn(Some("b"), Some(root), Some(sample_transform())))
            .unwrap(),
    );
    let child = expect_entity(doc.apply(spawn(Some("c"), Some(root), None)).unwrap());
    let standalone = expect_entity(
        doc.apply(spawn(None, None, Some(translation(1, 2, 3))))
            .unwrap(),
    );
    assert_eq!(
        (root, named, child, standalone),
        (eid(1), eid(2), eid(3), eid(4))
    );

    let summary = doc.summary();
    assert_eq!(summary.entities, 4);
    assert_eq!(summary.roots, 2);
    assert_eq!(summary.components, 4);
    assert!(summary.dirty);
    assert!(summary.can_undo && !summary.can_redo);
    assert_eq!((summary.undo_depth, summary.redo_depth), (4, 0));
    assert!(!summary.in_transaction);
    assert_eq!(summary.selection, None);

    doc.select(named).unwrap();
    assert_eq!(doc.summary().selection, Some(named));
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "spawn");
    let summary = doc.summary();
    assert_eq!(summary.entities, 3);
    assert_eq!(summary.roots, 1);
    assert_eq!(summary.components, 3);
    assert_eq!(summary.selection, Some(named));
    assert!(summary.can_undo && summary.can_redo);
    assert_eq!((summary.undo_depth, summary.redo_depth), (3, 1));
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[test]
fn spawn_applies_name_parent_and_transform_and_undoes_cleanly() {
    let mut doc = empty_doc();
    let t0 = doc.scene_text();
    let report = doc.apply(spawn_plain()).unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Entity(eid(1)));
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.undo_label(), Some("spawn"));
    assert_eq!(doc.undo_depth(), 1);
    assert!(doc.is_dirty());

    let plain = doc.scene().entity(eid(1)).unwrap();
    assert_eq!(plain.parent(), None);
    assert_eq!(plain.name(), None);
    assert!(plain.components().is_empty());
    assert_eq!(plain.transform().unwrap(), Transform::identity());
    assert!(plain.visible().unwrap());
    assert_eq!(doc.scene().roots(), vec![eid(1)]);

    let transform = sample_transform();
    let report = doc
        .apply(spawn(Some("turret"), Some(eid(1)), Some(transform)))
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Entity(eid(2)));
    assert_eq!(report.selection_cleared, None);
    let turret = doc.scene().entity(eid(2)).unwrap();
    assert_eq!(turret.name(), Some("turret"));
    assert_eq!(turret.parent(), Some(eid(1)));
    assert_eq!(turret.transform().unwrap(), transform);
    assert_eq!(doc.scene().children(eid(1)), &[eid(2)]);
    assert_eq!(doc.summary().components, 2, "name and transform only");

    let report = doc
        .apply(spawn(None, Some(eid(2)), Some(translation(4, 5, 6))))
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Entity(eid(3)));
    assert_eq!(doc.scene().parent(eid(3)), Some(eid(2)));
    assert_eq!(doc.scene().children(eid(2)), &[eid(3)]);
    assert_eq!(doc.undo_depth(), 3);
    assert_eq!(doc.redo_depth(), 0);

    for (index, expected_label) in ["spawn", "spawn", "spawn"].iter().enumerate() {
        let report = doc.undo().unwrap();
        assert_eq!(report.label, *expected_label);
        assert_eq!(report.selection_cleared, None);
        assert_eq!(doc.undo_depth(), 2 - index);
    }
    assert_eq!(doc.scene_text(), t0);
    assert!(doc.scene().is_empty());
    assert!(!doc.is_dirty());
    assert_eq!(doc.redo_depth(), 3);
}

#[test]
fn despawn_removes_subtree_recursively_and_reports_missing_entity() {
    let mut doc = empty_doc();
    let root = expect_entity(doc.apply(spawn_named("root")).unwrap());
    let a = expect_entity(doc.apply(spawn(Some("a"), Some(root), None)).unwrap());
    let b = expect_entity(doc.apply(spawn(Some("b"), Some(root), None)).unwrap());
    let grandchild = expect_entity(doc.apply(spawn(Some("gc"), Some(a), None)).unwrap());
    let survivor = expect_entity(doc.apply(spawn_named("survivor")).unwrap());
    assert_eq!((root, a, b, grandchild), (eid(1), eid(2), eid(3), eid(4)));
    assert_eq!(survivor, eid(5));
    let before = doc.scene_text();
    let undo_before = doc.undo_depth();

    let report = doc
        .apply(SceneEditCommand::Despawn { entity: root })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.scene().entities(), vec![survivor]);
    assert_eq!(doc.undo_label(), Some("despawn"));
    let events = doc.scene().events();
    assert!(events.len() >= 4);
    assert_eq!(
        &events[events.len() - 4..],
        &[
            SceneEvent::Despawned { entity: root },
            SceneEvent::Despawned { entity: a },
            SceneEvent::Despawned { entity: grandchild },
            SceneEvent::Despawned { entity: b },
        ]
    );
    let after = doc.scene_text();

    assert_rejected!(
        doc,
        SceneEditCommand::Despawn { entity: root },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == root
    );
    assert_eq!(doc.undo_depth(), undo_before + 1);

    let report = doc.undo().unwrap();
    assert_eq!(report.label, "despawn");
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.scene_text(), before);
    assert_eq!(
        doc.scene().entities(),
        vec![eid(1), eid(2), eid(3), eid(4), eid(5)]
    );
    assert_eq!(doc.scene().children(root), &[a, b]);
    assert_eq!(doc.scene().children(a), &[grandchild]);
    assert_eq!(doc.scene().parent(grandchild), Some(a));

    let report = doc.redo().unwrap();
    assert_eq!(report.label, "despawn");
    assert_eq!(doc.scene_text(), after);
    assert_eq!(doc.scene().entities(), vec![survivor]);
}

#[test]
fn set_parent_validates_cycles_depth_and_missing_entities_without_side_effects() {
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_named("one")).unwrap());
    let two = expect_entity(doc.apply(spawn(Some("two"), Some(one), None)).unwrap());
    let three = expect_entity(doc.apply(spawn(Some("three"), Some(two), None)).unwrap());

    assert_rejected!(
        doc,
        SceneEditCommand::SetParent {
            entity: one,
            parent: Some(three),
        },
        SceneDocumentError::Scene(SceneError::Cycle(id)) if id == one
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetParent {
            entity: three,
            parent: Some(three),
        },
        SceneDocumentError::Scene(SceneError::SelfParent(id)) if id == three
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetParent {
            entity: one,
            parent: Some(eid(99)),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetParent {
            entity: eid(99),
            parent: Some(one),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetParent {
            entity: eid(99),
            parent: None,
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );

    let before = doc.scene_text();
    let report = doc
        .apply(SceneEditCommand::SetParent {
            entity: three,
            parent: Some(one),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.undo_label(), Some("set-parent"));
    assert_eq!(doc.scene().parent(three), Some(one));
    assert_eq!(doc.scene().children(one), &[two, three]);
    assert!(doc.scene().children(two).is_empty());
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), before);
    assert_eq!(doc.scene().parent(three), Some(two));

    // Depth limit: with a limit of one edge, moving a root under a depth-1 child fails.
    let mut shallow = SceneDocument::new(Scene::with_limits(SceneLimits {
        max_hierarchy_depth: 1,
        ..SceneLimits::default()
    }))
    .unwrap();
    let shallow_root = expect_entity(shallow.apply(spawn_named("r")).unwrap());
    expect_entity(
        shallow
            .apply(spawn(Some("c"), Some(shallow_root), None))
            .unwrap(),
    );
    let other = expect_entity(shallow.apply(spawn_named("o")).unwrap());
    let shallow_child = shallow.scene().children(shallow_root)[0];
    assert_rejected!(
        shallow,
        SceneEditCommand::SetParent {
            entity: other,
            parent: Some(shallow_child),
        },
        SceneDocumentError::Scene(SceneError::HierarchyDepthExceeded { limit }) if limit == 1
    );
}

#[test]
fn set_transform_name_visible_and_components_apply_and_undo() {
    let mut doc = empty_doc();
    let t0 = doc.scene_text();
    let one = expect_entity(doc.apply(spawn_named("initial")).unwrap());

    let transform = sample_transform();
    let report = doc
        .apply(SceneEditCommand::SetTransform {
            entity: one,
            transform,
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.undo_label(), Some("set-transform"));
    assert_eq!(doc.scene().transform(one).unwrap(), transform);

    let report = doc
        .apply(SceneEditCommand::SetName {
            entity: one,
            name: "crate".to_owned(),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.undo_label(), Some("set-name"));
    assert_eq!(doc.scene().name(one), Some("crate"));

    let report = doc
        .apply(SceneEditCommand::SetVisible {
            entity: one,
            visible: false,
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.undo_label(), Some("set-visible"));
    assert_eq!(doc.scene().visible(one), Ok(false));

    let mut fields = BTreeMap::new();
    fields.insert("k".to_owned(), ComponentValue::Int(7));
    fields.insert("s".to_owned(), ComponentValue::Text("x".to_owned()));
    let tag = ComponentValue::Map(fields);
    let report = doc
        .apply(SceneEditCommand::SetComponent {
            entity: one,
            name: "tag".to_owned(),
            value: tag.clone(),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.undo_label(), Some("set-component"));
    assert_eq!(doc.scene().get_component(one, "tag").unwrap(), Some(&tag));

    let report = doc
        .apply(SceneEditCommand::SetComponent {
            entity: one,
            name: "tag".to_owned(),
            value: ComponentValue::Int(9),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(
        doc.scene().get_component(one, "tag").unwrap(),
        Some(&ComponentValue::Int(9))
    );

    let report = doc
        .apply(SceneEditCommand::RemoveComponent {
            entity: one,
            name: "tag".to_owned(),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.undo_label(), Some("remove-component"));
    assert_eq!(doc.scene().get_component(one, "tag").unwrap(), None);
    assert_eq!(doc.undo_depth(), 7);

    // Undo walks every state back in reverse order.
    assert_eq!(doc.undo().unwrap().label, "remove-component");
    assert_eq!(
        doc.scene().get_component(one, "tag").unwrap(),
        Some(&ComponentValue::Int(9))
    );
    assert_eq!(doc.undo().unwrap().label, "set-component");
    assert_eq!(doc.scene().get_component(one, "tag").unwrap(), Some(&tag));
    assert_eq!(doc.undo().unwrap().label, "set-component");
    assert_eq!(doc.scene().get_component(one, "tag").unwrap(), None);
    assert_eq!(doc.undo().unwrap().label, "set-visible");
    assert_eq!(doc.scene().visible(one), Ok(true));
    assert_eq!(doc.undo().unwrap().label, "set-name");
    assert_eq!(doc.scene().name(one), Some("initial"));
    assert_eq!(doc.undo().unwrap().label, "set-transform");
    assert_eq!(doc.scene().transform(one).unwrap(), Transform::identity());
    assert_eq!(doc.undo().unwrap().label, "spawn");
    assert_eq!(doc.scene_text(), t0);
    assert!(doc.scene().is_empty());
    assert!(!doc.is_dirty());
}

#[test]
fn component_queries_expose_scene_state_read_only() {
    let mut doc = empty_doc();
    let transform = translation(10, 20, 30);
    let one = expect_entity(
        doc.apply(spawn(Some("root"), None, Some(transform)))
            .unwrap(),
    );

    let mut meta = BTreeMap::new();
    meta.insert("key".to_owned(), ComponentValue::Text("value".to_owned()));
    meta.insert("count".to_owned(), ComponentValue::Int(-3));
    let components = [
        ("health", ComponentValue::Int(100)),
        ("speed", ComponentValue::float(1.5).unwrap()),
        (
            "tags",
            ComponentValue::List(vec![
                ComponentValue::Text("a".to_owned()),
                ComponentValue::Int(2),
            ]),
        ),
        ("meta", ComponentValue::Map(meta.clone())),
        ("on", ComponentValue::Bool(true)),
        ("nil", ComponentValue::Null),
        ("pos", ComponentValue::Vec3i([1, 2, 3])),
    ];
    for (name, value) in &components {
        doc.apply(SceneEditCommand::SetComponent {
            entity: one,
            name: (*name).to_owned(),
            value: value.clone(),
        })
        .unwrap();
    }

    let scene = doc.scene();
    let entity = scene.entity(one).unwrap();
    assert_eq!(entity.id(), one);
    assert_eq!(entity.parent(), None);
    assert!(entity.children().is_empty());
    assert_eq!(entity.components().len(), 9);
    assert!(entity.has_component("health"));
    assert_eq!(entity.component("health"), Some(&ComponentValue::Int(100)));
    assert_eq!(
        scene.get_component(one, "health").unwrap(),
        Some(&ComponentValue::Int(100))
    );
    assert_eq!(scene.get_component(one, "absent").unwrap(), None);
    assert!(matches!(
        scene.get_component(one, "Bad"),
        Err(SceneError::InvalidComponentName(_))
    ));
    assert!(matches!(
        scene.get_component(eid(99), "health"),
        Err(SceneError::EntityNotFound(id)) if id == eid(99)
    ));
    for (name, value) in &components {
        assert_eq!(scene.get_component(one, name).unwrap(), Some(value));
    }
    assert_eq!(scene.name(one), Some("root"));
    assert_eq!(scene.visible(one), Ok(true));
    assert_eq!(scene.transform(one), Ok(transform));
    let world = scene.world_transform(one).unwrap();
    assert_eq!(world.translation, [10, 20, 30]);
    assert_eq!(scene.entities_with_component("health").unwrap(), vec![one]);
    assert!(scene.entities_with_component("absent").unwrap().is_empty());
    assert_eq!(doc.summary().components, 9);

    doc.apply(SceneEditCommand::SetComponent {
        entity: one,
        name: "health".to_owned(),
        value: ComponentValue::Int(80),
    })
    .unwrap();
    assert_eq!(
        doc.scene().get_component(one, "health").unwrap(),
        Some(&ComponentValue::Int(80))
    );
    doc.apply(SceneEditCommand::RemoveComponent {
        entity: one,
        name: "health".to_owned(),
    })
    .unwrap();
    assert_eq!(doc.scene().get_component(one, "health").unwrap(), None);
    assert!(doc
        .scene()
        .entities_with_component("health")
        .unwrap()
        .is_empty());
    assert_eq!(doc.summary().components, 8);
}

#[test]
fn component_commands_reject_missing_components_entities_and_bad_names() {
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_named("one")).unwrap());
    doc.apply(SceneEditCommand::SetComponent {
        entity: one,
        name: "keep".to_owned(),
        value: ComponentValue::Int(1),
    })
    .unwrap();

    // SetComponent: invalid name, missing entity, invalid value.
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponent {
            entity: one,
            name: "Bad Name".to_owned(),
            value: ComponentValue::Int(2),
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentName(name)) if name == "Bad Name"
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponent {
            entity: eid(99),
            name: "valid".to_owned(),
            value: ComponentValue::Int(2),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponent {
            entity: one,
            name: "float".to_owned(),
            value: ComponentValue::Float(f64::NAN),
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentValue(_))
    );

    // RemoveComponent: absent component, invalid name, missing entity.
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponent {
            entity: one,
            name: "absent".to_owned(),
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentValue(_))
    );
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponent {
            entity: one,
            name: "BAD".to_owned(),
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentName(name)) if name == "BAD"
    );
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponent {
            entity: eid(99),
            name: "keep".to_owned(),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_eq!(
        doc.scene().get_component(one, "keep").unwrap(),
        Some(&ComponentValue::Int(1))
    );
    assert_eq!(doc.scene().name(one), Some("one"));

    // Missing targets for the remaining entity commands are rejected without side effects.
    assert_rejected!(
        doc,
        SceneEditCommand::SetTransform {
            entity: eid(99),
            transform: translation(1, 2, 3),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetName {
            entity: eid(99),
            name: "x".to_owned(),
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetVisible {
            entity: eid(99),
            visible: false,
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );

    // Per-entity component capacity is enforced by the scene and rolls back completely.
    let mut limited = SceneDocument::new(Scene::with_limits(SceneLimits {
        max_components_per_entity: 1,
        ..SceneLimits::default()
    }))
    .unwrap();
    let target = expect_entity(limited.apply(spawn_plain()).unwrap());
    limited
        .apply(SceneEditCommand::SetComponent {
            entity: target,
            name: "keep".to_owned(),
            value: ComponentValue::Int(1),
        })
        .unwrap();
    assert_rejected!(
        limited,
        SceneEditCommand::SetComponent {
            entity: target,
            name: "extra".to_owned(),
            value: ComponentValue::Int(2),
        },
        SceneDocumentError::Scene(SceneError::LimitExceeded { what, limit })
            if what == "components" && limit == 1
    );
    // Overwriting an existing component is still allowed at the limit.
    limited
        .apply(SceneEditCommand::SetComponent {
            entity: target,
            name: "keep".to_owned(),
            value: ComponentValue::Int(3),
        })
        .unwrap();
    assert_eq!(
        limited.scene().get_component(target, "keep").unwrap(),
        Some(&ComponentValue::Int(3))
    );
}

#[test]
fn instantiate_prefab_creates_independent_instances_in_local_id_order() {
    let prefab = sample_prefab();
    assert_eq!(prefab.len(), 3);
    let mut doc = empty_doc();

    let override_transform = translation(50, 0, 0);
    let report = doc
        .apply(SceneEditCommand::InstantiatePrefab {
            prefab: prefab.clone(),
            parent: None,
            root_local_override: Some(override_transform),
        })
        .unwrap();
    let (root, entities) = expect_instantiated(report);
    assert_eq!(root, eid(1));
    assert_eq!(entities, vec![eid(1), eid(2), eid(3)]);
    assert_eq!(doc.undo_label(), Some("instantiate-prefab"));
    assert_eq!(doc.scene().parent(root), None);
    assert_eq!(doc.scene().children(root), &[eid(2), eid(3)]);
    assert_eq!(doc.scene().name(root), Some("turret"));
    assert_eq!(doc.scene().name(eid(2)), Some("barrel"));
    assert_eq!(doc.scene().name(eid(3)), Some("base"));
    assert_eq!(doc.scene().transform(root).unwrap(), override_transform);
    assert_eq!(doc.scene().transform(eid(2)).unwrap(), translation(1, 2, 3));
    assert_eq!(
        doc.scene().get_component(root, "tag").unwrap(),
        Some(&ComponentValue::Text("v1".to_owned()))
    );
    let summary = doc.summary();
    assert_eq!(
        (summary.entities, summary.roots, summary.components),
        (3, 1, 6)
    );

    // A second instance under the first root gets fresh disjoint ids and keeps prefab transforms.
    let report = doc
        .apply(SceneEditCommand::InstantiatePrefab {
            prefab: prefab.clone(),
            parent: Some(root),
            root_local_override: None,
        })
        .unwrap();
    let (second_root, second_entities) = expect_instantiated(report);
    assert_eq!(second_root, eid(4));
    assert_eq!(second_entities, vec![eid(4), eid(5), eid(6)]);
    assert_eq!(doc.scene().parent(second_root), Some(root));
    assert_eq!(doc.scene().children(root), &[eid(2), eid(3), eid(4)]);
    assert_eq!(doc.scene().children(second_root), &[eid(5), eid(6)]);
    assert_eq!(
        doc.scene().transform(second_root).unwrap(),
        translation(10, 0, 0)
    );
    assert_eq!(doc.scene().transform(eid(5)).unwrap(), translation(1, 2, 3));
    assert_eq!(
        doc.scene().get_component(second_root, "tag").unwrap(),
        Some(&ComponentValue::Text("v1".to_owned()))
    );
    for first in &entities {
        assert!(
            !second_entities.contains(first),
            "instance ids must be disjoint"
        );
    }

    // Mutating the second instance leaves the first untouched.
    doc.apply(SceneEditCommand::SetComponent {
        entity: second_root,
        name: "tag".to_owned(),
        value: ComponentValue::Text("v2".to_owned()),
    })
    .unwrap();
    doc.apply(SceneEditCommand::SetName {
        entity: eid(5),
        name: "barrel-2".to_owned(),
    })
    .unwrap();
    assert_eq!(
        doc.scene().get_component(root, "tag").unwrap(),
        Some(&ComponentValue::Text("v1".to_owned()))
    );
    assert_eq!(doc.scene().name(eid(5)), Some("barrel-2"));
    assert_eq!(doc.scene().name(eid(2)), Some("barrel"));

    // Undo removes the second instance and its edits; redo restores the same ids.
    let after_second = {
        doc.undo().unwrap(); // set-name on instance 2
        doc.undo().unwrap(); // set-component on instance 2
        doc.undo().unwrap(); // instantiate instance 2
        doc.scene_text()
    };
    assert_eq!(doc.scene().entities(), vec![eid(1), eid(2), eid(3)]);
    assert_eq!(
        doc.scene().get_component(root, "tag").unwrap(),
        Some(&ComponentValue::Text("v1".to_owned()))
    );
    doc.redo().unwrap();
    assert_ne!(doc.scene_text(), after_second);
    assert_eq!(
        doc.scene().entities(),
        vec![eid(1), eid(2), eid(3), eid(4), eid(5), eid(6)]
    );
    assert_eq!(doc.scene().name(eid(5)), Some("barrel"));
    assert_eq!(
        doc.scene().get_component(second_root, "tag").unwrap(),
        Some(&ComponentValue::Text("v1".to_owned()))
    );
    doc.redo().unwrap();
    doc.redo().unwrap();
    assert_eq!(
        doc.scene().get_component(second_root, "tag").unwrap(),
        Some(&ComponentValue::Text("v2".to_owned()))
    );
    assert_eq!(doc.scene().name(eid(5)), Some("barrel-2"));
}

#[test]
fn instantiate_prefab_rejects_invalid_prefabs_missing_parent_and_capacity() {
    let prefab = sample_prefab();
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_plain()).unwrap());
    assert_eq!(one, eid(1));

    let empty_root = || PrefabEntity {
        parent: None,
        components: BTreeMap::new(),
    };
    let bad_name = Prefab {
        name: String::new(),
        entities: vec![empty_root()],
    };
    assert_rejected!(
        doc,
        SceneEditCommand::InstantiatePrefab {
            prefab: bad_name,
            parent: None,
            root_local_override: None,
        },
        SceneDocumentError::Scene(SceneError::InvalidPrefabName(_))
    );

    let no_entities = Prefab {
        name: "empty".to_owned(),
        entities: Vec::new(),
    };
    assert_rejected!(
        doc,
        SceneEditCommand::InstantiatePrefab {
            prefab: no_entities,
            parent: None,
            root_local_override: None,
        },
        SceneDocumentError::Scene(SceneError::InvalidPrefab(_))
    );

    let detached_child = Prefab {
        name: "bad".to_owned(),
        entities: vec![empty_root(), empty_root()],
    };
    assert_rejected!(
        doc,
        SceneEditCommand::InstantiatePrefab {
            prefab: detached_child,
            parent: None,
            root_local_override: None,
        },
        SceneDocumentError::Scene(SceneError::InvalidPrefab(_))
    );

    assert_rejected!(
        doc,
        SceneEditCommand::InstantiatePrefab {
            prefab: prefab.clone(),
            parent: Some(eid(99)),
            root_local_override: None,
        },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );

    assert_rejected!(
        doc,
        SceneEditCommand::InstantiatePrefab {
            prefab: prefab.clone(),
            parent: None,
            root_local_override: Some(zero_rotation()),
        },
        SceneDocumentError::Scene(SceneError::InvalidTransform(_))
    );

    // A scene with a small entity limit rejects an oversized prefab and consumes no id.
    let mut tiny = SceneDocument::new(Scene::with_limits(SceneLimits {
        max_entities: 2,
        ..SceneLimits::default()
    }))
    .unwrap();
    let only = expect_entity(tiny.apply(spawn_plain()).unwrap());
    assert_rejected!(
        tiny,
        SceneEditCommand::InstantiatePrefab {
            prefab: prefab.clone(),
            parent: None,
            root_local_override: None,
        },
        SceneDocumentError::Scene(SceneError::LimitExceeded { what, limit })
            if what == "entities" && limit == 2
    );
    assert_eq!(tiny.scene().entities(), vec![only]);
    assert_eq!(tiny.scene().next_id(), 2);
    let report = tiny.apply(spawn_plain()).unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Entity(eid(2)));
    let report = tiny.undo().unwrap();
    assert_eq!(report.label, "spawn");
    assert_eq!(tiny.scene().entities(), vec![only]);
    let report = tiny.undo().unwrap();
    assert_eq!(report.label, "spawn");
    assert!(tiny.scene().is_empty());
    assert!(!tiny.is_dirty());

    // A prefab whose root carries more components than the scene allows is rejected whole.
    let mut narrow = SceneDocument::new(Scene::with_limits(SceneLimits {
        max_components_per_entity: 2,
        ..SceneLimits::default()
    }))
    .unwrap();
    expect_entity(narrow.apply(spawn_plain()).unwrap());
    assert_rejected!(
        narrow,
        SceneEditCommand::InstantiatePrefab {
            prefab,
            parent: None,
            root_local_override: None,
        },
        SceneDocumentError::Scene(SceneError::LimitExceeded { what, limit })
            if what == "components" && limit == 2
    );
    assert_eq!(narrow.scene().len(), 1);
}

#[test]
fn failed_spawn_rolls_back_scene_events_and_ids() {
    let mut doc = empty_doc();
    let t0 = doc.scene_text();
    let first = expect_entity(doc.apply(spawn_plain()).unwrap());
    assert_eq!(first, eid(1));
    let after_first = doc.scene_text();
    assert_eq!(
        doc.scene().events(),
        vec![SceneEvent::Spawned { entity: first }]
    );
    assert_eq!(doc.scene().next_id(), 2);
    assert_eq!(doc.undo_depth(), 1);

    // The missing parent is detected after the entity was spawned and named.
    assert_rejected!(
        doc,
        spawn(Some("orphan"), Some(eid(99)), Some(translation(1, 2, 3))),
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_eq!(
        doc.scene().events(),
        vec![SceneEvent::Spawned { entity: first }]
    );
    assert_eq!(doc.scene().next_id(), 2);
    assert_eq!(doc.undo_depth(), 1);
    assert!(doc.is_dirty(), "dirty relative to the empty baseline");

    assert_rejected!(
        doc,
        spawn(Some("bad rotation"), None, Some(zero_rotation())),
        SceneDocumentError::Scene(SceneError::InvalidTransform(_))
    );
    assert_rejected!(
        doc,
        spawn(Some("bad scale"), None, Some(zero_scale())),
        SceneDocumentError::Scene(SceneError::InvalidTransform(_))
    );
    let huge_name = "x".repeat(MAX_STRING_BYTES + 1);
    assert_rejected!(
        doc,
        spawn(Some(&huge_name), None, None),
        SceneDocumentError::Scene(SceneError::StringTooLong { bytes, limit })
            if bytes == MAX_STRING_BYTES + 1 && limit == MAX_STRING_BYTES
    );
    assert_eq!(
        doc.scene().events(),
        vec![SceneEvent::Spawned { entity: first }]
    );
    assert_eq!(doc.scene().next_id(), 2);

    // Failed attempts consumed no id and left undo working.
    let second = expect_entity(doc.apply(spawn_named("second")).unwrap());
    assert_eq!(second, eid(2));
    assert_eq!(doc.scene().next_id(), 3);
    let after_second = doc.scene_text();
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), after_first);
    assert_eq!(doc.scene().entities(), vec![first]);
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), t0);
    assert!(doc.scene().is_empty());
    assert!(!doc.is_dirty());
    doc.redo().unwrap();
    assert_eq!(doc.scene_text(), after_first);
    doc.redo().unwrap();
    assert_eq!(doc.scene_text(), after_second);
}

#[test]
fn failed_command_preserves_redo_and_noop_commands_do_not_record_history() {
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_named("one")).unwrap());
    let two = expect_entity(doc.apply(spawn(Some("two"), Some(one), None)).unwrap());
    let t2 = doc.scene_text();
    doc.undo().unwrap();
    let t1 = doc.scene_text();
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.redo_label(), Some("spawn"));

    // A rejected command does not clear redo or consume ids.
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponent {
            entity: one,
            name: "absent".to_owned(),
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentValue(_))
    );
    assert_rejected!(
        doc,
        SceneEditCommand::Despawn { entity: two },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == two
    );
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.scene().next_id(), 2);

    // A successful no-op command (same parent) leaves text, history and redo alone.
    let events_before = doc.scene().events();
    let report = doc
        .apply(SceneEditCommand::SetParent {
            entity: one,
            parent: None,
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.scene().events(), events_before);

    // A no-op overwrite of an existing component value also records nothing.
    let report = doc
        .apply(SceneEditCommand::SetName {
            entity: one,
            name: "one".to_owned(),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);

    let report = doc.redo().unwrap();
    assert_eq!(report.label, "spawn");
    assert_eq!(doc.scene_text(), t2);
    assert_eq!(doc.scene().parent(two), Some(one));
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.undo_depth(), 2);
}

// ---------------------------------------------------------------------------
// Undo / redo, dirty state and baseline
// ---------------------------------------------------------------------------

#[test]
fn undo_redo_walk_saved_boundary_and_restore_ids() {
    let dir = TempDir::new("history");
    let path = dir.join("scene.trit");
    let mut doc = empty_doc();
    let t0 = doc.scene_text();

    let one = expect_entity(doc.apply(spawn_plain()).unwrap());
    let t1 = doc.scene_text();
    let transform = sample_transform();
    let two = expect_entity(
        doc.apply(spawn(Some("two"), Some(one), Some(transform)))
            .unwrap(),
    );
    let t2 = doc.scene_text();
    doc.save(&path).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.saved_text(), t2);

    let three = expect_entity(doc.apply(spawn_named("three")).unwrap());
    let t3 = doc.scene_text();
    assert_eq!((one, two, three), (eid(1), eid(2), eid(3)));
    assert!(doc.is_dirty());
    assert_eq!(doc.undo_depth(), 3);

    // Undo to the saved boundary is clean; going further is dirty again.
    let report = doc.undo().unwrap();
    assert_eq!(
        (report.label.as_str(), report.selection_cleared),
        ("spawn", None)
    );
    assert_eq!(doc.scene_text(), t2);
    assert!(!doc.is_dirty());
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "spawn");
    assert_eq!(doc.scene_text(), t1);
    assert!(doc.is_dirty());
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "spawn");
    assert_eq!(doc.scene_text(), t0);
    assert!(doc.scene().is_empty());
    assert!(
        doc.is_dirty(),
        "older than the saved baseline is still dirty"
    );
    assert_eq!(doc.undo_depth(), 0);
    assert_eq!(doc.redo_depth(), 3);
    assert!(matches!(doc.undo(), Err(SceneDocumentError::NothingToUndo)));
    assert!(!doc.can_undo() && doc.can_redo());

    // Redo walks forward with the same ids, fields and dirty transitions.
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "spawn");
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(doc.scene().entities(), vec![one]);
    assert!(doc.is_dirty());
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "spawn");
    assert_eq!(doc.scene_text(), t2);
    assert!(!doc.is_dirty());
    assert_eq!(doc.scene().name(two), Some("two"));
    assert_eq!(doc.scene().transform(two).unwrap(), transform);
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "spawn");
    assert_eq!(doc.scene_text(), t3);
    assert!(doc.is_dirty());
    assert_eq!(doc.scene().entities(), vec![one, two, three]);
    assert!(matches!(doc.redo(), Err(SceneDocumentError::NothingToRedo)));
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.undo_depth(), 3);
}

#[test]
fn effective_edit_clears_redo_and_noop_does_not() {
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_named("one")).unwrap());
    expect_entity(doc.apply(spawn_named("two")).unwrap());
    doc.undo().unwrap();
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.undo_depth(), 1);

    // Effective new edit clears redo and discards the undone branch.
    let report = doc
        .apply_labeled(
            "rename",
            SceneEditCommand::SetName {
                entity: one,
                name: "renamed".to_owned(),
            },
        )
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.undo_label(), Some("rename"));
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.redo_label(), None);
    assert!(matches!(doc.redo(), Err(SceneDocumentError::NothingToRedo)));
    assert_eq!(doc.undo_depth(), 2);
    assert_eq!(doc.scene().entities(), vec![one], "undone spawn is gone");
    assert_eq!(doc.scene().name(one), Some("renamed"));

    doc.undo().unwrap();
    assert_eq!(doc.scene().name(one), Some("one"));
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);

    // A successful no-op edit (same text) leaves redo intact.
    let report = doc
        .apply(SceneEditCommand::SetName {
            entity: one,
            name: "one".to_owned(),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.redo_label(), Some("rename"));
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "rename");
    assert_eq!(doc.scene().name(one), Some("renamed"));
}

// ---------------------------------------------------------------------------
// Transactions
// ---------------------------------------------------------------------------

#[test]
fn transaction_commit_groups_commands_into_one_undo_entry() {
    let mut doc = empty_doc();
    let t0 = doc.scene_text();
    doc.begin_transaction("build room").unwrap();
    assert!(doc.in_transaction());
    assert_eq!(doc.transaction_label(), Some("build room"));
    assert!(doc.summary().in_transaction);

    let root = expect_entity(
        doc.apply(spawn(Some("root"), None, Some(translation(1, 0, 0))))
            .unwrap(),
    );
    let child = expect_entity(doc.apply(spawn(Some("child"), Some(root), None)).unwrap());
    doc.apply(SceneEditCommand::SetComponent {
        entity: child,
        name: "hp".to_owned(),
        value: ComponentValue::Int(10),
    })
    .unwrap();
    let t_mid = doc.scene_text();
    assert_eq!(doc.undo_depth(), 0, "nothing is recorded before commit");
    assert_eq!(doc.redo_depth(), 0);
    assert!(
        doc.is_dirty(),
        "dirty already reflects the open transaction"
    );

    let label = doc.commit_transaction().unwrap();
    assert_eq!(label.as_deref(), Some("build room"));
    assert!(!doc.in_transaction());
    assert_eq!(doc.transaction_label(), None);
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
    assert!(doc.scene().is_empty());
    assert!(!doc.is_dirty());
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.redo_label(), Some("build room"));

    // One redo reapplies all three commands with the same ids and components.
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "build room");
    assert_eq!(doc.scene_text(), t_mid);
    assert_eq!(doc.scene().entities(), vec![root, child]);
    assert_eq!(doc.scene().parent(child), Some(root));
    assert_eq!(
        doc.scene().get_component(child, "hp").unwrap(),
        Some(&ComponentValue::Int(10))
    );
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 0);
}

#[test]
fn transaction_commit_without_net_change_keeps_redo_and_history() {
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_named("n")).unwrap());
    doc.apply(SceneEditCommand::SetName {
        entity: one,
        name: "m".to_owned(),
    })
    .unwrap();
    let t2 = doc.scene_text();
    doc.undo().unwrap();
    let t1 = doc.scene_text();
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);

    // Completely empty transaction.
    doc.begin_transaction("empty").unwrap();
    assert_eq!(doc.commit_transaction().unwrap(), None);
    assert!(!doc.in_transaction());
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1, "an empty commit leaves redo alone");
    assert_eq!(doc.scene_text(), t1);

    // Commands executed, but the net text equals the starting text.
    doc.begin_transaction("round trip").unwrap();
    doc.apply(SceneEditCommand::SetName {
        entity: one,
        name: "tmp".to_owned(),
    })
    .unwrap();
    assert_ne!(doc.scene_text(), t1);
    doc.apply(SceneEditCommand::SetName {
        entity: one,
        name: "n".to_owned(),
    })
    .unwrap();
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(doc.commit_transaction().unwrap(), None);
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(doc.undo_label(), Some("spawn"));

    // The previously undone edit is still redoable.
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "set-name");
    assert_eq!(doc.scene_text(), t2);
    assert_eq!(doc.scene().name(one), Some("m"));
    assert_eq!(doc.redo_depth(), 0);
    assert_eq!(doc.undo_depth(), 2);
}

#[test]
fn transaction_rollback_restores_text_selection_and_history() {
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_plain()).unwrap());
    let two = expect_entity(doc.apply(spawn_named("two")).unwrap());
    doc.select(one).unwrap();
    let before = doc.scene_text();
    let undo_before = doc.undo_depth();

    doc.begin_transaction("risky").unwrap();
    let report = doc
        .apply(SceneEditCommand::Despawn { entity: one })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(report.selection_cleared, Some(one));
    assert_eq!(doc.selection(), None);
    doc.select(two).unwrap();
    doc.apply(SceneEditCommand::SetTransform {
        entity: two,
        transform: sample_transform(),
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
    assert_eq!(doc.scene().entities(), vec![one, two]);
    assert_eq!(doc.scene().name(two), Some("two"));
    assert_eq!(doc.scene().transform(two).unwrap(), Transform::identity());
    assert_eq!(
        doc.selection(),
        Some(one),
        "rollback restores the selection captured at begin"
    );
    assert_eq!(doc.summary().selection, Some(one));
    assert!(matches!(
        doc.rollback_transaction(),
        Err(SceneDocumentError::NoActiveTransaction)
    ));
    assert!(matches!(
        doc.commit_transaction(),
        Err(SceneDocumentError::NoActiveTransaction)
    ));

    // The document stays usable after rollback and earlier undo entries are unaffected.
    doc.begin_transaction("after rollback").unwrap();
    doc.apply(SceneEditCommand::SetName {
        entity: one,
        name: "one".to_owned(),
    })
    .unwrap();
    assert_eq!(
        doc.commit_transaction().unwrap().as_deref(),
        Some("after rollback")
    );
    assert_eq!(doc.undo_depth(), undo_before + 1);
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "after rollback");
    assert_eq!(doc.scene_text(), before);
    assert_eq!(doc.selection(), Some(one));
    assert!(matches!(
        doc.rollback_transaction(),
        Err(SceneDocumentError::NoActiveTransaction)
    ));
}

#[test]
fn active_transaction_rejects_nesting_undo_redo_and_save() {
    let dir = TempDir::new("tx-reject");
    let path = dir.join("scene.trit");
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_plain()).unwrap());
    doc.save(&path).unwrap();
    let saved = doc.saved_text().to_owned();
    let t_before_tx = doc.scene_text();
    assert_eq!(saved, t_before_tx);

    doc.begin_transaction("first").unwrap();
    doc.apply(SceneEditCommand::SetTransform {
        entity: one,
        transform: sample_transform(),
    })
    .unwrap();
    let t_in = doc.scene_text();
    assert_ne!(t_in, t_before_tx);

    // Nested begin, undo, redo and save are all refused and change nothing.
    assert!(matches!(
        doc.begin_transaction("second"),
        Err(SceneDocumentError::TransactionActive)
    ));
    assert_eq!(doc.transaction_label(), Some("first"));
    assert!(doc.in_transaction());
    assert!(matches!(
        doc.undo(),
        Err(SceneDocumentError::TransactionActive)
    ));
    assert!(matches!(
        doc.redo(),
        Err(SceneDocumentError::TransactionActive)
    ));
    assert!(matches!(
        doc.save(&path),
        Err(SceneDocumentError::TransactionActive)
    ));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        saved,
        "a refused save leaves the existing file alone"
    );
    let ghost = dir.join("ghost.trit");
    assert!(matches!(
        doc.save(&ghost),
        Err(SceneDocumentError::TransactionActive)
    ));
    assert!(!ghost.exists(), "a refused save touches nothing");
    assert_eq!(doc.saved_text(), saved);
    assert_eq!(doc.scene_text(), t_in);
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 0);

    // The open transaction still accepts commands and commits normally.
    doc.apply(SceneEditCommand::SetName {
        entity: one,
        name: "renamed".to_owned(),
    })
    .unwrap();
    assert!(matches!(
        doc.undo(),
        Err(SceneDocumentError::TransactionActive)
    ));
    assert_eq!(doc.commit_transaction().unwrap().as_deref(), Some("first"));
    let t_committed = doc.scene_text();
    assert_ne!(t_committed, t_before_tx);
    assert_eq!(doc.undo_depth(), 2);
    assert!(!doc.in_transaction());

    // Undo is possible again; a rolled back transaction keeps redo usable.
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "first");
    assert_eq!(doc.scene_text(), t_before_tx);
    assert!(!doc.is_dirty(), "undo landed back on the saved baseline");
    assert_eq!(doc.redo_depth(), 1);

    doc.begin_transaction("temp").unwrap();
    doc.apply(SceneEditCommand::SetVisible {
        entity: one,
        visible: false,
    })
    .unwrap();
    assert!(matches!(
        doc.undo(),
        Err(SceneDocumentError::TransactionActive)
    ));
    assert!(matches!(
        doc.redo(),
        Err(SceneDocumentError::TransactionActive)
    ));
    doc.rollback_transaction().unwrap();
    assert_eq!(doc.scene_text(), t_before_tx);
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.redo_depth(), 1);

    let report = doc.redo().unwrap();
    assert_eq!(report.label, "first");
    assert_eq!(doc.scene_text(), t_committed);
    assert!(doc.is_dirty());
    doc.save(&path).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.undo_depth(), 2);
    assert_eq!(doc.redo_depth(), 0);
}

#[test]
fn failed_commands_inside_transaction_keep_it_open_without_side_effects() {
    let mut doc = empty_doc();
    let t0 = doc.scene_text();
    doc.begin_transaction("mixed").unwrap();
    let one = expect_entity(doc.apply(spawn_named("one")).unwrap());
    let t1 = doc.scene_text();
    assert_eq!(doc.scene().next_id(), 2);

    assert_rejected!(
        doc,
        SceneEditCommand::Despawn { entity: eid(99) },
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_rejected!(
        doc,
        spawn(Some("orphan"), Some(eid(99)), None),
        SceneDocumentError::Scene(SceneError::EntityNotFound(id)) if id == eid(99)
    );
    assert_rejected!(
        doc,
        SceneEditCommand::RemoveComponent {
            entity: one,
            name: "absent".to_owned(),
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentValue(_))
    );
    assert_rejected!(
        doc,
        SceneEditCommand::SetComponent {
            entity: one,
            name: "Bad Name".to_owned(),
            value: ComponentValue::Int(1),
        },
        SceneDocumentError::Scene(SceneError::InvalidComponentName(_))
    );
    assert!(
        doc.in_transaction(),
        "a failed command does not close the transaction"
    );
    assert_eq!(doc.transaction_label(), Some("mixed"));
    assert_eq!(doc.scene_text(), t1);
    assert_eq!(doc.scene().next_id(), 2);
    assert_eq!(doc.undo_depth(), 0);

    assert_eq!(doc.commit_transaction().unwrap().as_deref(), Some("mixed"));
    assert_eq!(doc.undo_depth(), 1);
    doc.undo().unwrap();
    assert_eq!(doc.scene_text(), t0);
    assert!(doc.scene().is_empty());
    assert!(!doc.is_dirty());
}

// ---------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------

#[test]
fn select_rejects_missing_entities_and_keeps_old_selection() {
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_plain()).unwrap());
    assert!(matches!(
        doc.select(eid(99)),
        Err(SceneDocumentError::Scene(SceneError::EntityNotFound(id))) if id == eid(99)
    ));
    assert!(matches!(
        doc.select(EntityId(0)),
        Err(SceneDocumentError::Scene(SceneError::EntityNotFound(id))) if id == EntityId(0)
    ));
    assert_eq!(doc.selection(), None);

    doc.select(one).unwrap();
    assert_eq!(doc.selection(), Some(one));
    assert_eq!(doc.summary().selection, Some(one));
    assert!(matches!(
        doc.select(eid(99)),
        Err(SceneDocumentError::Scene(SceneError::EntityNotFound(id))) if id == eid(99)
    ));
    assert_eq!(
        doc.selection(),
        Some(one),
        "a failed select keeps the previous selection"
    );
    assert_eq!(doc.clear_selection(), Some(one));
    assert_eq!(doc.clear_selection(), None);
    assert_eq!(doc.selection(), None);
}

#[test]
fn selection_survives_live_edits_and_clears_when_its_entity_disappears() {
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_named("one")).unwrap());
    let two = expect_entity(doc.apply(spawn_named("two")).unwrap());
    doc.select(one).unwrap();

    // Edits that keep the selected entity alive preserve the selection.
    let report = doc
        .apply(SceneEditCommand::SetName {
            entity: two,
            name: "renamed".to_owned(),
        })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.selection(), Some(one));
    doc.apply(SceneEditCommand::SetTransform {
        entity: one,
        transform: sample_transform(),
    })
    .unwrap();
    assert_eq!(doc.selection(), Some(one));
    doc.undo().unwrap();
    assert_eq!(doc.selection(), Some(one));
    doc.redo().unwrap();
    assert_eq!(doc.selection(), Some(one));

    // Despawning the selected entity clears it and reports it.
    let report = doc
        .apply(SceneEditCommand::Despawn { entity: one })
        .unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Applied);
    assert_eq!(report.selection_cleared, Some(one));
    assert_eq!(doc.selection(), None);
    assert_eq!(doc.summary().selection, None);

    // Undo restores the id, but a cleared selection is not restored automatically.
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "despawn");
    assert_eq!(report.selection_cleared, None);
    assert_eq!(doc.selection(), None);
    assert_eq!(doc.scene().name(one), Some("one"));
    assert_eq!(doc.scene().transform(one).unwrap(), sample_transform());

    // Re-selecting the restored entity works, and redo of the despawn clears it again.
    doc.select(one).unwrap();
    let report = doc.redo().unwrap();
    assert_eq!(report.label, "despawn");
    assert_eq!(report.selection_cleared, Some(one));
    assert_eq!(doc.selection(), None);
    assert!(!doc.scene().contains(one));

    // Undoing a spawn of the selected entity clears and reports the selection too.
    doc.undo().unwrap();
    let three = expect_entity(doc.apply(spawn_named("three")).unwrap());
    doc.select(three).unwrap();
    let report = doc.undo().unwrap();
    assert_eq!(report.label, "spawn");
    assert_eq!(report.selection_cleared, Some(three));
    assert_eq!(doc.selection(), None);

    // Despawning an ancestor removes a selected descendant and clears the selection.
    let child = expect_entity(doc.apply(spawn(Some("child"), Some(one), None)).unwrap());
    doc.select(child).unwrap();
    assert_eq!(doc.selection(), Some(child));
    let report = doc
        .apply(SceneEditCommand::Despawn { entity: one })
        .unwrap();
    assert_eq!(report.selection_cleared, Some(child));
    assert_eq!(doc.selection(), None);
    assert!(!doc.scene().contains(child));
}

// ---------------------------------------------------------------------------
// Files: open / save / baseline
// ---------------------------------------------------------------------------

#[test]
fn save_open_roundtrip_writes_canonical_text_and_is_byte_stable() {
    let dir = TempDir::new("roundtrip");
    let path = dir.join("scene one.trit");
    let copy = dir.join("copy.trit");

    let mut doc = empty_doc();
    let one = expect_entity(
        doc.apply(spawn(Some("root"), None, Some(translation(10, 20, 30))))
            .unwrap(),
    );
    let two = expect_entity(doc.apply(spawn(Some("child"), Some(one), None)).unwrap());
    let mut meta = BTreeMap::new();
    meta.insert("k".to_owned(), ComponentValue::Int(-7));
    meta.insert(
        "s".to_owned(),
        ComponentValue::Text("line\nbreak ✓".to_owned()),
    );
    doc.apply(SceneEditCommand::SetComponent {
        entity: one,
        name: "meta".to_owned(),
        value: ComponentValue::Map(meta.clone()),
    })
    .unwrap();
    doc.apply(SceneEditCommand::SetVisible {
        entity: two,
        visible: false,
    })
    .unwrap();
    doc.select(two).unwrap();
    let text = doc.scene_text();
    assert!(doc.is_dirty());

    doc.save(&path).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.saved_text(), text);
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    assert_eq!(Scene::from_text(&text).unwrap().to_text(), text);

    let mut opened = SceneDocument::open(&path).unwrap();
    assert!(!opened.is_dirty());
    assert_eq!(opened.saved_text(), text);
    assert_eq!(opened.scene_text(), text);
    assert_eq!(
        opened.selection(),
        None,
        "opened documents start unselected"
    );
    assert_eq!(opened.undo_depth(), 0);
    assert_eq!(opened.redo_depth(), 0);
    let summary = opened.summary();
    assert_eq!(
        (summary.entities, summary.roots, summary.components),
        (2, 1, 5)
    );
    assert_eq!(opened.scene().name(one), Some("root"));
    assert_eq!(opened.scene().name(two), Some("child"));
    assert_eq!(opened.scene().parent(two), Some(one));
    assert_eq!(
        opened.scene().transform(one).unwrap(),
        translation(10, 20, 30)
    );
    assert_eq!(
        opened.scene().get_component(one, "meta").unwrap(),
        Some(&ComponentValue::Map(meta))
    );
    assert_eq!(opened.scene().visible(two), Ok(false));

    // Saving an unchanged opened document writes identical bytes and stays clean.
    opened.save(&copy).unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), text);
    assert!(!opened.is_dirty());
    assert_eq!(opened.saved_text(), text);

    // open -> save -> open is stable.
    let again = SceneDocument::open(&copy).unwrap();
    assert_eq!(again.scene_text(), text);
    assert_eq!(again.saved_text(), text);
    assert!(!again.is_dirty());

    // Commands and undo work on the opened document with the saved ids and next-id counter.
    let report = opened.apply(spawn_named("later")).unwrap();
    assert_eq!(report.outcome, SceneCommandOutcome::Entity(eid(3)));
    assert!(opened.is_dirty());
    let report = opened.undo().unwrap();
    assert_eq!(report.label, "spawn");
    assert!(!opened.is_dirty());
    assert_eq!(opened.scene_text(), text);
    let report = opened.apply(spawn_named("again")).unwrap();
    assert_eq!(
        report.outcome,
        SceneCommandOutcome::Entity(eid(3)),
        "the next-id counter survived undo reload"
    );
    opened.save(&copy).unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), opened.scene_text());
    assert!(!opened.is_dirty());
}

#[test]
fn open_accepts_non_canonical_text_and_stabilizes_baseline() {
    let dir = TempDir::new("noncanonical");
    let path = dir.join("no-final-newline.trit");
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_named("a")).unwrap());
    expect_entity(doc.apply(spawn(Some("b"), Some(one), None)).unwrap());
    let canonical = doc.scene_text();
    let without_newline = canonical
        .strip_suffix('\n')
        .expect("canonical text ends in newline");
    fs::write(&path, without_newline).unwrap();

    let mut opened = SceneDocument::open(&path).unwrap();
    assert!(!opened.is_dirty());
    assert_eq!(
        opened.saved_text(),
        canonical,
        "the baseline is the parsed scene's canonical text, not the raw file"
    );
    assert_eq!(opened.scene_text(), canonical);

    opened.apply(spawn_named("c")).unwrap();
    opened.undo().unwrap();
    assert_eq!(opened.scene_text(), canonical);
    assert!(!opened.is_dirty());

    opened.save(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), canonical);
    let reopened = SceneDocument::open(&path).unwrap();
    assert_eq!(reopened.saved_text(), canonical);
    assert!(!reopened.is_dirty());
}

#[test]
fn open_reports_missing_and_malformed_files() {
    let dir = TempDir::new("open");
    let missing = dir.join("missing.trit");
    assert!(matches!(
        SceneDocument::open(&missing),
        Err(SceneDocumentError::Io(_))
    ));

    let bad = dir.join("bad.trit");
    fs::write(&bad, "not a scene\n").unwrap();
    assert!(matches!(
        SceneDocument::open(&bad),
        Err(SceneDocumentError::Scene(_))
    ));
    fs::write(&bad, "trit-scene 1\nnext_id 0\n").unwrap();
    assert!(matches!(
        SceneDocument::open(&bad),
        Err(SceneDocumentError::Scene(_))
    ));
    fs::write(
        &bad,
        "trit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren 1\nend\n",
    )
    .unwrap();
    assert!(matches!(
        SceneDocument::open(&bad),
        Err(SceneDocumentError::Scene(_))
    ));

    // A minimal hand-written file with only the header and next_id opens clean.
    let minimal = dir.join("minimal.trit");
    fs::write(&minimal, "trit-scene 1\nnext_id 7\n").unwrap();
    let doc = SceneDocument::open(&minimal).unwrap();
    assert_eq!(doc.saved_text(), "trit-scene 1\nnext_id 7\n");
    assert_eq!(doc.scene_text(), doc.saved_text());
    assert!(!doc.is_dirty());
    assert!(doc.scene().is_empty());
    assert_eq!(doc.scene().next_id(), 7);
}

#[test]
fn failed_save_keeps_old_file_baseline_and_cleans_staging() {
    let dir = TempDir::new("failed-save");
    let target = dir.join("scene.trit");
    let mut doc = empty_doc();
    let one = expect_entity(doc.apply(spawn_plain()).unwrap());
    let text1 = doc.scene_text();

    doc.save(&target).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(fs::read_to_string(&target).unwrap(), text1);

    // Replacing an existing file works and updates the baseline.
    doc.apply(spawn_named("two")).unwrap();
    let text2 = doc.scene_text();
    doc.save(&target).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), text2);
    assert!(!doc.is_dirty());

    // Saving onto a directory fails; the directory, the old file and the baseline survive.
    let blocked = dir.join("blocked");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("keep.txt"), b"keep me").unwrap();
    doc.apply(SceneEditCommand::SetName {
        entity: one,
        name: "renamed".to_owned(),
    })
    .unwrap();
    let dirty_text = doc.scene_text();
    assert_ne!(dirty_text, text2);

    let error = doc
        .save(&blocked)
        .expect_err("a directory is not a file destination");
    assert!(matches!(error, SceneDocumentError::Io(_)), "{error}");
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
        "the staging file was removed: {:?}",
        fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>()
    );

    // A missing parent directory fails the same way.
    let missing = dir.join("no-such-dir").join("scene.trit");
    let error = doc.save(&missing).expect_err("missing parent");
    assert!(matches!(error, SceneDocumentError::Io(_)), "{error}");
    assert!(doc.is_dirty());
    assert_eq!(doc.saved_text(), text2);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);

    // A later valid save works, writes the current text, and clears dirty.
    let final_path = dir.join("final.trit");
    doc.save(&final_path).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.saved_text(), dirty_text);
    assert_eq!(fs::read_to_string(&final_path).unwrap(), dirty_text);
    assert_eq!(doc.scene().name(one), Some("renamed"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

// ---------------------------------------------------------------------------
// Prefabs and errors
// ---------------------------------------------------------------------------

#[test]
fn capture_prefab_roundtrips_subtree_and_validates_root_and_name() {
    let mut doc = empty_doc();
    let root = expect_entity(
        doc.apply(spawn(Some("root"), None, Some(translation(5, 6, 7))))
            .unwrap(),
    );
    let child = expect_entity(doc.apply(spawn(Some("child"), Some(root), None)).unwrap());
    let grandchild = expect_entity(doc.apply(spawn(None, Some(child), None)).unwrap());
    let outsider = expect_entity(doc.apply(spawn_named("outsider")).unwrap());
    doc.apply(SceneEditCommand::SetComponent {
        entity: child,
        name: "weight".to_owned(),
        value: ComponentValue::Int(3),
    })
    .unwrap();
    let before_text = doc.scene_text();
    let undo_before = doc.undo_depth();
    let events_before = doc.scene().events();

    let prefab = doc.capture_prefab(root, "branch").unwrap();
    assert_eq!(prefab.name(), "branch");
    assert_eq!(prefab.len(), 3);
    assert_eq!(prefab.root().parent(), None);
    let root_name = ComponentValue::Text("root".to_owned());
    assert_eq!(prefab.entity(0).unwrap().parent(), None);
    assert_eq!(
        prefab.entity(0).unwrap().component("name"),
        Some(&root_name)
    );
    assert_eq!(prefab.entity(1).unwrap().parent(), Some(0));
    assert_eq!(
        prefab.entity(1).unwrap().component("weight"),
        Some(&ComponentValue::Int(3))
    );
    assert_eq!(prefab.entity(2).unwrap().parent(), Some(1));
    assert!(prefab.entity(3).is_none());
    assert!(!prefab.to_text().contains("outsider"));

    let roundtrip = Prefab::from_text(&prefab.try_to_text().unwrap()).unwrap();
    assert_eq!(roundtrip, prefab);
    assert_eq!(
        doc.scene_text(),
        before_text,
        "capture must not change the document"
    );
    assert_eq!(doc.undo_depth(), undo_before);
    assert_eq!(doc.scene().events(), events_before);
    assert_eq!(
        doc.scene().entities(),
        vec![root, child, grandchild, outsider]
    );

    assert!(matches!(
        doc.capture_prefab(eid(99), "x"),
        Err(SceneError::EntityNotFound(id)) if id == eid(99)
    ));
    assert!(matches!(
        doc.capture_prefab(root, ""),
        Err(SceneError::InvalidPrefabName(_))
    ));
    assert!(matches!(
        doc.capture_prefab(root, "bad\nname"),
        Err(SceneError::InvalidPrefabName(_))
    ));
    assert_eq!(doc.scene_text(), before_text);

    // Instantiating the captured prefab into a fresh document reproduces the subtree.
    let mut target = empty_doc();
    let report = target
        .apply(SceneEditCommand::InstantiatePrefab {
            prefab,
            parent: None,
            root_local_override: None,
        })
        .unwrap();
    let (new_root, entities) = expect_instantiated(report);
    assert_eq!(entities.len(), 3);
    assert_eq!(new_root, entities[0]);
    assert_eq!(target.scene().name(new_root), Some("root"));
    assert_eq!(target.scene().name(entities[1]), Some("child"));
    assert_eq!(target.scene().name(entities[2]), None);
    assert_eq!(target.scene().parent(entities[1]), Some(new_root));
    assert_eq!(target.scene().parent(entities[2]), Some(entities[1]));
    assert_eq!(
        target.scene().get_component(entities[1], "weight").unwrap(),
        Some(&ComponentValue::Int(3))
    );
    assert_eq!(
        target.scene().transform(new_root).unwrap(),
        translation(5, 6, 7)
    );
}

#[test]
fn error_display_source_and_conversions() {
    use std::error::Error as _;
    use std::io;

    let scene_error: SceneDocumentError = SceneError::EntityNotFound(eid(5)).into();
    assert!(matches!(scene_error, SceneDocumentError::Scene(_)));
    let text = scene_error.to_string();
    assert!(text.contains("entity 5 does not exist"), "{text}");
    assert!(scene_error.source().is_some());

    let io_error: SceneDocumentError =
        io::Error::new(io::ErrorKind::NotFound, "missing file").into();
    assert!(matches!(io_error, SceneDocumentError::Io(_)));
    assert!(io_error.to_string().contains("missing file"));
    assert!(io_error.source().is_some());

    let cases = [
        (SceneDocumentError::TransactionActive, "transaction is open"),
        (
            SceneDocumentError::NoActiveTransaction,
            "no transaction is open",
        ),
        (SceneDocumentError::NothingToUndo, "nothing to undo"),
        (SceneDocumentError::NothingToRedo, "nothing to redo"),
    ];
    for (error, needle) in cases {
        assert!(error.to_string().contains(needle), "{error}");
        assert!(error.source().is_none());
    }
}
