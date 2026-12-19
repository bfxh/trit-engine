//! Runtime GUID asset library and manifest hot reload.
//!
//! [`RuntimeAssetLibrary`] owns an immutable, fully verified view of a cook
//! manifest and its content-addressed cache. Construction
//! ([`RuntimeAssetLibrary::new`] / [`RuntimeAssetLibrary::load`]) reads every
//! artifact listed by every manifest entry through `trit_cook::CookCache::get`
//! and rejects the library if any artifact is missing, corrupt or has a length
//! that differs from the manifest, so a constructed library never contains a
//! half-verified entry.
//!
//! # Numeric asset id index
//!
//! Scenes refer to assets either by numeric id (for example `render.asset` is
//! an integer material id) or by GUID text. To connect numeric ids to cooked
//! assets, the library builds a `u64 -> AssetGuid` map from artifacts whose
//! label is exactly `asset_id`. Such an artifact must contain a canonical
//! unsigned decimal `u64` (ASCII digits, no sign, no leading zeros except `0`
//! itself) followed by an optional single `\n`; anything else is rejected with
//! [`AssetLibraryError::InvalidNumericId`]. Each entry has at most one
//! `asset_id` artifact because artifact labels are unique; if two entries map
//! the same numeric id to different GUIDs, construction or reload fails with
//! [`AssetLibraryError::DuplicateNumericId`].
//!
//! # Reload semantics
//!
//! [`RuntimeAssetLibrary::reload`] verifies the complete replacement manifest
//! (all artifacts readable, hash and length checked, numeric ids parsed)
//! **before** touching the current manifest or index. On any error the old
//! library is preserved byte-for-byte. On success it atomically swaps the
//! manifest and index and returns a sorted diff:
//!
//! - `added`: GUIDs present only in the new manifest;
//! - `updated`: GUIDs present in both manifests whose [`CookEntry`] differs in
//!   any field (`source_hash`, `importer`, `importer_version`,
//!   `settings_digest`, `cache_key`, `dependencies` or `artifacts`);
//! - `removed`: GUIDs present only in the old manifest.
//!
//! # Hot reload
//!
//! [`RuntimeHotReload`] watches one manifest file. It reads the file with a
//! bound of `MAX_MANIFEST_BYTES`, fingerprints the bytes with
//! `ContentHash::of` and only parses/reloads when the fingerprint differs from
//! the last observed content ("last observed" includes content that failed to
//! parse or verify, so the same bad file does not trigger work or repeated
//! errors on every poll):
//!
//! - Unchanged fingerprint: `poll` returns `Ok(None)`. If the last change
//!   failed, [`RuntimeHotReload::last_error`] still holds that error.
//! - Changed content that parses and verifies: the library is replaced, the
//!   fingerprint is updated, `last_error` is cleared and `poll` returns
//!   `Ok(Some(report))`.
//! - Changed content that fails to parse or verify: the old library is kept,
//!   the fingerprint is updated to the failed content, `last_error` records
//!   the error and `poll` returns `Err`. Polling the same unchanged bad file
//!   again returns `Ok(None)` until the file changes, or until
//!   [`RuntimeHotReload::reload_now`] forces a retry (for example after the
//!   missing cache artifact was restored).
//! - Missing, unreadable or oversized manifest file: the old library is kept,
//!   `last_error` records the error, the observed fingerprint is cleared so the
//!   next readable file is always evaluated, and `poll` returns `Err`.
//!   Polling again while the file is still unreadable keeps returning `Err`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use trit_cook::{
    AssetGuid, ContentHash, CookCache, CookEntry, CookError, CookManifest, CookedArtifact,
    MAX_MANIFEST_BYTES,
};

use crate::fsutil::{read_limited, FsError, LimitedRead};

/// Artifact label whose canonical decimal `u64` content registers a numeric
/// asset id for the owning manifest entry.
pub const ASSET_ID_LABEL: &str = "asset_id";

