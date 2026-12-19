mod common;

use std::collections::BTreeMap;

use trit_assets::validate::{
    validate_scene_assets, SceneAssetIssue, SceneAssetProblem, SceneAssetRules,
    DEFAULT_ASSET_COMPONENT_NAMES,
};
use trit_assets::RuntimeAssetLibrary;
use trit_cook::{AssetGuid, CookCache};
use trit_scene::{ComponentValue, EntityId, Scene, SceneError};

#[test]
fn rules_default_new_dedupe_and_validation() {
    let defaults = SceneAssetRules::default();
    assert_eq!(defaults.components(), ["render.asset", "asset"]);
    assert_eq!(DEFAULT_ASSET_COMPONENT_NAMES, ["render.asset", "asset"]);
    assert_eq!(defaults.len(), 2);
    assert!(!defaults.is_empty());

    let custom = SceneAssetRules::new(["asset", "render.asset", "asset"]).expect("valid names");
    assert_eq!(custom.components(), ["asset", "render.asset"]);
    assert_eq!(custom.len(), 2);

    let empty = SceneAssetRules::new(Vec::<String>::new()).expect("empty rules allowed");
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);

    let dotted = SceneAssetRules::new(["render.asset-v2_extra"]).expect("valid component name");
    assert_eq!(dotted.components(), ["render.asset-v2_extra"]);

    let error = SceneAssetRules::new(["Bad Name"]).expect_err("invalid component name");
    assert_eq!(
        error,
        SceneError::InvalidComponentName("Bad Name".to_string())
    );
    let error = SceneAssetRules::new([""]).expect_err("empty component name");
    assert_eq!(error, SceneError::InvalidComponentName(String::new()));
    let too_long = "a".repeat(65);
    let error = SceneAssetRules::new([too_long.clone()]).expect_err("too long component name");
    assert_eq!(error, SceneError::InvalidComponentName(too_long));
}

fn library_for_valid_scene() -> (common::TempDir, AssetGuid, AssetGuid, RuntimeAssetLibrary) {
    let temp = common::TempDir::new("validate-valid");
    let cache_root = temp.join("cache");
    let cache = CookCache::open(&cache_root).expect("open cache");
    let first = common::guid(0x11);
    let second = common::guid(0x12);
    let manifest = common::manifest_with(vec![
        common::numeric_entry(&cache, first, "10\n", &[("text", b"first")]),
        common::make_entry(&cache, second, Vec::new(), &[("text", b"second")]),
    ]);
    let library = RuntimeAssetLibrary::new(&cache_root, manifest).expect("library");
    (temp, first, second, library)
}

#[test]
fn valid_int_guid_and_decimal_text_references() {
    let (_temp, first, second, library) = library_for_valid_scene();
    let mut scene = Scene::new();
    let e1 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e1, "render.asset", ComponentValue::Int(10))
        .expect("set");
    let e2 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e2, "asset", ComponentValue::Text(first.to_hex()))
        .expect("set");
    let e3 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e3, "asset", ComponentValue::Text(second.to_string()))
        .expect("set");
    let e4 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e4, "asset", ComponentValue::Text("10".to_string()))
        .expect("set");
    let e5 = scene.try_spawn().expect("spawn");
    scene
        .set_component(
            e5,
            "asset",
            ComponentValue::Text(second.to_string().to_uppercase()),
        )
        .expect("set");
    let e6 = scene.try_spawn().expect("spawn");
    scene.set_name(e6, "no asset reference").expect("set name");

    let defaults = SceneAssetRules::default();
    let issues = validate_scene_assets(&scene, &library, &defaults).expect("validate");
    assert!(issues.is_empty(), "unexpected issues: {issues:?}");

    let only_asset = SceneAssetRules::new(["asset"]).expect("rules");
    assert!(validate_scene_assets(&scene, &library, &only_asset)
        .expect("validate")
        .is_empty());
    let empty = SceneAssetRules::new(Vec::<String>::new()).expect("rules");
    assert!(validate_scene_assets(&scene, &library, &empty)
        .expect("validate")
        .is_empty());
}

