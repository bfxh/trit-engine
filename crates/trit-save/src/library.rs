//! The save library: slots, metadata, generation rotation, listing and restore.
//!
//! # Layout
//!
//! ```text
//! <root>/<slot>/<16-digit generation>.sav     one immutable save file
//! ```
//!
//! `save` picks `max(existing numeric generations) + 1`, creates the file with
//! `create_new` (never replacing or renaming anything that already exists),
//! writes it, flushes it and calls `sync_all` before reporting success. A crash
//! that leaves a partial newest generation therefore never damages an older
//! one: `load` walks the generations from the highest number down and falls
//! back to the newest one that validates.
//!
//! # Rotation and `prune_deferred`
//!
//! After a successful write, `save` retains the highest
//! [`SaveLibrary::max_generations`] numeric generation files of the slot (plus
//! the generation it just wrote) and deletes the rest. Only entries whose names
//! match the exact `16 digits + .sav` grammar are ever deleted; unrelated files,
//! malformed names and orphaned temporary files are left alone.
//!
//! Pruning is best-effort and happens *after* the new generation is durable.
//! If deleting an old generation fails, the save is still reported as `Ok`: the
//! receipt says so with `prune_deferred = true` and lists whatever was removed
//! in `pruned`. The next successful save to the slot tries again. A prune
//! failure is never turned into an `Err`, because callers would retry a save
//! that already succeeded and create yet another generation.
//!
//! # Concurrency
//!
//! A `SaveLibrary` holds only its root path and limit, so `&self` methods can
//! be called from several threads or processes. There are no locks and no
//! shared mutable state; safety comes from `create_new`: two concurrent saves
//! of the same slot race for the same number, one wins and the other retries
//! with the next number, so neither overwrites the other. `load` and `list`
//! only read. Rotation is computed from a fresh directory listing and always
//! spares the generation being saved; under concurrent writers a slot may
//! briefly hold more than `max_generations` files, and with
//! `max_generations == 1` one writer's rotation can remove another writer's
//! newly written generation. Keep `max_generations` at least at the number of
//! concurrent writers (or serialize saves) when several writers share a slot.
//!
//! # What is deliberately not defended
//!
//! Symbolic links, directory junctions and an untrusted writer that modifies
//! the library while it is being used are outside the model. Slot names and
//! file names are strictly validated, and `delete_slot` refuses anything that
//! is not a real directory, but the library does not resolve or reject links
//! placed inside its own tree by someone else.
//!
//! # Durability boundary
//!
//! Generation files are written in place (no staging rename, so there is no
//! replace step that could clobber a previous generation) and their contents
//! are flushed and synced with `sync_all`. The directory entry itself is not
//! fsynced; on a power loss right after `save` returns, the file may be absent
//! on some file systems, in which case the previous generation is still intact.

use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use trit_runtime::{GameState, Runtime, RuntimeCheckpoint};

use crate::error::SaveError;
use crate::format::{self, Entry};
use crate::slot::{
    generation_file_name, list_generation_files, normalize_label, prune_generation_files,
    validate_slot,
};
use crate::{MAX_GENERATION, MAX_GENERATIONS, MAX_SAVE_BYTES};

/// Persistent metadata of one saved generation.
///
/// These are the values written into the file header and cross-checked against
/// the payload when the file is read; they describe the save itself, not the
/// outcome of an operation. `SaveReceipt` is the operation result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveMeta {
    /// Trimmed user-facing label.
    pub label: String,
    /// Checkpoint's `next_tick()`: the simulation tick that runs next after a
    /// restore (not the number of ticks already completed).
    pub tick: u64,
    /// Checkpoint's `next_frame()`: the frame id that is issued next.
    pub next_frame: u64,
    /// Game state captured by the checkpoint.
    pub state: GameState,
    /// Number of attached scenes captured by the checkpoint.
    pub scenes: usize,
    /// Slot-local generation number; also the number in the file name.
    pub generation: u64,
    /// Size of the whole `.sav` file in bytes.
    pub bytes: u64,
}

