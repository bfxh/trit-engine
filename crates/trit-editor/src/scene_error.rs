//! Explicit errors for the generic scene document: nothing is clamped silently
//! and nothing is half-applied.

use std::fmt;
use std::io;

use trit_scene::{SceneError, SchemaError};

/// Why a scene document operation was rejected.
///
/// A rejected command, undo, redo or transaction call leaves the document
/// exactly as it was: same scene text, same events, same next id, same history
/// stacks and same selection. A failed `save` never moves the baseline and
/// leaves an existing destination file in place. A schema violation is
/// reported as [`SceneDocumentError::Schema`] with the same rollback contract.
#[derive(Debug)]
pub enum SceneDocumentError {
    /// A scene file could not be read or atomically written.
    Io(io::Error),
    /// A scene operation or scene text failed validation or reload.
    Scene(SceneError),
    /// A component value or unknown component violated the attached
    /// [`trit_scene::ComponentRegistry`] under the document's
    /// [`crate::SchemaPolicy`].
    Schema(SchemaError),
    /// A transaction is open, so this operation is refused.
    TransactionActive,
    /// `commit_transaction` or `rollback_transaction` was called with no open transaction.
    NoActiveTransaction,
    /// The undo stack is empty.
    NothingToUndo,
    /// The redo stack is empty.
    NothingToRedo,
}

impl fmt::Display for SceneDocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "scene file: {error}"),
            Self::Scene(error) => write!(f, "scene text: {error}"),
            Self::Schema(error) => write!(f, "component schema: {error}"),
            Self::TransactionActive => {
                write!(f, "operation not allowed while a transaction is open")
            }
            Self::NoActiveTransaction => write!(f, "no transaction is open"),
            Self::NothingToUndo => write!(f, "nothing to undo"),
            Self::NothingToRedo => write!(f, "nothing to redo"),
        }
    }
}

impl std::error::Error for SceneDocumentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Scene(error) => Some(error),
            Self::Schema(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SceneError> for SceneDocumentError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<SchemaError> for SceneDocumentError {
    fn from(error: SchemaError) -> Self {
        Self::Schema(error)
    }
}

impl From<io::Error> for SceneDocumentError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
