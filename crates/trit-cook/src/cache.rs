//! Content-addressed artifact cache.
//!
//! Layout is `<root>/artifacts/<2 hex>/<32 hex>.bin`, where the file name is
//! the full 32-char lowercase hex form of a [`ContentHash`] and the directory
//! name is its first two characters (the first byte).
//!
//! Writes go through a uniquely named sibling temporary file (`.trit-tmp-*`)
//! created with `create_new`, written, flushed and synced, then atomically
//! renamed over the destination. Concurrent writers of the same content use
//! distinct temporary names and the rename is atomic, so readers see either
//! the old or the new complete file. The cache does not defend against a
//! malicious concurrent process swapping or deleting files behind its back;
//! reads verify the content hash and report [`CookError::CorruptArtifact`] on
//! mismatch.
//!
//! Only artifact files are managed here; large manifests are stored elsewhere
//! by the caller.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::atomic::{atomic_write, read_limited, LimitedRead};
use crate::error::CookError;
use crate::hash::ContentHash;
use crate::importer::MAX_ARTIFACT_BYTES;

/// Name of the directory under the cache root that holds sharded artifacts.
const ARTIFACTS_DIR: &str = "artifacts";

/// Report returned by [`CookCache::gc`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    /// Unreferenced artifact files that were deleted.
    pub removed: usize,
    /// Referenced artifact files that were kept.
    pub kept: usize,
    /// Unreferenced artifact files whose deletion failed.
    pub failed: usize,
    /// Total bytes of the deleted artifact files.
    pub bytes_freed: u64,
}

/// A directory-backed content-addressed artifact store.
#[derive(Clone, Debug)]
pub struct CookCache {
    root: PathBuf,
}

