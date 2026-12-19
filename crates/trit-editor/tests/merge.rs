//! Three-way scene merge and structural diff.

use std::collections::BTreeMap;

use trit_editor::{
    diff_scenes, merge_scenes, MergeConflict, MergeConflictKind, MergePreference, SceneDiff,
    SceneMergeResult,
};
use trit_scene::{ComponentValue, EntityId, Scene};

fn eid(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero entity id")
}

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

fn int(value: i64) -> ComponentValue {
    ComponentValue::Int(value)
}

/// Component name/value pairs in scene text grammar.
type Components<'a> = &'a [(&'a str, &'a str)];

/// One fixture entity: `(id, parent, components)`.
type Part<'a> = (u64, Option<u64>, Components<'a>);

/// Fixture entities keyed by id.
type EntityParts<'a> = BTreeMap<u64, (Option<u64>, Components<'a>)>;

/// Build a scene from canonical text parts: `(id, parent, components)` where
/// component values are written in scene text grammar (for example
/// `("tag", "text:\"a\"")`). Children are listed in ascending id order.
fn scene(next_id: u64, parts: &[Part<'_>]) -> Scene {
    let mut entities: EntityParts<'_> = BTreeMap::new();
    for &(id, parent, components) in parts {
        entities.insert(id, (parent, components));
    }
    let mut children: BTreeMap<u64, Vec<u64>> =
        entities.keys().map(|&id| (id, Vec::new())).collect();
    for (&id, &(parent, _)) in &entities {
        if let Some(parent) = parent {
            children
                .get_mut(&parent)
                .unwrap_or_else(|| panic!("fixture parent {parent} missing"))
                .push(id);
        }
    }
    let mut text = String::from("trit-scene 1\n");
    text.push_str(&format!("next_id {next_id}\n"));
    for (&id, &(parent, components)) in &entities {
        text.push_str(&format!("entity {id}\n"));
        match parent {
            Some(parent) => text.push_str(&format!("parent {parent}\n")),
            None => text.push_str("parent none\n"),
        }
        text.push_str("children");
        for child in &children[&id] {
            text.push_str(&format!(" {child}"));
        }
        text.push('\n');
        for (name, value) in components {
            text.push_str(&format!("component {name} {value}\n"));
        }
        text.push_str("end\n");
    }
    Scene::from_text(&text).unwrap_or_else(|error| panic!("bad fixture scene: {error}\n{text}"))
}

fn merge(
    base: &Scene,
    ours: &Scene,
    theirs: &Scene,
    preference: MergePreference,
) -> SceneMergeResult {
    merge_scenes(base, ours, theirs, preference).expect("merge succeeds for valid scenes")
}

#[test]
fn clean_merge_takes_only_ours_change() {
    let base = scene(
        3,
        &[
            (1, None, &[("tag", "text:\"a\"")]),
            (2, None, &[("v", "int:1")]),
        ],
    );
    let ours = scene(
        3,
        &[
            (1, None, &[("tag", "text:\"b\"")]),
            (2, None, &[("v", "int:1")]),
        ],
    );
    let theirs = base.clone();
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 1);
    assert_eq!(result.applied_from_theirs, 0);
    assert_eq!(result.scene.to_text(), ours.to_text());
    assert_eq!(result.scene.to_text(), result.scene.to_text());
}

#[test]
fn clean_merge_takes_only_theirs_change() {
    let base = scene(
        3,
        &[
            (1, None, &[("tag", "text:\"a\"")]),
            (2, None, &[("v", "int:1")]),
        ],
    );
    let ours = base.clone();
    let theirs = scene(
        3,
        &[
            (1, None, &[("tag", "text:\"a\"")]),
            (2, None, &[("v", "int:2")]),
        ],
    );
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 0);
    assert_eq!(result.applied_from_theirs, 1);
    assert_eq!(result.scene.to_text(), theirs.to_text());
}

