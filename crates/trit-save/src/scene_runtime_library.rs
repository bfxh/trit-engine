//! The runtime scene save library: multi-generation slots of
//! [`SceneRuntimeCheckpoint`] data.
//!
//! # Layout
//!
//! ```text
//! <root>/<slot>/<16-digit generation>.runtime.sav     one immutable runtime save
//! ```
//!
//! Slot names follow the same closed grammar as the legacy and scene
//! libraries: 1..=48 bytes of ASCII `[a-z0-9_-]`, validated before any path is
//! built. Labels are trimmed and must satisfy the same rule (non-empty, at most
//! 128 bytes after trimming, no control characters). Root handling matches
//! [`crate::SaveLibrary`] and [`crate::SceneSaveLibrary`]: the root may not
//! exist yet, `new` never touches the disk, and an existing non-directory root
//! is rejected.
//!
//! The `.runtime.sav` suffix is disjoint from the legacy `16 digits + .sav`
//! and generic scene `16 digits + .scene.sav` names, so all three libraries
//! can share one root and even one slot directory. Each library ignores the
//! other formats' files for numbering, listing and rotation;
//! [`SceneRuntimeSaveLibrary::delete_slot`] still removes the whole slot
//! directory, including any legacy or scene files inside it.
//!
//! # File format (`TRITRUNTIMESAVE 2`, version 1 also readable)
//!
//! New saves are written as version 2 containers:
//!
//! ```text
//! TRITRUNTIMESAVE 2\n
//! <16 lowercase hex digits: FNV-1a 64 of the body>\n
//! slot <slot>\n
//! generation <decimal generation>\n
//! label_len <byte length of the label>\n
//! label <label bytes>\n
//! tick <checkpoint.time().tick>\n
//! elapsed_ns <checkpoint.time().elapsed_ns>\n
//! entities <number of live entities in the checkpoint scene>\n
//! resources <number of named resources>\n
//! events <number of queued runtime events>\n
//! timers <number of named timers>\n
//! checkpoint_version <1|2: version of the payload checkpoint text>\n
//! payload_len <byte length of the payload>\n
//! payload_digest <32 lowercase hex digits: FNV-1a 128 of the payload>\n
//! payload\n
//! <payload_len bytes of canonical SceneRuntimeCheckpoint text>
//! ```
//!
//! The payload is the canonical text produced by
//! [`SceneRuntimeCheckpoint::try_to_text`] (bounded by
//! [`trit_scene_runtime::MAX_CHECKPOINT_BYTES`], 32 MiB) and is re-validated
//! with [`SceneRuntimeCheckpoint::from_text`] before saving. For a runtime
//! without system state the payload is the byte-identical version 1 checkpoint
//! text and `checkpoint_version` is `1`; when any registered system reports
//! state the payload is version 2 checkpoint text and `checkpoint_version` is
//! `2`. The declared `checkpoint_version` must always equal the payload's own
//! header version.
//!
//! Version 1 containers (`TRITRUNTIMESAVE 1`, the historical format) have the
//! same body without the `checkpoint_version` line and carry version 1
//! checkpoint payloads only. Every load path (`load`, `load_generation`,
//! `load_into`, `list`) accepts both container versions transparently; a
//! version 1 container yields a checkpoint with no system states, so
//! `load_into` restores the runtime data and leaves the target runtime's
//! current system state untouched (version 1 checkpoints never call
//! `load_state`). Any other container version (`TRITRUNTIMESAVE 0`,
//! `TRITRUNTIMESAVE 3`, ...) is rejected as corrupt. The digest on line 2
//! covers the body, meaning everything after the digest line, including the
//! payload; it is FNV-1a 64 rendered as 16 lowercase hex digits
//! ([`crate::body_digest`]). The `payload_digest` covers the canonical payload
//! bytes as 32 lowercase hex digits of FNV-1a 128
//! ([`crate::scene_payload_digest`]). Both detect torn writes, truncation and
//! bit rot and are explicitly **not** cryptographic: they are not MACs or
//! signatures and anyone who can write the file can recompute them.
//!
//! Parsing is strict and bounded. Before anything is allocated the file size
//! and every declared length are checked against [`crate::MAX_SAVE_BYTES`] (64
//! MiB), and before any field is read the declared length is checked against
//! the bytes that actually remain. The magic line and version, digest syntax
//! and value, field grammar (including `checkpoint_version` for version 2
//! containers), label rules, UTF-8, trailing bytes and the exact payload
//! length are all verified. The `slot` and `generation` written in the file
//! must match the directory and file name the file was found under, so copying
//! a slot file to another slot or renaming its generation is rejected. The
//! payload digest must match the payload bytes, and the payload is re-parsed
//! with [`SceneRuntimeCheckpoint::from_text`] and cross-checked against the
//! stored `tick`, `elapsed_ns`, `entities`, `resources`, `events` and `timers`
//! metadata and the payload checkpoint version. Any violation is a corrupt
//! generation, never a panic.
//!
//! # Generations, rotation and pruning
//!
//! `save` assigns `generation = max(existing numeric .runtime.sav names) + 1`.
//! Every 16-digit numeric `.runtime.sav` name counts, including files with
//! corrupt contents or a directory occupying a generation name; malformed
//! names and legacy or generic scene save names are ignored for numbering and
//! never overwritten. If a concurrent save takes the number first, the next
//! number is tried; if the 16-digit space is exhausted,
//! [`SceneRuntimeSaveError::GenerationExhausted`] is returned. While a numeric
//! file is present its number is never reused: deleting or pruning a lower
//! generation leaves a permanent gap rather than a number to refill.
//!
//! After the new generation is safely on disk, `save` keeps the highest
//! `max_generations` numeric `.runtime.sav` entries and deletes the rest,
//! never deleting the file it just wrote and never touching names outside the
//! exact `16 digits + .runtime.sav` grammar. Prune failures do not fail the
//! save: the [`SceneRuntimeSaveReceipt`] reports what was removed in `pruned`
//! and sets `prune_deferred = true` when something should have been removed
//! but could not be; the next save tries again.
//!
//! # Loading and corruption fallback
//!
//! [`SceneRuntimeSaveLibrary::load`] walks numeric runtime generation files
//! from the highest number down and returns the first one that validates.
//! Numeric entries above it that fail to read or validate are listed in
//! [`LoadedSceneRuntimeSave::ignored_corrupt_generations`] newest first and
//! set [`LoadedSceneRuntimeSave::recovered_from_corrupt`]. Corrupt entries
//! below the returned generation are not examined and not reported. A numeric
//! entry larger than [`crate::MAX_SAVE_BYTES`] is rejected from its metadata
//! alone and never read into memory; an unreadable entry is treated as
//! corrupt; an entry that disappears between listing and reading is skipped
//! without counting as corruption.
//!
//! `load` returns [`SceneRuntimeSaveError::NotFound`] with `generation: None`
//! when the slot directory is missing or holds no valid generation at all — a
//! slot whose files are all corrupt is an error, never a silent empty runtime.
//! [`SceneRuntimeSaveLibrary::load_generation`] instead reports a missing
//! generation as `NotFound { generation: Some(..) }` and a damaged file as
//! [`SceneRuntimeSaveError::Corrupt`] with the parser's reason. Neither method
//! deletes, repairs or rewrites files.
//!
//! [`SceneRuntimeSaveLibrary::load_into`] parses and validates a full
//! checkpoint before touching the target runtime, then restores it with
//! [`SceneRuntime::restore_checkpoint`]. Every failure (invalid slot, missing
//! slot, no valid generation, corrupt data, fixed-step mismatch, invalid
//! checkpoint, unknown system name, failing `load_state`) leaves the target
//! exactly as it was: `restore_checkpoint` validates completely and rolls back
//! system states before replacing any runtime field. A version 1 save (or any
//! checkpoint without system states) never calls `load_state` and keeps the
//! target's current system state; a version 2 save with system states restores
//! them into the target's registered systems in ascending name order.
//!
//! # Concurrency
//!
//! [`SceneRuntimeSaveLibrary`] methods take `&self` and the library holds no
//! locks and no mutable state. Concurrent saves to different slots are
//! independent; concurrent saves to the same slot get different generation
//! numbers via `create_new` and never overwrite each other. Rotation always
//! spares the generation its own call just wrote, but it is computed from the
//! directory as it is at that moment: with concurrent writers a slot can
//! briefly hold more than `max_generations` files, and with
//! `max_generations == 1` one writer's rotation may remove another writer's
//! newly written generation. Callers that save the same slot concurrently
//! should keep `max_generations` at least as large as the number of concurrent
//! writers, or serialize saves.
//!
//! # Limits and non-goals
//!
//! - No encryption, no authentication: the digests only detect accidental
//!   damage. Use an external signature if saves must resist tampering.
//! - Symbolic links and other writers modifying the library concurrently are
//!   not defended against; `delete_slot` removes only real directories.
//! - File contents are synced with `sync_all`; the directory entry itself is
//!   not fsynced.
//! - A checkpoint captures runtime-owned state and the private state reported
//!   by registered systems through `save_state`; the schedule itself (which
//!   systems exist and how they are ordered) is not part of a runtime save.
//! - This library does not change the legacy [`crate::SaveLibrary`],
//!   [`crate::SceneSaveLibrary`] or their formats.
//! - Not here: cloud sync, compression, background threads or UI.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use trit_scene_runtime::{SceneRuntime, SceneRuntimeCheckpoint, SceneRuntimeError};

