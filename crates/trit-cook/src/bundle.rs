//! Dependency-closed cook bundles and their deterministic text format.
//!
//! # Text format
//!
//! ```text
//! trit-cook-bundle 1
//! asset <guid> <source_hash> <importer> <importer_version> <settings_digest> <cache_key>
//! dep <asset_guid> <dependency_guid>
//! artifact <asset_guid> <label> <hash> <bytes>
//! blob <hash> <bytes>
//! total <bytes>
//! end
//! ```
//!
//! Entry lines use the same canonical ordering and field rules as the manifest.
//! `blob` lines list every distinct artifact content hash once, in strictly
//! ascending hash order, and must match the artifacts declared by the entries
//! exactly (same set of hashes, same sizes). `total` is the sum of the sizes of
//! all distinct blobs. A single `end` line terminates the text and nothing may
//! follow it.
//!
//! # Compressed form
//!
//! [`CookBundle::to_compressed_bytes`] renders the canonical text (after the
//! [`MAX_BUNDLE_BYTES`] check) and wraps it in the deterministic `TRITCBZ1`
//! LZSS container documented in [`crate::compress`].
//! [`CookBundle::from_compressed_bytes`] validates and decompresses that
//! container with the same size limits and then runs the strict
//! [`CookBundle::from_text`] parser on the result, so a bundle produced by
//! either path is identical. Signing is deliberately not part of this format.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::error::CookError;
use crate::guid::AssetGuid;
use crate::hash::ContentHash;
use crate::importer::MAX_ARTIFACT_BYTES;
use crate::manifest::{
    is_entry_keyword, parse_hash_token, split_first_word, write_entry, CookEntry, EntryCollector,
};
use crate::text::{fixed_tokens, parse_u64_canonical, strict_lines};

/// Header line of a bundle text, including the format version.
pub const BUNDLE_HEADER: &str = "trit-cook-bundle 1";

/// Maximum accepted size in bytes of a bundle text.
pub const MAX_BUNDLE_BYTES: usize = 16 * 1024 * 1024;

/// One distinct artifact content blob referenced by a [`CookBundle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleArtifact {
    /// Content hash of the blob.
    pub hash: ContentHash,
    /// Length of the blob in bytes.
    pub bytes: u64,
}

/// A closed, deterministic subset of a manifest: the roots plus all transitive
/// dependencies, together with the deduplicated artifact blobs they need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookBundle {
    entries: Vec<CookEntry>,
    artifacts: Vec<BundleArtifact>,
    total_bytes: u64,
}

impl CookBundle {
    /// Returns the included entries in ascending GUID order.
    pub fn entries(&self) -> &[CookEntry] {
        &self.entries
    }

    /// Returns the distinct artifact blobs in ascending hash order.
    pub fn artifacts(&self) -> &[BundleArtifact] {
        &self.artifacts
    }

