use std::collections::BTreeMap;
use trit_scene::{
    apply_patch, diff_scenes, ComponentValue, EntityId, Scene, SceneDiff, SceneDiffSummary,
    SceneError, SceneLimits, SceneOp, Transform, MAX_TEXT_BYTES,
};

fn text_value(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

fn int(value: i64) -> ComponentValue {
    ComponentValue::Int(value)
}

/// A deferred mutation applied to a scene inside a roundtrip test.
type SceneStep = Box<dyn Fn(&mut Scene)>;

/// The rich diff scenario used by several tests:
///
/// Old: 1 root("root") <- 2 "a" (hp 10, obsolete), <- 3 "b" (hp 2) <- 4 "g";
///      5 "gone" root; 6 "keep" root. next_id 7.
/// New: 1 root("root") + visible false; 2 "a" (hp 11, obsolete removed);
///      3 "b" (hp 2, tag "x") <- 6 "keep"; 4 "g" now under 1;
///      7 "new" root; 5 despawned. Children(1) = [3, 2, 4]. next_id 8.
fn rich_pair() -> (Scene, Scene) {
    let mut old = Scene::new();
    let e1 = old.spawn_named("root").unwrap();
    let e2 = old.spawn_named("a").unwrap();
    let e3 = old.spawn_named("b").unwrap();
    let e4 = old.spawn_named("g").unwrap();
    let e5 = old.spawn_named("gone").unwrap();
    let e6 = old.spawn_named("keep").unwrap();
    old.set_parent(e2, Some(e1)).unwrap();
    old.set_parent(e3, Some(e1)).unwrap();
    old.set_parent(e4, Some(e3)).unwrap();
    old.set_component(e2, "hp", int(10)).unwrap();
    old.set_component(e2, "obsolete", ComponentValue::Bool(true))
        .unwrap();
    old.set_component(e3, "hp", int(2)).unwrap();
    assert_eq!(old.next_id(), 7);
    assert_eq!(
        (e1, e2, e3, e4, e5, e6),
        (
            EntityId(1),
            EntityId(2),
            EntityId(3),
            EntityId(4),
            EntityId(5),
            EntityId(6)
        )
    );

    let mut new = Scene::new();
    let n1 = new.spawn_named("root").unwrap();
    new.spawn_named("a").unwrap();
    let n3 = new.spawn_named("b").unwrap();
    let n4 = new.spawn_named("g").unwrap();
    let n5 = new.spawn_named("gone").unwrap();
    let n6 = new.spawn_named("keep").unwrap();
    let n7 = new.spawn_named("new").unwrap();
    assert_eq!(n7, EntityId(7));
    assert!(new.despawn(n5));
    new.set_component(n1, "visible", ComponentValue::Bool(false))
        .unwrap();
    new.set_component(EntityId(2), "hp", int(11)).unwrap();
    new.set_component(n3, "hp", int(2)).unwrap();
    new.set_component(n3, "tag", text_value("x")).unwrap();
    new.set_parent(n3, Some(n1)).unwrap();
    new.set_parent(EntityId(2), Some(n1)).unwrap();
    new.set_parent(n4, Some(n1)).unwrap();
    new.set_parent(n6, Some(n3)).unwrap();
    assert_eq!(new.next_id(), 8);
    assert_eq!(
        new.entities(),
        vec![
            EntityId(1),
            EntityId(2),
            EntityId(3),
            EntityId(4),
            EntityId(6),
            EntityId(7)
        ]
    );
    (old, new)
}

#[test]
fn empty_and_identical_scenes_produce_no_ops_and_apply_as_noop() {
    let empty_a = Scene::new();
    let empty_b = Scene::new();
    let diff = diff_scenes(&empty_a, &empty_b);
    assert_eq!(diff, empty_a.diff(&empty_b));
    assert!(diff.is_empty());
    assert_eq!(diff.len(), 0);
    assert!(diff.ops().is_empty());
    assert_eq!(diff.base_text(), "trit-scene 1\nnext_id 1\n");
    assert_eq!(diff.summary(), SceneDiffSummary::default());
    assert!(diff.summary().is_empty());
    assert_eq!(diff.summary().total_ops(), 0);
    let mut target = empty_a.clone();
    apply_patch(&mut target, &diff).unwrap();
    assert_eq!(target.to_text(), empty_b.to_text());

    // Identical scenes with queued events: diff is empty, apply keeps events.
    let (old, _) = rich_pair();
    let new = old.clone();
    assert!(old.queued_event_count() > 0);
    let diff = diff_scenes(&old, &new);
    assert!(diff.is_empty());
    assert_eq!(diff.summary(), SceneDiffSummary::default());
    let events_before = old.events();
    let dropped_before = old.dropped_events();
    let mut target = old.clone();
    target.apply_patch(&diff).unwrap();
    assert_eq!(target.to_text(), new.to_text());
    assert_eq!(target.events(), events_before);
    assert_eq!(target.dropped_events(), dropped_before);
    // A scene with identical canonical text but a drained event queue is an
    // equally valid base.
    let mut drained = old.clone();
    drained.drain_events().for_each(drop);
    apply_patch(&mut drained, &diff).unwrap();
    assert_eq!(drained.to_text(), new.to_text());
    assert!(drained.events().is_empty());
}

#[test]
fn diff_records_every_operation_kind_with_deterministic_order_and_summary() {
    let (old, new) = rich_pair();
    let diff = diff_scenes(&old, &new);
    let expected_ops = vec![
        SceneOp::Despawn {
            entity: EntityId(5),
        },
        SceneOp::Spawn {
            entity: EntityId(7),
        },
        SceneOp::AddComponent {
            entity: EntityId(1),
            name: "visible".to_owned(),
            value: ComponentValue::Bool(false),
        },
        SceneOp::ModifyComponent {
            entity: EntityId(2),
            name: "hp".to_owned(),
            value: int(11),
        },
        SceneOp::RemoveComponent {
            entity: EntityId(2),
            name: "obsolete".to_owned(),
        },
        SceneOp::AddComponent {
            entity: EntityId(3),
            name: "tag".to_owned(),
            value: text_value("x"),
        },
        SceneOp::AddComponent {
            entity: EntityId(7),
            name: "name".to_owned(),
            value: text_value("new"),
        },
        SceneOp::Reparent {
            entity: EntityId(4),
            parent: Some(EntityId(1)),
        },
        SceneOp::Reparent {
            entity: EntityId(6),
            parent: Some(EntityId(3)),
        },
        SceneOp::SetChildren {
            entity: EntityId(1),
            children: vec![EntityId(3), EntityId(2), EntityId(4)],
        },
        SceneOp::SetNextId { next_id: 8 },
    ];
    assert_eq!(diff.ops(), expected_ops.as_slice());
    assert_eq!(diff.len(), 11);
    assert!(!diff.is_empty());
    assert_eq!(
        diff.ops().iter().map(SceneOp::kind).collect::<Vec<_>>(),
        vec![
            "despawn",
            "spawn",
            "add_component",
            "modify_component",
            "remove_component",
            "add_component",
            "add_component",
            "reparent",
            "reparent",
            "set_children",
            "next_id"
        ]
    );
    let summary = diff.summary();
    assert_eq!(
        summary,
        SceneDiffSummary {
            spawned: 1,
            despawned: 1,
            components_added: 3,
            components_modified: 1,
            components_removed: 1,
            reparented: 2,
            reordered: 1,
            next_id_changed: true,
        }
    );
    assert_eq!(summary.total_ops(), diff.len());
    assert!(!summary.is_empty());

    // Applying reproduces the new scene byte for byte, including next_id,
    // child order and components, and preserves already-queued events.
    let mut applied = old.clone();
    let events_before = applied.events();
    let dropped_before = applied.dropped_events();
    applied.apply_patch(&diff).unwrap();
    assert_eq!(applied.to_text(), new.to_text());
    assert_eq!(applied.next_id(), 8);
    assert_eq!(applied.parent(EntityId(4)), Some(EntityId(1)));
    assert_eq!(applied.parent(EntityId(6)), Some(EntityId(3)));
    assert_eq!(
        applied.children(EntityId(1)),
        &[EntityId(3), EntityId(2), EntityId(4)]
    );
    assert_eq!(applied.children(EntityId(2)), &[] as &[EntityId]);
    assert_eq!(applied.events(), events_before);
    assert_eq!(applied.dropped_events(), dropped_before);
    assert_eq!(applied.limits(), old.limits());
    // Every entity's components match the new scene.
    for id in new.entities() {
        assert_eq!(
            applied.entity(id).unwrap().components(),
            new.entity(id).unwrap().components()
        );
        assert_eq!(applied.parent(id), new.parent(id));
        assert_eq!(applied.children(id), new.children(id));
    }
    // A scene already equal to new produces the empty reverse diff.
    let reverse = diff_scenes(&new, &applied);
    assert!(reverse.is_empty());
}

#[test]
fn diff_apply_covers_renames_reparenting_subtrees_swaps_sparse_ids_and_multi_root() {
    // Sparse ids from a despawn, multiple roots, non-id child order.
    let mut scene = Scene::new();
    let a = scene.spawn_named("a").unwrap();
    let b = scene.spawn_named("b").unwrap();
    let c = scene.spawn_named("c").unwrap();
    let dead = scene.spawn_named("dead").unwrap();
    let e = scene.spawn_named("e").unwrap();
    let f = scene.spawn_named("f").unwrap();
    assert_eq!(
        (a, b, c, e, f),
        (
            EntityId(1),
            EntityId(2),
            EntityId(3),
            EntityId(5),
            EntityId(6)
        )
    );
    assert!(scene.despawn(dead)); // ids 1,2,3,5,6
    scene.set_parent(c, Some(a)).unwrap();
    scene.set_parent(b, Some(a)).unwrap();
    scene.set_parent(e, Some(c)).unwrap();
    scene.set_component(a, "tag", text_value("alpha")).unwrap();
    scene.set_component(c, "tag", text_value("gamma")).unwrap();
    scene
        .set_transform(b, Transform::from_translation([1, 2, 3]))
        .unwrap();
    scene.drain_events().for_each(drop);
    let mut current = scene.clone();

    // Each step mutates `current`; the diff from the snapshot before the step
    // must reproduce the snapshot after it exactly.
    let mut steps: Vec<SceneStep> = vec![
        Box::new(|s| {
            s.set_name(EntityId(1), "a-renamed").unwrap();
        }),
        Box::new(|s| {
            s.set_parent(EntityId(3), Some(EntityId(2))).unwrap();
        }),
        Box::new(|s| {
            s.detach(EntityId(2)).unwrap();
        }),
        Box::new(|s| {
            s.remove_component(EntityId(1), "tag").unwrap();
            s.set_component(EntityId(1), "tag", text_value("alpha-2"))
                .unwrap();
            s.set_component(EntityId(6), "extra", int(-5)).unwrap();
        }),
        Box::new(|s| {
            s.set_transform(EntityId(5), Transform::from_translation([9, 0, 0]))
                .unwrap();
            s.set_visible(EntityId(6), false).unwrap();
        }),
        Box::new(|s| {
            assert!(s.despawn(EntityId(5)));
        }),
        Box::new(|s| {
            let g = s.spawn_named("g").unwrap();
            let h = s.spawn();
            s.set_parent(h, Some(g)).unwrap();
            s.set_component(h, "hp", int(7)).unwrap();
            s.set_parent(g, Some(EntityId(1))).unwrap();
            s.set_parent(EntityId(6), Some(g)).unwrap();
        }),
        Box::new(|s| {
            // Move the old root `a` under `b` (which was detached above),
            // turning the old tree upside down.
            s.set_parent(EntityId(1), Some(EntityId(2))).unwrap();
        }),
    ];
    for (index, step) in steps.iter_mut().enumerate() {
        let old = current.clone();
        step(&mut current);
        assert_ne!(
            old.to_text(),
            current.to_text(),
            "step {index} must change the scene"
        );
        let diff = diff_scenes(&old, &current);
        assert!(!diff.is_empty());
        assert_eq!(diff.len(), diff.summary().total_ops());
        let mut applied = old.clone();
        applied.apply_patch(&diff).unwrap();
        assert_eq!(applied.to_text(), current.to_text(), "step {index}");
        // The parsed diff text behaves identically.
        let parsed = SceneDiff::from_text(&diff.to_text()).unwrap();
        let mut applied_from_text = old.clone();
        apply_patch(&mut applied_from_text, &parsed).unwrap();
        assert_eq!(
            applied_from_text.to_text(),
            current.to_text(),
            "step {index}"
        );
        // Cumulative diff from the original scene also lands on `current`.
        let mut cumulative = scene.clone();
        cumulative
            .apply_patch(&diff_scenes(&scene, &current))
            .unwrap();
        assert_eq!(
            cumulative.to_text(),
            current.to_text(),
            "cumulative {index}"
        );
    }

    // Root/parent swap: old has 1 <- 2, new has 2 <- 1. Applying the
    // ascending-id reparent operations passes through a temporary raw cycle
    // and must still end in the exact target state.
    let mut before = Scene::new();
    let one = before.spawn_named("one").unwrap();
    let two = before.spawn_named("two").unwrap();
    before.set_parent(two, Some(one)).unwrap();
    before.drain_events().for_each(drop);
    let mut after = before.clone();
    after.detach(two).unwrap();
    after.set_parent(one, Some(two)).unwrap();
    assert_eq!(after.children(two), &[one]);
    assert_eq!(after.parent(one), Some(two));
    assert_eq!(after.parent(two), None);
    let diff = diff_scenes(&before, &after);
    assert_eq!(
        diff.ops(),
        &[
            SceneOp::Reparent {
                entity: one,
                parent: Some(two),
            },
            SceneOp::Reparent {
                entity: two,
                parent: None,
            },
        ]
    );
    let mut applied = before.clone();
    applied.apply_patch(&diff).unwrap();
    assert_eq!(applied.to_text(), after.to_text());

    // Empty old / non-empty new and the reverse direction.
    let empty = Scene::new();
    let (rich, _) = rich_pair();
    let mut grown = empty.clone();
    grown.apply_patch(&diff_scenes(&empty, &rich)).unwrap();
    assert_eq!(grown.to_text(), rich.to_text());
    let mut cleared = rich.clone();
    cleared.apply_patch(&diff_scenes(&rich, &empty)).unwrap();
    assert_eq!(cleared.to_text(), empty.to_text());
    assert_eq!(cleared.next_id(), 1);
    assert!(cleared.is_empty());
}

#[test]
fn diff_text_roundtrip_is_byte_identical_and_strictly_parsed() {
    let (old, new) = rich_pair();
    let diff = diff_scenes(&old, &new);
    let text = diff.to_text();
    assert_eq!(text, diff.to_text());
    assert_eq!(text, diff.try_to_text().unwrap());
    assert!(text.starts_with("trit-scene-diff 1\nbase\ntrit-scene 1\n"));
    assert!(text.contains("end_base\ndespawn 5\nspawn 7\n"));
    assert!(text.ends_with("next_id 8\n"));
    // The base block embeds the canonical text of the old scene verbatim.
    let expected_base = format!("base\n{}end_base\n", old.to_text());
    assert!(text.contains(&expected_base));

    let parsed = SceneDiff::from_text(&text).unwrap();
    assert_eq!(parsed, diff);
    assert_eq!(parsed.to_text(), text);
    assert_eq!(parsed.base_text(), old.to_text());
    assert_eq!(parsed.ops(), diff.ops());
    assert_eq!(parsed.summary(), diff.summary());

    // A parsed diff applies to a clone of the source scene.
    let mut target = old.clone();
    target.apply_patch(&parsed).unwrap();
    assert_eq!(target.to_text(), new.to_text());

    // Missing final newline is accepted and canonicalized.
    assert_eq!(
        SceneDiff::from_text(text.strip_suffix('\n').unwrap())
            .unwrap()
            .to_text(),
        text
    );

    // Values with escapes, maps, lists, floats and vec3i survive op text.
    let mut old = Scene::new();
    let id = old.spawn_named("x").unwrap();
    old.set_component(id, "keep", int(1)).unwrap();
    let mut new = old.clone();
    new.set_component(
        id,
        "payload",
        ComponentValue::Map(BTreeMap::from([
            ("q\"k".to_owned(), text_value("line\nbreak ✓")),
            (
                "list".to_owned(),
                ComponentValue::List(vec![ComponentValue::Null]),
            ),
        ])),
    )
    .unwrap();
    new.set_component(id, "f", ComponentValue::Float(-1.5))
        .unwrap();
    new.set_component(id, "v", ComponentValue::Vec3i([1, -2, 3]))
        .unwrap();
    new.set_component(id, "n", ComponentValue::Null).unwrap();
    new.remove_component(id, "keep").unwrap();
    let diff = diff_scenes(&old, &new);
    let text = diff.to_text();
    let parsed = SceneDiff::from_text(&text).unwrap();
    assert_eq!(parsed, diff);
    assert_eq!(parsed.to_text(), text);
    let mut applied = old.clone();
    applied.apply_patch(&parsed).unwrap();
    assert_eq!(applied.to_text(), new.to_text());

    // Empty diff text roundtrips as well.
    let (old, _) = rich_pair();
    let empty = diff_scenes(&old, &old);
    let text = empty.to_text();
    assert!(empty.is_empty());
    assert_eq!(SceneDiff::from_text(&text).unwrap(), empty);
    assert_eq!(
        text,
        format!("trit-scene-diff 1\nbase\n{}end_base\n", old.to_text())
    );
    // A diff clearing the scene to an empty one roundtrips and applies.
    let clear_diff = diff_scenes(&old, &Scene::new());
    let mut blank = old.clone();
    apply_patch(
        &mut blank,
        &SceneDiff::from_text(&clear_diff.to_text()).unwrap(),
    )
    .unwrap();
    assert_eq!(blank.to_text(), Scene::new().to_text());
}

#[test]
fn diff_apply_rejects_conflicting_bases_without_touching_the_scene() {
    let (old, new) = rich_pair();
    let diff = diff_scenes(&old, &new);

    // Every kind of drift makes the base stale.
    let drifts: Vec<SceneStep> = vec![
        Box::new(|s| {
            s.set_name(EntityId(1), "drifted").unwrap();
        }),
        Box::new(|s| {
            s.set_component(EntityId(1), "fresh", int(1)).unwrap();
        }),
        Box::new(|s| {
            s.remove_component(EntityId(3), "hp").unwrap();
        }),
        Box::new(|s| {
            s.detach(EntityId(2)).unwrap();
        }),
        Box::new(|s| {
            let _ = s.spawn_named("intruder").unwrap();
        }),
        Box::new(|s| {
            assert!(s.despawn(EntityId(5)));
        }),
    ];
    for (index, drift) in drifts.iter().enumerate() {
        let mut scene = old.clone();
        drift(&mut scene);
        let before = scene.to_text();
        let events_before = scene.events();
        let next_before = scene.next_id();
        assert_eq!(
            scene.apply_patch(&diff),
            Err(SceneError::DiffConflict),
            "drift {index}"
        );
        assert_eq!(scene.to_text(), before);
        assert_eq!(scene.events(), events_before);
        assert_eq!(scene.next_id(), next_before);
        assert_eq!(
            apply_patch(&mut scene, &diff),
            Err(SceneError::DiffConflict)
        );
        assert_eq!(scene.to_text(), before);
        let rendered = SceneError::DiffConflict.to_string();
        assert!(rendered.contains("diff"));
    }
    // The unmodified clone still accepts the diff.
    let mut good = old.clone();
    good.apply_patch(&diff).unwrap();
    assert_eq!(good.to_text(), new.to_text());

    // A diff for another base is rejected even if the scene is "similar".
    let (other_old, _) = rich_pair();
    let mut other_new = other_old.clone();
    other_new.spawn_named("different").unwrap();
    let other_diff = diff_scenes(&other_old, &other_new);
    let mut scene = old.clone();
    scene
        .set_component(EntityId(6), "differentiator", int(1))
        .unwrap();
    let before = scene.to_text();
    assert_eq!(
        scene.apply_patch(&other_diff),
        Err(SceneError::DiffConflict)
    );
    assert_eq!(scene.to_text(), before);

    // An empty diff is still tied to its base.
    let empty_diff = diff_scenes(&old, &old);
    assert!(empty_diff.is_empty());
    let mut drifted = old.clone();
    drifted.set_name(EntityId(6), "drifted").unwrap();
    let before = drifted.to_text();
    assert_eq!(
        drifted.apply_patch(&empty_diff),
        Err(SceneError::DiffConflict)
    );
    assert_eq!(drifted.to_text(), before);
}

#[test]
fn diff_bad_text_and_inapplicable_patches_are_rejected() {
    let mut base_scene = Scene::new();
    let _ = base_scene.spawn(); // single entity 1, next_id 2
    let base_block = format!("base\n{}end_base\n", base_scene.to_text());
    let with_ops = |ops: &str| format!("trit-scene-diff 1\n{base_block}{ops}");

    // Valid header + base with no ops parses as the empty diff.
    let empty = SceneDiff::from_text(&format!("trit-scene-diff 1\n{base_block}")).unwrap();
    assert!(empty.is_empty());
    // Valid op sequences parse and apply to the base.
    let good = with_ops(
        "spawn 2\nadd_component 2 name text:\"child\"\nreparent 2 1\nset_children 1 2\nnext_id 3\n",
    );
    let parsed = SceneDiff::from_text(&good).unwrap();
    assert_eq!(parsed.len(), 5);
    assert_eq!(parsed.to_text(), good);
    let mut applied = base_scene.clone();
    applied.apply_patch(&parsed).unwrap();
    assert_eq!(applied.len(), 2);
    assert_eq!(applied.name(EntityId(2)), Some("child"));
    assert_eq!(applied.parent(EntityId(2)), Some(EntityId(1)));
    assert_eq!(applied.children(EntityId(1)), &[EntityId(2)]);
    assert_eq!(applied.next_id(), 3);
    // Multiple compatible ops on one component.
    let multi = with_ops("add_component 1 a int:1\nmodify_component 1 a int:2\n");
    let parsed = SceneDiff::from_text(&multi).unwrap();
    let mut applied = base_scene.clone();
    applied.apply_patch(&parsed).unwrap();
    assert_eq!(
        applied.get_component(EntityId(1), "a").unwrap(),
        Some(&int(2))
    );

    // Header / structure failures.
    for bad in [
        String::new(),
        "\n".to_owned(),
        "trit-scene-diff 2\n".to_owned(),
        "trit-scene 1\n".to_owned(),
        format!("trit-scene-diff 2\n{base_block}"),
    ] {
        assert!(SceneDiff::from_text(&bad).is_err(), "{bad:?}");
    }
    assert!(SceneDiff::from_text("trit-scene-diff 1\n").is_err());
    assert!(SceneDiff::from_text("trit-scene-diff 1\nnot_base\n").is_err());
    assert!(SceneDiff::from_text(&format!("trit-scene-diff 1\n{base_block}")).is_ok());
    // Missing end_base, empty base, invalid base scene, non-canonical base.
    assert!(SceneDiff::from_text("trit-scene-diff 1\nbase\ntrit-scene 1\nnext_id 1\n").is_err());
    assert!(SceneDiff::from_text("trit-scene-diff 1\nbase\nend_base\n").is_err());
    assert!(SceneDiff::from_text("trit-scene-diff 1\nbase\ngarbage\nend_base\n").is_err());
    let non_canonical = "trit-scene-diff 1\nbase\ntrit-scene 1\nnext_id 2\nentity 1\nparent none\nchildren\ncomponent b int:2\ncomponent a int:1\nend\nend_base\n";
    assert!(SceneDiff::from_text(non_canonical).is_err());
    // Trailing data, blank lines, raw carriage returns.
    assert!(SceneDiff::from_text(&with_ops("bogus 1\n")).is_err());
    assert!(SceneDiff::from_text(&with_ops("spawn 2\n\n")).is_err());
    assert!(SceneDiff::from_text(&with_ops("spawn 2\ntrailing\n")).is_err());
    assert!(SceneDiff::from_text(&good.replace('\n', "\r\n")).is_err());
    // The double `end_base` is not accepted as an op either.
    assert!(SceneDiff::from_text(&with_ops("end_base\n")).is_err());

    // Malformed op lines.
    for ops in [
        "spawn\n",
        "spawn \n",
        "spawn 0\n",
        "spawn 01\n",
        "spawn +2\n",
        "spawn -1\n",
        "spawn 2 extra\n",
        "spawn 99999999999999999999999\n",
        "despawn 0\n",
        "despawn\n",
        "despawn 1 2\n",
        "add_component\n",
        "add_component 1\n",
        "add_component 1 a\n",
        "add_component 1 a \n",
        "add_component 1  int:1\n",
        "add_component 1 Bad int:1\n",
        "add_component 1 a nope\n",
        "add_component 1 a int:01\n",
        "add_component 1 a text:\"unterminated\n",
        "add_component 0 a int:1\n",
        "modify_component 1\n",
        "modify_component 1 a\n",
        "modify_component 1 a int:1 extra\n",
        "remove_component\n",
        "remove_component 1\n",
        "remove_component 1 a extra\n",
        "remove_component 1 Bad\n",
        "reparent\n",
        "reparent 1\n",
        "reparent 1 none extra\n",
        "reparent 1 01\n",
        "reparent 1 0\n",
        "reparent 0 none\n",
        "set_children\n",
        "set_children 1 \n",
        "set_children 1  2\n",
        "set_children 1 0\n",
        "set_children 1 01\n",
        "next_id\n",
        "next_id 0\n",
        "next_id 01\n",
        "next_id 2 extra\n",
        "next_id -1\n",
    ] {
        let text = with_ops(ops);
        assert!(
            SceneDiff::from_text(&text).is_err(),
            "expected rejection for ops {ops:?}"
        );
    }

    // Well-formed ops that cannot apply to the base are rejected by the dry run.
    for ops in [
        "spawn 1\n",                                          // already exists
        "despawn 9\n",                                        // missing
        "despawn 1\ndespawn 1\n",                             // double despawn
        "add_component 9 a int:1\n",                          // missing entity
        "modify_component 1 a int:1\n",                       // no such component
        "remove_component 1 a\n",                             // no such component
        "add_component 1 a int:1\nadd_component 1 a int:2\n", // duplicate add
        "reparent 9 none\n",                                  // missing entity
        "reparent 1 1\n",                                     // self parent
        "reparent 1 9\n",                                     // missing parent
        "set_children 1 2\n",                                 // child does not exist / not a child
        "set_children 1 1\n",                                 // self child
        "spawn 2\nset_children 1 2 2\n",                      // duplicate child
        "next_id 1\n",                                        // must exceed largest id 1
        "spawn 2\nnext_id 2\n",                               // must exceed largest id 2
        "spawn 2\nset_children 1 2\nset_children 1\n",        // second call is not a permutation
    ] {
        let text = with_ops(ops);
        assert!(
            SceneDiff::from_text(&text).is_err(),
            "expected dry-run rejection for ops {ops:?}"
        );
    }

    // Oversized documents are rejected before parsing.
    let huge = "x".repeat(MAX_TEXT_BYTES + 1);
    assert!(matches!(
        SceneDiff::from_text(&huge),
        Err(SceneError::TextTooLarge { bytes, limit })
            if bytes == MAX_TEXT_BYTES + 1 && limit == MAX_TEXT_BYTES
    ));
}

#[test]
fn diff_apply_failure_on_target_limits_is_atomic() {
    // Entity limit: old allows 2 entities, new has 3.
    let mut old = Scene::with_limits(SceneLimits {
        max_entities: 2,
        ..SceneLimits::default()
    });
    old.spawn_named("only").unwrap();
    old.drain_events().for_each(drop);
    let before_text = old.to_text();
    let before_next = old.next_id();
    let new = {
        let mut scene = Scene::new();
        scene.spawn_named("only").unwrap();
        scene.spawn_named("two").unwrap();
        scene.spawn_named("three").unwrap();
        scene
    };
    assert_eq!(new.entities(), vec![EntityId(1), EntityId(2), EntityId(3)]);
    let old_baseline = {
        let mut scene = Scene::new();
        scene.spawn_named("only").unwrap();
        scene
    };
    assert_eq!(old.to_text(), old_baseline.to_text());
    let diff = diff_scenes(&old_baseline, &new);
    assert_eq!(
        old.apply_patch(&diff),
        Err(SceneError::LimitExceeded {
            what: "entities",
            limit: 2
        })
    );
    assert_eq!(old.to_text(), before_text);
    assert_eq!(old.next_id(), before_next);
    assert!(old.events().is_empty());

    // Component limit: old allows 1 component per entity, new has 2 on one.
    let mut constrained = Scene::with_limits(SceneLimits {
        max_components_per_entity: 1,
        ..SceneLimits::default()
    });
    let id = constrained.spawn();
    constrained.set_component(id, "a", int(1)).unwrap();
    constrained.drain_events().for_each(drop);
    let before_text = constrained.to_text();
    let before_next = constrained.next_id();
    let base = {
        let mut scene = Scene::new();
        let id = scene.spawn();
        scene.set_component(id, "a", int(1)).unwrap();
        scene
    };
    let mut target = base.clone();
    target.set_component(id, "b", int(2)).unwrap();
    let diff = diff_scenes(&base, &target);
    assert_eq!(
        constrained.apply_patch(&diff),
        Err(SceneError::LimitExceeded {
            what: "components",
            limit: 1
        })
    );
    assert_eq!(constrained.to_text(), before_text);
    assert_eq!(constrained.next_id(), before_next);
    assert!(constrained.events().is_empty());

    // Hierarchy depth: old allows depth 1, new chains 1 -> 2 -> 3 (depth 2).
    let mut shallow = Scene::with_limits(SceneLimits {
        max_hierarchy_depth: 1,
        ..SceneLimits::default()
    });
    let one = shallow.spawn_named("one").unwrap();
    let two = shallow.spawn_named("two").unwrap();
    shallow.set_parent(two, Some(one)).unwrap();
    shallow.drain_events().for_each(drop);
    let before_text = shallow.to_text();
    let before_next = shallow.next_id();
    let base = {
        let mut scene = Scene::new();
        let one = scene.spawn_named("one").unwrap();
        let two = scene.spawn_named("two").unwrap();
        scene.set_parent(two, Some(one)).unwrap();
        scene
    };
    let mut target = base.clone();
    let three = target.spawn_named("three").unwrap();
    target.set_parent(three, Some(two)).unwrap();
    let diff = diff_scenes(&base, &target);
    assert_eq!(
        shallow.apply_patch(&diff),
        Err(SceneError::HierarchyDepthExceeded { limit: 1 })
    );
    assert_eq!(shallow.to_text(), before_text);
    assert_eq!(shallow.next_id(), before_next);
    assert!(shallow.events().is_empty());

    // A failed apply leaves the limits untouched and the scene usable.
    assert_eq!(shallow.limits().max_hierarchy_depth, 1);
    let grown = shallow.spawn_named("ok").unwrap();
    assert_eq!(grown, EntityId(3));
    // The same diff succeeds on a clone with default limits.
    let mut relaxed = base;
    relaxed.apply_patch(&diff).unwrap();
    assert_eq!(relaxed.to_text(), target.to_text());
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        let mixed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        Self(if mixed == 0 { 1 } else { mixed })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }
}

