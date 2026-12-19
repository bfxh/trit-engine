//! Source-level, per-asset hot reload for a cook project.
//!
//! [`LiveProjectRuntime`] combines a [`ProjectConfig`], its
//! [`AssetDatabase`], a [`CookCache`], a [`CookManifest`] and a verified
//! [`RuntimeAssetLibrary`] into a polling loop that re-cooks only what
//! actually changed.
//!
//! # Construction
//!
//! [`LiveProjectRuntime::new`] takes the project file path and an
//! [`ImporterRegistry`] (for example [`crate::builtin_registry`] extended with
//! external importers). It:
//!
//! 1. loads and validates the [`ProjectConfig`] from the project file and
//!    resolves `root`, `manifest` and `cache` relative to the directory that
//!    contains the project file (see [`crate::project`]);
//! 2. builds the [`AssetDatabase`] with [`ProjectConfig::to_database`];
//! 3. opens (creating `<cache>/artifacts` if needed) the [`CookCache`];
//! 4. loads the manifest file if it exists, otherwise starts from an empty
//!    [`CookManifest`]; and
//! 5. verifies every artifact of that manifest against the cache to build the
//!    initial [`RuntimeAssetLibrary`].
//!
//! A missing or malformed project file, a malformed existing manifest file, a
//! missing/corrupt cached artifact referenced by an existing manifest, or a
//! cache directory that cannot be created are all construction errors. A
//! missing manifest file is not an error (the project starts empty and the
//! first successful poll writes it).
//!
//! # Polling
//!
//! [`LiveProjectRuntime::poll`] performs one incremental update:
//!
//! 1. **Project configuration.** The project file is re-read and compared
//!    with the current configuration. If it changed, the new configuration is
//!    validated, its database is built, paths are resolved and the cache is
//!    opened before anything is committed; on success the runtime adopts the
//!    new project, database, paths and cache, on failure the error is
//!    returned and the previous state is kept. This is how assets added to or
//!    removed from the project file are noticed even when callers only call
//!    `poll`; [`LiveProjectRuntime::reload_project`] exposes the same reload
//!    explicitly (returning whether the configuration changed) without
//!    cooking.
//! 2. **Change detection.** [`trit_cook::detect_changes_with_registry`]
//!    hashes every registered source and compares the database with the
//!    in-memory manifest (including importer versions). When `added`,
//!    `modified` and `removed` are all empty, `poll` returns `Ok(None)`: no
//!    importer runs, no cache entry is written, no manifest is saved and the
//!    library stays as it is. The exception is a configuration change that
//!    points `cache` at a different directory (the library's cache root no
//!    longer matches the resolved cache path): the next poll then re-cooks
//!    all assets into the new cache even though no source changed, so the
//!    library and manifest match the new configuration again (`changed` is
//!    empty, `reused` is empty and the manifest diff is empty).
//! 3. **Incremental cook.** With changes present,
//!    [`trit_cook::cook_with_options`] cooks the database with the current
//!    manifest as `previous`. Unchanged assets whose artifacts are intact in
//!    the cache are reused; modified assets and every downstream asset whose
//!    propagated cache key changed are re-cooked. `cooked` and `reused` in the
//!    report list the exact GUIDs.
//! 4. **Verify, save, commit.** A candidate [`RuntimeAssetLibrary`] is built
//!    from the new manifest and the current cache root (verifying every
//!    artifact hash and length, and rebuilding the numeric id index). Only if
//!    that succeeds is the new manifest written atomically to the resolved
//!    manifest path; only if the save succeeds is the runtime state replaced
//!    (library, manifest, database and paths were already updated). Any
//!    failure on this path leaves the old in-memory library and manifest and
//!    the old manifest file untouched.
//!
//! On success `poll` returns `Some(LiveReport)` with the per-GUID detail:
//!
//! - [`LiveReport::cooked`] / [`LiveReport::reused`]: GUIDs passed to the
//!   importer and GUIDs served from the previous manifest and cache;
//! - [`LiveReport::changed`]: the [`ChangeSet`] from change detection
//!   (`added`, `modified`, `removed`, `affected`);
//! - [`LiveReport::reload`]: the [`ReloadReport`] diff between the previous
//!   manifest and the new one (`added`, `updated`, `removed`,
//!   `artifacts_verified`, `total_bytes`);
//! - [`LiveReport::manifest_saved`]: always `true` for a successful poll,
//!   because the manifest is saved before the report is returned (a failed
//!   save is an `Err`).
//!
//! # Errors and `last_error`
//!
//! Every failure is returned as a [`LiveError`] and also stored in
//! [`LiveProjectRuntime::last_error`] (cleared by the next successful `poll`
//! or `reload_project`). Failed polls never change the in-memory library,
//! manifest, database or configuration except that a project configuration
//! change that was successfully applied in step 1 stays applied, and a failed
//! cook never modifies the manifest file. A failing importer or a missing or
//! unreadable source (for example a source file deleted while still listed in
//! the project) therefore keeps the old library usable; after the source or
//! project is fixed, the next `poll` succeeds. Artifacts written by assets
//! that cooked before a later failure remain in the cache unreferenced (they
//! can be reclaimed with `CookCache::gc`), exactly as in `trit_cook::cook`.
//!
//! # Manifest file and external edits
//!
//! After construction the in-memory manifest and library are authoritative;
//! the runtime does not re-read the manifest file on every poll. If the
//! manifest file is deleted or corrupted externally while the runtime is
//! running, polls that detect no source or project changes return `Ok(None)`
//! and leave the file alone; the next successful poll that cooks changes
//! writes a fresh valid manifest atomically over (or recreates) the file.
//! Closing and recreating the runtime re-reads the file and reports a
//! corrupt manifest as a construction error.
//!
//! # CLI
//!
//! The `trit-cook watch --project <file> [--once] [--polls <n>] [--sleep-ms <n>]`
//! command drives this type, printing one summary per poll; see
//! [`crate::cli`].

