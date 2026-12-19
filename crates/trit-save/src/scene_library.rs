//! The generic scene save library: multi-generation slots of [`Scene`] data.
//!
//! # Layout
//!
//! ```text
//! <root>/<slot>/<16-digit generation>.scene.sav     one immutable scene save
//! ```
//!
//! Slot names follow the same closed grammar as the legacy library: 1..=48
//! bytes of ASCII `[a-z_-]` plus digits, validated before any path is built.
//! Labels are trimmed and must satisfy the same rule (non-empty, at most 128
//! bytes after trimming, no control characters). Root handling matches
//! [`crate::SaveLibrary`]: the root may not exist yet, `new` never touches the
//! disk, and an existing non-directory root is rejected.
//!
//! The `.scene.sav` suffix is disjoint from the legacy `16 digits + .sav`
//! names, so both libraries can share one root and even one slot directory.
//! Each library ignores the other format's files for numbering, listing and
//! rotation; [`SceneSaveLibrary::delete_slot`] still removes the whole slot
//! directory, including any legacy files inside it.
//!
//! # File format (`TRITSCENESAVE 1`)
//!
//! ```text
//! TRITSCENESAVE 1\n
//! <16 lowercase hex digits: FNV-1a 64 of the body>\n
//! slot <slot>\n
//! generation <decimal generation>\n
//! label_len <byte length of the label>\n
//! label <label bytes>\n
//! entities <number of live entities>\n
//! roots <number of root entities>\n
//! components <total number of stored components>\n
//! payload_len <byte length of the payload>\n
//! payload_digest <32 lowercase hex digits: FNV-1a 128 of the payload>\n
//! payload\n
//! <payload_len bytes of canonical Scene text>
//! ```
//!
//! The payload is [`Scene::to_text`] output, checked against
//! [`trit_scene::MAX_TEXT_BYTES`] (16 MiB) before saving. The digest on line 2
//! covers the body, meaning everything after the digest line, including the
//! payload; it is FNV-1a 64 rendered as 16 lowercase hex digits
//! ([`crate::body_digest`]). The `payload_digest` covers the canonical payload
//! bytes as 32 lowercase hex digits of FNV-1a 128
//! ([`crate::scene_payload_digest`]). Both detect torn writes, truncation and
//! bit rot and are explicitly **not** cryptographic: they are not MACs or
//! signatures and anyone who can write the file can recompute them.
//!
//! Parsing is strict and bounded. Before anything is allocated the file size
//! and every declared length are checked against [`crate::MAX_SAVE_BYTES`] (64 MiB),
//! and before any field is read the declared length is checked against the
//! bytes that actually remain. The magic line, digest syntax and value, field
//! grammar, label rules, UTF-8, trailing bytes and the exact payload length are
//! all verified. The `slot` and `generation` written in the file must match the
//! directory and file name the file was found under, so copying a slot file to
//! another slot or renaming its generation is rejected. The payload digest must
//! match the payload bytes, and the payload is re-parsed with
//! [`Scene::from_text`] and cross-checked against the stored `entities`,
//! `roots` and `components` counts. Any violation is a corrupt generation,
//! never a panic.
//!
//! # Generations, rotation and pruning
//!
//! `save` assigns `generation = max(existing numeric .scene.sav names) + 1`.
//! Every 16-digit numeric `.scene.sav` name counts, including files with corrupt
//! contents or a directory occupying a generation name; malformed names and
//! legacy `.sav` names are ignored for numbering and never overwritten. If a
//! concurrent save takes the number first, the next number is tried; if the
//! 16-digit space is exhausted, [`SceneSaveError::GenerationExhausted`] is
//! returned. While a numeric file is present its number is never reused:
//! deleting or pruning a lower generation leaves a permanent gap rather than a
//! number to refill.
//!
//! After the new generation is safely on disk, `save` keeps the highest
//! `max_generations` numeric `.scene.sav` entries and deletes the rest, never
//! deleting the file it just wrote and never touching names outside the exact
//! `16 digits + .scene.sav` grammar. Prune failures do not fail the save: the
//! [`SceneSaveReceipt`] reports what was removed in `pruned` and sets
//! `prune_deferred = true` when something should have been removed but could
//! not be; the next save tries again.
//!
//! # Loading and corruption fallback
//!
//! [`SceneSaveLibrary::load`] walks numeric scene generation files from the
//! highest number down and returns the first one that validates. Numeric
//! entries above it that fail to read or validate are listed in
//! [`LoadedSceneSave::ignored_corrupt_generations`] newest first and set
//! [`LoadedSceneSave::recovered_from_corrupt`]. Corrupt entries below the
//! returned generation are not examined and not reported. A numeric entry
//! larger than [`crate::MAX_SAVE_BYTES`] is rejected from its metadata alone and never
//! read into memory; an unreadable entry is treated as corrupt; an entry that
//! disappears between listing and reading is skipped without counting as
//! corruption.
//!
//! Like the legacy library, `load` returns [`SceneSaveError::NotFound`] with
//! `generation: None` when the slot directory is missing or holds no valid
//! generation at all — a slot whose files are all corrupt is an error, never a
//! silent empty scene. [`SceneSaveLibrary::load_generation`] instead reports a
//! missing generation as `NotFound { generation: Some(..) }` and a damaged file
//! as [`SceneSaveError::Corrupt`] with the parser's reason. Neither method
//! deletes, repairs or rewrites files.
//!
//! [`SceneSaveLibrary::load_into`] parses and validates a full scene before
//! touching the target. Only on success is the target replaced; every failure
//! (invalid slot, missing slot, no valid generation, corrupt data) leaves the
//! target exactly as it was. The loaded scene carries default
//! [`trit_scene::SceneLimits`] and an empty event queue.
//!
//! # Concurrency
//!
//! [`SceneSaveLibrary`] methods take `&self` and the library holds no locks and
//! no mutable state. Concurrent saves to different slots are independent;
//! concurrent saves to the same slot get different generation numbers via
//! `create_new` and never overwrite each other. Rotation always spares the
//! generation its own call just wrote, but it is computed from the directory as
//! it is at that moment: with concurrent writers a slot can briefly hold more
//! than `max_generations` files, and with `max_generations == 1` one writer's
//! rotation may remove another writer's newly written generation. Callers that
//! save the same slot concurrently should keep `max_generations` at least as
//! large as the number of concurrent writers, or serialize saves.
//!
//! # Limits and non-goals
//!
//! - No encryption, no authentication: the digests only detect accidental
//!   damage. Use an external signature if saves must resist tampering.
//! - Symbolic links and other writers modifying the library concurrently are
//!   not defended against; `delete_slot` removes only real directories.
//! - File contents are synced with `sync_all`; the directory entry itself is
//!   not fsynced.
//! - This library persists generic scene data only; it does not depend on or
//!   change the runtime checkpoint APIs of the legacy library.
//! - Not here: cloud sync, compression, background threads or UI.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use trit_scene::{Scene, SceneError};