fn random_value(rng: &mut Rng) -> ComponentValue {
    match rng.below(8) {
        0 => ComponentValue::Null,
        1 => ComponentValue::Bool(rng.below(2) == 0),
        2 => int(rng.below(21) as i64 - 10),
        3 => ComponentValue::Float((rng.below(11) as f64 - 5.0) / 2.0),
        4 => text_value(&format!("t{}", rng.below(5))),
        5 => ComponentValue::Vec3i([rng.below(5) as i64 - 2, 0, 1]),
        6 => ComponentValue::List(vec![int(rng.below(3) as i64), ComponentValue::Null]),
        _ => ComponentValue::Map(BTreeMap::from([
            ("k".to_owned(), ComponentValue::Bool(true)),
            ("s".to_owned(), text_value("v")),
        ])),
    }
}

fn mutate_scene(scene: &mut Scene, rng: &mut Rng) {
    let ids = scene.entities();
    let pick = |rng: &mut Rng, ids: &[EntityId]| -> Option<EntityId> {
        if ids.is_empty() {
            None
        } else {
            Some(ids[rng.below(ids.len())])
        }
    };
    match rng.below(12) {
        0 | 1 => {
            let _ = scene.try_spawn();
        }
        2 => {
            if let Some(id) = pick(rng, &ids) {
                scene.despawn(id);
            }
        }
        3 | 4 => {
            if let Some(id) = pick(rng, &ids) {
                let name = format!("c{}", rng.below(4));
                let value = random_value(rng);
                let _ = scene.set_component(id, &name, value);
            }
        }
        5 => {
            if let Some(id) = pick(rng, &ids) {
                let name = format!("c{}", rng.below(4));
                let _ = scene.remove_component(id, &name);
            }
        }
        6 | 7 => {
            if let Some(id) = pick(rng, &ids) {
                let parent = if rng.below(3) == 0 {
                    None
                } else {
                    pick(rng, &ids)
                };
                let _ = scene.set_parent(id, parent);
            }
        }
        8 => {
            if let Some(id) = pick(rng, &ids) {
                let name = format!("n{}", rng.below(4));
                let _ = scene.set_name(id, &name);
                let _ = scene.set_visible(id, rng.below(2) == 0);
            }
        }
        9 => {
            if let Some(id) = pick(rng, &ids) {
                let translation = [rng.below(9) as i64 - 4, rng.below(3) as i64, 0];
                let _ = scene.set_transform(id, Transform::from_translation(translation));
            }
        }
        10 => {
            if let Some(id) = pick(rng, &ids) {
                let _ = scene.set_component(id, "payload", random_value(rng));
                let other = format!("x{}", rng.below(3));
                let _ = scene.set_component(id, &other, random_value(rng));
            }
        }
        _ => {
            // Possibly leave the scene unchanged.
            if let Some(id) = pick(rng, &ids) {
                let _ = scene.remove_component(id, "name");
            }
        }
    }
}