/// What one successful [`SaveLibrary::save`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveReceipt {
    /// Slot the save was written to.
    pub slot: String,
    /// Generation number assigned to the new file.
    pub generation: u64,
    /// Size of the new `.sav` file in bytes.
    pub bytes: u64,
    /// Full path of the new `.sav` file.
    pub path: PathBuf,
    /// Older generations this call removed, in ascending order.
    ///
    /// Empty when nothing needed pruning or when every removal failed (the
    /// latter is reported by `prune_deferred`).
    pub pruned: Vec<u64>,
    /// `true` when at least one old generation should have been pruned but
    /// could not be removed (or the slot directory could not be re-listed).
    ///
    /// The new generation is complete, synced and loadable regardless; the
    /// next successful save to the slot will retry the cleanup.
    pub prune_deferred: bool,
}

/// A loaded, fully validated save.
#[derive(Clone, Debug)]
pub struct LoadedSave {
    /// Parsed and validated checkpoint, ready for restoration.
    pub checkpoint: RuntimeCheckpoint,
    /// Metadata stored with the file, cross-checked against `checkpoint`.
    pub meta: SaveMeta,
    /// Generation that was loaded; equals `meta.generation`.
    pub generation: u64,
    /// `true` when at least one higher-numbered generation was ignored because
    /// it was corrupt or unreadable.
    pub recovered_from_corrupt: bool,
    /// The ignored generations, newest first; empty when the newest file was
    /// valid.
    pub ignored_corrupt_generations: Vec<u64>,
}

/// Summary of one slot directory, as returned by [`SaveLibrary::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotSummary {
    /// Slot name (the directory name).
    pub slot: String,
    /// Lowest generation number among the numeric `16 digits.sav` entries on
    /// disk, valid or not; `None` when the slot has no numeric entry.
    pub oldest_generation: Option<u64>,
    /// Highest generation number among the numeric `16 digits.sav` entries on
    /// disk, valid or not; `None` when the slot has no numeric entry.
    pub newest_generation: Option<u64>,
    /// How many numeric entries validated completely.
    pub valid_generations: usize,
    /// How many numeric entries failed to read or validate.
    pub corrupt_files: usize,
    /// Metadata of the highest valid generation, if any.
    pub latest: Option<SaveMeta>,
    /// `true` when at least one corrupt numeric entry is newer than `latest`
    /// (or there is no valid generation at all but there are corrupt ones),
    /// which means [`SaveLibrary::load`] would report a recovery.
    pub has_corrupt_newer: bool,
}

/// A user-level library of multi-generation save slots under one root.
///
/// See the [module documentation](self) for the layout, file format, rotation,
/// corruption fallback and concurrency model.
#[derive(Clone, Debug)]
pub struct SaveLibrary {
    root: PathBuf,
    max_generations: usize,
}

