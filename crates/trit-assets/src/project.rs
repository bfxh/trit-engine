//! Project configuration: source database description, strict text and files.
//!
//! # Path resolution
//!
//! The `root`, `manifest` and `cache` paths stored in a [`ProjectConfig`] are
//! kept exactly as written. Relative paths in the configuration are resolved
//! **against the directory containing the project file**, never against the
//! process working directory. Absolute paths are used as-is. Use
//! [`ProjectConfig::resolve_paths`] with an explicit base directory, or
//! [`ProjectConfig::resolve_paths_for_file`] (used by the CLI) to derive the
//! base directory from the project file path.
//!
//! # Text format
//!
//! The project file is deterministic LF-only UTF-8 text that always ends with a
//! single final newline:
//!
//! ```text
//! trit-cook-project 1
//! root "<quoted>"
//! manifest "<quoted>"
//! cache "<quoted>"
//! asset <guid> <importer> "<quoted-path>"
//! setting <guid> <key> "<quoted-value>"
//! dep <guid> <dependency-guid>
//! label <guid> <label>
//! end
//! ```
//!
//! - The header line is exactly [`PROJECT_HEADER`].
//! - `root`, `manifest` and `cache` appear once each, in that order, before
//!   any asset line. Their values are quoted strings: `"` as `\"`, `\` as
//!   `\\`, LF/CR/TAB as `\n`/`\r`/`\t` and other control characters as
//!   `\u{hex}` (lowercase hex, no leading zeros); all other Unicode is written
//!   raw. Valid configuration values contain no control characters, so in
//!   practice only quotes and backslashes are escaped.
//! - `asset` lines appear in strictly ascending GUID order (32 lowercase hex
//!   digits). Each names a validated importer identifier and a quoted source
//!   path.
//! - After an `asset` line, its `setting` lines (strictly ascending key
//!   order), then its `dep` lines (strictly ascending dependency GUID order,
//!   no duplicates), then its `label` lines (strictly ascending label order)
//!   follow. Every such line repeats the owning asset GUID. All three groups
//!   are optional; within one asset the groups must appear in this order.
//! - A single `end` line terminates the file; nothing may follow it.
//!
//! Parsing is strict: non-canonical escapes, whitespace, ordering, missing
//! lines, unknown fields, duplicate entries or trailing content are rejected,
//! and the parsed configuration must re-render byte-for-byte identically.
//! Dependencies are not required to name assets present in the project;
//! unknown dependencies and cycles are reported later by the cook pipeline's
//! topological ordering (they are accepted by [`ProjectConfig::to_database`]).
//!
//! # Validation
//!
//! `root`, `manifest` and `cache` must be non-empty valid UTF-8 paths without
//! control characters. Every asset is validated with the same rules as
//! `trit_cook::SourceRecord` (path via `validate_asset_path`, settings keys
//! and values, labels, dependency count, limits, unique GUIDs and unique
//! paths) when the configuration is validated or converted to a database.
//! Dependencies are normalized (sorted ascending, duplicates removed) by the
//! database and when text is rendered.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};

use trit_cook::{
    validate_asset_path, AssetDatabase, AssetGuid, CookError, ImporterId, SourceRecord,
};

use crate::fsutil::{atomic_write, read_limited, FsError, LimitedRead};

/// Header line of a project configuration text, including format version.
pub const PROJECT_HEADER: &str = "trit-cook-project 1";

/// Maximum accepted size in bytes of a project file or rendered text.
pub const MAX_PROJECT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum accepted byte length of one line in project text.
pub const MAX_PROJECT_LINE_BYTES: usize = 8 * 1024;

/// One source asset entry in a [`ProjectConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectAsset {
    /// Stable asset identifier, unique within the project.
    pub guid: AssetGuid,
    /// Importer that cooks this asset (validated identifier).
    pub importer: ImporterId,
    /// Relative source path; validated by `trit_cook::validate_asset_path`.
    pub path: String,
    /// Importer settings, sorted by key.
    pub settings: BTreeMap<String, String>,
    /// Direct dependencies. Sorted ascending and deduplicated on output and by
    /// the database; may reference assets not present in the project.
    pub dependencies: Vec<AssetGuid>,
    /// Free-form classification labels, sorted and unique.
    pub labels: BTreeSet<String>,
}

