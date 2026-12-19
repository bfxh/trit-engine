//! Manifest (`mod.toml`), IDs, SemVer constraints and API ranges.
//!
//! The manifest is a restricted, valid TOML subset: top-level keys (`id`, `version`, `kind`,
//! `api`, `side`, `authority`, `determinism`, `load_phase`, `entry`), optional `[dependencies]`,
//! `[optional]`, `[conflicts]` tables (`id = "constraint"`) and a `[capabilities]` table with
//! `read`/`write` as string arrays, inline allocation tables (`read = { "world.zone" = true }`)
//! or allocation sub-tables (`[capabilities.read]` / `[capabilities.write]`).
//!
//! Supported TOML: comments, basic strings with `\\ \" \n \t \r` escapes, booleans, arrays
//! (multi-line allowed) and single-line inline tables. Not supported (rejected as syntax
//! errors): literal strings, multi-line strings, numbers, dates, `[[array]]` tables and
//! dotted keys.
//!
//! Version constraints: `*`, exact `=1.2.3` (or bare `1.2.3`, three components required),
//! `^` caret, `~` tilde, and comparisons `>=`, `>`, `<=`, `<` over partial versions
//! (`1`, `1.2`, `1.2.3`), combined by commas as AND. No OR and no guessing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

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

    fn at(code: ManifestErrorCode, line: u32, message: impl Into<String>) -> Self {
        Self::new(code, Some(line), message)
    }

    fn with_line(mut self, line: u32) -> Self {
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

fn valid_id_segment(segment: &str) -> bool {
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
    fn matches(&self, candidate: Version) -> bool {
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

fn caret_upper(version: PartialVersion) -> Option<Version> {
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

fn tilde_upper(version: PartialVersion) -> Option<Version> {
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

/// Mod kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// Data-only definitions.
    Data,
    /// Bytecode script hosted by this crate.
    Script,
    /// Native library (parsed, never loaded here).
    Native,
    /// Asset-only package.
    Asset,
    /// Full game pack.
    Game,
}

impl Kind {
    /// Parse one of `data`, `script`, `native`, `asset`, `game`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "data" => Self::Data,
            "script" => Self::Script,
            "native" => Self::Native,
            "asset" => Self::Asset,
            "game" => Self::Game,
            _ => return None,
        })
    }

    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Script => "script",
            Self::Native => "native",
            Self::Asset => "asset",
            Self::Game => "game",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which side loads the mod.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    /// Client only.
    Client,
    /// Server only.
    Server,
    /// Both sides.
    Both,
}

impl Side {
    /// Parse one of `client`, `server`, `both`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "client" => Self::Client,
            "server" => Self::Server,
            "both" => Self::Both,
            _ => return None,
        })
    }

    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Server => "server",
            Self::Both => "both",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who may change authoritative state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Authority {
    /// Authoritative on the server; requires side `server`/`both` and determinism `D1`/`D2`.
    Server,
    /// Local presentation only; requires side `client`/`both`.
    Client,
    /// Shared read plus server-validated commands; requires side `both`.
    Shared,
}

impl Authority {
    /// Parse one of `server`, `client`, `shared`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "server" => Self::Server,
            "client" => Self::Client,
            "shared" => Self::Shared,
            _ => return None,
        })
    }

    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Client => "client",
            Self::Shared => "shared",
        }
    }
}

impl fmt::Display for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Determinism class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Determinism {
    /// Visual only.
    D0,
    /// Replay-consistent on the same binary/platform.
    D1,
    /// Bit-exact across platforms.
    D2,
}

impl Determinism {
    /// Parse one of `D0`, `D1`, `D2`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "D0" => Self::D0,
            "D1" => Self::D1,
            "D2" => Self::D2,
            _ => return None,
        })
    }

    /// Canonical name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::D0 => "D0",
            Self::D1 => "D1",
            Self::D2 => "D2",
        }
    }
}

