//! Manifest error codes and the `ManifestError` type.
//!
//! Split out of `manifest.rs` in round 107; same code, own module.

use super::*;

/// Error codes reported by manifest, ID, version and constraint parsing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ManifestErrorCode {
    /// Malformed TOML or an unsupported TOML construct.
    Syntax,
    /// Duplicate key, section, capability or overlapping declaration.
    Duplicate,
    /// A key that is not part of the manifest schema.
    UnknownKey,
    /// A required top-level field is missing.
    MissingField,
    /// Malformed mod id.
    InvalidId,
    /// Malformed SemVer version or API version.
    InvalidVersion,
    /// Malformed version constraint.
    InvalidConstraint,
    /// A value does not match the field's allowed values.
    InvalidValue,
    /// Malformed `entry` value.
    InvalidEntry,
    /// An entry path is not a safe relative path inside the mod directory.
    InvalidPath,
    /// A field combination that violates the manifest rules.
    BadSemantics,
}

impl ManifestErrorCode {
    /// Stable lowercase name used in diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Syntax => "syntax",
            Self::Duplicate => "duplicate",
            Self::UnknownKey => "unknown_key",
            Self::MissingField => "missing_field",
            Self::InvalidId => "invalid_id",
            Self::InvalidVersion => "invalid_version",
            Self::InvalidConstraint => "invalid_constraint",
            Self::InvalidValue => "invalid_value",
            Self::InvalidEntry => "invalid_entry",
            Self::InvalidPath => "invalid_path",
            Self::BadSemantics => "bad_semantics",
        }
    }
}

impl fmt::Display for ManifestErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A manifest parse error with an optional 1-based line number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestError {
    /// Machine-readable error class.
    pub code: ManifestErrorCode,
    /// 1-based source line when known.
    pub line: Option<u32>,
    /// Human-readable detail.
    pub message: String,
}

impl ManifestError {
    /// Build an error.
    pub fn new(code: ManifestErrorCode, line: Option<u32>, message: impl Into<String>) -> Self {
        Self {
            code,
            line,
            message: message.into(),
        }
    }

    pub(super) fn at(code: ManifestErrorCode, line: u32, message: impl Into<String>) -> Self {
        Self::new(code, Some(line), message)
    }

    pub(super) fn with_line(mut self, line: u32) -> Self {
        if self.line.is_none() {
            self.line = Some(line);
        }
        self
    }
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}: {}", self.code, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}

impl std::error::Error for ManifestError {}