use crate::library::{read_candidate, Candidate};
use crate::scene_payload_digest;
use crate::scene_runtime_format::{self, checkpoint_meta, DecodedRuntimeSave, Entry};
use crate::slot::{
    normalize_label_reason, prune_generation_files, validate_slot_reason, GenerationFile,
};
use crate::{MAX_GENERATION, MAX_GENERATIONS};

/// Anything a [`SceneRuntimeSaveLibrary`] operation can fail with.
///
/// Every variant is returned for bad input or bad files; none of them is
/// produced by panicking on user data or on-disk contents.
#[derive(Debug)]
pub enum SceneRuntimeSaveError {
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
    /// example from [`SceneRuntimeSaveLibrary::load`], including when every
    /// file in the slot is corrupt) and `Some` when one specific generation
    /// file was requested.
    NotFound {
        /// Slot that was looked up.
        slot: String,
        /// Specific generation, or `None` for "the newest valid generation".
        generation: Option<u64>,
    },
    /// The slot's 16-digit generation number space is exhausted.
    ///
    /// The largest file name is `9999999999999999.runtime.sav`; no further
    /// generation number can be represented, so the save is refused before
    /// anything is written.
    GenerationExhausted {
        /// Slot whose generation space is full.
        slot: String,
    },
    /// The encoded runtime save file (or its payload alone) would exceed its
    /// limit.
    ///
    /// A payload above [`trit_scene_runtime::MAX_CHECKPOINT_BYTES`] reports
    /// that limit; an encoded file above [`crate::MAX_SAVE_BYTES`] reports that
    /// one. Returned before any directory or file is created.
    TooLarge {
        /// Size the encoded file (or its payload alone) would need, in bytes.
        bytes: u64,
        /// Limit that was exceeded, in bytes.
        limit: u64,
    },
    /// The runtime checkpoint could not be captured, serialized or re-validated
    /// before saving.
    ///
    /// A failing [`SceneRuntime::checkpoint`] (for example an invalid
    /// accumulator state), a failing [`SceneRuntimeCheckpoint::try_to_text`]
    /// other than the size limit, or a payload that does not survive the
    /// save-time [`SceneRuntimeCheckpoint::from_text`] round trip is reported
    /// here.
    Runtime(SceneRuntimeError),
    /// A valid runtime save was loaded, but restoring it into the destination
    /// runtime failed.
    ///
    /// The destination runtime is left unchanged (see
    /// [`SceneRuntimeSaveLibrary::load_into`]); for example a fixed-step
    /// mismatch is reported as
    /// [`SceneRuntimeError::CheckpointFixedStepMismatch`].
    Restore(SceneRuntimeError),
}

