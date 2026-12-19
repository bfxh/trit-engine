mod common;

use std::fs;
use std::io::Write as _;

use common::{guid, importer_id, TempDir};
use trit_cook::{
    AssetGuid, ContentHash, CookEntry, CookError, CookManifest, CookedArtifact, MANIFEST_HEADER,
    MAX_ARTIFACTS_PER_ASSET, MAX_ARTIFACT_BYTES, MAX_MANIFEST_BYTES,
};

fn ghex(byte: u8) -> String {
    guid(byte).to_hex()
}

fn artifact(label: &str, bytes: &[u8]) -> CookedArtifact {
    CookedArtifact {
        label: label.to_string(),
        hash: ContentHash::of(bytes),
        bytes: bytes.len() as u64,
    }
}

fn entry(guid_byte: u8, deps: &[u8], artifacts: &[(&str, &[u8])]) -> CookEntry {
    let mut dependencies: Vec<AssetGuid> = deps.iter().map(|&d| guid(d)).collect();
    dependencies.sort_unstable();
    dependencies.dedup();
    let mut list: Vec<CookedArtifact> = artifacts
        .iter()
        .map(|(label, bytes)| artifact(label, bytes))
        .collect();
    list.sort_by(|left, right| left.label.cmp(&right.label));
    CookEntry {
        guid: guid(guid_byte),
        source_hash: ContentHash::of(&[guid_byte]),
        importer: importer_id("echo"),
        importer_version: 1,
        settings_digest: ContentHash::of(b"settings"),
        cache_key: ContentHash::of(&[guid_byte, 99]),
        dependencies,
        artifacts: list,
    }
}

fn indexed_guid(index: u32) -> AssetGuid {
    let mut bytes = [0u8; 16];
    bytes[12..].copy_from_slice(&index.to_be_bytes());
    AssetGuid::from_bytes(bytes)
}

fn canonical_asset_line(guid_byte: u8) -> String {
    format!(
        "asset {} {} echo 1 {} {}",
        ghex(guid_byte),
        ContentHash::of(&[guid_byte]).to_hex(),
        ContentHash::of(b"settings").to_hex(),
        ContentHash::of(&[guid_byte, 99]).to_hex()
    )
}

fn assert_invalid(text: &str, context: &str) {
    match CookManifest::from_text(text) {
        Err(CookError::InvalidManifest { .. }) => {}
        other => panic!("expected InvalidManifest for {context:?}, text={text:?}, got {other:?}"),
    }
}

