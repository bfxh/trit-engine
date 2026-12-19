//! Incremental cook pipeline.
//!
//! [`cook`] reads every asset's source from a root directory, asks the
//! registered importer to convert it (or reuses a previous manifest entry whose
//! cache key still matches and whose artifacts are intact in the cache), stores
//! artifacts in the [`crate::CookCache`] and returns a fresh
//! [`CookReport`] containing a [`crate::CookManifest`]. The pipeline never
//! writes manifest files and never modifies the `previous` manifest; callers
//! decide where to save the returned manifest.
//!
//! # Cache key
//!
//! `settings_digest` is the 128-bit FNV-1a hash of:
//!
//! - the domain bytes `b"trit-cook-settings 1\0"`,
//! - the settings count as a big-endian `u32`,
//! - for each `(key, value)` in ascending key order: key byte length as a
//!   big-endian `u32`, key bytes, value byte length as a big-endian `u32`,
//!   value bytes.
//!
//! `cache_key` is the 128-bit FNV-1a hash of:
//!
//! - the domain bytes `b"trit-cook-cache-key 1\0"`,
//! - importer name length (`u32` BE) and bytes,
//! - importer version (`u32` BE),
//! - asset GUID bytes (16),
//! - source path length (`u32` BE) and bytes (renaming an asset's path
//!   therefore re-cooks it, even if the importer output would be unchanged),
//! - settings digest bytes (16),
//! - source content hash bytes (16),
//! - dependency count (`u32` BE),
//! - for each direct dependency in ascending GUID order: dependency GUID bytes
//!   (16) followed by the dependency's `cache_key` bytes (16).
//!
//! Because each key embeds its dependencies' cache keys, any change to a
//! direct or transitive dependency (source, settings, importer, version, path,
//! or one of its own dependencies) changes every downstream cache key.
//!
//! # Reuse rules
//!
//! An asset is reused when `previous` has an entry for it, the freshly computed
//! cache key equals the entry's `cache_key` (and, defensively, its
//! `source_hash`, `importer`, `importer_version`, `settings_digest` and
//! `dependencies` all equal the current values), and every artifact listed in
//! the entry is present in the cache with a matching length and a verified
//! content hash. A missing, truncated or corrupted cached artifact causes that
//! asset to be re-cooked and its artifacts to be rewritten through
//! [`crate::CookCache::put`] (healing the cache). An asset requires a
//! registered importer even when it would otherwise be reusable; a missing
//! importer is always reported as [`CookError::MissingImporter`].
//!
//! # Report counters
//!
//! `artifacts_written` counts every successful `cache.put` call made during
//! this run and `bytes_written` is the sum of the byte lengths passed to those
//! calls. Both count artifacts of re-cooked assets even when the cache already
//! held identical bytes, and neither counts artifacts of reused assets.
//! `cooked` and `reused` are returned in ascending GUID order, even though the
//! run itself processes assets in topological order.
//!
//! # Failure behaviour
//!
//! Errors are returned immediately. A failed importer does not modify the
//! `previous` manifest and never deletes artifacts already in the cache; an
//! asset that failed before `put` leaves no artifacts of its own, while assets
//! cooked earlier in the same run may already have populated the cache (those
//! files are simply unreferenced until a later successful cook and can be
//! reclaimed with [`crate::CookCache::gc`]). Cycles and unknown dependencies
//! are rejected before any source is read or any cache entry is written.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use crate::cache::CookCache;
use crate::database::{AssetDatabase, SourceRecord};
use crate::error::CookError;
use crate::guid::AssetGuid;
use crate::hash::ContentHash;
use crate::importer::{validate_import_output, ImporterRegistry};
use crate::manifest::{CookEntry, CookManifest, CookedArtifact};

/// Maximum size in bytes of one source file read by the pipeline.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024 * 1024;

const SETTINGS_DOMAIN: &[u8] = b"trit-cook-settings 1\0";
const CACHE_KEY_DOMAIN: &[u8] = b"trit-cook-cache-key 1\0";

/// Options for [`cook_with_options`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookOptions {
    /// Directory that asset source paths are resolved against.
    pub root: PathBuf,
    /// Maximum accepted source file size in bytes (`1..=MAX_SOURCE_BYTES`).
    pub max_source_bytes: usize,
}

