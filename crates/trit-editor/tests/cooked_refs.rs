//! Cooked asset resolution for asset references.

mod common;

use std::fs;

use common::{eid, fnv1a_128_hex, int, scene_with, text, ArtifactSpec, CookedFixture, TempDir};
use trit_editor::{
    locate_asset_refs_cooked, locate_asset_refs_for_guid, resolve_asset_ref, AssetRefRules,
    AssetRefTarget, AssetRefValue, CookedArtifactInfo, CookedAssetLookup, CookedAssetResolution,
    ResolvedWorkspaceAssetRef, SceneDocument, SceneWorkspace, WorkspaceAssetRef,
};
use trit_scene::SceneError;

const GUID_A: &str = "00000000000000000000000000000001";
const GUID_B: &str = "00000000000000000000000000000002";
const GUID_C: &str = "00000000000000000000000000000003";
const GUID_D: &str = "00000000000000000000000000000004";
const GUID_E: &str = "abcdef00000000000000000000000001";

const GUID_A_TEXT: &str = "00000000-0000-0000-0000-000000000001";
const GUID_B_TEXT: &str = "00000000-0000-0000-0000-000000000002";
const GUID_C_TEXT: &str = "00000000-0000-0000-0000-000000000003";
const GUID_D_TEXT: &str = "00000000-0000-0000-0000-000000000004";
const GUID_E_TEXT: &str = "abcdef00-0000-0000-0000-000000000001";

fn fixture(dir: &TempDir) -> CookedFixture {
    let a = [
        ArtifactSpec {
            label: "asset_id",
            bytes: b"7\n",
        },
        ArtifactSpec {
            label: "level",
            bytes: b"level-data",
        },
    ];
    let b = [ArtifactSpec {
        label: "mesh",
        bytes: b"mesh-bytes",
    }];
    let c = [
        ArtifactSpec {
            label: "asset_id",
            bytes: b"9",
        },
        ArtifactSpec {
            label: "texture",
            bytes: b"tex",
        },
    ];
    let e = [ArtifactSpec {
        label: "data",
        bytes: b"abc",
    }];
    CookedFixture::new(
        dir,
        &[
            (GUID_A, &a[..]),
            (GUID_B, &b[..]),
            (GUID_C, &c[..]),
            (GUID_D, &[][..]),
            (GUID_E, &e[..]),
        ],
    )
}

fn artifact(label: &str, bytes: &[u8]) -> CookedArtifactInfo {
    CookedArtifactInfo {
        label: label.to_owned(),
        hash: fnv1a_128_hex(bytes),
        bytes: bytes.len() as u64,
    }
}

fn expected_a() -> CookedAssetResolution {
    CookedAssetResolution {
        guid: GUID_A_TEXT.to_owned(),
        numeric_id: Some(7),
        artifacts: vec![
            artifact("asset_id", b"7\n"),
            artifact("level", b"level-data"),
        ],
    }
}

