//! Archive constants, `CvarError`, `ArchiveReport` and `ConfigIoError`.
//!
//! Split out of `registry.rs` in round 107; same code, own module.

use super::*;

/// First line of every archive document.
pub const ARCHIVE_HEADER: &str = "trit-cvar-archive 1";

/// Largest archive document accepted for parsing, in bytes (1 MiB).
pub const MAX_ARCHIVE_BYTES: usize = 1024 * 1024;

/// Errors produced by registry, value and archive operations.
///
/// Every error leaves the registry unchanged: validation, permission and range
/// checks all complete before a stored value is written.
#[derive(Clone, Debug, PartialEq)]
pub enum CvarError {
    /// A cvar name violates `[a-z0-9_.-]`, 1..=64 bytes.
    InvalidName {
        /// The rejected name.
        name: String,
    },
    /// A description exceeds 256 bytes or contains a control character.
    InvalidDescription {
        /// Name of the cvar being registered.
        name: String,
    },
    /// A cvar with this name is already registered.
    DuplicateName {
        /// The duplicated name.
        name: String,
    },
    /// The registry already holds [`MAX_CVARS`] cvars.
    TooManyCvars {
        /// The configured limit.
        limit: usize,
    },
    /// `CvarDef::value` differed from `CvarDef::default` at registration.
    ValueNotDefault {
        /// Name of the rejected cvar.
        name: String,
    },
    /// The default value violated its declared range or type rules.
    InvalidDefault {
        /// Name of the rejected cvar.
        name: String,
        /// Human-readable reason.
        reason: String,
    },
    /// The range variant does not match the default value's type.
    RangeTypeMismatch {
        /// Name of the rejected cvar.
        name: String,
    },
    /// Range bounds, enum items or length limits are invalid.
    InvalidRange {
        /// Name of the rejected cvar.
        name: String,
    },
    /// No cvar with this name is registered.
    UnknownCvar {
        /// The unknown name.
        name: String,
    },
    /// The value variant does not match the cvar's declared type.
    TypeMismatch {
        /// Name of the cvar.
        name: String,
        /// Declared type name.
        expected: &'static str,
        /// Supplied value's type name.
        got: &'static str,
    },
    /// A float value was NaN or infinite.
    NonFiniteFloat {
        /// Name of the cvar.
        name: String,
    },
    /// An integer was outside its inclusive bounds.
    IntOutOfRange {
        /// Name of the cvar.
        name: String,
        /// Rejected value.
        value: i64,
        /// Lower bound.
        min: i64,
        /// Upper bound.
        max: i64,
    },
    /// A float was outside its inclusive bounds.
    FloatOutOfRange {
        /// Name of the cvar.
        name: String,
        /// Rejected value.
        value: f64,
        /// Lower bound.
        min: f64,
        /// Upper bound.
        max: f64,
    },
    /// A text value is not one of the allowed enum items.
    NotInEnum {
        /// Name of the cvar.
        name: String,
        /// Rejected text.
        value: String,
    },
    /// A text value exceeds its byte limit.
    TextTooLong {
        /// Name of the cvar.
        name: String,
        /// Supplied length in bytes.
        len: usize,
        /// Maximum accepted length in bytes.
        max: usize,
    },
    /// Changing this cvar requires [`CvarAccess::Cheat`].
    CheatRequired {
        /// Name of the cvar.
        name: String,
    },
    /// The cvar is read-only.
    Readonly {
        /// Name of the cvar.
        name: String,
    },
    /// Text could not be parsed as the cvar's declared type.
    BadValueText {
        /// Name of the cvar.
        name: String,
        /// The rejected text.
        text: String,
    },
    /// An archive document was structurally malformed.
    ArchiveSyntax {
        /// 1-based line number (0 for document-wide problems).
        line: usize,
        /// What was wrong there.
        what: String,
    },
    /// An archive document listed the same cvar twice.
    ArchiveDuplicate {
        /// 1-based line number of the second occurrence.
        line: usize,
        /// The duplicated cvar name.
        name: String,
    },
}