impl fmt::Display for Determinism {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Load phase, earliest to latest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LoadPhase {
    /// Data definitions only; no scripts.
    Data,
    /// Registry construction only; no scripts.
    Registry,
    /// World setup: scripts run `on_load` only.
    World,
    /// Per-tick runtime: scripts run `on_load` and `on_tick`.
    Runtime,
}

impl LoadPhase {
    /// Parse one of `data`, `registry`, `world`, `runtime`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "data" => Self::Data,
            "registry" => Self::Registry,
            "world" => Self::World,
            "runtime" => Self::Runtime,
            _ => return None,
        })
    }

    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Registry => "registry",
            Self::World => "world",
            Self::Runtime => "runtime",
        }
    }

    /// Order rank: `data` 0 < `registry` 1 < `world` 2 < `runtime` 3.
    pub fn rank(self) -> u8 {
        match self {
            Self::Data => 0,
            Self::Registry => 1,
            Self::World => 2,
            Self::Runtime => 3,
        }
    }
}

impl fmt::Display for LoadPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Entry paths relative to the mod directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Script source path (required for `kind = "script"`, rejected at load for other kinds).
    pub script: Option<String>,
    /// Optional data file or directory path.
    pub data: Option<String>,
}

/// Declared read/write capabilities. These are admission-control declarations, not a sandbox.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Capabilities {
    /// Read capabilities.
    pub read: BTreeSet<String>,
    /// Write capabilities.
    pub write: BTreeSet<String>,
}

impl Capabilities {
    /// True when neither read nor write capabilities are declared.
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.write.is_empty()
    }
}

/// A parsed and validated `mod.toml` manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// Global mod id.
    pub id: ModId,
    /// Mod version.
    pub version: Version,
    /// Mod kind.
    pub kind: Kind,
    /// Target API requirement.
    pub api: ApiReq,
    /// Load side.
    pub side: Side,
    /// Authority level.
    pub authority: Authority,
    /// Determinism class.
    pub determinism: Determinism,
    /// Load phase.
    pub load_phase: LoadPhase,
    /// Entry paths.
    pub entry: Entry,
    /// Required dependencies: id -> version constraint.
    pub dependencies: BTreeMap<ModId, VersionReq>,
    /// Optional dependencies: id -> version constraint.
    pub optional: BTreeMap<ModId, VersionReq>,
    /// Conflicts: id -> version constraint.
    pub conflicts: BTreeMap<ModId, VersionReq>,
    /// Declared capabilities.
    pub capabilities: Capabilities,
}

