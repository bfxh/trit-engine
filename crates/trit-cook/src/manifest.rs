//! Cook manifest: deterministic entries, strict canonical text and atomic files.
//!
//! # Text format
//!
//! ```text
//! trit-cook-manifest 1
//! asset <guid> <source_hash> <importer> <importer_version> <settings_digest> <cache_key>
//! dep <asset_guid> <dependency_guid>
//! artifact <asset_guid> <label> <hash> <bytes>
//! end
//! ```
//!
//! The text is LF-only, ends with a single final newline, and contains no empty
//! lines. GUIDs and hashes are always 32 lowercase hex digits. Entries appear
//! in ascending GUID order; within an entry, `dep` lines come first in strictly
//! ascending GUID order and `artifact` lines follow in strictly ascending label
//! order. The file ends with a single `end` line. Parsing is strict: anything
//! that is not in this exact canonical form (unknown fields, wrong versions,
//! duplicate or out-of-order entries, non-canonical numbers, trailing content,
//! limit violations) is rejected with [`CookError::InvalidManifest`].

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::atomic::{atomic_write, read_limited, LimitedRead};
use crate::database::{MAX_ASSETS, MAX_DEPENDENCIES};
use crate::error::CookError;
use crate::guid::{is_valid_token, AssetGuid, ImporterId};
use crate::hash::ContentHash;
use crate::importer::{MAX_ARTIFACTS_PER_ASSET, MAX_ARTIFACT_BYTES, MAX_ARTIFACT_TOTAL_BYTES};
use crate::text::{fixed_tokens, parse_u32_canonical, parse_u64_canonical, strict_lines};

/// Header line of a manifest text, including the format version.
pub const MANIFEST_HEADER: &str = "trit-cook-manifest 1";

/// Maximum accepted size in bytes of a manifest text or file.
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;

/// One artifact recorded in a [`CookEntry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookedArtifact {
    /// Artifact label, 1..=64 bytes of `[a-z0-9_.-]`.
    pub label: String,
    /// Content hash of the artifact bytes.
    pub hash: ContentHash,
    /// Length of the artifact bytes.
    pub bytes: u64,
}

/// One cooked asset recorded in a [`CookManifest`].
///
/// Dependencies are sorted ascending and unique; artifacts are sorted ascending
/// by label and labels are unique. [`CookManifest::insert`] enforces this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookEntry {
    /// Asset GUID; also the manifest key.
    pub guid: AssetGuid,
    /// Content hash of the asset's source bytes.
    pub source_hash: ContentHash,
    /// Importer that produced the artifacts.
    pub importer: ImporterId,
    /// Version reported by the importer when the asset was cooked.
    pub importer_version: u32,
    /// Digest of the asset's settings map.
    pub settings_digest: ContentHash,
    /// Cache key covering importer, version, path, settings, source and
    /// transitive dependency cache keys.
    pub cache_key: ContentHash,
    /// Direct dependencies, sorted ascending and unique.
    pub dependencies: Vec<AssetGuid>,
    /// Artifacts, sorted ascending by label.
    pub artifacts: Vec<CookedArtifact>,
}

impl CookEntry {
    /// Validates the canonical ordering and limits of this entry.
    ///
    /// Errors are reported as [`CookError::InvalidManifest`] with `line == 0`.
    pub fn validate(&self) -> Result<(), CookError> {
        validate_entry(self)
    }
}