fn random_scene(rng: &mut Rng) -> Scene {
    let mut scene = Scene::new();
    let steps = rng.below(14);
    for _ in 0..steps {
        mutate_scene(&mut scene, rng);
    }
    scene
}

fn assert_diff_roundtrip(old: &Scene, new: &Scene) {
    let diff = diff_scenes(old, new);
    assert_eq!(old.diff(new), diff);
    assert_eq!(diff.is_empty(), old.to_text() == new.to_text());
    assert_eq!(diff.len(), diff.ops().len());
    assert_eq!(diff.len(), diff.summary().total_ops());
    assert_eq!(diff.is_empty(), diff.summary().is_empty());
    assert_eq!(diff.base_text(), old.to_text());
    let text = diff.to_text();
    assert_eq!(text, diff.to_text());
    assert_eq!(text, diff.try_to_text().unwrap());
    assert!(text.starts_with("trit-scene-diff 1\nbase\ntrit-scene 1\n"));
    let parsed = SceneDiff::from_text(&text).unwrap();
    assert_eq!(parsed, diff);
    assert_eq!(parsed.to_text(), text);

    let mut applied = old.clone();
    let events_before = applied.events();
    let dropped_before = applied.dropped_events();
    applied.apply_patch(&parsed).unwrap();
    assert_eq!(applied.to_text(), new.to_text());
    assert_eq!(applied.next_id(), new.next_id());
    assert_eq!(applied.events(), events_before);
    assert_eq!(applied.dropped_events(), dropped_before);

    let mut clean = old.clone();
    clean.drain_events().for_each(drop);
    apply_patch(&mut clean, &diff).unwrap();
    assert_eq!(clean.to_text(), new.to_text());
    assert_eq!(clean.queued_event_count(), 0);
}