#[test]
fn clean_merge_combines_disjoint_component_changes() {
    let base = scene(2, &[(1, None, &[("a", "int:1"), ("b", "int:1")])]);
    let ours = scene(2, &[(1, None, &[("a", "int:2"), ("b", "int:1")])]);
    let theirs = scene(2, &[(1, None, &[("a", "int:1"), ("b", "int:2")])]);
    let base_before = base.to_text();
    let ours_before = ours.to_text();
    let theirs_before = theirs.to_text();

    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 1);
    assert_eq!(result.applied_from_theirs, 1);
    let expected = scene(2, &[(1, None, &[("a", "int:2"), ("b", "int:2")])]);
    assert_eq!(result.scene.to_text(), expected.to_text());

    // inputs are never modified
    assert_eq!(base.to_text(), base_before);
    assert_eq!(ours.to_text(), ours_before);
    assert_eq!(theirs.to_text(), theirs_before);
}

#[test]
fn identical_changes_on_both_sides_are_not_conflicts() {
    let base = scene(
        4,
        &[
            (1, None, &[("a", "int:1"), ("drop", "int:1")]),
            (2, None, &[]),
            (3, None, &[]),
        ],
    );
    let changed = scene(4, &[(1, None, &[("a", "int:2")]), (2, None, &[])]);
    let result = merge(&base, &changed, &changed, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    // a, drop, and the deletion of entity 3 each changed identically on both sides
    assert_eq!(result.applied_from_ours, 3);
    assert_eq!(result.applied_from_theirs, 3);
    assert_eq!(result.scene.to_text(), changed.to_text());
}

#[test]
fn same_component_conflict_resolves_by_preference() {
    let base = scene(2, &[(1, None, &[("tag", "text:\"a\"")])]);
    let ours = scene(2, &[(1, None, &[("tag", "text:\"b\"")])]);
    let theirs = scene(2, &[(1, None, &[("tag", "text:\"c\"")])]);
    let expected_conflict = MergeConflict {
        entity: eid(1),
        kind: MergeConflictKind::Component {
            entity: eid(1),
            component: "tag".to_owned(),
            base: Some(text("a")),
            ours: Some(text("b")),
            theirs: Some(text("c")),
        },
    };

    let unresolved = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(unresolved.conflicts, vec![expected_conflict.clone()]);
    assert_eq!(
        unresolved.scene.to_text(),
        ours.to_text(),
        "unresolved conflicts keep the ours value"
    );
    assert_eq!(unresolved.applied_from_ours, 1);
    assert_eq!(unresolved.applied_from_theirs, 0);

    let prefer_ours = merge(&base, &ours, &theirs, MergePreference::Ours);
    assert_eq!(prefer_ours.conflicts, vec![expected_conflict.clone()]);
    assert_eq!(prefer_ours.scene.to_text(), ours.to_text());
    assert_eq!(prefer_ours.applied_from_ours, 1);
    assert_eq!(prefer_ours.applied_from_theirs, 0);

    let prefer_theirs = merge(&base, &ours, &theirs, MergePreference::Theirs);
    assert_eq!(prefer_theirs.conflicts, vec![expected_conflict]);
    assert_eq!(prefer_theirs.scene.to_text(), theirs.to_text());
    assert_eq!(prefer_theirs.applied_from_ours, 0);
    assert_eq!(prefer_theirs.applied_from_theirs, 1);
}

#[test]
fn component_added_by_both_differently_conflicts() {
    let base = scene(2, &[(1, None, &[])]);
    let ours = scene(2, &[(1, None, &[("x", "int:1")])]);
    let theirs = scene(2, &[(1, None, &[("x", "int:2")])]);
    let expected = MergeConflict {
        entity: eid(1),
        kind: MergeConflictKind::Component {
            entity: eid(1),
            component: "x".to_owned(),
            base: None,
            ours: Some(int(1)),
            theirs: Some(int(2)),
        },
    };
    let unresolved = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(unresolved.conflicts, vec![expected.clone()]);
    assert_eq!(unresolved.scene.to_text(), ours.to_text());
    let prefer_ours = merge(&base, &ours, &theirs, MergePreference::Ours);
    assert_eq!(prefer_ours.conflicts, vec![expected.clone()]);
    assert_eq!(prefer_ours.scene.to_text(), ours.to_text());
    let prefer_theirs = merge(&base, &ours, &theirs, MergePreference::Theirs);
    assert_eq!(prefer_theirs.conflicts, vec![expected]);
    assert_eq!(prefer_theirs.scene.to_text(), theirs.to_text());
}

#[test]
fn component_removed_by_one_and_modified_by_other_conflicts() {
    let base = scene(2, &[(1, None, &[("x", "int:1")])]);
    let ours = scene(2, &[(1, None, &[])]);
    let theirs = scene(2, &[(1, None, &[("x", "int:2")])]);
    let expected = MergeConflict {
        entity: eid(1),
        kind: MergeConflictKind::Component {
            entity: eid(1),
            component: "x".to_owned(),
            base: Some(int(1)),
            ours: None,
            theirs: Some(int(2)),
        },
    };

    let unresolved = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(unresolved.conflicts, vec![expected.clone()]);
    assert_eq!(unresolved.scene.to_text(), ours.to_text());
    assert_eq!(unresolved.applied_from_ours, 1);

    let prefer_ours = merge(&base, &ours, &theirs, MergePreference::Ours);
    assert_eq!(prefer_ours.conflicts, vec![expected.clone()]);
    assert_eq!(prefer_ours.scene.to_text(), ours.to_text());

    let prefer_theirs = merge(&base, &ours, &theirs, MergePreference::Theirs);
    assert_eq!(prefer_theirs.conflicts, vec![expected]);
    assert_eq!(prefer_theirs.scene.to_text(), theirs.to_text());
    assert_eq!(prefer_theirs.applied_from_theirs, 1);
}

#[test]
fn delete_vs_unchanged_deletes_the_entity() {
    let base = scene(
        4,
        &[
            (1, None, &[("n", "text:\"one\"")]),
            (2, None, &[("n", "text:\"two\"")]),
            (3, None, &[]),
        ],
    );
    let ours = scene(4, &[(2, None, &[("n", "text:\"two\"")]), (3, None, &[])]);
    let theirs = base.clone();
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 1);
    assert_eq!(result.applied_from_theirs, 0);
    assert_eq!(result.scene.to_text(), ours.to_text());
    assert!(!result.scene.contains(eid(1)));
    assert_eq!(result.scene.next_id(), 4);
}

