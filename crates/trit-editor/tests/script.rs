//! Command script parsing and replay.

mod common;

use std::collections::BTreeMap;

use common::{eid, int, scene_with, text};
use trit_editor::{
    apply_script, parse_script, SceneDocument, SceneDocumentError, SceneEditCommand, SceneScript,
    ScriptCommand, ScriptError, ScriptOp, ScriptReport,
};
use trit_scene::{
    ComponentRegistry, ComponentSchema, ComponentValue, Prefab, PrefabLibrary, Scene, SceneError,
    SchemaError, Transform,
};

fn trs_token(tx: i64, ty: i64, tz: i64) -> String {
    format!(
        "map{{\"rotation_q30\":list[int:0,int:0,int:0,int:1073741824],\"scale_q16\":list[int:65536,int:65536,int:65536],\"translation_mm\":vec3i({tx},{ty},{tz})}}"
    )
}

fn script_text(lines: &[&str]) -> String {
    let mut out = String::from("trit-editor-script 1\n");
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn empty_doc() -> SceneDocument {
    SceneDocument::new(Scene::new()).unwrap()
}

fn turret_library() -> PrefabLibrary {
    let mut source = Scene::new();
    let root = source.spawn_named("turret").unwrap();
    let barrel = source.spawn_named("barrel").unwrap();
    source.set_parent(barrel, Some(root)).unwrap();
    source
        .set_transform(root, Transform::from_translation([10, 0, 0]))
        .unwrap();
    let prefab = Prefab::capture(&source, root, "turret").unwrap();
    let mut library = PrefabLibrary::new();
    library.add(prefab).unwrap();
    library
}

#[test]
fn parse_supports_every_script_command_and_transaction() {
    let trs = trs_token(1, 2, 3);
    let source = script_text(&[
        "# a comment",
        "",
        "spawn \"root\" none none",
        &format!("spawn-rich \"child\" 1 {trs} tag text:\"hello world\" speed int:5"),
        "despawn 9",
        "set-parent 2 none",
        &format!("set-transform 2 {}", trs_token(1, 2, 3)),
        "set-name 2 \"a \\\"quoted\\\" name\"",
        "set-visible 2 false",
        "set-component 2 color text:\"red blue\"",
        "set-components 2 tag text:\"x\" flag true list list[int:1,int:2] map map{\"k\":text:\"v w\"}",
        "remove-component 2 flag",
        "remove-components 2 color tag",
        &format!("instantiate-library \"turret\" 1 {}", trs_token(9, 0, 0)),
        "begin \"tx one\"",
        "commit",
        "rollback",
    ]);
    let ops = parse_script(&source).unwrap();
    assert_eq!(ops.len(), 15);
    let transform_123 = Transform::from_translation([1, 2, 3]);

    assert_eq!(
        ops[0],
        ScriptOp::Command {
            line: 4,
            command: ScriptCommand::Spawn {
                name: Some("root".to_owned()),
                parent: None,
                transform: None,
            },
        }
    );
    let mut rich_components = BTreeMap::new();
    rich_components.insert("tag".to_owned(), text("hello world"));
    rich_components.insert("speed".to_owned(), int(5));
    assert_eq!(
        ops[1],
        ScriptOp::Command {
            line: 5,
            command: ScriptCommand::SpawnRich {
                name: Some("child".to_owned()),
                parent: Some(eid(1)),
                transform: Some(transform_123),
                components: rich_components,
            },
        }
    );
    assert_eq!(
        ops[2],
        ScriptOp::Command {
            line: 6,
            command: ScriptCommand::Despawn { entity: eid(9) },
        }
    );
    assert_eq!(
        ops[3],
        ScriptOp::Command {
            line: 7,
            command: ScriptCommand::SetParent {
                entity: eid(2),
                parent: None,
            },
        }
    );
    assert_eq!(
        ops[4],
        ScriptOp::Command {
            line: 8,
            command: ScriptCommand::SetTransform {
                entity: eid(2),
                transform: transform_123,
            },
        }
    );
    assert_eq!(
        ops[5],
        ScriptOp::Command {
            line: 9,
            command: ScriptCommand::SetName {
                entity: eid(2),
                name: "a \"quoted\" name".to_owned(),
            },
        }
    );
    assert_eq!(
        ops[6],
        ScriptOp::Command {
            line: 10,
            command: ScriptCommand::SetVisible {
                entity: eid(2),
                visible: false,
            },
        }
    );
    assert_eq!(
        ops[7],
        ScriptOp::Command {
            line: 11,
            command: ScriptCommand::SetComponent {
                entity: eid(2),
                name: "color".to_owned(),
                value: text("red blue"),
            },
        }
    );
    let mut batch = BTreeMap::new();
    batch.insert("tag".to_owned(), text("x"));
    batch.insert("flag".to_owned(), ComponentValue::Bool(true));
    batch.insert(
        "list".to_owned(),
        ComponentValue::List(vec![int(1), int(2)]),
    );
    let mut map = BTreeMap::new();
    map.insert("k".to_owned(), text("v w"));
    batch.insert("map".to_owned(), ComponentValue::Map(map));
    assert_eq!(
        ops[8],
        ScriptOp::Command {
            line: 12,
            command: ScriptCommand::SetComponents {
                entity: eid(2),
                values: batch,
            },
        }
    );
    assert_eq!(
        ops[9],
        ScriptOp::Command {
            line: 13,
            command: ScriptCommand::RemoveComponent {
                entity: eid(2),
                name: "flag".to_owned(),
            },
        }
    );
    assert_eq!(
        ops[10],
        ScriptOp::Command {
            line: 14,
            command: ScriptCommand::RemoveComponents {
                entity: eid(2),
                names: vec!["color".to_owned(), "tag".to_owned()],
            },
        }
    );
    assert_eq!(
        ops[11],
        ScriptOp::Command {
            line: 15,
            command: ScriptCommand::InstantiateLibrary {
                prefab: "turret".to_owned(),
                parent: Some(eid(1)),
                root_local_override: Some(Transform::from_translation([9, 0, 0])),
            },
        }
    );
    assert_eq!(
        ops[12],
        ScriptOp::Begin {
            line: 16,
            label: "tx one".to_owned(),
        }
    );
    assert_eq!(ops[13], ScriptOp::Commit { line: 17 });
    assert_eq!(ops[14], ScriptOp::Rollback { line: 18 });
    assert_eq!(ops[12].line(), 16);
    assert_eq!(ops[13].line(), 17);
    assert_eq!(ops[14].line(), 18);

    let script = SceneScript::from_text(&source).unwrap();
    assert_eq!(script.ops(), ops.as_slice());
    assert_eq!(script.len(), 15);
    assert!(!script.is_empty());
    assert_eq!(script.clone().into_ops(), ops);
    assert_eq!(SceneScript::new(ops.clone()), script);
    assert_eq!(SceneScript::from(ops), script);
}

#[test]
fn parse_accepts_header_only_and_whitespace_lines() {
    let empty = SceneScript::from_text("trit-editor-script 1").unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    let empty2 = SceneScript::from_text("trit-editor-script 1\n  # comment\n\t\n").unwrap();
    assert!(empty2.is_empty());
    let ops = parse_script("trit-editor-script 1\nspawn none none none\n").unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].line(), 2);
    assert_eq!(
        ops[0],
        ScriptOp::Command {
            line: 2,
            command: ScriptCommand::Spawn {
                name: None,
                parent: None,
                transform: None,
            },
        }
    );
}

