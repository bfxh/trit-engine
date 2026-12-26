//! Version constraints: comparators, `VersionReq`, API versions and requirements.
//!
//! Split out of `manifest.rs` in round 107; same code, own module.

use super::*;

/// Comparison operator of a version constraint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstraintOp {
    /// Exact version (`=` or bare); requires all three components.
    Exact,
    /// Caret range: compatible with the left-most non-zero component.
    Caret,
    /// Tilde range: allows patch-level changes when a minor is given.
    Tilde,
    /// Greater or equal.
    Ge,
    /// Greater than.
    Gt,
    /// Less or equal.
    Le,
    /// Less than.
    Lt,
}

impl fmt::Display for ConstraintOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Exact => "=",
            Self::Caret => "^",
            Self::Tilde => "~",
            Self::Ge => ">=",
            Self::Gt => ">",
            Self::Le => "<=",
            Self::Lt => "<",
        })
    }
}

/// One comparator: an operator applied to a (possibly partial) version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparator {
    /// Comparison operator.
    pub op: ConstraintOp,
    /// Right-hand side version.
    pub version: PartialVersion,
}

impl Comparator {
    pub(super) fn matches(&self, candidate: Version) -> bool {
        let lower = self.version.floor();
        match self.op {
            ConstraintOp::Exact => candidate == lower,
            ConstraintOp::Ge => candidate >= lower,
            ConstraintOp::Gt => candidate > lower,
            ConstraintOp::Le => candidate <= lower,
            ConstraintOp::Lt => candidate < lower,
            ConstraintOp::Caret => {
                candidate >= lower
                    && caret_upper(self.version).is_none_or(|upper| candidate < upper)
            }
            ConstraintOp::Tilde => {
                candidate >= lower
                    && tilde_upper(self.version).is_none_or(|upper| candidate < upper)
            }
        }
    }
}

pub(super) fn caret_upper(version: PartialVersion) -> Option<Version> {
    if version.major > 0 {
        return version
            .major
            .checked_add(1)
            .map(|major| Version::new(major, 0, 0));
    }
    match (version.minor, version.patch) {
        (None, _) => Some(Version::new(1, 0, 0)),
        (Some(0), None) => Some(Version::new(0, 1, 0)),
        (Some(0), Some(0)) => Some(Version::new(0, 0, 1)),
        (Some(0), Some(patch)) => patch.checked_add(1).map(|patch| Version::new(0, 0, patch)),
        (Some(minor), _) => minor.checked_add(1).map(|minor| Version::new(0, minor, 0)),
    }
}

pub(super) fn tilde_upper(version: PartialVersion) -> Option<Version> {
    match version.minor {
        Some(minor) => minor
            .checked_add(1)
            .map(|minor| Version::new(version.major, minor, 0)),
        None => version
            .major
            .checked_add(1)
            .map(|major| Version::new(major, 0, 0)),
    }
}

/// A version constraint: comparators combined by comma as AND; `*` (empty list) matches all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionReq {
    /// All comparators must match; an empty list is `*`.
    pub comparators: Vec<Comparator>,
}

impl VersionReq {
    /// The `*` constraint.
    pub fn any() -> Self {
        Self {
            comparators: Vec::new(),
        }
    }