/// Errors produced by the runtime asset library, bundle verification and file
/// helpers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetLibraryError {
    /// A filesystem operation failed.
    Io {
        /// Short description of what was being attempted.
        action: &'static str,
        /// Path involved.
        path: PathBuf,
        /// Operating-system error text.
        message: String,
    },
    /// A file exceeds its accepted size limit.
    TooLarge {
        /// Short description of what was being attempted.
        action: &'static str,
        /// Path involved.
        path: PathBuf,
        /// Maximum accepted size in bytes.
        limit: usize,
    },
    /// A `trit_cook` operation failed (cache I/O, bundle construction, ...).
    Cook(CookError),
    /// Manifest text could not be parsed as a canonical cook manifest.
    InvalidManifest(String),
    /// A manifest artifact is absent from the cache.
    MissingArtifact {
        /// Owning asset GUID.
        guid: AssetGuid,
        /// Artifact label.
        label: String,
        /// Artifact content hash.
        hash: ContentHash,
    },
    /// A manifest artifact exists in the cache but its content does not match
    /// its hash or exceeds the artifact size limit.
    ArtifactCorrupt {
        /// Owning asset GUID.
        guid: AssetGuid,
        /// Artifact label.
        label: String,
        /// Artifact content hash.
        hash: ContentHash,
    },
    /// A cached artifact's length differs from the manifest declaration.
    ArtifactSizeMismatch {
        /// Owning asset GUID.
        guid: AssetGuid,
        /// Artifact label.
        label: String,
        /// Artifact content hash.
        hash: ContentHash,
        /// Length declared in the manifest.
        expected: u64,
        /// Length actually read from the cache.
        actual: u64,
    },
    /// A bundle blob is absent from the cache.
    MissingBlob {
        /// Blob content hash.
        hash: ContentHash,
    },
    /// A bundle blob exists in the cache but its content does not match its
    /// hash or exceeds the artifact size limit.
    CorruptBlob {
        /// Blob content hash.
        hash: ContentHash,
    },
    /// A cached bundle blob's length differs from the bundle declaration.
    BlobSizeMismatch {
        /// Blob content hash.
        hash: ContentHash,
        /// Length declared in the bundle.
        expected: u64,
        /// Length actually read from the cache.
        actual: u64,
    },
    /// An `asset_id` artifact does not contain a canonical decimal `u64`.
    InvalidNumericId {
        /// Owning asset GUID.
        guid: AssetGuid,
        /// Artifact label (always `asset_id`).
        label: String,
        /// Description of the problem.
        message: String,
    },
    /// Two manifest entries map the same numeric asset id to different GUIDs.
    DuplicateNumericId {
        /// Conflicting numeric id.
        id: u64,
        /// First GUID (smaller GUID) that claimed the id.
        first: AssetGuid,
        /// Second GUID that claimed the id.
        second: AssetGuid,
    },
}

impl fmt::Display for AssetLibraryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                action,
                path,
                message,
            } => write!(
                f,
                "I/O error while trying to {action} at {}: {message}",
                path.display()
            ),
            Self::TooLarge {
                action,
                path,
                limit,
            } => write!(
                f,
                "I/O error while trying to {action} at {}: file exceeds {limit} bytes",
                path.display()
            ),
            Self::Cook(error) => write!(f, "{error}"),
            Self::InvalidManifest(message) => write!(f, "invalid cook manifest: {message}"),
            Self::MissingArtifact { guid, label, hash } => write!(
                f,
                "artifact {label:?} ({hash}) of asset {guid} is missing from the cache"
            ),
            Self::ArtifactCorrupt { guid, label, hash } => write!(
                f,
                "artifact {label:?} ({hash}) of asset {guid} is corrupt"
            ),
            Self::ArtifactSizeMismatch {
                guid,
                label,
                expected,
                actual,
                ..
            } => write!(
                f,
                "artifact {label:?} of asset {guid} is {actual} bytes but the manifest declares {expected}"
            ),
            Self::MissingBlob { hash } => write!(f, "bundle blob {hash} is missing from the cache"),
            Self::CorruptBlob { hash } => write!(f, "bundle blob {hash} is corrupt"),
            Self::BlobSizeMismatch {
                hash,
                expected,
                actual,
            } => write!(
                f,
                "bundle blob {hash} is {actual} bytes but the bundle declares {expected}"
            ),
            Self::InvalidNumericId {
                guid,
                label,
                message,
            } => write!(
                f,
                "artifact {label:?} of asset {guid} is not a valid numeric asset id: {message}"
            ),
            Self::DuplicateNumericId { id, first, second } => write!(
                f,
                "numeric asset id {id} is claimed by both {first} and {second}"
            ),
        }
    }
}

