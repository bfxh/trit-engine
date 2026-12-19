//! CVar values, ranges, flags and definitions.
//!
//! All parsing and formatting here is deterministic, strict and allocation
//! bounded: a value round-trips through [`CvarValue::to_text`] and
//! [`CvarValue::parse`] without losing its type or bits (floats are formatted
//! with Rust's shortest round-trip decimal representation).

use std::fmt;

/// Longest allowed CVar name in bytes.
pub const MAX_CVAR_NAME_LEN: usize = 64;

/// Longest allowed CVar description in bytes.
pub const MAX_CVAR_DESCRIPTION_LEN: usize = 256;

/// Hard upper bound on any text CVar value in bytes.
///
/// A `CvarRange::Text { max_len }` limit may be smaller, never larger.
pub const MAX_CVAR_TEXT_BYTES: usize = 1024;

/// Largest number of entries allowed in a `CvarRange::Enum`.
pub const MAX_ENUM_VALUES: usize = 256;

/// Largest number of CVars a [`CvarRegistry`](crate::CvarRegistry) holds.
pub const MAX_CVARS: usize = 1024;

/// A typed CVar value.
///
/// # Equality and floats
///
/// Floats are compared by IEEE-754 bit pattern after folding `-0.0` to `+0.0`,
/// so `Float(-0.0) == Float(0.0)`. That makes equality a true equivalence
/// relation and lets the enum implement [`Eq`]. NaN never appears in a
/// registry (registration and every setter reject non-finite floats), but a
/// hand-constructed `Float(f64::NAN)` compares equal only to a NaN with the
/// same bit pattern.
#[derive(Clone, Debug)]
pub enum CvarValue {
    /// Boolean flag.
    Bool(bool),
    /// Signed 64-bit integer.
    Int(i64),
    /// Finite 64-bit float; non-finite values are rejected by the registry.
    Float(f64),
    /// UTF-8 text, at most [`MAX_CVAR_TEXT_BYTES`] bytes (or a smaller range limit).
    Text(String),
}

impl CvarValue {
    /// The type name used in archives: `"bool"`, `"int"`, `"float"` or `"text"`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Text(_) => "text",
        }
    }

    /// Canonical textual form used by the console and the archive format.
    ///
    /// - `Bool`: `true` or `false`.
    /// - `Int`: decimal digits with an optional leading `-`.
    /// - `Float`: Rust's shortest round-trip `Debug` form (`1.0`, `0.5`,
    ///   `1e300`) with `-0.0` folded to `0.0`. Non-finite floats format as
    ///   `NaN`/`inf`/`-inf`, which [`CvarValue::parse`] rejects.
    /// - `Text`: double-quoted with escapes (`\\`, `\"`, `\n`, `\r`, `\t`,
    ///   other control characters as `\u{hex}`).
    ///
    /// [`CvarValue::parse`] inverts this output for every value the registry
    /// accepts (and for any finite float, including integral ones such as `2.0`).
    pub fn to_text(&self) -> String {
        match self {
            Self::Bool(value) => value.to_string(),
            Self::Int(value) => value.to_string(),
            Self::Float(value) => {
                let value = if *value == 0.0 { 0.0 } else { *value };
                format!("{value:?}")
            }
            Self::Text(value) => quote_text(value),
        }
    }

    /// Parses the canonical (untyped) value syntax used by [`CvarValue::to_text`].
    ///
    /// Grammar, applied to the whole input with no surrounding whitespace:
    ///
    /// - `true` / `false` -> `Bool`.
    /// - A quoted string `"..."` (escapes `\\`, `\"`, `\n`, `\r`, `\t`,
    ///   `\u{HEX}`) -> `Text`.
    /// - Optional `-` followed by one or more ASCII digits -> `Int` (fails on
    ///   `i64` overflow instead of silently widening to a float).
    /// - Any other numeric literal (`1.5`, `.5`, `1e3`, `-0.0`, or the
    ///   non-finite spellings `nan`/`inf`/`infinity`) -> `Float`; non-finite
    ///   results are rejected with [`CvarValueError::NonFiniteFloat`].
    /// - Any other non-empty text that does not start with a digit, sign or
    ///   `.` is returned verbatim as `Text`.
    ///
    /// For a typed cvar prefer [`CvarRegistry::set_from_text`](crate::CvarRegistry::set_from_text),
    /// which parses against the cvar's declared type instead of guessing.
    pub fn parse(text: &str) -> Result<Self, CvarValueError> {
        if text.is_empty() {
            return Err(CvarValueError::Empty);
        }
        if text.trim() != text {
            return Err(CvarValueError::Whitespace);
        }
        match text {
            "true" => return Ok(Self::Bool(true)),
            "false" => return Ok(Self::Bool(false)),
            _ => {}
        }
        if text.starts_with('"') {
            return parse_quoted_strict(text).map(Self::Text);
        }
        if looks_like_int(text) {
            return parse_int_strict(text).map(Self::Int);
        }
        let numeric_start = matches!(text.as_bytes()[0], b'0'..=b'9' | b'-' | b'+' | b'.');
        if numeric_start || text.parse::<f64>().is_ok() {
            return parse_float_strict(text).map(Self::Float);
        }
        Ok(Self::Text(text.to_string()))
    }
}

