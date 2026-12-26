//! `ModId`, `Version` and `PartialVersion` parsing / formatting.
//!
//! Split out of `manifest.rs` in round 107; same code, own module.

use super::*;

/// Global mod id of the form `namespace:path` (e.g. `sc:planet/earth`).
///
/// Rules: exactly one `:`, lowercase ASCII letters, digits, `_`, `-` and `/` only;
/// every segment non-empty; no dots, so `..`, empty segments, absolute paths and
/// uppercase are rejected. Maximum length is 128 bytes.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModId(String);

impl ModId {
    /// Parse and validate a mod id.
    pub fn parse(raw: &str) -> Result<Self, ManifestError> {
        if raw.is_empty() || raw.len() > 128 {
            return Err(ManifestError::new(
                ManifestErrorCode::InvalidId,
                None,
                format!("id `{raw}` must be 1..=128 bytes"),
            ));
        }
        let Some((namespace, path)) = raw.split_once(':') else {
            return Err(ManifestError::new(
                ManifestErrorCode::InvalidId,
                None,
                format!("id `{raw}` must have the form namespace:path"),
            ));
        };
        let bad = |why: &str| {
            ManifestError::new(
                ManifestErrorCode::InvalidId,
                None,
                format!("id `{raw}` {why}"),
            )
        };
        if path.contains(':') {
            return Err(bad("must contain exactly one `:`"));
        }
        if !valid_id_segment(namespace) {
            return Err(bad("has an invalid namespace segment"));
        }
        if path.is_empty() {
            return Err(bad("has an empty path"));
        }
        for segment in path.split('/') {
            if !valid_id_segment(segment) {
                return Err(bad("has an empty or invalid path segment"));
            }
        }
        Ok(Self(raw.to_owned()))
    }

    /// The id text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ModId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub(super) fn valid_id_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Basic SemVer version: `major.minor.patch`, numeric only.
///
/// Pre-release and build metadata are intentionally rejected rather than guessed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    /// Major component.
    pub major: u64,
    /// Minor component.
    pub minor: u64,
    /// Patch component.
    pub patch: u64,
}

impl Version {
    /// Build a version.
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parse `major.minor.patch` (no leading zeros, no pre-release or build suffix).
    pub fn parse(raw: &str) -> Result<Self, ManifestError> {
        let parts: Vec<&str> = raw.split('.').collect();
        if parts.len() != 3 {
            return Err(ManifestError::new(
                ManifestErrorCode::InvalidVersion,
                None,
                format!("version `{raw}` must be major.minor.patch"),
            ));
        }
        let num = |part: &str| {
            parse_decimal(part).ok_or_else(|| {
                ManifestError::new(
                    ManifestErrorCode::InvalidVersion,
                    None,
                    format!("version `{raw}` has an invalid numeric component `{part}`"),
                )
            })
        };
        Ok(Self {
            major: num(parts[0])?,
            minor: num(parts[1])?,
            patch: num(parts[2])?,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// A version that may omit minor and patch components (`1`, `1.2`, `1.2.3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartialVersion {
    /// Major component.
    pub major: u64,
    /// Minor component when written.
    pub minor: Option<u64>,
    /// Patch component when written.
    pub patch: Option<u64>,
}

impl PartialVersion {
    /// Parse one to three dot-separated numeric components.
    pub fn parse(raw: &str) -> Result<Self, ManifestError> {
        let parts: Vec<&str> = raw.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return Err(ManifestError::new(
                ManifestErrorCode::InvalidVersion,
                None,
                format!("version `{raw}` must have 1 to 3 numeric components"),
            ));
        }
        let num = |part: &str| {
            parse_decimal(part).ok_or_else(|| {
                ManifestError::new(
                    ManifestErrorCode::InvalidVersion,
                    None,
                    format!("version `{raw}` has an invalid numeric component `{part}`"),
                )
            })
        };
        Ok(Self {
            major: num(parts[0])?,
            minor: match parts.get(1) {
                Some(part) => Some(num(part)?),
                None => None,
            },
            patch: match parts.get(2) {
                Some(part) => Some(num(part)?),
                None => None,
            },
        })
    }

    /// Missing components treated as zero.
    pub fn floor(&self) -> Version {
        Version::new(self.major, self.minor.unwrap_or(0), self.patch.unwrap_or(0))
    }
}

impl fmt::Display for PartialVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.major)?;
        if let Some(minor) = self.minor {
            write!(f, ".{minor}")?;
        }
        if let Some(patch) = self.patch {
            write!(f, ".{patch}")?;
        }
        Ok(())
    }
}