impl ProjectAsset {
    /// Creates an asset entry with empty settings, dependencies and labels.
    pub fn new(guid: AssetGuid, importer: ImporterId, path: impl Into<String>) -> Self {
        Self {
            guid,
            importer,
            path: path.into(),
            settings: BTreeMap::new(),
            dependencies: Vec::new(),
            labels: BTreeSet::new(),
        }
    }

    /// Inserts one settings entry (without validating it).
    pub fn with_setting(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.settings.insert(key.into(), value.into());
        self
    }

    /// Appends one dependency (without sorting or validating it).
    pub fn with_dependency(mut self, dependency: AssetGuid) -> Self {
        self.dependencies.push(dependency);
        self
    }

    /// Inserts one label (without validating it).
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.labels.insert(label.into());
        self
    }

    /// Converts the entry into a `trit_cook::SourceRecord` (not yet validated).
    fn to_record(&self) -> SourceRecord {
        SourceRecord {
            guid: self.guid,
            path: self.path.clone(),
            importer: self.importer.clone(),
            settings: self.settings.clone(),
            dependencies: self.dependencies.clone(),
            labels: self.labels.clone(),
        }
    }
}

/// Project paths after resolving relative entries against a base directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPaths {
    /// Directory that asset source paths are resolved against.
    pub root: PathBuf,
    /// Cook manifest file path.
    pub manifest: PathBuf,
    /// Artifact cache root directory.
    pub cache: PathBuf,
}

/// A project configuration: paths and source asset entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectConfig {
    /// Source root directory; relative paths resolve against the project file
    /// directory.
    pub root: PathBuf,
    /// Cook manifest path; relative paths resolve against the project file
    /// directory.
    pub manifest: PathBuf,
    /// Artifact cache root; relative paths resolve against the project file
    /// directory.
    pub cache: PathBuf,
    /// Source assets. Canonical text orders them ascending by GUID.
    pub assets: Vec<ProjectAsset>,
}

/// Errors produced by project configuration handling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectError {
    /// A filesystem operation failed.
    Io {
        /// Short description of what was being attempted.
        action: &'static str,
        /// Path involved.
        path: PathBuf,
        /// Operating-system error text.
        message: String,
    },
    /// A project text or file exceeds [`MAX_PROJECT_BYTES`].
    TooLarge {
        /// Maximum accepted size in bytes.
        limit: usize,
    },
    /// Project text could not be parsed or was not canonical.
    Parse {
        /// 1-based line number, or `0` when not tied to a single line.
        line: usize,
        /// Description of the problem.
        message: String,
    },
    /// A non-asset configuration value failed validation.
    Validation(String),
    /// Asset validation or database construction failed.
    Cook(CookError),
}

impl fmt::Display for ProjectError {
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
            Self::TooLarge { limit } => write!(f, "project file exceeds {limit} bytes"),
            Self::Parse { line, message } => {
                if *line == 0 {
                    write!(f, "invalid project: {message}")
                } else {
                    write!(f, "invalid project at line {line}: {message}")
                }
            }
            Self::Validation(message) => write!(f, "invalid project configuration: {message}"),
            Self::Cook(error) => write!(f, "invalid project asset: {error}"),
        }
    }
}

impl std::error::Error for ProjectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Cook(error) => Some(error),
            _ => None,
        }
    }
}

impl From<CookError> for ProjectError {
    fn from(error: CookError) -> Self {
        Self::Cook(error)
    }
}

impl From<FsError> for ProjectError {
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

impl ProjectConfig {
    /// Creates a configuration and validates it immediately.
    pub fn new(
        root: impl Into<PathBuf>,
        manifest: impl Into<PathBuf>,
        cache: impl Into<PathBuf>,
        assets: Vec<ProjectAsset>,
    ) -> Result<Self, ProjectError> {
        let config = Self {
            root: root.into(),
            manifest: manifest.into(),
            cache: cache.into(),
            assets,
        };
        config.validate()?;
        Ok(config)
    }