#[test]
fn delete_vs_modify_conflicts_and_resolves_by_preference() {
    let base = scene(2, &[(1, None, &[("tag", "text:\"a\"")])]);
    let ours = scene(2, &[]);
    let theirs = scene(2, &[(1, None, &[("tag", "text:\"b\"")])]);
    let expected = MergeConflict {
        entity: eid(1),
        kind: MergeConflictKind::EntityPresence {
            entity: eid(1),
            base_exists: true,
            ours_exists: false,
            theirs_exists: true,
        },
    };

    let unresolved = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(unresolved.conflicts, vec![expected.clone()]);
    assert!(
        unresolved.scene.is_empty(),
        "unresolved keeps ours deletion"
    );
    assert_eq!(unresolved.scene.to_text(), ours.to_text());
    assert_eq!(unresolved.applied_from_ours, 1);
    assert_eq!(unresolved.applied_from_theirs, 0);

    let prefer_ours = merge(&base, &ours, &theirs, MergePreference::Ours);
    assert_eq!(prefer_ours.conflicts, vec![expected.clone()]);
    assert!(prefer_ours.scene.is_empty());
    assert_eq!(prefer_ours.applied_from_ours, 1);

    let prefer_theirs = merge(&base, &ours, &theirs, MergePreference::Theirs);
    assert_eq!(prefer_theirs.conflicts, vec![expected]);
    assert_eq!(prefer_theirs.scene.to_text(), theirs.to_text());
    assert_eq!(prefer_theirs.applied_from_ours, 0);
    assert_eq!(prefer_theirs.applied_from_theirs, 1);
}

