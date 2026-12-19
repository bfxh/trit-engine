//! Integration tests for `SceneQuery` filters and validation.

use trit_scene::{ComponentValue, EntityId, Scene, SceneError, MAX_COMPONENT_NAME_BYTES};
use trit_scene_runtime::SceneQuery;

#[test]
fn empty_query_matches_every_entity_ascending() {
    let mut scene = Scene::new();
    assert!(SceneQuery::new().run(&scene).unwrap().is_empty());

    let first = scene.spawn();
    let second = scene.spawn_named("b").unwrap();
    let third = scene.spawn();
    let query = SceneQuery::new();
    assert_eq!(query, SceneQuery::default());
    assert_eq!(query.run(&scene).unwrap(), vec![first, second, third]);
    assert_eq!(query.run(&scene).unwrap(), scene.entities());
    for id in [first, second, third] {
        assert!(query.matches(&scene, id).unwrap());
    }
    let missing = EntityId(999);
    assert_eq!(
        query.matches(&scene, missing),
        Err(SceneError::EntityNotFound(missing))
    );

    // Despawned entities disappear and no longer match.
    assert!(scene.despawn(second));
    assert_eq!(query.run(&scene).unwrap(), vec![first, third]);
    assert_eq!(
        query.matches(&scene, second),
        Err(SceneError::EntityNotFound(second))
    );
}

#[test]
fn with_and_without_filters_combine() {
    let mut scene = Scene::new();
    let render_only = scene.spawn();
    scene
        .set_component(
            render_only,
            "render.asset",
            ComponentValue::Text("a".to_owned()),
        )
        .unwrap();
    let render_hidden = scene.spawn();
    scene
        .set_component(
            render_hidden,
            "render.asset",
            ComponentValue::Text("b".to_owned()),
        )
        .unwrap();
    scene
        .set_component(render_hidden, "hidden", ComponentValue::Bool(true))
        .unwrap();
    let both = scene.spawn();
    scene
        .set_component(both, "render.asset", ComponentValue::Text("c".to_owned()))
        .unwrap();
    scene
        .set_component(both, "physics.body", ComponentValue::Int(1))
        .unwrap();
    let none = scene.spawn();

    let base = SceneQuery::new();
    assert_eq!(
        base.clone()
            .with("render.asset")
            .unwrap()
            .run(&scene)
            .unwrap(),
        vec![render_only, render_hidden, both]
    );
    assert_eq!(
        base.clone()
            .with("render.asset")
            .unwrap()
            .with("physics.body")
            .unwrap()
            .run(&scene)
            .unwrap(),
        vec![both]
    );
    assert_eq!(
        base.clone().without("hidden").unwrap().run(&scene).unwrap(),
        vec![render_only, both, none]
    );
    assert_eq!(
        base.clone()
            .with("render.asset")
            .unwrap()
            .without("hidden")
            .unwrap()
            .without("physics.body")
            .unwrap()
            .run(&scene)
            .unwrap(),
        vec![render_only]
    );
    assert!(base
        .clone()
        .with("missing.component")
        .unwrap()
        .run(&scene)
        .unwrap()
        .is_empty());
    assert_eq!(
        base.clone()
            .without("render.asset")
            .unwrap()
            .without("hidden")
            .unwrap()
            .run(&scene)
            .unwrap(),
        vec![none]
    );
    assert_eq!(
        base.with("hidden")
            .unwrap()
            .without("hidden")
            .unwrap()
            .run(&scene)
            .unwrap(),
        Vec::<EntityId>::new()
    );
}

#[test]
fn roots_only_and_parent_filters() {
    let mut scene = Scene::new();
    let root = scene.spawn();
    let child = scene.spawn();
    let grandchild = scene.spawn();
    let other_root = scene.spawn();
    scene.set_parent(child, Some(root)).unwrap();
    scene.set_parent(grandchild, Some(child)).unwrap();

    assert_eq!(
        SceneQuery::new().roots_only(true).run(&scene).unwrap(),
        vec![root, other_root]
    );
    assert_eq!(
        SceneQuery::new().roots_only(false).run(&scene).unwrap(),
        vec![root, child, grandchild, other_root]
    );
    assert_eq!(
        SceneQuery::new().parent(None).run(&scene).unwrap(),
        vec![root, other_root]
    );
    assert_eq!(
        SceneQuery::new().parent(Some(root)).run(&scene).unwrap(),
        vec![child]
    );
    assert_eq!(
        SceneQuery::new().parent(Some(child)).run(&scene).unwrap(),
        vec![grandchild]
    );
    assert!(SceneQuery::new()
        .parent(Some(grandchild))
        .run(&scene)
        .unwrap()
        .is_empty());
    assert!(SceneQuery::new()
        .roots_only(true)
        .parent(Some(root))
        .run(&scene)
        .unwrap()
        .is_empty());
    assert_eq!(
        SceneQuery::new()
            .roots_only(false)
            .parent(None)
            .run(&scene)
            .unwrap(),
        vec![root, other_root]
    );
    assert!(SceneQuery::new()
        .parent(Some(root))
        .matches(&scene, child)
        .unwrap());
    assert!(!SceneQuery::new()
        .parent(Some(root))
        .matches(&scene, grandchild)
        .unwrap());
    assert!(SceneQuery::new()
        .roots_only(true)
        .matches(&scene, other_root)
        .unwrap());
}

