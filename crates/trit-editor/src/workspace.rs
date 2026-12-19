//! Multi-scene workspace: named scene documents with routed editing and batch saving.
//!
//! A [`SceneWorkspace`] owns up to [`MAX_WORKSPACE_SCENES`] [`SceneDocument`]s
//! keyed by validated scene names. Every document keeps its own history,
//! transaction state, selection and saved baseline; the workspace only routes
//! operations by name, remembers each scene's file path and tracks which scene
//! is active.
//!
//! Editing is routed by scene name ([`SceneWorkspace::apply`],
//! [`SceneWorkspace::undo`], ...), so a command on one scene can never touch
//! another scene's history. The documents are also reachable immutably through
//! [`SceneWorkspace::scene`]; [`SceneWorkspace::scene_mut`] and
//! [`SceneWorkspace::active_scene_mut`] expose a document for direct calls, but
//! mutations still go through [`SceneDocument`]'s own validated, history-tracked
//! API (there is no way to mutate a scene behind its document's back). Routed
//! Routed methods are preferred because they name the target scene explicitly.
//!
//! # Prefab library
//!
//! A workspace also owns one [`PrefabLibrary`] (empty by default) that can be
//! loaded from and saved to `trit-prefab-lib 1` files
//! ([`SceneWorkspace::load_prefabs`], [`SceneWorkspace::save_prefabs`]).
//! [`SceneWorkspace::apply_library_prefab`] resolves a prefab name in that
//! library and applies it to a scene as an ordinary
//! [`SceneEditCommand::InstantiatePrefab`] under the undo label
//! `instantiate-library-prefab`.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use trit_scene::{ComponentRegistry, EntityId, Prefab, PrefabLibrary, SceneError, Transform};

use crate::scene_document::SceneDocument;
use crate::scene_error::SceneDocumentError;
use crate::{SceneCommandReport, SceneEditCommand, SceneHistoryReport};

/// Maximum number of scenes one workspace can hold.
pub const MAX_WORKSPACE_SCENES: usize = 64;

/// Maximum scene-name length in bytes.
pub const MAX_SCENE_NAME_BYTES: usize = 64;

/// Why a workspace operation was rejected.
///
/// A rejected operation leaves the workspace unchanged: no scene is added,
/// removed, renamed or saved, no path is recorded and no document is touched.
#[derive(Debug)]
pub enum WorkspaceError {
    /// A scene file could not be read or atomically written.
    Io(io::Error),
    /// A scene command, capture or reload failed validation.
    Scene(SceneError),
    /// A scene name breaks the 1..=64 byte `[a-z0-9_.-]` rule.
    Name(String),
    /// No scene with this name exists in the workspace.
    UnknownScene(String),
    /// A scene with this name already exists.
    Duplicate(String),
    /// The workspace already holds [`MAX_WORKSPACE_SCENES`] scenes.
    Limit {
        /// The configured scene limit.
        limit: usize,
    },
    /// `save` was called without a path argument and the scene has no recorded path.
    NoPath(String),
    /// `apply_active` was called while no scene is active (the workspace is empty).
    NoActiveScene,
    /// The workspace prefab library has no prefab with this name.
    UnknownPrefab(String),
    /// A document-level operation was refused (open transaction, empty history stack).
    Document(SceneDocumentError),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "workspace file: {error}"),
            Self::Scene(error) => write!(f, "scene: {error}"),
            Self::Name(name) => write!(
                f,
                "invalid scene name {name:?} (expected 1..={MAX_SCENE_NAME_BYTES} bytes of [a-z0-9_.-])"
            ),
            Self::UnknownScene(name) => write!(f, "scene {name:?} does not exist"),
            Self::Duplicate(name) => write!(f, "scene {name:?} already exists"),
            Self::Limit { limit } => write!(f, "workspace scene limit of {limit} reached"),
            Self::NoPath(name) => write!(f, "scene {name:?} has no file path"),
            Self::NoActiveScene => write!(f, "no active scene"),
            Self::UnknownPrefab(name) => {
                write!(f, "prefab {name:?} does not exist in the workspace prefab library")
            }
            Self::Document(error) => write!(f, "scene document: {error}"),
        }
    }
}

