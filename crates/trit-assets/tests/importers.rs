mod common;

use std::collections::BTreeMap;

use trit_anim::{
    AnimationClip, Interpolation, Keyframe, KeyframeValue, Marker, Track, TrackProperty,
    TrackTarget,
};
use trit_assets::builtin_registry;
use trit_cook::{
    validate_import_output, AssetGuid, CookError, ImportInput, ImporterId, ImporterRegistry,
};
use trit_scene::{ComponentValue, EntityId, Scene};
use trit_world::{Aabb, World};

fn run(
    registry: &ImporterRegistry,
    name: &str,
    source: &[u8],
    settings: &[(&str, &str)],
) -> Result<Vec<(String, Vec<u8>)>, CookError> {
    let importer = registry.get(name).expect("registered importer");
    let mut map = BTreeMap::new();
    for (key, value) in settings {
        map.insert((*key).to_string(), (*value).to_string());
    }
    let guid = common::guid(0x11);
    let input = ImportInput {
        guid,
        path: "test/input.bin",
        settings: &map,
        source,
    };
    let output = importer.import(&input)?;
    let id = ImporterId::new(name).expect("valid importer id");
    validate_import_output(guid, &id, &output).expect("valid importer output");
    Ok(output
        .artifacts
        .into_iter()
        .map(|artifact| (artifact.label, artifact.bytes))
        .collect())
}

fn expect_single(
    registry: &ImporterRegistry,
    name: &str,
    source: &[u8],
    settings: &[(&str, &str)],
) -> Vec<u8> {
    let artifacts = run(registry, name, source, settings).expect("import succeeds");
    assert_eq!(artifacts.len(), 1, "expected one artifact");
    artifacts[0].1.clone()
}

fn expect_importer_error(result: Result<Vec<(String, Vec<u8>)>, CookError>, name: &str) -> String {
    match result {
        Err(CookError::Importer {
            asset,
            importer,
            message,
        }) => {
            assert_eq!(asset, common::guid(0x11));
            assert_eq!(importer.as_str(), name);
            assert!(!message.is_empty());
            message
        }
        other => panic!("expected CookError::Importer for {name}, got {other:?}"),
    }
}

#[test]
fn registry_contains_all_builtins_and_is_independent() {
    let registry = builtin_registry();
    assert_eq!(
        registry.names(),
        vec!["anim-clip", "json", "level", "material-manifest", "text"]
    );
    assert_eq!(registry.len(), 5);
    assert!(!registry.is_empty());
    for name in registry.names() {
        let importer = registry.get(name).expect("registered");
        assert_eq!(importer.name(), name);
        assert_eq!(importer.version(), 1);
    }
    assert!(registry.get("missing").is_none());

    let mut first = builtin_registry();
    let second = builtin_registry();
    assert!(first.remove("text"));
    assert_eq!(first.len(), 4);
    assert_eq!(second.len(), 5);
    assert!(second.get("text").is_some());
}

#[test]
fn text_normalizes_newlines_and_allows_empty() {
    let registry = builtin_registry();
    let bytes = expect_single(&registry, "text", b"a\r\nb\rc\n\r\n\r", &[]);
    assert_eq!(bytes, b"a\nb\nc\n\n\n");
    let artifacts = run(&registry, "text", b"", &[("ignored", "setting")]).expect("empty text");
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].0, "text");
    assert!(artifacts[0].1.is_empty());

    let case = run(&registry, "text", b"no newline \xE2\x9C\x93", &[]).expect("unicode text");
    assert_eq!(case[0].1, "no newline ✓".as_bytes());

    let message = expect_importer_error(run(&registry, "text", b"\xFF\xFEbad", &[]), "text");
    assert!(message.contains("not valid UTF-8"), "{message}");
}