#[test]
fn resolve_numeric_and_guid_text_against_cooked_manifest() {
    let dir = TempDir::new("cooked-resolve");
    let fixture = fixture(&dir);
    let lookup = CookedAssetLookup::load(&fixture.cache_root, &fixture.manifest_path).unwrap();
    assert_eq!(lookup.library().len(), 5);

    // numeric target resolves through the asset_id index
    let resolved = lookup.resolve(&AssetRefTarget::Number(7)).unwrap();
    assert_eq!(resolved, expected_a());
    assert_eq!(lookup.resolve_numeric(7).unwrap(), expected_a());
    assert_eq!(
        resolve_asset_ref(lookup.library(), &AssetRefTarget::Number(7)).unwrap(),
        expected_a()
    );

    // canonical decimal text resolves like a number
    assert_eq!(
        lookup
            .resolve(&AssetRefTarget::Text("7".to_owned()))
            .unwrap(),
        expected_a()
    );
    let nine = lookup
        .resolve(&AssetRefTarget::Text("9".to_owned()))
        .unwrap();
    assert_eq!(nine.guid, GUID_C_TEXT);
    assert_eq!(nine.numeric_id, Some(9));
    assert_eq!(
        nine.artifacts,
        vec![artifact("asset_id", b"9"), artifact("texture", b"tex")]
    );

    // GUID text resolves in both layouts and case, with reverse numeric id
    for input in [
        GUID_A_TEXT.to_owned(),
        GUID_A.to_owned(),
        GUID_E_TEXT.to_uppercase(),
        GUID_E.to_uppercase(),
    ] {
        let resolution = lookup
            .resolve(&AssetRefTarget::Text(input.clone()))
            .unwrap_or_else(|| panic!("{input} must resolve"));
        if resolution.guid == GUID_A_TEXT {
            assert_eq!(resolution, expected_a());
        } else {
            assert_eq!(
                resolution,
                CookedAssetResolution {
                    guid: GUID_E_TEXT.to_owned(),
                    numeric_id: None,
                    artifacts: vec![artifact("data", b"abc")],
                }
            );
        }
    }
    let b = lookup
        .resolve(&AssetRefTarget::Text(GUID_B_TEXT.to_owned()))
        .unwrap();
    assert_eq!(b.guid, GUID_B_TEXT);
    assert_eq!(b.numeric_id, None);
    assert_eq!(b.artifacts, vec![artifact("mesh", b"mesh-bytes")]);
    let d = lookup
        .resolve(&AssetRefTarget::Text(GUID_D_TEXT.to_owned()))
        .unwrap();
    assert_eq!(d.guid, GUID_D_TEXT);
    assert_eq!(d.numeric_id, None);
    assert!(d.artifacts.is_empty());

    // unmapped, non-canonical and malformed references resolve to nothing
    for target in [
        AssetRefTarget::Number(0),
        AssetRefTarget::Number(8),
        AssetRefTarget::Text("0".to_owned()),
        AssetRefTarget::Text("007".to_owned()),
        AssetRefTarget::Text("-7".to_owned()),
        AssetRefTarget::Text(" 7".to_owned()),
        AssetRefTarget::Text("7x".to_owned()),
        AssetRefTarget::Text(String::new()),
        AssetRefTarget::Text("hero".to_owned()),
        AssetRefTarget::Text("12345678901234567890123456789012".to_owned()),
        AssetRefTarget::Text("00000000-0000-0000-0000-0000000000ff".to_owned()),
        AssetRefTarget::Text("not-a-guid".to_owned()),
    ] {
        assert_eq!(lookup.resolve(&target), None, "{target:?}");
    }
}

#[test]
fn resolve_value_and_canonical_guid_helpers() {
    let dir = TempDir::new("cooked-value");
    let fixture = fixture(&dir);
    let lookup = CookedAssetLookup::load(&fixture.cache_root, &fixture.manifest_path).unwrap();

    assert_eq!(
        lookup.resolve_value(&AssetRefValue::Int(7)).unwrap(),
        expected_a()
    );
    assert_eq!(
        lookup
            .resolve_value(&AssetRefValue::Text("7".to_owned()))
            .unwrap(),
        expected_a()
    );
    assert_eq!(
        lookup
            .resolve_value(&AssetRefValue::Text(GUID_E.to_owned()))
            .unwrap()
            .guid,
        GUID_E_TEXT
    );
    assert_eq!(lookup.resolve_value(&AssetRefValue::Int(0)), None);
    assert_eq!(lookup.resolve_value(&AssetRefValue::Int(-7)), None);
    assert_eq!(lookup.resolve_value(&AssetRefValue::Int(8)), None);
    assert_eq!(
        lookup.resolve_value(&AssetRefValue::Text("missing".to_owned())),
        None
    );
    assert_eq!(
        lookup.resolve_value(&AssetRefValue::Text(String::new())),
        None
    );

    assert_eq!(
        lookup.canonical_guid(GUID_A_TEXT),
        Some(GUID_A_TEXT.to_owned())
    );
    assert_eq!(lookup.canonical_guid(GUID_A), Some(GUID_A_TEXT.to_owned()));
    assert_eq!(
        lookup.canonical_guid(&GUID_E_TEXT.to_uppercase()),
        Some(GUID_E_TEXT.to_owned())
    );
    assert_eq!(
        lookup.canonical_guid(&GUID_E.to_uppercase()),
        Some(GUID_E_TEXT.to_owned())
    );
    // canonical_guid parses even when the GUID is not in the library
    assert_eq!(
        lookup.canonical_guid("000000000000000000000000000000ff"),
        Some("00000000-0000-0000-0000-0000000000ff".to_owned())
    );
    for bad in [
        "",
        "0001",
        "0000000000000000000000000000000g",
        "00000000-0000-0000-0000-00000000001",
        "00000000-0000-0000-0000-000000000001-",
        "{00000000-0000-0000-0000-000000000001}",
    ] {
        assert_eq!(lookup.canonical_guid(bad), None, "{bad:?}");
    }
}