impl PartialEq for CvarValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => {
                canonical_float_bits(*a) == canonical_float_bits(*b)
            }
            (Self::Text(a), Self::Text(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for CvarValue {}

impl fmt::Display for CvarValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text())
    }
}

/// Why a value literal could not be parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CvarValueError {
    /// The input was empty.
    Empty,
    /// The input has leading or trailing whitespace.
    Whitespace,
    /// A boolean literal was not `true` or `false`.
    BadBool,
    /// An integer was malformed or overflowed `i64`.
    BadInt,
    /// A float was malformed.
    BadFloat,
    /// A float literal evaluated to NaN or infinity.
    NonFiniteFloat,
    /// A quoted text was unterminated, contained a raw control character, or
    /// had trailing characters after the closing quote.
    BadText,
    /// A backslash escape inside quoted text was invalid.
    BadEscape,
}

impl fmt::Display for CvarValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("value text is empty"),
            Self::Whitespace => {
                f.write_str("value text must not have leading or trailing whitespace")
            }
            Self::BadBool => f.write_str("expected `true` or `false`"),
            Self::BadInt => f.write_str("expected a decimal 64-bit integer"),
            Self::BadFloat => f.write_str("expected a finite decimal number"),
            Self::NonFiniteFloat => {
                f.write_str("float must be finite (NaN and infinity are rejected)")
            }
            Self::BadText => f.write_str("malformed quoted text"),
            Self::BadEscape => f.write_str("invalid escape sequence in quoted text"),
        }
    }
}

impl std::error::Error for CvarValueError {}

/// Range constraint attached to a CVar definition.
///
/// Out-of-range values are always rejected (never clamped), leaving the stored
/// value unchanged.
#[derive(Clone, Debug, PartialEq)]
pub enum CvarRange {
    /// Inclusive integer bounds; applies to `Int` cvars.
    Int {
        /// Smallest accepted value.
        min: i64,
        /// Largest accepted value.
        max: i64,
    },
    /// Inclusive finite float bounds; applies to `Float` cvars.
    Float {
        /// Smallest accepted value.
        min: f64,
        /// Largest accepted value.
        max: f64,
    },
    /// Allowed text values; applies to `Text` cvars. Values are matched
    /// exactly and the list must be non-empty with unique items.
    Enum(Vec<String>),
    /// Maximum text length in bytes (`1..=MAX_CVAR_TEXT_BYTES`); applies to
    /// `Text` cvars.
    Text {
        /// Largest accepted length in UTF-8 bytes.
        max_len: usize,
    },
}

/// Behavioural flags of a CVar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CvarFlags {
    /// Only [`CvarAccess::Cheat`] callers may change the value.
    pub cheat: bool,
    /// The value is included in [`CvarRegistry::archive_dump`](crate::CvarRegistry::archive_dump)
    /// when it differs from the default.
    pub archive: bool,
    /// The value can never be changed after registration.
    pub readonly: bool,
}

impl CvarFlags {
    /// No flags set.
    pub const fn new() -> Self {
        Self {
            cheat: false,
            archive: false,
            readonly: false,
        }
    }

    /// Sets [`CvarFlags::cheat`].
    pub const fn with_cheat(mut self) -> Self {
        self.cheat = true;
        self
    }

    /// Sets [`CvarFlags::archive`].
    pub const fn with_archive(mut self) -> Self {
        self.archive = true;
        self
    }

    /// Sets [`CvarFlags::readonly`].
    pub const fn with_readonly(mut self) -> Self {
        self.readonly = true;
        self
    }
}

/// Complete definition and current state of one CVar.
///
/// Build definitions with [`CvarDef::new`] and the `with_*` helpers, then hand
/// them to [`CvarRegistry::register`](crate::CvarRegistry::register). `value`
/// must equal `default` at registration time.
#[derive(Clone, Debug, PartialEq)]
pub struct CvarDef {
    /// Registered name; rule `[a-z0-9_.-]`, 1..=64 bytes.
    pub name: String,
    /// Value the cvar was registered with and returns to on reset.
    pub default: CvarValue,
    /// Current value.
    pub value: CvarValue,
    /// Optional range constraint; must match the default's type.
    pub range: Option<CvarRange>,
    /// Access and persistence flags.
    pub flags: CvarFlags,
    /// Single-line human description, at most 256 bytes, no control characters.
    pub description: String,
}

impl CvarDef {
    /// Creates a definition whose current `value` equals `default`.
    pub fn new(
        name: impl Into<String>,
        default: CvarValue,
        description: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            value: default.clone(),
            default,
            range: None,
            flags: CvarFlags::default(),
            description: description.into(),
        }
    }

    /// Attaches a range constraint.
    pub fn with_range(mut self, range: CvarRange) -> Self {
        self.range = Some(range);
        self
    }

    /// Replaces the flags.
    pub fn with_flags(mut self, flags: CvarFlags) -> Self {
        self.flags = flags;
        self
    }

    /// Marks the cvar as cheat-only.
    pub fn with_cheat(mut self) -> Self {
        self.flags.cheat = true;
        self
    }

    /// Marks the cvar as archived.
    pub fn with_archive(mut self) -> Self {
        self.flags.archive = true;
        self
    }

    /// Marks the cvar as read-only.
    pub fn with_readonly(mut self) -> Self {
        self.flags.readonly = true;
        self
    }
}