#[test]
fn manifest_text_is_canonical_and_roundtrips() {
    let empty = CookManifest::new();
    assert_eq!(empty, CookManifest::empty());
    assert_eq!(empty, CookManifest::default());
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(CookManifest::from_text(&empty.to_text()).unwrap(), empty);
    assert_eq!(empty.to_text(), format!("{MANIFEST_HEADER}\nend\n"));
    assert_eq!(empty.try_to_text().unwrap(), empty.to_text());

    let mut manifest = CookManifest::new();
    let single = entry(2, &[1], &[("b", b"xy"), ("a", b"abc")]);
    manifest.insert(single.clone()).unwrap();
    let expected = format!(
        "{MANIFEST_HEADER}\n\
         {}\n\
         dep {} {}\n\
         artifact {} a {} 3\n\
         artifact {} b {} 2\n\
         end\n",
        canonical_asset_line(2),
        ghex(2),
        ghex(1),
        ghex(2),
        ContentHash::of(b"abc").to_hex(),
        ghex(2),
        ContentHash::of(b"xy").to_hex(),
    );
    assert_eq!(manifest.to_text(), expected);
    assert_eq!(manifest.try_to_text().unwrap(), expected);
    assert_eq!(CookManifest::from_text(&expected).unwrap(), manifest);

    // Insertion order does not matter; entries are emitted in GUID order.
    assert!(manifest
        .insert(entry(3, &[], &[("only", b"z")]))
        .unwrap()
        .is_none());
    assert!(manifest.insert(entry(1, &[], &[])).unwrap().is_none());
    let guids: Vec<AssetGuid> = manifest.entries().map(|item| item.guid).collect();
    assert_eq!(guids, vec![guid(1), guid(2), guid(3)]);
    let text = manifest.to_text();
    let parsed = CookManifest::from_text(&text).unwrap();
    assert_eq!(parsed, manifest);
    assert_eq!(parsed.to_text(), text);
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed.get(guid(2)).unwrap(), &single);
    assert!(parsed.contains_key(guid(3)));
    assert!(!parsed.contains_key(guid(9)));

    // Replacing an entry returns the previous value.
    let mut replacement = single.clone();
    replacement.importer_version = 7;
    let previous = manifest.insert(replacement.clone()).unwrap();
    assert_eq!(previous, Some(single));
    assert_eq!(manifest.get(guid(2)).unwrap().importer_version, 7);
    assert_eq!(manifest.remove(guid(2)), Some(replacement));
    assert!(manifest.get(guid(2)).is_none());
    assert_eq!(manifest.remove(guid(2)), None);
    assert_eq!(
        CookManifest::from_text(&manifest.to_text()).unwrap(),
        manifest
    );

    // Two artifacts with the same content hash under different labels are valid.
    let mut shared = CookManifest::new();
    shared
        .insert(entry(5, &[], &[("one", b"same"), ("two", b"same")]))
        .unwrap();
    let parsed_shared = CookManifest::from_text(&shared.to_text()).unwrap();
    assert_eq!(parsed_shared, shared);
    assert_eq!(parsed_shared.get(guid(5)).unwrap().artifacts.len(), 2);
}

#[test]
fn manifest_from_text_rejects_header_and_structure_errors() {
    let mut base_manifest = CookManifest::new();
    base_manifest
        .insert(entry(1, &[], &[("a", b"abc")]))
        .unwrap();
    base_manifest
        .insert(entry(2, &[1], &[("a", b"xyz")]))
        .unwrap();
    let base = base_manifest.to_text();
    assert_eq!(CookManifest::from_text(&base).unwrap(), base_manifest);

    assert_invalid("", "empty text");
    assert_invalid("trit-cook-manifest 2\nend\n", "wrong version");
    assert_invalid("trit-cook-manifests 1\nend\n", "wrong magic");
    assert_invalid("trit-cook-manifest 1\r\nend\r\n", "CRLF");
    assert_invalid("trit-cook-manifest 1\nend", "missing final newline");
    assert_invalid("trit-cook-manifest 1\n\nend\n", "empty line");
    assert_invalid("trit-cook-manifest 1\nfoo bar\nend\n", "unknown field");
    assert_invalid("trit-cook-manifest 1\n", "missing end");
    assert_invalid(&format!("{base}extra\n"), "trailing line");
    assert_invalid("trit-cook-manifest 1\nend extra\n", "end with fields");
    assert_invalid(
        &format!("trit-cook-manifest 1\ndep {} {}\nend\n", ghex(2), ghex(1)),
        "dep before asset",
    );
    assert_invalid(
        &format!(
            "trit-cook-manifest 1\nartifact {} a {} 0\nend\n",
            ghex(1),
            ContentHash::of(b"").to_hex()
        ),
        "artifact before asset",
    );
    assert_invalid("trit-cook-manifest 1\nend\nasset junk\n", "entry after end");
    assert_invalid(&format!("{base}\nend extra\n"), "extra end line");

    // Missing end reports the last line.
    match CookManifest::from_text("trit-cook-manifest 1\nasset broken\n") {
        Err(CookError::InvalidManifest { line, .. }) => assert_eq!(line, 2),
        other => panic!("unexpected: {other:?}"),
    }
    match CookManifest::from_text("trit-cook-manifest 1\n") {
        Err(CookError::InvalidManifest { line, .. }) => assert_eq!(line, 1),
        other => panic!("unexpected: {other:?}"),
    }

    // Descending asset order.
    let g1_line = canonical_asset_line(1);
    let g2_line = canonical_asset_line(2);
    let swapped = base
        .replacen(&g1_line, "SWAP", 1)
        .replacen(&g2_line, &g1_line, 1)
        .replacen("SWAP", &g2_line, 1);
    assert_invalid(&swapped, "descending asset order");

    // A line longer than the text-line limit is rejected by the line splitter.
    let long_line = format!("trit-cook-manifest 1\n{}\nend\n", "x".repeat(3000));
    assert_invalid(&long_line, "overlong line");

    // Duplicate asset GUID.
    let dup = format!(
        "trit-cook-manifest 1\n{}\n{}\nend\n",
        canonical_asset_line(1),
        canonical_asset_line(1)
    );
    assert_invalid(&dup, "duplicate asset");

    // Dependency attached to the wrong asset.
    let wrong_dep = base.replacen(
        &format!("dep {} {}", ghex(2), ghex(1)),
        &format!("dep {} {}", ghex(3), ghex(1)),
        1,
    );
    assert_invalid(&wrong_dep, "dep for wrong asset");

    // Artifact attached to the wrong asset.
    let wrong_artifact = base.replacen(
        &format!("artifact {} a", ghex(1)),
        &format!("artifact {} a", ghex(2)),
        1,
    );
    assert_invalid(&wrong_artifact, "artifact for wrong asset");

    // Dependencies must come before artifacts.
    let artifact_first = format!(
        "trit-cook-manifest 1\n{}\nartifact {} a {} 3\ndep {} {}\nend\n",
        canonical_asset_line(2),
        ghex(2),
        ContentHash::of(b"abc").to_hex(),
        ghex(2),
        ghex(1)
    );
    assert_invalid(&artifact_first, "dep after artifact");
}