impl fmt::Display for SceneRuntimeSaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSlot(reason) => write!(f, "invalid runtime save slot: {reason}"),
            Self::InvalidLabel(reason) => write!(f, "invalid runtime save label: {reason}"),
            Self::InvalidMaxGenerations(value) => write!(
                f,
                "max_generations must be 1..={}, got {value}",
                crate::MAX_GENERATIONS
            ),
            Self::RootNotDirectory(path) => {
                write!(
                    f,
                    "runtime save root is not a directory: {}",
                    path.display()
                )
            }
            Self::Io(error) => write!(f, "runtime save library I/O: {error}"),
            Self::Corrupt { generation, reason } => {
                write!(f, "corrupt runtime save generation {generation}: {reason}")
            }
            Self::NotFound {
                slot,
                generation: None,
            } => write!(f, "no valid runtime save in slot `{slot}`"),
            Self::NotFound {
                slot,
                generation: Some(generation),
            } => write!(
                f,
                "slot `{slot}` has no runtime save generation {generation}"
            ),
            Self::GenerationExhausted { slot } => {
                write!(f, "generation numbers are exhausted for slot `{slot}`")
            }
            Self::TooLarge { bytes, limit } => {
                write!(
                    f,
                    "runtime save would need {bytes} bytes, above the {limit}-byte limit"
                )
            }
            Self::Runtime(error) => write!(f, "runtime checkpoint not saveable: {error}"),
            Self::Restore(error) => write!(f, "runtime checkpoint not restorable: {error}"),
        }
    }
}