#[test]
fn both_sides_deleting_the_same_entity_is_clean() {
    let base = scene(3, &[(1, None, &[("n", "text:\"a\"")]), (2, None, &[])]);
    let deleted = scene(3, &[(2, None, &[])]);
    let result = merge(&base, &deleted, &deleted, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 1);
    assert_eq!(result.applied_from_theirs, 1);
    assert_eq!(result.scene.to_text(), deleted.to_text());
}

#[test]
fn disjoint_additions_on_both_sides_are_kept() {
    let base = scene(2, &[(1, None, &[("n", "text:\"base\"")])]);
    let ours = scene(
        3,
        &[
            (1, None, &[("n", "text:\"base\"")]),
            (2, None, &[("n", "text:\"ours\"")]),
        ],
    );
    let theirs = scene(
        4,
        &[
            (1, None, &[("n", "text:\"base\"")]),
            (3, None, &[("n", "text:\"theirs\"")]),
        ],
    );
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 1);
    assert_eq!(result.applied_from_theirs, 1);
    let expected = scene(
        4,
        &[
            (1, None, &[("n", "text:\"base\"")]),
            (2, None, &[("n", "text:\"ours\"")]),
            (3, None, &[("n", "text:\"theirs\"")]),
        ],
    );
    assert_eq!(result.scene.to_text(), expected.to_text());
    assert_eq!(result.scene.next_id(), 4);
}

#[test]
fn same_id_added_differently_conflicts() {
    let base = scene(2, &[(1, None, &[])]);
    let ours = scene(3, &[(1, None, &[]), (2, None, &[("tag", "text:\"o\"")])]);
    let theirs = scene(3, &[(1, None, &[]), (2, None, &[("tag", "text:\"t\"")])]);
    let expected = MergeConflict {
        entity: eid(2),
        kind: MergeConflictKind::EntityPresence {
            entity: eid(2),
            base_exists: false,
            ours_exists: true,
            theirs_exists: true,
        },
    };

    let unresolved = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(unresolved.conflicts, vec![expected.clone()]);
    assert_eq!(unresolved.scene.to_text(), ours.to_text());
    assert_eq!(unresolved.applied_from_ours, 1);
    assert_eq!(unresolved.applied_from_theirs, 0);

    let prefer_ours = merge(&base, &ours, &theirs, MergePreference::Ours);
    assert_eq!(prefer_ours.conflicts, vec![expected.clone()]);
    assert_eq!(prefer_ours.scene.to_text(), ours.to_text());

    let prefer_theirs = merge(&base, &ours, &theirs, MergePreference::Theirs);
    assert_eq!(prefer_theirs.conflicts, vec![expected]);
    assert_eq!(prefer_theirs.scene.to_text(), theirs.to_text());
    assert_eq!(prefer_theirs.applied_from_theirs, 1);
}

#[test]
fn same_id_added_identically_is_clean() {
    let base = scene(2, &[(1, None, &[])]);
    let added = scene(3, &[(1, None, &[]), (2, None, &[("tag", "text:\"same\"")])]);
    let result = merge(&base, &added, &added, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 1);
    assert_eq!(result.applied_from_theirs, 1);
    assert_eq!(result.scene.to_text(), added.to_text());
}

#[test]
fn parent_conflict_resolves_by_preference() {
    let base = scene(4, &[(1, None, &[]), (2, None, &[]), (3, Some(1), &[])]);
    let ours = scene(4, &[(1, None, &[]), (2, None, &[]), (3, Some(2), &[])]);
    let theirs = scene(4, &[(1, None, &[]), (2, None, &[]), (3, None, &[])]);
    let expected = MergeConflict {
        entity: eid(3),
        kind: MergeConflictKind::Parent {
            entity: eid(3),
            base: Some(eid(1)),
            ours: Some(eid(2)),
            theirs: None,
        },
    };

    let unresolved = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(unresolved.conflicts, vec![expected.clone()]);
    assert_eq!(unresolved.scene.to_text(), ours.to_text());
    assert_eq!(unresolved.scene.children(eid(2)), &[eid(3)]);
    assert!(unresolved.scene.children(eid(1)).is_empty());
    assert_eq!(unresolved.applied_from_ours, 1);

    let prefer_ours = merge(&base, &ours, &theirs, MergePreference::Ours);
    assert_eq!(prefer_ours.conflicts, vec![expected.clone()]);
    assert_eq!(prefer_ours.scene.to_text(), ours.to_text());

    let prefer_theirs = merge(&base, &ours, &theirs, MergePreference::Theirs);
    assert_eq!(prefer_theirs.conflicts, vec![expected]);
    assert_eq!(prefer_theirs.scene.to_text(), theirs.to_text());
    assert_eq!(prefer_theirs.scene.parent(eid(3)), None);
    assert_eq!(prefer_theirs.scene.roots(), vec![eid(1), eid(2), eid(3)]);
    assert_eq!(prefer_theirs.applied_from_theirs, 1);
}