pub(crate) fn validate_entry(entry: &CookEntry) -> Result<(), CookError> {
    let invalid = |message: String| CookError::InvalidManifest { line: 0, message };
    if entry.dependencies.len() > MAX_DEPENDENCIES {
        return Err(invalid(format!(
            "entry {} has {} dependencies (limit {MAX_DEPENDENCIES})",
            entry.guid,
            entry.dependencies.len()
        )));
    }
    for pair in entry.dependencies.windows(2) {
        if pair[0] >= pair[1] {
            return Err(invalid(format!(
                "entry {} dependencies must be sorted ascending and unique",
                entry.guid
            )));
        }
    }
    if entry.artifacts.len() > MAX_ARTIFACTS_PER_ASSET {
        return Err(invalid(format!(
            "entry {} has {} artifacts (limit {MAX_ARTIFACTS_PER_ASSET})",
            entry.guid,
            entry.artifacts.len()
        )));
    }
    let mut total: u64 = 0;
    let mut previous: Option<&str> = None;
    for artifact in &entry.artifacts {
        if !is_valid_token(&artifact.label) {
            return Err(invalid(format!(
                "entry {} has invalid artifact label {:?}",
                entry.guid, artifact.label
            )));
        }
        if let Some(last) = previous {
            if artifact.label.as_str() <= last {
                return Err(invalid(format!(
                    "entry {} artifact labels must be sorted ascending and unique (at {:?})",
                    entry.guid, artifact.label
                )));
            }
        }
        if artifact.bytes > MAX_ARTIFACT_BYTES as u64 {
            return Err(invalid(format!(
                "entry {} artifact {:?} is {} bytes (limit {MAX_ARTIFACT_BYTES})",
                entry.guid, artifact.label, artifact.bytes
            )));
        }
        total = total.checked_add(artifact.bytes).ok_or_else(|| {
            invalid(format!(
                "entry {} artifact byte total overflows",
                entry.guid
            ))
        })?;
        if total > MAX_ARTIFACT_TOTAL_BYTES {
            return Err(invalid(format!(
                "entry {} artifacts total {total} bytes (limit {MAX_ARTIFACT_TOTAL_BYTES})",
                entry.guid
            )));
        }
        previous = Some(artifact.label.as_str());
    }
    Ok(())
}

/// A deterministic map from asset GUID to [`CookEntry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookManifest {
    entries: BTreeMap<AssetGuid, CookEntry>,
}

impl CookManifest {
    /// Creates an empty manifest.
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// Creates an empty manifest (alias for [`CookManifest::new`]).
    pub fn empty() -> Self {
        Self::new()
    }

