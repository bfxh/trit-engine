mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{guid, importer_id, record};
use trit_cook::{
    AssetDatabase, AssetGuid, CookError, PathViolation, SourceRecord, MAX_ASSETS, MAX_DEPENDENCIES,
    MAX_LABELS, MAX_SETTINGS, MAX_SETTINGS_KEY_BYTES, MAX_SETTING_VALUE_BYTES,
};

fn indexed(index: u16) -> AssetGuid {
    let mut bytes = [0u8; 16];
    bytes[0] = (index & 0xff) as u8;
    bytes[1] = (index >> 8) as u8;
    AssetGuid::from_bytes(bytes)
}

#[test]
fn register_get_iter_sorted_and_path_lookup() {
    let mut db = AssetDatabase::new();
    assert!(db.is_empty());
    assert_eq!(db.len(), 0);
    assert_eq!(db.limit(), MAX_ASSETS);
    assert!(db.iter().next().is_none());

    db.register(record(guid(3), "three.txt", "echo")).unwrap();
    db.register(record(guid(1), "one.txt", "echo")).unwrap();
    db.register(record(guid(2), "two.txt", "echo")).unwrap();

    assert_eq!(db.len(), 3);
    assert!(!db.is_empty());
    assert!(db.contains(guid(2)));
    assert!(!db.contains(guid(9)));
    assert_eq!(db.get(guid(1)).unwrap().path, "one.txt");
    assert!(db.get(guid(9)).is_none());
    let guids: Vec<AssetGuid> = db.iter().map(|item| item.guid).collect();
    assert_eq!(guids, vec![guid(1), guid(2), guid(3)]);
    assert_eq!(db.get_by_path("two.txt").unwrap().guid, guid(2));
    assert!(db.get_by_path("missing.txt").is_none());
    assert!(db.get_by_path("Two.txt").is_none());
}

#[test]
fn duplicate_guid_and_path_are_rejected_without_mutation() {
    let mut db = AssetDatabase::new();
    db.register(record(guid(1), "a.txt", "echo")).unwrap();

    let err = db
        .register(record(guid(1), "other.txt", "echo"))
        .unwrap_err();
    assert_eq!(err, CookError::DuplicateGuid { guid: guid(1) });
    assert_eq!(db.len(), 1);
    assert_eq!(db.get(guid(1)).unwrap().path, "a.txt");

    let err = db.register(record(guid(2), "a.txt", "echo")).unwrap_err();
    assert_eq!(
        err,
        CookError::DuplicatePath {
            path: "a.txt".to_string()
        }
    );
    assert_eq!(db.len(), 1);
    assert!(!db.contains(guid(2)));
    assert_eq!(db.get_by_path("a.txt").unwrap().guid, guid(1));
}

#[test]
fn invalid_records_are_rejected_without_mutation() {
    let mut db = AssetDatabase::new();

    let bad_path = record(guid(1), "../escape.txt", "echo");
    assert!(matches!(
        db.register(bad_path),
        Err(CookError::InvalidPath {
            violation: PathViolation::ParentDirectory,
            ..
        })
    ));

    let bad_key = record(guid(1), "a.txt", "echo").with_setting("Bad Key", "v");
    assert_eq!(
        db.register(bad_key),
        Err(CookError::InvalidSettingKey {
            key: "Bad Key".to_string()
        })
    );

    let empty_key = record(guid(1), "a.txt", "echo").with_setting("", "v");
    assert_eq!(
        db.register(empty_key),
        Err(CookError::InvalidSettingKey { key: String::new() })
    );

    let long_key = record(guid(1), "a.txt", "echo").with_setting("k".repeat(129), "v");
    assert!(matches!(
        db.register(long_key),
        Err(CookError::InvalidSettingKey { .. })
    ));

    let control_value = record(guid(1), "a.txt", "echo").with_setting("k", "a\nb");
    assert_eq!(
        db.register(control_value),
        Err(CookError::InvalidSettingValue {
            key: "k".to_string()
        })
    );

    let long_value = record(guid(1), "a.txt", "echo").with_setting("k", "v".repeat(1025));
    assert_eq!(
        db.register(long_value),
        Err(CookError::InvalidSettingValue {
            key: "k".to_string()
        })
    );

    let mut many_settings = record(guid(1), "a.txt", "echo");
    many_settings.settings = (0..65)
        .map(|index| (format!("key{index}"), "value".to_string()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        db.register(many_settings),
        Err(CookError::TooManySettings {
            count: 65,
            limit: 65 - 1
        })
    );

    let bad_label = record(guid(1), "a.txt", "echo").with_label("Bad Label");
    assert_eq!(
        db.register(bad_label),
        Err(CookError::InvalidSourceLabel {
            label: "Bad Label".to_string()
        })
    );

    let mut many_labels = record(guid(1), "a.txt", "echo");
    many_labels.labels = (0..65)
        .map(|index| format!("l{index}"))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        db.register(many_labels),
        Err(CookError::TooManySourceLabels {
            count: 65,
            limit: MAX_LABELS
        })
    );

    let mut many_deps = record(guid(1), "a.txt", "echo");
    many_deps.dependencies = (0..1025).map(indexed).collect();
    assert_eq!(
        db.register(many_deps),
        Err(CookError::TooManyDependencies {
            count: 1025,
            limit: MAX_DEPENDENCIES
        })
    );

    assert!(db.is_empty());
}