use crate::library::{read_candidate, Candidate};
use crate::scene_format::{self, Entry};
use crate::slot::{
    list_scene_generation_files, normalize_label_reason, prune_generation_files,
    scene_generation_file_name, validate_slot_reason,
};
use crate::{MAX_GENERATION, MAX_GENERATIONS};

/// Anything a [`SceneSaveLibrary`] operation can fail with.
///
/// Every variant is returned for bad input or bad files; none of them is
/// produced by panicking on user data or on-disk contents.
#[derive(Debug)]
pub enum SceneSaveError {
    /// The slot name is not 1..=48 bytes of ASCII `a-z`, `0-9`, `_`, `-`.
    ///
    /// The payload describes why the name was rejected. Nothing on disk is
    /// touched when this is returned.
    InvalidSlot(String),
    /// The label is empty after trimming, longer than 128 bytes after trimming,
    /// or contains a control character.
    ///
    /// Nothing on disk is touched when this is returned.
    InvalidLabel(String),
    /// `max_generations` was zero or larger than [`crate::MAX_GENERATIONS`].
    InvalidMaxGenerations(usize),
    /// The library root exists but is not a directory.
    RootNotDirectory(PathBuf),
    /// A file-system operation failed.
    Io(io::Error),
    /// A generation file exists but failed header, checksum, metadata or payload
    /// validation.
    Corrupt {
        /// Generation number the file claims by its location in the slot.
        generation: u64,
        /// Human-readable reason the file was rejected.
        reason: String,
    },
    /// The slot has no valid generation, or the requested generation file does
    /// not exist.
    ///
    /// `generation` is `None` when any valid generation was requested (for
    /// example from [`SceneSaveLibrary::load`], including when every file in
    /// the slot is corrupt) and `Some` when one specific generation file was
    /// requested.
    NotFound {
        /// Slot that was looked up.
        slot: String,
        /// Specific generation, or `None` for "the newest valid generation".
        generation: Option<u64>,
    },
    /// The slot's 16-digit generation number space is exhausted.
    ///
    /// The largest file name is `9999999999999999.scene.sav`; no further
    /// generation number can be represented, so the save is refused before
    /// anything is written.
    GenerationExhausted {
        /// Slot whose generation space is full.
        slot: String,
    },
    /// The encoded scene save file (or its payload alone) would exceed its
    /// limit.
    ///
    /// A payload above [`trit_scene::MAX_TEXT_BYTES`] reports that limit; an
    /// encoded file above [`crate::MAX_SAVE_BYTES`] reports that one. Returned before
    /// any directory or file is created.
    TooLarge {
        /// Size the encoded file (or its payload alone) would need, in bytes.
        bytes: u64,
        /// Limit that was exceeded, in bytes.
        limit: u64,
    },
    /// The scene could not be serialized or re-validated before saving.
    ///
    /// The save validates its own encoding with [`Scene::from_text`] before
    /// touching the disk; this variant reports a scene that does not survive
    /// that round trip.
    Scene(SceneError),
}