impl fmt::Display for CvarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName { name } => write!(
                f,
                "invalid cvar name {name:?}: expected 1..=64 characters from [a-z0-9_.-]"
            ),
            Self::InvalidDescription { name } => write!(
                f,
                "invalid description for cvar {name:?}: at most {MAX_CVAR_DESCRIPTION_LEN} bytes, no control characters"
            ),
            Self::DuplicateName { name } => write!(f, "cvar {name:?} is already registered"),
            Self::TooManyCvars { limit } => write!(f, "cvar registry is full (limit {limit})"),
            Self::ValueNotDefault { name } => {
                write!(f, "cvar {name:?} definition value must equal its default")
            }
            Self::InvalidDefault { name, reason } => {
                write!(f, "invalid default for cvar {name:?}: {reason}")
            }
            Self::RangeTypeMismatch { name } => {
                write!(f, "range of cvar {name:?} does not match its default type")
            }
            Self::InvalidRange { name } => write!(f, "invalid range for cvar {name:?}"),
            Self::UnknownCvar { name } => write!(f, "unknown cvar {name:?}"),
            Self::TypeMismatch {
                name,
                expected,
                got,
            } => write!(
                f,
                "cvar {name:?} expects {expected}, got {got}"
            ),
            Self::NonFiniteFloat { name } => {
                write!(f, "cvar {name:?} requires a finite float")
            }
            Self::IntOutOfRange {
                name,
                value,
                min,
                max,
            } => write!(
                f,
                "cvar {name:?} value {value} is outside {min}..={max}"
            ),
            Self::FloatOutOfRange {
                name,
                value,
                min,
                max,
            } => write!(
                f,
                "cvar {name:?} value {value} is outside {min}..={max}"
            ),
            Self::NotInEnum { name, value } => write!(
                f,
                "cvar {name:?} does not allow value {value:?}"
            ),
            Self::TextTooLong { name, len, max } => write!(
                f,
                "cvar {name:?} text is {len} bytes, limit is {max}"
            ),
            Self::CheatRequired { name } => {
                write!(f, "cvar {name:?} requires cheat access")
            }
            Self::Readonly { name } => write!(f, "cvar {name:?} is read-only"),
            Self::BadValueText { name, text } => {
                write!(f, "cvar {name:?} cannot parse value {text:?}")
            }
            Self::ArchiveSyntax { line, what } => {
                write!(f, "archive line {line}: {what}")
            }
            Self::ArchiveDuplicate { line, name } => {
                write!(f, "archive line {line}: duplicate cvar {name:?}")
            }
        }
    }
}

impl std::error::Error for CvarError {}

/// What a lenient archive load applied, skipped or rejected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveReport {
    /// Names whose values were applied, in archive order.
    pub applied: Vec<String>,
    /// Names that are not registered, in archive order.
    pub ignored_unknown: Vec<String>,
    /// Registered names whose entry was rejected (range, type, permissions,
    /// read-only), in archive order.
    pub rejected: Vec<String>,
}

/// Errors from [`CvarRegistry::save_archive`] and the `load_archive*` methods.
#[derive(Debug)]
pub enum ConfigIoError {
    /// Reading or atomically writing the file failed.
    Io(io::Error),
    /// The file contents were not a valid archive for this registry.
    Archive(CvarError),
}

impl fmt::Display for ConfigIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "archive I/O failed: {error}"),
            Self::Archive(error) => write!(f, "archive rejected: {error}"),
        }
    }
}

impl std::error::Error for ConfigIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Archive(error) => Some(error),
        }
    }
}

impl From<CvarError> for ConfigIoError {
    fn from(error: CvarError) -> Self {
        Self::Archive(error)
    }
}

impl From<io::Error> for ConfigIoError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