impl std::error::Error for AssetLibraryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Cook(error) => Some(error),
            _ => None,
        }
    }
}

impl From<CookError> for AssetLibraryError {
    fn from(error: CookError) -> Self {
        Self::Cook(error)
    }
}

impl From<FsError> for AssetLibraryError {
    fn from(error: FsError) -> Self {
        match error {
            FsError::Io {
                action,
                path,
                message,
            } => Self::Io {
                action,
                path,
                message,
            },
        }
    }
}

/// Diff and verification counters returned by a successful reload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReloadReport {
    /// GUIDs present only in the new manifest (ascending).
    pub added: Vec<AssetGuid>,
    /// GUIDs present in both manifests whose entry changed (ascending).
    pub updated: Vec<AssetGuid>,
    /// GUIDs present only in the old manifest (ascending).
    pub removed: Vec<AssetGuid>,
    /// Number of artifacts verified in the new manifest.
    pub artifacts_verified: usize,
    /// Total byte length of the verified artifacts.
    pub total_bytes: u64,
}

/// A verified, immutable view of a cook manifest and its artifact cache.
#[derive(Clone, Debug)]
pub struct RuntimeAssetLibrary {
    cache: CookCache,
    manifest: CookManifest,
    numeric_ids: BTreeMap<u64, AssetGuid>,
    numeric_by_guid: BTreeMap<AssetGuid, u64>,
}

impl RuntimeAssetLibrary {
    /// Creates a library from `cache_root` and `manifest`.
    ///
    /// Every artifact of every entry must be readable from the cache with a
    /// matching hash and length, and every `asset_id` artifact must parse as a
    /// canonical decimal `u64` without conflicts. Any failure is returned and
    /// no partial library is created.
    pub fn new(
        cache_root: impl Into<PathBuf>,
        manifest: CookManifest,
    ) -> Result<Self, AssetLibraryError> {
        let cache = CookCache::new(cache_root);
        let verified = verify_manifest(&cache, &manifest, true)?;
        Ok(Self {
            cache,
            manifest,
            numeric_ids: verified.numeric_ids,
            numeric_by_guid: verified.numeric_by_guid,
        })
    }

    /// Loads a manifest file (bounded by `MAX_MANIFEST_BYTES`) and verifies it
    /// like [`RuntimeAssetLibrary::new`].
    pub fn load(
        cache_root: impl Into<PathBuf>,
        manifest_path: &Path,
    ) -> Result<Self, AssetLibraryError> {
        let bytes = read_manifest_bytes(manifest_path)?;
        let manifest = parse_manifest_bytes(&bytes)?;
        Self::new(cache_root, manifest)
    }

    /// The verified manifest.
    pub fn manifest(&self) -> &CookManifest {
        &self.manifest
    }

    /// The artifact cache handle.
    pub fn cache(&self) -> &CookCache {
        &self.cache
    }

    /// The cache root directory.
    pub fn cache_root(&self) -> &Path {
        self.cache.root()
    }

    /// Number of manifest entries.
    pub fn len(&self) -> usize {
        self.manifest.len()
    }

    /// Whether the manifest has no entries.
    pub fn is_empty(&self) -> bool {
        self.manifest.is_empty()
    }

    /// Whether `guid` has a manifest entry.
    pub fn contains(&self, guid: AssetGuid) -> bool {
        self.manifest.contains_key(guid)
    }

    /// The manifest entry for `guid`, if present.
    pub fn entry(&self, guid: AssetGuid) -> Option<&CookEntry> {
        self.manifest.get(guid)
    }

    /// The declared artifacts of `guid`, if the entry exists.
    pub fn artifacts(&self, guid: AssetGuid) -> Option<&[CookedArtifact]> {
        self.manifest
            .get(guid)
            .map(|entry| entry.artifacts.as_slice())
    }

    /// Convenience alias for [`RuntimeAssetLibrary::entry`].
    pub fn resolve_asset(&self, guid: AssetGuid) -> Option<&CookEntry> {
        self.manifest.get(guid)
    }