impl CookOptions {
    /// Creates options with the default [`MAX_SOURCE_BYTES`] limit.
    ///
    /// Returns [`CookError::InvalidOption`] when `root` is empty.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, CookError> {
        Self::with_max_source_bytes(root, MAX_SOURCE_BYTES)
    }

    /// Creates options with an explicit source size limit.
    pub fn with_max_source_bytes(
        root: impl Into<PathBuf>,
        max_source_bytes: usize,
    ) -> Result<Self, CookError> {
        let options = Self {
            root: root.into(),
            max_source_bytes,
        };
        options.validate()?;
        Ok(options)
    }

    /// Validates the options.
    ///
    /// `root` must be non-empty and `max_source_bytes` must be within
    /// `1..=MAX_SOURCE_BYTES`.
    pub fn validate(&self) -> Result<(), CookError> {
        if self.root.as_os_str().is_empty() {
            return Err(CookError::InvalidOption {
                name: "root",
                message: "source root must not be empty".to_string(),
            });
        }
        if self.max_source_bytes == 0 || self.max_source_bytes > MAX_SOURCE_BYTES {
            return Err(CookError::InvalidLimit {
                name: "max_source_bytes",
                value: self.max_source_bytes,
                max: MAX_SOURCE_BYTES,
            });
        }
        Ok(())
    }
}

/// Result of one [`cook`] run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookReport {
    /// Fresh manifest containing exactly the assets currently in the database.
    pub manifest: CookManifest,
    /// GUIDs that were re-cooked (sorted ascending).
    pub cooked: Vec<AssetGuid>,
    /// GUIDs whose previous manifest entry and cached artifacts were reused
    /// (sorted ascending).
    pub reused: Vec<AssetGuid>,
    /// Number of successful `cache.put` calls (see the module documentation).
    pub artifacts_written: usize,
    /// Total bytes passed to those `cache.put` calls.
    pub bytes_written: u64,
}

/// Cooks every asset in `db` with the default [`MAX_SOURCE_BYTES`] limit.
///
/// Equivalent to [`CookOptions::new`] followed by [`cook_with_options`].
/// `root` is the source root directory; `previous` is an optional manifest
/// from an earlier run used for reuse decisions.
pub fn cook(
    root: &Path,
    db: &AssetDatabase,
    registry: &ImporterRegistry,
    cache: &CookCache,
    previous: Option<&CookManifest>,
) -> Result<CookReport, CookError> {
    let options = CookOptions::new(root)?;
    cook_with_options(&options, db, registry, cache, previous)
}