#[test]
fn locate_cooked_refs_in_workspace_and_reverse_guid_lookup() {
    let dir = TempDir::new("cooked-workspace");
    let fixture = fixture(&dir);
    let lookup = CookedAssetLookup::load(&fixture.cache_root, &fixture.manifest_path).unwrap();

    let mut alpha = scene_with(&[
        (
            Some("a1"),
            &[
                ("render.asset", int(7)),
                ("asset", text("hero")),
                ("texture", text("7")),
                ("model", text(GUID_B_TEXT)),
            ],
        ),
        (
            Some("a2"),
            &[
                ("asset", text(&GUID_E.to_uppercase())),
                ("render.asset", int(99)),
            ],
        ),
    ]);
    alpha.set_component(eid(1), "custom", int(7)).unwrap();
    let zeta = scene_with(&[(
        Some("z1"),
        &[("asset", int(7)), ("texture", text(GUID_A_TEXT))],
    )]);
    let mut workspace = SceneWorkspace::new();
    workspace
        .insert_scene("alpha", SceneDocument::new(alpha).unwrap())
        .unwrap();
    workspace
        .insert_scene("zeta", SceneDocument::new(zeta).unwrap())
        .unwrap();

    let rules = AssetRefRules::default();
    let by_number =
        locate_asset_refs_cooked(&workspace, &rules, &AssetRefTarget::Number(7), &lookup).unwrap();
    assert_eq!(by_number.len(), 2);
    assert_eq!(
        by_number
            .iter()
            .map(|row| (
                row.reference.scene.as_str(),
                row.reference.entity,
                row.reference.component.as_str(),
                row.cooked.as_ref().unwrap().guid.as_str()
            ))
            .collect::<Vec<_>>(),
        vec![
            ("alpha", eid(1), "render.asset", GUID_A_TEXT),
            ("zeta", eid(1), "asset", GUID_A_TEXT),
        ]
    );

    // exact text matches attach the resolution or report unresolved
    let hero = locate_asset_refs_cooked(
        &workspace,
        &rules,
        &AssetRefTarget::Text("hero".to_owned()),
        &lookup,
    )
    .unwrap();
    assert_eq!(hero.len(), 1);
    assert_eq!(
        hero[0],
        ResolvedWorkspaceAssetRef {
            reference: WorkspaceAssetRef {
                scene: "alpha".to_owned(),
                entity: eid(1),
                component: "asset".to_owned(),
                value: AssetRefValue::Text("hero".to_owned()),
            },
            cooked: None,
        }
    );
    let numeric_text = locate_asset_refs_cooked(
        &workspace,
        &rules,
        &AssetRefTarget::Text("7".to_owned()),
        &lookup,
    )
    .unwrap();
    assert_eq!(numeric_text.len(), 1);
    assert_eq!(numeric_text[0].reference.component, "texture");
    assert_eq!(numeric_text[0].cooked.as_ref().unwrap(), &expected_a());
    let guid_b = locate_asset_refs_cooked(
        &workspace,
        &rules,
        &AssetRefTarget::Text(GUID_B_TEXT.to_owned()),
        &lookup,
    )
    .unwrap();
    assert_eq!(guid_b.len(), 1);
    assert_eq!(guid_b[0].cooked.as_ref().unwrap().guid, GUID_B_TEXT);
    // default rules ignore the custom component
    let custom =
        locate_asset_refs_cooked(&workspace, &rules, &AssetRefTarget::Number(7), &lookup).unwrap();
    assert!(custom.iter().all(|row| row.reference.component != "custom"));

    // reverse lookup by GUID: numeric ids mapped to the GUID plus GUID text
    let rows = locate_asset_refs_for_guid(&workspace, &rules, GUID_A_TEXT, &lookup).unwrap();
    let keys: Vec<(&str, u64, &str)> = rows
        .iter()
        .map(|row| {
            (
                row.reference.scene.as_str(),
                row.reference.entity.get(),
                row.reference.component.as_str(),
            )
        })
        .collect();
    assert_eq!(
        keys,
        vec![
            ("alpha", 1, "render.asset"),
            ("alpha", 1, "texture"),
            ("zeta", 1, "asset"),
            ("zeta", 1, "texture"),
        ]
    );
    assert!(rows
        .iter()
        .all(|row| row.cooked.as_ref().unwrap().guid == GUID_A_TEXT));
    assert!(rows
        .iter()
        .all(|row| row.cooked.as_ref().unwrap().numeric_id == Some(7)));

    // 32-hex and upper-case spellings find the same GUID
    let same = locate_asset_refs_for_guid(&workspace, &rules, GUID_A, &lookup).unwrap();
    assert_eq!(same, rows);
    let e_rows =
        locate_asset_refs_for_guid(&workspace, &rules, &GUID_E_TEXT.to_uppercase(), &lookup)
            .unwrap();
    assert_eq!(e_rows.len(), 1);
    assert_eq!(e_rows[0].reference.entity, eid(2));
    assert_eq!(e_rows[0].reference.component, "asset");
    assert_eq!(e_rows[0].cooked.as_ref().unwrap().guid, GUID_E_TEXT);

    let b_rows = locate_asset_refs_for_guid(&workspace, &rules, GUID_B, &lookup).unwrap();
    assert_eq!(b_rows.len(), 1);
    assert_eq!(b_rows[0].reference.component, "model");

    // unreferenced, unknown or malformed GUIDs yield no rows
    assert!(
        locate_asset_refs_for_guid(&workspace, &rules, GUID_C_TEXT, &lookup)
            .unwrap()
            .is_empty()
    );
    assert!(
        locate_asset_refs_for_guid(&workspace, &rules, GUID_D_TEXT, &lookup)
            .unwrap()
            .is_empty()
    );
    assert!(locate_asset_refs_for_guid(
        &workspace,
        &rules,
        "000000000000000000000000000000ff",
        &lookup
    )
    .unwrap()
    .is_empty());
    assert!(
        locate_asset_refs_for_guid(&workspace, &rules, "bogus", &lookup)
            .unwrap()
            .is_empty()
    );

    // invalid rules are rejected
    let bad = AssetRefRules {
        components: vec!["BAD".to_owned()],
    };
    assert!(matches!(
        locate_asset_refs_cooked(&workspace, &bad, &AssetRefTarget::Number(7), &lookup),
        Err(SceneError::InvalidComponentName(_))
    ));
    assert!(matches!(
        locate_asset_refs_for_guid(&workspace, &bad, GUID_A_TEXT, &lookup),
        Err(SceneError::InvalidComponentName(_))
    ));
}