#[test]
fn json_importer_is_canonical_and_roundtrips() {
    let registry = builtin_registry();
    let source = br#"{ "b": [1, -0, 2.50], "a": "x" }"#;
    let artifacts = run(&registry, "json", source, &[]).expect("json import");
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].0, "json");
    assert_eq!(artifacts[0].1, br#"{"a":"x","b":[1,-0,2.50]}"#);

    let again = expect_single(&registry, "json", &artifacts[0].1, &[]);
    assert_eq!(again, artifacts[0].1, "second import is byte-stable");

    let message = expect_importer_error(run(&registry, "json", br#"{"a":1,}"#, &[]), "json");
    assert!(message.contains("invalid JSON"), "{message}");
    let message = expect_importer_error(run(&registry, "json", br#"{"a":1,"a":2}"#, &[]), "json");
    assert!(message.contains("duplicate object key"), "{message}");
    expect_importer_error(run(&registry, "json", b"\xFF", &[]), "json");
}

#[test]
fn level_importer_scene_roundtrip_auto_and_explicit() {
    let registry = builtin_registry();
    let mut scene = Scene::new();
    let entity = scene.try_spawn().expect("spawn");
    scene.set_name(entity, "hero").expect("set name");
    scene
        .set_component(entity, "render.asset", ComponentValue::Int(10))
        .expect("set component");
    let text = scene.to_text();
    assert!(text.starts_with("trit-scene 1\n"));

    let artifacts = run(&registry, "level", text.as_bytes(), &[]).expect("auto scene");
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].0, "level");
    assert_eq!(artifacts[0].1, text.as_bytes(), "canonical scene unchanged");
    assert_eq!(
        expect_single(&registry, "level", &artifacts[0].1, &[]),
        artifacts[0].1,
        "second import is byte-stable"
    );
    let explicit = expect_single(&registry, "level", text.as_bytes(), &[("format", "scene")]);
    assert_eq!(explicit, text.as_bytes());
}

#[test]
fn level_importer_world_roundtrip_auto_and_explicit() {
    let registry = builtin_registry();
    let mut world = World::new(1000);
    let floor = world.add_static(1, Aabb::new([-500, -10, -500], [500, 0, 500]));
    assert_eq!(floor, 1);
    let body = world.spawn(1, Aabb::new([-10, 10, -10], [10, 30, 10]), [0, 0, 0], 1);
    assert_eq!(body, 1);
    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 18\n"));

    let artifacts = run(&registry, "level", text.as_bytes(), &[]).expect("auto world");
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].0, "level");
    assert_eq!(artifacts[0].1, text.as_bytes(), "canonical world unchanged");
    assert_eq!(
        expect_single(&registry, "level", &artifacts[0].1, &[]),
        artifacts[0].1,
        "second import is byte-stable"
    );
    let explicit = expect_single(&registry, "level", text.as_bytes(), &[("format", "world")]);
    assert_eq!(explicit, text.as_bytes());
}

#[test]
fn level_importer_rejects_bad_format_header_and_text() {
    let registry = builtin_registry();
    let message = expect_importer_error(
        run(
            &registry,
            "level",
            b"trit-scene 1\n",
            &[("format", "bogus")],
        ),
        "level",
    );
    assert!(message.contains("unknown level format"), "{message}");

    expect_importer_error(run(&registry, "level", b"", &[]), "level");
    expect_importer_error(
        run(&registry, "level", b"trit-scene 2\nnext_id 1\n", &[]),
        "level",
    );
    expect_importer_error(
        run(&registry, "level", b"not a level\n", &[("format", "scene")]),
        "level",
    );
    expect_importer_error(
        run(
            &registry,
            "level",
            b"trit-world 14\n",
            &[("format", "scene")],
        ),
        "level",
    );
    expect_importer_error(
        run(
            &registry,
            "level",
            b"trit-scene 1\nnext_id 1\n",
            &[("format", "world")],
        ),
        "level",
    );
    expect_importer_error(run(&registry, "level", b"\xFF\xFE", &[]), "level");

    // Corrupt scene body with a valid header.
    let mut scene = Scene::new();
    let entity = scene.try_spawn().expect("spawn");
    scene.set_name(entity, "x").expect("name");
    let mut broken = scene.to_text();
    broken.push_str("entity 99\n");
    expect_importer_error(run(&registry, "level", broken.as_bytes(), &[]), "level");

    // A corrupt world body with a valid header.
    let mut world = World::new(1000);
    world.add_static(1, Aabb::new([-10, -10, -10], [10, 10, 10]));
    let mut broken_world = world.to_scene_text();
    broken_world.push_str("body not-a-record\n");
    expect_importer_error(
        run(&registry, "level", broken_world.as_bytes(), &[]),
        "level",
    );
}