/// Cooks every asset in `db` using explicit options.
///
/// Assets are processed in the deterministic topological order of `db`.
/// The returned manifest contains only the assets currently registered in
/// `db`; entries of `previous` for removed assets simply disappear.
pub fn cook_with_options(
    options: &CookOptions,
    db: &AssetDatabase,
    registry: &ImporterRegistry,
    cache: &CookCache,
    previous: Option<&CookManifest>,
) -> Result<CookReport, CookError> {
    options.validate()?;
    let order = db.topological_order()?;
    let canonical_root = canonical_source_root(&options.root)?;
    let mut manifest = CookManifest::new();
    let mut cache_keys: BTreeMap<AssetGuid, ContentHash> = BTreeMap::new();
    let mut cooked: Vec<AssetGuid> = Vec::new();
    let mut reused: Vec<AssetGuid> = Vec::new();
    let mut artifacts_written: usize = 0;
    let mut bytes_written: u64 = 0;

    for guid in order {
        let Some(record) = db.get(guid) else {
            continue;
        };
        let source = read_source(
            &options.root,
            canonical_root.as_deref(),
            guid,
            &record.path,
            options.max_source_bytes,
        )?;
        let source_hash = ContentHash::of(&source);
        let current_settings_digest = settings_digest(&record.settings);
        let mut dependency_keys: Vec<(AssetGuid, ContentHash)> =
            Vec::with_capacity(record.dependencies.len());
        for &dependency in &record.dependencies {
            let Some(key) = cache_keys.get(&dependency) else {
                return Err(CookError::UnknownDependency {
                    asset: guid,
                    dependency,
                });
            };
            dependency_keys.push((dependency, *key));
        }
        let Some(importer) = registry.get(record.importer.as_str()) else {
            return Err(CookError::MissingImporter {
                asset: guid,
                importer: record.importer.clone(),
            });
        };
        let importer_version = importer.version();
        let cache_key = compute_cache_key(
            record,
            importer_version,
            &source_hash,
            &current_settings_digest,
            &dependency_keys,
        );

        let mut reusable_entry: Option<CookEntry> = None;
        if let Some(entry) = previous.and_then(|manifest| manifest.get(guid)) {
            if entry_matches(
                entry,
                record,
                importer_version,
                &source_hash,
                &current_settings_digest,
                &cache_key,
            ) && artifacts_reusable(cache, entry)?
            {
                reusable_entry = Some(entry.clone());
            }
        }

        let entry = if let Some(entry) = reusable_entry {
            reused.push(guid);
            entry
        } else {
            let input = crate::importer::ImportInput {
                guid,
                path: &record.path,
                settings: &record.settings,
                source: &source,
            };
            let output = importer
                .import(&input)
                .map_err(|error| CookError::Importer {
                    asset: guid,
                    importer: record.importer.clone(),
                    message: error.to_string(),
                })?;
            validate_import_output(guid, &record.importer, &output)?;
            let mut produced = output.artifacts;
            produced.sort_by(|left, right| left.label.cmp(&right.label));
            let mut artifacts = Vec::with_capacity(produced.len());
            for artifact in produced {
                let hash = cache.put(&artifact.bytes)?;
                artifacts_written += 1;
                bytes_written = bytes_written.saturating_add(artifact.bytes.len() as u64);
                artifacts.push(CookedArtifact {
                    label: artifact.label,
                    hash,
                    bytes: artifact.bytes.len() as u64,
                });
            }
            cooked.push(guid);
            CookEntry {
                guid,
                source_hash,
                importer: record.importer.clone(),
                importer_version,
                settings_digest: current_settings_digest,
                cache_key,
                dependencies: record.dependencies.clone(),
                artifacts,
            }
        };
        cache_keys.insert(guid, entry.cache_key);
        manifest.insert(entry)?;
    }

    cooked.sort_unstable();
    reused.sort_unstable();
    Ok(CookReport {
        manifest,
        cooked,
        reused,
        artifacts_written,
        bytes_written,
    })
}

/// Resolves the source root to a canonical path; `Ok(None)` if it does not
/// exist yet.
pub(crate) fn canonical_source_root(root: &Path) -> Result<Option<PathBuf>, CookError> {
    match fs::canonicalize(root) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(CookError::io("resolve source root", root, &error)),
    }
}

/// Reads one asset source file with size and root-escape checks.
///
/// The candidate path is `root.join(relative)` and must canonicalize to a path
/// under the canonical root. Missing files report [`CookError::MissingSource`],
/// non-regular files [`CookError::SourceNotFile`], files resolving outside the
/// root [`CookError::SourceEscapesRoot`] and oversized files
/// [`CookError::SourceTooLarge`].
pub(crate) fn read_source(
    root: &Path,
    canonical_root: Option<&Path>,
    guid: AssetGuid,
    relative: &str,
    limit: usize,
) -> Result<Vec<u8>, CookError> {
    let candidate = root.join(relative);
    let canonical = match fs::canonicalize(&candidate) {
        Ok(path) => path,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(CookError::MissingSource {
                guid,
                path: relative.to_string(),
            });
        }
        Err(error) => return Err(CookError::io("resolve asset source", &candidate, &error)),
    };
    match canonical_root {
        Some(root_canonical) => {
            if !canonical.starts_with(root_canonical) {
                return Err(CookError::SourceEscapesRoot {
                    guid,
                    path: relative.to_string(),
                });
            }
        }
        None => {
            return Err(CookError::MissingSource {
                guid,
                path: relative.to_string(),
            });
        }
    }
    let metadata = match fs::metadata(&canonical) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(CookError::MissingSource {
                guid,
                path: relative.to_string(),
            });
        }
        Err(error) => return Err(CookError::io("read asset source", &canonical, &error)),
    };
    if !metadata.is_file() {
        return Err(CookError::SourceNotFile {
            guid,
            path: relative.to_string(),
        });
    }
    if metadata.len() > limit as u64 {
        return Err(CookError::SourceTooLarge {
            guid,
            path: relative.to_string(),
            limit,
        });
    }
    let file = File::open(&canonical).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            CookError::MissingSource {
                guid,
                path: relative.to_string(),
            }
        } else {
            CookError::io("read asset source", &canonical, &error)
        }
    })?;
    let mut bytes = Vec::new();
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| CookError::io("read asset source", &canonical, &error))?;
    if bytes.len() > limit {
        return Err(CookError::SourceTooLarge {
            guid,
            path: relative.to_string(),
            limit,
        });
    }
    Ok(bytes)
}