/// Who is changing a CVar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CvarAccess {
    /// Normal console / config access: cheat-flagged cvars are rejected.
    Normal,
    /// Cheat-enabled access: allowed to change cheat-flagged cvars.
    Cheat,
}

/// Result of a successful set or reset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetOutcome {
    /// Whether the stored value actually changed.
    pub changed: bool,
    /// Value before the operation.
    pub old: CvarValue,
    /// Value after the operation.
    pub new: CvarValue,
}

/// Returns whether `name` satisfies the cvar name rule `[a-z0-9_.-]`, 1..=64 bytes.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_CVAR_NAME_LEN
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

/// Canonical float bits with `-0.0` folded to `+0.0`.
fn canonical_float_bits(value: f64) -> u64 {
    if value == 0.0 {
        0.0_f64.to_bits()
    } else {
        value.to_bits()
    }
}

/// Parses `true` or `false` exactly.
pub(crate) fn parse_bool_strict(text: &str) -> Result<bool, CvarValueError> {
    match text {
        "true" => Ok(true),
        "false" => Ok(false),
        "" => Err(CvarValueError::Empty),
        _ => Err(CvarValueError::BadBool),
    }
}

fn looks_like_int(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Parses an optional `-` followed by ASCII digits into an `i64`.
pub(crate) fn parse_int_strict(text: &str) -> Result<i64, CvarValueError> {
    if text.is_empty() {
        return Err(CvarValueError::Empty);
    }
    if !looks_like_int(text) {
        return Err(CvarValueError::BadInt);
    }
    text.parse::<i64>().map_err(|_| CvarValueError::BadInt)
}

/// Parses a finite decimal float with no whitespace, underscores or hex.
pub(crate) fn parse_float_strict(text: &str) -> Result<f64, CvarValueError> {
    if text.is_empty() {
        return Err(CvarValueError::Empty);
    }
    if text
        .chars()
        .any(|c| c.is_whitespace() || c == '_' || c.is_control())
    {
        return Err(CvarValueError::BadFloat);
    }
    let value: f64 = text.parse().map_err(|_| CvarValueError::BadFloat)?;
    if !value.is_finite() {
        return Err(CvarValueError::NonFiniteFloat);
    }
    Ok(if value == 0.0 { 0.0 } else { value })
}

/// Decodes the character after a backslash inside a quoted string.
///
/// Supports `\\`, `\"`, `\n`, `\r`, `\t` and `\u{HEX}` with 1..=6 hex digits
/// denoting a Unicode scalar value. `chars` is left positioned after the
/// escape sequence.
pub(crate) fn unescape_char(
    next: char,
    chars: &mut impl Iterator<Item = char>,
) -> Result<char, CvarValueError> {
    match next {
        '\\' => Ok('\\'),
        '"' => Ok('"'),
        'n' => Ok('\n'),
        'r' => Ok('\r'),
        't' => Ok('\t'),
        'u' => {
            if chars.next() != Some('{') {
                return Err(CvarValueError::BadEscape);
            }
            let mut digits = 0usize;
            let mut value: u32 = 0;
            loop {
                let Some(ch) = chars.next() else {
                    return Err(CvarValueError::BadEscape);
                };
                if ch == '}' {
                    break;
                }
                let Some(digit) = ch.to_digit(16) else {
                    return Err(CvarValueError::BadEscape);
                };
                digits += 1;
                if digits > 6 {
                    return Err(CvarValueError::BadEscape);
                }
                value = (value << 4) | digit;
            }
            if digits == 0 {
                return Err(CvarValueError::BadEscape);
            }
            char::from_u32(value).ok_or(CvarValueError::BadEscape)
        }
        _ => Err(CvarValueError::BadEscape),
    }
}

/// Parses a complete double-quoted, escaped string with nothing after it.
pub(crate) fn parse_quoted_strict(text: &str) -> Result<String, CvarValueError> {
    let Some(body) = text.strip_prefix('"') else {
        return Err(CvarValueError::BadText);
    };
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if chars.next().is_some() {
                    return Err(CvarValueError::BadText);
                }
                return Ok(out);
            }
            '\\' => {
                let next = chars.next().ok_or(CvarValueError::BadEscape)?;
                out.push(unescape_char(next, &mut chars)?);
            }
            other if other.is_control() => return Err(CvarValueError::BadText),
            other => out.push(other),
        }
    }
    Err(CvarValueError::BadText)
}

/// Formats `text` as a double-quoted string with escapes.
pub(crate) fn quote_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    push_escaped_text(text, &mut out);
    out.push('"');
    out
}

/// Appends the escaped body (without surrounding quotes) of `text` to `out`.
pub(crate) fn push_escaped_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if other.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{{{:x}}}", other as u32);
            }
            other => out.push(other),
        }
    }
}