use std::fmt;
use std::path::{Path, PathBuf};

use trit_cook::{
    cook_with_options, detect_changes_with_registry, AssetDatabase, AssetGuid, ChangeSet,
    CookCache, CookError, CookManifest, CookOptions, CookReport, ImporterRegistry,
};

use crate::project::{ProjectConfig, ProjectError, ResolvedPaths};
use crate::runtime_library::{
    diff_manifests, AssetLibraryError, ReloadReport, RuntimeAssetLibrary,
};

/// Errors produced by [`LiveProjectRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveError {
    /// Loading or validating the project file failed.
    Project(ProjectError),
    /// Change detection, cooking or saving the manifest failed.
    Cook(CookError),
    /// Verifying or reloading the runtime asset library failed.
    Library(AssetLibraryError),
}

impl fmt::Display for LiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Project(error) => write!(f, "project error: {error}"),
            Self::Cook(error) => write!(f, "cook error: {error}"),
            Self::Library(error) => write!(f, "asset library error: {error}"),
        }
    }
}

impl std::error::Error for LiveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Project(error) => Some(error),
            Self::Cook(error) => Some(error),
            Self::Library(error) => Some(error),
        }
    }
}

impl From<ProjectError> for LiveError {
    fn from(error: ProjectError) -> Self {
        Self::Project(error)
    }
}

impl From<CookError> for LiveError {
    fn from(error: CookError) -> Self {
        Self::Cook(error)
    }
}

impl From<AssetLibraryError> for LiveError {
    fn from(error: AssetLibraryError) -> Self {
        Self::Library(error)
    }
}

/// Result of one successful poll that observed changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveReport {
    /// GUIDs that were re-cooked in this poll (ascending).
    pub cooked: Vec<AssetGuid>,
    /// GUIDs whose previous manifest entry and cached artifacts were reused
    /// (ascending).
    pub reused: Vec<AssetGuid>,
    /// Change set reported by change detection for this poll.
    pub changed: ChangeSet,
    /// Diff and verification counters between the previous and new manifest.
    pub reload: ReloadReport,
    /// Always `true` for a successful poll: the manifest was written
    /// atomically to the resolved manifest path before this report was
    /// returned. A failed save is returned as an error instead.
    pub manifest_saved: bool,
}

