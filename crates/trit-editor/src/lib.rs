//! **L3 · editor** — the headless document core behind an editor front end (GUI or CLI).
//!
//! An [`EditorDocument`] owns one [`World`] and its canonical scene text. The caller drives
//! it with integer-millimetre [`EditCommand`]s; every change goes through one representation,
//! the stable scene text from [`World::to_scene_text`], so commands, undo, redo, transactions
//! and the saved baseline always agree.
//!
//! # Guarantees
//!
//! - **Validated before mutation.** Half extents must be `> 0`, box arithmetic is checked, the
//!   zone and target body/static must exist, and a box may not touch more than
//!   [`MAX_BOX_CELLS`] broad-phase cells (an arithmetically valid but enormous box would
//!   otherwise exhaust memory in the world grids). A rejected command returns [`EditorError`]
//!   and leaves the world, the undo stack and the redo stack untouched.
//! - **History.** A successful command whose text actually changes records one edit
//!   (`label`, `before`, `after`) and clears redo. [`EditorDocument::undo`] reloads the world
//!   from `before`, [`EditorDocument::redo`] reloads it from `after`; ids, `next_*` counters
//!   and ticks survive because the text carries them, so commands keep addressing the same
//!   bodies and a redo preserves every id. An edit that would produce text that cannot be
//!   reloaded is rejected before anything is recorded.
//! - **Transactions.** `begin_transaction(label)` captures the current text; commands inside
//!   it are applied immediately but recorded only by [`EditorDocument::commit_transaction`]
//!   as a single undo entry. A commit with no net text change records nothing (and leaves
//!   redo alone). Nested `begin`, `undo`, `redo` and `save` while a transaction is open are
//!   refused with [`EditorError::TransactionActive`] without changing anything.
//!   [`EditorDocument::rollback_transaction`] restores the world, world text and the selection
//!   captured at `begin`. A failed command inside a transaction changes nothing and leaves the
//!   transaction open.
//! - **Selection.** The selection is an editor-side pointer to a live body. After every
//!   command, undo and redo it is checked: if the body is gone it is cleared and reported
//!   (`CommandReport::selection_cleared` / `HistoryReport::selection_cleared`). A selection
//!   that still points at a live body survives undo/redo. A cleared selection is not restored
//!   automatically: undoing a `DespawnBody` brings the body back with the same id (and it can
//!   be selected again), but the user must select it again.
//! - **Files.** [`EditorDocument::open`] parses the file and sets the baseline to the world's
//!   canonical text, so a freshly opened document is clean and re-saving it is byte-stable.
//!   [`EditorDocument::save`] writes the text to a sibling temporary file, fsyncs it and
//!   renames it over the destination. Only after the rename succeeds does the baseline move
//!   to the new text. If the replacement fails (for example a locked destination on Windows,
//!   or a directory in the way), the old file stays in place, the temporary file is removed,
//!   the baseline is unchanged and an error is returned; the caller can reload the old file
//!   or retry.
//!
//! # Out of scope
//!
//! This crate is not a GUI and does not own a frame loop, tick bodies or solve physics; it
//! never validates gameplay or physical plausibility. It is one document around one `World`,
//! plus the generic scene tooling below. Ticking belongs to the layers below, which this
//! crate only reads through [`EditorDocument::world`].
//!
//! # Generic scene documents
//!
//! [`SceneDocument`] provides the same document model around a generic
//! [`trit_scene::Scene`]: [`SceneEditCommand`] edits (spawn, despawn,
//! reparenting, transforms, components, prefab instantiation and capture, scene
//! composition) with the same guarantees for validated mutation, text-based
//! history, transactions, selection reconciliation and atomic files. The
//! world-backed [`EditorDocument`] above is independent and unchanged.
//!
//! # Multi-scene workspaces, merge, references and CLI
//!
//! - [`SceneWorkspace`] stores up to [`MAX_WORKSPACE_SCENES`] named
//!   [`SceneDocument`]s, routes edits, undo/redo and transactions by scene name,
//!   tracks each scene's file path and active flag, and saves one scene or all
//!   scenes atomically (`save`, `save_as`, `save_all`).
//! - [`merge_scenes`] is a deterministic three-way merge of
//!   [`trit_scene::Scene`]s with structured conflicts
//!   ([`MergeConflict`], [`MergePreference`]) and a valid merged scene;
//!   [`diff_scenes`] gives structural change counts, [`scene_patch`] /
//!   [`apply_scene_patch`] expose the `trit-scene` diff/patch model
//!   (`trit-scene-diff 1`) and [`merge_scenes_via_patch`] pairs a merge with the
//!   patch from ours to the merged scene.
//! - [`refs`] scans scenes and workspaces for asset references
//!   ([`AssetRefRules`], [`scan_scene_asset_refs`], [`locate_asset_refs`]) and
//!   resolves them to cooked assets ([`CookedAssetLookup`],
//!   [`resolve_asset_ref`], [`locate_asset_refs_cooked`],
//!   [`locate_asset_refs_for_guid`]).
//! - [`SceneDocument`] can enforce a [`trit_scene::ComponentRegistry`] under a
//!   [`SchemaPolicy`] on creation, commands, undo/redo and rollback;
//!   [`SceneWorkspace`] owns a [`trit_scene::PrefabLibrary`] with
//!   `load_prefabs`/`save_prefabs`/`apply_library_prefab`.
//! - [`script`] parses and replays deterministic `trit-editor-script 1` command
//!   scripts (`parse_script`, [`SceneScript`], [`apply_script`]) with atomic
//!   rollback of the whole document on failure.
//! - [`cli`] is the headless command line (`validate`, `convert`, `diff`,
//!   `merge`, `refs`, `prefab`, `apply-script`, `help`) behind the
//!   `trit-editor` binary: [`cli::run`] returns a [`CliOutcome`] or a
//!   [`CliError`].
//!
//! # Memory
//!
//! History depth is unbounded. Each entry keeps two full scene texts (`before`, `after`) plus
//! a label, and an open transaction keeps its starting text. Many edits on a large world
//! therefore cost proportionally more memory; saving and reopening a document drops history.
//! The caller can also cap cost by calling `save` and reopening periodically.
//!
//! # Example
//!
//! ```
//! use trit_editor::{CommandOutcome, EditCommand, EditorDocument};
//! use trit_world::World;
//!
//! let mut world = World::new(2_000);
//! world.zone_mut(1); // zones are created by the caller before editing
//! let mut doc = EditorDocument::new(world).expect("reloadable world");
//!
//! let report = doc
//!     .execute(EditCommand::SpawnBox {
//!         zone: 1,
//!         center_mm: [0, 100, 0],
//!         half_mm: [100, 100, 100],
//!         velocity_mm_s: [0, 0, 0],
//!         mass: 1,
//!         asset: 0,
//!     })
//!     .expect("valid command");
//! assert_eq!(report.outcome, CommandOutcome::Body(1));
//! assert!(doc.is_dirty());
//!
//! doc.undo().expect("undo the spawn");
//! assert!(!doc.is_dirty());
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod cli;
mod command;
mod error;
mod merge;
mod refs;
mod scene_command;
mod scene_document;
mod scene_error;
mod script;
mod workspace;