#[test]
fn load_rejects_bad_manifests_and_bad_caches() {
    let dir = TempDir::new("cooked-errors");
    let missing_manifest = dir.join("missing.manifest");
    let error = CookedAssetLookup::load(dir.join("cache"), &missing_manifest).unwrap_err();
    assert!(error.to_string().contains("missing.manifest"), "{error}");

    let bad_manifest = dir.join("bad.manifest");
    fs::write(&bad_manifest, "not a manifest\n").unwrap();
    let error = CookedAssetLookup::load(dir.join("cache"), &bad_manifest).unwrap_err();
    assert!(!error.to_string().is_empty());

    // missing cached artifact
    let fixture = fixture(&dir);
    let lookup = CookedAssetLookup::load(&fixture.cache_root, &fixture.manifest_path).unwrap();
    let mesh_hash = fnv1a_128_hex(b"mesh-bytes");
    let mesh_path = fixture
        .cache_root
        .join("artifacts")
        .join(&mesh_hash[..2])
        .join(format!("{mesh_hash}.bin"));
    assert!(mesh_path.is_file());
    let saved = fs::read(&mesh_path).unwrap();
    fs::remove_file(&mesh_path).unwrap();
    let error = CookedAssetLookup::load(&fixture.cache_root, &fixture.manifest_path).unwrap_err();
    assert!(
        error.to_string().contains("missing") || error.to_string().contains("mesh"),
        "{error}"
    );
    // corrupt cached artifact
    fs::write(&mesh_path, b"corrupted bytes").unwrap();
    let error = CookedAssetLookup::load(&fixture.cache_root, &fixture.manifest_path).unwrap_err();
    assert!(!error.to_string().is_empty());
    // restoring the artifact makes the lookup load again
    fs::write(&mesh_path, &saved).unwrap();
    assert!(CookedAssetLookup::load(&fixture.cache_root, &fixture.manifest_path).is_ok());
    assert_eq!(lookup.library().len(), 5);

    // duplicate numeric ids are rejected by the library
    let dup_dir = TempDir::new("cooked-dup");
    let a = [ArtifactSpec {
        label: "asset_id",
        bytes: b"5\n",
    }];
    let b = [ArtifactSpec {
        label: "asset_id",
        bytes: b"5",
    }];
    let dup = CookedFixture::new(&dup_dir, &[(GUID_A, &a[..]), (GUID_B, &b[..])]);
    let error = CookedAssetLookup::load(&dup.cache_root, &dup.manifest_path).unwrap_err();
    assert!(error.to_string().contains("numeric"), "{error}");

    // invalid asset_id artifact content is rejected
    let bad_dir = TempDir::new("cooked-badid");
    let invalid = [ArtifactSpec {
        label: "asset_id",
        bytes: b"not-a-number",
    }];
    let bad = CookedFixture::new(&bad_dir, &[(GUID_A, &invalid[..])]);
    let error = CookedAssetLookup::load(&bad.cache_root, &bad.manifest_path).unwrap_err();
    assert!(error.to_string().contains("numeric"), "{error}");
}
