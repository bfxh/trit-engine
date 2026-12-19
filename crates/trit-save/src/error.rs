//! The error type shared by the whole save library.

use std::fmt;
use std::io;
use std::path::PathBuf;

use trit_runtime::CheckpointError;

/// Anything a [`crate::SaveLibrary`] operation can fail with.
///
/// Every variant is returned for bad input or bad files; none of them is
/// produced by panicking on user data or on-disk contents.
#[derive(Debug)]
pub enum SaveError {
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
    /// example from [`crate::SaveLibrary::load`]) and `Some` when one specific
    /// generation file was requested.
    NotFound {
        /// Slot that was looked up.
        slot: String,
        /// Specific generation, or `None` for "the newest valid generation".
        generation: Option<u64>,
    },
    /// The slot's 16-digit generation number space is exhausted.
    ///
    /// The largest file name is `9999999999999999.sav`; no further generation
    /// number can be represented, so the save is refused before anything is
    /// written.
    GenerationExhausted {
        /// Slot whose generation space is full.
        slot: String,
    },
    /// The encoded save file would exceed [`crate::MAX_SAVE_BYTES`].
    ///
    /// Returned before any directory or file is created.
    TooLarge {
        /// Size the encoded file (or its payload alone) would need, in bytes.
        bytes: u64,
        /// Limit that was exceeded, in bytes.
        limit: u64,
    },
    /// The checkpoint could not be serialized and re-validated before saving.
    ///
    /// The save validates its own encoding with
    /// [`RuntimeCheckpoint::from_text`](trit_runtime::RuntimeCheckpoint::from_text)
    /// before touching the disk; this variant reports a checkpoint that does
    /// not survive that round trip.
    Checkpoint(CheckpointError),
    /// A valid save was loaded, but restoring it into the destination runtime
    /// failed.
    ///
    /// The destination runtime is left unchanged (see
    /// [`crate::SaveLibrary::load_into`]).
    Restore(CheckpointError),
}

impl fmt::Display for SaveError {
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
            Self::Io(error) => write!(f, "save library I/O: {error}"),
            Self::Corrupt { generation, reason } => {
                write!(f, "corrupt save generation {generation}: {reason}")
            }
            Self::NotFound {
                slot,
                generation: None,
            } => write!(f, "no valid save in slot `{slot}`"),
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
            Self::Checkpoint(error) => write!(f, "checkpoint not saveable: {error}"),
            Self::Restore(error) => write!(f, "checkpoint not restorable: {error}"),
        }
    }
}

impl std::error::Error for SaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Checkpoint(error) | Self::Restore(error) => Some(error),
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

impl From<io::Error> for SaveError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