#[test]
fn manifest_from_text_rejects_field_errors() {
    let g1 = ghex(1);
    let h = ContentHash::of(b"x").to_hex();
    let s = ContentHash::of(b"s").to_hex();
    let c = ContentHash::of(b"c").to_hex();
    let asset_line = |guid_token: &str,
                      importer: &str,
                      version: &str,
                      source: &str,
                      settings: &str,
                      key: &str| {
        format!("asset {guid_token} {source} {importer} {version} {settings} {key}")
    };

    // Valid baseline sanity check.
    let good = format!(
        "trit-cook-manifest 1\n{}\nend\n",
        asset_line(&g1, "echo", "1", &h, &s, &c)
    );
    assert!(CookManifest::from_text(&good).is_ok());

    let invalid_lines = [
        asset_line(&g1, "echo", "1", &h, &s, &c).replacen("asset ", "asset  ", 1),
        format!("{} extra", asset_line(&g1, "echo", "1", &h, &s, &c)),
        format!("asset {g1} {h} echo 1 {s}"),
        asset_line(&"AB".repeat(16), "echo", "1", &h, &s, &c),
        asset_line(&guid(1).to_string(), "echo", "1", &h, &s, &c),
        asset_line(&g1, "echo", "1", &h.to_uppercase(), &s, &c),
        asset_line(&g1, "echo", "1", "xyz", &s, &c),
        asset_line(&g1, "Bad", "1", &h, &s, &c),
        asset_line(&g1, "echo", "01", &h, &s, &c),
        asset_line(&g1, "echo", "+1", &h, &s, &c),
        asset_line(&g1, "echo", "4294967296", &h, &s, &c),
        asset_line(&g1, "echo", "1", &h, &h, "nothex"),
    ];
    for line in &invalid_lines {
        let text = format!("trit-cook-manifest 1\n{line}\nend\n");
        assert_invalid(&text, line);
    }

    let header = "trit-cook-manifest 1\n";
    let base_asset = asset_line(&g1, "echo", "1", &h, &s, &c);
    let artifact_line =
        |label: &str, hash: &str, bytes: &str| format!("artifact {g1} {label} {hash} {bytes}");
    let dep_line = |dependency: &str| format!("dep {g1} {dependency}");

    let invalid_documents = [
        // Dependency order and uniqueness.
        format!(
            "{header}{base_asset}\n{}\n{}\nend\n",
            dep_line(&ghex(3)),
            dep_line(&ghex(2))
        ),
        format!(
            "{header}{base_asset}\n{}\n{}\nend\n",
            dep_line(&ghex(2)),
            dep_line(&ghex(2))
        ),
        format!("{header}{base_asset}\n{}\nend\n", dep_line("bad")),
        format!("{header}{base_asset}\n{}\nend\n", dep_line("nothex")),
        // Artifact labels.
        format!(
            "{header}{base_asset}\n{}\nend\n",
            artifact_line("Bad", &h, "1")
        ),
        format!(
            "{header}{base_asset}\n{}\nend\n",
            artifact_line("UPPER", &h, "1")
        ),
        format!(
            "{header}{base_asset}\n{}\nend\n",
            artifact_line(&"l".repeat(65), &h, "1")
        ),
        format!(
            "{header}{base_asset}\n{}\n{}\nend\n",
            artifact_line("b", &h, "1"),
            artifact_line("a", &h, "1")
        ),
        format!(
            "{header}{base_asset}\n{}\n{}\nend\n",
            artifact_line("a", &h, "1"),
            artifact_line("a", &h, "1")
        ),
        format!("{header}{base_asset}\nartifact {g1} a {h} 1 extra\nend\n"),
        format!("{header}{base_asset}\nartifact {g1} a {h}\nend\n"),
        // Artifact hashes and byte counts.
        format!(
            "{header}{base_asset}\n{}\nend\n",
            artifact_line("a", &h.to_uppercase(), "1")
        ),
        format!(
            "{header}{base_asset}\n{}\nend\n",
            artifact_line("a", "zz", "1")
        ),
        format!(
            "{header}{base_asset}\n{}\nend\n",
            artifact_line("a", &h, "01")
        ),
        format!(
            "{header}{base_asset}\n{}\nend\n",
            artifact_line("a", &h, "+1")
        ),
        format!(
            "{header}{base_asset}\n{}\nend\n",
            artifact_line("a", &h, "18446744073709551616")
        ),
        format!(
            "{header}{base_asset}\n{}\nend\n",
            artifact_line("a", &h, &(MAX_ARTIFACT_BYTES as u64 + 1).to_string())
        ),
    ];
    for document in &invalid_documents {
        assert_invalid(document, document);
    }

    // Single-artifact limit is inclusive.
    let at_limit = format!(
        "{header}{base_asset}\n{}\nend\n",
        artifact_line("a", &h, &MAX_ARTIFACT_BYTES.to_string())
    );
    assert!(CookManifest::from_text(&at_limit).is_ok());

    // Combined artifact bytes above the per-asset total are rejected.
    let mut total_doc = String::new();
    total_doc.push_str(header);
    total_doc.push_str(&base_asset);
    total_doc.push('\n');
    for label in ["a", "b", "c", "d", "e"] {
        total_doc.push_str(&artifact_line(label, &h, "60000000"));
        total_doc.push('\n');
    }
    total_doc.push_str("end\n");
    assert_invalid(&total_doc, "artifact total over limit");
}

