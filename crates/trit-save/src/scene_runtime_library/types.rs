//! Error type, save metadata, receipts and slot summary records.
//!
//! Split out of `scene_runtime_library.rs` in round 107; same code, own module.

use super::*;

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
