//! `SceneRuntimeSaveLibrary` record and impl.
//!
//! Split out of `scene_runtime_library.rs` in round 107; same code, own module.

use super::*;

/// A user-level library of multi-generation runtime checkpoint save slots under
/// one root.
///
/// See the [module documentation](self) for the layout, file format, rotation,
/// corruption fallback and concurrency model.
#[derive(Clone, Debug)]
pub struct SceneRuntimeSaveLibrary {
    pub(super) root: PathBuf,
    pub(super) max_generations: usize,
}

impl SceneRuntimeSaveLibrary {
    /// Open a runtime save library rooted at `root` that retains
    /// `max_generations` generations per slot.
    ///
    /// `max_generations` must be in `1..=MAX_GENERATIONS` (32); anything else
    /// returns [`SceneRuntimeSaveError::InvalidMaxGenerations`]. `root` may not
    /// exist yet: it is created lazily by the first save, and `new` itself
    /// never touches the disk. If `root` exists it must be a directory; an
    /// existing file returns [`SceneRuntimeSaveError::RootNotDirectory`]. An
    /// empty path returns [`SceneRuntimeSaveError::Io`] with `InvalidInput`.
    ///
    /// No threads, handles or UI are created; the value is just a path and a
    /// limit.
    pub fn new(
        root: impl Into<PathBuf>,
        max_generations: usize,
    ) -> Result<Self, SceneRuntimeSaveError> {
        if max_generations == 0 || max_generations > MAX_GENERATIONS {
            return Err(SceneRuntimeSaveError::InvalidMaxGenerations(
                max_generations,
            ));
        }
        let root = root.into();
        if root.as_os_str().is_empty() {
            return Err(SceneRuntimeSaveError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "runtime save root path is empty",
            )));
        }
        match fs::metadata(&root) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(SceneRuntimeSaveError::RootNotDirectory(root)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(SceneRuntimeSaveError::Io(error)),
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

    /// Save `runtime`'s checkpoint as a new generation of `slot`.
    ///
    /// Order of work:
    ///
    /// 1. Validate `slot` ([`SceneRuntimeSaveError::InvalidSlot`]) and `label`
    ///    ([`SceneRuntimeSaveError::InvalidLabel`]). The label is trimmed and
    ///    the trimmed text is stored. Nothing on disk is touched on failure.
    /// 2. Capture the checkpoint with [`SceneRuntime::checkpoint`] (failing
    ///    states map to [`SceneRuntimeSaveError::Runtime`], including an
    ///    oversized or rejected system state) and serialize it with
    ///    [`SceneRuntimeCheckpoint::try_to_text`]; a payload above
    ///    [`trit_scene_runtime::MAX_CHECKPOINT_BYTES`] is reported as
    ///    [`SceneRuntimeSaveError::TooLarge`]. The container is always written
    ///    as `TRITRUNTIMESAVE 2`; its `checkpoint_version` is `1` for a
    ///    stateless runtime (version 1 checkpoint payload) and `2` when any
    ///    registered system reported state (version 2 checkpoint payload).
    /// 3. Re-parse the payload with [`SceneRuntimeCheckpoint::from_text`],
    ///    cross-check its `tick`, `elapsed_ns`, `entities`, `resources`,
    ///    `events` and `timers` metadata and check the encoded file size
    ///    against [`crate::MAX_SAVE_BYTES`] before any directory is created.
    /// 4. Create `<root>/<slot>` if needed and pick
    ///    `generation = highest numeric .runtime.sav present + 1` (a corrupt
    ///    file or a numeric-named directory counts; malformed names and other
    ///    formats' files do not). If the number is already taken by a
    ///    concurrent save, the next number is tried; if the 16-digit space is
    ///    exhausted, [`SceneRuntimeSaveError::GenerationExhausted`] is
    ///    returned.
    /// 5. Create the file with `create_new`, write, flush and `sync_all`. On a
    ///    write error the partial file is removed best-effort and
    ///    [`SceneRuntimeSaveError::Io`] is returned; existing generations are
    ///    never modified.
    /// 6. Prune old generations best-effort (see the module docs) and return
    ///    the [`SceneRuntimeSaveReceipt`].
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
        label: &str,
        runtime: &SceneRuntime,
    ) -> Result<SceneRuntimeSaveReceipt, SceneRuntimeSaveError> {
        validate_slot_reason(slot).map_err(SceneRuntimeSaveError::InvalidSlot)?;
        let label = normalize_label_reason(label).map_err(SceneRuntimeSaveError::InvalidLabel)?;
        let checkpoint = runtime
            .checkpoint()
            .map_err(SceneRuntimeSaveError::Runtime)?;
        self.save_checkpoint_inner(slot, &label, &checkpoint)
    }

    /// Save a prepared [`SceneRuntimeCheckpoint`] as a new generation of
    /// `slot`.
    ///
    /// Behaves exactly like [`SceneRuntimeSaveLibrary::save`] after the
    /// checkpoint has been captured; this entry point is useful when the
    /// checkpoint was obtained separately (for example decoded from another
    /// save or built in a test). The checkpoint is serialized with
    /// [`SceneRuntimeCheckpoint::try_to_text`] and re-validated with
    /// [`SceneRuntimeCheckpoint::from_text`] before anything is written.
    pub fn save_checkpoint(
        &self,
        slot: &str,
        label: &str,
        checkpoint: &SceneRuntimeCheckpoint,
    ) -> Result<SceneRuntimeSaveReceipt, SceneRuntimeSaveError> {
        validate_slot_reason(slot).map_err(SceneRuntimeSaveError::InvalidSlot)?;
        let label = normalize_label_reason(label).map_err(SceneRuntimeSaveError::InvalidLabel)?;
        self.save_checkpoint_inner(slot, &label, checkpoint)
    }

    pub(super) fn save_checkpoint_inner(
        &self,
        slot: &str,
        label: &str,
        checkpoint: &SceneRuntimeCheckpoint,
    ) -> Result<SceneRuntimeSaveReceipt, SceneRuntimeSaveError> {
        let payload = checkpoint.try_to_text().map_err(runtime_save_error)?;
        let verified =
            SceneRuntimeCheckpoint::from_text(&payload).map_err(SceneRuntimeSaveError::Runtime)?;
        let payload = verified.try_to_text().map_err(runtime_save_error)?;
        if verified != *checkpoint {
            return Err(SceneRuntimeSaveError::Runtime(
                SceneRuntimeError::InvalidCheckpoint(
                    "checkpoint state changed across serialization".to_owned(),
                ),
            ));
        }
        let declared = checkpoint_meta(checkpoint).map_err(SceneRuntimeSaveError::Runtime)?;
        let actual = checkpoint_meta(&verified).map_err(SceneRuntimeSaveError::Runtime)?;
        if declared != actual {
            return Err(SceneRuntimeSaveError::Runtime(
                SceneRuntimeError::InvalidCheckpoint(
                    "checkpoint metadata changed across serialization".to_owned(),
                ),
            ));
        }
        let checkpoint_version = u8::try_from(verified.format_version()).map_err(|_| {
            SceneRuntimeSaveError::Runtime(SceneRuntimeError::InvalidCheckpoint(
                "checkpoint format version is out of range".to_owned(),
            ))
        })?;
        let payload_digest = scene_payload_digest(payload.as_bytes());

        let slot_dir = self.root.join(slot);
        // Peek at the slot without creating anything, so an oversize payload
        // or malformed input cannot leave a new directory behind.
        let existing = match list_runtime_generation_files(&slot_dir) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(SceneRuntimeSaveError::Io(error)),
        };
        let highest = existing.first().map(|file| file.generation);
        let mut generation = next_generation(slot, highest)?;
        let mut entry = Entry {
            slot,
            generation,
            label,
            tick: actual.tick,
            elapsed_ns: actual.elapsed_ns,
            entities: actual.entities,
            resources: actual.resources,
            events: actual.events,
            timers: actual.timers,
            checkpoint_version,
            payload: &payload,
            payload_digest: &payload_digest,
        };
        let mut container = scene_runtime_format::encode(&entry)?;

        fs::create_dir_all(&slot_dir)?;

        let (mut file, path, bytes) = loop {
            let path = slot_dir.join(runtime_generation_file_name(generation));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => break (file, path, container.len() as u64),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // Another writer took this number; move on to the next one.
                    generation = next_generation(slot, Some(generation))?;
                    entry.generation = generation;
                    container = scene_runtime_format::encode(&entry)?;
                }
                Err(error) => return Err(SceneRuntimeSaveError::Io(error)),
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
            return Err(SceneRuntimeSaveError::Io(error));
        }
        drop(container);

        let (pruned, prune_deferred) = self.prune(&slot_dir, generation);
        Ok(SceneRuntimeSaveReceipt {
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
    /// Numeric `.runtime.sav` generation files are examined from the highest
    /// number down. The first one that reads completely and passes every check
    /// (header, digests, metadata, location agreement, payload digest,
    /// checkpoint re-parse and metadata cross-check) is returned. Numeric
    /// entries above it that fail are listed in
    /// [`LoadedSceneRuntimeSave::ignored_corrupt_generations`] and set
    /// [`LoadedSceneRuntimeSave::recovered_from_corrupt`]. Corrupt entries
    /// *below* the returned generation are not examined and not reported.
    ///
    /// A numeric entry that is larger than [`crate::MAX_SAVE_BYTES`] is
    /// rejected from its metadata alone and never read into memory. An entry
    /// that cannot be opened or read is treated like a corrupt one. An entry
    /// that disappears between listing and reading (a concurrent
    /// `delete_slot`) is skipped without being counted as corruption.
    ///
    /// Returns [`SceneRuntimeSaveError::NotFound`] with `generation: None`
    /// when the slot directory does not exist or holds no valid generation; a
    /// slot whose files are all corrupt is an error, never a silent empty
    /// runtime. `load` never deletes, repairs or rewrites files.
    pub fn load(&self, slot: &str) -> Result<LoadedSceneRuntimeSave, SceneRuntimeSaveError> {
        validate_slot_reason(slot).map_err(SceneRuntimeSaveError::InvalidSlot)?;
        let slot_dir = self.root.join(slot);
        let files = match list_runtime_generation_files(&slot_dir) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(not_found(slot));
            }
            Err(error) => return Err(SceneRuntimeSaveError::Io(error)),
        };
        let mut ignored = Vec::new();
        for file in files {
            match read_candidate(&file.path) {
                Candidate::Missing => continue,
                Candidate::Unreadable(_reason) => ignored.push(file.generation),
                Candidate::Bytes(bytes) => {
                    match scene_runtime_format::decode(&bytes, slot, file.generation) {
                        Ok(decoded) => {
                            return Ok(LoadedSceneRuntimeSave {
                                checkpoint: decoded.checkpoint,
                                meta: decoded.meta,
                                generation: file.generation,
                                recovered_from_corrupt: !ignored.is_empty(),
                                ignored_corrupt_generations: ignored,
                            });
                        }
                        Err(_reason) => ignored.push(file.generation),
                    }
                }
            }
        }
        Err(not_found(slot))
    }

    /// Load one specific generation of `slot` and return it, or say exactly
    /// why it is unusable.
    ///
    /// Unlike [`SceneRuntimeSaveLibrary::load`], a damaged file is reported as
    /// [`SceneRuntimeSaveError::Corrupt`] with the parser's reason instead of
    /// being skipped, and no fallback is attempted. A missing slot directory or
    /// missing generation file returns [`SceneRuntimeSaveError::NotFound`] with
    /// the generation filled in, and a generation outside `1..=MAX_GENERATION`
    /// is treated as missing. Only reads; never modifies files.
    pub fn load_generation(
        &self,
        slot: &str,
        generation: u64,
    ) -> Result<LoadedSceneRuntimeSave, SceneRuntimeSaveError> {
        validate_slot_reason(slot).map_err(SceneRuntimeSaveError::InvalidSlot)?;
        if generation == 0 || generation > MAX_GENERATION {
            return Err(SceneRuntimeSaveError::NotFound {
                slot: slot.to_owned(),
                generation: Some(generation),
            });
        }
        let path = self
            .root
            .join(slot)
            .join(runtime_generation_file_name(generation));
        match read_candidate(&path) {
            Candidate::Missing => Err(SceneRuntimeSaveError::NotFound {
                slot: slot.to_owned(),
                generation: Some(generation),
            }),
            Candidate::Unreadable(reason) => {
                Err(SceneRuntimeSaveError::Corrupt { generation, reason })
            }
            Candidate::Bytes(bytes) => {
                match scene_runtime_format::decode(&bytes, slot, generation) {
                    Ok(DecodedRuntimeSave {
                        checkpoint, meta, ..
                    }) => Ok(LoadedSceneRuntimeSave {
                        checkpoint,
                        meta,
                        generation,
                        recovered_from_corrupt: false,
                        ignored_corrupt_generations: Vec::new(),
                    }),
                    Err(reason) => Err(SceneRuntimeSaveError::Corrupt { generation, reason }),
                }
            }
        }
    }

    /// Load the newest valid generation of `slot` and restore it into `target`.
    ///
    /// The file is loaded, parsed and fully validated before `target` is
    /// touched. Then [`SceneRuntime::restore_checkpoint`] restores the
    /// checkpoint; on success a [`SceneRuntimeLoadReceipt`] carries the
    /// metadata and recovery report of [`SceneRuntimeSaveLibrary::load`].
    ///
    /// Version 1 and version 2 containers are both accepted. A version 1 save
    /// (or any checkpoint without system states) leaves `target`'s current
    /// system state untouched and never calls `load_state`. A checkpoint with
    /// system states restores them into the registered systems (enabled or
    /// disabled) by ascending name order; an unknown system name fails with
    /// [`SceneRuntimeError::CheckpointSystemMismatch`] and a system rejecting
    /// its state fails with [`SceneRuntimeError::InvalidSystemState`], in both
    /// cases rolling back any earlier system state and leaving `target`
    /// unchanged.
    ///
    /// On any failure (invalid slot, missing slot, no valid generation, corrupt
    /// data, fixed-step mismatch, invalid checkpoint, system mismatch or
    /// failing `load_state`) the error is returned and `target` is left
    /// exactly as it was: `restore_checkpoint` validates every part of the
    /// checkpoint before replacing any runtime field and rolls back system
    /// states before returning an error. The schedule itself is never part of
    /// a runtime save and stays untouched in `target`.
    pub fn load_into(
        &self,
        slot: &str,
        target: &mut SceneRuntime,
    ) -> Result<SceneRuntimeLoadReceipt, SceneRuntimeSaveError> {
        let LoadedSceneRuntimeSave {
            checkpoint,
            meta,
            generation,
            recovered_from_corrupt,
            ignored_corrupt_generations,
        } = self.load(slot)?;
        target
            .restore_checkpoint(&checkpoint)
            .map_err(SceneRuntimeSaveError::Restore)?;
        Ok(SceneRuntimeLoadReceipt {
            meta,
            generation,
            recovered_from_corrupt,
            ignored_corrupt_generations,
        })
    }

    /// Summarize every valid slot directory under the root, sorted by slot
    /// name in byte order.
    ///
    /// A missing root is not an error: `list` returns an empty vector and does
    /// not create the root. Only real directories whose names satisfy the slot
    /// grammar are listed; regular files, links, non-UTF-8 names and names
    /// outside the grammar are ignored silently.
    ///
    /// For each slot every numeric `16 digits.runtime.sav` entry is read and
    /// validated, so `valid_generations` and `corrupt_files` are exact and
    /// `latest` carries the metadata of the highest valid generation. Legacy
    /// `.sav` files, generic `.scene.sav` files and non-matching names are
    /// ignored entirely. Corrupt files never make `list` fail and never affect
    /// other slots. A slot directory with no numeric runtime entry (empty, or
    /// holding only unrelated, legacy or scene files) is still listed, with
    /// `None` bounds, zero counts and `latest = None`.
    pub fn list(&self) -> Result<Vec<SceneRuntimeSlotSummary>, SceneRuntimeSaveError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(SceneRuntimeSaveError::Io(error)),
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
            if validate_slot_reason(name).is_ok() {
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
    /// [`SceneRuntimeSaveError::InvalidSlot`] before touching the disk.
    ///
    /// A deleted slot has no history left: the next save to the same name
    /// starts again at generation 1. If removal fails partway the error is
    /// returned as [`SceneRuntimeSaveError::Io`] and the directory may be
    /// partially gone. Because the whole directory is removed, any legacy
    /// `.sav` or `.scene.sav` files sharing the slot directory are removed as
    /// well.
    pub fn delete_slot(&self, slot: &str) -> Result<bool, SceneRuntimeSaveError> {
        validate_slot_reason(slot).map_err(SceneRuntimeSaveError::InvalidSlot)?;
        let path = self.root.join(slot);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(SceneRuntimeSaveError::Io(error)),
        };
        if !metadata.is_dir() {
            return Ok(false);
        }
        fs::remove_dir_all(&path)?;
        Ok(true)
    }

    /// Retain the highest `max_generations` numeric runtime generations of the
    /// slot and remove the rest, never touching `own_generation`.
    pub(super) fn prune(&self, slot_dir: &Path, own_generation: u64) -> (Vec<u64>, bool) {
        let files = match list_runtime_generation_files(slot_dir) {
            Ok(files) => files,
            Err(_) => return (Vec::new(), true),
        };
        prune_generation_files(files, self.max_generations, own_generation)
    }

    pub(super) fn summarize(
        &self,
        slot: &str,
    ) -> Result<SceneRuntimeSlotSummary, SceneRuntimeSaveError> {
        let slot_dir = self.root.join(slot);
        let files = match list_runtime_generation_files(&slot_dir) {
            Ok(files) => files,
            // The directory vanished between listing the root and reading it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(SceneRuntimeSaveError::Io(error)),
        };
        let oldest_generation = files.last().map(|file| file.generation);
        let newest_generation = files.first().map(|file| file.generation);
        let mut valid_generations = 0usize;
        let mut corrupt_files = 0usize;
        let mut latest: Option<SceneRuntimeSaveMeta> = None;
        let mut corrupt_generations = Vec::new();
        for file in &files {
            match read_candidate(&file.path) {
                Candidate::Missing => continue,
                Candidate::Unreadable(_) => {
                    corrupt_files += 1;
                    corrupt_generations.push(file.generation);
                }
                Candidate::Bytes(bytes) => {
                    match scene_runtime_format::decode(&bytes, slot, file.generation) {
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
                    }
                }
            }
        }
        let threshold = latest.as_ref().map(|meta| meta.generation);
        let has_corrupt_newer = corrupt_generations
            .iter()
            .any(|generation| threshold.is_none_or(|latest| *generation > latest));
        Ok(SceneRuntimeSlotSummary {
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