    /// Reads and verifies one artifact.
    ///
    /// Returns `Ok(None)` when `guid` has no manifest entry or the entry has no
    /// artifact with `label`. Otherwise the bytes are read from the cache and
    /// checked against the declared hash and length.
    pub fn artifact(
        &self,
        guid: AssetGuid,
        label: &str,
    ) -> Result<Option<Vec<u8>>, AssetLibraryError> {
        let Some(entry) = self.manifest.get(guid) else {
            return Ok(None);
        };
        let Some(artifact) = entry
            .artifacts
            .iter()
            .find(|artifact| artifact.label == label)
        else {
            return Ok(None);
        };
        let bytes = match self.cache.get(&artifact.hash) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                return Err(AssetLibraryError::MissingArtifact {
                    guid,
                    label: artifact.label.clone(),
                    hash: artifact.hash,
                })
            }
            Err(CookError::CorruptArtifact { .. }) => {
                return Err(AssetLibraryError::ArtifactCorrupt {
                    guid,
                    label: artifact.label.clone(),
                    hash: artifact.hash,
                })
            }
            Err(error) => return Err(AssetLibraryError::Cook(error)),
        };
        let actual = bytes.len() as u64;
        if actual != artifact.bytes {
            return Err(AssetLibraryError::ArtifactSizeMismatch {
                guid,
                label: artifact.label.clone(),
                hash: artifact.hash,
                expected: artifact.bytes,
                actual,
            });
        }
        Ok(Some(bytes))
    }

    /// Resolves a numeric asset id registered by an `asset_id` artifact.
    pub fn resolve_numeric_asset(&self, id: u64) -> Option<AssetGuid> {
        self.numeric_ids.get(&id).copied()
    }

    /// The complete numeric asset id index (`id -> guid`, ascending by id).
    pub fn numeric_ids(&self) -> &BTreeMap<u64, AssetGuid> {
        &self.numeric_ids
    }

    /// Lists every numeric asset id mapping as `(id, guid)` pairs sorted
    /// ascending by numeric id.
    ///
    /// The mappings come from `asset_id` artifacts: each entry has at most
    /// one such artifact (artifact labels are unique) and a numeric id may be
    /// claimed by at most one entry, so the index is a one-to-one relation
    /// between the registered numeric ids and their owning asset GUIDs. This
    /// is a read-only snapshot useful for bridging scene component values
    /// (for example `render.asset`) to asset GUIDs.
    pub fn numeric_asset_ids(&self) -> Vec<(u64, AssetGuid)> {
        self.numeric_ids
            .iter()
            .map(|(&id, &guid)| (id, guid))
            .collect()
    }

    /// Returns the GUID registered for numeric asset id `id`, if any.
    ///
    /// Alias of [`RuntimeAssetLibrary::resolve_numeric_asset`].
    pub fn guid_for_numeric(&self, id: u64) -> Option<AssetGuid> {
        self.resolve_numeric_asset(id)
    }

    /// Returns the numeric asset id registered by `guid`'s `asset_id`
    /// artifact, if any.
    ///
    /// Because artifact labels are unique per entry and duplicate numeric ids
    /// are rejected at construction, a GUID has at most one numeric id.
    pub fn numeric_id_for_guid(&self, guid: AssetGuid) -> Option<u64> {
        self.numeric_by_guid.get(&guid).copied()
    }

    /// Returns the numeric asset ids registered by `guid` as a vector: either
    /// an empty vector or a single-element vector containing the id returned
    /// by [`RuntimeAssetLibrary::numeric_id_for_guid`].
    pub fn numeric_ids_for_guid(&self, guid: AssetGuid) -> Vec<u64> {
        self.numeric_by_guid
            .get(&guid)
            .copied()
            .into_iter()
            .collect()
    }

    /// Verifies `manifest` completely and, only on success, replaces the
    /// current manifest and numeric index.
    ///
    /// On error the old library is left untouched. See the module
    /// documentation for the exact `added` / `updated` / `removed` rules.
    pub fn reload(&mut self, manifest: CookManifest) -> Result<ReloadReport, AssetLibraryError> {
        let verified = verify_manifest(&self.cache, &manifest, true)?;
        let (added, updated, removed) = diff_manifests(&self.manifest, &manifest);
        self.manifest = manifest;
        self.numeric_ids = verified.numeric_ids;
        self.numeric_by_guid = verified.numeric_by_guid;
        Ok(ReloadReport {
            added,
            updated,
            removed,
            artifacts_verified: verified.artifacts_verified,
            total_bytes: verified.total_bytes,
        })
    }
}