/// Polling runtime that re-cooks a project's assets at asset granularity.
pub struct LiveProjectRuntime {
    project_path: PathBuf,
    project: ProjectConfig,
    resolved: ResolvedPaths,
    database: AssetDatabase,
    registry: ImporterRegistry,
    cache: CookCache,
    manifest: CookManifest,
    library: RuntimeAssetLibrary,
    last_error: Option<String>,
}

impl fmt::Debug for LiveProjectRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveProjectRuntime")
            .field("project_path", &self.project_path)
            .field("resolved", &self.resolved)
            .field("last_error", &self.last_error)
            .finish_non_exhaustive()
    }
}

impl LiveProjectRuntime {
    /// Creates a runtime for the project file at `project_path`.
    ///
    /// Loads the project configuration, resolves paths relative to the
    /// project file directory, builds the asset database, opens the cache,
    /// loads the existing manifest file (or starts empty when it does not
    /// exist) and verifies the initial [`RuntimeAssetLibrary`].
    ///
    /// # Errors
    ///
    /// - [`LiveError::Project`] when the project file is missing, malformed
    ///   or invalid.
    /// - [`LiveError::Cook`] when the cache directory cannot be created or an
    ///   existing manifest file cannot be read or parsed.
    /// - [`LiveError::Library`] when an existing manifest references an
    ///   artifact that is missing, corrupt or of the wrong length, or has an
    ///   invalid or duplicate numeric asset id.
    pub fn new(
        project_path: impl AsRef<Path>,
        registry: ImporterRegistry,
    ) -> Result<Self, LiveError> {
        let project_path = project_path.as_ref().to_path_buf();
        let project = ProjectConfig::load(&project_path)?;
        let resolved = project.resolve_paths_for_file(&project_path);
        let database = project.to_database()?;
        let cache = CookCache::open(&resolved.cache)?;
        let manifest = if resolved.manifest.exists() {
            CookManifest::load(&resolved.manifest)?
        } else {
            CookManifest::new()
        };
        let library = RuntimeAssetLibrary::new(&resolved.cache, manifest.clone())?;
        Ok(Self {
            project_path,
            project,
            resolved,
            database,
            registry,
            cache,
            manifest,
            library,
            last_error: None,
        })
    }

    /// The current verified runtime asset library.
    pub fn library(&self) -> &RuntimeAssetLibrary {
        &self.library
    }

    /// The current in-memory manifest (identical to
    /// `library().manifest()`).
    pub fn manifest(&self) -> &CookManifest {
        &self.manifest
    }

    /// The current project configuration.
    pub fn project(&self) -> &ProjectConfig {
        &self.project
    }

    /// The project file path this runtime was constructed with.
    pub fn project_path(&self) -> &Path {
        &self.project_path
    }

    /// The resolved `root`, `manifest` and `cache` paths.
    pub fn paths(&self) -> &ResolvedPaths {
        &self.resolved
    }

    /// The importer registry used for change detection and cooking.
    pub fn registry(&self) -> &ImporterRegistry {
        &self.registry
    }

    /// The cook cache handle for the resolved cache root.
    pub fn cache(&self) -> &CookCache {
        &self.cache
    }