#[test]
fn anim_clip_importer_roundtrips_and_rejects_bad_clips() {
    let registry = builtin_registry();
    let entity = EntityId::new(1).expect("entity id");
    let track = Track::new(
        TrackTarget::new(entity, TrackProperty::Translation),
        vec![
            Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
            Keyframe::new(
                1_000_000,
                KeyframeValue::Vec3i([10, -20, 30]),
                Interpolation::EaseInOut,
            ),
        ],
    );
    let clip = AnimationClip::new(
        "walk",
        2_000_000_000,
        vec![track],
        vec![Marker::new(0, "start"), Marker::new(1_000_000, "mid")],
    )
    .expect("valid clip");
    let text = clip.to_text();

    let artifacts = run(&registry, "anim-clip", text.as_bytes(), &[]).expect("clip import");
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].0, "clip");
    assert_eq!(artifacts[0].1, text.as_bytes());
    assert_eq!(
        expect_single(&registry, "anim-clip", &artifacts[0].1, &[]),
        artifacts[0].1
    );

    // A valid clip with a missing final newline is accepted and canonicalized.
    let no_newline = text.strip_suffix('\n').expect("trailing newline");
    assert_eq!(
        expect_single(&registry, "anim-clip", no_newline.as_bytes(), &[]),
        text.as_bytes()
    );

    let message = expect_importer_error(
        run(
            &registry,
            "anim-clip",
            b"trit-anim-clip 1\nname \"x\"\n",
            &[],
        ),
        "anim-clip",
    );
    assert!(message.contains("invalid animation clip"), "{message}");
    expect_importer_error(run(&registry, "anim-clip", b"", &[]), "anim-clip");
    expect_importer_error(run(&registry, "anim-clip", b"\xFF", &[]), "anim-clip");
}

fn material_sample() -> &'static str {
    r#"{
      "textures": [
        { "id": 1, "path": "textures/floor.png" },
        { "id": 2, "path": "textures/stone.png" }
      ],
      "models": [
        { "id": 1, "path": "models/crystal_sentinel.glb" }
      ],
      "materials": [
        {
          "asset": 1,
          "base_color": [0.72, 0.86, 1.0, 1.0],
          "metallic": 0.15,
          "roughness": 0.82,
          "emissive": [0.0, 0.0, 0.0],
          "emissive_strength": 0.0,
          "texture": 1,
          "model": null,
          "uv_scale": 8.0
        },
        {
          "asset": 10,
          "base_color": [0.15, 0.90, 1.0, 1.0],
          "metallic": 0.25,
          "roughness": 0.18,
          "emissive": [0.15, 0.90, 1.0],
          "emissive_strength": 1.35,
          "texture": 2,
          "model": 1,
          "uv_scale": 2.0,
          "alpha": 0.5,
          "normal_strength": 2.0,
          "ibl_scale": 0.75
        }
      ]
    }"#
}

const MATERIAL_SAMPLE_CANONICAL: &str = concat!(
    r#"{"materials":["#,
    r#"{"asset":1,"base_color":[0.72,0.86,1.0,1.0],"emissive":[0.0,0.0,0.0],"emissive_strength":0.0,"metallic":0.15,"model":null,"roughness":0.82,"texture":1,"uv_scale":8.0},"#,
    r#"{"alpha":0.5,"asset":10,"base_color":[0.15,0.90,1.0,1.0],"emissive":[0.15,0.90,1.0],"emissive_strength":1.35,"ibl_scale":0.75,"metallic":0.25,"model":1,"normal_strength":2.0,"roughness":0.18,"texture":2,"uv_scale":2.0}"#,
    r#"],"models":[{"id":1,"path":"models/crystal_sentinel.glb"}],"#,
    r#""textures":[{"id":1,"path":"textures/floor.png"},{"id":2,"path":"textures/stone.png"}]}"#,
);

#[test]
fn material_manifest_accepts_sample_and_roundtrips() {
    let registry = builtin_registry();
    let artifacts = run(
        &registry,
        "material-manifest",
        material_sample().as_bytes(),
        &[],
    )
    .expect("sample manifest is valid");
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].0, "manifest");
    let canonical = String::from_utf8(artifacts[0].1.clone()).expect("utf8");
    assert_eq!(canonical, MATERIAL_SAMPLE_CANONICAL);
    assert!(!canonical.contains('\n'));
    assert!(!canonical.contains(' '));
    let again = expect_single(&registry, "material-manifest", &artifacts[0].1, &[]);
    assert_eq!(again, artifacts[0].1, "second import is byte-stable");
}