/// Parse and validate a `mod.toml` text.
///
/// Unknown keys, duplicates, bad ids/paths/versions and bad field combinations are rejected;
/// see the module documentation for the accepted TOML subset and the type docs for rules.
pub fn parse_manifest(text: &str) -> Result<Manifest, ManifestError> {
    let sections = TomlParser::new(text).parse_document()?;

    let mut root: BTreeMap<String, Spanned> = BTreeMap::new();
    let mut dependencies_raw: BTreeMap<String, Spanned> = BTreeMap::new();
    let mut optional_raw: BTreeMap<String, Spanned> = BTreeMap::new();
    let mut conflicts_raw: BTreeMap<String, Spanned> = BTreeMap::new();
    let mut read_caps: Option<(BTreeSet<String>, u32)> = None;
    let mut write_caps: Option<(BTreeSet<String>, u32)> = None;

    for section in sections {
        let path: Vec<&str> = section.path.iter().map(String::as_str).collect();
        match path.as_slice() {
            [] => {
                for (key, value) in section.keys {
                    root.insert(key, value);
                }
            }
            ["dependencies"] => {
                fill_constraint_table(&section.path, &mut dependencies_raw, section.keys)?;
            }
            ["optional"] => {
                fill_constraint_table(&section.path, &mut optional_raw, section.keys)?;
            }
            ["conflicts"] => {
                fill_constraint_table(&section.path, &mut conflicts_raw, section.keys)?;
            }
            ["capabilities"] => {
                for (key, node) in section.keys {
                    let line = node.line;
                    match key.as_str() {
                        "read" => {
                            let set = parse_capabilities_value(node, "capabilities.read")?;
                            set_capabilities(&mut read_caps, set, line, "capabilities.read")?;
                        }
                        "write" => {
                            let set = parse_capabilities_value(node, "capabilities.write")?;
                            set_capabilities(&mut write_caps, set, line, "capabilities.write")?;
                        }
                        other => {
                            return Err(ManifestError::at(
                                ManifestErrorCode::UnknownKey,
                                line,
                                format!("unknown key `{other}` in [capabilities]"),
                            ));
                        }
                    }
                }
            }
            ["capabilities", "read"] => {
                let set = parse_allocation_section(section.keys, "capabilities.read")?;
                set_capabilities(
                    &mut read_caps,
                    set,
                    section.header_line,
                    "capabilities.read",
                )?;
            }
            ["capabilities", "write"] => {
                let set = parse_allocation_section(section.keys, "capabilities.write")?;
                set_capabilities(
                    &mut write_caps,
                    set,
                    section.header_line,
                    "capabilities.write",
                )?;
            }
            _ => {
                return Err(ManifestError::at(
                    ManifestErrorCode::UnknownKey,
                    section.header_line,
                    format!("unknown table [{}]", section.path.join(".")),
                ));
            }
        }
    }

    for key in root.keys() {
        if !is_root_key(key) {
            let line = root.get(key).map(|node| node.line);
            return Err(ManifestError::new(
                ManifestErrorCode::UnknownKey,
                line,
                format!("unknown key `{key}`"),
            ));
        }
    }

    let id_raw = take_field(&mut root, "id")?;
    let id_line = id_raw.line;
    let id_text = expect_str(id_raw, "id")?;
    let id = ModId::parse(&id_text).map_err(|err| err.with_line(id_line))?;

    let version_raw = take_field(&mut root, "version")?;
    let version_line = version_raw.line;
    let version_text = expect_str(version_raw, "version")?;
    let version = Version::parse(&version_text).map_err(|err| err.with_line(version_line))?;

    let kind_raw = take_field(&mut root, "kind")?;
    let kind_line = kind_raw.line;
    let kind_text = expect_str(kind_raw, "kind")?;
    let kind = Kind::parse(&kind_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            kind_line,
            format!("kind `{kind_text}` is not one of data|script|native|asset|game"),
        )
    })?;

    let api_raw = take_field(&mut root, "api")?;
    let api_line = api_raw.line;
    let api_text = expect_str(api_raw, "api")?;
    let api = ApiReq::parse(&api_text).map_err(|err| err.with_line(api_line))?;

    let side_raw = take_field(&mut root, "side")?;
    let side_line = side_raw.line;
    let side_text = expect_str(side_raw, "side")?;
    let side = Side::parse(&side_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            side_line,
            format!("side `{side_text}` is not one of client|server|both"),
        )
    })?;

    let authority_raw = take_field(&mut root, "authority")?;
    let authority_line = authority_raw.line;
    let authority_text = expect_str(authority_raw, "authority")?;
    let authority = Authority::parse(&authority_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            authority_line,
            format!("authority `{authority_text}` is not one of server|client|shared"),
        )
    })?;

    let determinism_raw = take_field(&mut root, "determinism")?;
    let determinism_line = determinism_raw.line;
    let determinism_text = expect_str(determinism_raw, "determinism")?;
    let determinism = Determinism::parse(&determinism_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            determinism_line,
            format!("determinism `{determinism_text}` is not one of D0|D1|D2"),
        )
    })?;

    let load_phase_raw = take_field(&mut root, "load_phase")?;
    let load_phase_line = load_phase_raw.line;
    let load_phase_text = expect_str(load_phase_raw, "load_phase")?;
    let load_phase = LoadPhase::parse(&load_phase_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            load_phase_line,
            format!("load_phase `{load_phase_text}` is not one of data|registry|world|runtime"),
        )
    })?;

    let entry_raw = take_field(&mut root, "entry")?;
    let entry = parse_entry(entry_raw)?;

    let dependencies = parse_constraints(dependencies_raw, "dependencies")?;
    let optional = parse_constraints(optional_raw, "optional")?;
    let conflicts = parse_constraints(conflicts_raw, "conflicts")?;

    for (name, left, right) in [
        ("[dependencies] and [optional]", &dependencies, &optional),
        ("[dependencies] and [conflicts]", &dependencies, &conflicts),
        ("[optional] and [conflicts]", &optional, &conflicts),
    ] {
        if let Some(shared) = left.keys().find(|id| right.contains_key(*id)) {
            return Err(ManifestError::new(
                ManifestErrorCode::Duplicate,
                None,
                format!("`{shared}` is declared in both {name}"),
            ));
        }
    }
    if optional.contains_key(&id) {
        return Err(ManifestError::new(
            ManifestErrorCode::BadSemantics,
            None,
            format!("`{id}` cannot be an optional dependency of itself"),
        ));
    }

    let capabilities = Capabilities {
        read: read_caps.map(|(set, _)| set).unwrap_or_default(),
        write: write_caps.map(|(set, _)| set).unwrap_or_default(),
    };

    let manifest = Manifest {
        id,
        version,
        kind,
        api,
        side,
        authority,
        determinism,
        load_phase,
        entry,
        dependencies,
        optional,
        conflicts,
        capabilities,
    };
    validate_semantics(&manifest)?;
    Ok(manifest)
}

