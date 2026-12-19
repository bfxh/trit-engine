//! Error types for the asset cooking pipeline.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::guid::{AssetGuid, ImporterId};
use crate::hash::ContentHash;

/// Reason an asset source path was rejected by [`crate::validate_asset_path`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathViolation {
    /// The path is empty.
    Empty,
    /// The path is longer than [`crate::MAX_ASSET_PATH_BYTES`] bytes.
    TooLong {
        /// Maximum accepted length in bytes.
        limit: usize,
    },
    /// The path starts with `/`.
    LeadingSlash,
    /// The path contains a backslash. Forward slash is the only separator.
    Backslash,
    /// The path contains a colon, which rejects drive prefixes and streams.
    Colon,
    /// The path contains an ASCII or Unicode control character (including NUL).
    ControlCharacter,
    /// The path has an empty component (a doubled or trailing slash).
    EmptyComponent,
    /// The path has a `.` component.
    CurrentDirectory,
    /// The path has a `..` component.
    ParentDirectory,
}

impl fmt::Display for PathViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("path is empty"),
            Self::TooLong { limit } => write!(f, "path exceeds {limit} bytes"),
            Self::LeadingSlash => f.write_str("absolute paths are not allowed"),
            Self::Backslash => f.write_str("backslashes are not allowed; use '/'"),
            Self::Colon => f.write_str("colons are not allowed in asset paths"),
            Self::ControlCharacter => {
                f.write_str("control characters (including NUL) are not allowed")
            }
            Self::EmptyComponent => f.write_str("empty path components are not allowed"),
            Self::CurrentDirectory => f.write_str("'.' path components are not allowed"),
            Self::ParentDirectory => f.write_str("'..' path components are not allowed"),
        }
    }
}

/// A rule violated by the artifacts returned from an importer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportOutputViolation {
    /// An artifact label is empty, too long, or uses characters outside
    /// `[a-z0-9_.-]`.
    InvalidLabel {
        /// The rejected label.
        label: String,
    },
    /// Two artifacts in one import used the same label.
    DuplicateLabel {
        /// The repeated label.
        label: String,
    },
    /// The importer returned more artifacts than allowed.
    TooManyArtifacts {
        /// Number of artifacts returned.
        count: usize,
        /// Maximum accepted count.
        limit: usize,
    },
    /// One artifact exceeds the single-artifact byte limit.
    ArtifactTooLarge {
        /// Label of the oversized artifact.
        label: String,
        /// Size in bytes.
        bytes: usize,
        /// Maximum accepted size in bytes.
        limit: usize,
    },
    /// All artifacts together exceed the per-import byte limit.
    TotalTooLarge {
        /// Running total in bytes when the limit was crossed.
        bytes: u64,
        /// Maximum accepted total in bytes.
        limit: u64,
    },
}

impl fmt::Display for ImportOutputViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLabel { label } => write!(
                f,
                "artifact label {label:?} must be 1..=64 bytes of [a-z0-9_.-]"
            ),
            Self::DuplicateLabel { label } => write!(f, "duplicate artifact label {label:?}"),
            Self::TooManyArtifacts { count, limit } => {
                write!(f, "importer returned {count} artifacts (limit {limit})")
            }
            Self::ArtifactTooLarge {
                label,
                bytes,
                limit,
            } => write!(
                f,
                "artifact {label:?} is {bytes} bytes (limit {limit} bytes)"
            ),
            Self::TotalTooLarge { bytes, limit } => write!(
                f,
                "importer output totals {bytes} bytes (limit {limit} bytes)"
            ),
        }
    }
}