#[test]
fn material_manifest_accepts_minimal_and_optional_fields() {
    let registry = builtin_registry();
    assert_eq!(
        expect_single(&registry, "material-manifest", b"{}", &[]),
        b"{}"
    );
    assert_eq!(
        expect_single(
            &registry,
            "material-manifest",
            br#"{"textures":[],"materials":[],"models":[]}"#,
            &[]
        ),
        br#"{"materials":[],"models":[],"textures":[]}"#
    );

    let pairs = base_material_pairs();
    let doc = build_manifest(&[&pairs]);
    let canonical = expect_single(&registry, "material-manifest", doc.as_bytes(), &[]);
    assert_eq!(
        canonical,
        br#"{"materials":[{"asset":1,"base_color":[1.0,1.0,1.0,1.0],"emissive":[0.0,0.0,0.0],"emissive_strength":0.0,"metallic":0.5,"model":null,"roughness":0.5,"texture":null,"uv_scale":1.0}]}"#
    );

    // Boundary values are accepted.
    let edge = pairs_with("metallic", "0");
    let edge = replace_pair(edge, "roughness", "1");
    let edge = replace_pair(edge, "uv_scale", "1000.0");
    let doc = build_manifest(&[&edge]);
    assert!(run(&registry, "material-manifest", doc.as_bytes(), &[]).is_ok());

    let textured = with_extra(
        &pairs,
        &[
            ("alpha", "1.0"),
            ("normal_strength", "0"),
            ("ibl_scale", "100.0"),
        ],
    );
    let doc = build_manifest(&[&textured]);
    assert!(run(&registry, "material-manifest", doc.as_bytes(), &[]).is_ok());
}

fn base_material_pairs() -> Vec<(&'static str, &'static str)> {
    vec![
        ("asset", "1"),
        ("base_color", "[1.0,1.0,1.0,1.0]"),
        ("metallic", "0.5"),
        ("roughness", "0.5"),
        ("emissive", "[0.0,0.0,0.0]"),
        ("emissive_strength", "0.0"),
        ("texture", "null"),
        ("model", "null"),
        ("uv_scale", "1.0"),
    ]
}

fn pairs_with(key: &'static str, value: &'static str) -> Vec<(&'static str, &'static str)> {
    with_extra(&base_material_pairs(), &[(key, value)])
}

fn replace_pair(
    pairs: Vec<(&'static str, &'static str)>,
    key: &'static str,
    value: &'static str,
) -> Vec<(&'static str, &'static str)> {
    pairs
        .into_iter()
        .map(|(k, v)| if k == key { (k, value) } else { (k, v) })
        .collect()
}

fn pairs_without(key: &'static str) -> Vec<(&'static str, &'static str)> {
    base_material_pairs()
        .into_iter()
        .filter(|(k, _)| *k != key)
        .collect()
}

fn with_extra(
    pairs: &[(&'static str, &'static str)],
    extra: &[(&'static str, &'static str)],
) -> Vec<(&'static str, &'static str)> {
    let mut out = pairs.to_vec();
    for (key, value) in extra.iter().copied() {
        if let Some(slot) = out.iter_mut().find(|(existing, _)| *existing == key) {
            *slot = (key, value);
        } else {
            out.push((key, value));
        }
    }
    out
}

fn build_manifest(materials: &[&[(&str, &str)]]) -> String {
    let rendered: Vec<String> = materials
        .iter()
        .map(|pairs| {
            let body = pairs
                .iter()
                .map(|(key, value)| format!("\"{key}\":{value}"))
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{body}}}")
        })
        .collect();
    format!("{{\"materials\":[{}]}}", rendered.join(","))
}