    /// The error recorded by the most recent failed `poll` or
    /// `reload_project`, cleared by the next successful call. An unchanged
    /// project or source tree after a failure is polled again (and fails
    /// again) because change detection re-reads every source on each poll.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Re-reads the project file and applies configuration changes.
    ///
    /// The new configuration is validated, its database is built, its paths
    /// are resolved against the project file directory and its cache
    /// directory is opened before any state changes; on failure the previous
    /// project, database, paths and cache are kept and the error is recorded
    /// in [`LiveProjectRuntime::last_error`]. No asset is cooked by this call:
    /// added, modified or removed assets are handled by the next
    /// [`LiveProjectRuntime::poll`].
    ///
    /// Returns `Ok(true)` when the project configuration differed and was
    /// applied, `Ok(false)` when the file still matches the current
    /// configuration. Missing or invalid project files are errors and keep
    /// the previous state.
    pub fn reload_project(&mut self) -> Result<bool, LiveError> {
        match self.try_reload_project() {
            Ok(changed) => {
                self.last_error = None;
                Ok(changed)
            }
            Err(error) => {
                self.last_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Performs one incremental reload cycle.
    ///
    /// Returns `Ok(None)` when the project configuration and every source are
    /// unchanged (and no asset was removed from the project). Otherwise
    /// re-cooks the changed assets and their dependents, reuses the rest,
    /// verifies and atomically saves the new manifest and swaps the library,
    /// returning the per-GUID [`LiveReport`].
    ///
    /// See the module documentation for the exact ordering and failure
    /// behaviour.
    ///
    /// # Errors
    ///
    /// - [`LiveError::Project`] when the project file can no longer be read
    ///   or its updated configuration is invalid (the previous configuration
    ///   is kept).
    /// - [`LiveError::Cook`] when change detection fails (for example a
    ///   missing source file), an importer fails, the dependency graph is
    ///   invalid or saving the manifest fails. The previous library,
    ///   manifest and on-disk manifest are kept.
    /// - [`LiveError::Library`] when the newly cooked manifest cannot be
    ///   verified against the cache. The previous library, manifest and
    ///   on-disk manifest are kept.
    pub fn poll(&mut self) -> Result<Option<LiveReport>, LiveError> {
        match self.poll_inner() {
            Ok(report) => {
                self.last_error = None;
                Ok(report)
            }
            Err(error) => {
                self.last_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    fn try_reload_project(&mut self) -> Result<bool, LiveError> {
        let loaded = ProjectConfig::load(&self.project_path)?;
        if loaded == self.project {
            return Ok(false);
        }
        let database = loaded.to_database()?;
        let resolved = loaded.resolve_paths_for_file(&self.project_path);
        let cache = CookCache::open(&resolved.cache)?;
        self.project = loaded;
        self.resolved = resolved;
        self.database = database;
        self.cache = cache;
        Ok(true)
    }

    fn poll_inner(&mut self) -> Result<Option<LiveReport>, LiveError> {
        self.try_reload_project()?;
        let changes = detect_changes_with_registry(
            &self.resolved.root,
            &self.database,
            &self.registry,
            &self.manifest,
        )?;
        if changes.added.is_empty() && changes.modified.is_empty() && changes.removed.is_empty() {
            let cache_moved = self.library.cache_root() != self.resolved.cache.as_path();
            if !cache_moved {
                return Ok(None);
            }
        }
        let options = CookOptions::new(&self.resolved.root)?;
        let report: CookReport = cook_with_options(
            &options,
            &self.database,
            &self.registry,
            &self.cache,
            Some(&self.manifest),
        )?;
        let CookReport {
            manifest: new_manifest,
            cooked,
            reused,
            ..
        } = report;
        // Verify the complete replacement library (cache artifacts, numeric
        // ids) before touching the manifest file or the current state.
        let candidate = RuntimeAssetLibrary::new(&self.resolved.cache, new_manifest.clone())?;
        let (added, updated, removed) = diff_manifests(&self.manifest, &new_manifest);
        let mut artifacts_verified: usize = 0;
        let mut total_bytes: u64 = 0;
        for entry in new_manifest.entries() {
            for artifact in &entry.artifacts {
                artifacts_verified = artifacts_verified.saturating_add(1);
                total_bytes = total_bytes.saturating_add(artifact.bytes);
            }
        }
        let reload = ReloadReport {
            added,
            updated,
            removed,
            artifacts_verified,
            total_bytes,
        };
        new_manifest.save(&self.resolved.manifest)?;
        self.library = candidate;
        self.manifest = new_manifest;
        Ok(Some(LiveReport {
            cooked,
            reused,
            changed: changes,
            reload,
            manifest_saved: true,
        }))
    }
}