#[test]
fn parse_rejects_malformed_scripts_with_line_numbers() {
    let cases: &[(&str, usize, &str)] = &[
        ("", 1, "expected header"),
        ("trit-editor-script 2\n", 1, "expected header"),
        ("trit-editor-script 1\r\n", 1, "raw carriage return"),
        (
            "trit-editor-script 1\n\nbogus\n",
            3,
            "unknown script command",
        ),
        (
            "trit-editor-script 1\nspawn \"a\" none\n",
            2,
            "spawn expects",
        ),
        (
            "trit-editor-script 1\nspawn abc none none\n",
            2,
            "expected a quoted string",
        ),
        (
            "trit-editor-script 1\nspawn \"a\" 0 none\n",
            2,
            "must be non-zero",
        ),
        (
            "trit-editor-script 1\nspawn \"a\" 01 none\n",
            2,
            "not written canonically",
        ),
        (
            "trit-editor-script 1\nspawn \"a\" none none extra\n",
            2,
            "spawn expects",
        ),
        (
            "trit-editor-script 1\nspawn \"a\" none none # inline\n",
            2,
            "spawn expects",
        ),
        (
            "trit-editor-script 1\nset-visible 1 maybe\n",
            2,
            "expected true or false",
        ),
        (
            "trit-editor-script 1\nset-name 1 bare\n",
            2,
            "expected a quoted string",
        ),
        (
            "trit-editor-script 1\nset-name 1 \"unterminated\n",
            2,
            "unterminated quoted string",
        ),
        (
            "trit-editor-script 1\nset-name 1 \"bad \\q escape\"\n",
            2,
            "illegal escape",
        ),
        (
            "trit-editor-script 1\nset-component 1 Bad int:1\n",
            2,
            "invalid component name",
        ),
        (
            "trit-editor-script 1\nset-component 1 speed int:abc\n",
            2,
            "invalid component value",
        ),
        (
            "trit-editor-script 1\nset-component 1 speed int:05\n",
            2,
            "invalid component value",
        ),
        (
            "trit-editor-script 1\nset-component 1 speed vec3i(1,2,3\n",
            2,
            "unbalanced brackets",
        ),
        ("trit-editor-script 1\nset-components 1 speed\n", 2, "pairs"),
        (
            "trit-editor-script 1\nset-components 1 speed int:1 speed int:2\n",
            2,
            "duplicate component name",
        ),
        (
            "trit-editor-script 1\nremove-components 1 speed speed\n",
            2,
            "duplicate component name",
        ),
        (
            "trit-editor-script 1\nset-transform 1 none\n",
            2,
            "transform value",
        ),
        (
            "trit-editor-script 1\nset-transform 1 map{}\n",
            2,
            "invalid transform",
        ),
        (
            "trit-editor-script 1\ncompose-scene\n",
            2,
            "compose-scene is not supported",
        ),
        (
            "trit-editor-script 1\ninstantiate-prefab\n",
            2,
            "instantiate-prefab is not supported",
        ),
        (
            "trit-editor-script 1\ncapture-prefab\n",
            2,
            "capture-prefab is not supported",
        ),
        (
            "trit-editor-script 1\ncommit extra\n",
            2,
            "commit expects no arguments",
        ),
        ("trit-editor-script 1\nbegin\n", 2, "begin expects"),
        (
            "trit-editor-script 1\nbegin bare\n",
            2,
            "expected a quoted string",
        ),
        (
            "trit-editor-script 1\nremove-component 1 only extra\n",
            2,
            "remove-component expects",
        ),
    ];
    for (source, expected_line, needle) in cases {
        let error = parse_script(source).expect_err(&format!("must reject {source:?}"));
        match &error {
            ScriptError::Parse { line, message } => {
                assert_eq!(line, expected_line, "{source:?}: {message}");
                assert!(
                    message.contains(needle),
                    "{source:?}: {message:?} does not contain {needle:?}"
                );
            }
            other => panic!("{source:?} gave non-parse error {other:?}"),
        }
        assert!(error.to_string().contains(needle), "{source:?}: {error}");
    }
}