impl fmt::Display for SceneSaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSlot(reason) => write!(f, "invalid save slot: {reason}"),
            Self::InvalidLabel(reason) => write!(f, "invalid save label: {reason}"),
            Self::InvalidMaxGenerations(value) => write!(
                f,
                "max_generations must be 1..={}, got {value}",
                crate::MAX_GENERATIONS
            ),
            Self::RootNotDirectory(path) => {
                write!(f, "save root is not a directory: {}", path.display())
            }
            Self::Io(error) => write!(f, "scene save library I/O: {error}"),
            Self::Corrupt { generation, reason } => {
                write!(f, "corrupt scene save generation {generation}: {reason}")
            }
            Self::NotFound {
                slot,
                generation: None,
            } => write!(f, "no valid scene save in slot `{slot}`"),
            Self::NotFound {
                slot,
                generation: Some(generation),
            } => write!(f, "slot `{slot}` has no generation {generation}"),
            Self::GenerationExhausted { slot } => {
                write!(f, "generation numbers are exhausted for slot `{slot}`")
            }
            Self::TooLarge { bytes, limit } => {
                write!(
                    f,
                    "save would need {bytes} bytes, above the {limit}-byte limit"
                )
            }
            Self::Scene(error) => write!(f, "scene not saveable: {error}"),
        }
    }
}

impl std::error::Error for SceneSaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Scene(error) => Some(error),
            Self::InvalidSlot(_)
            | Self::InvalidLabel(_)
            | Self::InvalidMaxGenerations(_)
            | Self::RootNotDirectory(_)
            | Self::Corrupt { .. }
            | Self::NotFound { .. }
            | Self::GenerationExhausted { .. }
            | Self::TooLarge { .. } => None,
        }
    }
}

impl From<io::Error> for SceneSaveError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Persistent metadata of one saved scene generation.
///
/// These are the values written into the file header and cross-checked against
/// the payload when the file is read; they describe the save itself, not the
/// outcome of an operation. `SceneSaveReceipt` is the operation result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneSaveMeta {
    /// Trimmed user-facing label.
    pub label: String,
    /// Slot-local generation number; also the number in the file name.
    pub generation: u64,
    /// Size of the whole `.scene.sav` file in bytes.
    pub bytes: u64,
    /// Number of live entities in the saved scene (`Scene::len`).
    pub entities: usize,
    /// Number of root entities (entities without a parent).
    pub roots: usize,
    /// Total number of components stored on all entities of the scene.
    pub components: usize,
    /// FNV-1a 128 checksum of the canonical scene payload text, rendered as 32
    /// lowercase hex digits.
    ///
    /// This is a corruption check, not a cryptographic authentication code.
    pub payload_digest: String,
}