#[test]
fn material_manifest_rejects_bad_schema() {
    let registry = builtin_registry();
    let assert_bad = |doc: &str, needle: &str| {
        let message = expect_importer_error(
            run(&registry, "material-manifest", doc.as_bytes(), &[]),
            "material-manifest",
        );
        assert!(
            message.contains(needle),
            "expected {needle:?} in error for {doc:?}, got {message}"
        );
    };

    assert_bad("[]", "top-level value must be an object");
    assert_bad("\"text\"", "top-level value must be an object");
    assert_bad(r#"{"unknown":[]}"#, "unknown field");
    assert_bad(r#"{"textures":{}}"#, "must be an array");
    assert_bad(r#"{"models":null}"#, "must be an array");
    assert_bad(r#"{"materials":1}"#, "must be an array");

    let pairs = base_material_pairs();

    // Missing required material fields.
    for field in [
        "asset",
        "base_color",
        "metallic",
        "roughness",
        "emissive",
        "emissive_strength",
        "texture",
        "model",
        "uv_scale",
    ] {
        let doc = build_manifest(&[&pairs_without(field)]);
        assert_bad(&doc, "missing required field");
    }

    // Unknown material field and wrong shapes.
    let extra = with_extra(&pairs, &[("unknown_field", "1")]);
    assert_bad(&build_manifest(&[&extra]), "unknown field");
    assert_bad(
        &build_manifest(&[&pairs_with("asset", "0")]),
        "must be positive",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("asset", "-1")]),
        "expected a positive integer",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("asset", "1.0")]),
        "expected a positive integer",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("asset", "1e2")]),
        "expected a positive integer",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("asset", "\"1\"")]),
        "expected a positive integer",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("base_color", "[1.0,1.0,1.0]")]),
        "exactly 4",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("base_color", "[1.0,1.0,1.0,1.0,1.0]")]),
        "exactly 4",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("base_color", "[1.0,1.0,1.0,1.5]")]),
        "0..=1",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("base_color", "[1.0,1.0,1.0,-0.1]")]),
        "0..=1",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("base_color", "\"red\"")]),
        "array of 4",
    );
    assert_bad(&build_manifest(&[&pairs_with("metallic", "1.01")]), "0..=1");
    assert_bad(
        &build_manifest(&[&pairs_with("roughness", "-0.01")]),
        "0..=1",
    );
    assert_bad(&build_manifest(&[&pairs_with("alpha", "1.5")]), "0..=1");
    assert_bad(
        &build_manifest(&[&pairs_with("alpha", "\"0.5\"")]),
        "must be a number",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("emissive", "[0.0,0.0]")]),
        "exactly 3",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("emissive", "[0.0,0.0,1.01]")]),
        "0..=1",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("emissive_strength", "-0.1")]),
        "0..=100",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("emissive_strength", "100.5")]),
        "0..=100",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("emissive_strength", "1e999")]),
        "out of range",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("normal_strength", "101")]),
        "0..=100",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("normal_strength", "-1")]),
        "0..=100",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("ibl_scale", "100.1")]),
        "0..=100",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("uv_scale", "0")]),
        "(0, 1000]",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("uv_scale", "-1.0")]),
        "(0, 1000]",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("uv_scale", "1000.5")]),
        "(0, 1000]",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("uv_scale", "1e999")]),
        "out of range",
    );
    // Unknown references.
    assert_bad(
        &build_manifest(&[&pairs_with("texture", "1")]),
        "references unknown texture id 1",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("model", "1")]),
        "references unknown model id 1",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("texture", "0")]),
        "must be positive",
    );
    assert_bad(
        &build_manifest(&[&pairs_with("texture", "1.0")]),
        "expected a positive integer",
    );

    // Duplicate material asset ids.
    assert_bad(
        &build_manifest(&[&pairs, &pairs]),
        "duplicate material asset id 1",
    );
}

