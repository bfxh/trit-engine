//! Generic [`Scene`] editing document: commands, undo/redo, transactions,
//! selection, optional component-schema enforcement and atomic file
//! persistence.
//!
//! [`SceneDocument`] wraps one [`Scene`] in the same document model as
//! [`crate::EditorDocument`], but for the generic `trit-scene` data model.
//!
//! # Component schemas
//!
//! A document may carry an optional [`trit_scene::ComponentRegistry`]. When one
//! is attached, every scene the document holds is validated against it under a
//! [`SchemaPolicy`] (by default unknown components are allowed and only
//! registered components are checked; [`SchemaPolicy::strict`] also rejects
//! unknown component names):
//!
//! - [`SceneDocument::new_with_registry`] / [`SceneDocument::open_with_registry`]
//!   validate the initial scene and fail with [`SceneDocumentError::Schema`]
//!   without creating a document when it violates the registry.
//! - [`SceneDocument::apply`] / [`SceneDocument::apply_labeled`] validate the
//!   resulting scene before committing: a schema violation restores the exact
//!   backup (no id consumed, no event, no history entry, no dirty change, no
//!   selection change) and returns [`SceneDocumentError::Schema`].
//! - [`SceneDocument::undo`] / [`SceneDocument::redo`] validate the restored
//!   scene before installing it; an offending history entry is put back on its
//!   stack and the document is unchanged.
//! - [`SceneDocument::rollback_transaction`] validates the restored scene
//!   before closing the transaction; on failure the transaction stays open.
//! - [`SceneDocument::set_registry`] / [`SceneDocument::with_registry`] validate
//!   the current scene before installing a registry (on failure the previous
//!   registry stays in place), and [`SceneDocument::set_schema_policy`] does the
//!   same for a policy change. History is never rewritten or cleared: every
//!   restored state is revalidated under the registry and policy active at that
//!   moment.
//!
//! Without a registry the document behaves exactly as before. A registry can be
//! removed again with [`SceneDocument::clear_registry`].

use std::fs;
use std::path::Path;

use trit_scene::{ComponentRegistry, EntityId, Prefab, Scene, SceneError};

use super::replace_file_atomically;
use crate::scene_command::{apply, SceneCommandReport, SceneEditCommand};
use crate::scene_error::SceneDocumentError;

/// How an attached [`ComponentRegistry`] treats components without a schema.
///
/// The default is `allow_unknown: true`: known components are validated
/// against their schema and unknown components are accepted. With
/// `allow_unknown: false` (see [`SchemaPolicy::strict`]) an unknown component is
/// reported as [`trit_scene::SchemaError::Unregistered`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchemaPolicy {
    /// Whether components without a registered schema are allowed.
    pub allow_unknown: bool,
}

impl SchemaPolicy {
    /// Policy allowing unknown components (the default).
    #[must_use]
    pub const fn allow_unknown() -> Self {
        Self {
            allow_unknown: true,
        }
    }

    /// Policy rejecting any component without a registered schema.
    #[must_use]
    pub const fn strict() -> Self {
        Self {
            allow_unknown: false,
        }
    }
}

impl Default for SchemaPolicy {
    fn default() -> Self {
        Self::allow_unknown()
    }
}

/// One undoable scene edit: label plus canonical scene text before and after it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SceneEdit {
    label: String,
    before: String,
    after: String,
}

/// An open transaction: start text, label and selection captured at begin.
#[derive(Clone, Debug)]
struct SceneTransaction {
    label: String,
    before: String,
    selection_at_begin: Option<EntityId>,
}

/// Read-only counts and flags summarising a [`SceneDocument`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneDocumentSummary {
    /// Live entities in the scene.
    pub entities: usize,
    /// Entities without a parent.
    pub roots: usize,
    /// Total components across every live entity.
    pub components: usize,
    /// Whether the current text differs from the saved baseline.
    pub dirty: bool,
    /// Whether an undo entry exists.
    pub can_undo: bool,
    /// Whether a redo entry exists.
    pub can_redo: bool,
    /// Entries on the undo stack.
    pub undo_depth: usize,
    /// Entries on the redo stack.
    pub redo_depth: usize,
    /// Whether a transaction is open.
    pub in_transaction: bool,
    /// Selected entity, if it still exists.
    pub selection: Option<EntityId>,
}