impl SaveLibrary {
    /// Open a library rooted at `root` that retains `max_generations`
    /// generations per slot.
    ///
    /// `max_generations` must be in `1..=MAX_GENERATIONS` (32); anything else
    /// returns [`SaveError::InvalidMaxGenerations`]. `root` may not exist yet:
    /// it is created lazily by the first [`SaveLibrary::save`], and `new`
    /// itself never touches the disk. If `root` exists it must be a directory;
    /// an existing file returns [`SaveError::RootNotDirectory`]. An empty path
    /// returns [`SaveError::Io`] with `InvalidInput`.
    ///
    /// No threads, handles or UI are created; the value is just a path and a
    /// limit.
    pub fn new(root: impl Into<PathBuf>, max_generations: usize) -> Result<Self, SaveError> {
        if max_generations == 0 || max_generations > MAX_GENERATIONS {
            return Err(SaveError::InvalidMaxGenerations(max_generations));
        }
        let root = root.into();
        if root.as_os_str().is_empty() {
            return Err(SaveError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "save root path is empty",
            )));
        }
        match fs::metadata(&root) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(SaveError::RootNotDirectory(root)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(SaveError::Io(error)),
        }
        Ok(Self {
            root,
            max_generations,
        })
    }

    /// Root directory of the library (it may not exist until the first save).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Number of generations retained per slot.
    pub fn max_generations(&self) -> usize {
        self.max_generations
    }

    /// Save `checkpoint` as a new generation of `slot`.
    ///
    /// Order of work:
    ///
    /// 1. Validate `slot` ([`SaveError::InvalidSlot`]) and `label`
    ///    ([`SaveError::InvalidLabel`]). The label is trimmed and the trimmed
    ///    text is stored. Nothing on disk is touched on failure.
    /// 2. Serialize the checkpoint and prove it is restorable by parsing the
    ///    text back with `RuntimeCheckpoint::from_text`
    ///    ([`SaveError::Checkpoint`]); the stored payload is the canonical text
    ///    of that parsed checkpoint. The encoded size is checked against
    ///    [`MAX_SAVE_BYTES`] ([`SaveError::TooLarge`]) before any directory is
    ///    created.
    /// 3. Create `<root>/<slot>` if needed and pick
    ///    `generation = highest numeric .sav present + 1` (a corrupt file or a
    ///    numeric-named directory counts; malformed names do not). If the
    ///    number is already taken by a concurrent save, the next number is
    ///    tried; if the 16-digit space is exhausted,
    ///    [`SaveError::GenerationExhausted`] is returned.
    /// 4. Create the file with `create_new`, write, flush and `sync_all`. On a
    ///    write error the partial file is removed best-effort and
    ///    [`SaveError::Io`] is returned; existing generations are never
    ///    modified.
    /// 5. Prune old generations best-effort (see the module docs) and return
    ///    the [`SaveReceipt`].
    ///
    /// A generation number is never reused while a numeric file with that
    /// number is still present, valid or not. Deleting a lower generation
    /// (manually or by rotation) does not create a hole to be filled: the next
    /// save continues above the highest remaining number. If the highest file
    /// itself is removed externally, its number can be assigned again, since
    /// the numbering is derived from the directory contents.
    pub fn save(
        &self,
        slot: &str,
        checkpoint: &RuntimeCheckpoint,
        label: &str,
    ) -> Result<SaveReceipt, SaveError> {
        validate_slot(slot)?;
        let label = normalize_label(label)?;

        let text = checkpoint.to_text();
        let verified = RuntimeCheckpoint::from_text(&text).map_err(SaveError::Checkpoint)?;
        let payload = verified.to_text();

        let slot_dir = self.root.join(slot);
        // Peek at the slot without creating anything, so an oversize checkpoint
        // or a malformed slot path cannot leave a new directory behind.
        let existing = match list_generation_files(&slot_dir) {
            Ok(files) => files,
            Err(SaveError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let highest = existing.first().map(|file| file.generation);
        let mut generation = next_generation(slot, highest)?;
        let mut container = format::encode(&Entry {
            slot,
            generation,
            label: &label,
            checkpoint: &verified,
            payload: &payload,
        })?;

        fs::create_dir_all(&slot_dir)?;

        let (mut file, path, bytes) = loop {
            let path = slot_dir.join(generation_file_name(generation));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => break (file, path, container.len() as u64),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // Another writer took this number; move on to the next one.
                    generation = next_generation(slot, Some(generation))?;
                    container = format::encode(&Entry {
                        slot,
                        generation,
                        label: &label,
                        checkpoint: &verified,
                        payload: &payload,
                    })?;
                }
                Err(error) => return Err(SaveError::Io(error)),
            }
        };

        let written = file
            .write_all(&container)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written {
            // Best-effort cleanup of our own half-written file. If this fails
            // too, the partial file is simply a corrupt newest generation and
            // load falls back to the previous one.
            let _ = fs::remove_file(&path);
            return Err(SaveError::Io(error));
        }
        drop(container);

        let (pruned, prune_deferred) = self.prune(&slot_dir, generation);
        Ok(SaveReceipt {
            slot: slot.to_owned(),
            generation,
            bytes,
            path,
            pruned,
            prune_deferred,
        })
    }

    /// Load the newest valid generation of `slot`, without modifying anything.
    ///
    /// Numeric generation files are examined from the highest number down. The
    /// first one that reads completely and passes every check (header, digest,
    /// metadata, location agreement, payload re-parse) is returned. Numeric
    /// entries above it that fail are listed in
    /// [`LoadedSave::ignored_corrupt_generations`] and set
    /// [`LoadedSave::recovered_from_corrupt`]. Corrupt entries *below* the
    /// returned generation are not examined and not reported.
    ///
    /// A numeric entry that is larger than [`MAX_SAVE_BYTES`] is rejected from
    /// its metadata alone and never read into memory. An entry that cannot be
    /// opened or read is treated like a corrupt one. An entry that disappears
    /// between listing and reading (a concurrent `delete_slot`) is skipped
    /// without being counted as corruption.
    ///
    /// Returns [`SaveError::NotFound`] when the slot directory does not exist
    /// or holds no valid generation; a slot whose files are all corrupt is an
    /// error, never a silent empty save. `load` never deletes, repairs or
    /// rewrites files.
    pub fn load(&self, slot: &str) -> Result<LoadedSave, SaveError> {
        validate_slot(slot)?;
        let slot_dir = self.root.join(slot);
        let files = match list_generation_files(&slot_dir) {
            Ok(files) => files,
            Err(SaveError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(not_found(slot));
            }
            Err(error) => return Err(error),
        };
        let mut ignored = Vec::new();
        for file in files {
            match read_candidate(&file.path) {
                Candidate::Missing => continue,
                Candidate::Unreadable(_reason) => ignored.push(file.generation),
                Candidate::Bytes(bytes) => match format::decode(&bytes, slot, file.generation) {
                    Ok(decoded) => {
                        return Ok(LoadedSave {
                            checkpoint: decoded.checkpoint,
                            meta: decoded.meta,
                            generation: file.generation,
                            recovered_from_corrupt: !ignored.is_empty(),
                            ignored_corrupt_generations: ignored,
                        });
                    }
                    Err(_reason) => ignored.push(file.generation),
                },
            }
        }
        Err(not_found(slot))
    }

    /// Load one specific generation of `slot` and return it, or say exactly
    /// why it is unusable.
    ///
    /// Unlike [`SaveLibrary::load`], a damaged file is reported as
    /// [`SaveError::Corrupt`] with the parser's reason instead of being skipped,
    /// and no fallback is attempted. A missing slot directory or missing
    /// generation file returns [`SaveError::NotFound`] with the generation
    /// filled in. Only reads; never modifies files.
    pub fn load_generation(&self, slot: &str, generation: u64) -> Result<LoadedSave, SaveError> {
        validate_slot(slot)?;
        if generation == 0 || generation > MAX_GENERATION {
            return Err(SaveError::NotFound {
                slot: slot.to_owned(),
                generation: Some(generation),
            });
        }
        let path = self.root.join(slot).join(generation_file_name(generation));
        match read_candidate(&path) {
            Candidate::Missing => Err(SaveError::NotFound {
                slot: slot.to_owned(),
                generation: Some(generation),
            }),
            Candidate::Unreadable(reason) => Err(SaveError::Corrupt { generation, reason }),
            Candidate::Bytes(bytes) => match format::decode(&bytes, slot, generation) {
                Ok(decoded) => Ok(LoadedSave {
                    checkpoint: decoded.checkpoint,
                    meta: decoded.meta,
                    generation,
                    recovered_from_corrupt: false,
                    ignored_corrupt_generations: Vec::new(),
                }),
                Err(reason) => Err(SaveError::Corrupt { generation, reason }),
            },
        }
    }

    /// Load the newest valid generation of `slot` and restore it into `runtime`.
    ///
    /// The file is loaded and fully validated first; the runtime is only
    /// touched once a valid checkpoint exists. `Runtime::restore_checkpoint`
    /// validates frame references and the state transition before writing any
    /// field, so if it fails (for example `MissingFrame` when the destination
    /// graph lacks a camera frame, or `Shutdown` on a terminal runtime) the
    /// error is returned as [`SaveError::Restore`] and `runtime` is exactly as
    /// it was. On success the loaded save, including its metadata, is returned.
    ///
    /// The destination runtime must have the same frame graph (and asset table)
    /// the checkpoint was captured against; as with `RuntimeCheckpoint`, that
    /// compatibility is checked through the frame references a restore uses.
    pub fn load_into(&self, slot: &str, runtime: &mut Runtime) -> Result<LoadedSave, SaveError> {
        let loaded = self.load(slot)?;
        runtime
            .restore_checkpoint(loaded.checkpoint.clone())
            .map_err(SaveError::Restore)?;
        Ok(loaded)
    }

    /// Summarize every valid slot directory under the root, sorted by slot
    /// name in byte order.
    ///
    /// A missing root is not an error: `list` returns an empty vector and does
    /// not create the root. Only real directories whose names satisfy the slot
    /// grammar are listed; regular files, links, non-UTF-8 names and names
    /// outside the grammar are ignored silently.
    ///
    /// For each slot every numeric generation file is read and validated, so
    /// `valid_generations` and `corrupt_files` are exact and `latest` carries
    /// the metadata of the highest valid generation. Corrupt files never make
    /// `list` fail and never affect other slots. A slot directory with no
    /// numeric file (empty, or holding only unrelated files) is still listed,
    /// with `None` bounds, zero counts and `latest = None`.
    pub fn list(&self) -> Result<Vec<SlotSummary>, SaveError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(SaveError::Io(error)),
        };
        let mut slots = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if validate_slot(name).is_ok() {
                slots.push(name.to_owned());
            }
        }
        slots.sort();
        let mut summaries = Vec::with_capacity(slots.len());
        for slot in slots {
            summaries.push(self.summarize(&slot)?);
        }
        Ok(summaries)
    }

    /// Delete one slot by removing its whole directory, including every
    /// generation and any unrelated file inside it.
    ///
    /// Returns `Ok(false)` when nothing was deleted: the slot name is valid but
    /// `<root>/<slot>` does not exist, or it is not a real directory (a regular
    /// file or a symbolic link is never deleted, and a link is never followed).
    /// Returns `Ok(true)` after `remove_dir_all` succeeded. The name grammar
    /// makes it impossible to leave the root; an invalid name returns
    /// [`SaveError::InvalidSlot`] before touching the disk.
    ///
    /// A deleted slot has no history left: the next save to the same name
    /// starts again at generation 1. If removal fails partway the error is
    /// returned as [`SaveError::Io`] and the directory may be partially gone.
    pub fn delete_slot(&self, slot: &str) -> Result<bool, SaveError> {
        validate_slot(slot)?;
        let path = self.root.join(slot);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(SaveError::Io(error)),
        };
        if !metadata.is_dir() {
            return Ok(false);
        }
        fs::remove_dir_all(&path)?;
        Ok(true)
    }

    /// Retain the highest `max_generations` numeric generations of the slot and
    /// remove the rest, never touching `own_generation`.
    fn prune(&self, slot_dir: &Path, own_generation: u64) -> (Vec<u64>, bool) {
        let files = match list_generation_files(slot_dir) {
            Ok(files) => files,
            Err(_) => return (Vec::new(), true),
        };
        prune_generation_files(files, self.max_generations, own_generation)
    }

    fn summarize(&self, slot: &str) -> Result<SlotSummary, SaveError> {
        let slot_dir = self.root.join(slot);
        let files = match list_generation_files(&slot_dir) {
            Ok(files) => files,
            // The directory vanished between listing the root and reading it.
            Err(SaveError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let oldest_generation = files.last().map(|file| file.generation);
        let newest_generation = files.first().map(|file| file.generation);
        let mut valid_generations = 0usize;
        let mut corrupt_files = 0usize;
        let mut latest: Option<SaveMeta> = None;
        let mut corrupt_generations = Vec::new();
        for file in &files {
            match read_candidate(&file.path) {
                Candidate::Missing => continue,
                Candidate::Unreadable(_) => {
                    corrupt_files += 1;
                    corrupt_generations.push(file.generation);
                }
                Candidate::Bytes(bytes) => match format::decode(&bytes, slot, file.generation) {
                    Ok(decoded) => {
                        valid_generations += 1;
                        if latest.is_none() {
                            // First valid entry in a newest-first walk.
                            latest = Some(decoded.meta);
                        }
                    }
                    Err(_) => {
                        corrupt_files += 1;
                        corrupt_generations.push(file.generation);
                    }
                },
            }
        }
        let threshold = latest.as_ref().map(|meta| meta.generation);
        let has_corrupt_newer = corrupt_generations
            .iter()
            .any(|generation| threshold.is_none_or(|latest| *generation > latest));
        Ok(SlotSummary {
            slot: slot.to_owned(),
            oldest_generation,
            newest_generation,
            valid_generations,
            corrupt_files,
            latest,
            has_corrupt_newer,
        })
    }
}

fn not_found(slot: &str) -> SaveError {
    SaveError::NotFound {
        slot: slot.to_owned(),
        generation: None,
    }
}

/// The generation after `highest`, or `GenerationExhausted` past the 16-digit
/// limit.
fn next_generation(slot: &str, highest: Option<u64>) -> Result<u64, SaveError> {
    match highest {
        None => Ok(1),
        Some(highest) => highest
            .checked_add(1)
            .filter(|next| *next <= MAX_GENERATION)
            .ok_or_else(|| SaveError::GenerationExhausted {
                slot: slot.to_owned(),
            }),
    }
}

/// Outcome of reading one candidate generation file.
pub(crate) enum Candidate {
    /// The entry was read completely and is within the size limit.
    Bytes(Vec<u8>),
    /// The entry disappeared between listing and opening; not corruption.
    Missing,
    /// The entry could not be read, or is larger than [`MAX_SAVE_BYTES`].
    Unreadable(String),
}

/// Read a candidate file with a hard memory bound.
///
/// The size is checked from metadata before anything is allocated, and the read
/// itself is capped at `MAX_SAVE_BYTES + 1` bytes so a file that grows after
/// the metadata check still cannot allocate more than the limit allows.
pub(crate) fn read_candidate(path: &Path) -> Candidate {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Candidate::Missing,
        Err(error) => return Candidate::Unreadable(format!("cannot open file: {error}")),
    };
    let declared = match file.metadata() {
        Ok(metadata) => metadata.len(),
        Err(error) => return Candidate::Unreadable(format!("cannot stat file: {error}")),
    };
    if declared > MAX_SAVE_BYTES as u64 {
        return Candidate::Unreadable(format!(
            "file is {declared} bytes, above the {MAX_SAVE_BYTES}-byte limit"
        ));
    }
    let mut bytes = Vec::new();
    let mut limited = (&mut file).take(MAX_SAVE_BYTES as u64 + 1);
    if let Err(error) = limited.read_to_end(&mut bytes) {
        return Candidate::Unreadable(format!("cannot read file: {error}"));
    }
    if bytes.len() > MAX_SAVE_BYTES {
        return Candidate::Unreadable(format!(
            "file grew above the {MAX_SAVE_BYTES}-byte limit while reading"
        ));
    }
    Candidate::Bytes(bytes)
}