impl std::error::Error for SceneRuntimeSaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Runtime(error) | Self::Restore(error) => Some(error),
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

impl From<io::Error> for SceneRuntimeSaveError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Persistent metadata of one saved runtime generation.
///
/// These are the values written into the file header and cross-checked against
/// the payload when the file is read; they describe the save itself, not the
/// outcome of an operation. [`SceneRuntimeSaveReceipt`] is the operation
/// result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneRuntimeSaveMeta {
    /// Trimmed user-facing label.
    pub label: String,
    /// Slot-local generation number; also the number in the file name.
    pub generation: u64,
    /// Size of the whole `.runtime.sav` file in bytes.
    pub bytes: u64,
    /// Completed fixed steps in the saved checkpoint (`time.tick`).
    pub tick: u64,
    /// Simulated time of completed steps in the saved checkpoint
    /// (`time.elapsed_ns`).
    pub elapsed_ns: u64,
    /// Number of live entities in the saved checkpoint scene.
    pub entities: usize,
    /// Number of named resources in the saved checkpoint.
    pub resources: usize,
    /// Number of queued runtime events in the saved checkpoint.
    pub events: usize,
    /// Number of named timers in the saved checkpoint.
    pub timers: usize,
    /// FNV-1a 128 checksum of the canonical checkpoint payload text, rendered
    /// as 32 lowercase hex digits.
    ///
    /// This is a corruption check, not a cryptographic authentication code.
    pub payload_digest: String,
}

/// What one successful [`SceneRuntimeSaveLibrary::save`] (or
/// [`SceneRuntimeSaveLibrary::save_checkpoint`]) did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneRuntimeSaveReceipt {
    /// Slot the save was written to.
    pub slot: String,
    /// Generation number assigned to the new file.
    pub generation: u64,
    /// Size of the new `.runtime.sav` file in bytes.
    pub bytes: u64,
    /// Full path of the new `.runtime.sav` file.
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

/// A loaded, fully validated runtime save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedSceneRuntimeSave {
    /// Parsed and validated checkpoint, ready for restoration.
    pub checkpoint: SceneRuntimeCheckpoint,
    /// Metadata stored with the file, cross-checked against `checkpoint`.
    pub meta: SceneRuntimeSaveMeta,
    /// Generation that was loaded; equals `meta.generation`.
    pub generation: u64,
    /// `true` when at least one higher-numbered generation was ignored because
    /// it was corrupt or unreadable.
    pub recovered_from_corrupt: bool,
    /// The ignored generations, newest first; empty when the newest file was
    /// valid.
    pub ignored_corrupt_generations: Vec<u64>,
}

