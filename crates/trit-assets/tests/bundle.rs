mod common;

use std::fs;

use trit_assets::{
    verify_bundle, verify_manifest_cache, write_bundle, write_bundle_file, AssetLibraryError,
};
use trit_cook::{AssetGuid, CookBundle, CookCache, CookError, CookManifest};

fn temp_files(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn write_bundle_file_transitive_closure_and_roundtrip() {
    let temp = common::TempDir::new("bundle-transitive");
    let cache_root = temp.join("cache");
    let cache = CookCache::open(&cache_root).expect("open cache");
    let a = common::guid(0x01);
    let b = common::guid(0x02);
    let c = common::guid(0x03);

    let entry_a = common::make_entry(&cache, a, vec![b], &[("json", b"shared"), ("text", b"a")]);
    let entry_b = common::make_entry(&cache, b, Vec::new(), &[("text", b"shared")]);
    let entry_c = common::make_entry(&cache, c, Vec::new(), &[("text", b"c")]);
    let manifest = common::manifest_with(vec![entry_a, entry_b, entry_c]);

    let out = temp.join("out/nested/bundle.trit");
    let bundle = write_bundle_file(&manifest, &[a], &out).expect("write bundle");
    assert_eq!(bundle.len(), 2);
    let guids: Vec<AssetGuid> = bundle.entries().iter().map(|entry| entry.guid).collect();
    assert_eq!(guids, vec![a, b]);
    assert_eq!(bundle.artifacts().len(), 2, "shared blob is deduplicated");
    assert_eq!(bundle.total_bytes(), 6 + 1);
    assert_eq!(verify_bundle(&bundle, &cache).expect("verify bundle"), 7);
    assert_eq!(
        verify_manifest_cache(&manifest, &cache).expect("verify manifest"),
        4
    );

    let text = fs::read_to_string(&out).expect("read bundle file");
    assert_eq!(text, bundle.try_to_text().expect("bundle text"));
    let parsed = CookBundle::from_text(&text).expect("parse bundle text");
    assert_eq!(parsed, bundle);

    // Multiple roots and duplicate roots.
    let out_all = temp.join("out/all.trit");
    let bundle_all = write_bundle_file(&manifest, &[a, c, a], &out_all).expect("write all");
    let guids: Vec<AssetGuid> = bundle_all
        .entries()
        .iter()
        .map(|entry| entry.guid)
        .collect();
    assert_eq!(guids, vec![a, b, c]);
    assert_eq!(bundle_all.artifacts().len(), 3);
    assert_eq!(bundle_all.total_bytes(), 6 + 1 + 1);
    assert_eq!(verify_bundle(&bundle_all, &cache).expect("verify"), 8);

    // Writing an already built bundle directly produces the same bytes.
    let direct = temp.join("out/direct.trit");
    write_bundle(&bundle, &direct).expect("direct write");
    assert_eq!(
        fs::read(&direct).expect("read direct"),
        fs::read(&out).expect("read out")
    );

    // An empty root list produces an empty, valid bundle.
    let empty_out = temp.join("out/empty.trit");
    let empty = write_bundle_file(&manifest, &[], &empty_out).expect("empty bundle");
    assert!(empty.is_empty());
    assert_eq!(empty.total_bytes(), 0);
    assert_eq!(verify_bundle(&empty, &cache).expect("verify empty"), 0);
    let empty_text = fs::read_to_string(&empty_out).expect("read empty");
    assert_eq!(
        CookBundle::from_text(&empty_text).expect("parse empty"),
        empty
    );
}

#[test]
fn write_bundle_file_rejects_unknown_roots_and_missing_dependencies() {
    let temp = common::TempDir::new("bundle-errors");
    let cache = CookCache::open(temp.join("cache")).expect("open cache");
    let a = common::guid(0x11);
    let missing_root = common::guid(0x12);
    let missing_dep = common::guid(0x13);

    let entry_a = common::make_entry(&cache, a, Vec::new(), &[("text", b"a")]);
    let manifest = common::manifest_with(vec![entry_a]);
    let out = temp.join("out/unknown.bundle");
    let error = write_bundle_file(&manifest, &[missing_root], &out).expect_err("unknown root");
    assert_eq!(
        error,
        AssetLibraryError::Cook(CookError::UnknownRoot { guid: missing_root })
    );
    assert!(!out.exists(), "no file is written on bundle failure");

    // Entry with a dependency that has no manifest entry.
    let entry_with_dep = common::make_entry(&cache, a, vec![missing_dep], &[("text", b"a")]);
    let mut manifest = CookManifest::new();
    manifest
        .insert(entry_with_dep)
        .expect("insert entry with unknown dep");
    let error = write_bundle_file(&manifest, &[a], &out).expect_err("unknown dependency");
    assert_eq!(
        error,
        AssetLibraryError::Cook(CookError::UnknownDependency {
            asset: a,
            dependency: missing_dep,
        })
    );
    assert!(!out.exists());
}

#[test]
fn verify_bundle_and_manifest_cache_detect_cache_problems() {
    let temp = common::TempDir::new("bundle-verify");
    let cache = CookCache::open(temp.join("cache")).expect("open cache");
    let a = common::guid(0x21);
    let entry = common::make_entry(&cache, a, Vec::new(), &[("text", b"yyyy")]);
    let hash = entry.artifacts[0].hash;
    let manifest = common::manifest_with(vec![entry]);
    let bundle = manifest.bundle(&[a]).expect("bundle");
    assert_eq!(verify_bundle(&bundle, &cache).expect("verify bundle"), 4);
    assert_eq!(
        verify_manifest_cache(&manifest, &cache).expect("verify manifest"),
        1
    );

    let artifact_path = cache.artifact_path(&hash);

    // Missing artifact/blob.
    fs::remove_file(&artifact_path).expect("remove artifact");
    let error = verify_manifest_cache(&manifest, &cache).expect_err("missing artifact");
    assert_eq!(
        error,
        AssetLibraryError::MissingArtifact {
            guid: a,
            label: "text".to_string(),
            hash,
        }
    );
    let error = verify_bundle(&bundle, &cache).expect_err("missing blob");
    assert_eq!(error, AssetLibraryError::MissingBlob { hash });

    // Corrupt artifact/blob.
    cache.put(b"yyyy").expect("restore artifact");
    fs::write(&artifact_path, b"tampered").expect("corrupt artifact");
    let error = verify_manifest_cache(&manifest, &cache).expect_err("corrupt artifact");
    assert_eq!(
        error,
        AssetLibraryError::ArtifactCorrupt {
            guid: a,
            label: "text".to_string(),
            hash,
        }
    );
    let error = verify_bundle(&bundle, &cache).expect_err("corrupt blob");
    assert_eq!(error, AssetLibraryError::CorruptBlob { hash });

    // Declared size mismatch in the manifest.
    cache.put(b"yyyy").expect("restore artifact");
    let mut wrong_size = manifest.get(a).expect("entry").clone();
    wrong_size.artifacts[0].bytes = 5;
    let wrong_manifest = common::manifest_with(vec![wrong_size]);
    let error = verify_manifest_cache(&wrong_manifest, &cache).expect_err("size mismatch");
    assert_eq!(
        error,
        AssetLibraryError::ArtifactSizeMismatch {
            guid: a,
            label: "text".to_string(),
            hash,
            expected: 5,
            actual: 4,
        }
    );

    // Declared size mismatch in a bundle text (artifact, blob and total are
    // rewritten consistently so the bundle parses).
    let hash_hex = hash.to_hex();
    let mut text = bundle.to_text();
    let old_entry = format!(" {hash_hex} 4\n");
    let new_entry = format!(" {hash_hex} 5\n");
    assert_eq!(
        text.matches(&old_entry).count(),
        2,
        "artifact and blob lines"
    );
    text = text.replace(&old_entry, &new_entry);
    assert!(text.contains("total 4\n"));
    text = text.replace("total 4\n", "total 5\n");
    let wrong_bundle = CookBundle::from_text(&text).expect("edited bundle still parses");
    let error = verify_bundle(&wrong_bundle, &cache).expect_err("blob size mismatch");
    assert_eq!(
        error,
        AssetLibraryError::BlobSizeMismatch {
            hash,
            expected: 5,
            actual: 4,
        }
    );
}

#[test]
fn write_bundle_file_atomic_and_old_file_protection() {
    let temp = common::TempDir::new("bundle-atomic");
    let cache = CookCache::open(temp.join("cache")).expect("open cache");
    let a = common::guid(0x31);
    let entry_v1 = common::make_entry(&cache, a, Vec::new(), &[("text", b"first")]);
    let manifest_v1 = common::manifest_with(vec![entry_v1]);
    let entry_v2 = common::make_entry(&cache, a, Vec::new(), &[("text", b"second")]);
    let manifest_v2 = common::manifest_with(vec![entry_v2]);

    let out_dir = temp.join("bundles");
    let out = out_dir.join("game.bundle");
    let first = write_bundle_file(&manifest_v1, &[a], &out).expect("first write");
    let first_bytes = fs::read(&out).expect("read first");
    assert_eq!(first_bytes, first.to_text().as_bytes());
    assert_eq!(temp_files(&out_dir), vec!["game.bundle"]);

    // Overwriting replaces the old bundle atomically and leaves no temp files.
    let second = write_bundle_file(&manifest_v2, &[a], &out).expect("second write");
    let second_bytes = fs::read(&out).expect("read second");
    assert_eq!(second_bytes, second.to_text().as_bytes());
    assert_ne!(first_bytes, second_bytes);
    assert_eq!(temp_files(&out_dir), vec!["game.bundle"]);

    // A failed build (unknown root) leaves the existing bundle untouched.
    let error =
        write_bundle_file(&manifest_v2, &[common::guid(0x99)], &out).expect_err("unknown root");
    assert!(matches!(
        error,
        AssetLibraryError::Cook(CookError::UnknownRoot { .. })
    ));
    assert_eq!(fs::read(&out).expect("read after failure"), second_bytes);

    // A directory occupying the destination makes the rename fail; the
    // directory stays in place and the temporary file is cleaned up.
    let occupied = out_dir.join("occupied.bundle");
    fs::create_dir_all(&occupied).expect("create placeholder directory");
    let error =
        write_bundle_file(&manifest_v2, &[a], &occupied).expect_err("target is a directory");
    assert!(matches!(error, AssetLibraryError::Io { .. }));
    assert!(occupied.is_dir());
    assert_eq!(
        temp_files(&out_dir),
        vec!["game.bundle", "occupied.bundle"],
        "no temporary file is left behind"
    );

    // A regular file in place of the parent directory fails before writing.
    let parent_file = temp.join("not-a-directory");
    fs::write(&parent_file, b"keep").expect("write parent file");
    let blocked = parent_file.join("bundle.txt");
    let error = write_bundle_file(&manifest_v2, &[a], &blocked).expect_err("parent is a file");
    assert!(matches!(error, AssetLibraryError::Io { .. }));
    assert_eq!(fs::read(&parent_file).expect("read parent file"), b"keep");
}