fn is_root_key(key: &str) -> bool {
    matches!(
        key,
        "id" | "version"
            | "kind"
            | "api"
            | "side"
            | "authority"
            | "determinism"
            | "load_phase"
            | "entry"
    )
}

fn validate_semantics(manifest: &Manifest) -> Result<(), ManifestError> {
    let bad = |message: String| {
        Err(ManifestError::new(
            ManifestErrorCode::BadSemantics,
            None,
            message,
        ))
    };
    if manifest.kind == Kind::Script && manifest.entry.script.is_none() {
        return bad("kind `script` requires entry.script".to_owned());
    }
    if manifest.kind == Kind::Script
        && !matches!(manifest.load_phase, LoadPhase::World | LoadPhase::Runtime)
    {
        return bad(format!(
            "kind `script` cannot run in load_phase `{}` (use world or runtime)",
            manifest.load_phase
        ));
    }
    match manifest.authority {
        Authority::Server => {
            if !matches!(manifest.side, Side::Server | Side::Both) {
                return bad(format!(
                    "authority `server` requires side server or both, found `{}`",
                    manifest.side
                ));
            }
            if manifest.determinism == Determinism::D0 {
                return bad("authority `server` requires determinism D1 or D2, found D0".to_owned());
            }
        }
        Authority::Client => {
            if !matches!(manifest.side, Side::Client | Side::Both) {
                return bad(format!(
                    "authority `client` requires side client or both, found `{}`",
                    manifest.side
                ));
            }
        }
        Authority::Shared => {
            if manifest.side != Side::Both {
                return bad(format!(
                    "authority `shared` requires side both, found `{}`",
                    manifest.side
                ));
            }
        }
    }
    Ok(())
}

fn take_field(root: &mut BTreeMap<String, Spanned>, key: &str) -> Result<Spanned, ManifestError> {
    root.remove(key).ok_or_else(|| {
        ManifestError::new(
            ManifestErrorCode::MissingField,
            None,
            format!("missing required field `{key}`"),
        )
    })
}

fn expect_str(node: Spanned, what: &str) -> Result<String, ManifestError> {
    match node.value {
        Value::Str(text) => Ok(text),
        _ => Err(ManifestError::at(
            ManifestErrorCode::InvalidValue,
            node.line,
            format!("{what} must be a string"),
        )),
    }
}