/// What an undo or redo changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneHistoryReport {
    /// Label of the edit that was reverted or reapplied.
    pub label: String,
    /// Previously selected entity cleared because it no longer exists.
    pub selection_cleared: Option<EntityId>,
}

/// A single generic scene editing document: one [`Scene`], its saved baseline,
/// history, transaction state, selection and optional component registry.
///
/// The scene is only reachable immutably through [`SceneDocument::scene`];
/// every mutation goes through [`SceneDocument::apply`] so history cannot be
/// bypassed. Cloning a document copies the scene, baseline, history,
/// transaction, selection, registry and schema policy; script replay uses this
/// to roll back a failed script atomically.
///
/// # Example
///
/// ```
/// use trit_editor::{SceneCommandOutcome, SceneDocument, SceneEditCommand};
/// use trit_scene::{Scene, Transform};
///
/// let mut doc = SceneDocument::new(Scene::new()).expect("empty scene is reloadable");
/// let report = doc
///     .apply(SceneEditCommand::Spawn {
///         name: Some("root".to_owned()),
///         parent: None,
///         transform: Some(Transform::from_translation([1, 2, 3])),
///     })
///     .expect("valid spawn");
/// let SceneCommandOutcome::Entity(id) = report.outcome else {
///     panic!("spawn returns the new entity id");
/// };
/// assert_eq!(doc.scene().name(id), Some("root"));
/// assert!(doc.is_dirty());
///
/// doc.undo().expect("undo the spawn");
/// assert!(doc.scene().is_empty());
/// assert!(!doc.is_dirty());
/// ```
#[derive(Clone, Debug)]
pub struct SceneDocument {
    scene: Scene,
    saved: String,
    undo: Vec<SceneEdit>,
    redo: Vec<SceneEdit>,
    transaction: Option<SceneTransaction>,
    selection: Option<EntityId>,
    registry: Option<ComponentRegistry>,
    policy: SchemaPolicy,
}

impl SceneDocument {
    /// Wrap `scene` in a clean document whose baseline is the scene's canonical text.
    ///
    /// The scene is kept as given (including its limits, events and next id).
    /// It is rejected with [`SceneDocumentError::Scene`] if its canonical text
    /// exceeds the text limit or cannot be reloaded with [`Scene::from_text`],
    /// because history could not restore it.
    pub fn new(scene: Scene) -> Result<Self, SceneDocumentError> {
        Self::build(scene, None, SchemaPolicy::default())
    }

    /// Wrap `scene` in a clean document validated against `registry`.
    ///
    /// The scene is rejected with [`SceneDocumentError::Schema`] when it
    /// violates `registry` under the default policy
    /// ([`SchemaPolicy::allow_unknown`]: registered components are validated,
    /// unknown components are allowed). Use
    /// [`SceneDocument::new_with_registry_policy`] to choose a strict policy.
    pub fn new_with_registry(
        scene: Scene,
        registry: ComponentRegistry,
    ) -> Result<Self, SceneDocumentError> {
        Self::new_with_registry_policy(scene, registry, SchemaPolicy::default())
    }

    /// Wrap `scene` in a clean document validated against `registry` under
    /// `policy`.
    ///
    /// The initial scene is validated before the document is created: any
    /// violation is returned as [`SceneDocumentError::Schema`] and no document
    /// is produced.
    pub fn new_with_registry_policy(
        scene: Scene,
        registry: ComponentRegistry,
        policy: SchemaPolicy,
    ) -> Result<Self, SceneDocumentError> {
        Self::build(scene, Some(registry), policy)
    }

