//! Unified `trit-scene` diff/patch and patch-based merge API.

mod common;

use common::{eid, int, scene_with, text};
use trit_editor::{
    apply_scene_patch, diff_scenes, merge_scenes, merge_scenes_via_patch, scene_patch,
    MergeConflictKind, MergePreference, ScenePatch,
};
use trit_scene::{ComponentValue, Scene, SceneError, Transform};

fn rich_old_scene() -> Scene {
    let mut scene = scene_with(&[
        (Some("a"), &[("v", int(1)), ("gone", int(1))]),
        (Some("b"), &[("tag", text("b"))]),
        (Some("doomed"), &[]),
    ]);
    scene.set_parent(eid(2), Some(eid(1))).unwrap();
    scene
}

fn rich_new_scene() -> Scene {
    let mut scene = scene_with(&[
        (
            Some("a"),
            &[("v", int(2)), ("added", ComponentValue::Bool(true))],
        ),
        (Some("b"), &[("tag", text("b"))]),
    ]);
    // Skip id 3 (the entity despawned from the old scene): spawn a placeholder
    // at id 3, spawn the new entity at id 4, then remove the placeholder.
    let placeholder = scene.spawn();
    assert_eq!(placeholder, eid(3));
    let c = scene.spawn_named("c").unwrap();
    assert_eq!(c, eid(4));
    assert!(scene.despawn(placeholder));
    scene.set_component(c, "speed", int(3)).unwrap();
    scene.set_parent(eid(2), None).unwrap();
    scene
        .set_transform(eid(4), Transform::from_translation([1, 2, 3]))
        .unwrap();
    scene
}

#[test]
fn scene_patch_roundtrips_through_apply_text_and_conflict_checks() {
    let old = rich_old_scene();
    let new = rich_new_scene();
    let patch = scene_patch(&old, &new);
    assert_eq!(patch, trit_scene::diff_scenes(&old, &new));
    assert!(!patch.is_empty());
    assert!(patch.to_text().starts_with("trit-scene-diff 1\n"));
    let summary = patch.summary();
    assert_eq!(summary.spawned, 1);
    assert_eq!(summary.despawned, 1);
    assert!(summary.components_modified >= 1);
    assert!(summary.components_added >= 2);
    assert!(summary.components_removed >= 1);
    assert!(summary.reparented >= 1);

    // applying to a clone of old reproduces new byte for byte
    let mut applied = old.clone();
    apply_scene_patch(&mut applied, &patch).unwrap();
    assert_eq!(applied.to_text(), new.to_text());

    // serialized `trit-scene-diff 1` text parses back and applies identically
    let text = patch.to_text();
    let parsed = ScenePatch::from_text(&text).unwrap();
    assert_eq!(parsed, patch);
    let mut applied_from_text = old.clone();
    applied_from_text.apply_patch(&parsed).unwrap();
    assert_eq!(applied_from_text.to_text(), new.to_text());

    // empty patch applies to an identical scene and conflicts elsewhere
    let empty = scene_patch(&old, &old);
    assert!(empty.is_empty());
    let mut same = old.clone();
    apply_scene_patch(&mut same, &empty).unwrap();
    assert_eq!(same.to_text(), old.to_text());
    let mut other = new.clone();
    let before = other.to_text();
    assert_eq!(
        apply_scene_patch(&mut other, &patch),
        Err(SceneError::DiffConflict)
    );
    assert_eq!(
        other.to_text(),
        before,
        "a conflicting patch changes nothing"
    );
    assert_eq!(
        apply_scene_patch(&mut other, &empty),
        Err(SceneError::DiffConflict)
    );
    assert_eq!(other.to_text(), before);
}