    /// Parse a constraint such as `*`, `1.2.3`, `=1.2.3`, `^1.0`, `~1.2`, or `>=1.0,<2.0`.
    ///
    /// Semantics:
    /// - `*`: any version;
    /// - exact (`=1.2.3` or `1.2.3`): equal, three components required;
    /// - `^1.2.3` -> `>=1.2.3,<2.0.0`; `^0.2.3` -> `>=0.2.3,<0.3.0`;
    ///   `^0.0.3` -> `>=0.0.3,<0.0.4`; `^0.0` -> `>=0.0.0,<0.1.0`; `^0` -> `>=0.0.0,<1.0.0`;
    /// - `~1.2.3` -> `>=1.2.3,<1.3.0`; `~1.2` -> `>=1.2.0,<1.3.0`; `~1` -> `>=1.0.0,<2.0.0`;
    /// - `>=`, `>`, `<=`, `<`: compared against the missing components filled with zero.
    pub fn parse(raw: &str) -> Result<Self, ManifestError> {
        let text = raw.trim();
        let bad = |why: &str| {
            ManifestError::new(
                ManifestErrorCode::InvalidConstraint,
                None,
                format!("constraint `{raw}` {why}"),
            )
        };
        if text.is_empty() {
            return Err(bad("is empty"));
        }
        if text == "*" {
            return Ok(Self::any());
        }
        let mut comparators = Vec::new();
        for part in text.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(bad("has an empty comparator"));
            }
            if part == "*" {
                return Err(bad("uses `*` together with other comparators"));
            }
            let (op, rest) = if let Some(rest) = part.strip_prefix(">=") {
                (ConstraintOp::Ge, rest)
            } else if let Some(rest) = part.strip_prefix("<=") {
                (ConstraintOp::Le, rest)
            } else if let Some(rest) = part.strip_prefix('>') {
                (ConstraintOp::Gt, rest)
            } else if let Some(rest) = part.strip_prefix('<') {
                (ConstraintOp::Lt, rest)
            } else if let Some(rest) = part.strip_prefix('=') {
                (ConstraintOp::Exact, rest)
            } else if let Some(rest) = part.strip_prefix('^') {
                (ConstraintOp::Caret, rest)
            } else if let Some(rest) = part.strip_prefix('~') {
                (ConstraintOp::Tilde, rest)
            } else {
                (ConstraintOp::Exact, part)
            };
            let version = PartialVersion::parse(rest.trim())
                .map_err(|err| bad(&format!("has an invalid version ({})", err.message)))?;
            if op == ConstraintOp::Exact && (version.minor.is_none() || version.patch.is_none()) {
                return Err(bad("uses an exact version without major.minor.patch"));
            }
            comparators.push(Comparator { op, version });
        }
        Ok(Self { comparators })
    }

    /// Whether `version` satisfies every comparator.
    pub fn matches(&self, version: Version) -> bool {
        self.comparators
            .iter()
            .all(|comparator| comparator.matches(version))
    }
}

impl fmt::Display for VersionReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.comparators.is_empty() {
            return f.write_str("*");
        }
        for (index, comparator) in self.comparators.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{}{}", comparator.op, comparator.version)?;
        }
        Ok(())
    }
}

/// Host API version `trit-MAJOR.MINOR.PATCH`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ApiVersion {
    /// Major version: breaking changes.
    pub major: u32,
    /// Minor version: additive changes.
    pub minor: u32,
    /// Patch version: fixes.
    pub patch: u32,
}

impl ApiVersion {
    /// Build an API version.
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl fmt::Display for ApiVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "trit-{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// API requirement written in a manifest: `trit-MAJOR.MINOR` or `trit-MAJOR.MINOR.PATCH`.
///
/// Compatibility is explicit: a requirement matches host `trit-H.h.p` when `H == MAJOR` and
/// either `h > MINOR`, or `h == MINOR` and `p >= PATCH.unwrap_or(0)`. So `trit-1.0` accepts
/// every `trit-1.x.y` host (minor 0 or later, any patch) and rejects `trit-0.9.0` and
/// `trit-2.0.0`; `trit-1.2.3` accepts `1.2.3`, `1.2.9` and `1.3.0`, but not `1.2.2` or `1.1.9`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApiReq {
    /// Required major version.
    pub major: u32,
    /// Required minor version.
    pub minor: u32,
    /// Required patch when written.
    pub patch: Option<u32>,
}

impl ApiReq {
    /// Parse `trit-MAJOR.MINOR` or `trit-MAJOR.MINOR.PATCH`.
    pub fn parse(raw: &str) -> Result<Self, ManifestError> {
        let bad = |why: &str| {
            ManifestError::new(
                ManifestErrorCode::InvalidVersion,
                None,
                format!("api `{raw}` {why}"),
            )
        };
        let Some(rest) = raw.strip_prefix("trit-") else {
            return Err(bad("must start with `trit-`"));
        };
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() != 2 && parts.len() != 3 {
            return Err(bad("must be trit-MAJOR.MINOR or trit-MAJOR.MINOR.PATCH"));
        }
        let num = |part: &str| {
            let value = parse_decimal(part).ok_or_else(|| bad("has a non-numeric component"))?;
            u32::try_from(value).map_err(|_| bad("has a component above u32::MAX"))
        };
        Ok(Self {
            major: num(parts[0])?,
            minor: num(parts[1])?,
            patch: match parts.get(2) {
                Some(part) => Some(num(part)?),
                None => None,
            },
        })
    }

    /// Whether this requirement accepts `host` (see the type-level compatibility rule).
    pub fn matches(&self, host: ApiVersion) -> bool {
        host.major == self.major
            && (host.minor > self.minor
                || (host.minor == self.minor && host.patch >= self.patch.unwrap_or(0)))
    }
}

impl fmt::Display for ApiReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.patch {
            Some(patch) => write!(f, "trit-{}.{}.{}", self.major, self.minor, patch),
            None => write!(f, "trit-{}.{}", self.major, self.minor),
        }
    }
}