    /// Validates paths and all asset entries.
    ///
    /// `root`, `manifest` and `cache` must be non-empty UTF-8 paths without
    /// control characters. Assets are validated by registering them in an
    /// [`AssetDatabase`], which checks paths, importer settings, labels,
    /// dependency counts, limits, duplicate GUIDs and duplicate paths.
    pub fn validate(&self) -> Result<(), ProjectError> {
        validate_config_path("root", &self.root)?;
        validate_config_path("manifest", &self.manifest)?;
        validate_config_path("cache", &self.cache)?;
        self.to_database().map(|_| ())
    }

    /// Builds an [`AssetDatabase`] from the project's assets.
    ///
    /// Dependencies are normalized (sorted ascending, deduplicated) by the
    /// database. Dependencies on GUIDs that are not present in the project are
    /// allowed here; [`AssetDatabase::topological_order`] (used by the cook
    /// pipeline) reports them and any dependency cycles.
    pub fn to_database(&self) -> Result<AssetDatabase, ProjectError> {
        validate_config_path("root", &self.root)?;
        validate_config_path("manifest", &self.manifest)?;
        validate_config_path("cache", &self.cache)?;
        let mut database = AssetDatabase::new();
        for asset in &self.assets {
            database.register(asset.to_record())?;
        }
        Ok(database)
    }

    /// Resolves `root`, `manifest` and `cache` against `base_dir`.
    ///
    /// Absolute paths stay unchanged; relative paths are joined onto
    /// `base_dir`. The text format does not record a base directory: callers
    /// loading a project file pass the directory containing that file.
    pub fn resolve_paths(&self, base_dir: &Path) -> ResolvedPaths {
        let resolve = |path: &Path| -> PathBuf {
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                base_dir.join(path)
            }
        };
        ResolvedPaths {
            root: resolve(&self.root),
            manifest: resolve(&self.manifest),
            cache: resolve(&self.cache),
        }
    }

    /// Resolves paths relative to the directory containing `project_file`.
    ///
    /// A project file without a parent directory uses `"."` as the base.
    pub fn resolve_paths_for_file(&self, project_file: &Path) -> ResolvedPaths {
        let base_dir = project_file
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        self.resolve_paths(base_dir)
    }