#[test]
fn record_boundaries_are_accepted() {
    let mut db = AssetDatabase::new();
    let mut boundary = record(guid(1), "a.txt", "echo");
    boundary.settings = (0..MAX_SETTINGS)
        .map(|index| (format!("k{index}"), "v".to_string()))
        .collect();
    boundary.settings.insert(
        "a".repeat(MAX_SETTINGS_KEY_BYTES),
        "v".repeat(MAX_SETTING_VALUE_BYTES),
    );
    boundary.settings.remove("k0");
    boundary.labels = (0..MAX_LABELS).map(|index| format!("l{index}")).collect();
    boundary.dependencies = (0..MAX_DEPENDENCIES as u16).map(indexed).collect();
    let expected_deps = boundary.dependencies.len();
    db.register(boundary).unwrap();
    let stored = db.get(guid(1)).unwrap();
    assert_eq!(stored.settings.len(), MAX_SETTINGS);
    assert_eq!(stored.labels.len(), MAX_LABELS);
    assert_eq!(stored.dependencies.len(), expected_deps);
    assert!(stored
        .settings
        .contains_key(&"a".repeat(MAX_SETTINGS_KEY_BYTES)));
}

#[test]
fn asset_limit_is_enforced() {
    assert!(matches!(
        AssetDatabase::with_limit(0),
        Err(CookError::InvalidLimit {
            name: "assets",
            value: 0,
            max
        }) if max == MAX_ASSETS
    ));
    assert!(matches!(
        AssetDatabase::with_limit(MAX_ASSETS + 1),
        Err(CookError::InvalidLimit {
            name: "assets",
            value,
            max
        }) if value == MAX_ASSETS + 1 && max == MAX_ASSETS
    ));

    let mut db = AssetDatabase::with_limit(2).unwrap();
    assert_eq!(db.limit(), 2);
    db.register(record(guid(1), "a.txt", "echo")).unwrap();
    db.register(record(guid(2), "b.txt", "echo")).unwrap();
    let err = db.register(record(guid(3), "c.txt", "echo")).unwrap_err();
    assert_eq!(err, CookError::AssetLimit { limit: 2 });
    assert_eq!(db.len(), 2);

    // Existing GUID is still reported as a duplicate when the limit is reached.
    let err = db.register(record(guid(1), "c.txt", "echo")).unwrap_err();
    assert_eq!(err, CookError::DuplicateGuid { guid: guid(1) });
    assert!(db.get_by_path("c.txt").is_none());
}