/// Watches a manifest file and hot-swaps a [`RuntimeAssetLibrary`] on change.
#[derive(Debug)]
pub struct RuntimeHotReload {
    manifest_path: PathBuf,
    library: RuntimeAssetLibrary,
    observed: Option<ContentHash>,
    last_error: Option<String>,
}

impl RuntimeHotReload {
    /// Performs the initial load.
    ///
    /// Reads and parses the manifest file and verifies every artifact. A
    /// missing, unreadable, oversized, malformed or unverifiable initial
    /// manifest is returned as an error and no watcher is created.
    pub fn new(
        cache_root: impl Into<PathBuf>,
        manifest_path: impl Into<PathBuf>,
    ) -> Result<Self, AssetLibraryError> {
        let manifest_path = manifest_path.into();
        let bytes = read_manifest_bytes(&manifest_path)?;
        let manifest = parse_manifest_bytes(&bytes)?;
        let library = RuntimeAssetLibrary::new(cache_root, manifest)?;
        let observed = Some(ContentHash::of(&bytes));
        Ok(Self {
            manifest_path,
            library,
            observed,
            last_error: None,
        })
    }

    /// The current verified library.
    pub fn library(&self) -> &RuntimeAssetLibrary {
        &self.library
    }

    /// The manifest file being watched.
    pub fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }

    /// Error recorded by the most recent failed poll or forced reload, cleared
    /// by the next successful reload. An unchanged bad manifest that is polled
    /// again keeps its recorded error even though `poll` returns `Ok(None)`.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Re-reads the manifest file and reloads when its content fingerprint
    /// changed since the last observed content.
    ///
    /// See the module documentation for the exact success, failure and
    /// unchanged-file behaviour.
    pub fn poll(&mut self) -> Result<Option<ReloadReport>, AssetLibraryError> {
        self.reload_inner(false)
    }

    /// Forces a re-read, parse, verification and reload even when the manifest
    /// content fingerprint is unchanged.
    ///
    /// Useful to retry after an external fix (for example restoring a missing
    /// cache artifact) without modifying the manifest file. On success the
    /// observed fingerprint is refreshed and `last_error` is cleared; on
    /// failure the old library is kept, `last_error` is recorded and the error
    /// is returned.
    pub fn reload_now(&mut self) -> Result<ReloadReport, AssetLibraryError> {
        match self.reload_inner(true)? {
            Some(report) => Ok(report),
            None => Ok(ReloadReport::default()),
        }
    }

    fn reload_inner(&mut self, force: bool) -> Result<Option<ReloadReport>, AssetLibraryError> {
        let bytes = match read_manifest_bytes(&self.manifest_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.observed = None;
                self.last_error = Some(error.to_string());
                return Err(error);
            }
        };
        let fingerprint = ContentHash::of(&bytes);
        if !force && self.observed == Some(fingerprint) {
            return Ok(None);
        }
        match parse_manifest_bytes(&bytes).and_then(|manifest| self.library.reload(manifest)) {
            Ok(report) => {
                self.observed = Some(fingerprint);
                self.last_error = None;
                Ok(Some(report))
            }
            Err(error) => {
                self.observed = Some(fingerprint);
                self.last_error = Some(error.to_string());
                Err(error)
            }
        }
    }
}

/// Result of verifying a manifest against a cache.
pub(crate) struct VerifiedManifest {
    pub(crate) numeric_ids: BTreeMap<u64, AssetGuid>,
    pub(crate) numeric_by_guid: BTreeMap<AssetGuid, u64>,
    pub(crate) artifacts_verified: usize,
    pub(crate) total_bytes: u64,
}