#[test]
fn apply_executes_basic_and_batch_commands() {
    let mut doc = empty_doc();
    let source = script_text(&[
        "spawn \"root\" none none",
        &format!(
            "spawn-rich \"child\" 1 {} tag text:\"hello world\" speed int:3",
            trs_token(1, 2, 3)
        ),
        "set-parent 2 none",
        &format!("set-transform 2 {}", trs_token(4, 5, 6)),
        "set-name 2 \"renamed\"",
        "set-visible 2 false",
        "set-component 2 color text:\"red blue\"",
        "set-components 2 tag text:\"x\" flag true list list[int:1,int:2] map map{\"k\":text:\"v w\"}",
        "remove-component 2 flag",
        "remove-components 2 color speed",
    ]);
    let script = SceneScript::from_text(&source).unwrap();
    let report = apply_script(&mut doc, &script, None).unwrap();
    assert_eq!(
        report,
        ScriptReport {
            applied: 10,
            created_entities: vec![eid(1), eid(2)],
            transactions_committed: 0,
            transactions_rolled_back: 0,
        }
    );
    assert_eq!(doc.undo_depth(), 10);
    assert!(doc.is_dirty());
    let scene = doc.scene();
    assert_eq!(scene.name(eid(1)), Some("root"));
    assert_eq!(scene.name(eid(2)), Some("renamed"));
    assert_eq!(scene.parent(eid(2)), None);
    assert_eq!(
        scene.transform(eid(2)).unwrap(),
        Transform::from_translation([4, 5, 6])
    );
    assert!(!scene.visible(eid(2)).unwrap());
    let entity = scene.entity(eid(2)).unwrap();
    assert!(!entity.has_component("color"));
    assert!(!entity.has_component("speed"));
    assert!(!entity.has_component("flag"));
    assert_eq!(entity.component("tag"), Some(&text("x")));
    assert_eq!(
        entity.component("list"),
        Some(&ComponentValue::List(vec![int(1), int(2)]))
    );
    let mut map = BTreeMap::new();
    map.insert("k".to_owned(), text("v w"));
    assert_eq!(entity.component("map"), Some(&ComponentValue::Map(map)));

    // the same script replays deterministically on a fresh document
    let mut doc2 = empty_doc();
    let report2 = apply_script(&mut doc2, &script, None).unwrap();
    assert_eq!(report2, report);
    assert_eq!(doc2.scene_text(), doc.scene_text());
}