/// Computes the canonical digest of a settings map.
///
/// See the module documentation for the exact byte encoding.
pub(crate) fn settings_digest(settings: &BTreeMap<String, String>) -> ContentHash {
    let mut buffer = Vec::new();
    buffer.extend_from_slice(SETTINGS_DOMAIN);
    buffer.extend_from_slice(&(settings.len() as u32).to_be_bytes());
    for (key, value) in settings {
        buffer.extend_from_slice(&(key.len() as u32).to_be_bytes());
        buffer.extend_from_slice(key.as_bytes());
        buffer.extend_from_slice(&(value.len() as u32).to_be_bytes());
        buffer.extend_from_slice(value.as_bytes());
    }
    ContentHash::of(&buffer)
}

/// Computes the cache key for a record.
///
/// See the module documentation for the exact byte encoding.
pub(crate) fn compute_cache_key(
    record: &SourceRecord,
    importer_version: u32,
    source_hash: &ContentHash,
    settings_digest: &ContentHash,
    dependency_keys: &[(AssetGuid, ContentHash)],
) -> ContentHash {
    let mut buffer = Vec::new();
    buffer.extend_from_slice(CACHE_KEY_DOMAIN);
    let importer_name = record.importer.as_str();
    buffer.extend_from_slice(&(importer_name.len() as u32).to_be_bytes());
    buffer.extend_from_slice(importer_name.as_bytes());
    buffer.extend_from_slice(&importer_version.to_be_bytes());
    buffer.extend_from_slice(record.guid.as_bytes());
    buffer.extend_from_slice(&(record.path.len() as u32).to_be_bytes());
    buffer.extend_from_slice(record.path.as_bytes());
    buffer.extend_from_slice(settings_digest.as_bytes());
    buffer.extend_from_slice(source_hash.as_bytes());
    let dependency_count = u32::try_from(dependency_keys.len()).unwrap_or(u32::MAX);
    buffer.extend_from_slice(&dependency_count.to_be_bytes());
    for (guid, key) in dependency_keys {
        buffer.extend_from_slice(guid.as_bytes());
        buffer.extend_from_slice(key.as_bytes());
    }
    ContentHash::of(&buffer)
}

fn entry_matches(
    entry: &CookEntry,
    record: &SourceRecord,
    importer_version: u32,
    source_hash: &ContentHash,
    settings_digest: &ContentHash,
    cache_key: &ContentHash,
) -> bool {
    entry.guid == record.guid
        && entry.source_hash == *source_hash
        && entry.importer == record.importer
        && entry.importer_version == importer_version
        && entry.settings_digest == *settings_digest
        && entry.cache_key == *cache_key
        && entry.dependencies == record.dependencies
}

fn artifacts_reusable(cache: &CookCache, entry: &CookEntry) -> Result<bool, CookError> {
    for artifact in &entry.artifacts {
        match cache.get(&artifact.hash) {
            Ok(Some(bytes)) => {
                if bytes.len() as u64 != artifact.bytes {
                    return Ok(false);
                }
            }
            Ok(None) => return Ok(false),
            Err(CookError::CorruptArtifact { .. }) => return Ok(false),
            Err(other) => return Err(other),
        }
    }
    Ok(true)
}