    /// Renders canonical project text without size or content validation.
    ///
    /// Assets are ordered ascending by GUID, settings by key, dependencies
    /// sorted and deduplicated ascending, and labels ascending. Paths are
    /// rendered lossily only if they are not valid UTF-8, which
    /// [`ProjectConfig::validate`] rejects. Use [`ProjectConfig::try_to_text`]
    /// to validate and enforce [`MAX_PROJECT_BYTES`].
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(PROJECT_HEADER);
        out.push('\n');
        let _ = writeln!(out, "root {}", quote_string(&self.root.to_string_lossy()));
        let _ = writeln!(
            out,
            "manifest {}",
            quote_string(&self.manifest.to_string_lossy())
        );
        let _ = writeln!(out, "cache {}", quote_string(&self.cache.to_string_lossy()));
        let mut assets: Vec<&ProjectAsset> = self.assets.iter().collect();
        assets.sort_by_key(|asset| asset.guid);
        for asset in assets {
            let guid = asset.guid.to_hex();
            let _ = writeln!(
                out,
                "asset {} {} {}",
                guid,
                asset.importer,
                quote_string(&asset.path)
            );
            for (key, value) in &asset.settings {
                let _ = writeln!(out, "setting {} {} {}", guid, key, quote_string(value));
            }
            let mut dependencies = asset.dependencies.clone();
            dependencies.sort_unstable();
            dependencies.dedup();
            for dependency in dependencies {
                let _ = writeln!(out, "dep {} {}", guid, dependency.to_hex());
            }
            for label in &asset.labels {
                let _ = writeln!(out, "label {} {}", guid, label);
            }
        }
        out.push_str("end\n");
        out
    }

    /// Validates the configuration, renders canonical text and enforces
    /// [`MAX_PROJECT_BYTES`] and [`MAX_PROJECT_LINE_BYTES`].
    pub fn try_to_text(&self) -> Result<String, ProjectError> {
        self.validate()?;
        let text = self.to_text();
        if text.len() > MAX_PROJECT_BYTES {
            return Err(ProjectError::TooLarge {
                limit: MAX_PROJECT_BYTES,
            });
        }
        if text
            .split('\n')
            .any(|line| line.len() > MAX_PROJECT_LINE_BYTES)
        {
            return Err(ProjectError::Validation(format!(
                "rendered project line exceeds {MAX_PROJECT_LINE_BYTES} bytes"
            )));
        }
        Ok(text)
    }

    /// Parses a configuration from strict canonical `trit-cook-project 1` text.
    ///
    /// Any syntax error, non-canonical formatting, ordering violation, unknown
    /// field, duplicate entry, limit violation or validation failure is
    /// reported and no partial configuration is returned.
    pub fn from_text(text: &str) -> Result<Self, ProjectError> {
        if text.len() > MAX_PROJECT_BYTES {
            return Err(ProjectError::TooLarge {
                limit: MAX_PROJECT_BYTES,
            });
        }
        let lines = split_lines(text)?;
        if lines.first().copied() != Some(PROJECT_HEADER) {
            return Err(parse_error(
                1,
                format!("expected header {PROJECT_HEADER:?}"),
            ));
        }
        let mut root: Option<String> = None;
        let mut manifest: Option<String> = None;
        let mut cache: Option<String> = None;
        let mut assets: Vec<ProjectAsset> = Vec::new();
        let mut current: Option<ProjectAsset> = None;
        let mut last_guid: Option<AssetGuid> = None;
        let mut ended_line: Option<usize> = None;

        for (index, line) in lines.iter().enumerate().skip(1) {
            let line_no = index + 1;
            if ended_line.is_some() {
                return Err(parse_error(line_no, "trailing content after 'end'"));
            }
            if *line == "end" {
                ended_line = Some(line_no);
                continue;
            }
            let (keyword, rest) = split_first_word(line);
            match keyword {
                "root" | "manifest" | "cache" => {
                    if current.is_some() || !assets.is_empty() {
                        return Err(parse_error(
                            line_no,
                            format!("{keyword} line must appear before asset lines"),
                        ));
                    }
                    let expected = if root.is_none() {
                        "root"
                    } else if manifest.is_none() {
                        "manifest"
                    } else if cache.is_none() {
                        "cache"
                    } else {
                        return Err(parse_error(line_no, format!("duplicate {keyword} line")));
                    };
                    if keyword != expected {
                        return Err(parse_error(
                            line_no,
                            format!("expected {expected} line, found {keyword}"),
                        ));
                    }
                    let value = parse_quoted(rest, line_no)?;
                    match keyword {
                        "root" => root = Some(value),
                        "manifest" => manifest = Some(value),
                        _ => cache = Some(value),
                    }
                }
                "asset" => {
                    if root.is_none() || manifest.is_none() || cache.is_none() {
                        return Err(parse_error(
                            line_no,
                            "asset line must follow root, manifest and cache lines",
                        ));
                    }
                    let (guid_token, after_guid) = split_first_word(rest);
                    let (importer_token, path_text) = split_first_word(after_guid);
                    if guid_token.is_empty() || importer_token.is_empty() || path_text.is_empty() {
                        return Err(parse_error(
                            line_no,
                            "expected: asset <guid> <importer> \"<path>\"",
                        ));
                    }
                    let guid = parse_guid_token(guid_token, line_no)?;
                    let importer = ImporterId::new(importer_token).map_err(|error| {
                        parse_error(
                            line_no,
                            format!("invalid importer id {importer_token:?}: {error}"),
                        )
                    })?;
                    let path = parse_quoted(path_text, line_no)?;
                    validate_asset_path(&path)
                        .map_err(|error| parse_error(line_no, error.to_string()))?;
                    if let Some(last) = last_guid {
                        if guid == last {
                            return Err(parse_error(
                                line_no,
                                format!("duplicate asset GUID {guid}"),
                            ));
                        }
                        if guid < last {
                            return Err(parse_error(
                                line_no,
                                "asset entries must be in ascending GUID order",
                            ));
                        }
                    }
                    last_guid = Some(guid);
                    if let Some(done) = current.take() {
                        assets.push(done);
                    }
                    if assets.len() >= trit_cook::MAX_ASSETS {
                        return Err(parse_error(
                            line_no,
                            format!("too many assets (limit {})", trit_cook::MAX_ASSETS),
                        ));
                    }
                    current = Some(ProjectAsset {
                        guid,
                        importer,
                        path,
                        settings: BTreeMap::new(),
                        dependencies: Vec::new(),
                        labels: BTreeSet::new(),
                    });
                }
                "setting" => {
                    let Some(asset) = current.as_mut() else {
                        return Err(parse_error(
                            line_no,
                            "setting line must follow an asset line",
                        ));
                    };
                    if !asset.dependencies.is_empty() || !asset.labels.is_empty() {
                        return Err(parse_error(
                            line_no,
                            "setting lines must precede dep and label lines",
                        ));
                    }
                    let (guid_token, after_guid) = split_first_word(rest);
                    let (key_token, value_text) = split_first_word(after_guid);
                    if guid_token.is_empty() || key_token.is_empty() || value_text.is_empty() {
                        return Err(parse_error(
                            line_no,
                            "expected: setting <guid> <key> \"<value>\"",
                        ));
                    }
                    let guid = parse_guid_token(guid_token, line_no)?;
                    if guid != asset.guid {
                        return Err(parse_error(
                            line_no,
                            "setting line does not belong to the current asset",
                        ));
                    }
                    if let Some(last) = asset.settings.keys().next_back() {
                        if key_token <= last.as_str() {
                            return Err(parse_error(
                                line_no,
                                "settings must be unique and in ascending key order",
                            ));
                        }
                    }
                    let value = parse_quoted(value_text, line_no)?;
                    asset.settings.insert(key_token.to_string(), value);
                }
                "dep" => {
                    let Some(asset) = current.as_mut() else {
                        return Err(parse_error(line_no, "dep line must follow an asset line"));
                    };
                    if !asset.labels.is_empty() {
                        return Err(parse_error(line_no, "dep lines must precede label lines"));
                    }
                    let (guid_token, dep_text) = split_first_word(rest);
                    if guid_token.is_empty() || dep_text.is_empty() || dep_text.contains(' ') {
                        return Err(parse_error(
                            line_no,
                            "expected: dep <guid> <dependency_guid>",
                        ));
                    }
                    let guid = parse_guid_token(guid_token, line_no)?;
                    if guid != asset.guid {
                        return Err(parse_error(
                            line_no,
                            "dep line does not belong to the current asset",
                        ));
                    }
                    let dependency = parse_guid_token(dep_text, line_no)?;
                    if let Some(last) = asset.dependencies.last() {
                        if dependency <= *last {
                            return Err(parse_error(
                                line_no,
                                "dependencies must be unique and in ascending GUID order",
                            ));
                        }
                    }
                    asset.dependencies.push(dependency);
                }
                "label" => {
                    let Some(asset) = current.as_mut() else {
                        return Err(parse_error(line_no, "label line must follow an asset line"));
                    };
                    let (guid_token, label_text) = split_first_word(rest);
                    if guid_token.is_empty() || label_text.is_empty() || label_text.contains(' ') {
                        return Err(parse_error(line_no, "expected: label <guid> <label>"));
                    }
                    let guid = parse_guid_token(guid_token, line_no)?;
                    if guid != asset.guid {
                        return Err(parse_error(
                            line_no,
                            "label line does not belong to the current asset",
                        ));
                    }
                    if let Some(last) = asset.labels.iter().next_back() {
                        if label_text <= last.as_str() {
                            return Err(parse_error(
                                line_no,
                                "labels must be unique and in ascending order",
                            ));
                        }
                    }
                    asset.labels.insert(label_text.to_string());
                }
                other => {
                    return Err(parse_error(line_no, format!("unknown field {other:?}")));
                }
            }
        }
        let Some(end_line) = ended_line else {
            return Err(parse_error(lines.len(), "missing 'end' line"));
        };
        if let Some(done) = current.take() {
            assets.push(done);
        }
        let root = root.ok_or_else(|| parse_error(end_line, "missing root line"))?;
        let manifest = manifest.ok_or_else(|| parse_error(end_line, "missing manifest line"))?;
        let cache = cache.ok_or_else(|| parse_error(end_line, "missing cache line"))?;
        let config = Self {
            root: PathBuf::from(root),
            manifest: PathBuf::from(manifest),
            cache: PathBuf::from(cache),
            assets,
        };
        config.validate()?;
        let canonical = config.to_text();
        if canonical != text {
            return Err(parse_error(0, "project text is not in canonical form"));
        }
        Ok(config)
    }

    /// Saves the configuration atomically to `path`.
    ///
    /// The configuration is validated and size limited first. The text is
    /// written to a unique sibling temporary file, flushed, synced and renamed
    /// over `path`; parent directories are created when needed. On failure the
    /// temporary file is removed and an existing destination file is left
    /// untouched.
    pub fn save(&self, path: &Path) -> Result<(), ProjectError> {
        let text = self.try_to_text()?;
        atomic_write(path, text.as_bytes(), "save project file")?;
        Ok(())
    }

    /// Loads a configuration from `path`.
    ///
    /// The file size is checked against [`MAX_PROJECT_BYTES`] before reading
    /// and the read itself is size limited.
    pub fn load(path: &Path) -> Result<Self, ProjectError> {
        let action = "load project file";
        match read_limited(path, MAX_PROJECT_BYTES, action)? {
            LimitedRead::Found(bytes) => {
                let text = String::from_utf8(bytes).map_err(|_| ProjectError::Parse {
                    line: 0,
                    message: "project file is not valid UTF-8".to_string(),
                })?;
                Self::from_text(&text)
            }
            LimitedRead::Missing => Err(ProjectError::Io {
                action,
                path: path.to_path_buf(),
                message: "file does not exist".to_string(),
            }),
            LimitedRead::TooLarge => Err(ProjectError::TooLarge {
                limit: MAX_PROJECT_BYTES,
            }),
        }
    }
}

