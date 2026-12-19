//! Asset reference scanning for scenes and workspaces.

use trit_editor::{
    locate_asset_refs, references_to, scan_scene_asset_refs, AssetRefRules, AssetRefTarget,
    AssetRefValue, SceneAssetRef, SceneDocument, SceneWorkspace, WorkspaceAssetRef,
    DEFAULT_ASSET_COMPONENTS,
};
use trit_scene::{ComponentValue, EntityId, Scene, SceneError};

fn eid(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero entity id")
}

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

fn int(value: i64) -> ComponentValue {
    ComponentValue::Int(value)
}

fn text_ref(raw: &str) -> AssetRefValue {
    AssetRefValue::Text(raw.to_owned())
}

#[test]
fn default_rules_scan_positive_ints_and_non_empty_text_and_ignore_other_values() {
    let mut scene = Scene::new();
    let one = scene.spawn_named("one").unwrap();
    let two = scene.spawn_named("two").unwrap();
    scene.set_component(one, "render.asset", int(7)).unwrap();
    scene.set_component(one, "asset", text("hero")).unwrap();
    scene.set_component(one, "texture", int(0)).unwrap();
    scene.set_component(one, "model", int(-3)).unwrap();
    scene.set_component(one, "other", int(9)).unwrap();
    scene
        .set_component(two, "render.asset", ComponentValue::Float(1.5))
        .unwrap();
    scene.set_component(two, "asset", text("")).unwrap();
    scene
        .set_component(two, "texture", ComponentValue::List(vec![int(4)]))
        .unwrap();
    scene.set_component(two, "model", int(12)).unwrap();

    let refs = scan_scene_asset_refs(&scene, &AssetRefRules::default()).unwrap();
    assert_eq!(
        refs,
        vec![
            SceneAssetRef {
                entity: one,
                component: "asset".to_owned(),
                value: text_ref("hero"),
            },
            SceneAssetRef {
                entity: one,
                component: "render.asset".to_owned(),
                value: AssetRefValue::Int(7),
            },
            SceneAssetRef {
                entity: two,
                component: "model".to_owned(),
                value: AssetRefValue::Int(12),
            },
        ],
        "zero, negative and wrong-typed values are ignored; results are ordered by entity then component"
    );
    assert_eq!(one, eid(1));
    assert_eq!(two, eid(2));
}

#[test]
fn rules_validate_names_and_dedupe_preserving_order() {
    let rules = AssetRefRules::new(["model", "render.asset", "model", "asset"]).unwrap();
    assert_eq!(rules.components(), ["model", "render.asset", "asset"]);
    let mut defaults: Vec<String> = DEFAULT_ASSET_COMPONENTS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(defaults, ["render.asset", "asset", "texture", "model"]);
    assert_eq!(AssetRefRules::default().components(), defaults.as_slice());
    defaults.push("extra".to_owned());
    assert_ne!(AssetRefRules::default().components(), defaults.as_slice());

    let error = AssetRefRules::new(["asset", "Bad Name"]).unwrap_err();
    assert!(matches!(error, SceneError::InvalidComponentName(name) if name == "Bad Name"));
    assert!(AssetRefRules::new(Vec::<String>::new())
        .unwrap()
        .components()
        .is_empty());

    let mut scene = Scene::new();
    let id = scene.spawn();
    scene.set_component(id, "custom", int(5)).unwrap();
    scene.set_component(id, "asset", int(6)).unwrap();
    let custom = AssetRefRules::new(["custom"]).unwrap();
    let refs = scan_scene_asset_refs(&scene, &custom).unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].component, "custom");
    assert_eq!(refs[0].value, AssetRefValue::Int(5));
    let none = AssetRefRules::new(Vec::<String>::new()).unwrap();
    assert!(scan_scene_asset_refs(&scene, &none).unwrap().is_empty());
}

#[test]
fn references_to_matches_numbers_and_text_exactly() {
    let mut scene = Scene::new();
    let one = scene.spawn_named("one").unwrap();
    let two = scene.spawn_named("two").unwrap();
    scene.set_component(one, "asset", int(7)).unwrap();
    scene.set_component(one, "texture", text("hero")).unwrap();
    scene.set_component(two, "asset", text("7")).unwrap();
    scene.set_component(two, "model", text("Hero")).unwrap();
    let refs = scan_scene_asset_refs(&scene, &AssetRefRules::default()).unwrap();
    assert_eq!(refs.len(), 4);

    let by_number = references_to(&refs, &AssetRefTarget::Number(7));
    assert_eq!(
        by_number,
        vec![SceneAssetRef {
            entity: one,
            component: "asset".to_owned(),
            value: AssetRefValue::Int(7),
        }],
        "the text \"7\" on entity two must not match the number 7"
    );

    let by_text = references_to(&refs, &AssetRefTarget::Text("hero".to_owned()));
    assert_eq!(by_text.len(), 1);
    assert_eq!(by_text[0].entity, one);
    assert_eq!(by_text[0].component, "texture");
    assert!(by_text[0].matches(&AssetRefTarget::Text("hero".to_owned())));

    assert!(references_to(&refs, &AssetRefTarget::Text("her".to_owned())).is_empty());
    assert!(references_to(&refs, &AssetRefTarget::Text("Hero".to_owned())).len() == 1);
    assert!(references_to(&refs, &AssetRefTarget::Number(0)).is_empty());
    assert!(references_to(&refs, &AssetRefTarget::Number(8)).is_empty());
}