#[test]
fn update_remove_and_reverse_edges() {
    let mut db = AssetDatabase::new();
    db.register(record(guid(1), "a.txt", "echo")).unwrap();
    let mut b = record(guid(2), "b.txt", "echo").with_dependencies(&[guid(1)]);
    b.labels.insert("core".to_string());
    db.register(b).unwrap();
    db.register(record(guid(3), "c.txt", "echo").with_dependencies(&[guid(2)]))
        .unwrap();

    assert_eq!(db.dependents_of(guid(1)), vec![guid(2)]);
    assert_eq!(db.dependents_of(guid(2)), vec![guid(3)]);
    assert!(db.dependents_of(guid(3)).is_empty());

    assert_eq!(
        db.update(record(guid(9), "x.txt", "echo")),
        Err(CookError::AssetNotFound { guid: guid(9) })
    );

    let conflict = record(guid(2), "c.txt", "echo").with_dependencies(&[guid(1)]);
    assert_eq!(
        db.update(conflict),
        Err(CookError::DuplicatePath {
            path: "c.txt".to_string()
        })
    );
    assert_eq!(db.get(guid(2)).unwrap().path, "b.txt");
    assert_eq!(db.get(guid(2)).unwrap().dependencies, vec![guid(1)]);
    assert_eq!(db.dependents_of(guid(1)), vec![guid(2)]);

    let invalid = record(guid(2), "/absolute.txt", "echo");
    assert!(matches!(
        db.update(invalid),
        Err(CookError::InvalidPath {
            violation: PathViolation::LeadingSlash,
            ..
        })
    ));
    assert_eq!(db.get(guid(2)).unwrap().path, "b.txt");

    // Remove the dependency edge and rename the path.
    let mut updated = record(guid(2), "renamed.txt", "echo");
    updated.labels.insert("core".to_string());
    db.update(updated).unwrap();
    assert!(db.dependents_of(guid(1)).is_empty());
    assert_eq!(db.dependents_of(guid(2)), vec![guid(3)]);
    assert!(db.get_by_path("b.txt").is_none());
    assert_eq!(db.get_by_path("renamed.txt").unwrap().guid, guid(2));
    assert_eq!(db.get(guid(2)).unwrap().labels.len(), 1);

    // Re-add a dependency with duplicates; it is normalized.
    let updated =
        record(guid(2), "renamed.txt", "echo").with_dependencies(&[guid(1), guid(1), guid(1)]);
    db.update(updated).unwrap();
    assert_eq!(db.get(guid(2)).unwrap().dependencies, vec![guid(1)]);
    assert_eq!(db.dependents_of(guid(1)), vec![guid(2)]);

    let removed = db.remove(guid(3)).unwrap();
    assert_eq!(removed.guid, guid(3));
    assert!(db.get(guid(3)).is_none());
    assert!(db.get_by_path("c.txt").is_none());
    assert!(db.dependents_of(guid(2)).is_empty());
    assert!(db.remove(guid(3)).is_none());
}

#[test]
fn settings_labels_and_dependencies_are_normalized() {
    let mut db = AssetDatabase::new();
    let mut first = record(guid(4), "d.txt", "echo");
    first.settings.insert("zeta".to_string(), "1".to_string());
    first.settings.insert("alpha".to_string(), "2".to_string());
    first
        .settings
        .insert("mid.way".to_string(), "3".to_string());
    first.labels.insert("ui".to_string());
    first.labels.insert("core".to_string());
    first.labels.insert("a".to_string());
    first.dependencies = vec![guid(3), guid(1), guid(3), guid(1)];
    db.register(first.clone()).unwrap();

    let stored = db.get(guid(4)).unwrap();
    assert_eq!(
        stored.dependencies,
        vec![guid(1), guid(3)],
        "dependencies sorted and deduplicated"
    );
    assert_eq!(
        stored
            .settings
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["alpha", "mid.way", "zeta"]
    );
    assert_eq!(
        stored.labels.iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["a", "core", "ui"]
    );
    let normalized = first.normalized().unwrap();
    assert_eq!(&normalized, stored);
    assert_eq!(
        SourceRecord::new(guid(1), "a", importer_id("echo"))
            .settings
            .len(),
        0
    );
}