fn validate_config_path(name: &'static str, path: &Path) -> Result<(), ProjectError> {
    let Some(text) = path.to_str() else {
        return Err(ProjectError::Validation(format!(
            "{name} path is not valid UTF-8"
        )));
    };
    if text.is_empty() {
        return Err(ProjectError::Validation(format!(
            "{name} path must not be empty"
        )));
    }
    if let Some(control) = text.chars().find(|ch| ch.is_control()) {
        return Err(ProjectError::Validation(format!(
            "{name} path contains control character U+{:04X}",
            control as u32
        )));
    }
    Ok(())
}

fn parse_error(line: usize, message: impl Into<String>) -> ProjectError {
    ProjectError::Parse {
        line,
        message: message.into(),
    }
}

fn split_first_word(line: &str) -> (&str, &str) {
    match line.split_once(' ') {
        Some((first, rest)) => (first, rest),
        None => (line, ""),
    }
}

fn parse_guid_token(token: &str, line: usize) -> Result<AssetGuid, ProjectError> {
    let guid = AssetGuid::from_hex(token)
        .map_err(|_| parse_error(line, format!("invalid asset GUID {token:?}")))?;
    if guid.to_hex() != token {
        return Err(parse_error(
            line,
            format!("asset GUID {token:?} is not in canonical 32 lowercase hex form"),
        ));
    }
    Ok(guid)
}