/// Every error produced by this crate.
///
/// All variants are explicit and owned so callers can match on them and no
/// error path relies on panicking. Importer-authored failures are available as
/// text in [`CookError::Importer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CookError {
    /// A GUID string was not 32 hex digits, optionally in 8-4-4-4-12 form.
    InvalidGuid {
        /// The rejected input.
        input: String,
    },
    /// An importer identifier was empty, too long, or used characters outside
    /// `[a-z0-9_.-]`.
    InvalidImporterId {
        /// The rejected identifier.
        id: String,
    },
    /// An asset source path violated the relative-path rules.
    InvalidPath {
        /// The rejected path.
        path: String,
        /// Which rule was violated.
        violation: PathViolation,
    },
    /// A settings key was empty, too long, or used characters outside
    /// `[A-Za-z0-9_.-]`.
    InvalidSettingKey {
        /// The rejected key.
        key: String,
    },
    /// A settings value was too long or contained a control character.
    InvalidSettingValue {
        /// Key whose value was rejected.
        key: String,
    },
    /// A record had too many settings entries.
    TooManySettings {
        /// Number of entries.
        count: usize,
        /// Maximum accepted count.
        limit: usize,
    },
    /// A source label was empty, too long, or used characters outside
    /// `[a-z0-9_.-]`.
    InvalidSourceLabel {
        /// The rejected label.
        label: String,
    },
    /// A record had too many source labels.
    TooManySourceLabels {
        /// Number of labels.
        count: usize,
        /// Maximum accepted count.
        limit: usize,
    },
    /// A record had too many dependencies after sorting and deduplication.
    TooManyDependencies {
        /// Number of unique dependencies.
        count: usize,
        /// Maximum accepted count.
        limit: usize,
    },
    /// A new record reused an existing asset GUID.
    DuplicateGuid {
        /// The repeated GUID.
        guid: AssetGuid,
    },
    /// A record reused a source path already owned by another asset.
    DuplicatePath {
        /// The repeated path (matched by exact, case-sensitive string).
        path: String,
    },
    /// `update` was called for a GUID that is not registered.
    AssetNotFound {
        /// The unknown GUID.
        guid: AssetGuid,
    },
    /// Registering another asset would exceed the database's asset limit.
    AssetLimit {
        /// Configured maximum number of assets.
        limit: usize,
    },
    /// A configurable limit was zero or exceeded its hard upper bound.
    InvalidLimit {
        /// Name of the limit.
        name: &'static str,
        /// Requested value.
        value: usize,
        /// Largest accepted value.
        max: usize,
    },
    /// A cook option was invalid, for example an empty source root.
    InvalidOption {
        /// Option name.
        name: &'static str,
        /// Description of the problem.
        message: String,
    },
    /// An asset depends on a GUID that is not in the database or manifest.
    UnknownDependency {
        /// Asset declaring the dependency.
        asset: AssetGuid,
        /// Missing dependency GUID.
        dependency: AssetGuid,
    },
    /// The dependency graph contains a cycle.
    ///
    /// The vector is a deterministic simple cycle produced by starting at the
    /// smallest unresolved GUID and repeatedly following the smallest
    /// unresolved dependency until a GUID repeats, then rotating the resulting
    /// loop so its smallest GUID comes first. Every entry's next element
    /// (wrapping around) is the dependency the walk followed, so the last
    /// GUID depends on the first again.
    DependencyCycle(Vec<AssetGuid>),
    /// An importer with the same name is already registered.
    DuplicateImporter {
        /// The conflicting importer name.
        name: String,
    },
    /// No importer is registered for an asset's importer identifier.
    MissingImporter {
        /// Asset that needs the importer.
        asset: AssetGuid,
        /// Missing importer identifier.
        importer: ImporterId,
    },
    /// An importer returned an error from [`crate::Importer::import`].
    Importer {
        /// Asset being cooked.
        asset: AssetGuid,
        /// Importer that failed.
        importer: ImporterId,
        /// The importer's error rendered as text.
        message: String,
    },
    /// An importer returned artifacts that violate the output contract.
    InvalidImporterOutput {
        /// Asset being cooked.
        asset: AssetGuid,
        /// Importer that produced the output.
        importer: ImporterId,
        /// Which rule was violated.
        violation: ImportOutputViolation,
    },
    /// An asset's source file does not exist under the source root.
    MissingSource {
        /// Asset whose source is missing.
        guid: AssetGuid,
        /// Relative source path.
        path: String,
    },
    /// An asset's source path exists but is not a regular file.
    SourceNotFile {
        /// Asset whose source is not a file.
        guid: AssetGuid,
        /// Relative source path.
        path: String,
    },
    /// An asset's source path resolves (for example through a symlink) outside
    /// the canonical source root.
    SourceEscapesRoot {
        /// Asset whose source escapes the root.
        guid: AssetGuid,
        /// Relative source path.
        path: String,
    },
    /// An asset's source file exceeds the configured read limit.
    SourceTooLarge {
        /// Asset whose source is too large.
        guid: AssetGuid,
        /// Relative source path.
        path: String,
        /// Configured maximum size in bytes.
        limit: usize,
    },
    /// Bytes passed directly to [`crate::CookCache::put`] exceed the artifact limit.
    ArtifactTooLarge {
        /// Size in bytes.
        bytes: usize,
        /// Maximum accepted size in bytes.
        limit: usize,
    },
    /// A cached artifact file exists but its bytes do not match its hash or
    /// exceed the artifact size limit.
    CorruptArtifact {
        /// Hash identifying the corrupted artifact.
        hash: ContentHash,
    },
    /// A content hash string was not exactly 32 hex digits.
    InvalidHash {
        /// The rejected input.
        input: String,
    },
    /// A cook manifest could not be parsed or failed semantic validation.
    ///
    /// `line` is 1-based for text errors and `0` for whole-manifest or
    /// non-UTF-8 errors.
    InvalidManifest {
        /// Offending line, or `0` when not tied to a single line.
        line: usize,
        /// Description of the problem.
        message: String,
    },
    /// A manifest exceeds the accepted text size.
    ManifestTooLarge {
        /// Maximum accepted size in bytes.
        limit: usize,
    },
    /// A bundle text or compressed bundle container could not be parsed.
    ///
    /// `line` is 1-based for text errors and `0` for whole-bundle or
    /// compressed-container errors.
    InvalidBundle {
        /// Offending line, or `0` when not tied to a single line.
        line: usize,
        /// Description of the problem.
        message: String,
    },
    /// A bundle text or compressed bundle container exceeds its accepted size.
    BundleTooLarge {
        /// Maximum accepted size in bytes.
        limit: usize,
    },
    /// `bundle` was asked for a root GUID that has no entry in the manifest.
    UnknownRoot {
        /// Missing root GUID.
        guid: AssetGuid,
    },
    /// An asset database text exceeds the accepted size.
    DatabaseTooLarge {
        /// Maximum accepted size in bytes.
        limit: usize,
    },
    /// A filesystem operation failed.
    Io {
        /// Short description of what was being attempted.
        action: &'static str,
        /// Path involved in the operation.
        path: PathBuf,
        /// Operating-system error text.
        message: String,
    },
}