/// What one successful [`SceneSaveLibrary::save`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneSaveReceipt {
    /// Slot the save was written to.
    pub slot: String,
    /// Generation number assigned to the new file.
    pub generation: u64,
    /// Size of the new `.scene.sav` file in bytes.
    pub bytes: u64,
    /// Full path of the new `.scene.sav` file.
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

/// A loaded, fully validated scene save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedSceneSave {
    /// Parsed and validated scene, ready for use or restoration.
    pub scene: Scene,
    /// Metadata stored with the file, cross-checked against `scene`.
    pub meta: SceneSaveMeta,
    /// Generation that was loaded; equals `meta.generation`.
    pub generation: u64,
    /// `true` when at least one higher-numbered generation was ignored because
    /// it was corrupt or unreadable.
    pub recovered_from_corrupt: bool,
    /// The ignored generations, newest first; empty when the newest file was
    /// valid.
    pub ignored_corrupt_generations: Vec<u64>,
}

/// Outcome of a successful [`SceneSaveLibrary::load_into`].
///
/// Mirrors [`LoadedSceneSave`] without holding a second copy of the scene that
/// was just moved into the target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneLoadReceipt {
    /// Metadata stored with the loaded file, cross-checked against the scene
    /// now installed in the target.
    pub meta: SceneSaveMeta,
    /// Generation that was loaded; equals `meta.generation`.
    pub generation: u64,
    /// `true` when at least one higher-numbered generation was ignored because
    /// it was corrupt or unreadable.
    pub recovered_from_corrupt: bool,
    /// The ignored generations, newest first; empty when the newest file was
    /// valid.
    pub ignored_corrupt_generations: Vec<u64>,
}

/// Summary of one slot directory, as returned by [`SceneSaveLibrary::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneSlotSummary {
    /// Slot name (the directory name).
    pub slot: String,
    /// Lowest generation number among the numeric `16 digits.scene.sav` entries
    /// on disk, valid or not; `None` when the slot has no numeric entry.
    pub oldest_generation: Option<u64>,
    /// Highest generation number among the numeric `16 digits.scene.sav`
    /// entries on disk, valid or not; `None` when the slot has no numeric
    /// entry.
    pub newest_generation: Option<u64>,
    /// How many numeric entries validated completely.
    pub valid_generations: usize,
    /// How many numeric entries failed to read or validate.
    pub corrupt_files: usize,
    /// Metadata of the highest valid generation, if any.
    pub latest: Option<SceneSaveMeta>,
    /// `true` when at least one corrupt numeric entry is newer than `latest`
    /// (or there is no valid generation at all but there are corrupt ones),
    /// which means [`SceneSaveLibrary::load`] would report a recovery or fail.
    pub has_corrupt_newer: bool,
}

/// A user-level library of multi-generation generic scene save slots under one
/// root.
///
/// See the [module documentation](self) for the layout, file format, rotation,
/// corruption fallback and concurrency model.
#[derive(Clone, Debug)]
pub struct SceneSaveLibrary {
    root: PathBuf,
    max_generations: usize,
}