#[test]
fn reports_all_problem_kinds_in_deterministic_order() {
    let (_temp, first, _second, library) = library_for_valid_scene();
    let _ = first;
    let mut scene = Scene::new();
    let e1 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e1, "asset", ComponentValue::Int(0))
        .expect("set");
    scene
        .set_component(e1, "render.asset", ComponentValue::Int(-5))
        .expect("set");
    let e2 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e2, "render.asset", ComponentValue::Int(99))
        .expect("set");
    scene
        .set_component(e2, "asset", ComponentValue::Int(10))
        .expect("set");
    let e3 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e3, "asset", ComponentValue::Text("007".to_string()))
        .expect("set");
    scene
        .set_component(
            e3,
            "render.asset",
            ComponentValue::Text("not-a-guid".to_string()),
        )
        .expect("set");
    let e4 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e4, "asset", ComponentValue::Text("0".to_string()))
        .expect("set");
    let unknown_guid = common::guid(0x99);
    scene
        .set_component(
            e4,
            "render.asset",
            ComponentValue::Text(unknown_guid.to_hex()),
        )
        .expect("set");
    let e5 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e5, "asset", ComponentValue::Text("99".to_string()))
        .expect("set");
    scene
        .set_component(e5, "render.asset", ComponentValue::Bool(true))
        .expect("set");
    let e6 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e6, "asset", ComponentValue::Float(1.0))
        .expect("set");
    scene
        .set_component(e6, "render.asset", ComponentValue::List(Vec::new()))
        .expect("set");
    let e7 = scene.try_spawn().expect("spawn");
    scene
        .set_component(e7, "asset", ComponentValue::Null)
        .expect("set");
    scene
        .set_component(e7, "render.asset", ComponentValue::Map(BTreeMap::new()))
        .expect("set");
    scene
        .set_component(e7, "vec.asset", ComponentValue::Vec3i([1, 2, 3]))
        .expect("set");
    let e8 = scene.try_spawn().expect("spawn");
    scene.set_name(e8, "nothing to check").expect("set name");

    let rules = SceneAssetRules::new(["asset", "render.asset", "vec.asset"]).expect("rules");
    let issues = validate_scene_assets(&scene, &library, &rules).expect("validate");
    let expected = vec![
        SceneAssetIssue {
            entity: e1,
            component: "asset".to_string(),
            asset: Some(0),
            problem: SceneAssetProblem::NonPositive { value: 0 },
        },
        SceneAssetIssue {
            entity: e1,
            component: "render.asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::NonPositive { value: -5 },
        },
        SceneAssetIssue {
            entity: e2,
            component: "render.asset".to_string(),
            asset: Some(99),
            problem: SceneAssetProblem::UnknownAsset { id: 99 },
        },
        SceneAssetIssue {
            entity: e3,
            component: "asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::InvalidText {
                text: "007".to_string(),
            },
        },
        SceneAssetIssue {
            entity: e3,
            component: "render.asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::InvalidText {
                text: "not-a-guid".to_string(),
            },
        },
        SceneAssetIssue {
            entity: e4,
            component: "asset".to_string(),
            asset: Some(0),
            problem: SceneAssetProblem::NonPositive { value: 0 },
        },
        SceneAssetIssue {
            entity: e4,
            component: "render.asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::UnknownGuid { guid: unknown_guid },
        },
        SceneAssetIssue {
            entity: e5,
            component: "asset".to_string(),
            asset: Some(99),
            problem: SceneAssetProblem::UnknownAsset { id: 99 },
        },
        SceneAssetIssue {
            entity: e5,
            component: "render.asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::InvalidType { kind: "bool" },
        },
        SceneAssetIssue {
            entity: e6,
            component: "asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::InvalidType { kind: "float" },
        },
        SceneAssetIssue {
            entity: e6,
            component: "render.asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::InvalidType { kind: "list" },
        },
        SceneAssetIssue {
            entity: e7,
            component: "asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::InvalidType { kind: "null" },
        },
        SceneAssetIssue {
            entity: e7,
            component: "render.asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::InvalidType { kind: "map" },
        },
        SceneAssetIssue {
            entity: e7,
            component: "vec.asset".to_string(),
            asset: None,
            problem: SceneAssetProblem::InvalidType { kind: "vec3i" },
        },
    ];
    assert_eq!(issues, expected);
    for issue in &issues {
        let display = issue.to_string();
        assert!(display.contains("component="), "{display}");
        assert!(!issue.problem.to_string().is_empty());
    }

    // Default rule order is ["render.asset", "asset"].
    let defaults = SceneAssetRules::default();
    let issues = validate_scene_assets(&scene, &library, &defaults).expect("validate");
    let first_two: Vec<(EntityId, &str)> = issues
        .iter()
        .take(2)
        .map(|issue| (issue.entity, issue.component.as_str()))
        .collect();
    assert_eq!(first_two, vec![(e1, "render.asset"), (e1, "asset")]);
    assert!(issues.iter().all(|issue| issue.component != "vec.asset"));
}

