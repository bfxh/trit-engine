//! CVar registry, validation, archive persistence and atomic file I/O.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::value::{
    parse_bool_strict, parse_float_strict, parse_int_strict, parse_quoted_strict, valid_name,
    CvarAccess, CvarDef, CvarRange, CvarValue, CvarValueError, SetOutcome, MAX_CVARS,
    MAX_CVAR_DESCRIPTION_LEN, MAX_CVAR_TEXT_BYTES, MAX_ENUM_VALUES,
};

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

/// A registry of named typed CVars plus console commands.
///
/// Registration validates names, descriptions, defaults and ranges; setting
/// validates permissions, read-only flags, types, finiteness and ranges before
/// writing, so a failed operation never changes a stored value. Iteration and
/// archive output are ordered by name (the map is sorted).
#[derive(Clone, Debug, Default)]
pub struct CvarRegistry {
    cvars: std::collections::BTreeMap<String, CvarDef>,
}

impl CvarRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a validated cvar.
    ///
    /// Checks, in order: name rule, description (<= 256 bytes, no control
    /// characters), duplicate name, capacity ([`MAX_CVARS`]), `value == default`,
    /// range validity and type match, and finally that the default itself
    /// satisfies the range. Floats are normalized (`-0.0` -> `0.0`).
    ///
    /// # Errors
    ///
    /// See [`CvarError`]; the registry is unchanged on error.
    pub fn register(&mut self, def: CvarDef) -> Result<(), CvarError> {
        let name = def.name.clone();
        if !valid_name(&name) {
            return Err(CvarError::InvalidName { name });
        }
        if def.description.len() > MAX_CVAR_DESCRIPTION_LEN
            || def.description.chars().any(char::is_control)
        {
            return Err(CvarError::InvalidDescription { name });
        }
        if self.cvars.contains_key(&name) {
            return Err(CvarError::DuplicateName { name });
        }
        if self.cvars.len() >= MAX_CVARS {
            return Err(CvarError::TooManyCvars { limit: MAX_CVARS });
        }
        if def.value != def.default {
            return Err(CvarError::ValueNotDefault { name });
        }
        if let Some(range) = &def.range {
            match range {
                CvarRange::Int { min, max } => {
                    if !matches!(def.default, CvarValue::Int(_)) {
                        return Err(CvarError::RangeTypeMismatch { name });
                    }
                    if min > max {
                        return Err(CvarError::InvalidRange { name });
                    }
                }
                CvarRange::Float { min, max } => {
                    if !matches!(def.default, CvarValue::Float(_)) {
                        return Err(CvarError::RangeTypeMismatch { name });
                    }
                    if !min.is_finite() || !max.is_finite() || min > max {
                        return Err(CvarError::InvalidRange { name });
                    }
                }
                CvarRange::Enum(values) => {
                    if !matches!(def.default, CvarValue::Text(_)) {
                        return Err(CvarError::RangeTypeMismatch { name });
                    }
                    if values.is_empty() || values.len() > MAX_ENUM_VALUES {
                        return Err(CvarError::InvalidRange { name });
                    }
                    let mut seen = BTreeSet::new();
                    for item in values {
                        if item.is_empty()
                            || item.len() > MAX_CVAR_TEXT_BYTES
                            || !seen.insert(item.as_str())
                        {
                            return Err(CvarError::InvalidRange { name });
                        }
                    }
                }
                CvarRange::Text { max_len } => {
                    if !matches!(def.default, CvarValue::Text(_)) {
                        return Err(CvarError::RangeTypeMismatch { name });
                    }
                    if *max_len == 0 || *max_len > MAX_CVAR_TEXT_BYTES {
                        return Err(CvarError::InvalidRange { name });
                    }
                }
            }
        }
        let normalized = validate_value(&name, &def, &def.default).map_err(|error| {
            CvarError::InvalidDefault {
                name: name.clone(),
                reason: error.to_string(),
            }
        })?;
        let mut def = def;
        def.default = normalized.clone();
        def.value = normalized;
        self.cvars.insert(name, def);
        Ok(())
    }

    /// Returns the full definition (including current value) of a cvar.
    pub fn get(&self, name: &str) -> Option<&CvarDef> {
        self.cvars.get(name)
    }

    /// Returns the current value of a cvar.
    pub fn get_value(&self, name: &str) -> Option<&CvarValue> {
        self.cvars.get(name).map(|def| &def.value)
    }

    /// Returns the current value as a `bool`, or `None` if unknown/another type.
    pub fn get_bool(&self, name: &str) -> Option<bool> {
        match self.get_value(name)? {
            CvarValue::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Returns the current value as an `i64`, or `None` if unknown/another type.
    pub fn get_int(&self, name: &str) -> Option<i64> {
        match self.get_value(name)? {
            CvarValue::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// Returns the current value as an `f64`, or `None` if unknown/another type.
    pub fn get_float(&self, name: &str) -> Option<f64> {
        match self.get_value(name)? {
            CvarValue::Float(value) => Some(*value),
            _ => None,
        }
    }

    /// Returns the current value as text, or `None` if unknown/another type.
    pub fn get_text(&self, name: &str) -> Option<&str> {
        match self.get_value(name)? {
            CvarValue::Text(value) => Some(value.as_str()),
            _ => None,
        }
    }

    /// Canonical text of a cvar's current value (`name = value` without the
    /// name), or `None` if unknown.
    pub fn format_value(&self, name: &str) -> Option<String> {
        self.get_value(name).map(CvarValue::to_text)
    }

    /// Sets a cvar from a typed value.
    ///
    /// Checks, in order: unknown name, cheat permission (`CvarAccess::Cheat`
    /// is required when `flags.cheat` is set), read-only flag, then value type,
    /// finiteness and range. Out-of-range values are rejected, never clamped.
    /// Float `-0.0` is folded to `0.0`. Setting the current value is allowed
    /// and reports `changed: false`.
    ///
    /// # Errors
    ///
    /// See [`CvarError`]; the stored value is left unchanged on error.
    pub fn set(
        &mut self,
        name: &str,
        value: CvarValue,
        access: CvarAccess,
    ) -> Result<SetOutcome, CvarError> {
        let normalized = self.prepare_set(name, &value, access)?;
        let def = self
            .cvars
            .get_mut(name)
            .ok_or_else(|| CvarError::UnknownCvar {
                name: name.to_string(),
            })?;
        let old = def.value.clone();
        let changed = old != normalized;
        def.value = normalized.clone();
        Ok(SetOutcome {
            changed,
            old,
            new: normalized,
        })
    }

    /// Sets a cvar from console/config text, parsing against its declared type.
    ///
    /// - `Bool`: exactly `true` or `false`.
    /// - `Int`: optional `-` plus decimal digits, fitting `i64`.
    /// - `Float`: a finite decimal literal (`nan`, `inf` and overflow are rejected).
    /// - `Text` (including `Enum`): the text verbatim, with no trimming or
    ///   unquoting; enum membership and length limits are enforced.
    ///
    /// Permissions and read-only flags are checked before parsing so callers
    /// get the access error regardless of the text supplied.
    ///
    /// # Errors
    ///
    /// See [`CvarError`]; the stored value is left unchanged on error.
    pub fn set_from_text(
        &mut self,
        name: &str,
        text: &str,
        access: CvarAccess,
    ) -> Result<SetOutcome, CvarError> {
        let value = {
            let def = self.cvars.get(name).ok_or_else(|| CvarError::UnknownCvar {
                name: name.to_string(),
            })?;
            if def.flags.cheat && access != CvarAccess::Cheat {
                return Err(CvarError::CheatRequired {
                    name: name.to_string(),
                });
            }
            if def.flags.readonly {
                return Err(CvarError::Readonly {
                    name: name.to_string(),
                });
            }
            let bad_text = || CvarError::BadValueText {
                name: name.to_string(),
                text: text.to_string(),
            };
            match &def.default {
                CvarValue::Bool(_) => match parse_bool_strict(text) {
                    Ok(value) => CvarValue::Bool(value),
                    Err(_) => return Err(bad_text()),
                },
                CvarValue::Int(_) => match parse_int_strict(text) {
                    Ok(value) => CvarValue::Int(value),
                    Err(_) => return Err(bad_text()),
                },
                CvarValue::Float(_) => match parse_float_strict(text) {
                    Ok(value) => CvarValue::Float(value),
                    Err(CvarValueError::NonFiniteFloat) => {
                        return Err(CvarError::NonFiniteFloat {
                            name: name.to_string(),
                        });
                    }
                    Err(_) => return Err(bad_text()),
                },
                CvarValue::Text(_) => {
                    if let Some(CvarRange::Enum(values)) = &def.range {
                        if !values.iter().any(|item| item == text) {
                            return Err(CvarError::NotInEnum {
                                name: name.to_string(),
                                value: text.to_string(),
                            });
                        }
                    }
                    CvarValue::Text(text.to_string())
                }
            }
        };
        self.set(name, value, access)
    }

    /// Resets one cvar to its default, returning whether it changed.
    ///
    /// Resetting restores the validated default, so cheat permission is not
    /// required. Read-only cvars always equal their default and report
    /// `changed: false`.
    ///
    /// # Errors
    ///
    /// [`CvarError::UnknownCvar`] if `name` is not registered.
    pub fn reset(&mut self, name: &str) -> Result<SetOutcome, CvarError> {
        let def = self
            .cvars
            .get_mut(name)
            .ok_or_else(|| CvarError::UnknownCvar {
                name: name.to_string(),
            })?;
        let old = def.value.clone();
        let new = def.default.clone();
        let changed = old != new;
        def.value = new.clone();
        Ok(SetOutcome { changed, old, new })
    }

    /// Resets every archived cvar to its default and returns how many values
    /// changed. Read-only cvars are already at their default and are untouched.
    pub fn reset_archive(&mut self) -> usize {
        let mut changed = 0;
        for def in self.cvars.values_mut() {
            if def.flags.archive && def.value != def.default {
                def.value = def.default.clone();
                changed += 1;
            }
        }
        changed
    }

    /// Number of registered cvars.
    pub fn len(&self) -> usize {
        self.cvars.len()
    }

    /// Whether no cvar is registered.
    pub fn is_empty(&self) -> bool {
        self.cvars.is_empty()
    }

    /// Registered names in ascending lexicographic order.
    pub fn names(&self) -> Vec<&str> {
        self.cvars.keys().map(String::as_str).collect()
    }

    /// Definitions in ascending name order.
    pub fn iter(&self) -> impl Iterator<Item = &CvarDef> + '_ {
        self.cvars.values()
    }

    /// Canonical archive text (`trit-cvar-archive 1`).
    ///
    /// Contains one `<name> <type> <value>` line for every cvar that has
    /// `flags.archive` set and whose current value differs from its default,
    /// sorted by name; values equal to the default are omitted so a fresh
    /// registry dumps only the header line. The output always ends in a
    /// newline and is deterministic.
    pub fn archive_dump(&self) -> String {
        let mut out = String::from(ARCHIVE_HEADER);
        out.push('\n');
        for def in self.cvars.values() {
            if def.flags.archive && def.value != def.default {
                out.push_str(&def.name);
                out.push(' ');
                out.push_str(def.value.kind());
                out.push(' ');
                out.push_str(&def.value.to_text());
                out.push('\n');
            }
        }
        out
    }

    /// Strictly applies an archive document.
    ///
    /// Grammar: the first line must be exactly `trit-cvar-archive 1`;
    /// subsequent lines are either blank, start with `#` (comment), or are
    /// `<name> <type> <value>` with single-space separators, no leading or
    /// trailing whitespace, `type` one of `bool`/`int`/`float`/`text`, and a
    /// canonical value for that type. CRLF line endings are accepted. Duplicate
    /// names, unknown types, bad values and trailing tokens are errors.
    ///
    /// Semantics: unknown cvar names are errors here, as are type mismatches,
    /// out-of-range values, readonly cvars and cheat-flagged cvars without
    /// `CvarAccess::Cheat`. The whole document is parsed and validated before
    /// any value is written, so application is atomic: on any error the
    /// registry is unchanged.
    ///
    /// # Errors
    ///
    /// See [`CvarError`]; the registry is unchanged on error.
    pub fn apply_archive(
        &mut self,
        text: &str,
        access: CvarAccess,
    ) -> Result<ArchiveReport, CvarError> {
        let entries = parse_archive(text)?;
        let mut staged: Vec<(String, CvarValue)> = Vec::with_capacity(entries.len());
        for entry in &entries {
            let normalized = self.prepare_set(&entry.name, &entry.value, access)?;
            staged.push((entry.name.clone(), normalized));
        }
        let mut applied = Vec::with_capacity(staged.len());
        for (name, value) in staged {
            if let Some(def) = self.cvars.get_mut(&name) {
                def.value = value;
            }
            applied.push(name);
        }
        Ok(ArchiveReport {
            applied,
            ignored_unknown: Vec::new(),
            rejected: Vec::new(),
        })
    }

    /// Applies an archive document leniently.
    ///
    /// The document must still be syntactically valid (header, well-formed
    /// lines, known types, parseable values, no duplicate names); syntax errors
    /// are reported before anything is applied. Semantically invalid entries
    /// are skipped instead of failing the load: unregistered names are
    /// collected in [`ArchiveReport::ignored_unknown`], and registered names
    /// whose value is rejected (type, range, permissions, read-only) are
    /// collected in [`ArchiveReport::rejected`]. Valid entries are applied in
    /// archive order.
    ///
    /// # Errors
    ///
    /// See [`CvarError`]; syntax errors leave the registry unchanged.
    pub fn apply_archive_lenient(
        &mut self,
        text: &str,
        access: CvarAccess,
    ) -> Result<ArchiveReport, CvarError> {
        let entries = parse_archive(text)?;
        let mut report = ArchiveReport::default();
        for entry in entries {
            if !self.cvars.contains_key(&entry.name) {
                report.ignored_unknown.push(entry.name);
                continue;
            }
            match self.prepare_set(&entry.name, &entry.value, access) {
                Ok(normalized) => {
                    if let Some(def) = self.cvars.get_mut(&entry.name) {
                        def.value = normalized;
                    }
                    report.applied.push(entry.name);
                }
                Err(_) => report.rejected.push(entry.name),
            }
        }
        Ok(report)
    }

    /// Writes [`CvarRegistry::archive_dump`] to `path` atomically.
    ///
    /// The bytes go to a uniquely named temporary file in the destination's
    /// directory, are fsynced, and only then renamed over `path`. If anything
    /// fails the temporary file is removed and an existing file at `path` is
    /// left untouched.
    ///
    /// # Errors
    ///
    /// [`ConfigIoError::Io`] on read/write/rename failure.
    pub fn save_archive(&self, path: impl AsRef<Path>) -> Result<(), ConfigIoError> {
        let text = self.archive_dump();
        replace_file_atomically(path.as_ref(), text.as_bytes(), "cvar").map_err(ConfigIoError::Io)
    }

    /// Reads `path` and applies it with [`CvarRegistry::apply_archive`].
    ///
    /// The file is read and validated completely before the registry is
    /// touched, so a missing, oversized or malformed file leaves it unchanged.
    ///
    /// # Errors
    ///
    /// [`ConfigIoError::Io`] for I/O failures or [`ConfigIoError::Archive`]
    /// when the document is rejected.
    pub fn load_archive(
        &mut self,
        path: impl AsRef<Path>,
        access: CvarAccess,
    ) -> Result<ArchiveReport, ConfigIoError> {
        let text = read_archive_file(path.as_ref())?;
        self.apply_archive(&text, access)
            .map_err(ConfigIoError::Archive)
    }

    /// Reads `path` and applies it with [`CvarRegistry::apply_archive_lenient`].
    ///
    /// # Errors
    ///
    /// As [`CvarRegistry::load_archive`]; semantic skips are reported in the
    /// returned [`ArchiveReport`].
    pub fn load_archive_lenient(
        &mut self,
        path: impl AsRef<Path>,
        access: CvarAccess,
    ) -> Result<ArchiveReport, ConfigIoError> {
        let text = read_archive_file(path.as_ref())?;
        self.apply_archive_lenient(&text, access)
            .map_err(ConfigIoError::Archive)
    }

    /// Validates a set without mutating, returning the normalized value.
    fn prepare_set(
        &self,
        name: &str,
        value: &CvarValue,
        access: CvarAccess,
    ) -> Result<CvarValue, CvarError> {
        let def = self.cvars.get(name).ok_or_else(|| CvarError::UnknownCvar {
            name: name.to_string(),
        })?;
        if def.flags.cheat && access != CvarAccess::Cheat {
            return Err(CvarError::CheatRequired {
                name: name.to_string(),
            });
        }
        if def.flags.readonly {
            return Err(CvarError::Readonly {
                name: name.to_string(),
            });
        }
        validate_value(name, def, value)
    }
}

/// Validates and normalizes `value` against `def`'s type and range.
fn validate_value(name: &str, def: &CvarDef, value: &CvarValue) -> Result<CvarValue, CvarError> {
    match (&def.default, value) {
        (CvarValue::Bool(_), CvarValue::Bool(value)) => Ok(CvarValue::Bool(*value)),
        (CvarValue::Int(_), CvarValue::Int(value)) => {
            if let Some(CvarRange::Int { min, max }) = &def.range {
                if *value < *min || *value > *max {
                    return Err(CvarError::IntOutOfRange {
                        name: name.to_string(),
                        value: *value,
                        min: *min,
                        max: *max,
                    });
                }
            }
            Ok(CvarValue::Int(*value))
        }
        (CvarValue::Float(_), CvarValue::Float(value)) => {
            if !value.is_finite() {
                return Err(CvarError::NonFiniteFloat {
                    name: name.to_string(),
                });
            }
            let value = if *value == 0.0 { 0.0 } else { *value };
            if let Some(CvarRange::Float { min, max }) = &def.range {
                if value < *min || value > *max {
                    return Err(CvarError::FloatOutOfRange {
                        name: name.to_string(),
                        value,
                        min: *min,
                        max: *max,
                    });
                }
            }
            Ok(CvarValue::Float(value))
        }
        (CvarValue::Text(_), CvarValue::Text(value)) => {
            match &def.range {
                Some(CvarRange::Enum(values)) => {
                    if !values.iter().any(|item| item == value) {
                        return Err(CvarError::NotInEnum {
                            name: name.to_string(),
                            value: value.clone(),
                        });
                    }
                }
                Some(CvarRange::Text { max_len }) => {
                    if value.len() > *max_len {
                        return Err(CvarError::TextTooLong {
                            name: name.to_string(),
                            len: value.len(),
                            max: *max_len,
                        });
                    }
                }
                _ => {
                    if value.len() > MAX_CVAR_TEXT_BYTES {
                        return Err(CvarError::TextTooLong {
                            name: name.to_string(),
                            len: value.len(),
                            max: MAX_CVAR_TEXT_BYTES,
                        });
                    }
                }
            }
            Ok(CvarValue::Text(value.clone()))
        }
        (expected, got) => Err(CvarError::TypeMismatch {
            name: name.to_string(),
            expected: expected.kind(),
            got: got.kind(),
        }),
    }
}

struct ArchiveEntry {
    name: String,
    value: CvarValue,
}

fn archive_syntax(line: usize, what: impl Into<String>) -> CvarError {
    CvarError::ArchiveSyntax {
        line,
        what: what.into(),
    }
}

fn parse_archive(text: &str) -> Result<Vec<ArchiveEntry>, CvarError> {
    if text.len() > MAX_ARCHIVE_BYTES {
        return Err(archive_syntax(
            0,
            format!(
                "archive is {} bytes, limit is {MAX_ARCHIVE_BYTES}",
                text.len()
            ),
        ));
    }
    let mut lines = text.split('\n');
    let header = lines.next().unwrap_or("").trim_end_matches('\r');
    if header != ARCHIVE_HEADER {
        return Err(archive_syntax(
            1,
            format!("expected header `{ARCHIVE_HEADER}`"),
        ));
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut entries = Vec::new();
    for (index, raw) in lines.enumerate() {
        let number = index + 2;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line != trimmed {
            return Err(archive_syntax(
                number,
                "leading or trailing whitespace is not allowed",
            ));
        }
        let (name, rest) = line
            .split_once(' ')
            .ok_or_else(|| archive_syntax(number, "expected `<name> <type> <value>`"))?;
        if !valid_name(name) {
            return Err(archive_syntax(number, "invalid cvar name"));
        }
        let (kind, value_text) = rest
            .split_once(' ')
            .ok_or_else(|| archive_syntax(number, "expected `<name> <type> <value>`"))?;
        if value_text.is_empty() {
            return Err(archive_syntax(number, "missing value"));
        }
        let parsed = match kind {
            "bool" => parse_bool_strict(value_text).map(CvarValue::Bool),
            "int" => parse_int_strict(value_text).map(CvarValue::Int),
            "float" => parse_float_strict(value_text).map(CvarValue::Float),
            "text" => parse_quoted_strict(value_text).map(CvarValue::Text),
            _ => return Err(archive_syntax(number, "unknown value type")),
        }
        .map_err(|error| archive_syntax(number, format!("bad {kind} value: {error}")))?;
        if !seen.insert(name.to_string()) {
            return Err(CvarError::ArchiveDuplicate {
                line: number,
                name: name.to_string(),
            });
        }
        entries.push(ArchiveEntry {
            name: name.to_string(),
            value: parsed,
        });
    }
    Ok(entries)
}

fn read_archive_file(path: &Path) -> Result<String, ConfigIoError> {
    let metadata = fs::metadata(path).map_err(ConfigIoError::Io)?;
    if metadata.len() > MAX_ARCHIVE_BYTES as u64 {
        return Err(ConfigIoError::Archive(archive_syntax(
            0,
            format!(
                "archive is {} bytes, limit is {MAX_ARCHIVE_BYTES}",
                metadata.len()
            ),
        )));
    }
    fs::read_to_string(path).map_err(ConfigIoError::Io)
}

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// Removes a staged temporary file unless the rename consumed it.
struct StageFile(Option<std::path::PathBuf>);

impl StageFile {
    fn keep(&mut self) {
        self.0 = None;
    }
}

impl Drop for StageFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Writes `bytes` to a uniquely named sibling temporary file, fsyncs it and
/// renames it over `path`, leaving any existing destination untouched on error.
pub(crate) fn replace_file_atomically(path: &Path, bytes: &[u8], tag: &str) -> io::Result<()> {
    let Some(name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "save destination needs a file name",
        ));
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for _ in 0..64 {
        let mut stage_name = std::ffi::OsString::from(".");
        stage_name.push(name);
        stage_name.push(format!(
            ".{tag}-{}-{}.tmp",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
        ));
        let stage_path = parent.join(stage_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let mut stage = StageFile(Some(stage_path.clone()));
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        written.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "write of staged file {} failed (destination untouched): {error}",
                    stage_path.display()
                ),
            )
        })?;
        if let Err(error) = fs::rename(&stage_path, path) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "atomic replace of {} failed (old destination kept): {error}",
                    path.display()
                ),
            ));
        }
        stage.keep();
        sync_parent_dir(parent);
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "temporary save names are exhausted",
    ))
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) {
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}