/// Splits canonical LF-only project text into lines.
fn split_lines(text: &str) -> Result<Vec<&str>, ProjectError> {
    if let Some(offset) = text.find('\r') {
        let line = text.as_bytes().get(..offset).map_or(1, |prefix| {
            prefix.iter().filter(|&&b| b == b'\n').count() + 1
        });
        return Err(parse_error(
            line,
            "carriage return is not allowed; project text is LF-only",
        ));
    }
    let Some(body) = text.strip_suffix('\n') else {
        return Err(parse_error(0, "project text must end with a final newline"));
    };
    let mut lines = Vec::new();
    for (index, line) in body.split('\n').enumerate() {
        let line_no = index + 1;
        if line.is_empty() {
            return Err(parse_error(line_no, "empty line"));
        }
        if line.len() > MAX_PROJECT_LINE_BYTES {
            return Err(parse_error(
                line_no,
                format!("line exceeds {MAX_PROJECT_LINE_BYTES} bytes"),
            ));
        }
        lines.push(line);
    }
    if lines.is_empty() {
        return Err(parse_error(1, "empty text"));
    }
    Ok(lines)
}

fn quote_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Parses one complete double-quoted string; trailing characters are rejected.
fn parse_quoted(input: &str, line: usize) -> Result<String, ProjectError> {
    let mut chars = input.chars();
    if chars.next() != Some('"') {
        return Err(parse_error(line, "expected a double-quoted string"));
    }
    let mut out = String::new();
    loop {
        let Some(ch) = chars.next() else {
            return Err(parse_error(line, "unterminated quoted string"));
        };
        match ch {
            '"' => {
                if chars.next().is_some() {
                    return Err(parse_error(line, "trailing characters after quoted string"));
                }
                return Ok(out);
            }
            '\\' => {
                let Some(escape) = chars.next() else {
                    return Err(parse_error(line, "unterminated escape sequence"));
                };
                let decoded = match escape {
                    '"' => '"',
                    '\\' => '\\',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        if chars.next() != Some('{') {
                            return Err(parse_error(line, "\\u escape must be followed by '{'"));
                        }
                        let mut value = 0u32;
                        let mut digits = 0usize;
                        loop {
                            let Some(next) = chars.next() else {
                                return Err(parse_error(line, "unterminated \\u{...} escape"));
                            };
                            if next == '}' {
                                break;
                            }
                            let Some(digit) = next.to_digit(16) else {
                                return Err(parse_error(
                                    line,
                                    format!("invalid hex digit {next:?} in \\u{{...}} escape"),
                                ));
                            };
                            digits += 1;
                            if digits > 6 {
                                return Err(parse_error(
                                    line,
                                    "\\u{...} escape has more than 6 digits",
                                ));
                            }
                            value = value * 16 + digit;
                        }
                        if digits == 0 {
                            return Err(parse_error(line, "\\u{} escape has no digits"));
                        }
                        char::from_u32(value).ok_or_else(|| {
                            parse_error(
                                line,
                                format!("\\u{{{value:x}}} is not a Unicode scalar value"),
                            )
                        })?
                    }
                    other => {
                        return Err(parse_error(line, format!("illegal escape \\{other}")));
                    }
                };
                if out.len().saturating_add(decoded.len_utf8()) > MAX_PROJECT_LINE_BYTES {
                    return Err(parse_error(
                        line,
                        format!("string exceeds {MAX_PROJECT_LINE_BYTES} bytes"),
                    ));
                }
                out.push(decoded);
            }
            ch if ch.is_control() => {
                return Err(parse_error(
                    line,
                    format!("raw control character U+{:04X} in string", ch as u32),
                ));
            }
            ch => {
                if out.len().saturating_add(ch.len_utf8()) > MAX_PROJECT_LINE_BYTES {
                    return Err(parse_error(
                        line,
                        format!("string exceeds {MAX_PROJECT_LINE_BYTES} bytes"),
                    ));
                }
                out.push(ch);
            }
        }
    }
}