#[test]
fn apply_instantiate_library_uses_library_and_reports_created_entities() {
    let library = turret_library();
    let mut doc = empty_doc();
    let script = SceneScript::from_text(&script_text(&[
        "spawn \"anchor\" none none",
        &format!("instantiate-library \"turret\" 1 {}", trs_token(9, 0, 0)),
    ]))
    .unwrap();
    let report = apply_script(&mut doc, &script, Some(&library)).unwrap();
    assert_eq!(report.applied, 2);
    assert_eq!(report.created_entities, vec![eid(1), eid(2), eid(3)]);
    let scene = doc.scene();
    assert_eq!(scene.parent(eid(2)), Some(eid(1)));
    assert_eq!(scene.parent(eid(3)), Some(eid(2)));
    assert_eq!(
        scene.transform(eid(2)).unwrap(),
        Transform::from_translation([9, 0, 0])
    );
    assert_eq!(scene.name(eid(2)), Some("turret"));
    assert_eq!(doc.undo_depth(), 2);
    assert!(doc.undo_label().is_some());

    // without a library the same script fails cleanly
    let mut fresh = empty_doc();
    let before = fresh.scene_text();
    let error = apply_script(&mut fresh, &script, None).unwrap_err();
    assert!(
        matches!(error, ScriptError::MissingLibrary { ref prefab } if prefab == "turret"),
        "{error:?}"
    );
    assert_eq!(fresh.scene_text(), before);
    assert_eq!(fresh.undo_depth(), 0);
    assert!(!fresh.is_dirty());

    // an unknown prefab fails and rolls back earlier commands in the script
    let unknown = SceneScript::from_text(&script_text(&[
        "spawn \"anchor\" none none",
        "instantiate-library \"nope\" none none",
    ]))
    .unwrap();
    let error = apply_script(&mut fresh, &unknown, Some(&library)).unwrap_err();
    assert!(matches!(error, ScriptError::UnknownPrefab(ref name) if name == "nope"));
    assert_eq!(fresh.scene_text(), before);
    assert_eq!(fresh.scene().next_id(), 1);
    assert!(fresh.scene().events().is_empty());
    assert_eq!(fresh.undo_depth(), 0);
    assert!(!fresh.is_dirty());
    assert!(error.to_string().contains("nope"));

    // a missing parent rejects the instantiation and rolls back the spawn
    let missing_parent = SceneScript::from_text(&script_text(&[
        "spawn \"anchor\" none none",
        "instantiate-library \"turret\" 42 none",
    ]))
    .unwrap();
    let error = apply_script(&mut fresh, &missing_parent, Some(&library)).unwrap_err();
    assert!(matches!(
        error,
        ScriptError::Document(SceneDocumentError::Scene(SceneError::EntityNotFound(id)))
            if id == eid(42)
    ));
    assert_eq!(fresh.scene_text(), before);
}