fn parse_entry(node: Spanned) -> Result<Entry, ManifestError> {
    let line = node.line;
    match node.value {
        Value::Str(text) => {
            validate_rel_path(&text).map_err(|err| err.with_line(line))?;
            Ok(Entry {
                script: Some(text),
                data: None,
            })
        }
        Value::Table(entries) => {
            let mut script = None;
            let mut data = None;
            for (key, value) in entries {
                let value_line = value.line;
                match key.as_str() {
                    "script" => {
                        let text = expect_str(value, "entry.script")?;
                        validate_rel_path(&text).map_err(|err| err.with_line(value_line))?;
                        script = Some(text);
                    }
                    "data" => {
                        let text = expect_str(value, "entry.data")?;
                        validate_rel_path(&text).map_err(|err| err.with_line(value_line))?;
                        data = Some(text);
                    }
                    other => {
                        return Err(ManifestError::at(
                            ManifestErrorCode::UnknownKey,
                            value_line,
                            format!("unknown key `{other}` in entry"),
                        ));
                    }
                }
            }
            if script.is_none() && data.is_none() {
                return Err(ManifestError::at(
                    ManifestErrorCode::InvalidEntry,
                    line,
                    "entry table must define `script` and/or `data`",
                ));
            }
            Ok(Entry { script, data })
        }
        _ => Err(ManifestError::at(
            ManifestErrorCode::InvalidEntry,
            line,
            "entry must be a path string or an inline table",
        )),
    }
}

fn validate_rel_path(raw: &str) -> Result<(), ManifestError> {
    let err = |why: &str| {
        ManifestError::new(
            ManifestErrorCode::InvalidPath,
            None,
            format!("entry path `{raw}` {why}"),
        )
    };
    if raw.is_empty() || raw.len() > 512 {
        return Err(err("must be 1..=512 bytes"));
    }
    if raw.starts_with('/') {
        return Err(err("must be relative"));
    }
    if raw.contains('\\') {
        return Err(err("must use `/` separators"));
    }
    if raw.contains(':') {
        return Err(err("must not contain `:`"));
    }
    if raw.chars().any(char::is_control) {
        return Err(err("must not contain control characters"));
    }
    let trimmed = raw.strip_suffix('/').unwrap_or(raw);
    if trimmed.is_empty() {
        return Err(err("has no path segments"));
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() {
            return Err(err("has an empty segment"));
        }
        if segment == "." || segment == ".." {
            return Err(err("must not contain `.` or `..` segments"));
        }
    }
    Ok(())
}

fn validate_capability(raw: &str) -> Result<(), ManifestError> {
    let ok = !raw.is_empty()
        && raw.len() <= 128
        && raw.split('.').all(|segment| {
            let mut chars = segment.chars();
            matches!(chars.next(), Some(first) if first.is_ascii_lowercase())
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        });
    if ok {
        Ok(())
    } else {
        Err(ManifestError::new(
            ManifestErrorCode::InvalidValue,
            None,
            format!("capability `{raw}` must be dot-separated lowercase segments"),
        ))
    }
}

fn set_capabilities(
    slot: &mut Option<(BTreeSet<String>, u32)>,
    incoming: BTreeSet<String>,
    line: u32,
    what: &str,
) -> Result<(), ManifestError> {
    if slot.is_some() {
        return Err(ManifestError::at(
            ManifestErrorCode::Duplicate,
            line,
            format!("{what} is declared more than once"),
        ));
    }
    *slot = Some((incoming, line));
    Ok(())
}

fn parse_capabilities_value(node: Spanned, what: &str) -> Result<BTreeSet<String>, ManifestError> {
    let line = node.line;
    match node.value {
        Value::Array(items) => {
            let mut set = BTreeSet::new();
            for item in items {
                let item_line = item.line;
                let text = match item.value {
                    Value::Str(text) => text,
                    _ => {
                        return Err(ManifestError::at(
                            ManifestErrorCode::InvalidValue,
                            item_line,
                            format!("{what} array entries must be capability name strings"),
                        ));
                    }
                };
                validate_capability(&text).map_err(|err| err.with_line(item_line))?;
                if !set.insert(text.clone()) {
                    return Err(ManifestError::at(
                        ManifestErrorCode::Duplicate,
                        item_line,
                        format!("duplicate capability `{text}` in {what}"),
                    ));
                }
            }
            Ok(set)
        }
        Value::Table(entries) => {
            let mut set = BTreeSet::new();
            for (name, value) in entries {
                let value_line = value.line;
                if !matches!(value.value, Value::Bool(true)) {
                    return Err(ManifestError::at(
                        ManifestErrorCode::InvalidValue,
                        value_line,
                        format!("{what} allocation `{name}` must be `true`"),
                    ));
                }
                validate_capability(&name).map_err(|err| err.with_line(value_line))?;
                if !set.insert(name.clone()) {
                    return Err(ManifestError::at(
                        ManifestErrorCode::Duplicate,
                        value_line,
                        format!("duplicate capability `{name}` in {what}"),
                    ));
                }
            }
            Ok(set)
        }
        _ => Err(ManifestError::at(
            ManifestErrorCode::InvalidValue,
            line,
            format!("{what} must be an array of names or an allocation table"),
        )),
    }
}