#[test]
fn manifest_from_text_enforces_dependency_and_artifact_limits() {
    let header = "trit-cook-manifest 1\n";
    let g1 = ghex(1);
    let h = ContentHash::of(b"x").to_hex();
    let s = ContentHash::of(b"s").to_hex();
    let c = ContentHash::of(b"c").to_hex();
    let asset_line = format!("asset {g1} {h} echo 1 {s} {c}");

    // Too many dependencies: 1025 sorted unique GUIDs.
    let mut too_many_deps = String::new();
    too_many_deps.push_str(header);
    too_many_deps.push_str(&asset_line);
    too_many_deps.push('\n');
    for index in 0..=1024u32 {
        too_many_deps.push_str(&format!("dep {g1} {index:032x}\n"));
    }
    too_many_deps.push_str("end\n");
    assert_invalid(&too_many_deps, "too many dependencies");

    // Exactly 1024 dependencies is accepted.
    let mut just_enough_deps = String::new();
    just_enough_deps.push_str(header);
    just_enough_deps.push_str(&asset_line);
    just_enough_deps.push('\n');
    for index in 0..1024u32 {
        just_enough_deps.push_str(&format!("dep {g1} {index:032x}\n"));
    }
    just_enough_deps.push_str("end\n");
    assert!(CookManifest::from_text(&just_enough_deps).is_ok());

    // Too many artifacts: 257 sorted labels.
    let mut too_many_artifacts = String::new();
    too_many_artifacts.push_str(header);
    too_many_artifacts.push_str(&asset_line);
    too_many_artifacts.push('\n');
    for index in 0..=MAX_ARTIFACTS_PER_ASSET {
        too_many_artifacts.push_str(&format!("artifact {g1} a{index:03} {h} 0\n"));
    }
    too_many_artifacts.push_str("end\n");
    assert_invalid(&too_many_artifacts, "too many artifacts");

    // Exactly the artifact limit is accepted.
    let mut enough_artifacts = String::new();
    enough_artifacts.push_str(header);
    enough_artifacts.push_str(&asset_line);
    enough_artifacts.push('\n');
    for index in 0..MAX_ARTIFACTS_PER_ASSET {
        enough_artifacts.push_str(&format!("artifact {g1} a{index:03} {h} 0\n"));
    }
    enough_artifacts.push_str("end\n");
    assert!(CookManifest::from_text(&enough_artifacts).is_ok());
}