#[test]
fn single_side_reparent_is_clean_and_rebuilds_children() {
    let base = scene(
        5,
        &[
            (1, None, &[]),
            (2, None, &[]),
            (3, Some(1), &[]),
            (4, None, &[("tag", "text:\"x\"")]),
        ],
    );
    let ours = scene(
        5,
        &[
            (1, None, &[]),
            (2, None, &[]),
            (3, Some(2), &[]),
            (4, None, &[("tag", "text:\"x\"")]),
        ],
    );
    let theirs = scene(
        5,
        &[
            (1, None, &[]),
            (2, None, &[]),
            (3, Some(1), &[]),
            (4, None, &[("tag", "text:\"y\"")]),
        ],
    );
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 1);
    assert_eq!(result.applied_from_theirs, 1);
    let expected = scene(
        5,
        &[
            (1, None, &[]),
            (2, None, &[]),
            (3, Some(2), &[]),
            (4, None, &[("tag", "text:\"y\"")]),
        ],
    );
    assert_eq!(result.scene.to_text(), expected.to_text());
    assert!(result.scene.children(eid(1)).is_empty());
    assert_eq!(result.scene.children(eid(2)), &[eid(3)]);
}

#[test]
fn both_sides_adding_children_under_same_parent_merges_order() {
    let base = scene(2, &[(1, None, &[])]);
    let ours = scene(3, &[(1, None, &[]), (2, Some(1), &[("n", "text:\"o\"")])]);
    let theirs = scene(4, &[(1, None, &[]), (3, Some(1), &[("n", "text:\"t\"")])]);
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 1);
    assert_eq!(result.applied_from_theirs, 1);
    assert_eq!(result.scene.children(eid(1)), &[eid(2), eid(3)]);
    let expected = scene(
        4,
        &[
            (1, None, &[]),
            (2, Some(1), &[("n", "text:\"o\"")]),
            (3, Some(1), &[("n", "text:\"t\"")]),
        ],
    );
    assert_eq!(result.scene.to_text(), expected.to_text());
}

#[test]
fn children_order_is_deterministic_when_one_side_reorders() {
    let base = scene(4, &[(1, None, &[]), (2, Some(1), &[]), (3, Some(1), &[])]);
    assert_eq!(base.children(eid(1)), &[eid(2), eid(3)]);
    let mut ours = base.clone();
    ours.set_parent(eid(2), None).unwrap();
    ours.set_parent(eid(2), Some(eid(1))).unwrap();
    assert_eq!(ours.children(eid(1)), &[eid(3), eid(2)]);
    let theirs = base.clone();

    for preference in [
        MergePreference::Unresolved,
        MergePreference::Ours,
        MergePreference::Theirs,
    ] {
        let result = merge(&base, &ours, &theirs, preference);
        assert!(result.conflicts.is_empty());
        assert_eq!(
            result.scene.children(eid(1)),
            &[eid(3), eid(2)],
            "ours' order comes first and theirs adds nothing new"
        );
        assert_eq!(result.scene.to_text(), ours.to_text());
    }
}