impl CookCache {
    /// Creates a cache handle without touching the filesystem.
    ///
    /// Directories are created lazily by [`CookCache::put`]; use
    /// [`CookCache::open`] to create them eagerly.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Creates a cache handle and ensures `<root>/artifacts` exists.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, CookError> {
        let cache = Self::new(root);
        let directory = cache.root.join(ARTIFACTS_DIR);
        fs::create_dir_all(&directory)
            .map_err(|error| CookError::io("create cache directory", &directory, &error))?;
        Ok(cache)
    }

    /// Returns the cache root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the exact path of the artifact file for `hash`:
    /// `<root>/artifacts/<2 hex>/<32 hex>.bin`.
    pub fn artifact_path(&self, hash: &ContentHash) -> PathBuf {
        let hex = hash.to_hex();
        self.root
            .join(ARTIFACTS_DIR)
            .join(&hex[..2])
            .join(format!("{hex}.bin"))
    }

    /// Stores `bytes` and returns their content hash.
    ///
    /// - Rejects content larger than [`MAX_ARTIFACT_BYTES`].
    /// - If the destination already exists and its content hashes to the same
    ///   value, the existing file is reused and not rewritten.
    /// - Otherwise (missing, corrupt or oversized destination) the bytes are
    ///   written to a unique sibling temporary file, flushed, synced, and
    ///   renamed over the destination. On failure the temporary file is
    ///   removed and any existing destination is left untouched.
    pub fn put(&self, bytes: &[u8]) -> Result<ContentHash, CookError> {
        if bytes.len() > MAX_ARTIFACT_BYTES {
            return Err(CookError::ArtifactTooLarge {
                bytes: bytes.len(),
                limit: MAX_ARTIFACT_BYTES,
            });
        }
        let hash = ContentHash::of(bytes);
        let path = self.artifact_path(&hash);
        if let LimitedRead::Found(existing) =
            read_limited(&path, MAX_ARTIFACT_BYTES, "read cached artifact")?
        {
            if ContentHash::of(&existing) == hash {
                return Ok(hash);
            }
        }
        atomic_write(&path, bytes, "write cached artifact")?;
        Ok(hash)
    }

    /// Reads and verifies the artifact for `hash`.
    ///
    /// Returns `Ok(None)` when no file exists at the artifact path. A file
    /// larger than [`MAX_ARTIFACT_BYTES`] or whose bytes do not hash to `hash`
    /// is reported as [`CookError::CorruptArtifact`].
    pub fn get(&self, hash: &ContentHash) -> Result<Option<Vec<u8>>, CookError> {
        let path = self.artifact_path(hash);
        match read_limited(&path, MAX_ARTIFACT_BYTES, "read cached artifact")? {
            LimitedRead::Missing => Ok(None),
            LimitedRead::TooLarge => Err(CookError::CorruptArtifact { hash: *hash }),
            LimitedRead::Found(bytes) => {
                if ContentHash::of(&bytes) != *hash {
                    return Err(CookError::CorruptArtifact { hash: *hash });
                }
                Ok(Some(bytes))
            }
        }
    }

    /// Returns whether a regular file exists at the artifact path for `hash`.
    ///
    /// This is a cheap existence check and does not read or verify content;
    /// use [`CookCache::get`] for a verified read.
    pub fn contains(&self, hash: &ContentHash) -> bool {
        self.artifact_path(hash).is_file()
    }

    /// Removes the artifact file for `hash`, returning whether it existed.
    pub fn remove(&self, hash: &ContentHash) -> Result<bool, CookError> {
        let path = self.artifact_path(hash);
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(CookError::io("remove cached artifact", &path, &error)),
        }
    }

    /// Deletes unreferenced artifacts under `<root>/artifacts`.
    ///
    /// Only files at exact artifact paths (`<artifacts>/<2 lowercase hex>/
    /// <32 lowercase hex>.bin`, with the shard directory matching the first
    /// two hex digits of the file name) are considered. Referenced files are
    /// counted as `kept`. Unreferenced ones are deleted and counted in
    /// `removed` and `bytes_freed`; deletion failures are counted in `failed`
    /// (a file that vanished concurrently is ignored). Everything else —
    /// temporary `.trit-tmp-*` files, unrelated files, nested directories and
    /// entries outside `<root>/artifacts` — is left untouched and not counted.
    /// A missing artifacts directory yields an empty report.
    pub fn gc(&self, referenced: &BTreeSet<ContentHash>) -> Result<GcReport, CookError> {
        let mut report = GcReport::default();
        let artifacts_dir = self.root.join(ARTIFACTS_DIR);
        let shard_entries = match fs::read_dir(&artifacts_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(report),
            Err(error) => {
                return Err(CookError::io(
                    "scan cache directory",
                    &artifacts_dir,
                    &error,
                ))
            }
        };
        let mut shard_paths: Vec<PathBuf> = Vec::new();
        for entry in shard_entries {
            let entry = entry
                .map_err(|error| CookError::io("scan cache directory", &artifacts_dir, &error))?;
            shard_paths.push(entry.path());
        }
        shard_paths.sort();
        for shard_path in shard_paths {
            let Some(shard_name) = shard_path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if shard_name.len() != 2 || !is_lower_hex(shard_name) {
                continue;
            }
            let metadata = match fs::symlink_metadata(&shard_path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(CookError::io("scan cache directory", &shard_path, &error));
                }
            };
            if !metadata.is_dir() {
                continue;
            }
            let entries = fs::read_dir(&shard_path)
                .map_err(|error| CookError::io("scan cache directory", &shard_path, &error))?;
            let mut file_paths: Vec<PathBuf> = Vec::new();
            for entry in entries {
                let entry = entry
                    .map_err(|error| CookError::io("scan cache directory", &shard_path, &error))?;
                file_paths.push(entry.path());
            }
            file_paths.sort();
            for file_path in file_paths {
                let Some(name) = file_path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                let Some(stem) = name.strip_suffix(".bin") else {
                    continue;
                };
                if stem.len() != 32 || !is_lower_hex(stem) || &stem[..2] != shard_name {
                    continue;
                }
                let Ok(hash) = ContentHash::from_hex(stem) else {
                    continue;
                };
                let metadata = match fs::symlink_metadata(&file_path) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(CookError::io("scan cache directory", &file_path, &error));
                    }
                };
                if !metadata.is_file() {
                    continue;
                }
                if referenced.contains(&hash) {
                    report.kept += 1;
                    continue;
                }
                match fs::remove_file(&file_path) {
                    Ok(()) => {
                        report.removed += 1;
                        report.bytes_freed = report.bytes_freed.saturating_add(metadata.len());
                    }
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(_) => report.failed += 1,
                }
            }
        }
        Ok(report)
    }
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