    /// Returns the number of included entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns whether the bundle has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the total size in bytes of all distinct artifacts.
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Renders the deterministic canonical text without a size check.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(BUNDLE_HEADER);
        out.push('\n');
        for entry in &self.entries {
            write_entry(&mut out, entry);
        }
        for artifact in &self.artifacts {
            let _ = writeln!(out, "blob {} {}", artifact.hash.to_hex(), artifact.bytes);
        }
        let _ = writeln!(out, "total {}", self.total_bytes);
        out.push_str("end\n");
        out
    }

    /// Renders the canonical text after checking [`MAX_BUNDLE_BYTES`].
    pub fn try_to_text(&self) -> Result<String, CookError> {
        let text = self.to_text();
        if text.len() > MAX_BUNDLE_BYTES {
            return Err(CookError::BundleTooLarge {
                limit: MAX_BUNDLE_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a bundle from strict canonical text.
    ///
    /// On any error no partially parsed bundle is returned.
    pub fn from_text(text: &str) -> Result<Self, CookError> {
        if text.len() > MAX_BUNDLE_BYTES {
            return Err(CookError::BundleTooLarge {
                limit: MAX_BUNDLE_BYTES,
            });
        }
        let invalid = |line: usize, message: String| CookError::InvalidBundle { line, message };
        let lines = strict_lines(text).map_err(|error| invalid(error.line, error.message))?;
        if lines[0] != BUNDLE_HEADER {
            return Err(invalid(1, format!("expected header {BUNDLE_HEADER:?}")));
        }
        let mut collector = EntryCollector::new();
        let mut blobs: BTreeMap<ContentHash, u64> = BTreeMap::new();
        let mut last_blob: Option<ContentHash> = None;
        let mut total: Option<u64> = None;
        let mut ended = false;
        for (index, line) in lines.iter().enumerate().skip(1) {
            let line_no = index + 1;
            let (keyword, _) = split_first_word(line);
            if is_entry_keyword(keyword) {
                if last_blob.is_some() {
                    return Err(invalid(
                        line_no,
                        "entry lines must precede blob lines".to_string(),
                    ));
                }
                if total.is_some() {
                    return Err(invalid(
                        line_no,
                        "entry lines must precede the total line".to_string(),
                    ));
                }
                collector
                    .feed(line_no, line)
                    .map_err(|(line, message)| invalid(line, message))?;
                continue;
            }
            match keyword {
                "blob" => {
                    if total.is_some() {
                        return Err(invalid(
                            line_no,
                            "blob lines must precede the total line".to_string(),
                        ));
                    }
                    let Some([_, hash_token, bytes_token]) = fixed_tokens::<3>(line) else {
                        return Err(invalid(
                            line_no,
                            "expected: blob <hash> <bytes>".to_string(),
                        ));
                    };
                    let hash = parse_hash_token(hash_token)
                        .map_err(|message| invalid(line_no, message))?;
                    if let Some(last) = last_blob {
                        if hash <= last {
                            return Err(invalid(
                                line_no,
                                "blob entries must be unique and in ascending hash order"
                                    .to_string(),
                            ));
                        }
                    }
                    let bytes = parse_u64_canonical(bytes_token).ok_or_else(|| {
                        invalid(line_no, format!("invalid blob byte count {bytes_token:?}"))
                    })?;
                    if bytes > MAX_ARTIFACT_BYTES as u64 {
                        return Err(invalid(
                            line_no,
                            format!("blob size {bytes} exceeds {MAX_ARTIFACT_BYTES} bytes"),
                        ));
                    }
                    last_blob = Some(hash);
                    blobs.insert(hash, bytes);
                }
                "total" => {
                    if total.is_some() {
                        return Err(invalid(line_no, "duplicate total line".to_string()));
                    }
                    let Some([_, bytes_token]) = fixed_tokens::<2>(line) else {
                        return Err(invalid(line_no, "expected: total <bytes>".to_string()));
                    };
                    let value = parse_u64_canonical(bytes_token).ok_or_else(|| {
                        invalid(line_no, format!("invalid total byte count {bytes_token:?}"))
                    })?;
                    total = Some(value);
                }
                "end" => {
                    if *line != "end" {
                        return Err(invalid(line_no, "expected: end".to_string()));
                    }
                    if total.is_none() {
                        return Err(invalid(
                            line_no,
                            "missing total line before 'end'".to_string(),
                        ));
                    }
                    if index + 1 != lines.len() {
                        return Err(invalid(
                            line_no + 1,
                            "trailing content after 'end'".to_string(),
                        ));
                    }
                    ended = true;
                    break;
                }
                other => {
                    return Err(invalid(line_no, format!("unknown field {other:?}")));
                }
            }
        }
        if !ended {
            return Err(invalid(lines.len(), "missing 'end' line".to_string()));
        }
        let Some(total) = total else {
            return Err(invalid(lines.len(), "missing total line".to_string()));
        };
        let entries_map = collector
            .finish()
            .map_err(|(line, message)| invalid(line, message))?;
        let mut expected: BTreeMap<ContentHash, u64> = BTreeMap::new();
        for entry in entries_map.values() {
            for artifact in &entry.artifacts {
                match expected.get(&artifact.hash) {
                    Some(&existing) if existing != artifact.bytes => {
                        return Err(invalid(
                            0,
                            format!(
                                "artifact {} is declared with conflicting sizes ({existing} and {})",
                                artifact.hash, artifact.bytes
                            ),
                        ));
                    }
                    Some(_) => {}
                    None => {
                        expected.insert(artifact.hash, artifact.bytes);
                    }
                }
            }
        }
        for (hash, bytes) in &expected {
            match blobs.get(hash) {
                None => {
                    return Err(invalid(
                        0,
                        format!("missing blob entry for artifact {hash}"),
                    ));
                }
                Some(existing) if existing != bytes => {
                    return Err(invalid(
                        0,
                        format!("blob {hash} size {existing} does not match artifact size {bytes}"),
                    ));
                }
                Some(_) => {}
            }
        }
        if let Some((hash, _)) = blobs.iter().find(|(hash, _)| !expected.contains_key(hash)) {
            return Err(invalid(
                0,
                format!("blob {hash} is not referenced by any artifact"),
            ));
        }
        let mut computed_total: u64 = 0;
        for bytes in blobs.values() {
            computed_total = computed_total
                .checked_add(*bytes)
                .ok_or_else(|| invalid(0, "bundle total byte count overflows".to_string()))?;
        }
        if computed_total != total {
            return Err(invalid(
                0,
                format!("total {total} does not match blob table total {computed_total}"),
            ));
        }
        let entries: Vec<CookEntry> = entries_map.into_values().collect();
        let artifacts: Vec<BundleArtifact> = blobs
            .into_iter()
            .map(|(hash, bytes)| BundleArtifact { hash, bytes })
            .collect();
        Ok(Self {
            entries,
            artifacts,
            total_bytes: total,
        })
    }

    /// Renders the bundle into the deterministic `TRITCBZ1` compressed
    /// container.
    ///
    /// The canonical text is rendered with [`CookBundle::try_to_text`] first,
    /// so [`MAX_BUNDLE_BYTES`] applies to the uncompressed text, and the text
    /// is then compressed with the LZSS codec documented in [`crate::compress`].
    /// The result depends only on the bundle content and is accepted by
    /// [`CookBundle::from_compressed_bytes`], which returns an equal bundle.
    ///
    /// # Errors
    ///
    /// Returns [`CookError::BundleTooLarge`] when the canonical text exceeds
    /// [`MAX_BUNDLE_BYTES`] or the encoded container would exceed
    /// [`crate::MAX_COMPRESSED_BUNDLE_BYTES`].
    pub fn to_compressed_bytes(&self) -> Result<Vec<u8>, CookError> {
        let text = self.try_to_text()?;
        crate::compress::compress_bundle_bytes(text.as_bytes())
    }

    /// Parses a bundle from a `TRITCBZ1` compressed container.
    ///
    /// The container is size-checked and decompressed (see
    /// [`crate::compress`]), the result must be valid UTF-8 and is then parsed
    /// with the same strict canonical rules as [`CookBundle::from_text`].
    /// Compressed input is limited by [`crate::MAX_COMPRESSED_BUNDLE_BYTES`]
    /// and the decompressed text by [`MAX_BUNDLE_BYTES`]; a payload can never
    /// expand past the declared uncompressed length.
    ///
    /// # Errors
    ///
    /// - [`CookError::BundleTooLarge`] for containers or declared uncompressed
    ///   lengths over their limits.
    /// - [`CookError::InvalidBundle`] (`line == 0`) for malformed containers,
    ///   non-UTF-8 decompressed bytes, or (with the offending line) for bundle
    ///   text that violates the canonical bundle format.
    pub fn from_compressed_bytes(bytes: &[u8]) -> Result<Self, CookError> {
        let raw = crate::compress::decompress_bundle_bytes(bytes)?;
        let text = String::from_utf8(raw).map_err(|_| CookError::InvalidBundle {
            line: 0,
            message: "decompressed bundle text is not valid UTF-8".to_string(),
        })?;
        Self::from_text(&text)
    }
}

impl crate::manifest::CookManifest {
    /// Builds the dependency-closed bundle for `roots`.
    ///
    /// The result is deterministic and depends only on the manifest and the
    /// set of roots: root order and duplicates do not matter. Each root must
    /// have an entry ([`CookError::UnknownRoot`]); every transitive dependency
    /// must have an entry ([`CookError::UnknownDependency`]). Artifacts are
    /// deduplicated by content hash; a hash declared with conflicting sizes by
    /// different entries is reported as [`CookError::InvalidManifest`].
    pub fn bundle(&self, roots: &[AssetGuid]) -> Result<CookBundle, CookError> {
        let mut stack: Vec<AssetGuid> = Vec::new();
        for &root in roots {
            if !self.contains_key(root) {
                return Err(CookError::UnknownRoot { guid: root });
            }
            stack.push(root);
        }
        let mut selected: BTreeSet<AssetGuid> = BTreeSet::new();
        while let Some(guid) = stack.pop() {
            if !selected.insert(guid) {
                continue;
            }
            let Some(entry) = self.get(guid) else {
                continue;
            };
            for &dependency in &entry.dependencies {
                if !self.contains_key(dependency) {
                    return Err(CookError::UnknownDependency {
                        asset: guid,
                        dependency,
                    });
                }
                if !selected.contains(&dependency) {
                    stack.push(dependency);
                }
            }
        }
        let mut artifact_sizes: BTreeMap<ContentHash, u64> = BTreeMap::new();
        let mut entries: Vec<CookEntry> = Vec::with_capacity(selected.len());
        for guid in &selected {
            let Some(entry) = self.get(*guid) else {
                continue;
            };
            for artifact in &entry.artifacts {
                match artifact_sizes.get(&artifact.hash) {
                    Some(&existing) if existing != artifact.bytes => {
                        return Err(CookError::InvalidManifest {
                            line: 0,
                            message: format!(
                                "artifact {} is declared with conflicting sizes ({existing} and {})",
                                artifact.hash, artifact.bytes
                            ),
                        });
                    }
                    Some(_) => {}
                    None => {
                        artifact_sizes.insert(artifact.hash, artifact.bytes);
                    }
                }
            }
            entries.push(entry.clone());
        }
        let mut total_bytes: u64 = 0;
        for bytes in artifact_sizes.values() {
            total_bytes =
                total_bytes
                    .checked_add(*bytes)
                    .ok_or_else(|| CookError::InvalidManifest {
                        line: 0,
                        message: "bundle total byte count overflows".to_string(),
                    })?;
        }
        let artifacts: Vec<BundleArtifact> = artifact_sizes
            .into_iter()
            .map(|(hash, bytes)| BundleArtifact { hash, bytes })
            .collect();
        Ok(CookBundle {
            entries,
            artifacts,
            total_bytes,
        })
    }
}