pub use cli::{CliError, CliOutcome};
pub use command::{CommandOutcome, CommandReport, EditCommand, Selection, MAX_BOX_CELLS};
pub use error::EditorError;
pub use merge::{
    apply_scene_patch, diff_scenes, merge_scenes, merge_scenes_via_patch, scene_patch,
    MergeConflict, MergeConflictKind, MergeError, MergePreference, SceneDiff,
    SceneMergePatchResult, SceneMergeResult, ScenePatch,
};
pub use refs::{
    canonical_guid_text, locate_asset_refs, locate_asset_refs_cooked, locate_asset_refs_for_guid,
    references_to, resolve_asset_ref, scan_scene_asset_refs, AssetRefRules, AssetRefTarget,
    AssetRefValue, CookedArtifactInfo, CookedAssetLookup, CookedAssetResolution,
    ResolvedWorkspaceAssetRef, SceneAssetRef, WorkspaceAssetRef, DEFAULT_ASSET_COMPONENTS,
};
pub use scene_command::{SceneCommandOutcome, SceneCommandReport, SceneEditCommand};
pub use scene_document::{SceneDocument, SceneDocumentSummary, SceneHistoryReport, SchemaPolicy};
pub use scene_error::SceneDocumentError;
pub use script::{
    apply_script, parse_script, SceneScript, ScriptCommand, ScriptError, ScriptOp, ScriptReport,
    SCRIPT_HEADER,
};
pub use workspace::{
    is_valid_scene_name, SceneWorkspace, WorkspaceEntry, WorkspaceError, WorkspaceSummary,
    MAX_SCENE_NAME_BYTES, MAX_WORKSPACE_SCENES,
};

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_world::World;