impl std::error::Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Scene(error) => Some(error),
            Self::Document(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SceneDocumentError> for WorkspaceError {
    fn from(error: SceneDocumentError) -> Self {
        match error {
            SceneDocumentError::Io(error) => Self::Io(error),
            SceneDocumentError::Scene(error) => Self::Scene(error),
            other => Self::Document(other),
        }
    }
}

impl From<SceneError> for WorkspaceError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<io::Error> for WorkspaceError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// One workspace scene: its document and the file path it was opened from or last saved to.
///
/// The saved baseline is owned by the document (`SceneDocument::saved_text` and
/// `SceneDocument::is_dirty`); `path` is only the routing record used by
/// [`SceneWorkspace::save`] when no explicit path is given.
#[derive(Debug)]
pub struct WorkspaceEntry {
    /// The scene document.
    pub document: SceneDocument,
    /// File the scene was opened from or last saved to, if any.
    pub path: Option<PathBuf>,
}

/// Read-only counts and flags summarising a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSummary {
    /// Number of scenes in the workspace.
    pub scenes: usize,
    /// Number of scenes whose current text differs from their saved baseline.
    pub dirty_scenes: usize,
    /// Total live entities across every scene.
    pub entities: usize,
    /// Total components across every scene.
    pub components: usize,
    /// Name of the active scene, if any.
    pub active: Option<String>,
}

/// A set of named [`SceneDocument`]s that remember their paths and route edits by name.
///
/// Scene names are 1..=64 bytes of ASCII `[a-z0-9_.-]`. Up to
/// [`MAX_WORKSPACE_SCENES`] scenes may be stored. Scenes are ordered by name.
/// The first scene inserted or opened becomes active; removing the active scene
/// activates the lexicographically first remaining scene (or none when the
/// workspace becomes empty); renaming the active scene keeps it active.
///
/// # Example
///
/// ```
/// use trit_editor::{SceneDocument, SceneEditCommand, SceneWorkspace};
/// use trit_scene::{Scene, Transform};
///
/// let mut workspace = SceneWorkspace::new();
/// workspace
///     .insert_scene("main", SceneDocument::new(Scene::new()).unwrap())
///     .unwrap();
/// workspace
///     .insert_scene("menu", SceneDocument::new(Scene::new()).unwrap())
///     .unwrap();
/// assert_eq!(workspace.scene_names(), vec!["main", "menu"]);
/// assert_eq!(workspace.active_name(), Some("main"));
///
/// workspace
///     .apply(
///         "menu",
///         SceneEditCommand::Spawn {
///             name: Some("title".to_owned()),
///             parent: None,
///             transform: Some(Transform::from_translation([0, 10, 0])),
///         },
///     )
///     .unwrap();
/// assert!(workspace.dirty("menu").unwrap());
/// assert!(!workspace.dirty("main").unwrap());
/// workspace.undo("menu").unwrap();
/// assert!(!workspace.is_any_dirty());
/// ```
#[derive(Debug, Default)]
pub struct SceneWorkspace {
    scenes: BTreeMap<String, WorkspaceEntry>,
    active: Option<String>,
    prefab_library: PrefabLibrary,
}

impl SceneWorkspace {
    /// Create an empty workspace with no active scene.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert `document` under `name`, becoming active when it is the first scene.
    ///
    /// Fails without inserting when `name` is invalid ([`WorkspaceError::Name`]),
    /// already present ([`WorkspaceError::Duplicate`]) or the workspace is full
    /// ([`WorkspaceError::Limit`]). The inserted scene has no recorded path.
    pub fn insert_scene(
        &mut self,
        name: impl Into<String>,
        document: SceneDocument,
    ) -> Result<(), WorkspaceError> {
        let name = name.into();
        self.check_new_name(&name)?;
        self.scenes.insert(
            name.clone(),
            WorkspaceEntry {
                document,
                path: None,
            },
        );
        if self.active.is_none() {
            self.active = Some(name);
        }
        Ok(())
    }

    /// Open a scene file and insert it under `name`, recording its path.
    ///
    /// The name is validated and checked against duplicates and the limit
    /// before the file is read. [`SceneDocument::open`] parses the file; on any
    /// failure nothing is inserted and the workspace is unchanged. The opened
    /// scene becomes active when it is the first scene.
    pub fn open_scene(
        &mut self,
        name: impl Into<String>,
        path: impl AsRef<Path>,
    ) -> Result<(), WorkspaceError> {
        self.open_scene_inner(name.into(), path.as_ref(), None)
    }