/// Outcome of a successful [`SceneRuntimeSaveLibrary::load_into`].
///
/// Mirrors [`LoadedSceneRuntimeSave`] without holding a second copy of the
/// checkpoint that was just restored into the target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneRuntimeLoadReceipt {
    /// Metadata stored with the loaded file, cross-checked against the
    /// checkpoint now installed in the target.
    pub meta: SceneRuntimeSaveMeta,
    /// Generation that was loaded; equals `meta.generation`.
    pub generation: u64,
    /// `true` when at least one higher-numbered generation was ignored because
    /// it was corrupt or unreadable.
    pub recovered_from_corrupt: bool,
    /// The ignored generations, newest first; empty when the newest file was
    /// valid.
    pub ignored_corrupt_generations: Vec<u64>,
}

/// Summary of one slot directory, as returned by
/// [`SceneRuntimeSaveLibrary::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneRuntimeSlotSummary {
    /// Slot name (the directory name).
    pub slot: String,
    /// Lowest generation number among the numeric `16 digits.runtime.sav`
    /// entries on disk, valid or not; `None` when the slot has no numeric
    /// entry.
    pub oldest_generation: Option<u64>,
    /// Highest generation number among the numeric `16 digits.runtime.sav`
    /// entries on disk, valid or not; `None` when the slot has no numeric
    /// entry.
    pub newest_generation: Option<u64>,
    /// How many numeric entries validated completely.
    pub valid_generations: usize,
    /// How many numeric entries failed to read or validate.
    pub corrupt_files: usize,
    /// Metadata of the highest valid generation, if any.
    pub latest: Option<SceneRuntimeSaveMeta>,
    /// `true` when at least one corrupt numeric entry is newer than `latest`
    /// (or there is no valid generation at all but there are corrupt ones),
    /// which means [`SceneRuntimeSaveLibrary::load`] would report a recovery
    /// or fail.
    pub has_corrupt_newer: bool,
}

/// Result of [`migrate_runtime_save_container`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigratedRuntimeSave {
    /// Container format version found in the input (`1` or `2`).
    pub from_version: u32,
    /// Container format version of the returned bytes (always `2`).
    pub to_version: u32,
    /// `true` when the returned canonical version 2 bytes differ from the
    /// input bytes.
    pub migrated: bool,
    /// Canonical `TRITRUNTIMESAVE 2` container bytes.
    pub bytes: Vec<u8>,
}