#[test]
fn apply_runs_transactions_and_reports_counts() {
    let mut doc = empty_doc();
    let script = SceneScript::from_text(&script_text(&[
        "begin \"batch\"",
        "spawn \"a\" none none",
        "set-name 1 \"b\"",
        "commit",
        "begin \"discard\"",
        "spawn \"tmp\" none none",
        "rollback",
    ]))
    .unwrap();
    let report = apply_script(&mut doc, &script, None).unwrap();
    assert_eq!(report.applied, 3);
    assert_eq!(report.created_entities, vec![eid(1), eid(2)]);
    assert_eq!(report.transactions_committed, 1);
    assert_eq!(report.transactions_rolled_back, 1);
    assert_eq!(doc.scene().len(), 1);
    assert_eq!(doc.scene().name(eid(1)), Some("b"));
    assert_eq!(doc.undo_depth(), 1);
    assert_eq!(doc.undo_label(), Some("batch"));
    assert!(!doc.in_transaction());
    assert!(doc.is_dirty());

    // a transaction with no net text change records nothing
    let net_zero = SceneScript::from_text(&script_text(&[
        "begin \"noop\"",
        "set-name 1 \"b\"",
        "commit",
    ]))
    .unwrap();
    let before = doc.scene_text();
    let report = apply_script(&mut doc, &net_zero, None).unwrap();
    assert_eq!(report.applied, 1);
    assert!(report.created_entities.is_empty());
    assert_eq!(report.transactions_committed, 0);
    assert_eq!(doc.scene_text(), before);
    assert_eq!(doc.undo_depth(), 1);

    // transaction misuse is a document error and rolls back the whole script
    let before = doc.scene_text();
    for source in [
        script_text(&["commit"]),
        script_text(&["rollback"]),
        script_text(&["begin \"a\"", "begin \"b\""]),
        script_text(&["begin \"a\"", "begin \"b\"", "commit"]),
    ] {
        let script = SceneScript::from_text(&source).unwrap();
        let error = apply_script(&mut doc, &script, None).unwrap_err();
        assert!(
            matches!(
                error,
                ScriptError::Document(SceneDocumentError::NoActiveTransaction)
                    | ScriptError::Document(SceneDocumentError::TransactionActive)
            ),
            "{source:?}: {error:?}"
        );
        assert_eq!(doc.scene_text(), before);
        assert!(!doc.in_transaction());
        assert_eq!(doc.undo_depth(), 1);
    }
}