fn parse_allocation_section(
    keys: Vec<(String, Spanned)>,
    what: &str,
) -> Result<BTreeSet<String>, ManifestError> {
    let mut set = BTreeSet::new();
    for (name, value) in keys {
        let line = value.line;
        if !matches!(value.value, Value::Bool(true)) {
            return Err(ManifestError::at(
                ManifestErrorCode::InvalidValue,
                line,
                format!("{what} allocation `{name}` must be `true`"),
            ));
        }
        validate_capability(&name).map_err(|err| err.with_line(line))?;
        if !set.insert(name.clone()) {
            return Err(ManifestError::at(
                ManifestErrorCode::Duplicate,
                line,
                format!("duplicate capability `{name}` in {what}"),
            ));
        }
    }
    Ok(set)
}

fn parse_constraints(
    raw: BTreeMap<String, Spanned>,
    table: &str,
) -> Result<BTreeMap<ModId, VersionReq>, ManifestError> {
    let mut out = BTreeMap::new();
    for (raw_id, node) in raw {
        let line = node.line;
        let id = ModId::parse(&raw_id).map_err(|err| err.with_line(line))?;
        let text = expect_str(node, &format!("{table}.{raw_id}"))?;
        let req = VersionReq::parse(&text).map_err(|err| err.with_line(line))?;
        out.insert(id, req);
    }
    Ok(out)
}

fn fill_constraint_table(
    path: &[String],
    target: &mut BTreeMap<String, Spanned>,
    keys: Vec<(String, Spanned)>,
) -> Result<(), ManifestError> {
    for (key, value) in keys {
        if target.contains_key(&key) {
            return Err(ManifestError::at(
                ManifestErrorCode::Duplicate,
                value.line,
                format!("duplicate key `{key}` in [{}]", path.join(".")),
            ));
        }
        target.insert(key, value);
    }
    Ok(())
}

fn parse_decimal(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return None;
    }
    raw.parse::<u64>().ok()
}

// ---------------------------------------------------------------------------------------------
// Restricted TOML subset parser
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Value {
    Str(String),
    Bool(bool),
    Array(Vec<Spanned>),
    Table(Vec<(String, Spanned)>),
}

#[derive(Clone, Debug)]
struct Spanned {
    value: Value,
    line: u32,
}

struct Section {
    path: Vec<String>,
    header_line: u32,
    keys: Vec<(String, Spanned)>,
}

struct TomlParser {
    chars: Vec<char>,
    pos: usize,
    line: u32,
}