    /// Open a scene file validated against `registry` and insert it under
    /// `name`, recording its path.
    ///
    /// Like [`SceneWorkspace::open_scene`], using
    /// [`SceneDocument::open_with_registry`] (default
    /// [`crate::SchemaPolicy::allow_unknown`]). A scene violating the registry
    /// is rejected with [`WorkspaceError::Document`] wrapping
    /// [`SceneDocumentError::Schema`] and nothing is inserted.
    pub fn open_scene_with_registry(
        &mut self,
        name: impl Into<String>,
        path: impl AsRef<Path>,
        registry: ComponentRegistry,
    ) -> Result<(), WorkspaceError> {
        self.open_scene_inner(name.into(), path.as_ref(), Some(registry))
    }

    fn open_scene_inner(
        &mut self,
        name: String,
        path: &Path,
        registry: Option<ComponentRegistry>,
    ) -> Result<(), WorkspaceError> {
        self.check_new_name(&name)?;
        let document = match registry {
            Some(registry) => SceneDocument::open_with_registry(path, registry)?,
            None => SceneDocument::open(path)?,
        };
        self.scenes.insert(
            name.clone(),
            WorkspaceEntry {
                document,
                path: Some(path.to_path_buf()),
            },
        );
        if self.active.is_none() {
            self.active = Some(name);
        }
        Ok(())
    }

    /// Reload an existing scene `name` from `path` and record `path` as its file.
    ///
    /// The file is parsed before the existing document is replaced, so a
    /// missing or malformed file leaves the scene, its history and its recorded
    /// path untouched. History and selection restart empty (like a fresh open)
    /// and the active scene is unchanged. Fails with
    /// [`WorkspaceError::UnknownScene`] when `name` is not in the workspace.
    pub fn open_existing(
        &mut self,
        name: &str,
        path: impl AsRef<Path>,
    ) -> Result<(), WorkspaceError> {
        if !self.scenes.contains_key(name) {
            return Err(WorkspaceError::UnknownScene(name.to_owned()));
        }
        let document = SceneDocument::open(path.as_ref())?;
        let entry = self
            .scenes
            .get_mut(name)
            .expect("presence checked before opening");
        entry.document = document;
        entry.path = Some(path.as_ref().to_path_buf());
        Ok(())
    }

    /// Remove the scene `name` and return its document.
    ///
    /// If `name` was active, the lexicographically first remaining scene becomes
    /// active (or none when the workspace becomes empty). Fails with
    /// [`WorkspaceError::UnknownScene`] when `name` does not exist.
    pub fn remove_scene(&mut self, name: &str) -> Result<SceneDocument, WorkspaceError> {
        let entry = self
            .scenes
            .remove(name)
            .ok_or_else(|| WorkspaceError::UnknownScene(name.to_owned()))?;
        if self.active.as_deref() == Some(name) {
            self.active = self.scenes.keys().next().cloned();
        }
        Ok(entry.document)
    }

    /// Rename the scene `old` to `new`, keeping its document, path and active status.
    ///
    /// Fails without changing anything when `old` does not exist
    /// ([`WorkspaceError::UnknownScene`]), `new` is not a valid scene name
    /// ([`WorkspaceError::Name`]) or `new` already exists
    /// ([`WorkspaceError::Duplicate`], including `new == old`).
    pub fn rename_scene(&mut self, old: &str, new: &str) -> Result<(), WorkspaceError> {
        if !self.scenes.contains_key(old) {
            return Err(WorkspaceError::UnknownScene(old.to_owned()));
        }
        validate_scene_name(new)?;
        if self.scenes.contains_key(new) {
            return Err(WorkspaceError::Duplicate(new.to_owned()));
        }
        let entry = self.scenes.remove(old).expect("presence checked above");
        self.scenes.insert(new.to_owned(), entry);
        if self.active.as_deref() == Some(old) {
            self.active = Some(new.to_owned());
        }
        Ok(())
    }