/// Validates a `TRITRUNTIMESAVE 1` or `TRITRUNTIMESAVE 2` container and
/// returns its canonical version 2 encoding.
///
/// The input is validated without reference to a slot directory: the embedded
/// `slot` and `generation` fields are checked for grammar and range, both
/// digests are verified, the payload is parsed as a [`SceneRuntimeCheckpoint`]
/// and all metadata (`tick`, `elapsed_ns`, `entities`, `resources`, `events`,
/// `timers`, and for version 2 containers `checkpoint_version`) is
/// cross-checked. No filesystem access happens.
///
/// - A **version 1** container is upgraded: its version 1 checkpoint payload
///   is converted to canonical version 2 checkpoint text (`to_text_v2`, so the
///   payload gains a `trit-scene-runtime-checkpoint 2` header and
///   `system_states 0`), the container is re-encoded as `TRITRUNTIMESAVE 2`
///   with `checkpoint_version 2`, the payload digest and body digest are
///   recomputed, and the result reports `from_version = 1`, `to_version = 2`,
///   `migrated = true`. The upgraded payload is semantically identical to the
///   version 1 checkpoint (no system states).
/// - A **version 2** container is re-encoded from its validated data. Because
///   decoding is strict, canonical input re-encodes to identical bytes
///   (`migrated = false`). `checkpoint_version` and the payload keep their
///   validated versions (`1` for a stateless version 1 payload, `2` for
///   version 2 payloads including stateful saves with system states).
///
/// Any malformed, corrupt or unknown-version container is rejected with
/// [`SceneRuntimeSaveError::Corrupt`] (`generation` is `0` when the container
/// could not be attributed) or [`SceneRuntimeSaveError::TooLarge`].
pub fn migrate_runtime_save_container(
    bytes: &[u8],
) -> Result<MigratedRuntimeSave, SceneRuntimeSaveError> {
    let decoded = scene_runtime_format::decode_standalone(bytes).map_err(|reason| {
        SceneRuntimeSaveError::Corrupt {
            generation: 0,
            reason,
        }
    })?;
    let from_version = u32::from(decoded.container_version);
    let checkpoint = decoded.checkpoint;
    // Version 1 containers are upgraded to version 2 checkpoint text; version
    // 2 containers keep the payload version recorded in `checkpoint_version`
    // (`to_text` re-emits v2 for v2 payloads, v1 for v1 payloads).
    let payload = if decoded.container_version == 1 {
        checkpoint.try_to_text_v2()
    } else {
        checkpoint.try_to_text()
    }
    .map_err(runtime_save_error)?;
    let verified =
        SceneRuntimeCheckpoint::from_text(&payload).map_err(SceneRuntimeSaveError::Runtime)?;
    let payload = verified.try_to_text().map_err(runtime_save_error)?;
    if verified != checkpoint {
        return Err(SceneRuntimeSaveError::Runtime(
            SceneRuntimeError::InvalidCheckpoint(
                "checkpoint state changed across migration".to_owned(),
            ),
        ));
    }
    let meta = checkpoint_meta(&verified).map_err(SceneRuntimeSaveError::Runtime)?;
    let checkpoint_version = u8::try_from(verified.format_version()).map_err(|_| {
        SceneRuntimeSaveError::Runtime(SceneRuntimeError::InvalidCheckpoint(
            "checkpoint format version is out of range".to_owned(),
        ))
    })?;
    let payload_digest = scene_payload_digest(payload.as_bytes());
    let entry = Entry {
        slot: &decoded.slot,
        generation: decoded.meta.generation,
        label: &decoded.meta.label,
        tick: meta.tick,
        elapsed_ns: meta.elapsed_ns,
        entities: meta.entities,
        resources: meta.resources,
        events: meta.events,
        timers: meta.timers,
        checkpoint_version,
        payload: &payload,
        payload_digest: &payload_digest,
    };
    let encoded = scene_runtime_format::encode(&entry)?;
    let migrated = encoded != bytes;
    Ok(MigratedRuntimeSave {
        from_version,
        to_version: 2,
        migrated,
        bytes: encoded,
    })
}

/// A user-level library of multi-generation runtime checkpoint save slots under
/// one root.
///
/// See the [module documentation](self) for the layout, file format, rotation,
/// corruption fallback and concurrency model.
#[derive(Clone, Debug)]
pub struct SceneRuntimeSaveLibrary {
    root: PathBuf,
    max_generations: usize,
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