#[test]
fn manifest_insert_validates_entries() {
    let mut manifest = CookManifest::new();
    let ok = entry(1, &[2, 3], &[("a", b"one"), ("b", b"two")]);

    let mut bad = ok.clone();
    bad.dependencies = vec![guid(3), guid(2)];
    assert!(matches!(
        manifest.insert(bad),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));

    let mut bad = ok.clone();
    bad.dependencies = vec![guid(2), guid(2)];
    assert!(matches!(
        manifest.insert(bad),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));

    let mut bad = ok.clone();
    bad.artifacts.reverse();
    assert!(matches!(
        manifest.insert(bad),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));

    let mut bad = ok.clone();
    bad.artifacts = vec![artifact("same", b"1"), artifact("same", b"2")];
    assert!(matches!(
        manifest.insert(bad),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));

    let mut bad = ok.clone();
    bad.artifacts = vec![artifact("Bad", b"1")];
    assert!(matches!(
        manifest.insert(bad),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));

    let mut bad = ok.clone();
    bad.artifacts = (0..=MAX_ARTIFACTS_PER_ASSET)
        .map(|index| CookedArtifact {
            label: format!("a{index:03}"),
            hash: ContentHash::of(b""),
            bytes: 0,
        })
        .collect();
    assert!(matches!(
        manifest.insert(bad),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));

    let mut bad = ok.clone();
    bad.artifacts = vec![CookedArtifact {
        label: "a".to_string(),
        hash: ContentHash::of(b""),
        bytes: MAX_ARTIFACT_BYTES as u64 + 1,
    }];
    assert!(matches!(
        manifest.insert(bad),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));

    let mut bad = ok.clone();
    bad.artifacts = ["a", "b", "c", "d", "e"]
        .iter()
        .enumerate()
        .map(|(index, label)| CookedArtifact {
            label: (*label).to_string(),
            hash: ContentHash::of(&[index as u8]),
            bytes: 60_000_000,
        })
        .collect();
    assert!(matches!(
        manifest.insert(bad),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));

    assert!(manifest.is_empty());
    assert_eq!(ok.validate(), Ok(()));
    assert!(manifest.insert(ok.clone()).unwrap().is_none());
    assert_eq!(manifest.len(), 1);
}