#[test]
fn material_manifest_validates_texture_and_model_entries() {
    let registry = builtin_registry();
    let assert_bad = |doc: &str, needle: &str| {
        let message = expect_importer_error(
            run(&registry, "material-manifest", doc.as_bytes(), &[]),
            "material-manifest",
        );
        assert!(
            message.contains(needle),
            "expected {needle:?} in error for {doc:?}, got {message}"
        );
    };

    let good = r#"{"textures":[{"id":1,"path":"textures/a.png"}],"models":[{"id":1,"path":"models/a.glb"}]}"#;
    assert!(run(&registry, "material-manifest", good.as_bytes(), &[]).is_ok());

    assert_bad(
        r#"{"textures":[{"id":1,"path":"a.png"},{"id":1,"path":"b.png"}]}"#,
        "duplicate texture id 1",
    );
    assert_bad(
        r#"{"models":[{"id":2,"path":"a.glb"},{"id":2,"path":"b.glb"}]}"#,
        "duplicate model id 2",
    );
    assert_bad(
        r#"{"textures":[{"id":1}]}"#,
        "missing required field \"path\"",
    );
    assert_bad(
        r#"{"textures":[{"path":"a.png"}]}"#,
        "missing required field \"id\"",
    );
    assert_bad(
        r#"{"textures":[{"id":1,"path":"a.png","extra":1}]}"#,
        "unknown field",
    );
    assert_bad(
        r#"{"textures":[{"id":0,"path":"a.png"}]}"#,
        "must be positive",
    );
    assert_bad(r#"{"textures":[{"id":1,"path":1}]}"#, "must be a string");
    assert_bad(r#"{"textures":[{"id":1,"path":""}]}"#, "path is empty");
    assert_bad(r#"{"textures":[{"id":1,"path":"/abs.png"}]}"#, "absolute");
    assert_bad(r#"{"textures":[{"id":1,"path":"C:/abs.png"}]}"#, "colon");
    assert_bad(r#"{"textures":[{"id":1,"path":"../up.png"}]}"#, "'..'");
    assert_bad(r#"{"textures":[{"id":1,"path":"a\\b.png"}]}"#, "backslash");
    assert_bad(
        r#"{"textures":[{"id":1,"path":"a//b.png"}]}"#,
        "empty path components",
    );
    assert_bad(r#"{"textures":[{"id":1,"path":"a/./b.png"}]}"#, "'.'");
    assert_bad(
        r#"{"textures":[{"id":1,"path":"a/\u0000b.png"}]}"#,
        "control",
    );
    assert_bad(
        r#"{"models":[{"id":1,"path":"a.glb"},{"id":1,"path":"b.glb"}]}"#,
        "duplicate model id 1",
    );
    assert!(run(&registry, "material-manifest", br#"{"textures":[]}"#, &[]).is_ok());
}

#[test]
fn material_manifest_rejects_bad_json_and_non_utf8() {
    let registry = builtin_registry();
    let message = expect_importer_error(
        run(&registry, "material-manifest", b"{", &[]),
        "material-manifest",
    );
    assert!(message.contains("invalid JSON"), "{message}");
    let message = expect_importer_error(
        run(
            &registry,
            "material-manifest",
            br#"{"materials":[],"materials":[]}"#,
            &[],
        ),
        "material-manifest",
    );
    assert!(message.contains("duplicate object key"), "{message}");
    expect_importer_error(
        run(&registry, "material-manifest", b"\xFF\xFE", &[]),
        "material-manifest",
    );
}

#[test]
fn every_importer_emits_its_documented_label() {
    let registry = builtin_registry();
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("text", b"hello".to_vec(), "text"),
        ("json", b"{\"a\":1}".to_vec(), "json"),
        ("anim-clip", empty_clip_text(), "clip"),
        ("material-manifest", b"{}".to_vec(), "manifest"),
    ];
    for (name, source, label) in cases {
        let artifacts = run(&registry, name, &source, &[]).expect("import");
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].0, label, "label for {name}");
    }
    let mut scene = Scene::new();
    scene.try_spawn().expect("spawn");
    let artifacts = run(&registry, "level", scene.to_text().as_bytes(), &[]).expect("level");
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].0, "level");
}

fn empty_clip_text() -> Vec<u8> {
    let clip = AnimationClip::new("empty", 1_000, Vec::new(), Vec::new()).expect("clip");
    clip.to_text().into_bytes()
}

#[test]
fn importer_ids_and_asset_guids_are_reported_in_errors() {
    let registry = builtin_registry();
    let guid: AssetGuid = common::guid(0x42);
    let importer = registry.get("json").expect("json importer");
    let settings = BTreeMap::new();
    let input = ImportInput {
        guid,
        path: "bad.json",
        settings: &settings,
        source: b"{",
    };
    match importer.import(&input) {
        Err(CookError::Importer {
            asset, importer, ..
        }) => {
            assert_eq!(asset, guid);
            assert_eq!(importer.as_str(), "json");
        }
        other => panic!("unexpected result: {other:?}"),
    }
}