#[test]
fn cross_side_reparenting_cycle_is_detached_and_reported() {
    let base = scene(3, &[(1, None, &[]), (2, None, &[])]);
    let ours = scene(3, &[(1, Some(2), &[]), (2, None, &[])]);
    let theirs = scene(3, &[(1, None, &[]), (2, Some(1), &[])]);
    let expected_conflict = MergeConflict {
        entity: eid(2),
        kind: MergeConflictKind::ParentCycle {
            entity: eid(2),
            cycle: vec![eid(1), eid(2)],
        },
    };
    // after detaching the largest id (2): 1 stays under 2, 2 becomes a root
    let expected = scene(3, &[(1, Some(2), &[]), (2, None, &[])]);

    for preference in [
        MergePreference::Unresolved,
        MergePreference::Ours,
        MergePreference::Theirs,
    ] {
        let result = merge(&base, &ours, &theirs, preference);
        assert_eq!(result.conflicts, vec![expected_conflict.clone()]);
        assert_eq!(result.scene.to_text(), expected.to_text());
        assert_eq!(result.scene.parent(eid(2)), None);
        assert_eq!(result.scene.children(eid(2)), &[eid(1)]);
        // the repaired scene is a valid scene text roundtrip
        let reparsed = Scene::from_text(&result.scene.to_text()).unwrap();
        assert_eq!(reparsed.to_text(), result.scene.to_text());
    }
}

#[test]
fn kept_child_of_deleted_parent_becomes_a_root() {
    let base = scene(
        3,
        &[
            (1, None, &[("tag", "text:\"p\"")]),
            (2, Some(1), &[("tag", "text:\"c\"")]),
        ],
    );
    let ours = scene(3, &[]);
    let theirs = scene(
        3,
        &[
            (1, None, &[("tag", "text:\"p\"")]),
            (2, Some(1), &[("tag", "text:\"c2\"")]),
        ],
    );

    let unresolved = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(
        unresolved.conflicts,
        vec![MergeConflict {
            entity: eid(2),
            kind: MergeConflictKind::EntityPresence {
                entity: eid(2),
                base_exists: true,
                ours_exists: false,
                theirs_exists: true,
            },
        }]
    );
    assert!(unresolved.scene.is_empty());
    assert_eq!(unresolved.applied_from_ours, 2);

    let prefer_theirs = merge(&base, &ours, &theirs, MergePreference::Theirs);
    assert_eq!(prefer_theirs.conflicts.len(), 1);
    assert_eq!(prefer_theirs.scene.entities(), vec![eid(2)]);
    assert_eq!(
        prefer_theirs.scene.parent(eid(2)),
        None,
        "the deleted parent cannot be referenced, so the kept child becomes a root"
    );
    assert_eq!(prefer_theirs.scene.roots(), vec![eid(2)]);
    assert!(prefer_theirs.scene.children(eid(1)).is_empty());
    assert_eq!(prefer_theirs.applied_from_ours, 1);
    assert_eq!(prefer_theirs.applied_from_theirs, 1);
    let expected = scene(3, &[(2, None, &[("tag", "text:\"c2\"")])]);
    assert_eq!(prefer_theirs.scene.to_text(), expected.to_text());
}

#[test]
fn next_id_is_the_maximum_of_inputs_and_above_merged_ids() {
    let base = scene(10, &[]);
    let ours = scene(12, &[(10, None, &[])]);
    let theirs = scene(15, &[(14, None, &[])]);
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.scene.entities(), vec![eid(10), eid(14)]);
    assert_eq!(result.scene.next_id(), 15);
    assert_eq!(result.applied_from_ours, 1);
    assert_eq!(result.applied_from_theirs, 1);

    // a larger base next_id wins over every used id
    let base = scene(20, &[]);
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(result.scene.next_id(), 20);
}

#[test]
fn empty_scenes_merge_to_an_empty_scene() {
    let empty = Scene::new();
    let result = merge(&empty, &empty, &empty, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 0);
    assert_eq!(result.applied_from_theirs, 0);
    assert!(result.scene.is_empty());
    assert_eq!(result.scene.next_id(), 1);
    assert_eq!(result.scene.to_text(), empty.to_text());
}