    /// Returns the entries in ascending GUID order.
    pub fn entries(&self) -> impl Iterator<Item = &CookEntry> + '_ {
        self.entries.values()
    }

    /// Returns the entry for `guid`.
    pub fn get(&self, guid: AssetGuid) -> Option<&CookEntry> {
        self.entries.get(&guid)
    }

    /// Returns whether an entry exists for `guid`.
    pub fn contains_key(&self, guid: AssetGuid) -> bool {
        self.entries.contains_key(&guid)
    }

    /// Returns the number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns whether the manifest is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Validates and inserts an entry keyed by its GUID.
    ///
    /// The entry must be canonical (sorted unique dependencies, sorted unique
    /// artifact labels, within limits). Returns the previous entry for the same
    /// GUID, if any.
    pub fn insert(&mut self, entry: CookEntry) -> Result<Option<CookEntry>, CookError> {
        validate_entry(&entry)?;
        Ok(self.entries.insert(entry.guid, entry))
    }

    /// Removes and returns the entry for `guid`.
    pub fn remove(&mut self, guid: AssetGuid) -> Option<CookEntry> {
        self.entries.remove(&guid)
    }

    /// Renders the deterministic canonical text without a size check.
    ///
    /// Prefer [`CookManifest::try_to_text`] when the manifest may be large.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(MANIFEST_HEADER);
        out.push('\n');
        for entry in self.entries.values() {
            write_entry(&mut out, entry);
        }
        out.push_str("end\n");
        out
    }

    /// Renders the canonical text after checking [`MAX_MANIFEST_BYTES`].
    pub fn try_to_text(&self) -> Result<String, CookError> {
        let text = self.to_text();
        if text.len() > MAX_MANIFEST_BYTES {
            return Err(CookError::ManifestTooLarge {
                limit: MAX_MANIFEST_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a manifest from strict canonical text.
    ///
    /// On any error no partially parsed manifest is returned.
    pub fn from_text(text: &str) -> Result<Self, CookError> {
        if text.len() > MAX_MANIFEST_BYTES {
            return Err(CookError::ManifestTooLarge {
                limit: MAX_MANIFEST_BYTES,
            });
        }
        let invalid = |line: usize, message: String| CookError::InvalidManifest { line, message };
        let lines = strict_lines(text).map_err(|error| invalid(error.line, error.message))?;
        if lines[0] != MANIFEST_HEADER {
            return Err(invalid(1, format!("expected header {MANIFEST_HEADER:?}")));
        }
        let mut collector = EntryCollector::new();
        let mut ended = false;
        for (index, line) in lines.iter().enumerate().skip(1) {
            let line_no = index + 1;
            let (keyword, _) = split_first_word(line);
            if is_entry_keyword(keyword) {
                collector
                    .feed(line_no, line)
                    .map_err(|(line, message)| invalid(line, message))?;
                continue;
            }
            match keyword {
                "end" => {
                    if *line != "end" {
                        return Err(invalid(line_no, "expected: end".to_string()));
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
        let entries = collector
            .finish()
            .map_err(|(line, message)| invalid(line, message))?;
        Ok(Self { entries })
    }

    /// Saves the manifest atomically to `path`.
    ///
    /// The text is limited by [`MAX_MANIFEST_BYTES`] and written through a
    /// unique sibling temporary file that is flushed, synced and renamed over
    /// the destination; on failure the temporary file is removed and an
    /// existing destination file is left untouched.
    pub fn save(&self, path: &Path) -> Result<(), CookError> {
        let text = self.try_to_text()?;
        atomic_write(path, text.as_bytes(), "save cook manifest")
    }

    /// Loads a manifest from `path`.
    ///
    /// The file metadata is checked against [`MAX_MANIFEST_BYTES`] before any
    /// content is read, and the read itself is size-limited as well.
    pub fn load(path: &Path) -> Result<Self, CookError> {
        let action = "load cook manifest";
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(CookError::Io {
                    action,
                    path: path.to_path_buf(),
                    message: error.to_string(),
                });
            }
            Err(error) => return Err(CookError::io(action, path, &error)),
        };
        if !metadata.is_file() {
            return Err(CookError::Io {
                action,
                path: path.to_path_buf(),
                message: "not a regular file".to_string(),
            });
        }
        if metadata.len() > MAX_MANIFEST_BYTES as u64 {
            return Err(CookError::ManifestTooLarge {
                limit: MAX_MANIFEST_BYTES,
            });
        }
        match read_limited(path, MAX_MANIFEST_BYTES, action)? {
            LimitedRead::Found(bytes) => {
                let text = String::from_utf8(bytes).map_err(|_| CookError::InvalidManifest {
                    line: 0,
                    message: "manifest is not valid UTF-8".to_string(),
                })?;
                Self::from_text(&text)
            }
            LimitedRead::Missing => Err(CookError::Io {
                action,
                path: path.to_path_buf(),
                message: "file does not exist".to_string(),
            }),
            LimitedRead::TooLarge => Err(CookError::ManifestTooLarge {
                limit: MAX_MANIFEST_BYTES,
            }),
        }
    }
}

impl Default for CookManifest {
    fn default() -> Self {
        Self::new()
    }
}

/// Splits `line` at its first ASCII space.
pub(crate) fn split_first_word(line: &str) -> (&str, &str) {
    match line.split_once(' ') {
        Some((first, rest)) => (first, rest),
        None => (line, ""),
    }
}

/// Returns whether `keyword` introduces an entry-related manifest line.
pub(crate) fn is_entry_keyword(keyword: &str) -> bool {
    matches!(keyword, "asset" | "dep" | "artifact")
}

/// Parses a canonical 32 lowercase hex asset GUID.
pub(crate) fn parse_guid_token(token: &str) -> Result<AssetGuid, String> {
    let guid = AssetGuid::from_hex(token).map_err(|_| format!("invalid asset GUID {token:?}"))?;
    if guid.to_hex() != token {
        return Err(format!(
            "asset GUID {token:?} is not in canonical 32 lowercase hex form"
        ));
    }
    Ok(guid)
}

/// Parses a canonical 32 lowercase hex content hash.
pub(crate) fn parse_hash_token(token: &str) -> Result<ContentHash, String> {
    let hash =
        ContentHash::from_hex(token).map_err(|_| format!("invalid content hash {token:?}"))?;
    if hash.to_hex() != token {
        return Err(format!(
            "content hash {token:?} is not in canonical 32 lowercase hex form"
        ));
    }
    Ok(hash)
}

/// Writes the canonical lines for one entry (`asset`, `dep`, `artifact`).
pub(crate) fn write_entry(out: &mut String, entry: &CookEntry) {
    let _ = writeln!(
        out,
        "asset {} {} {} {} {} {}",
        entry.guid.to_hex(),
        entry.source_hash.to_hex(),
        entry.importer,
        entry.importer_version,
        entry.settings_digest.to_hex(),
        entry.cache_key.to_hex()
    );
    for dependency in &entry.dependencies {
        let _ = writeln!(out, "dep {} {}", entry.guid.to_hex(), dependency.to_hex());
    }
    for artifact in &entry.artifacts {
        let _ = writeln!(
            out,
            "artifact {} {} {} {}",
            entry.guid.to_hex(),
            artifact.label,
            artifact.hash.to_hex(),
            artifact.bytes
        );
    }
}

/// A parse failure tied to a 1-based line number.
pub(crate) type ParseError = (usize, String);

struct PendingEntry {
    guid: AssetGuid,
    source_hash: ContentHash,
    importer: ImporterId,
    importer_version: u32,
    settings_digest: ContentHash,
    cache_key: ContentHash,
    dependencies: Vec<AssetGuid>,
    artifacts: Vec<CookedArtifact>,
    last_dep: Option<AssetGuid>,
    last_label: Option<String>,
    seen_artifact: bool,
    artifact_bytes: u64,
}

/// Incrementally parses canonical entry lines shared by manifests and bundles.
pub(crate) struct EntryCollector {
    entries: BTreeMap<AssetGuid, CookEntry>,
    pending: Option<PendingEntry>,
    last_guid: Option<AssetGuid>,
}

impl EntryCollector {
    pub(crate) fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            pending: None,
            last_guid: None,
        }
    }

    /// Consumes one `asset`, `dep` or `artifact` line.
    pub(crate) fn feed(&mut self, line_no: usize, line: &str) -> Result<(), ParseError> {
        let (keyword, _) = split_first_word(line);
        match keyword {
            "asset" => self.asset_line(line_no, line),
            "dep" => self.dep_line(line_no, line),
            "artifact" => self.artifact_line(line_no, line),
            other => Err((line_no, format!("unknown field {other:?}"))),
        }
    }

    /// Finishes any pending entry and returns all parsed entries.
    pub(crate) fn finish(mut self) -> Result<BTreeMap<AssetGuid, CookEntry>, ParseError> {
        self.finish_pending();
        Ok(self.entries)
    }

    fn finish_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            let entry = CookEntry {
                guid: pending.guid,
                source_hash: pending.source_hash,
                importer: pending.importer,
                importer_version: pending.importer_version,
                settings_digest: pending.settings_digest,
                cache_key: pending.cache_key,
                dependencies: pending.dependencies,
                artifacts: pending.artifacts,
            };
            self.entries.insert(entry.guid, entry);
        }
    }

    fn asset_line(&mut self, line_no: usize, line: &str) -> Result<(), ParseError> {
        let Some(
            [_, guid_token, source_token, importer_token, version_token, settings_token, key_token],
        ) = fixed_tokens::<7>(line)
        else {
            return Err((
                line_no,
                "expected: asset <guid> <source_hash> <importer> <importer_version> <settings_digest> <cache_key>".to_string(),
            ));
        };
        let guid = parse_guid_token(guid_token).map_err(|message| (line_no, message))?;
        if let Some(last) = self.last_guid {
            if guid == last {
                return Err((line_no, format!("duplicate asset entry {guid}")));
            }
            if guid < last {
                return Err((
                    line_no,
                    "asset entries must be in ascending GUID order".to_string(),
                ));
            }
        }
        let source_hash = parse_hash_token(source_token).map_err(|message| (line_no, message))?;
        let importer =
            ImporterId::new(importer_token).map_err(|error| (line_no, error.to_string()))?;
        let importer_version = parse_u32_canonical(version_token).ok_or_else(|| {
            (
                line_no,
                format!("invalid importer version {version_token:?}"),
            )
        })?;
        let settings_digest =
            parse_hash_token(settings_token).map_err(|message| (line_no, message))?;
        let cache_key = parse_hash_token(key_token).map_err(|message| (line_no, message))?;
        self.finish_pending();
        if self.entries.len() >= MAX_ASSETS {
            return Err((line_no, format!("too many entries (limit {MAX_ASSETS})")));
        }
        self.last_guid = Some(guid);
        self.pending = Some(PendingEntry {
            guid,
            source_hash,
            importer,
            importer_version,
            settings_digest,
            cache_key,
            dependencies: Vec::new(),
            artifacts: Vec::new(),
            last_dep: None,
            last_label: None,
            seen_artifact: false,
            artifact_bytes: 0,
        });
        Ok(())
    }

    fn dep_line(&mut self, line_no: usize, line: &str) -> Result<(), ParseError> {
        let Some([_, asset_token, dep_token]) = fixed_tokens::<3>(line) else {
            return Err((
                line_no,
                "expected: dep <asset_guid> <dependency_guid>".to_string(),
            ));
        };
        let Some(pending) = self.pending.as_mut() else {
            return Err((
                line_no,
                "dependency line must follow an asset line".to_string(),
            ));
        };
        if pending.seen_artifact {
            return Err((line_no, "dependencies must precede artifacts".to_string()));
        }
        let asset_guid = parse_guid_token(asset_token).map_err(|message| (line_no, message))?;
        if asset_guid != pending.guid {
            return Err((
                line_no,
                "dependency line does not belong to the current asset".to_string(),
            ));
        }
        let dependency = parse_guid_token(dep_token).map_err(|message| (line_no, message))?;
        if let Some(last) = pending.last_dep {
            if dependency <= last {
                return Err((
                    line_no,
                    "dependencies must be unique and in ascending GUID order".to_string(),
                ));
            }
        }
        if pending.dependencies.len() >= MAX_DEPENDENCIES {
            return Err((
                line_no,
                format!("too many dependencies (limit {MAX_DEPENDENCIES})"),
            ));
        }
        pending.last_dep = Some(dependency);
        pending.dependencies.push(dependency);
        Ok(())
    }

    fn artifact_line(&mut self, line_no: usize, line: &str) -> Result<(), ParseError> {
        let Some([_, asset_token, label, hash_token, bytes_token]) = fixed_tokens::<5>(line) else {
            return Err((
                line_no,
                "expected: artifact <asset_guid> <label> <hash> <bytes>".to_string(),
            ));
        };
        let Some(pending) = self.pending.as_mut() else {
            return Err((
                line_no,
                "artifact line must follow an asset line".to_string(),
            ));
        };
        let asset_guid = parse_guid_token(asset_token).map_err(|message| (line_no, message))?;
        if asset_guid != pending.guid {
            return Err((
                line_no,
                "artifact line does not belong to the current asset".to_string(),
            ));
        }
        if !is_valid_token(label) {
            return Err((line_no, format!("invalid artifact label {label:?}")));
        }
        if let Some(last) = &pending.last_label {
            if label <= last.as_str() {
                return Err((
                    line_no,
                    "artifact labels must be unique and in ascending order".to_string(),
                ));
            }
        }
        if pending.artifacts.len() >= MAX_ARTIFACTS_PER_ASSET {
            return Err((
                line_no,
                format!("too many artifacts (limit {MAX_ARTIFACTS_PER_ASSET})"),
            ));
        }
        let hash = parse_hash_token(hash_token).map_err(|message| (line_no, message))?;
        let bytes = parse_u64_canonical(bytes_token).ok_or_else(|| {
            (
                line_no,
                format!("invalid artifact byte count {bytes_token:?}"),
            )
        })?;
        if bytes > MAX_ARTIFACT_BYTES as u64 {
            return Err((
                line_no,
                format!("artifact size {bytes} exceeds {MAX_ARTIFACT_BYTES} bytes"),
            ));
        }
        let total = pending
            .artifact_bytes
            .checked_add(bytes)
            .ok_or_else(|| (line_no, "artifact byte total overflows".to_string()))?;
        if total > MAX_ARTIFACT_TOTAL_BYTES {
            return Err((
                line_no,
                format!("artifact total {total} exceeds {MAX_ARTIFACT_TOTAL_BYTES} bytes"),
            ));
        }
        pending.artifact_bytes = total;
        pending.last_label = Some(label.to_string());
        pending.seen_artifact = true;
        pending.artifacts.push(CookedArtifact {
            label: label.to_string(),
            hash,
            bytes,
        });
        Ok(())
    }
}
