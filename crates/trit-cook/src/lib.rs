#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Deterministic, headless asset cooking pipeline built only on the standard
//! library.
//!
//! The crate has no third-party dependencies and performs no network or
//! background work. It is organised in layers that can be used independently:
//!
//! - **Identifiers and primitives**: [`AssetGuid`] (128-bit asset id),
//!   [`ImporterId`], [`ContentHash`] (128-bit FNV-1a content hash, *not*
//!   cryptographic), [`validate_asset_path`] / [`AssetPath`] (portable relative
//!   source paths) and [`CookError`] with [`PathViolation`] and
//!   [`ImportOutputViolation`] details.
//! - **Source database**: [`AssetDatabase`] stores [`SourceRecord`]s keyed by
//!   GUID with a unique path index, validated settings/labels, normalized
//!   sorted-unique dependencies, reverse dependency edges and deterministic
//!   topological ordering ([`AssetDatabase::topological_order`]). Records may
//!   be staged with dependencies that are not registered yet; unknown
//!   dependencies and cycles are reported by `topological_order` and
//!   `validate`.
//! - **Importers**: the [`Importer`] trait plus [`ImporterRegistry`] and
//!   [`validate_import_output`]. Importers receive an [`ImportInput`] and
//!   return an [`ImportOutput`] of labelled [`Artifact`]s. Output labels must
//!   be unique `[a-z0-9_.-]` tokens of 1..=64 bytes, with at most
//!   [`MAX_ARTIFACTS_PER_ASSET`] artifacts, at most [`MAX_ARTIFACT_BYTES`] per
//!   artifact and [`MAX_ARTIFACT_TOTAL_BYTES`] in total.
//! - **Content cache**: [`CookCache`] stores artifacts at
//!   `<root>/artifacts/<2 hex>/<32 hex>.bin`. Writes are atomic (uniquely named
//!   sibling temporary file, `create_new`, write, flush, sync, rename; cleanup
//!   on failure) and reads verify the content hash. [`CookCache::gc`] deletes
//!   only unreferenced files at exact artifact paths and ignores temporary or
//!   unrelated files.
//! - **Manifest and bundle**: [`CookManifest`] maps GUIDs to [`CookEntry`]
//!   records with a deterministic, strictly parsed text format
//!   ([`MANIFEST_HEADER`], limit [`MAX_MANIFEST_BYTES`]) and atomic
//!   [`CookManifest::save`] / size-limited [`CookManifest::load`].
//!   [`CookManifest::bundle`] extracts the transitive dependency closure of a
//!   set of roots into a deterministic [`CookBundle`] with deduplicated
//!   artifacts and its own strict text format ([`BUNDLE_HEADER`]).
//!   [`CookBundle::to_compressed_bytes`] / [`CookBundle::from_compressed_bytes`]
//!   wrap that text in a deterministic zero-dependency LZSS container
//!   (`TRITCBZ1`, documented in [`compress`]) with bounded decompression and
//!   strict bundle validation after decompression.
//! - **Pipeline**: [`cook`] / [`cook_with_options`] read sources under a root,
//!   compute content hashes, settings digests and dependency-propagating cache
//!   keys, reuse intact cached artifacts from a previous manifest, invoke
//!   importers for the rest and return a [`CookReport`]. Source files are
//!   limited to [`MAX_SOURCE_BYTES`] and must stay under the canonical root.
//! - **Change detection**: [`detect_changes`] (and
//!   [`detect_changes_with_registry`]) compare the database against a previous
//!   manifest and return a sorted [`ChangeSet`] with transitive `affected`
//!   propagation.
//!
//! # Determinism
//!
//! Every container is ordered deterministically (GUID, key, label or hash
//! ascending), all text formats are canonical and reject anything that is not
//! in canonical form, and no API depends on wall-clock time, randomness or
//! directory iteration order. Filesystem temporary names use the process id
//! and an atomic counter and never affect output content.
//!
//! # Limits
//!
//! | Item | Limit |
//! | --- | --- |
//! | Assets in a database / manifest | [`MAX_ASSETS`] |
//! | Settings per record | [`MAX_SETTINGS`], keys up to [`MAX_SETTINGS_KEY_BYTES`], values up to [`MAX_SETTING_VALUE_BYTES`] |
//! | Labels per record | [`MAX_LABELS`] |
//! | Dependencies per record | [`MAX_DEPENDENCIES`] |
//! | Artifacts per import | [`MAX_ARTIFACTS_PER_ASSET`] |
//! | Artifact size / total per import | [`MAX_ARTIFACT_BYTES`] / [`MAX_ARTIFACT_TOTAL_BYTES`] |
//! | Source file read | [`MAX_SOURCE_BYTES`] |
//! | Manifest / bundle text | [`MAX_MANIFEST_BYTES`] / [`MAX_BUNDLE_BYTES`] |
//! | Compressed bundle container | [`MAX_COMPRESSED_BUNDLE_BYTES`], declared uncompressed length at most [`MAX_BUNDLE_BYTES`] |
//!
//! # Concurrency and durability
//!
//! Handles are plain values; two threads may share a `CookCache` by reference.
//! Concurrent writers of the same artifact use distinct temporary names and an
//! atomic rename, so readers observe complete files. Verified reads detect
//! accidental corruption but the cache does not defend against a malicious
//! process swapping files concurrently. Files are synced before rename; parent
//! directories are not synced, so atomicity covers concurrent readers and
//! process crashes rather than every power-loss ordering. Manifests are never
//! written by the pipeline itself and a failed run leaves the caller's
//! previous manifest untouched.

mod atomic;
mod bundle;
mod cache;
mod change;
pub mod compress;
mod database;
mod error;
mod guid;
mod hash;
mod importer;
mod manifest;
mod path;
mod pipeline;
mod text;

pub use bundle::{BundleArtifact, CookBundle, BUNDLE_HEADER, MAX_BUNDLE_BYTES};
pub use cache::{CookCache, GcReport};
pub use change::{detect_changes, detect_changes_with_registry, ChangeSet};
pub use compress::{
    compress_bundle_bytes, decompress_bundle_bytes, COMPRESSED_BUNDLE_HEADER_BYTES,
    COMPRESSED_BUNDLE_MAGIC, COMPRESSED_BUNDLE_VERSION, MAX_COMPRESSED_BUNDLE_BYTES,
};
pub use database::{
    AssetDatabase, SourceRecord, MAX_ASSETS, MAX_DEPENDENCIES, MAX_LABELS, MAX_SETTINGS,
    MAX_SETTINGS_KEY_BYTES, MAX_SETTING_VALUE_BYTES,
};
pub use error::{CookError, ImportOutputViolation, PathViolation};
pub use guid::{AssetGuid, ImporterId, MAX_IMPORTER_ID_BYTES};
pub use hash::ContentHash;
pub use importer::{
    validate_import_output, Artifact, ImportInput, ImportOutput, Importer, ImporterRegistry,
    MAX_ARTIFACTS_PER_ASSET, MAX_ARTIFACT_BYTES, MAX_ARTIFACT_TOTAL_BYTES,
};
pub use manifest::{CookEntry, CookManifest, CookedArtifact, MANIFEST_HEADER, MAX_MANIFEST_BYTES};
pub use path::{validate_asset_path, AssetPath, MAX_ASSET_PATH_BYTES};
pub use pipeline::{cook, cook_with_options, CookOptions, CookReport, MAX_SOURCE_BYTES};