impl SceneSaveLibrary {
    /// Open a scene save library rooted at `root` that retains
    /// `max_generations` generations per slot.
    ///
    /// `max_generations` must be in `1..=MAX_GENERATIONS` (32); anything else
    /// returns [`SceneSaveError::InvalidMaxGenerations`]. `root` may not exist
    /// yet: it is created lazily by the first [`SceneSaveLibrary::save`], and
    /// `new` itself never touches the disk. If `root` exists it must be a
    /// directory; an existing file returns [`SceneSaveError::RootNotDirectory`].
    /// An empty path returns [`SceneSaveError::Io`] with `InvalidInput`.
    ///
    /// No threads, handles or UI are created; the value is just a path and a
    /// limit.
    pub fn new(root: impl Into<PathBuf>, max_generations: usize) -> Result<Self, SceneSaveError> {
        if max_generations == 0 || max_generations > MAX_GENERATIONS {
            return Err(SceneSaveError::InvalidMaxGenerations(max_generations));
        }
        let root = root.into();
        if root.as_os_str().is_empty() {
            return Err(SceneSaveError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "scene save root path is empty",
            )));
        }
        match fs::metadata(&root) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(SceneSaveError::RootNotDirectory(root)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(SceneSaveError::Io(error)),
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

    /// Save `scene` as a new generation of `slot`.
    ///
    /// Order of work:
    ///
    /// 1. Validate `slot` ([`SceneSaveError::InvalidSlot`]) and `label`
    ///    ([`SceneSaveError::InvalidLabel`]). The label is trimmed and the
    ///    trimmed text is stored. Nothing on disk is touched on failure.
    /// 2. Serialize the scene with [`Scene::try_to_text`] and prove the text is
    ///    parseable by re-parsing it with [`Scene::from_text`]
    ///    ([`SceneSaveError::Scene`]); a payload above
    ///    [`trit_scene::MAX_TEXT_BYTES`] is reported as
    ///    [`SceneSaveError::TooLarge`]. The stored payload is the canonical
    ///    text of that parsed scene, and the file size is checked against
    ///    [`crate::MAX_SAVE_BYTES`] before any directory is created.
    /// 3. Create `<root>/<slot>` if needed and pick
    ///    `generation = highest numeric .scene.sav present + 1` (a corrupt file
    ///    or a numeric-named directory counts; malformed names and legacy `.sav`
    ///    files do not). If the number is already taken by a concurrent save,
    ///    the next number is tried; if the 16-digit space is exhausted,
    ///    [`SceneSaveError::GenerationExhausted`] is returned.
    /// 4. Create the file with `create_new`, write, flush and `sync_all`. On a
    ///    write error the partial file is removed best-effort and
    ///    [`SceneSaveError::Io`] is returned; existing generations are never
    ///    modified.
    /// 5. Prune old generations best-effort (see the module docs) and return
    ///    the [`SceneSaveReceipt`].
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
        scene: &Scene,
    ) -> Result<SceneSaveReceipt, SceneSaveError> {
        validate_slot_reason(slot).map_err(SceneSaveError::InvalidSlot)?;
        let label = normalize_label_reason(label).map_err(SceneSaveError::InvalidLabel)?;

        let text = scene.try_to_text().map_err(scene_error)?;
        let verified = Scene::from_text(&text).map_err(SceneSaveError::Scene)?;
        let payload = verified.try_to_text().map_err(scene_error)?;
        let entities = verified.len();
        let roots = verified.roots().len();
        let components: usize = verified
            .iter_entities()
            .map(|entity| entity.components().len())
            .sum();
        let payload_digest = scene_format::scene_payload_digest(payload.as_bytes());

        let slot_dir = self.root.join(slot);
        // Peek at the slot without creating anything, so an oversize scene or
        // malformed input cannot leave a new directory behind.
        let existing = match list_scene_generation_files(&slot_dir) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(SceneSaveError::Io(error)),
        };
        let highest = existing.first().map(|file| file.generation);
        let mut generation = next_generation(slot, highest)?;
        let mut entry = Entry {
            slot,
            generation,
            label: &label,
            entities,
            roots,
            components,
            payload: &payload,
            payload_digest: &payload_digest,
        };
        let mut container = scene_format::encode(&entry)?;

        fs::create_dir_all(&slot_dir)?;

        let (mut file, path, bytes) = loop {
            let path = slot_dir.join(scene_generation_file_name(generation));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => break (file, path, container.len() as u64),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // Another writer took this number; move on to the next one.
                    generation = next_generation(slot, Some(generation))?;
                    entry.generation = generation;
                    container = scene_format::encode(&entry)?;
                }
                Err(error) => return Err(SceneSaveError::Io(error)),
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
            return Err(SceneSaveError::Io(error));
        }
        drop(container);

        let (pruned, prune_deferred) = self.prune(&slot_dir, generation);
        Ok(SceneSaveReceipt {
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
    /// Numeric `.scene.sav` generation files are examined from the highest
    /// number down. The first one that reads completely and passes every check
    /// (header, digests, metadata, location agreement, payload digest, scene
    /// re-parse and metadata cross-check) is returned. Numeric entries above it
    /// that fail are listed in [`LoadedSceneSave::ignored_corrupt_generations`]
    /// and set [`LoadedSceneSave::recovered_from_corrupt`]. Corrupt entries
    /// *below* the returned generation are not examined and not reported.
    ///
    /// A numeric entry that is larger than [`crate::MAX_SAVE_BYTES`] is rejected from
    /// its metadata alone and never read into memory. An entry that cannot be
    /// opened or read is treated like a corrupt one. An entry that disappears
    /// between listing and reading (a concurrent `delete_slot`) is skipped
    /// without being counted as corruption.
    ///
    /// Returns [`SceneSaveError::NotFound`] with `generation: None` when the
    /// slot directory does not exist or holds no valid generation; a slot whose
    /// files are all corrupt is an error, never a silent empty scene. `load`
    /// never deletes, repairs or rewrites files.
    pub fn load(&self, slot: &str) -> Result<LoadedSceneSave, SceneSaveError> {
        validate_slot_reason(slot).map_err(SceneSaveError::InvalidSlot)?;
        let slot_dir = self.root.join(slot);
        let files = match list_scene_generation_files(&slot_dir) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(not_found(slot));
            }
            Err(error) => return Err(SceneSaveError::Io(error)),
        };
        let mut ignored = Vec::new();
        for file in files {
            match read_candidate(&file.path) {
                Candidate::Missing => continue,
                Candidate::Unreadable(_reason) => ignored.push(file.generation),
                Candidate::Bytes(bytes) => {
                    match scene_format::decode(&bytes, slot, file.generation) {
                        Ok(decoded) => {
                            return Ok(LoadedSceneSave {
                                scene: decoded.scene,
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
    /// Unlike [`SceneSaveLibrary::load`], a damaged file is reported as
    /// [`SceneSaveError::Corrupt`] with the parser's reason instead of being
    /// skipped, and no fallback is attempted. A missing slot directory or
    /// missing generation file returns [`SceneSaveError::NotFound`] with the
    /// generation filled in, and a generation outside `1..=MAX_GENERATION` is
    /// treated as missing. Only reads; never modifies files.
    pub fn load_generation(
        &self,
        slot: &str,
        generation: u64,
    ) -> Result<LoadedSceneSave, SceneSaveError> {
        validate_slot_reason(slot).map_err(SceneSaveError::InvalidSlot)?;
        if generation == 0 || generation > MAX_GENERATION {
            return Err(SceneSaveError::NotFound {
                slot: slot.to_owned(),
                generation: Some(generation),
            });
        }
        let path = self
            .root
            .join(slot)
            .join(scene_generation_file_name(generation));
        match read_candidate(&path) {
            Candidate::Missing => Err(SceneSaveError::NotFound {
                slot: slot.to_owned(),
                generation: Some(generation),
            }),
            Candidate::Unreadable(reason) => Err(SceneSaveError::Corrupt { generation, reason }),
            Candidate::Bytes(bytes) => match scene_format::decode(&bytes, slot, generation) {
                Ok(decoded) => Ok(LoadedSceneSave {
                    scene: decoded.scene,
                    meta: decoded.meta,
                    generation,
                    recovered_from_corrupt: false,
                    ignored_corrupt_generations: Vec::new(),
                }),
                Err(reason) => Err(SceneSaveError::Corrupt { generation, reason }),
            },
        }
    }

    /// Load the newest valid generation of `slot` and replace `target` with it.
    ///
    /// The file is loaded, parsed and fully validated before `target` is
    /// touched. On success the loaded scene replaces `target` in one assignment
    /// and a [`SceneLoadReceipt`] carries the metadata and recovery report of
    /// [`SceneSaveLibrary::load`]. The installed scene carries default
    /// [`trit_scene::SceneLimits`] and an empty event queue, because it comes
    /// from [`Scene::from_text`].
    ///
    /// On any failure (invalid slot, missing slot, no valid generation, corrupt
    /// data) the error is returned and `target` is left exactly as it was.
    pub fn load_into(
        &self,
        slot: &str,
        target: &mut Scene,
    ) -> Result<SceneLoadReceipt, SceneSaveError> {
        let LoadedSceneSave {
            scene,
            meta,
            generation,
            recovered_from_corrupt,
            ignored_corrupt_generations,
        } = self.load(slot)?;
        *target = scene;
        Ok(SceneLoadReceipt {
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
    /// For each slot every numeric `16 digits.scene.sav` entry is read and
    /// validated, so `valid_generations` and `corrupt_files` are exact and
    /// `latest` carries the metadata of the highest valid generation. Legacy
    /// `.sav` files and non-matching names are ignored entirely. Corrupt files
    /// never make `list` fail and never affect other slots. A slot directory
    /// with no numeric scene entry (empty, or holding only unrelated or legacy
    /// files) is still listed, with `None` bounds, zero counts and
    /// `latest = None`.
    pub fn list(&self) -> Result<Vec<SceneSlotSummary>, SceneSaveError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(SceneSaveError::Io(error)),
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
    /// [`SceneSaveError::InvalidSlot`] before touching the disk.
    ///
    /// A deleted slot has no history left: the next save to the same name
    /// starts again at generation 1. If removal fails partway the error is
    /// returned as [`SceneSaveError::Io`] and the directory may be partially
    /// gone. Because the whole directory is removed, any legacy `.sav` files
    /// sharing the slot directory are removed as well.
    pub fn delete_slot(&self, slot: &str) -> Result<bool, SceneSaveError> {
        validate_slot_reason(slot).map_err(SceneSaveError::InvalidSlot)?;
        let path = self.root.join(slot);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(SceneSaveError::Io(error)),
        };
        if !metadata.is_dir() {
            return Ok(false);
        }
        fs::remove_dir_all(&path)?;
        Ok(true)
    }

    /// Retain the highest `max_generations` numeric scene generations of the
    /// slot and remove the rest, never touching `own_generation`.
    fn prune(&self, slot_dir: &Path, own_generation: u64) -> (Vec<u64>, bool) {
        let files = match list_scene_generation_files(slot_dir) {
            Ok(files) => files,
            Err(_) => return (Vec::new(), true),
        };
        prune_generation_files(files, self.max_generations, own_generation)
    }

    fn summarize(&self, slot: &str) -> Result<SceneSlotSummary, SceneSaveError> {
        let slot_dir = self.root.join(slot);
        let files = match list_scene_generation_files(&slot_dir) {
            Ok(files) => files,
            // The directory vanished between listing the root and reading it.
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(SceneSaveError::Io(error)),
        };
        let oldest_generation = files.last().map(|file| file.generation);
        let newest_generation = files.first().map(|file| file.generation);
        let mut valid_generations = 0usize;
        let mut corrupt_files = 0usize;
        let mut latest: Option<SceneSaveMeta> = None;
        let mut corrupt_generations = Vec::new();
        for file in &files {
            match read_candidate(&file.path) {
                Candidate::Missing => continue,
                Candidate::Unreadable(_) => {
                    corrupt_files += 1;
                    corrupt_generations.push(file.generation);
                }
                Candidate::Bytes(bytes) => {
                    match scene_format::decode(&bytes, slot, file.generation) {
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
        Ok(SceneSlotSummary {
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

fn not_found(slot: &str) -> SceneSaveError {
    SceneSaveError::NotFound {
        slot: slot.to_owned(),
        generation: None,
    }
}

/// The generation after `highest`, or `GenerationExhausted` past the 16-digit
/// limit.
fn next_generation(slot: &str, highest: Option<u64>) -> Result<u64, SceneSaveError> {
    match highest {
        None => Ok(1),
        Some(highest) => highest
            .checked_add(1)
            .filter(|next| *next <= MAX_GENERATION)
            .ok_or_else(|| SceneSaveError::GenerationExhausted {
                slot: slot.to_owned(),
            }),
    }
}

/// Map a scene error during save: a text-size overflow becomes `TooLarge`.
fn scene_error(error: SceneError) -> SceneSaveError {
    match error {
        SceneError::TextTooLarge { bytes, limit } => SceneSaveError::TooLarge {
            bytes: bytes as u64,
            limit: limit as u64,
        },
        other => SceneSaveError::Scene(other),
    }
}