#[test]
fn topological_order_is_deterministic_with_guid_tie_break() {
    let mut db = AssetDatabase::new();
    // g1 depends on g5, g4 depends on g2; g2, g3, g5 are independent.
    db.register(record(guid(5), "5.txt", "echo")).unwrap();
    db.register(record(guid(1), "1.txt", "echo").with_dependencies(&[guid(5)]))
        .unwrap();
    db.register(record(guid(4), "4.txt", "echo").with_dependencies(&[guid(2)]))
        .unwrap();
    db.register(record(guid(3), "3.txt", "echo")).unwrap();
    db.register(record(guid(2), "2.txt", "echo")).unwrap();

    let order = db.topological_order().unwrap();
    assert_eq!(order, vec![guid(2), guid(3), guid(4), guid(5), guid(1)]);
    assert_eq!(order, db.topological_order().unwrap());
    let position = |target: AssetGuid| order.iter().position(|&item| item == target).unwrap();
    assert!(position(guid(5)) < position(guid(1)));
    assert!(position(guid(2)) < position(guid(4)));
    db.validate().unwrap();

    // A chain comes out strictly dependency-first.
    let mut chain = AssetDatabase::new();
    chain
        .register(record(guid(9), "9.txt", "echo").with_dependencies(&[guid(8)]))
        .unwrap();
    chain
        .register(record(guid(8), "8.txt", "echo").with_dependencies(&[guid(7)]))
        .unwrap();
    chain.register(record(guid(7), "7.txt", "echo")).unwrap();
    assert_eq!(
        chain.topological_order().unwrap(),
        vec![guid(7), guid(8), guid(9)]
    );

    assert!(AssetDatabase::new().topological_order().unwrap().is_empty());
}

#[test]
fn unknown_dependencies_and_cycles_are_reported() {
    let mut db = AssetDatabase::new();
    // Staging an unknown dependency is allowed.
    db.register(record(guid(2), "b.txt", "echo").with_dependencies(&[guid(9)]))
        .unwrap();
    assert_eq!(
        db.topological_order(),
        Err(CookError::UnknownDependency {
            asset: guid(2),
            dependency: guid(9)
        })
    );
    assert_eq!(db.validate(), db.topological_order().map(|_| ()));

    // Registering the missing dependency closes a two-node cycle.
    db.register(record(guid(9), "i.txt", "echo").with_dependencies(&[guid(2)]))
        .unwrap();
    assert_eq!(
        db.topological_order(),
        Err(CookError::DependencyCycle(vec![guid(2), guid(9)]))
    );
    assert!(matches!(db.validate(), Err(CookError::DependencyCycle(_))));

    let mut self_cycle = AssetDatabase::new();
    self_cycle
        .register(record(guid(4), "d.txt", "echo").with_dependencies(&[guid(4)]))
        .unwrap();
    assert_eq!(
        self_cycle.topological_order(),
        Err(CookError::DependencyCycle(vec![guid(4)]))
    );

    // A feeder into a cycle is unresolved too; the reported cycle excludes it.
    let mut feeder = AssetDatabase::new();
    feeder
        .register(record(guid(1), "1.txt", "echo").with_dependencies(&[guid(2)]))
        .unwrap();
    feeder
        .register(record(guid(2), "2.txt", "echo").with_dependencies(&[guid(3)]))
        .unwrap();
    feeder
        .register(record(guid(3), "3.txt", "echo").with_dependencies(&[guid(2)]))
        .unwrap();
    assert_eq!(
        feeder.topological_order(),
        Err(CookError::DependencyCycle(vec![guid(2), guid(3)]))
    );
}

#[test]
fn dependents_of_lists_direct_sorted_edges_including_unknown_targets() {
    let mut db = AssetDatabase::new();
    db.register(record(guid(1), "1.txt", "echo").with_dependencies(&[guid(7)]))
        .unwrap();
    db.register(record(guid(3), "3.txt", "echo").with_dependencies(&[guid(1)]))
        .unwrap();
    db.register(record(guid(2), "2.txt", "echo").with_dependencies(&[guid(7)]))
        .unwrap();

    assert_eq!(db.dependents_of(guid(7)), vec![guid(1), guid(2)]);
    assert!(db.dependents_of(guid(3)).is_empty());
    assert!(db.dependents_of(guid(99)).is_empty());

    db.update(record(guid(1), "1.txt", "echo")).unwrap();
    assert_eq!(db.dependents_of(guid(7)), vec![guid(2)]);
    assert_eq!(
        db.topological_order(),
        Err(CookError::UnknownDependency {
            asset: guid(2),
            dependency: guid(7)
        })
    );
}