#[test]
fn apply_failure_restores_the_whole_document_state() {
    // Prepare a document with dirty text, a non-empty undo stack, a redo entry
    // and a live selection.
    let mut doc = SceneDocument::new(scene_with(&[(Some("root"), &[])])).unwrap();
    doc.apply(SceneEditCommand::SetVisible {
        entity: eid(1),
        visible: false,
    })
    .unwrap();
    doc.apply(SceneEditCommand::SetName {
        entity: eid(1),
        name: "second".to_owned(),
    })
    .unwrap();
    doc.undo().unwrap();
    doc.select(eid(1)).unwrap();
    let before_text = doc.scene_text();
    let before_dirty = doc.is_dirty();
    let before_undo = doc.undo_depth();
    let before_redo = doc.redo_depth();
    let before_next = doc.scene().next_id();
    let before_events = doc.scene().events();
    let before_selection = doc.selection();
    assert!(before_dirty);
    assert_eq!(before_undo, 1);
    assert_eq!(before_redo, 1);
    assert_eq!(before_next, 2);

    let failing = SceneScript::from_text(&script_text(&[
        "spawn \"temp\" none none",
        "set-visible 1 true",
        "set-name 99 \"boom\"",
    ]))
    .unwrap();
    let error = apply_script(&mut doc, &failing, None).unwrap_err();
    assert!(matches!(
        error,
        ScriptError::Document(SceneDocumentError::Scene(SceneError::EntityNotFound(id)))
            if id == eid(99)
    ));
    assert_eq!(doc.scene_text(), before_text);
    assert_eq!(doc.is_dirty(), before_dirty);
    assert_eq!(doc.undo_depth(), before_undo);
    assert_eq!(doc.redo_depth(), before_redo);
    assert_eq!(doc.scene().next_id(), before_next);
    assert_eq!(doc.scene().events(), before_events);
    assert_eq!(doc.selection(), before_selection);
    assert!(!doc.in_transaction());
    assert_eq!(doc.scene().name(eid(1)), Some("root"));

    // failure while a script transaction is open also restores everything
    let failing_in_tx = SceneScript::from_text(&script_text(&[
        "begin \"tx\"",
        "spawn \"temp\" none none",
        "set-name 99 \"boom\"",
    ]))
    .unwrap();
    let error = apply_script(&mut doc, &failing_in_tx, None).unwrap_err();
    assert!(matches!(error, ScriptError::Document(_)));
    assert_eq!(doc.scene_text(), before_text);
    assert_eq!(doc.is_dirty(), before_dirty);
    assert_eq!(doc.undo_depth(), before_undo);
    assert_eq!(doc.redo_depth(), before_redo);
    assert_eq!(doc.scene().next_id(), before_next);
    assert_eq!(doc.selection(), before_selection);
    assert!(!doc.in_transaction());

    // failure after a committed transaction still restores the pre-script undo
    let failing_after_commit = SceneScript::from_text(&script_text(&[
        "begin \"first\"",
        "spawn \"a\" none none",
        "commit",
        "despawn 77",
    ]))
    .unwrap();
    let error = apply_script(&mut doc, &failing_after_commit, None).unwrap_err();
    assert!(matches!(error, ScriptError::Document(_)));
    assert_eq!(doc.scene_text(), before_text);
    assert_eq!(doc.is_dirty(), before_dirty);
    assert_eq!(doc.undo_depth(), before_undo);
    assert_eq!(doc.redo_depth(), before_redo);
    assert_eq!(doc.scene().len(), 1);
    assert_eq!(doc.selection(), before_selection);

    // a successful script after the failures still works from the same state
    let good = SceneScript::from_text(&script_text(&["set-visible 1 true"])).unwrap();
    let report = apply_script(&mut doc, &good, None).unwrap();
    assert_eq!(report.applied, 1);
    assert_eq!(doc.undo_depth(), 2);
    assert_eq!(doc.redo_depth(), 0);
}