    /// Open a scene file as a clean document.
    ///
    /// The file is parsed with [`Scene::from_text`]; the baseline is the parsed
    /// scene's canonical text (not the raw bytes), so formatting differences do
    /// not make the document dirty and the next [`SceneDocument::save`] writes
    /// stable text. History and selection start empty.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SceneDocumentError> {
        let text = fs::read_to_string(path).map_err(SceneDocumentError::Io)?;
        let scene = Scene::from_text(&text).map_err(SceneDocumentError::Scene)?;
        Self::build(scene, None, SchemaPolicy::default())
    }

    /// Open a scene file as a clean document validated against `registry`.
    ///
    /// Like [`SceneDocument::open`], then the parsed scene is validated under
    /// the default policy ([`SchemaPolicy::allow_unknown`]). A file whose scene
    /// violates the registry is rejected with [`SceneDocumentError::Schema`].
    pub fn open_with_registry(
        path: impl AsRef<Path>,
        registry: ComponentRegistry,
    ) -> Result<Self, SceneDocumentError> {
        Self::open_with_registry_policy(path, registry, SchemaPolicy::default())
    }

    /// Open a scene file as a clean document validated against `registry`
    /// under `policy`.
    ///
    /// The file is read and parsed first, then validated; any failure leaves no
    /// document behind and returns [`SceneDocumentError::Io`],
    /// [`SceneDocumentError::Scene`] or [`SceneDocumentError::Schema`].
    pub fn open_with_registry_policy(
        path: impl AsRef<Path>,
        registry: ComponentRegistry,
        policy: SchemaPolicy,
    ) -> Result<Self, SceneDocumentError> {
        let text = fs::read_to_string(path).map_err(SceneDocumentError::Io)?;
        let scene = Scene::from_text(&text).map_err(SceneDocumentError::Scene)?;
        Self::build(scene, Some(registry), policy)
    }

    /// Build a document, checking canonical reloadability and the schema.
    fn build(
        scene: Scene,
        registry: Option<ComponentRegistry>,
        policy: SchemaPolicy,
    ) -> Result<Self, SceneDocumentError> {
        let saved = scene.try_to_text().map_err(SceneDocumentError::Scene)?;
        Scene::from_text(&saved).map_err(SceneDocumentError::Scene)?;
        if let Some(registry) = &registry {
            registry
                .validate_scene(&scene, policy.allow_unknown)
                .map_err(SceneDocumentError::Schema)?;
        }
        Ok(Self {
            scene,
            saved,
            undo: Vec::new(),
            redo: Vec::new(),
            transaction: None,
            selection: None,
            registry,
            policy,
        })
    }

    /// The attached component registry, if any.
    pub fn registry(&self) -> Option<&ComponentRegistry> {
        self.registry.as_ref()
    }

    /// The schema policy used when a registry is attached.
    pub fn schema_policy(&self) -> SchemaPolicy {
        self.policy
    }

    /// Attach `registry` to this document after validating the current scene.
    ///
    /// The current scene is validated against `registry` under the document's
    /// policy first. On failure the document (including any previously attached
    /// registry) is unchanged and [`SceneDocumentError::Schema`] is returned.
    /// History is not cleared or rewritten; [`SceneDocument::undo`] and
    /// [`SceneDocument::redo`] revalidate every restored scene against the
    /// registry active at that time.
    pub fn set_registry(&mut self, registry: ComponentRegistry) -> Result<(), SceneDocumentError> {
        registry
            .validate_scene(&self.scene, self.policy.allow_unknown)
            .map_err(SceneDocumentError::Schema)?;
        self.registry = Some(registry);
        Ok(())
    }

    /// Builder form of [`SceneDocument::set_registry`]: consumes and returns
    /// the document, or returns [`SceneDocumentError::Schema`] when the current
    /// scene violates `registry`.
    pub fn with_registry(
        mut self,
        registry: ComponentRegistry,
    ) -> Result<Self, SceneDocumentError> {
        self.set_registry(registry)?;
        Ok(self)
    }

    /// Detach and return the component registry, if one was attached.
    ///
    /// The scene, history and policy are untouched; subsequent mutations are
    /// no longer schema-validated.
    pub fn clear_registry(&mut self) -> Option<ComponentRegistry> {
        self.registry.take()
    }

    /// Replace the schema policy after validating the current scene.
    ///
    /// When a registry is attached the current scene is validated under
    /// `policy` first; on failure the old policy and scene are unchanged and
    /// [`SceneDocumentError::Schema`] is returned. Without a registry the
    /// policy is simply stored.
    pub fn set_schema_policy(&mut self, policy: SchemaPolicy) -> Result<(), SceneDocumentError> {
        if let Some(registry) = &self.registry {
            registry
                .validate_scene(&self.scene, policy.allow_unknown)
                .map_err(SceneDocumentError::Schema)?;
        }
        self.policy = policy;
        Ok(())
    }

    /// Validate `scene` against the attached registry and policy, if any.
    fn validate_schema(&self, scene: &Scene) -> Result<(), SceneDocumentError> {
        match &self.registry {
            Some(registry) => registry
                .validate_scene(scene, self.policy.allow_unknown)
                .map_err(SceneDocumentError::Schema),
            None => Ok(()),
        }
    }

    /// Atomically save the current scene text and make it the new baseline.
    ///
    /// The text is checked against the text limit with [`Scene::try_to_text`],
    /// written to a uniquely named temporary file in the destination's
    /// directory, fsynced, then renamed over `path`. The baseline moves only
    /// after the rename succeeds.
    ///
    /// On failure the old destination file is left untouched, the temporary
    /// file is removed, the baseline is unchanged and [`SceneDocumentError::Io`]
    /// (or [`SceneDocumentError::Scene`] for a text-limit failure) is returned.
    /// Refused with [`SceneDocumentError::TransactionActive`] while a
    /// transaction is open.
    pub fn save(&mut self, path: impl AsRef<Path>) -> Result<(), SceneDocumentError> {
        if self.transaction.is_some() {
            return Err(SceneDocumentError::TransactionActive);
        }
        let text = self
            .scene
            .try_to_text()
            .map_err(SceneDocumentError::Scene)?;
        replace_file_atomically(path.as_ref(), &text).map_err(SceneDocumentError::Io)?;
        self.saved = text;
        Ok(())
    }

    /// Read-only access to the scene (never a mutable reference, so history cannot be bypassed).
    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Current canonical scene text.
    pub fn scene_text(&self) -> String {
        self.scene.to_text()
    }

    /// Scene text of the last successful save or open (the baseline `is_dirty` compares against).
    pub fn saved_text(&self) -> &str {
        &self.saved
    }

    /// Whether the current text differs from the saved baseline.
    ///
    /// Undoing back to the saved text makes this `false` again, even if the
    /// undo went past that point and forward again.
    pub fn is_dirty(&self) -> bool {
        self.scene.to_text() != self.saved
    }

    /// Counts and flags summarising the document.
    pub fn summary(&self) -> SceneDocumentSummary {
        SceneDocumentSummary {
            entities: self.scene.len(),
            roots: self.scene.roots().len(),
            components: self
                .scene
                .iter_entities()
                .map(|entity| entity.components().len())
                .sum(),
            dirty: self.is_dirty(),
            can_undo: !self.undo.is_empty(),
            can_redo: !self.redo.is_empty(),
            undo_depth: self.undo.len(),
            redo_depth: self.redo.len(),
            in_transaction: self.transaction.is_some(),
            selection: self.selection,
        }
    }

    /// Currently selected entity, if any.
    pub fn selection(&self) -> Option<EntityId> {
        self.selection
    }

    /// Select the live entity `entity`; fails without changing the old
    /// selection if it does not exist.
    pub fn select(&mut self, entity: EntityId) -> Result<(), SceneDocumentError> {
        if !self.scene.contains(entity) {
            return Err(SceneDocumentError::Scene(SceneError::EntityNotFound(
                entity,
            )));
        }
        self.selection = Some(entity);
        Ok(())
    }

    /// Clear the selection, returning what was selected.
    pub fn clear_selection(&mut self) -> Option<EntityId> {
        self.selection.take()
    }

    /// Execute one command using [`SceneEditCommand::label`] as its undo label.
    ///
    /// See [`SceneDocument::apply_labeled`] for the full contract.
    pub fn apply(
        &mut self,
        command: SceneEditCommand,
    ) -> Result<SceneCommandReport, SceneDocumentError> {
        let label = command.label();
        self.apply_labeled(label, command)
    }

    /// Execute one command under an explicit history `label`.
    ///
    /// The whole scene (entities, next id, event queue and dropped-event count,
    /// limits) is backed up before applying. Any failure restores that backup
    /// exactly, so a rejected command consumes no id, changes no text or event
    /// and leaves the history, transaction state and selection untouched. On
    /// success the new canonical text must reload with [`Scene::from_text`],
    /// otherwise the backup is restored and the error returned. Outside a
    /// transaction a command whose text actually changes records one undo entry
    /// and clears redo; a command leaving the text identical records nothing
    /// and leaves redo alone. Inside a transaction commands are applied
    /// immediately and recorded only by [`SceneDocument::commit_transaction`].
    /// After every successful command the selection is reconciled: a selected
    /// entity that no longer exists is cleared and reported.
    ///
    /// When a [`trit_scene::ComponentRegistry`] is attached, the resulting
    /// scene is validated under the document's [`SchemaPolicy`] before it is
    /// committed. A schema violation restores the backup exactly (no undo
    /// entry, no dirty change, no event, no consumed id, no selection change)
    /// and returns [`SceneDocumentError::Schema`].
    pub fn apply_labeled(
        &mut self,
        label: impl Into<String>,
        command: SceneEditCommand,
    ) -> Result<SceneCommandReport, SceneDocumentError> {
        let backup = self.scene.clone();
        let before = backup.to_text();
        let outcome = match apply(&mut self.scene, &command) {
            Ok(outcome) => outcome,
            Err(error) => {
                self.scene = backup;
                return Err(SceneDocumentError::Scene(error));
            }
        };
        let after = match self.scene.try_to_text() {
            Ok(text) => text,
            Err(error) => {
                self.scene = backup;
                return Err(SceneDocumentError::Scene(error));
            }
        };
        if let Err(error) = Scene::from_text(&after) {
            // Defensive: never keep text that history could not reload.
            self.scene = backup;
            return Err(SceneDocumentError::Scene(error));
        }
        if let Err(error) = self.validate_schema(&self.scene) {
            self.scene = backup;
            return Err(error);
        }
        if self.transaction.is_none() && after != before {
            self.undo.push(SceneEdit {
                label: label.into(),
                before,
                after,
            });
            self.redo.clear();
        }
        let selection_cleared = self.reconcile_selection();
        Ok(SceneCommandReport {
            outcome,
            selection_cleared,
        })
    }

    /// Open a transaction with a label; its commands become one undo entry on commit.
    ///
    /// Captures the current text and selection. Refused with
    /// [`SceneDocumentError::TransactionActive`] if a transaction is already open.
    pub fn begin_transaction(
        &mut self,
        label: impl Into<String>,
    ) -> Result<(), SceneDocumentError> {
        if self.transaction.is_some() {
            return Err(SceneDocumentError::TransactionActive);
        }
        self.transaction = Some(SceneTransaction {
            label: label.into(),
            before: self.scene.to_text(),
            selection_at_begin: self.selection,
        });
        Ok(())
    }

    /// Close the open transaction, recording one undo entry if the text changed.
    ///
    /// Returns the recorded label, or `None` when the transaction produced no
    /// net text change (nothing is recorded and redo is left untouched).
    /// Refused with [`SceneDocumentError::NoActiveTransaction`] if none is open.
    pub fn commit_transaction(&mut self) -> Result<Option<String>, SceneDocumentError> {
        let transaction = self
            .transaction
            .take()
            .ok_or(SceneDocumentError::NoActiveTransaction)?;
        let after = self.scene.to_text();
        if after == transaction.before {
            return Ok(None);
        }
        let label = transaction.label;
        self.undo.push(SceneEdit {
            label: label.clone(),
            before: transaction.before,
            after,
        });
        self.redo.clear();
        Ok(Some(label))
    }

    /// Close the open transaction and restore the scene text and selection from its start.
    ///
    /// The scene is reloaded from the text captured at
    /// [`SceneDocument::begin_transaction`]; undo/redo stacks are untouched.
    /// When a component registry is attached the restored scene is validated
    /// first; a failure leaves the transaction open and the document unchanged.
    /// Refused with [`SceneDocumentError::NoActiveTransaction`] if none is open.
    pub fn rollback_transaction(&mut self) -> Result<(), SceneDocumentError> {
        let restored = {
            let transaction = self
                .transaction
                .as_ref()
                .ok_or(SceneDocumentError::NoActiveTransaction)?;
            Scene::from_text(&transaction.before).map_err(SceneDocumentError::Scene)?
        };
        self.validate_schema(&restored)?;
        let transaction = self.transaction.take().expect("checked above");
        self.scene = restored;
        self.selection = transaction.selection_at_begin;
        self.reconcile_selection();
        Ok(())
    }

    /// Undo the most recent edit by reloading the scene from its `before` text.
    ///
    /// Refused with [`SceneDocumentError::TransactionActive`] while a
    /// transaction is open and with [`SceneDocumentError::NothingToUndo`] on an
    /// empty stack. If the reload fails the entry is put back and the error
    /// returned. On success the selection is reconciled. When a component
    /// registry is attached the restored scene is validated first; a violation
    /// puts the entry back on the undo stack, leaves the document untouched
    /// and returns [`SceneDocumentError::Schema`].
    pub fn undo(&mut self) -> Result<SceneHistoryReport, SceneDocumentError> {
        if self.transaction.is_some() {
            return Err(SceneDocumentError::TransactionActive);
        }
        let edit = self.undo.pop().ok_or(SceneDocumentError::NothingToUndo)?;
        match Scene::from_text(&edit.before) {
            Ok(scene) => {
                if let Err(error) = self.validate_schema(&scene) {
                    self.undo.push(edit);
                    return Err(error);
                }
                self.scene = scene;
                let label = edit.label.clone();
                self.redo.push(edit);
                let selection_cleared = self.reconcile_selection();
                Ok(SceneHistoryReport {
                    label,
                    selection_cleared,
                })
            }
            Err(error) => {
                self.undo.push(edit);
                Err(SceneDocumentError::Scene(error))
            }
        }
    }

    /// Redo the most recently undone edit by reloading the scene from its `after` text.
    ///
    /// Refused with [`SceneDocumentError::TransactionActive`] while a
    /// transaction is open and with [`SceneDocumentError::NothingToRedo`] on an
    /// empty stack. If the reload fails the entry is put back and the error
    /// returned. On success the selection is reconciled. When a component
    /// registry is attached the restored scene is validated first; a violation
    /// puts the entry back on the redo stack, leaves the document untouched
    /// and returns [`SceneDocumentError::Schema`].
    pub fn redo(&mut self) -> Result<SceneHistoryReport, SceneDocumentError> {
        if self.transaction.is_some() {
            return Err(SceneDocumentError::TransactionActive);
        }
        let edit = self.redo.pop().ok_or(SceneDocumentError::NothingToRedo)?;
        match Scene::from_text(&edit.after) {
            Ok(scene) => {
                if let Err(error) = self.validate_schema(&scene) {
                    self.redo.push(edit);
                    return Err(error);
                }
                self.scene = scene;
                let label = edit.label.clone();
                self.undo.push(edit);
                let selection_cleared = self.reconcile_selection();
                Ok(SceneHistoryReport {
                    label,
                    selection_cleared,
                })
            }
            Err(error) => {
                self.redo.push(edit);
                Err(SceneDocumentError::Scene(error))
            }
        }
    }

    /// Whether a transaction is open.
    pub fn in_transaction(&self) -> bool {
        self.transaction.is_some()
    }

    /// Label of the open transaction, if any.
    pub fn transaction_label(&self) -> Option<&str> {
        self.transaction.as_ref().map(|tx| tx.label.as_str())
    }

    /// Whether an undo entry exists.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Whether a redo entry exists.
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Number of undo entries.
    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }

    /// Number of redo entries.
    pub fn redo_depth(&self) -> usize {
        self.redo.len()
    }

    /// Label of the edit that [`SceneDocument::undo`] would revert.
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|edit| edit.label.as_str())
    }

    /// Label of the edit that [`SceneDocument::redo`] would reapply.
    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|edit| edit.label.as_str())
    }

    /// Capture `root` and its descendants as a prefab without mutating the document.
    pub fn capture_prefab(&self, root: EntityId, name: &str) -> Result<Prefab, SceneError> {
        Prefab::capture(&self.scene, root, name)
    }

    /// Clear the selection if its entity no longer exists; report what was cleared.
    fn reconcile_selection(&mut self) -> Option<EntityId> {
        let selected = self.selection?;
        if self.scene.contains(selected) {
            None
        } else {
            self.selection = None;
            Some(selected)
        }
    }
}