    fn save_checkpoint_inner(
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
    fn prune(&self, slot_dir: &Path, own_generation: u64) -> (Vec<u64>, bool) {
        let files = match list_runtime_generation_files(slot_dir) {
            Ok(files) => files,
            Err(_) => return (Vec::new(), true),
        };
        prune_generation_files(files, self.max_generations, own_generation)
    }

    fn summarize(&self, slot: &str) -> Result<SceneRuntimeSlotSummary, SceneRuntimeSaveError> {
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

fn not_found(slot: &str) -> SceneRuntimeSaveError {
    SceneRuntimeSaveError::NotFound {
        slot: slot.to_owned(),
        generation: None,
    }
}

/// Map a checkpoint serialization error during save: a size overflow becomes
/// `TooLarge`, anything else stays a runtime error.
fn runtime_save_error(error: SceneRuntimeError) -> SceneRuntimeSaveError {
    match error {
        SceneRuntimeError::CheckpointTooLarge { bytes, limit } => SceneRuntimeSaveError::TooLarge {
            bytes: bytes as u64,
            limit: limit as u64,
        },
        other => SceneRuntimeSaveError::Runtime(other),
    }
}

/// The generation after `highest`, or `GenerationExhausted` past the 16-digit
/// limit.
fn next_generation(slot: &str, highest: Option<u64>) -> Result<u64, SceneRuntimeSaveError> {
    match highest {
        None => Ok(1),
        Some(highest) => highest
            .checked_add(1)
            .filter(|next| *next <= MAX_GENERATION)
            .ok_or_else(|| SceneRuntimeSaveError::GenerationExhausted {
                slot: slot.to_owned(),
            }),
    }
}

/// File name of one runtime generation inside its slot directory.
fn runtime_generation_file_name(generation: u64) -> String {
    format!("{generation:016}.runtime.sav")
}

/// Inverse of [`runtime_generation_file_name`]: exactly 16 ASCII digits plus
/// `.runtime.sav`.
///
/// Legacy `.sav` names, generic `.scene.sav` names and every other name return
/// `None` and are ignored by the runtime save library for numbering, listing
/// and rotation.
fn parse_runtime_generation_file_name(name: &str) -> Option<u64> {
    let digits = name.strip_suffix(".runtime.sav")?;
    if digits.len() != 16 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// List the runtime generation entries of `dir`, newest (highest number) first.
///
/// Only names matching the 16-digit `.runtime.sav` grammar are returned,
/// regardless of whether the entry is a readable file, a corrupt file or a
/// directory occupying the name. Legacy `.sav` files, generic `.scene.sav`
/// files and unrelated names are ignored.
fn list_runtime_generation_files(dir: &Path) -> io::Result<Vec<GenerationFile>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(generation) = parse_runtime_generation_file_name(name) else {
            continue;
        };
        files.push(GenerationFile {
            generation,
            path: entry.path(),
        });
    }
    files.sort_by_key(|file| std::cmp::Reverse(file.generation));
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_generation_file_names_round_trip_and_malformed_names_are_ignored() {
        for generation in [0, 1, 42, 123_456_789, MAX_GENERATION] {
            let name = runtime_generation_file_name(generation);
            assert_eq!(name.len(), 28);
            assert_eq!(parse_runtime_generation_file_name(&name), Some(generation));
        }
        assert_eq!(
            runtime_generation_file_name(7),
            "0000000000000007.runtime.sav"
        );
        for bad in [
            "1.runtime.sav",
            "000000000000001.runtime.sav",
            "00000000000000001.runtime.sav",
            "000000000000000A.runtime.sav",
            "0000000000000001.RUNTIME.SAV",
            "0000000000000001.runtime.sav.tmp",
            "0000000000000001.sav",
            "0000000000000001.scene.sav",
            "0000000000000001.runtime",
            "notes.txt",
            "",
            ".runtime.sav",
        ] {
            assert_eq!(parse_runtime_generation_file_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn body_digest_is_stable_and_runtime_magic_is_distinct() {
        assert_eq!(crate::body_digest(b""), "cbf29ce484222325");
        assert_eq!(crate::SCENE_RUNTIME_MAGIC, "TRITRUNTIMESAVE 1");
        assert_eq!(crate::SCENE_RUNTIME_MAGIC_V2, "TRITRUNTIMESAVE 2");
        assert_ne!(crate::SCENE_RUNTIME_MAGIC, crate::MAGIC);
        assert_ne!(crate::SCENE_RUNTIME_MAGIC, crate::SCENE_MAGIC);
        assert_ne!(crate::SCENE_RUNTIME_MAGIC_V2, crate::MAGIC);
        assert_ne!(crate::SCENE_RUNTIME_MAGIC_V2, crate::SCENE_MAGIC);
        assert_ne!(crate::SCENE_RUNTIME_MAGIC, crate::SCENE_RUNTIME_MAGIC_V2);
    }
}