#[test]
fn three_way_identical_scenes_merge_clean_with_zero_counts() {
    let base = scene(
        5,
        &[
            (1, None, &[("tag", "text:\"a\""), ("v", "vec3i(1,2,3)")]),
            (2, Some(1), &[("m", "map{\"k\":int:1}")]),
            (4, None, &[("f", "float:1.5")]),
        ],
    );
    let ours = base.clone();
    let theirs = base.clone();
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.applied_from_ours, 0);
    assert_eq!(result.applied_from_theirs, 0);
    assert_eq!(result.scene.to_text(), base.to_text());
}

#[test]
fn merge_is_deterministic_roundtrips_text_and_never_changes_inputs() {
    let base = scene(
        4,
        &[
            (1, None, &[("a", "int:1"), ("b", "int:1"), ("c", "int:1")]),
            (2, None, &[("n", "text:\"x\"")]),
            (3, None, &[]),
        ],
    );
    let ours = scene(
        5,
        &[
            (1, None, &[("a", "int:2"), ("c", "int:1"), ("d", "int:4")]),
            (2, None, &[("n", "text:\"y\"")]),
            (3, Some(2), &[]),
            (4, None, &[("tag", "text:\"new\"")]),
        ],
    );
    let theirs = scene(
        6,
        &[
            (1, None, &[("a", "int:3"), ("b", "int:1"), ("c", "int:3")]),
            (2, None, &[("n", "text:\"x\"")]),
            (3, None, &[]),
            (5, None, &[("tag", "text:\"theirs\"")]),
        ],
    );
    let texts_before = (base.to_text(), ours.to_text(), theirs.to_text());

    for preference in [
        MergePreference::Unresolved,
        MergePreference::Ours,
        MergePreference::Theirs,
    ] {
        let first = merge(&base, &ours, &theirs, preference);
        let second = merge(&base, &ours, &theirs, preference);
        assert_eq!(first, second, "merge must be deterministic");
        // component "a" conflicts, entity 3's parent resolves from ours (theirs unchanged)
        assert_eq!(first.conflicts.len(), 1);
        assert!(matches!(
            first.conflicts[0].kind,
            MergeConflictKind::Component { .. }
        ));
        let merged_text = first.scene.to_text();
        assert!(merged_text.ends_with('\n'));
        let reparsed = Scene::from_text(&merged_text).unwrap();
        assert_eq!(
            reparsed.to_text(),
            merged_text,
            "merged text must roundtrip"
        );
        // the resolved scene reports the expected components
        let expected_a = match preference {
            MergePreference::Theirs => ComponentValue::Int(3),
            MergePreference::Ours | MergePreference::Unresolved => ComponentValue::Int(2),
        };
        assert_eq!(
            first.scene.get_component(eid(1), "a").unwrap(),
            Some(&expected_a)
        );
        assert_eq!(
            first.scene.get_component(eid(1), "c").unwrap(),
            Some(&ComponentValue::Int(3))
        );
        assert_eq!(
            first.scene.get_component(eid(1), "b").unwrap(),
            None,
            "ours removed b and theirs left it unchanged"
        );
        assert_eq!(
            first.scene.get_component(eid(1), "d").unwrap(),
            Some(&ComponentValue::Int(4))
        );
        assert_eq!(first.scene.parent(eid(3)), Some(eid(2)));
        assert_eq!(
            first.scene.get_component(eid(2), "n").unwrap(),
            Some(&text("y"))
        );
        assert_eq!(
            first.scene.get_component(eid(4), "tag").unwrap(),
            Some(&text("new"))
        );
        assert_eq!(
            first.scene.get_component(eid(5), "tag").unwrap(),
            Some(&text("theirs"))
        );
        assert_eq!(first.scene.next_id(), 6);
    }

    assert_eq!(
        (base.to_text(), ours.to_text(), theirs.to_text()),
        texts_before,
        "merging must not modify its inputs"
    );
}