fn bulky_manifest() -> CookManifest {
    let hash = ContentHash::of(b"");
    let mut manifest = CookManifest::new();
    for index in 0..900u32 {
        let artifacts: Vec<CookedArtifact> = (0..MAX_ARTIFACTS_PER_ASSET)
            .map(|slot| CookedArtifact {
                label: format!("a{slot:03}"),
                hash,
                bytes: 0,
            })
            .collect();
        let entry = CookEntry {
            guid: indexed_guid(index),
            source_hash: hash,
            importer: importer_id("echo"),
            importer_version: 1,
            settings_digest: hash,
            cache_key: hash,
            dependencies: Vec::new(),
            artifacts,
        };
        manifest.insert(entry).unwrap();
    }
    manifest
}

#[test]
fn manifest_text_and_file_size_limits() {
    let manifest = bulky_manifest();
    let text = manifest.to_text();
    assert!(
        text.len() > MAX_MANIFEST_BYTES,
        "text is {} bytes",
        text.len()
    );
    assert_eq!(
        manifest.try_to_text(),
        Err(CookError::ManifestTooLarge {
            limit: MAX_MANIFEST_BYTES
        })
    );
    assert_eq!(
        CookManifest::from_text(&text),
        Err(CookError::ManifestTooLarge {
            limit: MAX_MANIFEST_BYTES
        })
    );
    let dir = TempDir::new("manifest-limit");
    let path = dir.join("huge.manifest");
    assert_eq!(
        manifest.save(&path),
        Err(CookError::ManifestTooLarge {
            limit: MAX_MANIFEST_BYTES
        })
    );
    assert!(!path.exists());
}

#[test]
fn manifest_save_and_load_are_atomic_and_strict() {
    let dir = TempDir::new("manifest-io");
    let mut manifest = CookManifest::new();
    manifest.insert(entry(1, &[], &[("a", b"abc")])).unwrap();
    manifest.insert(entry(2, &[1], &[("a", b"def")])).unwrap();
    let path = dir.join("nested/deep/assets.manifest");
    manifest.save(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), manifest.to_text());
    assert_eq!(CookManifest::load(&path).unwrap(), manifest);

    // Overwriting replaces the file atomically with the new content.
    let mut updated = manifest.clone();
    updated.remove(guid(2));
    updated.save(&path).unwrap();
    assert_eq!(CookManifest::load(&path).unwrap(), updated);
    assert_eq!(fs::read_to_string(&path).unwrap(), updated.to_text());

    // Missing file and directory targets are I/O errors.
    assert!(matches!(
        CookManifest::load(&dir.join("missing.manifest")),
        Err(CookError::Io { .. })
    ));
    let directory = dir.join("a-directory");
    fs::create_dir_all(&directory).unwrap();
    assert!(matches!(
        CookManifest::load(&directory),
        Err(CookError::Io { .. })
    ));

    // Invalid UTF-8 is rejected without a partial manifest.
    let bad_utf8 = dir.join("bad.manifest");
    fs::write(&bad_utf8, [0xff, 0xfe, 0x00]).unwrap();
    assert!(matches!(
        CookManifest::load(&bad_utf8),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));

    // Oversized files are rejected from metadata before reading.
    let big = dir.join("big.manifest");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&big)
        .unwrap();
    file.write_all(b"x").unwrap();
    file.set_len(MAX_MANIFEST_BYTES as u64 + 1).unwrap();
    drop(file);
    assert_eq!(
        CookManifest::load(&big),
        Err(CookError::ManifestTooLarge {
            limit: MAX_MANIFEST_BYTES
        })
    );

    // A destination blocked by a directory fails cleanly: the directory stays
    // and no temporary file is left behind.
    let blocked = dir.join("blocked.manifest");
    fs::create_dir_all(&blocked).unwrap();
    let err = manifest.save(&blocked).unwrap_err();
    assert!(matches!(err, CookError::Io { .. }), "got {err:?}");
    assert!(blocked.is_dir());
    let leftovers: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".trit-tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");

    fs::remove_dir(&blocked).unwrap();
    manifest.save(&blocked).unwrap();
    assert_eq!(CookManifest::load(&blocked).unwrap(), manifest);
}
