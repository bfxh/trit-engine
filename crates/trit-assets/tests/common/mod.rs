#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_cook::{
    AssetGuid, ContentHash, CookCache, CookEntry, CookManifest, CookedArtifact, ImporterId,
};

/// A uniquely named temporary directory under the platform temporary directory, removed on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let base = std::path::absolute(std::env::temp_dir()).expect("resolve temp directory");
        let name = format!(
            "trit-assets-test-{}-{}-{}",
            std::process::id(),
            label,
            sequence
        );
        let path = base.join(name);
        fs::create_dir_all(&path).expect("create test temp directory");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, relative: &str) -> PathBuf {
        self.path.join(relative)
    }

    pub fn write(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }
        fs::write(&path, bytes).expect("write test file");
        path
    }

    pub fn write_str(&self, relative: &str, text: &str) -> PathBuf {
        self.write(relative, text.as_bytes())
    }

    pub fn read(&self, relative: &str) -> Vec<u8> {
        fs::read(self.path.join(relative)).expect("read test file")
    }

    pub fn read_str(&self, relative: &str) -> String {
        String::from_utf8(self.read(relative)).expect("test file is UTF-8")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Deterministic GUID from one repeated byte.
pub fn guid(byte: u8) -> AssetGuid {
    AssetGuid::from_bytes([byte; 16])
}

pub fn importer_id(name: &str) -> ImporterId {
    ImporterId::new(name).expect("valid importer id")
}

/// Stores the given `(label, bytes)` artifacts in `cache` and builds a valid
/// `CookEntry` for `guid` with the given dependencies.
pub fn make_entry(
    cache: &CookCache,
    guid: AssetGuid,
    dependencies: Vec<AssetGuid>,
    artifacts: &[(&str, &[u8])],
) -> CookEntry {
    let mut produced: Vec<(String, ContentHash, u64)> = artifacts
        .iter()
        .map(|(label, bytes)| {
            let hash = cache.put(bytes).expect("put artifact into cache");
            ((*label).to_string(), hash, bytes.len() as u64)
        })
        .collect();
    produced.sort_by(|left, right| left.0.cmp(&right.0));
    let artifacts: Vec<CookedArtifact> = produced
        .into_iter()
        .map(|(label, hash, bytes)| CookedArtifact { label, hash, bytes })
        .collect();
    let mut dependencies = dependencies;
    dependencies.sort_unstable();
    dependencies.dedup();
    CookEntry {
        guid,
        source_hash: ContentHash::of(format!("source-{guid}").as_bytes()),
        importer: importer_id("text"),
        importer_version: 1,
        settings_digest: ContentHash::of(b"trit-assets-test-settings"),
        cache_key: ContentHash::of(format!("cache-key-{guid}").as_bytes()),
        dependencies,
        artifacts,
    }
}

/// Builds a manifest from entries (each entry must be canonical).
pub fn manifest_with(entries: Vec<CookEntry>) -> CookManifest {
    let mut manifest = CookManifest::new();
    for entry in entries {
        manifest.insert(entry).expect("insert canonical entry");
    }
    manifest
}

/// Builds a manifest entry with a numeric `asset_id` artifact.
pub fn numeric_entry(
    cache: &CookCache,
    guid: AssetGuid,
    asset_id: &str,
    extra: &[(&str, &[u8])],
) -> CookEntry {
    let mut artifacts: Vec<(&str, &[u8])> = vec![("asset_id", asset_id.as_bytes())];
    artifacts.extend_from_slice(extra);
    make_entry(cache, guid, Vec::new(), &artifacts)
}
