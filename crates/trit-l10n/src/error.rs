//! Localization errors and atomic file I/O errors.

use std::fmt;
use std::io;

/// Errors from localization tables, catalogs and translation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum L10nError {
    /// A locale tag violates the simplified BCP 47 rule.
    InvalidLocale {
        /// The rejected tag.
        locale: String,
    },
    /// A message key violates the `[a-z0-9_.-]` segment rule or the length limit.
    InvalidKey {
        /// The rejected key.
        key: String,
    },
    /// A message text exceeds [`MAX_TEXT_BYTES`](crate::MAX_TEXT_BYTES).
    TextTooLong {
        /// Length of the rejected text in UTF-8 bytes.
        len: usize,
        /// Maximum accepted length in bytes.
        max: usize,
    },
    /// A table already holds [`MAX_ENTRIES`](crate::MAX_ENTRIES) entries.
    TableFull {
        /// The configured limit.
        limit: usize,
    },
    /// A key appears in both tables while merging with [`MergePolicy::Error`](crate::MergePolicy::Error).
    DuplicateKey {
        /// The conflicting key.
        key: String,
    },
    /// A `trit-l10n 1` document could not be parsed.
    Parse {
        /// 1-based line number (0 for document-wide problems).
        line: usize,
        /// What was wrong there.
        what: &'static str,
    },
    /// No locale in the fallback chain defines the key.
    MissingKey {
        /// The key that was not found (for plural lookups, the last
        /// suffix-qualified candidate, e.g. `item.count.other`).
        key: String,
        /// The requested locale.
        locale: String,
    },
    /// A template contains malformed placeholder syntax.
    BadPlaceholder {
        /// Key of the template containing the problem.
        key: String,
    },
    /// An argument name violates `[a-z_][a-z0-9_]*`, 1..=32 bytes.
    InvalidArgName {
        /// The rejected argument name.
        name: String,
    },
    /// An argument value exceeds [`MAX_ARG_VALUE_BYTES`](crate::MAX_ARG_VALUE_BYTES).
    ArgTooLong {
        /// Name of the argument.
        name: String,
        /// Length of the rejected value in UTF-8 bytes.
        len: usize,
        /// Maximum accepted length in bytes.
        max: usize,
    },
    /// A placeholder has no argument and the policy is
    /// [`MissingArgPolicy::Error`](crate::MissingArgPolicy::Error).
    MissingArg {
        /// Key of the template.
        key: String,
        /// Placeholder name without braces.
        name: String,
    },
    /// A fallback chain would create a cycle (directly or through stored chains
    /// and the implicit fallback to the default locale).
    FallbackCycle {
        /// The locale whose chain was rejected.
        locale: String,
    },
    /// A fallback chain is longer than [`MAX_FALLBACKS`](crate::MAX_FALLBACKS).
    FallbackLimit {
        /// The configured limit.
        limit: usize,
    },
    /// A fallback chain lists the same locale more than once.
    FallbackDuplicate {
        /// The repeated locale.
        locale: String,
    },
}

impl fmt::Display for L10nError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLocale { locale } => write!(f, "invalid locale tag {locale:?}"),
            Self::InvalidKey { key } => write!(f, "invalid message key {key:?}"),
            Self::TextTooLong { len, max } => {
                write!(f, "message text is {len} bytes, limit is {max}")
            }
            Self::TableFull { limit } => write!(f, "localization table is full (limit {limit})"),
            Self::DuplicateKey { key } => write!(f, "duplicate message key {key:?}"),
            Self::Parse { line, what } => write!(f, "line {line}: {what}"),
            Self::MissingKey { key, locale } => {
                write!(f, "missing message {key:?} for locale {locale:?}")
            }
            Self::BadPlaceholder { key } => {
                write!(f, "message {key:?} has malformed placeholder syntax")
            }
            Self::InvalidArgName { name } => {
                write!(f, "invalid placeholder argument name {name:?}")
            }
            Self::ArgTooLong { name, len, max } => {
                write!(f, "argument {name:?} is {len} bytes, limit is {max}")
            }
            Self::MissingArg { key, name } => {
                write!(f, "message {key:?} requires argument {name:?}")
            }
            Self::FallbackCycle { locale } => {
                write!(f, "fallback chain for {locale:?} would form a cycle")
            }
            Self::FallbackLimit { limit } => {
                write!(f, "fallback chain exceeds {limit} entries")
            }
            Self::FallbackDuplicate { locale } => {
                write!(f, "fallback chain lists {locale:?} more than once")
            }
        }
    }
}

impl std::error::Error for L10nError {}

/// Errors from table `save` / `load`.
#[derive(Debug)]
pub enum L10nIoError {
    /// Reading or atomically writing the file failed.
    Io(io::Error),
    /// The file contents failed validation or parsing.
    Parse(L10nError),
}

impl fmt::Display for L10nIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "localization file I/O failed: {error}"),
            Self::Parse(error) => write!(f, "localization file rejected: {error}"),
        }
    }
}

impl std::error::Error for L10nIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Parse(error) => Some(error),
        }
    }
}

impl From<io::Error> for L10nIoError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<L10nError> for L10nIoError {
    fn from(error: L10nError) -> Self {
        Self::Parse(error)
    }
}