impl TomlParser {
    fn new(text: &str) -> Self {
        Self {
            chars: text.chars().collect(),
            pos: 0,
            line: 1,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        if ch == '\n' {
            self.line += 1;
        }
        Some(ch)
    }

    fn error(&self, message: impl Into<String>) -> ManifestError {
        ManifestError::at(ManifestErrorCode::Syntax, self.line, message)
    }

    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\r')) {
            self.bump();
        }
    }

    fn skip_comment(&mut self) {
        if self.peek() == Some('#') {
            while let Some(ch) = self.peek() {
                if ch == '\n' {
                    break;
                }
                self.bump();
            }
        }
    }

    fn skip_ws_comments_newlines(&mut self) {
        loop {
            self.skip_inline_ws();
            match self.peek() {
                Some('\n') => {
                    self.bump();
                }
                Some('#') => self.skip_comment(),
                _ => break,
            }
        }
    }

    fn expect_line_end(&mut self) -> Result<(), ManifestError> {
        self.skip_inline_ws();
        self.skip_comment();
        match self.peek() {
            None => Ok(()),
            Some('\n') => {
                self.bump();
                Ok(())
            }
            Some(ch) => Err(self.error(format!("unexpected trailing character `{ch}`"))),
        }
    }

    fn parse_document(mut self) -> Result<Vec<Section>, ManifestError> {
        let mut sections: Vec<Section> = Vec::new();
        let mut current = Section {
            path: Vec::new(),
            header_line: 1,
            keys: Vec::new(),
        };
        loop {
            self.skip_ws_comments_newlines();
            match self.peek() {
                None => break,
                Some('[') => {
                    sections.push(current);
                    let line = self.line;
                    self.bump();
                    if self.peek() == Some('[') {
                        return Err(self.error("arrays of tables (`[[...]]`) are not supported"));
                    }
                    let path = self.parse_header_path()?;
                    self.skip_inline_ws();
                    if self.bump() != Some(']') {
                        return Err(self.error("expected `]` to close the table header"));
                    }
                    self.expect_line_end()?;
                    if path.is_empty() {
                        return Err(self.error("empty table header"));
                    }
                    current = Section {
                        path,
                        header_line: line,
                        keys: Vec::new(),
                    };
                }
                Some(_) => {
                    let (key, line) = self.parse_key()?;
                    self.skip_inline_ws();
                    if self.peek() == Some('.') {
                        return Err(self.error("dotted keys are not supported"));
                    }
                    if self.bump() != Some('=') {
                        return Err(self.error(format!("expected `=` after key `{key}`")));
                    }
                    self.skip_inline_ws();
                    let value = self.parse_value()?;
                    self.expect_line_end()?;
                    if current.keys.iter().any(|(existing, _)| existing == &key) {
                        return Err(ManifestError::at(
                            ManifestErrorCode::Duplicate,
                            line,
                            format!("duplicate key `{key}`"),
                        ));
                    }
                    current.keys.push((key, Spanned { value, line }));
                }
            }
        }
        sections.push(current);

        let mut seen: BTreeSet<Vec<String>> = BTreeSet::new();
        for section in &sections {
            if !section.path.is_empty() && !seen.insert(section.path.clone()) {
                return Err(ManifestError::at(
                    ManifestErrorCode::Duplicate,
                    section.header_line,
                    format!("duplicate table [{}]", section.path.join(".")),
                ));
            }
        }
        Ok(sections)
    }

    fn parse_header_path(&mut self) -> Result<Vec<String>, ManifestError> {
        let mut path = Vec::new();
        loop {
            self.skip_inline_ws();
            let (segment, _) = self.parse_key()?;
            path.push(segment);
            self.skip_inline_ws();
            if self.peek() == Some('.') {
                self.bump();
                continue;
            }
            break;
        }
        Ok(path)
    }

    fn parse_key(&mut self) -> Result<(String, u32), ManifestError> {
        let line = self.line;
        match self.peek() {
            Some('"') => {
                let text = self.parse_basic_string()?;
                if text.is_empty() {
                    return Err(self.error("empty quoted key"));
                }
                Ok((text, line))
            }
            Some(ch) if is_bare_key_char(ch) => {
                let mut text = String::new();
                while let Some(ch) = self.peek() {
                    if !is_bare_key_char(ch) {
                        break;
                    }
                    text.push(ch);
                    self.bump();
                }
                Ok((text, line))
            }
            Some(ch) => Err(self.error(format!(
                "unexpected character `{ch}` where a key was expected"
            ))),
            None => Err(self.error("unexpected end of file where a key was expected")),
        }
    }

    fn parse_value(&mut self) -> Result<Value, ManifestError> {
        match self.peek() {
            Some('"') => Ok(Value::Str(self.parse_basic_string()?)),
            Some('[') => self.parse_array(),
            Some('{') => self.parse_inline_table(),
            Some('\'') => Err(self.error("literal strings (`'...'`) are not supported")),
            Some(ch) if ch.is_ascii_alphabetic() => {
                let mut word = String::new();
                while let Some(ch) = self.peek() {
                    if !ch.is_ascii_alphabetic() {
                        break;
                    }
                    word.push(ch);
                    self.bump();
                }
                match word.as_str() {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    _ => Err(self.error(format!("unsupported value `{word}`"))),
                }
            }
            Some(ch) => Err(self.error(format!("unsupported value starting with `{ch}`"))),
            None => Err(self.error("unexpected end of file where a value was expected")),
        }
    }

    fn parse_basic_string(&mut self) -> Result<String, ManifestError> {
        let start_line = self.line;
        if self.bump() != Some('"') {
            return Err(self.error("expected `\"`"));
        }
        if self.peek() == Some('"') && self.peek_at(1) == Some('"') {
            return Err(self.error("multi-line strings (`\"\"\"...\"\"\"`) are not supported"));
        }
        let mut out = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(ManifestError::at(
                    ManifestErrorCode::Syntax,
                    start_line,
                    "unterminated string",
                ));
            };
            match ch {
                '"' => return Ok(out),
                '\n' => {
                    return Err(ManifestError::at(
                        ManifestErrorCode::Syntax,
                        start_line,
                        "unterminated string",
                    ));
                }
                '\\' => {
                    let Some(escaped) = self.bump() else {
                        return Err(ManifestError::at(
                            ManifestErrorCode::Syntax,
                            start_line,
                            "unterminated escape sequence",
                        ));
                    };
                    match escaped {
                        '\\' => out.push('\\'),
                        '"' => out.push('"'),
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        other => {
                            return Err(self.error(format!("unsupported escape `\\{other}`")));
                        }
                    }
                }
                ch if ch.is_control() && ch != '\t' => {
                    return Err(self.error("control character in string"));
                }
                ch => out.push(ch),
            }
        }
    }

    fn parse_array(&mut self) -> Result<Value, ManifestError> {
        self.bump();
        let mut items = Vec::new();
        loop {
            self.skip_ws_comments_newlines();
            if self.peek() == Some(']') {
                self.bump();
                return Ok(Value::Array(items));
            }
            let line = self.line;
            let value = self.parse_value()?;
            items.push(Spanned { value, line });
            self.skip_ws_comments_newlines();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(']') => {
                    self.bump();
                    return Ok(Value::Array(items));
                }
                Some(ch) => {
                    return Err(self.error(format!("expected `,` or `]` in array, found `{ch}`")));
                }
                None => return Err(self.error("unterminated array")),
            }
        }
    }

    fn parse_inline_table(&mut self) -> Result<Value, ManifestError> {
        self.bump();
        let mut entries: Vec<(String, Spanned)> = Vec::new();
        self.skip_inline_ws();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(Value::Table(entries));
        }
        loop {
            self.skip_inline_ws();
            let (key, key_line) = self.parse_key()?;
            self.skip_inline_ws();
            if self.peek() == Some('.') {
                return Err(self.error("dotted keys are not supported"));
            }
            if self.bump() != Some('=') {
                return Err(self.error(format!("expected `=` after key `{key}`")));
            }
            self.skip_inline_ws();
            let line = self.line;
            let value = self.parse_value()?;
            if entries.iter().any(|(existing, _)| existing == &key) {
                return Err(ManifestError::at(
                    ManifestErrorCode::Duplicate,
                    key_line,
                    format!("duplicate key `{key}`"),
                ));
            }
            entries.push((key, Spanned { value, line }));
            self.skip_inline_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                    self.skip_inline_ws();
                    if self.peek() == Some('}') {
                        return Err(self.error("trailing comma in inline table"));
                    }
                }
                Some('}') => {
                    self.bump();
                    return Ok(Value::Table(entries));
                }
                Some('\n') | None => return Err(self.error("unterminated inline table")),
                Some(ch) => {
                    return Err(self.error(format!(
                        "expected `,` or `}}` in inline table, found `{ch}`"
                    )));
                }
            }
        }
    }
}

fn is_bare_key_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}
