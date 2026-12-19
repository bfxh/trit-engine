//! Asset source path rules.

use std::fmt;
use std::str::FromStr;

use crate::error::{CookError, PathViolation};

/// Maximum byte length of an asset source path.
pub const MAX_ASSET_PATH_BYTES: usize = 512;

/// Validates an asset source path.
///
/// Asset paths are portable relative paths with these rules:
///
/// - 1..=512 bytes, valid UTF-8;
/// - `/` is the only separator; backslashes and colons are rejected (colons
///   also reject Windows drive prefixes and alternate data streams);
/// - the path must not start with `/` (absolute paths are rejected);
/// - no component may be empty, `.`, or `..` (doubled and trailing slashes are
///   rejected);
/// - ASCII and Unicode control characters, including NUL, are rejected.
///
/// These rules are lexical: no filesystem access and no Unicode normalization
/// are performed. Matching is byte-for-byte. When reading sources, the cook
/// pipeline additionally canonicalizes the file and checks that it stays under
/// the canonical source root.
pub fn validate_asset_path(path: &str) -> Result<(), CookError> {
    let violated = |violation| CookError::InvalidPath {
        path: path.to_string(),
        violation,
    };
    if path.is_empty() {
        return Err(violated(PathViolation::Empty));
    }
    if path.len() > MAX_ASSET_PATH_BYTES {
        return Err(violated(PathViolation::TooLong {
            limit: MAX_ASSET_PATH_BYTES,
        }));
    }
    if path.starts_with('/') {
        return Err(violated(PathViolation::LeadingSlash));
    }
    if path.contains('\\') {
        return Err(violated(PathViolation::Backslash));
    }
    if path.contains(':') {
        return Err(violated(PathViolation::Colon));
    }
    if path.chars().any(char::is_control) {
        return Err(violated(PathViolation::ControlCharacter));
    }
    for component in path.split('/') {
        match component {
            "" => return Err(violated(PathViolation::EmptyComponent)),
            "." => return Err(violated(PathViolation::CurrentDirectory)),
            ".." => return Err(violated(PathViolation::ParentDirectory)),
            _ => {}
        }
    }
    Ok(())
}

/// A source path that has passed [`validate_asset_path`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetPath(String);

impl AssetPath {
    /// Validates and wraps a source path.
    pub fn new(path: impl Into<String>) -> Result<Self, CookError> {
        let path = path.into();
        validate_asset_path(&path)?;
        Ok(Self(path))
    }

    /// Returns the normalized relative path.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AssetPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for AssetPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for AssetPath {
    type Err = CookError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::new(input)
    }
}

impl TryFrom<&str> for AssetPath {
    type Error = CookError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}