#[test]
fn conflict_list_order_is_stable_across_entities_and_kinds() {
    let base = scene(
        5,
        &[
            (1, None, &[("a", "int:1"), ("b", "int:1")]),
            (2, None, &[("tag", "text:\"base\"")]),
            (3, None, &[]),
            (4, None, &[]),
        ],
    );
    let ours = scene(
        5,
        &[
            (1, Some(3), &[("a", "int:2"), ("b", "int:2")]),
            (3, None, &[]),
            (4, None, &[]),
        ],
    );
    let theirs = scene(
        5,
        &[
            (1, Some(4), &[("a", "int:3"), ("b", "int:3")]),
            (2, None, &[("tag", "text:\"theirs\"")]),
            (3, None, &[]),
            (4, None, &[]),
        ],
    );
    let result = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(result.conflicts.len(), 4);

    // entity 1: parent conflict first, then components in ascending name order
    assert_eq!(
        result.conflicts[0],
        MergeConflict {
            entity: eid(1),
            kind: MergeConflictKind::Parent {
                entity: eid(1),
                base: None,
                ours: Some(eid(3)),
                theirs: Some(eid(4)),
            },
        }
    );
    match &result.conflicts[1].kind {
        MergeConflictKind::Component {
            entity, component, ..
        } => {
            assert_eq!(*entity, eid(1));
            assert_eq!(component, "a");
        }
        other => panic!("expected component conflict, got {other:?}"),
    }
    match &result.conflicts[2].kind {
        MergeConflictKind::Component {
            entity, component, ..
        } => {
            assert_eq!(*entity, eid(1));
            assert_eq!(component, "b");
        }
        other => panic!("expected component conflict, got {other:?}"),
    }
    // entity 2's deletion-vs-modification conflict comes after entity 1's conflicts
    assert_eq!(
        result.conflicts[3],
        MergeConflict {
            entity: eid(2),
            kind: MergeConflictKind::EntityPresence {
                entity: eid(2),
                base_exists: true,
                ours_exists: false,
                theirs_exists: true,
            },
        }
    );

    // unresolved keeps every ours value
    assert_eq!(result.scene.parent(eid(1)), Some(eid(3)));
    assert_eq!(
        result.scene.get_component(eid(1), "a").unwrap(),
        Some(&int(2))
    );
    assert_eq!(
        result.scene.get_component(eid(1), "b").unwrap(),
        Some(&int(2))
    );
    assert!(!result.scene.contains(eid(2)));
    assert!(result.scene.children(eid(3)).contains(&eid(1)));

    // repeating the merge yields the exact same conflict list
    let again = merge(&base, &ours, &theirs, MergePreference::Unresolved);
    assert_eq!(again.conflicts, result.conflicts);
}

#[test]
fn diff_scenes_counts_structural_changes() {
    let old = scene(
        6,
        &[
            (1, None, &[("a", "int:1"), ("b", "int:1"), ("c", "int:1")]),
            (2, None, &[]),
            (3, Some(2), &[]),
            (5, None, &[]),
        ],
    );
    let new = scene(
        6,
        &[
            (
                1,
                Some(2),
                &[("a", "int:2"), ("b", "int:1"), ("d", "int:9")],
            ),
            (2, None, &[]),
            (3, None, &[("n", "text:\"x\"")]),
            (4, None, &[]),
        ],
    );
    let diff = diff_scenes(&old, &new);
    assert_eq!(
        diff,
        SceneDiff {
            entities_added: 1,
            entities_removed: 1,
            components_added: 2,
            components_modified: 1,
            components_removed: 1,
            parent_changes: 2,
        }
    );
    assert!(!diff.is_empty());
    assert_eq!(
        diff.to_string(),
        "entities_added=1 entities_removed=1 components_added=2 components_modified=1 components_removed=1 parent_changes=2"
    );

    let same = diff_scenes(&old, &old);
    assert_eq!(same, SceneDiff::default());
    assert!(same.is_empty());
    assert_eq!(
        same.to_string(),
        "entities_added=0 entities_removed=0 components_added=0 components_modified=0 components_removed=0 parent_changes=0"
    );
}
