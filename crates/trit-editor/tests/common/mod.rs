//! Shared helpers for the extended trit-editor integration tests.
//!
//! Every temporary directory lives directly under `D:/tmp` in a unique
//! per-test folder and is removed on drop (RAII).

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_scene::{ComponentValue, EntityId, Scene};

/// A unique directory under `D:/tmp`; removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from("D:/tmp");
        fs::create_dir_all(&root).expect("create D:/tmp");
        let path = root.join(format!("trit-editor-{tag}-{}-{serial}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// UTF-8 view of a temporary path.
pub fn s(path: &Path) -> &str {
    path.to_str().expect("utf-8 temp path")
}

pub fn eid(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero entity id")
}

pub fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

pub fn int(value: i64) -> ComponentValue {
    ComponentValue::Int(value)
}

/// One fixture entity: optional name plus components.
pub type ScenePart<'a> = (Option<&'a str>, &'a [(&'a str, ComponentValue)]);

/// Build a flat scene: one entity per entry, in order, with the given components.
pub fn scene_with(parts: &[ScenePart<'_>]) -> Scene {
    let mut scene = Scene::new();
    for (name, components) in parts {
        let id = match name {
            Some(name) => scene.spawn_named(name).unwrap(),
            None => scene.spawn(),
        };
        for (component, value) in *components {
            scene.set_component(id, component, value.clone()).unwrap();
        }
    }
    scene
}

/// Content hash in canonical 32 lowercase hex as defined by the cook crate's
/// 128-bit FNV-1a content addressing (re-implemented so tests stay std-only).
pub fn fnv1a_128_hex(bytes: &[u8]) -> String {
    let mut state: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &byte in bytes {
        state ^= u128::from(byte);
        state = state.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    format!("{state:032x}")
}

/// Stores `bytes` at the canonical artifact cache path under `cache_root` and
/// returns `(hash_hex, byte_len)`.
pub fn cache_artifact(cache_root: &Path, bytes: &[u8]) -> (String, u64) {
    let hash = fnv1a_128_hex(bytes);
    let dir = cache_root.join("artifacts").join(&hash[..2]);
    fs::create_dir_all(&dir).expect("create cache shard");
    fs::write(dir.join(format!("{hash}.bin")), bytes).expect("write cached artifact");
    (hash, bytes.len() as u64)
}

/// A sparse artifact label used to build cooked manifests in tests.
pub struct ArtifactSpec<'a> {
    pub label: &'a str,
    pub bytes: &'a [u8],
}

/// Builds a canonical `trit-cook-manifest 1` text for `entries`.
///
/// Each entry is `(guid_hex32, artifacts)`; entries are sorted ascending by
/// GUID and artifacts by label so the text is canonical. Artifacts are written
/// into `cache_root` under their content hash. Returns the manifest text.
pub fn write_manifest(
    cache_root: &Path,
    manifest_path: &Path,
    entries: &[(&str, &[ArtifactSpec<'_>])],
) -> String {
    let mut sorted: Vec<(&str, Vec<&ArtifactSpec<'_>>)> = entries
        .iter()
        .map(|(guid, artifacts)| {
            let mut list: Vec<&ArtifactSpec<'_>> = artifacts.iter().collect();
            list.sort_by(|left, right| left.label.cmp(right.label));
            (*guid, list)
        })
        .collect();
    sorted.sort_by(|left, right| left.0.cmp(right.0));
    let zero_hash = "0".repeat(32);
    let mut text = String::from("trit-cook-manifest 1\n");
    for (guid, artifacts) in &sorted {
        text.push_str(&format!(
            "asset {guid} {zero_hash} text 1 {zero_hash} {zero_hash}\n"
        ));
        for artifact in artifacts {
            let (hash, bytes) = cache_artifact(cache_root, artifact.bytes);
            text.push_str(&format!(
                "artifact {guid} {} {hash} {bytes}\n",
                artifact.label
            ));
        }
    }
    text.push_str("end\n");
    fs::write(manifest_path, &text).expect("write manifest");
    text
}

/// A parsed cooked fixture: cache root + manifest path.
pub struct CookedFixture {
    pub cache_root: PathBuf,
    pub manifest_path: PathBuf,
}

impl CookedFixture {
    pub fn new(dir: &TempDir, entries: &[(&str, &[ArtifactSpec<'_>])]) -> Self {
        let cache_root = dir.join("cache");
        fs::create_dir_all(&cache_root).expect("create cache root");
        let manifest_path = dir.join("cook.manifest");
        write_manifest(&cache_root, &manifest_path, entries);
        Self {
            cache_root,
            manifest_path,
        }
    }
}
