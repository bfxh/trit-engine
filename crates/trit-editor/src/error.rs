//! Explicit editor errors: nothing is clamped silently and nothing is half-applied.

use std::fmt;
use std::io;

use trit_world::SceneError;

/// Why an editor operation was rejected.
///
/// A rejected command, undo, redo or transaction call leaves the document
/// exactly as it was: same world text, same history stacks, same selection.
/// A failed `save` never moves the baseline and leaves an existing destination
/// file in place.
#[derive(Debug)]
pub enum EditorError {
    /// The zone is absent from the document. Zone `0` is never a valid zone.
    ZoneNotFound(u64),
    /// No body with this id exists in that zone.
    BodyNotFound {
        /// Zone that was searched.
        zone: u64,
        /// Missing body id.
        id: u64,
    },
    /// No static with this id exists in that zone.
    StaticNotFound {
        /// Zone that was searched.
        zone: u64,
        /// Missing static id.
        id: u64,
    },
    /// `SpawnBox` needs every half extent strictly greater than zero.
    NonPositiveHalf([i64; 3]),
    /// A static box had `min_mm > max_mm` on an axis.
    InvertedBounds {
        /// Offending axis: `0` = x, `1` = y, `2` = z.
        axis: usize,
    },
    /// Box arithmetic (`center ± half` or `max - min`) would leave `i64`.
    CoordinateOverflow {
        /// Offending axis: `0` = x, `1` = y, `2` = z.
        axis: usize,
    },
    /// The box would touch more broad-phase cells than [`crate::MAX_BOX_CELLS`].
    ///
    /// The arithmetic is valid, but inserting such a box would exhaust memory in the
    /// world's grids, so it is refused before the world is touched.
    BoundsTooLarge {
        /// Broad-phase cells the box would touch (saturated at `u128::MAX`).
        cells: u128,
    },
    /// A transaction is open, so this operation is refused.
    TransactionActive,
    /// `commit_transaction` or `rollback_transaction` was called with no open transaction.
    NoActiveTransaction,
    /// The undo stack is empty.
    NothingToUndo,
    /// The redo stack is empty.
    NothingToRedo,
    /// Scene text could not be parsed back into a world.
    Scene(SceneError),
    /// A scene file could not be read or atomically written.
    Io(io::Error),
}

impl fmt::Display for EditorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZoneNotFound(zone) => write!(f, "zone {zone} does not exist"),
            Self::BodyNotFound { zone, id } => {
                write!(f, "body {id} does not exist in zone {zone}")
            }
            Self::StaticNotFound { zone, id } => {
                write!(f, "static {id} does not exist in zone {zone}")
            }
            Self::NonPositiveHalf(half) => {
                write!(f, "half extents must all be > 0, got {half:?}")
            }
            Self::InvertedBounds { axis } => {
                write!(
                    f,
                    "box min corner is greater than max corner on axis {axis}"
                )
            }
            Self::CoordinateOverflow { axis } => {
                write!(f, "box arithmetic overflows i64 on axis {axis}")
            }
            Self::BoundsTooLarge { cells } => {
                write!(
                    f,
                    "box would touch {cells} broad-phase cells (limit {})",
                    crate::MAX_BOX_CELLS
                )
            }
            Self::TransactionActive => {
                write!(f, "operation not allowed while a transaction is open")
            }
            Self::NoActiveTransaction => write!(f, "no transaction is open"),
            Self::NothingToUndo => write!(f, "nothing to undo"),
            Self::NothingToRedo => write!(f, "nothing to redo"),
            Self::Scene(error) => write!(f, "scene text: {error}"),
            Self::Io(error) => write!(f, "scene file: {error}"),
        }
    }
}

impl std::error::Error for EditorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Scene(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SceneError> for EditorError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<io::Error> for EditorError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