use crate::command::{apply, body_in_zone};

/// One undoable edit: label plus the scene text before and after it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Edit {
    label: String,
    before: String,
    after: String,
}

/// An open transaction: start text, label, and selection to restore on rollback.
#[derive(Debug)]
struct Transaction {
    label: String,
    before: String,
    selection_at_begin: Option<Selection>,
}

/// Read-only counts and flags, e.g. for a front end's status bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentSummary {
    /// Zones in the world.
    pub zones: usize,
    /// Bodies across every zone.
    pub bodies: usize,
    /// Static boxes across every zone.
    pub statics: usize,
    /// Tick count carried by the world text (editing never ticks).
    pub ticks: u64,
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
    /// Selected body, if it still exists.
    pub selection: Option<Selection>,
}

/// What an undo or redo changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryReport {
    /// Label of the edit that was reverted or reapplied.
    pub label: String,
    /// Selection cleared because its body no longer exists after the reload.
    pub selection_cleared: Option<Selection>,
}

/// A single editing document: one [`World`], its saved baseline, history and transaction state.
///
/// The world is only reachable immutably through [`EditorDocument::world`]; every mutation
/// goes through [`EditorDocument::execute`] so history cannot be bypassed.
#[derive(Debug)]
pub struct EditorDocument {
    world: World,
    saved: String,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    transaction: Option<Transaction>,
    selection: Option<Selection>,
}

impl EditorDocument {
    /// Wrap `world` in a clean document whose baseline is the world's canonical scene text.
    ///
    /// The world is kept as given (it is not ticked or rebuilt). It is rejected with
    /// [`EditorError::Scene`] if its text cannot be reloaded, because history could not
    /// restore it; for example a zone `0` or an overflowing body box.
    pub fn new(world: World) -> Result<Self, EditorError> {
        let saved = world.to_scene_text();
        World::from_scene_text(&saved).map_err(EditorError::Scene)?;
        Ok(Self {
            world,
            saved,
            undo: Vec::new(),
            redo: Vec::new(),
            transaction: None,
            selection: None,
        })
    }