#[test]
fn visible_only_filter_and_malformed_visible_error() {
    let mut scene = Scene::new();
    let default_visible = scene.spawn();
    let hidden = scene.spawn();
    scene.set_visible(hidden, false).unwrap();
    let shown = scene.spawn();
    scene.set_visible(shown, true).unwrap();
    let broken = scene.spawn();
    scene
        .set_component(broken, "visible", ComponentValue::Int(1))
        .unwrap();

    let query = SceneQuery::new().visible_only(true);
    // Entity with no `visible` component is visible by default.
    assert!(query.matches(&scene, default_visible).unwrap());
    assert!(!query.matches(&scene, hidden).unwrap());
    assert!(query.matches(&scene, shown).unwrap());
    match query.matches(&scene, broken) {
        Err(SceneError::InvalidComponentValue(message)) => {
            assert!(message.contains("visible"));
            assert!(message.contains("Bool"));
        }
        other => panic!("expected InvalidComponentValue, got {other:?}"),
    }
    match query.run(&scene) {
        Err(SceneError::InvalidComponentValue(message)) => {
            assert!(message.contains("visible"));
        }
        other => panic!("expected InvalidComponentValue, got {other:?}"),
    }

    // Without visible_only, malformed values and invisible entities are ignored.
    let all = SceneQuery::new();
    assert_eq!(
        all.run(&scene).unwrap(),
        vec![default_visible, hidden, shown, broken]
    );
    assert_eq!(all, SceneQuery::new().visible_only(false));
    let unfiltered = SceneQuery::new().visible_only(false);
    assert!(unfiltered.matches(&scene, hidden).unwrap());
    assert!(unfiltered.matches(&scene, broken).unwrap());

    scene.despawn(broken);
    assert_eq!(query.run(&scene).unwrap(), vec![default_visible, shown]);
    assert!(query.matches(&scene, default_visible).unwrap());
    assert!(SceneQuery::new()
        .visible_only(true)
        .matches(&scene, default_visible)
        .unwrap());
}

#[test]
fn name_equals_and_component_name_validation() {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero").unwrap();
    let npc = scene.spawn_named("npc").unwrap();
    let nameless = scene.spawn();
    let numeric_name = scene.spawn();
    scene
        .set_component(numeric_name, "name", ComponentValue::Int(7))
        .unwrap();

    let by_name = SceneQuery::new().name_equals(Some("hero".to_owned()));
    assert_eq!(by_name.run(&scene).unwrap(), vec![hero]);
    assert!(by_name.matches(&scene, hero).unwrap());
    assert!(!by_name.matches(&scene, npc).unwrap());
    assert!(!by_name.matches(&scene, nameless).unwrap());
    assert!(!by_name.matches(&scene, numeric_name).unwrap());
    assert_eq!(
        by_name.clone().name_equals(None).run(&scene).unwrap(),
        vec![hero, npc, nameless, numeric_name]
    );
    assert!(SceneQuery::new()
        .name_equals(Some("missing".to_owned()))
        .run(&scene)
        .unwrap()
        .is_empty());

    let long_name = "x".repeat(MAX_COMPONENT_NAME_BYTES + 1);
    for bad in [
        "",
        "Bad",
        "with space",
        "UPPER",
        "name!",
        "name/asset",
        long_name.as_str(),
    ] {
        match SceneQuery::new().with(bad) {
            Err(SceneError::InvalidComponentName(name)) => assert_eq!(name, bad),
            other => panic!("expected InvalidComponentName for {bad:?}, got {other:?}"),
        }
        match SceneQuery::new().without(bad) {
            Err(SceneError::InvalidComponentName(name)) => assert_eq!(name, bad),
            other => panic!("expected InvalidComponentName for {bad:?}, got {other:?}"),
        }
    }
    let max_name = "x".repeat(MAX_COMPONENT_NAME_BYTES);
    let built = SceneQuery::new()
        .with(&max_name)
        .unwrap()
        .with("a-b_c.0")
        .unwrap()
        .without("z.9")
        .unwrap();
    assert_eq!(
        built,
        SceneQuery::new()
            .with(&max_name)
            .unwrap()
            .with("a-b_c.0")
            .unwrap()
            .without("z.9")
            .unwrap()
    );
    assert_eq!(built.clone(), built);
}

#[test]
fn run_is_ascending_without_duplicates_and_matches_agrees() {
    let mut scene = Scene::new();
    let mut ids = Vec::new();
    for index in 0..6 {
        let id = scene.spawn();
        if index % 2 == 0 {
            scene
                .set_component(id, "render.asset", ComponentValue::Bool(true))
                .unwrap();
        }
        if index % 3 == 0 {
            scene
                .set_component(id, "hidden", ComponentValue::Bool(true))
                .unwrap();
        }
        ids.push(id);
    }
    let query = SceneQuery::new()
        .with("render.asset")
        .unwrap()
        .with("render.asset")
        .unwrap()
        .without("hidden")
        .unwrap()
        .without("hidden")
        .unwrap()
        .with("render.asset")
        .unwrap();
    let result = query.run(&scene).unwrap();
    assert_eq!(result, vec![ids[2], ids[4]]);
    let mut sorted = result.clone();
    sorted.sort();
    assert_eq!(result, sorted);
    let mut deduplicated = result.clone();
    deduplicated.dedup();
    assert_eq!(deduplicated, result);
    for &id in &ids {
        assert_eq!(query.matches(&scene, id).unwrap(), result.contains(&id));
    }
    assert_eq!(query.run(&scene).unwrap(), result);
}