    /// Whether the workspace contains a scene named `name`.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.scenes.contains_key(name)
    }

    /// Read-only access to the scene document `name`.
    #[must_use]
    pub fn scene(&self, name: &str) -> Option<&SceneDocument> {
        self.scenes.get(name).map(|entry| &entry.document)
    }

    /// Direct mutable access to the scene document `name`.
    ///
    /// Every mutation still goes through [`SceneDocument`]'s validated,
    /// history-tracked API (the inner scene is never exposed mutably), so
    /// history cannot be bypassed; routed methods such as
    /// [`SceneWorkspace::apply`] are preferred because they name the target
    /// scene explicitly.
    pub fn scene_mut(&mut self, name: &str) -> Option<&mut SceneDocument> {
        self.scenes.get_mut(name).map(|entry| &mut entry.document)
    }

    /// The entry (document and recorded path) of scene `name`.
    #[must_use]
    pub fn entry(&self, name: &str) -> Option<&WorkspaceEntry> {
        self.scenes.get(name)
    }

    /// Recorded file path of scene `name`, if any.
    #[must_use]
    pub fn path(&self, name: &str) -> Option<&Path> {
        self.scenes
            .get(name)
            .and_then(|entry| entry.path.as_deref())
    }

    /// Scene names in sorted (lexicographic) order.
    #[must_use]
    pub fn scene_names(&self) -> Vec<&str> {
        self.scenes.keys().map(String::as_str).collect()
    }

    /// Number of scenes in the workspace.
    #[must_use]
    pub fn len(&self) -> usize {
        self.scenes.len()
    }

    /// Whether the workspace has no scenes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.scenes.is_empty()
    }

    /// Name of the active scene, if any.
    #[must_use]
    pub fn active_name(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// The active scene document, if any.
    #[must_use]
    pub fn active_scene(&self) -> Option<&SceneDocument> {
        self.active.as_deref().and_then(|name| self.scene(name))
    }

    /// Direct mutable access to the active scene document, if any.
    ///
    /// The same contract as [`SceneWorkspace::scene_mut`] applies: mutations
    /// still go through the document's validated, history-tracked API, and the
    /// routed methods are preferred.
    pub fn active_scene_mut(&mut self) -> Option<&mut SceneDocument> {
        let name = self.active.clone()?;
        self.scene_mut(&name)
    }

    /// Make `name` the active scene.
    ///
    /// Fails with [`WorkspaceError::UnknownScene`] without changing the active
    /// scene when `name` does not exist.
    pub fn set_active(&mut self, name: &str) -> Result<(), WorkspaceError> {
        if !self.scenes.contains_key(name) {
            return Err(WorkspaceError::UnknownScene(name.to_owned()));
        }
        self.active = Some(name.to_owned());
        Ok(())
    }

    /// Apply `command` to scene `name` using [`SceneEditCommand::label`] as its undo label.
    ///
    /// Routing by name means only that scene's document and history change;
    /// other scenes are untouched and the active scene does not change.
    pub fn apply(
        &mut self,
        name: &str,
        command: SceneEditCommand,
    ) -> Result<SceneCommandReport, WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.apply(command)?)
    }

    /// Apply `command` to scene `name` under an explicit history `label`.
    pub fn apply_labeled(
        &mut self,
        name: &str,
        label: impl Into<String>,
        command: SceneEditCommand,
    ) -> Result<SceneCommandReport, WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.apply_labeled(label, command)?)
    }

    /// Apply `command` to the active scene.
    ///
    /// Fails with [`WorkspaceError::NoActiveScene`] when the workspace is empty.
    pub fn apply_active(
        &mut self,
        command: SceneEditCommand,
    ) -> Result<SceneCommandReport, WorkspaceError> {
        let name = self.active.clone().ok_or(WorkspaceError::NoActiveScene)?;
        self.apply(&name, command)
    }

    /// Instantiate the library prefab `prefab_name` into scene `scene_name`.
    ///
    /// The prefab is looked up in the workspace's [`PrefabLibrary`] and applied
    /// as [`SceneEditCommand::InstantiatePrefab`] under the undo label
    /// `instantiate-library-prefab`, so all document guarantees (validation,
    /// schema enforcement, history, rollback on failure) apply. `parent` is the
    /// optional parent entity in the target scene and `root_local_override`
    /// replaces the instantiated root's local `transform` when present.
    ///
    /// Fails with [`WorkspaceError::UnknownScene`] when `scene_name` does not
    /// exist, [`WorkspaceError::UnknownPrefab`] when `prefab_name` is not in
    /// the workspace prefab library (nothing is mutated in either case), and
    /// propagates document errors (for example a missing parent entity or a
    /// schema violation) after the document restored its backup.
    pub fn apply_library_prefab(
        &mut self,
        scene_name: &str,
        prefab_name: &str,
        parent: Option<EntityId>,
        root_local_override: Option<Transform>,
    ) -> Result<SceneCommandReport, WorkspaceError> {
        if !self.scenes.contains_key(scene_name) {
            return Err(WorkspaceError::UnknownScene(scene_name.to_owned()));
        }
        let prefab = self
            .prefab_library
            .get(prefab_name)
            .ok_or_else(|| WorkspaceError::UnknownPrefab(prefab_name.to_owned()))?
            .clone();
        let command = SceneEditCommand::InstantiatePrefab {
            prefab,
            parent,
            root_local_override,
        };
        self.apply_labeled(scene_name, "instantiate-library-prefab", command)
    }

    /// Attach `registry` to the document of scene `name`, validating its scene.
    ///
    /// Uses [`SceneDocument::set_registry`]; a scene violating the registry is
    /// rejected with [`WorkspaceError::Document`] wrapping
    /// [`SceneDocumentError::Schema`] and the document keeps its previous
    /// registry. Fails with [`WorkspaceError::UnknownScene`] when `name` does
    /// not exist.
    pub fn set_registry_for(
        &mut self,
        name: &str,
        registry: ComponentRegistry,
    ) -> Result<(), WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.set_registry(registry)?)
    }

    /// The workspace prefab library (empty by default).
    #[must_use]
    pub fn prefab_library(&self) -> &PrefabLibrary {
        &self.prefab_library
    }

    /// Mutable access to the workspace prefab library.
    ///
    /// Every prefab inserted through [`PrefabLibrary`] is validated by that
    /// type; saved baselines and scene histories are unaffected.
    pub fn prefab_library_mut(&mut self) -> &mut PrefabLibrary {
        &mut self.prefab_library
    }

    /// Replace the workspace prefab library with the contents of `path`.
    ///
    /// The file is loaded with [`PrefabLibrary::load`] (`trit-prefab-lib 1`,
    /// strict parsing). On any failure the existing library is unchanged and
    /// the error is returned as [`WorkspaceError::Scene`].
    pub fn load_prefabs(&mut self, path: impl AsRef<Path>) -> Result<(), WorkspaceError> {
        let library = PrefabLibrary::load(path.as_ref()).map_err(WorkspaceError::Scene)?;
        self.prefab_library = library;
        Ok(())
    }

    /// Atomically save the workspace prefab library to `path`.
    ///
    /// Uses [`PrefabLibrary::save`] (`trit-prefab-lib 1`); on failure the file
    /// is left untouched and the error is returned as [`WorkspaceError::Scene`].
    pub fn save_prefabs(&mut self, path: impl AsRef<Path>) -> Result<(), WorkspaceError> {
        self.prefab_library
            .save(path.as_ref())
            .map_err(WorkspaceError::Scene)
    }

    /// Undo the most recent edit of scene `name`.
    pub fn undo(&mut self, name: &str) -> Result<SceneHistoryReport, WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.undo()?)
    }

    /// Redo the most recently undone edit of scene `name`.
    pub fn redo(&mut self, name: &str) -> Result<SceneHistoryReport, WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.redo()?)
    }

    /// Open a transaction on scene `name`; its commands become one undo entry on commit.
    pub fn begin_transaction(
        &mut self,
        name: &str,
        label: impl Into<String>,
    ) -> Result<(), WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.begin_transaction(label)?)
    }

    /// Commit the open transaction of scene `name`, returning its label when text changed.
    pub fn commit_transaction(&mut self, name: &str) -> Result<Option<String>, WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.commit_transaction()?)
    }

    /// Roll back the open transaction of scene `name`.
    pub fn rollback_transaction(&mut self, name: &str) -> Result<(), WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.rollback_transaction()?)
    }

    /// Select the live entity `entity` in scene `name`.
    pub fn select(&mut self, name: &str, entity: EntityId) -> Result<(), WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.select(entity)?)
    }

    /// Clear the selection of scene `name`, returning what was selected.
    pub fn clear_selection(&mut self, name: &str) -> Result<Option<EntityId>, WorkspaceError> {
        let document = self.document_mut(name)?;
        Ok(document.clear_selection())
    }

    /// Capture `root` and its descendants in scene `name` as a prefab without editing it.
    pub fn capture_prefab(
        &self,
        name: &str,
        root: EntityId,
        prefab_name: &str,
    ) -> Result<Prefab, WorkspaceError> {
        let document = self
            .scene(name)
            .ok_or_else(|| WorkspaceError::UnknownScene(name.to_owned()))?;
        Ok(document.capture_prefab(root, prefab_name)?)
    }

    /// Whether scene `name` differs from its saved baseline.
    ///
    /// Fails with [`WorkspaceError::UnknownScene`] when `name` does not exist.
    pub fn dirty(&self, name: &str) -> Result<bool, WorkspaceError> {
        let document = self
            .scene(name)
            .ok_or_else(|| WorkspaceError::UnknownScene(name.to_owned()))?;
        Ok(document.is_dirty())
    }

    /// Whether any scene differs from its saved baseline.
    #[must_use]
    pub fn is_any_dirty(&self) -> bool {
        self.scenes.values().any(|entry| entry.document.is_dirty())
    }

    /// Save scene `name` and return the path that was written.
    ///
    /// An explicit `path` is used and recorded; with `path == None` the path
    /// recorded from an earlier open or save is reused, and when neither exists
    /// the call fails with [`WorkspaceError::NoPath`] without touching anything.
    /// The write is atomic and the document's baseline moves only after the
    /// rename succeeds (see [`SceneDocument::save`]); on failure the recorded
    /// path and the baseline are unchanged.
    pub fn save(&mut self, name: &str, path: Option<&Path>) -> Result<PathBuf, WorkspaceError> {
        let entry = self
            .scenes
            .get_mut(name)
            .ok_or_else(|| WorkspaceError::UnknownScene(name.to_owned()))?;
        let target = match path {
            Some(path) => path.to_path_buf(),
            None => entry
                .path
                .clone()
                .ok_or_else(|| WorkspaceError::NoPath(name.to_owned()))?,
        };
        entry.document.save(&target)?;
        entry.path = Some(target.clone());
        Ok(target)
    }

    /// Save scene `name` to `path`, recording it as the scene's file.
    ///
    /// Equivalent to [`SceneWorkspace::save`] with an explicit path.
    pub fn save_as(&mut self, name: &str, path: impl AsRef<Path>) -> Result<(), WorkspaceError> {
        self.save(name, Some(path.as_ref()))?;
        Ok(())
    }

    /// Save every scene to its recorded path, in sorted scene-name order.
    ///
    /// Stops at the first failure and returns its error; scenes saved before
    /// the failure stay saved (their files and baselines have already moved),
    /// and later scenes are not attempted. A scene without a recorded path
    /// fails with [`WorkspaceError::NoPath`] when it is reached. Each individual
    /// save is atomic, so a failed write never corrupts an existing file.
    pub fn save_all(&mut self) -> Result<Vec<(String, PathBuf)>, WorkspaceError> {
        let names: Vec<String> = self.scenes.keys().cloned().collect();
        let mut saved = Vec::with_capacity(names.len());
        for name in names {
            let path = self.save(&name, None)?;
            saved.push((name, path));
        }
        Ok(saved)
    }

    /// Counts and flags summarising the workspace.
    #[must_use]
    pub fn summary(&self) -> WorkspaceSummary {
        let mut dirty_scenes = 0usize;
        let mut entities = 0usize;
        let mut components = 0usize;
        for entry in self.scenes.values() {
            let summary = entry.document.summary();
            if summary.dirty {
                dirty_scenes += 1;
            }
            entities += summary.entities;
            components += summary.components;
        }
        WorkspaceSummary {
            scenes: self.scenes.len(),
            dirty_scenes,
            entities,
            components,
            active: self.active.clone(),
        }
    }

    /// Validate a candidate new scene name against validity, duplicates and the limit.
    fn check_new_name(&self, name: &str) -> Result<(), WorkspaceError> {
        validate_scene_name(name)?;
        if self.scenes.contains_key(name) {
            return Err(WorkspaceError::Duplicate(name.to_owned()));
        }
        if self.scenes.len() >= MAX_WORKSPACE_SCENES {
            return Err(WorkspaceError::Limit {
                limit: MAX_WORKSPACE_SCENES,
            });
        }
        Ok(())
    }

    /// The document of scene `name`, or [`WorkspaceError::UnknownScene`].
    fn document_mut(&mut self, name: &str) -> Result<&mut SceneDocument, WorkspaceError> {
        self.scenes
            .get_mut(name)
            .map(|entry| &mut entry.document)
            .ok_or_else(|| WorkspaceError::UnknownScene(name.to_owned()))
    }
}

/// Scene names are 1..=64 bytes of ASCII lowercase letters, digits, `_`, `-` or `.`.
fn validate_scene_name(name: &str) -> Result<(), WorkspaceError> {
    if is_valid_scene_name(name) {
        Ok(())
    } else {
        Err(WorkspaceError::Name(name.to_owned()))
    }
}

/// Whether `name` satisfies the scene-name rule: 1 to 64 bytes of ASCII
/// lowercase letters, digits, `_`, `-` or `.`.
#[must_use]
pub fn is_valid_scene_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SCENE_NAME_BYTES
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-' | b'.')
        })
}
