//! Dependency-closed bundle writing and cache verification.
//!
//! - [`write_bundle_file`] builds the transitive bundle of a set of root GUIDs
//!   from a manifest and writes it atomically.
//! - [`write_bundle`] writes an already built bundle atomically.
//! - [`verify_bundle`] checks that every bundle blob is present in a cache with
//!   a matching hash and length, returning the verified total byte count.
//! - [`verify_manifest_cache`] checks every artifact of every manifest entry
//!   against a cache, returning the number of verified artifacts.
//!
//! Atomic writes use a unique sibling temporary file that is written, synced
//! and renamed over the destination; on failure the temporary file is removed
//! and an existing destination (file or directory) is left untouched.

use std::path::Path;

use trit_cook::{AssetGuid, CookBundle, CookCache, CookError, CookManifest};

use crate::fsutil::atomic_write;
use crate::runtime_library::{verify_manifest, AssetLibraryError};

/// Verifies a built bundle against `cache`.
///
/// Every distinct blob listed by the bundle must be readable from the cache
/// and match its declared hash and length. Returns the total verified byte
/// count (equal to [`CookBundle::total_bytes`] on success).
pub fn verify_bundle(bundle: &CookBundle, cache: &CookCache) -> Result<u64, AssetLibraryError> {
    let mut total: u64 = 0;
    for blob in bundle.artifacts() {
        let bytes = match cache.get(&blob.hash) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Err(AssetLibraryError::MissingBlob { hash: blob.hash }),
            Err(CookError::CorruptArtifact { .. }) => {
                return Err(AssetLibraryError::CorruptBlob { hash: blob.hash })
            }
            Err(error) => return Err(AssetLibraryError::Cook(error)),
        };
        let actual = bytes.len() as u64;
        if actual != blob.bytes {
            return Err(AssetLibraryError::BlobSizeMismatch {
                hash: blob.hash,
                expected: blob.bytes,
                actual,
            });
        }
        total = total.checked_add(actual).ok_or_else(|| {
            AssetLibraryError::Cook(CookError::InvalidBundle {
                line: 0,
                message: "bundle total byte count overflows".to_string(),
            })
        })?;
    }
    Ok(total)
}

/// Verifies every artifact declared by every entry of `manifest` against
/// `cache`.
///
/// Returns the number of verified artifact occurrences (an artifact referenced
/// by several entries is verified and counted once per entry). Artifact
/// contents are checked for hash and declared length; `asset_id` artifacts are
/// not interpreted here.
pub fn verify_manifest_cache(
    manifest: &CookManifest,
    cache: &CookCache,
) -> Result<usize, AssetLibraryError> {
    let verified = verify_manifest(cache, manifest, false)?;
    Ok(verified.artifacts_verified)
}

/// Atomically writes an already built bundle as canonical bundle text.
///
/// Parent directories of `out_path` are created when needed. On failure the
/// temporary file is removed and an existing file or directory at `out_path`
/// is left untouched.
pub fn write_bundle(bundle: &CookBundle, out_path: &Path) -> Result<(), AssetLibraryError> {
    let text = bundle.try_to_text().map_err(AssetLibraryError::Cook)?;
    atomic_write(out_path, text.as_bytes(), "write cook bundle")?;
    Ok(())
}

/// Builds the dependency-closed bundle for `roots` and writes it atomically.
///
/// The bundle is built with [`CookManifest::bundle`] (unknown roots report
/// [`CookError::UnknownRoot`], missing transitive dependencies report
/// [`CookError::UnknownDependency`], both wrapped in
/// [`AssetLibraryError::Cook`]), rendered with [`CookBundle::try_to_text`] and
/// written through a unique sibling temporary file that is flushed, synced and
/// renamed over `out_path`. On any failure the temporary file is removed and
/// an existing destination is left untouched. Returns the written bundle.
pub fn write_bundle_file(
    manifest: &CookManifest,
    roots: &[AssetGuid],
    out_path: &Path,
) -> Result<CookBundle, AssetLibraryError> {
    let bundle = manifest.bundle(roots).map_err(AssetLibraryError::Cook)?;
    write_bundle(&bundle, out_path)?;
    Ok(bundle)
}