#[test]
fn custom_components_only_check_listed_components() {
    let (_temp, first, second, library) = library_for_valid_scene();
    let mut scene = Scene::new();
    let entity = scene.try_spawn().expect("spawn");
    scene
        .set_component(entity, "render.asset", ComponentValue::Int(10))
        .expect("set");
    scene
        .set_component(entity, "custom.asset", ComponentValue::Int(999))
        .expect("set");
    scene
        .set_component(entity, "guid.asset", ComponentValue::Text(second.to_hex()))
        .expect("set");
    scene.set_name(entity, "hero").expect("set name");

    let custom = SceneAssetRules::new(["custom.asset"]).expect("rules");
    let issues = validate_scene_assets(&scene, &library, &custom).expect("validate");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].entity, entity);
    assert_eq!(issues[0].component, "custom.asset");
    assert_eq!(
        issues[0].problem,
        SceneAssetProblem::UnknownAsset { id: 999 }
    );

    let render_only = SceneAssetRules::new(["render.asset"]).expect("rules");
    assert!(validate_scene_assets(&scene, &library, &render_only)
        .expect("validate")
        .is_empty());
    let guid_only = SceneAssetRules::new(["guid.asset"]).expect("rules");
    assert!(validate_scene_assets(&scene, &library, &guid_only)
        .expect("validate")
        .is_empty());
    let _ = first;
}

#[test]
fn scene_errors_are_propagated_from_builtin_components() {
    let (_temp, _first, _second, library) = library_for_valid_scene();

    let mut scene = Scene::new();
    let entity = scene.try_spawn().expect("spawn");
    scene
        .set_component(entity, "visible", ComponentValue::Int(1))
        .expect("set malformed visible");
    let error = validate_scene_assets(&scene, &library, &SceneAssetRules::default())
        .expect_err("malformed visible must be an error");
    assert!(matches!(error, SceneError::InvalidComponentValue(_)));

    let mut scene = Scene::new();
    let entity = scene.try_spawn().expect("spawn");
    scene
        .set_component(entity, "transform", ComponentValue::Int(1))
        .expect("set malformed transform");
    let error = validate_scene_assets(&scene, &library, &SceneAssetRules::default())
        .expect_err("malformed transform must be an error");
    assert!(matches!(error, SceneError::InvalidTransform(_)));
}

#[test]
fn reload_updates_numeric_mapping_used_by_validation() {
    let temp = common::TempDir::new("validate-reload");
    let cache_root = temp.join("cache");
    let cache = CookCache::open(&cache_root).expect("open cache");
    let guid = common::guid(0x21);

    let mut scene = Scene::new();
    let entity = scene.try_spawn().expect("spawn");
    scene
        .set_component(entity, "asset", ComponentValue::Int(5))
        .expect("set");
    let rules = SceneAssetRules::default();

    let old = common::manifest_with(vec![common::numeric_entry(
        &cache,
        guid,
        "5\n",
        &[("text", b"v1")],
    )]);
    let mut library = RuntimeAssetLibrary::new(&cache_root, old).expect("library");
    assert_eq!(library.resolve_numeric_asset(5), Some(guid));
    assert!(validate_scene_assets(&scene, &library, &rules)
        .expect("validate")
        .is_empty());

    // Reload moves the asset to numeric id 6.
    let moved = common::manifest_with(vec![common::numeric_entry(
        &cache,
        guid,
        "6\n",
        &[("text", b"v2")],
    )]);
    let report = library.reload(moved.clone()).expect("reload");
    assert_eq!(report.updated, vec![guid]);
    assert_eq!(library.resolve_numeric_asset(5), None);
    assert_eq!(library.resolve_numeric_asset(6), Some(guid));
    let issues = validate_scene_assets(&scene, &library, &rules).expect("validate");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].problem, SceneAssetProblem::UnknownAsset { id: 5 });

    // A failed reload keeps the previous mapping and validation answer.
    let broken_entry = common::numeric_entry(&cache, guid, "7\n", &[("text", b"v3")]);
    let broken_hash = broken_entry.artifacts[0].hash;
    std::fs::remove_file(cache.artifact_path(&broken_hash)).expect("remove artifact");
    let broken = common::manifest_with(vec![broken_entry]);
    assert!(library.reload(broken).is_err());
    assert_eq!(library.manifest(), &moved);
    assert_eq!(library.resolve_numeric_asset(5), None);
    assert_eq!(library.resolve_numeric_asset(6), Some(guid));
    assert_eq!(library.resolve_numeric_asset(7), None);
    let issues = validate_scene_assets(&scene, &library, &rules).expect("validate");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].problem, SceneAssetProblem::UnknownAsset { id: 5 });
}