#[test]
fn legacy_diff_counts_agree_with_patch_summary_for_shared_entities() {
    let mut old = scene_with(&[
        (Some("a"), &[("v", int(1)), ("gone", int(1))]),
        (Some("b"), &[]),
        (Some("c"), &[]),
    ]);
    old.set_parent(eid(2), Some(eid(1))).unwrap();
    let mut new = scene_with(&[
        (
            Some("a"),
            &[("v", int(2)), ("added", ComponentValue::Bool(true))],
        ),
        (Some("b"), &[("tag", text("b"))]),
        (Some("c"), &[]),
    ]);
    new.set_parent(eid(2), None).unwrap();
    new.set_parent(eid(3), Some(eid(1))).unwrap();

    let legacy = diff_scenes(&old, &new);
    let summary = scene_patch(&old, &new).summary();
    assert_eq!(legacy.entities_added, summary.spawned);
    assert_eq!(legacy.entities_removed, summary.despawned);
    assert_eq!(legacy.components_added, summary.components_added);
    assert_eq!(legacy.components_modified, summary.components_modified);
    assert_eq!(legacy.components_removed, summary.components_removed);
    assert_eq!(legacy.parent_changes, summary.reparented);
    assert_eq!(legacy.entities_added, 0);
    assert_eq!(legacy.entities_removed, 0);
    assert_eq!(legacy.parent_changes, 2);
    assert_eq!(legacy.components_added, 2);
    assert_eq!(legacy.components_modified, 1);
    assert_eq!(legacy.components_removed, 1);
}

#[test]
fn merge_via_patch_clean_merge_matches_apply_patch_relationships() {
    let base = scene_with(&[
        (Some("e1"), &[("a", int(1)), ("b", int(1))]),
        (Some("e2"), &[("n", text("x"))]),
    ]);
    let ours = scene_with(&[
        (Some("e1"), &[("a", int(2)), ("b", int(1))]),
        (Some("e2"), &[("n", text("x"))]),
    ]);
    let theirs = scene_with(&[
        (Some("e1"), &[("a", int(1)), ("b", int(1))]),
        (Some("e2"), &[("n", text("y"))]),
    ]);

    let direct = merge_scenes(&base, &ours, &theirs, MergePreference::Unresolved).unwrap();
    let via = merge_scenes_via_patch(&base, &ours, &theirs, MergePreference::Unresolved).unwrap();
    assert_eq!(via.merge, direct);
    assert!(via.merge.conflicts.is_empty());
    assert_eq!(via.merge.applied_from_ours, 1);
    assert_eq!(via.merge.applied_from_theirs, 1);
    assert!(via.patch.to_text().starts_with("trit-scene-diff 1\n"));

    // ours -> merged patch reproduces the merged scene from ours
    let mut from_ours = ours.clone();
    apply_scene_patch(&mut from_ours, &via.patch).unwrap();
    assert_eq!(from_ours.to_text(), via.merge.scene.to_text());
    let parsed = ScenePatch::from_text(&via.patch.to_text()).unwrap();
    let mut from_ours_text = ours.clone();
    apply_scene_patch(&mut from_ours_text, &parsed).unwrap();
    assert_eq!(from_ours_text.to_text(), via.merge.scene.to_text());

    // base -> merged patch reproduces the merged scene from base
    let base_to_merged = scene_patch(&base, &via.merge.scene);
    let mut from_base = base.clone();
    apply_scene_patch(&mut from_base, &base_to_merged).unwrap();
    assert_eq!(from_base.to_text(), via.merge.scene.to_text());

    // base -> ours patch applied to base yields ours
    let base_to_ours = scene_patch(&base, &ours);
    let mut ours_from_base = base.clone();
    apply_scene_patch(&mut ours_from_base, &base_to_ours).unwrap();
    assert_eq!(ours_from_base.to_text(), ours.to_text());

    // the merged scene keeps both one-sided changes
    assert_eq!(
        via.merge.scene.get_component(eid(1), "a").unwrap(),
        Some(&int(2))
    );
    assert_eq!(
        via.merge.scene.get_component(eid(2), "n").unwrap(),
        Some(&text("y"))
    );
}