#[test]
fn apply_script_enforces_attached_schema_and_keeps_registry() {
    let mut registry = ComponentRegistry::with_builtins();
    registry
        .register(ComponentSchema::int("speed", 0, 10).unwrap())
        .unwrap();
    let mut doc = SceneDocument::new_with_registry_policy(
        Scene::new(),
        registry,
        trit_editor::SchemaPolicy::strict(),
    )
    .unwrap();
    assert!(doc.registry().is_some());
    let good = SceneScript::from_text(&script_text(&[
        "spawn \"root\" none none",
        "set-component 1 speed int:5",
    ]))
    .unwrap();
    let report = apply_script(&mut doc, &good, None).unwrap();
    assert_eq!(report.applied, 2);
    assert_eq!(
        doc.scene().get_component(eid(1), "speed").unwrap(),
        Some(&int(5))
    );
    assert!(doc.registry().is_some());

    let before_text = doc.scene_text();
    let bad = SceneScript::from_text(&script_text(&[
        "spawn \"temp\" none none",
        "set-component 1 speed int:99",
    ]))
    .unwrap();
    let error = apply_script(&mut doc, &bad, None).unwrap_err();
    assert!(matches!(
        error,
        ScriptError::Document(SceneDocumentError::Schema(SchemaError::InvalidValue {
            entity: Some(entity),
            ref component,
            ..
        })) if entity == eid(1) && component == "speed"
    ));
    assert_eq!(doc.scene_text(), before_text);
    assert_eq!(doc.undo_depth(), 2);
    assert_eq!(doc.scene().len(), 1);
    assert_eq!(doc.scene().next_id(), 2);
    assert!(doc.registry().is_some());

    let unknown = SceneScript::from_text(&script_text(&["set-component 1 custom int:1"])).unwrap();
    let error = apply_script(&mut doc, &unknown, None).unwrap_err();
    assert!(matches!(
        error,
        ScriptError::Document(SceneDocumentError::Schema(SchemaError::Unregistered {
            ref component,
            entity: Some(_),
        })) if component == "custom"
    ));
    assert_eq!(doc.scene_text(), before_text);

    // a script commit of valid changes still records a normal history entry
    let tx = SceneScript::from_text(&script_text(&[
        "begin \"safe\"",
        "set-component 1 speed int:10",
        "commit",
    ]))
    .unwrap();
    let report = apply_script(&mut doc, &tx, None).unwrap();
    assert_eq!(report.transactions_committed, 1);
    assert_eq!(doc.undo_label(), Some("safe"));
}

#[test]
fn script_error_display_source_and_conversion_helpers() {
    let missing = ScriptError::MissingLibrary {
        prefab: "turret".to_owned(),
    };
    assert!(missing.to_string().contains("turret"));
    assert!(missing.to_string().contains("prefab library"));
    let unknown = ScriptError::UnknownPrefab("turret".to_owned());
    assert!(unknown.to_string().contains("turret"));
    assert!(std::error::Error::source(&unknown).is_none());

    let document_error = SceneDocumentError::NothingToUndo;
    let wrapped = ScriptError::from(document_error);
    assert!(matches!(
        wrapped,
        ScriptError::Document(SceneDocumentError::NothingToUndo)
    ));
    assert!(std::error::Error::source(&wrapped).is_some());
    assert!(wrapped.to_string().contains("nothing to undo"));

    // to_edit_command conversions for non-library variants
    let command = ScriptCommand::SetVisible {
        entity: eid(3),
        visible: true,
    };
    assert_eq!(
        command.to_edit_command(None).unwrap(),
        SceneEditCommand::SetVisible {
            entity: eid(3),
            visible: true,
        }
    );
    let library_command = ScriptCommand::InstantiateLibrary {
        prefab: "turret".to_owned(),
        parent: None,
        root_local_override: None,
    };
    assert!(matches!(
        library_command.to_edit_command(None),
        Err(ScriptError::MissingLibrary { .. })
    ));
}