impl CookError {
    pub(crate) fn io(action: &'static str, path: &Path, error: &std::io::Error) -> Self {
        Self::Io {
            action,
            path: path.to_path_buf(),
            message: error.to_string(),
        }
    }
}

impl fmt::Display for CookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGuid { input } => write!(f, "invalid asset GUID {input:?}"),
            Self::InvalidImporterId { id } => {
                write!(
                    f,
                    "invalid importer id {id:?}: expected 1..=64 bytes of [a-z0-9_.-]"
                )
            }
            Self::InvalidPath { path, violation } => {
                write!(f, "invalid asset path {path:?}: {violation}")
            }
            Self::InvalidSettingKey { key } => {
                write!(
                    f,
                    "invalid settings key {key:?}: expected 1..=128 bytes of [A-Za-z0-9_.-]"
                )
            }
            Self::InvalidSettingValue { key } => {
                write!(f, "invalid value for settings key {key:?}: value is too long or contains a control character")
            }
            Self::TooManySettings { count, limit } => {
                write!(f, "record has {count} settings entries (limit {limit})")
            }
            Self::InvalidSourceLabel { label } => {
                write!(
                    f,
                    "invalid source label {label:?}: expected 1..=64 bytes of [a-z0-9_.-]"
                )
            }
            Self::TooManySourceLabels { count, limit } => {
                write!(f, "record has {count} labels (limit {limit})")
            }
            Self::TooManyDependencies { count, limit } => {
                write!(f, "record has {count} unique dependencies (limit {limit})")
            }
            Self::DuplicateGuid { guid } => write!(f, "asset GUID {guid} is already registered"),
            Self::DuplicatePath { path } => {
                write!(
                    f,
                    "asset path {path:?} is already registered to another asset"
                )
            }
            Self::AssetNotFound { guid } => write!(f, "asset {guid} is not registered"),
            Self::AssetLimit { limit } => {
                write!(
                    f,
                    "asset database limit of {limit} assets would be exceeded"
                )
            }
            Self::InvalidLimit { name, value, max } => {
                write!(f, "invalid {name} limit {value}: expected 1..={max}")
            }
            Self::InvalidOption { name, message } => {
                write!(f, "invalid cook option {name}: {message}")
            }
            Self::UnknownDependency { asset, dependency } => {
                write!(f, "asset {asset} depends on unknown asset {dependency}")
            }
            Self::DependencyCycle(cycle) => {
                f.write_str("dependency cycle:")?;
                for (index, guid) in cycle.iter().enumerate() {
                    if index > 0 {
                        f.write_str(" ->")?;
                    }
                    write!(f, " {guid}")?;
                }
                Ok(())
            }
            Self::DuplicateImporter { name } => {
                write!(f, "an importer named {name:?} is already registered")
            }
            Self::MissingImporter { asset, importer } => {
                write!(
                    f,
                    "asset {asset} requires unregistered importer {importer:?}"
                )
            }
            Self::Importer {
                asset,
                importer,
                message,
            } => write!(
                f,
                "importer {importer:?} failed for asset {asset}: {message}"
            ),
            Self::InvalidImporterOutput {
                asset,
                importer,
                violation,
            } => write!(
                f,
                "importer {importer:?} returned invalid output for asset {asset}: {violation}"
            ),
            Self::MissingSource { guid, path } => {
                write!(f, "source file {path:?} for asset {guid} does not exist")
            }
            Self::SourceNotFile { guid, path } => {
                write!(
                    f,
                    "source path {path:?} for asset {guid} is not a regular file"
                )
            }
            Self::SourceEscapesRoot { guid, path } => {
                write!(
                    f,
                    "source path {path:?} for asset {guid} resolves outside the source root"
                )
            }
            Self::SourceTooLarge { guid, path, limit } => {
                write!(
                    f,
                    "source file {path:?} for asset {guid} exceeds {limit} bytes"
                )
            }
            Self::ArtifactTooLarge { bytes, limit } => {
                write!(f, "artifact is {bytes} bytes (limit {limit} bytes)")
            }
            Self::CorruptArtifact { hash } => {
                write!(f, "cached artifact {hash} is corrupt")
            }
            Self::InvalidHash { input } => {
                write!(f, "invalid content hash {input:?}: expected 32 hex digits")
            }
            Self::InvalidManifest { line, message } => {
                if *line == 0 {
                    write!(f, "invalid cook manifest: {message}")
                } else {
                    write!(f, "invalid cook manifest at line {line}: {message}")
                }
            }
            Self::ManifestTooLarge { limit } => {
                write!(f, "cook manifest exceeds {limit} bytes")
            }
            Self::InvalidBundle { line, message } => {
                if *line == 0 {
                    write!(f, "invalid cook bundle: {message}")
                } else {
                    write!(f, "invalid cook bundle at line {line}: {message}")
                }
            }
            Self::BundleTooLarge { limit } => {
                write!(f, "cook bundle exceeds {limit} bytes")
            }
            Self::UnknownRoot { guid } => write!(f, "bundle root {guid} is not in the manifest"),
            Self::DatabaseTooLarge { limit } => {
                write!(f, "asset database text exceeds {limit} bytes")
            }
            Self::Io {
                action,
                path,
                message,
            } => write!(
                f,
                "I/O error while trying to {action} at {}: {message}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for CookError {}