#[test]
fn workspace_asset_references_are_sorted_by_scene_entity_and_component() {
    let mut workspace = SceneWorkspace::new();

    let mut zeta = Scene::new();
    let z1 = zeta.spawn_named("z1").unwrap();
    zeta.set_component(z1, "texture", text("sky")).unwrap();
    zeta.set_component(z1, "asset", int(3)).unwrap();
    workspace
        .insert_scene("zeta", SceneDocument::new(zeta).unwrap())
        .unwrap();

    let mut alpha = Scene::new();
    let a1 = alpha.spawn_named("a1").unwrap();
    let a2 = alpha.spawn_named("a2").unwrap();
    alpha.set_component(a1, "render.asset", int(5)).unwrap();
    alpha.set_component(a2, "model", text("ship")).unwrap();
    workspace
        .insert_scene("alpha", SceneDocument::new(alpha).unwrap())
        .unwrap();

    workspace
        .insert_scene("empty", SceneDocument::new(Scene::new()).unwrap())
        .unwrap();

    let refs = workspace
        .asset_references(&AssetRefRules::default())
        .unwrap();
    assert_eq!(
        refs,
        vec![
            WorkspaceAssetRef {
                scene: "alpha".to_owned(),
                entity: a1,
                component: "render.asset".to_owned(),
                value: AssetRefValue::Int(5),
            },
            WorkspaceAssetRef {
                scene: "alpha".to_owned(),
                entity: a2,
                component: "model".to_owned(),
                value: text_ref("ship"),
            },
            WorkspaceAssetRef {
                scene: "zeta".to_owned(),
                entity: z1,
                component: "asset".to_owned(),
                value: AssetRefValue::Int(3),
            },
            WorkspaceAssetRef {
                scene: "zeta".to_owned(),
                entity: z1,
                component: "texture".to_owned(),
                value: text_ref("sky"),
            },
        ]
    );

    let only_models = AssetRefRules::new(["model"]).unwrap();
    let refs = workspace.asset_references(&only_models).unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].scene, "alpha");
    assert_eq!(refs[0].component, "model");

    // invalid rules are rejected even for an empty workspace
    let bad = AssetRefRules {
        components: vec!["Bad Name".to_owned()],
    };
    let error = SceneWorkspace::new().asset_references(&bad).unwrap_err();
    assert!(matches!(error, SceneError::InvalidComponentName(_)));
}

