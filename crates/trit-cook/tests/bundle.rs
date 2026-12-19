mod common;

use common::{guid, importer_id};
use trit_cook::{
    AssetGuid, BundleArtifact, ContentHash, CookBundle, CookEntry, CookError, CookManifest,
    CookedArtifact, BUNDLE_HEADER, MAX_ARTIFACTS_PER_ASSET, MAX_BUNDLE_BYTES,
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

fn entry(guid_byte: u8, deps: &[u8], artifacts: Vec<CookedArtifact>) -> CookEntry {
    let mut dependencies: Vec<AssetGuid> = deps.iter().map(|&d| guid(d)).collect();
    dependencies.sort_unstable();
    dependencies.dedup();
    let mut artifacts = artifacts;
    artifacts.sort_by(|left, right| left.label.cmp(&right.label));
    CookEntry {
        guid: guid(guid_byte),
        source_hash: ContentHash::of(&[guid_byte]),
        importer: importer_id("echo"),
        importer_version: 1,
        settings_digest: ContentHash::of(b"settings"),
        cache_key: ContentHash::of(&[guid_byte, 99]),
        dependencies,
        artifacts,
    }
}

fn asset_line(guid_byte: u8) -> String {
    format!(
        "asset {} {} echo 1 {} {}",
        ghex(guid_byte),
        ContentHash::of(&[guid_byte]).to_hex(),
        ContentHash::of(b"settings").to_hex(),
        ContentHash::of(&[guid_byte, 99]).to_hex()
    )
}

fn sample_manifest() -> CookManifest {
    let mut manifest = CookManifest::new();
    manifest
        .insert(entry(1, &[], vec![artifact("a", b"one")]))
        .unwrap();
    manifest
        .insert(entry(2, &[1], vec![artifact("a", b"two")]))
        .unwrap();
    manifest
        .insert(entry(
            3,
            &[2],
            vec![artifact("a", b"three-a"), artifact("b", b"three-b")],
        ))
        .unwrap();
    manifest
        .insert(entry(4, &[], vec![artifact("a", b"four")]))
        .unwrap();
    manifest
        .insert(entry(5, &[99], vec![artifact("a", b"five")]))
        .unwrap();
    manifest.insert(entry(6, &[], Vec::new())).unwrap();
    manifest
}

fn guids(entries: &[CookEntry]) -> Vec<AssetGuid> {
    entries.iter().map(|item| item.guid).collect()
}

#[test]
fn bundle_collects_transitive_closure_and_reports_unknown_roots() {
    let manifest = sample_manifest();

    let bundle = manifest.bundle(&[guid(3)]).unwrap();
    assert_eq!(guids(bundle.entries()), vec![guid(1), guid(2), guid(3)]);
    assert_eq!(bundle.len(), 3);
    assert!(!bundle.is_empty());
    for item in bundle.entries() {
        assert_eq!(manifest.get(item.guid), Some(item));
    }
    let mut expected_hashes = vec![
        ContentHash::of(b"one"),
        ContentHash::of(b"two"),
        ContentHash::of(b"three-a"),
        ContentHash::of(b"three-b"),
    ];
    expected_hashes.sort_unstable();
    let actual_hashes: Vec<ContentHash> = bundle.artifacts().iter().map(|a| a.hash).collect();
    assert_eq!(actual_hashes, expected_hashes);
    let expected_total: u64 = 3 + 3 + 7 + 7;
    assert_eq!(bundle.total_bytes(), expected_total);
    let artifact_total: u64 = bundle.artifacts().iter().map(|a| a.bytes).sum();
    assert_eq!(artifact_total, expected_total);

    // Root order and duplicates do not matter.
    assert_eq!(bundle, manifest.bundle(&[guid(1), guid(3)]).unwrap());
    assert_eq!(
        bundle,
        manifest.bundle(&[guid(3), guid(1), guid(3)]).unwrap()
    );

    let single = manifest.bundle(&[guid(4)]).unwrap();
    assert_eq!(guids(single.entries()), vec![guid(4)]);
    assert_eq!(
        single.artifacts(),
        &[BundleArtifact {
            hash: ContentHash::of(b"four"),
            bytes: 4,
        }]
    );
    assert_eq!(single.total_bytes(), 4);

    let empty = manifest.bundle(&[]).unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert!(empty.entries().is_empty());
    assert!(empty.artifacts().is_empty());
    assert_eq!(empty.total_bytes(), 0);

    // Zero-artifact entries still form a valid bundle.
    let bare = manifest.bundle(&[guid(6)]).unwrap();
    assert_eq!(guids(bare.entries()), vec![guid(6)]);
    assert!(bare.artifacts().is_empty());
    assert_eq!(bare.total_bytes(), 0);

    assert_eq!(
        manifest.bundle(&[guid(7)]),
        Err(CookError::UnknownRoot { guid: guid(7) })
    );
    assert_eq!(
        manifest.bundle(&[guid(5)]),
        Err(CookError::UnknownDependency {
            asset: guid(5),
            dependency: guid(99),
        })
    );
    assert_eq!(
        manifest.bundle(&[guid(2), guid(5)]),
        Err(CookError::UnknownDependency {
            asset: guid(5),
            dependency: guid(99),
        })
    );
}

#[test]
fn bundle_deduplicates_artifacts_and_detects_conflicting_sizes() {
    let mut manifest = CookManifest::new();
    manifest
        .insert(entry(
            1,
            &[],
            vec![artifact("a", b"same"), artifact("b", b"same")],
        ))
        .unwrap();
    manifest
        .insert(entry(
            2,
            &[1],
            vec![artifact("a", b"same"), artifact("z", b"other")],
        ))
        .unwrap();
    manifest.insert(entry(4, &[], Vec::new())).unwrap();

    let bundle = manifest.bundle(&[guid(2)]).unwrap();
    assert_eq!(guids(bundle.entries()), vec![guid(1), guid(2)]);
    let mut expected = vec![
        BundleArtifact {
            hash: ContentHash::of(b"same"),
            bytes: 4,
        },
        BundleArtifact {
            hash: ContentHash::of(b"other"),
            bytes: 5,
        },
    ];
    expected.sort_by_key(|item| item.hash);
    assert_eq!(bundle.artifacts(), expected.as_slice());
    assert_eq!(bundle.total_bytes(), 9);
    // The entry itself still lists both labelled artifacts.
    assert_eq!(bundle.entries()[0].artifacts.len(), 2);

    let with_bare = manifest.bundle(&[guid(4), guid(1)]).unwrap();
    assert_eq!(guids(with_bare.entries()), vec![guid(1), guid(4)]);
    assert_eq!(
        with_bare.artifacts(),
        &[BundleArtifact {
            hash: ContentHash::of(b"same"),
            bytes: 4,
        }]
    );
    assert_eq!(with_bare.total_bytes(), 4);

    // The same content hash declared with two different sizes is invalid.
    let mut conflicting = manifest.clone();
    conflicting
        .insert(entry(
            3,
            &[],
            vec![CookedArtifact {
                label: "a".to_string(),
                hash: ContentHash::of(b"same"),
                bytes: 99,
            }],
        ))
        .unwrap();
    // A single entry is self-consistent even though its declared size does not
    // match the real content length; the conflict appears when another entry
    // declares the same hash with a different size.
    assert!(conflicting.bundle(&[guid(3)]).is_ok());
    assert!(matches!(
        conflicting.bundle(&[guid(3), guid(1)]),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));
    assert!(matches!(
        conflicting.bundle(&[guid(3), guid(2)]),
        Err(CookError::InvalidManifest { line: 0, .. })
    ));
    assert!(conflicting.bundle(&[guid(4)]).is_ok());
}

#[test]
fn bundle_text_is_deterministic_and_roundtrips() {
    let manifest = sample_manifest();
    let bundle = manifest.bundle(&[guid(3), guid(4)]).unwrap();
    let text = bundle.to_text();
    assert!(text.starts_with(&format!("{BUNDLE_HEADER}\n")));
    assert!(text.ends_with(&format!("total {}\nend\n", bundle.total_bytes())));
    assert_eq!(bundle.try_to_text().unwrap(), text);
    assert_eq!(CookBundle::from_text(&text).unwrap(), bundle);
    assert_eq!(CookBundle::from_text(&text).unwrap().to_text(), text);

    // Rebuilding from a differently ordered manifest yields identical text.
    let mut reordered = CookManifest::new();
    reordered
        .insert(entry(4, &[], vec![artifact("a", b"four")]))
        .unwrap();
    reordered
        .insert(entry(
            3,
            &[2],
            vec![artifact("a", b"three-a"), artifact("b", b"three-b")],
        ))
        .unwrap();
    reordered
        .insert(entry(2, &[1], vec![artifact("a", b"two")]))
        .unwrap();
    reordered
        .insert(entry(1, &[], vec![artifact("a", b"one")]))
        .unwrap();
    let rebuilt = reordered.bundle(&[guid(4), guid(3)]).unwrap();
    assert_eq!(rebuilt, bundle);
    assert_eq!(rebuilt.to_text(), text);

    let empty = manifest.bundle(&[]).unwrap();
    assert_eq!(empty.to_text(), format!("{BUNDLE_HEADER}\ntotal 0\nend\n"));
    assert_eq!(CookBundle::from_text(&empty.to_text()).unwrap(), empty);

    let bare = manifest.bundle(&[guid(6)]).unwrap();
    let bare_text = bare.to_text();
    assert!(bare_text.contains("total 0\n"));
    assert_eq!(CookBundle::from_text(&bare_text).unwrap(), bare);
}

fn assert_bundle_invalid(text: &str, context: &str) {
    match CookBundle::from_text(text) {
        Err(CookError::InvalidBundle { .. }) => {}
        other => panic!("expected InvalidBundle for {context}, got {other:?}"),
    }
}

fn joined(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

#[test]
fn bundle_from_text_rejects_malformed_and_inconsistent_inputs() {
    let manifest = sample_manifest();
    let bundle = manifest.bundle(&[guid(3)]).unwrap();
    let text = bundle.to_text();
    assert_eq!(CookBundle::from_text(&text).unwrap(), bundle);

    // Generic structural failures.
    assert_bundle_invalid("", "empty");
    assert_bundle_invalid(&format!("{BUNDLE_HEADER}\nend\n"), "missing total");
    assert_bundle_invalid("trit-cook-bundle 2\ntotal 0\nend\n", "wrong version");
    assert_bundle_invalid("trit-cook-bundle 1\r\ntotal 0\r\nend\r\n", "CRLF");
    assert_bundle_invalid("trit-cook-bundle 1\ntotal 0\nend", "no final newline");
    assert_bundle_invalid("trit-cook-bundle 1\ntotal 0\n\nend\n", "empty line");
    assert_bundle_invalid("trit-cook-bundle 1\nfoo\nend\n", "unknown field");
    assert_bundle_invalid("trit-cook-bundle 1\ntotal 0\n", "missing end");
    assert_bundle_invalid("trit-cook-bundle 1\ntotal 0\nend\nextra\n", "trailing");
    assert_bundle_invalid("trit-cook-bundle 1\ntotal 0\nend extra\n", "end fields");
    assert_bundle_invalid("trit-cook-bundle 1\ntotal 01\nend\n", "non-canonical total");
    assert_bundle_invalid("trit-cook-bundle 1\ntotal\nend\n", "total missing value");

    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let blob_indices: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("blob "))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(blob_indices.len(), 4);
    let total_index = lines
        .iter()
        .position(|line| line.starts_with("total "))
        .unwrap();
    let end_index = lines.iter().position(|line| line == "end").unwrap();
    assert_eq!(total_index, end_index - 1);

    // Duplicate blob line.
    let mut duplicate_blob = lines.clone();
    duplicate_blob.insert(blob_indices[1], lines[blob_indices[1]].clone());
    assert_bundle_invalid(&joined(&duplicate_blob), "duplicate blob");

    // Unsorted blob lines.
    let mut unsorted_blobs = lines.clone();
    unsorted_blobs.swap(blob_indices[0], blob_indices[1]);
    assert_bundle_invalid(&joined(&unsorted_blobs), "unsorted blobs");

    // Missing blob line.
    let mut missing_blob = lines.clone();
    missing_blob.remove(blob_indices[0]);
    assert_bundle_invalid(&joined(&missing_blob), "missing blob");

    // Extra unreferenced blob line inserted in ascending order.
    let extra_hash = ContentHash::of(b"never referenced");
    let extra_hex = extra_hash.to_hex();
    let extra_line = format!("blob {extra_hex} 7");
    let mut extra_blob = lines.clone();
    let insert_at = extra_blob
        .iter()
        .position(|line| {
            line.strip_prefix("blob ")
                .and_then(|rest| rest.split(' ').next())
                .is_some_and(|hash| hash > extra_hex.as_str())
        })
        .unwrap_or(total_index);
    extra_blob.insert(insert_at, extra_line);
    assert_bundle_invalid(&joined(&extra_blob), "extra blob");

    // Wrong total.
    let mut wrong_total = lines.clone();
    wrong_total[total_index] = format!("total {}", bundle.total_bytes() + 1);
    assert_bundle_invalid(&joined(&wrong_total), "wrong total");

    // Duplicate total line.
    let mut duplicate_total = lines.clone();
    duplicate_total.insert(total_index, lines[total_index].clone());
    assert_bundle_invalid(&joined(&duplicate_total), "duplicate total");

    // Blob after total.
    let mut blob_after_total = lines.clone();
    let moved = blob_after_total.remove(blob_indices[0]);
    blob_after_total.insert(total_index, moved);
    assert_bundle_invalid(&joined(&blob_after_total), "blob after total");

    // Entry line after a blob line.
    let mut entry_after_blob = lines.clone();
    entry_after_blob.insert(blob_indices[0] + 1, asset_line(4));
    assert_bundle_invalid(&joined(&entry_after_blob), "entry after blob");

    // Blob size disagrees with the artifact size.
    let mut size_mismatch = lines.clone();
    let first_blob = &lines[blob_indices[0]];
    let mut parts = first_blob.split(' ');
    let _ = parts.next();
    let hash = parts.next().unwrap();
    let size: u64 = parts.next().unwrap().parse().unwrap();
    size_mismatch[blob_indices[0]] = format!("blob {hash} {}", size + 1);
    size_mismatch[total_index] = format!("total {}", bundle.total_bytes() + 1);
    assert_bundle_invalid(&joined(&size_mismatch), "blob size mismatch");

    // Non-canonical numbers and oversized blob declarations.
    let mut bad_bytes = lines.clone();
    bad_bytes[blob_indices[0]] = format!("blob {hash} 0{size}");
    assert_bundle_invalid(&joined(&bad_bytes), "leading zero blob size");
    let mut too_large = lines.clone();
    too_large[blob_indices[0]] =
        format!("blob {hash} {}", trit_cook::MAX_ARTIFACT_BYTES as u64 + 1);
    assert_bundle_invalid(&joined(&too_large), "oversized blob declaration");
    let mut bad_hash = lines.clone();
    bad_hash[blob_indices[0]] = format!("blob {} {size}", hash.to_uppercase());
    assert_bundle_invalid(&joined(&bad_hash), "uppercase blob hash");
    let mut double_space = lines.clone();
    double_space[blob_indices[0]] = format!("blob  {hash} {size}");
    assert_bundle_invalid(&joined(&double_space), "double space");

    // Conflicting artifact sizes for one hash across two entries.
    let shared = ContentHash::of(b"conflict");
    let conflict_text = format!(
        "{BUNDLE_HEADER}\n{}\nartifact {} a {} 4\n{}\nartifact {} b {} 5\nblob {} 4\ntotal 4\nend\n",
        asset_line(1),
        ghex(1),
        shared.to_hex(),
        asset_line(2),
        ghex(2),
        shared.to_hex(),
        shared.to_hex(),
    );
    assert_bundle_invalid(&conflict_text, "conflicting sizes");

    // Wrong header.
    assert_bundle_invalid(&format!("not-a-bundle\n{}", &text[18..]), "bad header");
}

#[test]
fn bundle_text_size_limit_is_enforced() {
    let hash = ContentHash::of(b"");
    let mut manifest = CookManifest::new();
    let mut roots = Vec::new();
    for index in 0..900u32 {
        let mut guid_bytes = [0u8; 16];
        guid_bytes[12..].copy_from_slice(&index.to_be_bytes());
        let asset = AssetGuid::from_bytes(guid_bytes);
        roots.push(asset);
        let artifacts: Vec<CookedArtifact> = (0..MAX_ARTIFACTS_PER_ASSET)
            .map(|slot| CookedArtifact {
                label: format!("a{slot:03}"),
                hash,
                bytes: 0,
            })
            .collect();
        manifest
            .insert(CookEntry {
                guid: asset,
                source_hash: hash,
                importer: importer_id("echo"),
                importer_version: 1,
                settings_digest: hash,
                cache_key: hash,
                dependencies: Vec::new(),
                artifacts,
            })
            .unwrap();
    }
    let bundle = manifest.bundle(&roots).unwrap();
    assert_eq!(bundle.len(), 900);
    assert_eq!(bundle.artifacts().len(), 1);
    let text = bundle.to_text();
    assert!(
        text.len() > MAX_BUNDLE_BYTES,
        "text is {} bytes",
        text.len()
    );
    assert_eq!(
        bundle.try_to_text(),
        Err(CookError::BundleTooLarge {
            limit: MAX_BUNDLE_BYTES
        })
    );
    assert_eq!(
        CookBundle::from_text(&text),
        Err(CookError::BundleTooLarge {
            limit: MAX_BUNDLE_BYTES
        })
    );
}