#[test]
fn merge_via_patch_handles_conflicts_for_every_preference() {
    let base = scene_with(&[(Some("e"), &[("tag", text("a"))])]);
    let ours = scene_with(&[(Some("e"), &[("tag", text("b"))])]);
    let theirs = scene_with(&[(Some("e"), &[("tag", text("c"))])]);

    for preference in [
        MergePreference::Unresolved,
        MergePreference::Ours,
        MergePreference::Theirs,
    ] {
        let direct = merge_scenes(&base, &ours, &theirs, preference).unwrap();
        let via = merge_scenes_via_patch(&base, &ours, &theirs, preference).unwrap();
        assert_eq!(via.merge, direct);
        assert_eq!(via.merge.conflicts.len(), 1);
        assert!(matches!(
            &via.merge.conflicts[0].kind,
            MergeConflictKind::Component { component, .. } if component == "tag"
        ));
        let mut reproduced = ours.clone();
        apply_scene_patch(&mut reproduced, &via.patch).unwrap();
        assert_eq!(reproduced.to_text(), via.merge.scene.to_text());
        let expected = match preference {
            MergePreference::Theirs => text("c"),
            MergePreference::Ours | MergePreference::Unresolved => text("b"),
        };
        assert_eq!(
            via.merge.scene.get_component(eid(1), "tag").unwrap(),
            Some(&expected)
        );
    }

    // a presence conflict resolved toward theirs produces a non-empty patch
    let base = scene_with(&[(Some("keep"), &[]), (Some("e"), &[("tag", text("a"))])]);
    let ours = scene_with(&[(Some("keep"), &[])]);
    let theirs = scene_with(&[(Some("keep"), &[]), (Some("e"), &[("tag", text("b"))])]);
    let via = merge_scenes_via_patch(&base, &ours, &theirs, MergePreference::Theirs).unwrap();
    assert_eq!(via.merge.conflicts.len(), 1);
    assert!(matches!(
        via.merge.conflicts[0].kind,
        MergeConflictKind::EntityPresence { .. }
    ));
    assert!(!via.patch.is_empty());
    let mut reproduced = ours.clone();
    apply_scene_patch(&mut reproduced, &via.patch).unwrap();
    assert_eq!(reproduced.to_text(), via.merge.scene.to_text());
    assert_eq!(
        via.merge.scene.get_component(eid(2), "tag").unwrap(),
        Some(&text("b"))
    );
    let mut from_base = base.clone();
    apply_scene_patch(&mut from_base, &scene_patch(&base, &via.merge.scene)).unwrap();
    assert_eq!(from_base.to_text(), via.merge.scene.to_text());

    // unresolved presence conflict keeps ours (deleted) and still round-trips
    let via = merge_scenes_via_patch(&base, &ours, &theirs, MergePreference::Unresolved).unwrap();
    assert_eq!(via.merge.conflicts.len(), 1);
    assert!(!via.merge.scene.contains(eid(2)));
    let mut reproduced = ours.clone();
    apply_scene_patch(&mut reproduced, &via.patch).unwrap();
    assert_eq!(reproduced.to_text(), via.merge.scene.to_text());
}

#[test]
fn merge_via_patch_clone_and_equality_are_structural() {
    let base = scene_with(&[(Some("a"), &[])]);
    let ours = scene_with(&[(Some("a"), &[("x", int(1))])]);
    let theirs = scene_with(&[(Some("a"), &[("y", int(2))])]);
    let first = merge_scenes_via_patch(&base, &ours, &theirs, MergePreference::Unresolved).unwrap();
    let second =
        merge_scenes_via_patch(&base, &ours, &theirs, MergePreference::Unresolved).unwrap();
    assert_eq!(first, second);
    let cloned = first.clone();
    assert_eq!(cloned, first);
    assert!(!first.patch.is_empty());
    let mut reproduced = ours.clone();
    apply_scene_patch(&mut reproduced, &cloned.patch).unwrap();
    assert_eq!(reproduced.to_text(), cloned.merge.scene.to_text());
    assert_eq!(
        first.merge.scene.get_component(eid(1), "x").unwrap(),
        Some(&int(1))
    );
    assert_eq!(
        first.merge.scene.get_component(eid(1), "y").unwrap(),
        Some(&int(2))
    );
    let debug = format!("{first:?}");
    assert!(debug.contains("SceneMergePatchResult"));
}