#[test]
fn diff_randomized_mutations_and_independent_pairs_roundtrip() {
    // 200 seeded rounds of real mutations: each snapshot before/after every
    // batch of mutations must diff and patch back to identical canonical text.
    let mut rng = Rng::new(0x5EED_2026_1217);
    let mut changed_pairs = 0usize;
    let mut empty_pairs = 0usize;
    for round in 0..200u64 {
        let base = random_scene(&mut rng);
        let mut scene = base.clone();
        let mut previous = scene.clone();
        let batch = 1 + rng.below(4);
        for _ in 0..batch {
            mutate_scene(&mut scene, &mut rng);
            assert_diff_roundtrip(&previous, &scene);
            if previous.to_text() != scene.to_text() {
                changed_pairs += 1;
            } else {
                empty_pairs += 1;
            }
            previous = scene.clone();
        }
        assert_diff_roundtrip(&base, &scene);
        let _ = round;
    }
    assert!(
        changed_pairs > 100,
        "expected most mutations to change the scene, got {changed_pairs} changed / {empty_pairs} empty"
    );

    // 200 more rounds of independent random scene pairs (different seeds).
    let mut independent_changed = 0usize;
    for _ in 0..200u64 {
        let seed_a = rng.next_u64();
        let seed_b = rng.next_u64();
        let old = random_scene(&mut Rng::new(seed_a));
        let new = random_scene(&mut Rng::new(seed_b));
        if old.to_text() != new.to_text() {
            independent_changed += 1;
        }
        assert_diff_roundtrip(&old, &new);
    }
    assert!(independent_changed > 150);
}