/// Verifies every artifact of every entry, optionally building the numeric id
/// index.
pub(crate) fn verify_manifest(
    cache: &CookCache,
    manifest: &CookManifest,
    build_numeric_index: bool,
) -> Result<VerifiedManifest, AssetLibraryError> {
    let mut numeric_ids: BTreeMap<u64, AssetGuid> = BTreeMap::new();
    let mut numeric_by_guid: BTreeMap<AssetGuid, u64> = BTreeMap::new();
    let mut artifacts_verified: usize = 0;
    let mut total_bytes: u64 = 0;
    for entry in manifest.entries() {
        for artifact in &entry.artifacts {
            let bytes = match cache.get(&artifact.hash) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    return Err(AssetLibraryError::MissingArtifact {
                        guid: entry.guid,
                        label: artifact.label.clone(),
                        hash: artifact.hash,
                    })
                }
                Err(CookError::CorruptArtifact { .. }) => {
                    return Err(AssetLibraryError::ArtifactCorrupt {
                        guid: entry.guid,
                        label: artifact.label.clone(),
                        hash: artifact.hash,
                    })
                }
                Err(error) => return Err(AssetLibraryError::Cook(error)),
            };
            let actual = bytes.len() as u64;
            if actual != artifact.bytes {
                return Err(AssetLibraryError::ArtifactSizeMismatch {
                    guid: entry.guid,
                    label: artifact.label.clone(),
                    hash: artifact.hash,
                    expected: artifact.bytes,
                    actual,
                });
            }
            artifacts_verified = artifacts_verified.saturating_add(1);
            total_bytes = total_bytes.saturating_add(actual);
            if build_numeric_index && artifact.label == ASSET_ID_LABEL {
                let id = parse_numeric_id_artifact(&bytes).map_err(|message| {
                    AssetLibraryError::InvalidNumericId {
                        guid: entry.guid,
                        label: artifact.label.clone(),
                        message,
                    }
                })?;
                if let Some(existing) = numeric_ids.insert(id, entry.guid) {
                    if existing != entry.guid {
                        return Err(AssetLibraryError::DuplicateNumericId {
                            id,
                            first: existing,
                            second: entry.guid,
                        });
                    }
                }
                numeric_by_guid.insert(entry.guid, id);
            }
        }
    }
    Ok(VerifiedManifest {
        numeric_ids,
        numeric_by_guid,
        artifacts_verified,
        total_bytes,
    })
}

/// Parses an `asset_id` artifact: canonical unsigned decimal `u64` with an
/// optional single trailing `\n`.
fn parse_numeric_id_artifact(bytes: &[u8]) -> Result<u64, String> {
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if body.is_empty() {
        return Err("artifact is empty".to_string());
    }
    if !body.iter().all(u8::is_ascii_digit) {
        return Err(
            "expected canonical unsigned decimal digits followed by an optional single newline"
                .to_string(),
        );
    }
    let text = std::str::from_utf8(body).map_err(|_| "artifact is not valid UTF-8".to_string())?;
    let value: u64 = text
        .parse()
        .map_err(|_| format!("value {text:?} does not fit in a u64"))?;
    if value.to_string() != text {
        return Err(format!("value {text:?} is not written canonically"));
    }
    Ok(value)
}

/// Computes ascending `(added, updated, removed)` GUID lists between two
/// manifests.
pub(crate) fn diff_manifests(
    old: &CookManifest,
    new: &CookManifest,
) -> (Vec<AssetGuid>, Vec<AssetGuid>, Vec<AssetGuid>) {
    let mut added = Vec::new();
    let mut updated = Vec::new();
    let mut removed = Vec::new();
    for entry in new.entries() {
        match old.get(entry.guid) {
            None => added.push(entry.guid),
            Some(previous) if previous != entry => updated.push(entry.guid),
            Some(_) => {}
        }
    }
    for entry in old.entries() {
        if !new.contains_key(entry.guid) {
            removed.push(entry.guid);
        }
    }
    (added, updated, removed)
}

fn read_manifest_bytes(path: &Path) -> Result<Vec<u8>, AssetLibraryError> {
    let action = "read cook manifest";
    match read_limited(path, MAX_MANIFEST_BYTES, action)? {
        LimitedRead::Found(bytes) => Ok(bytes),
        LimitedRead::Missing => Err(AssetLibraryError::Io {
            action,
            path: path.to_path_buf(),
            message: "file does not exist".to_string(),
        }),
        LimitedRead::TooLarge => Err(AssetLibraryError::TooLarge {
            action,
            path: path.to_path_buf(),
            limit: MAX_MANIFEST_BYTES,
        }),
    }
}

fn parse_manifest_bytes(bytes: &[u8]) -> Result<CookManifest, AssetLibraryError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        AssetLibraryError::InvalidManifest("manifest is not valid UTF-8".to_string())
    })?;
    CookManifest::from_text(text)
        .map_err(|error| AssetLibraryError::InvalidManifest(error.to_string()))
}