    /// Open a scene file as a clean document.
    ///
    /// The file is parsed with [`World::from_scene_text`]; the baseline is the parsed world's
    /// canonical text (not the raw bytes), so comments or older formatting in the file do not
    /// make the document dirty, and the next [`EditorDocument::save`] writes stable text.
    /// History and selection start empty.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EditorError> {
        let text = fs::read_to_string(path).map_err(EditorError::Io)?;
        let world = World::from_scene_text(&text).map_err(EditorError::Scene)?;
        let saved = world.to_scene_text();
        Ok(Self {
            world,
            saved,
            undo: Vec::new(),
            redo: Vec::new(),
            transaction: None,
            selection: None,
        })
    }

    /// Atomically save the current scene text and make it the new baseline.
    ///
    /// The text is written to a uniquely named temporary file in the destination's directory,
    /// fsynced, then renamed over `path` (on Unix the parent directory is fsynced too, best
    /// effort). The baseline moves only after the rename succeeds.
    ///
    /// On failure the old destination file is left untouched, the temporary file is removed,
    /// the baseline is unchanged and [`EditorError::Io`] is returned. On Windows replacing a
    /// locked or read-only destination fails this way deterministically; the caller can reload
    /// the old file or retry later. Refused with [`EditorError::TransactionActive`] while a
    /// transaction is open.
    pub fn save(&mut self, path: impl AsRef<Path>) -> Result<(), EditorError> {
        if self.transaction.is_some() {
            return Err(EditorError::TransactionActive);
        }
        let text = self.world.to_scene_text();
        replace_file_atomically(path.as_ref(), &text).map_err(EditorError::Io)?;
        self.saved = text;
        Ok(())
    }

    /// Read-only access to the world (never a mutable reference, so history cannot be bypassed).
    pub fn world(&self) -> &World {
        &self.world
    }

    /// Current canonical scene text of the world.
    pub fn scene_text(&self) -> String {
        self.world.to_scene_text()
    }

    /// Scene text of the last successful save or open (the baseline `is_dirty` compares against).
    pub fn saved_text(&self) -> &str {
        &self.saved
    }

    /// Whether the current text differs from the saved baseline.
    ///
    /// Undoing back to the saved text makes this `false` again, even if the undo went past
    /// that point and forward again.
    pub fn is_dirty(&self) -> bool {
        self.world.to_scene_text() != self.saved
    }

    /// Counts and flags summarising the document.
    pub fn summary(&self) -> DocumentSummary {
        DocumentSummary {
            zones: self.world.zones().len(),
            bodies: self.world.body_count(),
            statics: self
                .world
                .zones()
                .iter()
                .map(|zone| zone.statics().len())
                .sum(),
            ticks: self.world.ticks(),
            dirty: self.is_dirty(),
            can_undo: !self.undo.is_empty(),
            can_redo: !self.redo.is_empty(),
            undo_depth: self.undo.len(),
            redo_depth: self.redo.len(),
            in_transaction: self.transaction.is_some(),
            selection: self.selection,
        }
    }

    /// Currently selected body, if any.
    pub fn selection(&self) -> Option<Selection> {
        self.selection
    }

    /// Select the body `id` in `zone`; fails without changing the old selection if it is absent.
    pub fn select(&mut self, zone: u64, id: u64) -> Result<(), EditorError> {
        body_in_zone(&self.world, zone, id)?;
        self.selection = Some(Selection { zone, body: id });
        Ok(())
    }

    /// Clear the selection, returning what was selected.
    pub fn clear_selection(&mut self) -> Option<Selection> {
        self.selection.take()
    }

    /// Execute one command.
    ///
    /// Outside a transaction the command becomes one history entry if the text changed (and
    /// clears redo); a command that leaves the text unchanged records nothing and leaves redo
    /// alone. Inside a transaction the command is applied immediately and recorded by
    /// [`EditorDocument::commit_transaction`]. A rejected command returns an error and leaves
    /// the world, history and selection untouched.
    pub fn execute(&mut self, command: EditCommand) -> Result<CommandReport, EditorError> {
        let before = self.world.to_scene_text();
        let outcome = match apply(&mut self.world, &command) {
            Ok(outcome) => outcome,
            Err(error) => {
                self.restore_if_changed(&before)?;
                return Err(error);
            }
        };
        let after = self.world.to_scene_text();
        if let Err(error) = World::from_scene_text(&after) {
            // Defensive: never keep text that history could not reload.
            self.restore_if_changed(&before)?;
            return Err(EditorError::Scene(error));
        }
        if self.transaction.is_none() && after != before {
            self.undo.push(Edit {
                label: command.label().to_string(),
                before,
                after,
            });
            self.redo.clear();
        }
        let selection_cleared = self.reconcile_selection();
        Ok(CommandReport {
            outcome,
            selection_cleared,
        })
    }

    /// Open a transaction with a label; its commands become one undo entry on commit.
    ///
    /// Refused with [`EditorError::TransactionActive`] if a transaction is already open.
    pub fn begin_transaction(&mut self, label: impl Into<String>) -> Result<(), EditorError> {
        if self.transaction.is_some() {
            return Err(EditorError::TransactionActive);
        }
        self.transaction = Some(Transaction {
            label: label.into(),
            before: self.world.to_scene_text(),
            selection_at_begin: self.selection,
        });
        Ok(())
    }

    /// Close the open transaction, recording one undo entry if the text changed.
    ///
    /// Returns the recorded label, or `None` when the transaction produced no net text change
    /// (nothing is recorded and redo is left untouched). Refused with
    /// [`EditorError::NoActiveTransaction`] if none is open.
    pub fn commit_transaction(&mut self) -> Result<Option<String>, EditorError> {
        let transaction = self
            .transaction
            .take()
            .ok_or(EditorError::NoActiveTransaction)?;
        let after = self.world.to_scene_text();
        if after == transaction.before {
            return Ok(None);
        }
        let label = transaction.label;
        self.undo.push(Edit {
            label: label.clone(),
            before: transaction.before,
            after,
        });
        self.redo.clear();
        Ok(Some(label))
    }

    /// Close the open transaction and restore the world and selection from its start.
    ///
    /// Undo/redo stacks are untouched. Refused with [`EditorError::NoActiveTransaction`] if
    /// none is open.
    pub fn rollback_transaction(&mut self) -> Result<(), EditorError> {
        let transaction = self
            .transaction
            .as_ref()
            .ok_or(EditorError::NoActiveTransaction)?;
        let restored = World::from_scene_text(&transaction.before).map_err(EditorError::Scene)?;
        let transaction = self.transaction.take().expect("checked above");
        self.world = restored;
        self.selection = transaction.selection_at_begin;
        self.reconcile_selection();
        Ok(())
    }

    /// Undo the most recent edit by reloading the world from its `before` text.
    ///
    /// Refused with [`EditorError::TransactionActive`] while a transaction is open and with
    /// [`EditorError::NothingToUndo`] on an empty stack.
    pub fn undo(&mut self) -> Result<HistoryReport, EditorError> {
        if self.transaction.is_some() {
            return Err(EditorError::TransactionActive);
        }
        let edit = self.undo.pop().ok_or(EditorError::NothingToUndo)?;
        match World::from_scene_text(&edit.before) {
            Ok(world) => {
                self.world = world;
                let label = edit.label.clone();
                self.redo.push(edit);
                let selection_cleared = self.reconcile_selection();
                Ok(HistoryReport {
                    label,
                    selection_cleared,
                })
            }
            Err(error) => {
                self.undo.push(edit);
                Err(EditorError::Scene(error))
            }
        }
    }

    /// Redo the most recently undone edit by reloading the world from its `after` text.
    ///
    /// Refused with [`EditorError::TransactionActive`] while a transaction is open and with
    /// [`EditorError::NothingToRedo`] on an empty stack.
    pub fn redo(&mut self) -> Result<HistoryReport, EditorError> {
        if self.transaction.is_some() {
            return Err(EditorError::TransactionActive);
        }
        let edit = self.redo.pop().ok_or(EditorError::NothingToRedo)?;
        match World::from_scene_text(&edit.after) {
            Ok(world) => {
                self.world = world;
                let label = edit.label.clone();
                self.undo.push(edit);
                let selection_cleared = self.reconcile_selection();
                Ok(HistoryReport {
                    label,
                    selection_cleared,
                })
            }
            Err(error) => {
                self.redo.push(edit);
                Err(EditorError::Scene(error))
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

    /// Label of the edit that [`EditorDocument::undo`] would revert.
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|edit| edit.label.as_str())
    }

    /// Label of the edit that [`EditorDocument::redo`] would reapply.
    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|edit| edit.label.as_str())
    }

    /// Reload `before` when a failed command somehow changed the world, so rejection is total.
    fn restore_if_changed(&mut self, before: &str) -> Result<(), EditorError> {
        if self.world.to_scene_text() != before {
            self.world = World::from_scene_text(before).map_err(EditorError::Scene)?;
        }
        Ok(())
    }

    /// Clear the selection if its body no longer exists; report what was cleared.
    fn reconcile_selection(&mut self) -> Option<Selection> {
        let selected = self.selection?;
        let alive = self
            .world
            .zone(selected.zone)
            .and_then(|zone| zone.body(selected.body))
            .is_some();
        if alive {
            None
        } else {
            self.selection = None;
            Some(selected)
        }
    }
}

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// Removes a staged temp file unless the rename consumed it.
struct StageFile(Option<PathBuf>);

impl StageFile {
    fn keep(&mut self) {
        self.0 = None;
    }
}

impl Drop for StageFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Stage in the destination's directory, fsync, then rename over `path`.
///
/// A failed write or rename removes the stage and never truncates `path`.
pub(crate) fn replace_file_atomically(path: &Path, text: &str) -> io::Result<()> {
    let Some(name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "save destination needs a file name",
        ));
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for _ in 0..64 {
        let mut stage_name = OsString::from(".");
        stage_name.push(name);
        stage_name.push(format!(
            ".editor-{}-{}.tmp",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
        ));
        let stage_path = parent.join(stage_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let mut stage = StageFile(Some(stage_path.clone()));
        let written = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        written.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "write of staged file {} failed (destination untouched): {error}",
                    stage_path.display()
                ),
            )
        })?;
        if let Err(error) = fs::rename(&stage_path, path) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "atomic replace of {} failed (old destination kept): {error}",
                    path.display()
                ),
            ));
        }
        stage.keep();
        sync_parent_dir(parent);
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "temporary save names are exhausted",
    ))
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) {
    // Best effort: the file contents are already fsynced and renamed.
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}