#[test]
fn locate_asset_refs_filters_the_workspace() {
    let mut workspace = SceneWorkspace::new();
    let mut alpha = Scene::new();
    let a1 = alpha.spawn_named("a1").unwrap();
    let a2 = alpha.spawn_named("a2").unwrap();
    alpha.set_component(a1, "render.asset", int(5)).unwrap();
    alpha.set_component(a1, "asset", text("hero")).unwrap();
    alpha.set_component(a2, "texture", int(5)).unwrap();
    workspace
        .insert_scene("alpha", SceneDocument::new(alpha).unwrap())
        .unwrap();

    let mut zeta = Scene::new();
    let z1 = zeta.spawn_named("z1").unwrap();
    zeta.set_component(z1, "asset", int(7)).unwrap();
    zeta.set_component(z1, "model", text("hero")).unwrap();
    workspace
        .insert_scene("zeta", SceneDocument::new(zeta).unwrap())
        .unwrap();

    let rules = AssetRefRules::default();
    let by_number = locate_asset_refs(&workspace, &rules, &AssetRefTarget::Number(5)).unwrap();
    let rows: Vec<(&str, u64, &str)> = by_number
        .iter()
        .map(|reference| {
            (
                reference.scene.as_str(),
                reference.entity.get(),
                reference.component.as_str(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![("alpha", 1, "render.asset"), ("alpha", 2, "texture")]
    );
    assert!(by_number[0].matches(&AssetRefTarget::Number(5)));

    let by_text =
        locate_asset_refs(&workspace, &rules, &AssetRefTarget::Text("hero".to_owned())).unwrap();
    assert_eq!(by_text.len(), 2);
    assert_eq!(by_text[0].scene, "alpha");
    assert_eq!(by_text[0].entity, a1);
    assert_eq!(by_text[1].scene, "zeta");
    assert_eq!(by_text[1].entity, z1);
    assert!(by_text[0].matches(&AssetRefTarget::Text("hero".to_owned())));
    assert!(!by_text[0].matches(&AssetRefTarget::Number(5)));

    assert!(
        locate_asset_refs(&workspace, &rules, &AssetRefTarget::Text("nope".to_owned()))
            .unwrap()
            .is_empty()
    );
    assert!(
        locate_asset_refs(&workspace, &rules, &AssetRefTarget::Number(99))
            .unwrap()
            .is_empty()
    );
    assert!(
        locate_asset_refs(&workspace, &rules, &AssetRefTarget::Number(0))
            .unwrap()
            .is_empty()
    );
    let bad = AssetRefRules {
        components: vec!["BAD".to_owned()],
    };
    assert!(matches!(
        locate_asset_refs(&workspace, &bad, &AssetRefTarget::Number(5)),
        Err(SceneError::InvalidComponentName(_))
    ));
}

#[test]
fn manual_rules_with_invalid_names_error_and_duplicates_scan_once() {
    let mut scene = Scene::new();
    let id = scene.spawn();
    scene.set_component(id, "asset", int(4)).unwrap();
    scene.set_component(id, "tag", text("x")).unwrap();

    let bad = AssetRefRules {
        components: vec!["asset".to_owned(), "BAD".to_owned()],
    };
    let error = scan_scene_asset_refs(&scene, &bad).unwrap_err();
    assert!(matches!(error, SceneError::InvalidComponentName(name) if name == "BAD"));
    assert!(bad.validate().is_err());

    let duplicate = AssetRefRules {
        components: vec!["asset".to_owned(), "tag".to_owned(), "asset".to_owned()],
    };
    assert!(duplicate.validate().is_ok());
    let refs = scan_scene_asset_refs(&scene, &duplicate).unwrap();
    assert_eq!(
        refs.len(),
        2,
        "duplicate rule names must not duplicate refs"
    );
    assert_eq!(refs[0].component, "asset");
    assert_eq!(refs[1].component, "tag");
    assert_eq!(refs[0].value, AssetRefValue::Int(4));
    assert_eq!(refs[1].value, text_ref("x"));

    let none = AssetRefRules {
        components: Vec::new(),
    };
    assert!(scan_scene_asset_refs(&scene, &none).unwrap().is_empty());
}

#[test]
fn asset_ref_value_and_target_accessors_and_display() {
    let int_value = AssetRefValue::Int(7);
    assert_eq!(int_value.as_i64(), Some(7));
    assert_eq!(int_value.as_str(), None);
    assert_eq!(int_value.to_string(), "7");

    let text_value = AssetRefValue::Text("hero.png".to_owned());
    assert_eq!(text_value.as_i64(), None);
    assert_eq!(text_value.as_str(), Some("hero.png"));
    assert_eq!(text_value.to_string(), "hero.png");

    assert!(int_value.matches(&AssetRefTarget::Number(7)));
    assert!(!int_value.matches(&AssetRefTarget::Number(8)));
    assert!(!int_value.matches(&AssetRefTarget::Number(0)));
    assert!(!int_value.matches(&AssetRefTarget::Text("7".to_owned())));
    assert!(text_value.matches(&AssetRefTarget::Text("hero.png".to_owned())));
    assert!(!text_value.matches(&AssetRefTarget::Text("hero".to_owned())));
    assert!(!text_value.matches(&AssetRefTarget::Number(7)));

    assert_eq!(AssetRefTarget::Number(7).to_string(), "7");
    assert_eq!(AssetRefTarget::Text("hero".to_owned()).to_string(), "hero");
    assert!(AssetRefValue::Int(1) < AssetRefValue::Text("a".to_owned()));
    assert!(AssetRefTarget::Number(1) < AssetRefTarget::Number(2));
}

#[test]
fn scan_preserves_special_text_and_orders_entities_ascending() {
    let mut scene = Scene::new();
    let a = scene.spawn_named("a").unwrap();
    let b = scene.spawn_named("b").unwrap();
    let c = scene.spawn_named("c").unwrap();
    let tricky = "assets/line\nbreak \"quoted\" ✓.png";
    scene.set_component(c, "asset", text(tricky)).unwrap();
    scene.set_component(a, "asset", text("first")).unwrap();
    scene.set_component(b, "texture", int(2)).unwrap();
    scene.set_component(b, "asset", int(1)).unwrap();

    // a scene text roundtrip keeps the references intact
    let scene = Scene::from_text(&scene.to_text()).unwrap();
    let refs = scan_scene_asset_refs(&scene, &AssetRefRules::default()).unwrap();
    assert_eq!(refs.len(), 4);
    assert_eq!(refs[0].entity, a);
    assert_eq!(refs[0].component, "asset");
    assert_eq!(refs[0].value, text_ref("first"));
    assert_eq!(refs[1].entity, b);
    assert_eq!(refs[1].component, "asset");
    assert_eq!(refs[1].value, AssetRefValue::Int(1));
    assert_eq!(refs[2].entity, b);
    assert_eq!(refs[2].component, "texture");
    assert_eq!(refs[2].value, AssetRefValue::Int(2));
    assert_eq!(refs[3].entity, c);
    assert_eq!(refs[3].value, text_ref(tricky));
}
