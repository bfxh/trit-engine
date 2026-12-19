//! Strict, standard-library-only JSON parser and canonical encoder.
//!
//! The parser accepts RFC 8259 JSON with a deliberately small set of
//! additional restrictions so that its output is deterministic and bounded:
//!
//! - The input must be valid UTF-8 and at most [`MAX_JSON_INPUT_BYTES`] bytes.
//! - Only space, tab, LF and CR are treated as whitespace.
//! - Strings decode `\"`, `\\`, `\/`, `\b`, `\f`, `\n`, `\r`, `\t` and
//!   `\uXXXX` escapes, including UTF-16 surrogate pairs. Unescaped control
//!   characters (`U+0000..=U+001F`), lone surrogates and incomplete escapes are
//!   rejected. A decoded string or key may be at most
//!   [`MAX_JSON_STRING_BYTES`] UTF-8 bytes.
//! - Numbers follow the strict JSON grammar (`-?(0|[1-9][0-9]*)(\.[0-9]+)?
//!   ([eE][+-]?[0-9]+)?`). Leading zeros, `+1`, `.5`, `1.`, `1e`, `NaN` and
//!   `Infinity` are rejected. The **original lexical token is preserved**
//!   verbatim, including `-0`, trailing zeros and exponent spelling, so no
//!   precision or semantic change is introduced; the token is only syntax
//!   checked and limited to [`MAX_JSON_NUMBER_BYTES`] bytes.
//! - Object keys must be unique; duplicate keys are rejected.
//! - Arrays and objects may nest at most [`MAX_JSON_DEPTH`] containers deep, a
//!   document may contain at most [`MAX_JSON_NODES`] values (containers and
//!   scalars both count as one node), and trailing content after the top-level
//!   value is rejected.
//!
//! # Canonical encoding
//!
//! [`to_canonical_text`] renders a parsed [`JsonValue`] deterministically:
//!
//! - no whitespace between tokens;
//! - object keys sorted ascending by UTF-8 byte order (the natural order of
//!   [`String`] and [`BTreeMap`]);
//! - strings always double-quoted, escaping `"` as `\"`, `\` as `\\`,
//!   backspace/formfeed/LF/CR/tab as `\b`, `\f`, `\n`, `\r`, `\t`, other
//!   control characters below `U+0020` as lowercase `\u00xx`, and writing every
//!   other character raw UTF-8 (`/` is never escaped, DEL and non-ASCII
//!   characters stay raw);
//! - numbers written as their validated original lexical token.
//!
//! Re-importing canonical text yields the same value and therefore byte-for-byte
//! identical canonical text.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

/// Maximum accepted size in bytes of a JSON input text or canonical output.
pub const MAX_JSON_INPUT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum number of nested arrays and objects (the top-level container is
/// depth 1).
pub const MAX_JSON_DEPTH: usize = 128;
/// Maximum decoded size in UTF-8 bytes of one JSON string or object key.
pub const MAX_JSON_STRING_BYTES: usize = 1024 * 1024;
/// Maximum number of values (containers and scalars) in one document.
pub const MAX_JSON_NODES: usize = 1_000_000;
/// Maximum length in bytes of one JSON number token.
pub const MAX_JSON_NUMBER_BYTES: usize = 1024;

/// A JSON parse or canonical-encoding error tied to a byte offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
    /// Zero-based byte offset in the input text (or `0` for encoder errors).
    pub offset: usize,
    /// Description of the problem.
    pub message: String,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid JSON at byte {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for JsonError {}

/// A parsed JSON value.
///
/// Objects are stored in a [`BTreeMap`], which keeps keys unique and sorted
/// ascending by UTF-8 byte order. Numbers keep their validated original lexical
/// token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonValue {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A validated JSON number token, preserved verbatim.
    Number(String),
    /// A decoded UTF-8 string.
    String(String),
    /// An array of values.
    Array(Vec<JsonValue>),
    /// An object with unique keys in UTF-8 byte order.
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    /// Short lowercase name of the value's kind.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Number(_) => "number",
            Self::String(_) => "string",
            Self::Array(_) => "array",
            Self::Object(_) => "object",
        }
    }

    /// Borrows the boolean, if this is a boolean.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the raw number token, if this is a number.
    #[must_use]
    pub fn as_number(&self) -> Option<&str> {
        match self {
            Self::Number(token) => Some(token),
            _ => None,
        }
    }

    /// Borrows the decoded text, if this is a string.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    /// Borrows the items, if this is an array.
    #[must_use]
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// Borrows the entries, if this is an object.
    #[must_use]
    pub fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    /// Renders this value as canonical JSON text.
    ///
    /// Equivalent to [`to_canonical_text`] and applies the same validation and
    /// size limits.
    pub fn to_canonical_text(&self) -> Result<String, JsonError> {
        to_canonical_text(self)
    }
}

/// Validates a single JSON number token against the strict grammar.
///
/// Returns a human-readable reason when the token is not a canonical JSON
/// number or is longer than [`MAX_JSON_NUMBER_BYTES`].
pub fn validate_number_token(token: &str) -> Result<(), String> {
    if token.len() > MAX_JSON_NUMBER_BYTES {
        return Err(format!(
            "number token exceeds {MAX_JSON_NUMBER_BYTES} bytes"
        ));
    }
    let bytes = token.as_bytes();
    let mut index = 0usize;
    if bytes.first() == Some(&b'-') {
        index += 1;
    }
    match bytes.get(index).copied() {
        Some(b'0') => {
            index += 1;
            if matches!(bytes.get(index).copied(), Some(b'0'..=b'9')) {
                return Err("leading zeros are not allowed in numbers".to_string());
            }
        }
        Some(b'1'..=b'9') => {
            index += 1;
            while matches!(bytes.get(index).copied(), Some(b'0'..=b'9')) {
                index += 1;
            }
        }
        _ => return Err("expected a digit".to_string()),
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while matches!(bytes.get(index).copied(), Some(b'0'..=b'9')) {
            index += 1;
        }
        if index == start {
            return Err("expected a digit after the decimal point".to_string());
        }
    }
    if matches!(bytes.get(index).copied(), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index).copied(), Some(b'+' | b'-')) {
            index += 1;
        }
        let start = index;
        while matches!(bytes.get(index).copied(), Some(b'0'..=b'9')) {
            index += 1;
        }
        if index == start {
            return Err("expected a digit in the exponent".to_string());
        }
    }
    if index != bytes.len() {
        return Err("unexpected trailing characters in number".to_string());
    }
    Ok(())
}

/// Parses a complete JSON document strictly.
///
/// The whole input must be one JSON value, optionally surrounded by JSON
/// whitespace. Any syntax error, duplicate object key, limit violation or
/// trailing content is reported as a [`JsonError`].
pub fn parse_json(text: &str) -> Result<JsonValue, JsonError> {
    if text.len() > MAX_JSON_INPUT_BYTES {
        return Err(JsonError {
            offset: 0,
            message: format!("input exceeds {MAX_JSON_INPUT_BYTES} bytes"),
        });
    }
    let mut parser = Parser::new(text);
    let value = parser.parse_value()?;
    parser.skip_whitespace();
    if parser.pos != parser.bytes.len() {
        return Err(parser.error(parser.pos, "trailing content after JSON value"));
    }
    Ok(value)
}

/// Renders a [`JsonValue`] as canonical JSON text.
///
/// See the module documentation for the exact canonical form. Number tokens,
/// strings and the tree shape are validated again, so manually constructed
/// values cannot bypass the parser's limits.
pub fn to_canonical_text(value: &JsonValue) -> Result<String, JsonError> {
    let mut out = String::new();
    let mut state = EncodeState { nodes: 0 };
    encode_value(value, 0, &mut state, &mut out)?;
    if out.len() > MAX_JSON_INPUT_BYTES {
        return Err(JsonError {
            offset: 0,
            message: format!("canonical output exceeds {MAX_JSON_INPUT_BYTES} bytes"),
        });
    }
    Ok(out)
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    nodes: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            pos: 0,
            nodes: 0,
            depth: 0,
        }
    }

    fn error(&self, offset: usize, message: impl Into<String>) -> JsonError {
        JsonError {
            offset,
            message: message.into(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, JsonError> {
        self.skip_whitespace();
        let Some(byte) = self.peek() else {
            return Err(self.error(self.pos, "unexpected end of input"));
        };
        let start = self.pos;
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_JSON_NODES {
            return Err(self.error(
                start,
                format!("document exceeds the {MAX_JSON_NODES}-node limit"),
            ));
        }
        match byte {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.parse_literal("true", JsonValue::Bool(true)),
            b'f' => self.parse_literal("false", JsonValue::Bool(false)),
            b'n' => self.parse_literal("null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => {
                let ch = self
                    .text
                    .get(start..)
                    .and_then(|rest| rest.chars().next())
                    .unwrap_or('\u{FFFD}');
                Err(self.error(start, format!("unexpected character {ch:?}")))
            }
        }
    }

    fn parse_literal(&mut self, literal: &str, value: JsonValue) -> Result<JsonValue, JsonError> {
        let start = self.pos;
        let end = start.saturating_add(literal.len());
        if self.bytes.get(start..end) == Some(literal.as_bytes()) {
            self.pos = end;
            Ok(value)
        } else {
            Err(self.error(start, format!("invalid literal; expected {literal:?}")))
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, JsonError> {
        let open = self.pos;
        if self.depth >= MAX_JSON_DEPTH {
            return Err(self.error(open, format!("nesting depth exceeds {MAX_JSON_DEPTH}")));
        }
        self.depth += 1;
        self.pos += 1;
        let mut entries: BTreeMap<String, JsonValue> = BTreeMap::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_whitespace();
            let key_pos = self.pos;
            if self.peek() != Some(b'"') {
                return Err(self.error(key_pos, "expected a string key in object"));
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            if self.peek() != Some(b':') {
                return Err(self.error(self.pos, "expected ':' after object key"));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            if entries.insert(key.clone(), value).is_some() {
                return Err(self.error(key_pos, format!("duplicate object key {key:?}")));
            }
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Object(entries));
                }
                Some(_) => return Err(self.error(self.pos, "expected ',' or '}' in object")),
                None => return Err(self.error(open, "unterminated object")),
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsonValue, JsonError> {
        let open = self.pos;
        if self.depth >= MAX_JSON_DEPTH {
            return Err(self.error(open, format!("nesting depth exceeds {MAX_JSON_DEPTH}")));
        }
        self.depth += 1;
        self.pos += 1;
        let mut items: Vec<JsonValue> = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            let value = self.parse_value()?;
            items.push(value);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Array(items));
                }
                Some(_) => return Err(self.error(self.pos, "expected ',' or ']' in array")),
                None => return Err(self.error(open, "unterminated array")),
            }
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(self.error(self.pos, "leading zeros are not allowed in numbers"));
                }
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.error(self.pos, "expected a digit in number")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let digits_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == digits_start {
                return Err(self.error(self.pos, "expected a digit after decimal point"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let digits_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == digits_start {
                return Err(self.error(self.pos, "expected a digit in exponent"));
            }
        }
        if self.pos - start > MAX_JSON_NUMBER_BYTES {
            return Err(self.error(
                start,
                format!("number token exceeds {MAX_JSON_NUMBER_BYTES} bytes"),
            ));
        }
        let token = self.text.get(start..self.pos).unwrap_or("").to_string();
        Ok(JsonValue::Number(token))
    }

    fn parse_hex4(&mut self, escape_pos: usize) -> Result<u16, JsonError> {
        let start = self.pos;
        let mut value: u16 = 0;
        for offset in 0..4usize {
            let Some(byte) = self.bytes.get(start + offset).copied() else {
                return Err(self.error(escape_pos, "incomplete \\u escape"));
            };
            let digit = match byte {
                b'0'..=b'9' => u16::from(byte - b'0'),
                b'a'..=b'f' => u16::from(byte - b'a') + 10,
                b'A'..=b'F' => u16::from(byte - b'A') + 10,
                _ => return Err(self.error(start + offset, "invalid hex digit in \\u escape")),
            };
            value = (value << 4) | digit;
        }
        self.pos = start + 4;
        Ok(value)
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        let quote_pos = self.pos;
        self.pos += 1;
        let mut out = String::new();
        loop {
            let start = self.pos;
            while let Some(byte) = self.peek() {
                if byte == b'"' || byte == b'\\' || byte < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            if self.pos > start {
                let chunk = self.text.get(start..self.pos).unwrap_or("");
                if out.len().saturating_add(chunk.len()) > MAX_JSON_STRING_BYTES {
                    return Err(self.error(
                        start,
                        format!("string exceeds {MAX_JSON_STRING_BYTES} bytes"),
                    ));
                }
                out.push_str(chunk);
            }
            let Some(byte) = self.peek() else {
                return Err(self.error(quote_pos, "unterminated string"));
            };
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    let escape_pos = self.pos;
                    self.pos += 1;
                    let Some(escape) = self.peek() else {
                        return Err(self.error(escape_pos, "unterminated escape sequence"));
                    };
                    self.pos += 1;
                    let decoded = match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{0008}',
                        b'f' => '\u{000C}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let first = self.parse_hex4(escape_pos)?;
                            if (0xD800..=0xDBFF).contains(&first) {
                                let second_pos = self.pos;
                                if self.bytes.get(self.pos) != Some(&b'\\')
                                    || self.bytes.get(self.pos + 1) != Some(&b'u')
                                {
                                    return Err(self.error(
                                        second_pos,
                                        "unpaired high surrogate in \\u escape",
                                    ));
                                }
                                self.pos += 2;
                                let second = self.parse_hex4(second_pos)?;
                                if !(0xDC00..=0xDFFF).contains(&second) {
                                    return Err(self.error(
                                        second_pos,
                                        "unpaired high surrogate in \\u escape",
                                    ));
                                }
                                let code = 0x10000
                                    + ((u32::from(first) - 0xD800) << 10)
                                    + (u32::from(second) - 0xDC00);
                                char::from_u32(code).ok_or_else(|| {
                                    self.error(escape_pos, "invalid Unicode escape")
                                })?
                            } else if (0xDC00..=0xDFFF).contains(&first) {
                                return Err(self
                                    .error(escape_pos, "unexpected low surrogate in \\u escape"));
                            } else {
                                char::from_u32(u32::from(first)).ok_or_else(|| {
                                    self.error(escape_pos, "invalid Unicode escape")
                                })?
                            }
                        }
                        other => {
                            return Err(self.error(
                                escape_pos,
                                format!("invalid escape sequence 0x{other:02x}"),
                            ))
                        }
                    };
                    if out.len().saturating_add(decoded.len_utf8()) > MAX_JSON_STRING_BYTES {
                        return Err(self.error(
                            escape_pos,
                            format!("string exceeds {MAX_JSON_STRING_BYTES} bytes"),
                        ));
                    }
                    out.push(decoded);
                }
                other => {
                    return Err(self.error(
                        self.pos,
                        format!("unescaped control character 0x{other:02x} in string"),
                    ))
                }
            }
        }
    }
}

struct EncodeState {
    nodes: usize,
}

fn encode_error(message: impl Into<String>) -> JsonError {
    JsonError {
        offset: 0,
        message: message.into(),
    }
}

fn write_json_string(text: &str, out: &mut String) -> Result<(), JsonError> {
    if text.len() > MAX_JSON_STRING_BYTES {
        return Err(encode_error(format!(
            "string exceeds {MAX_JSON_STRING_BYTES} bytes"
        )));
    }
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    Ok(())
}

fn encode_value(
    value: &JsonValue,
    depth: usize,
    state: &mut EncodeState,
    out: &mut String,
) -> Result<(), JsonError> {
    state.nodes = state.nodes.saturating_add(1);
    if state.nodes > MAX_JSON_NODES {
        return Err(encode_error(format!(
            "document exceeds the {MAX_JSON_NODES}-node limit"
        )));
    }
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Number(token) => {
            validate_number_token(token).map_err(|reason| {
                encode_error(format!("invalid number token {token:?}: {reason}"))
            })?;
            out.push_str(token);
        }
        JsonValue::String(text) => write_json_string(text, out)?,
        JsonValue::Array(items) => {
            if depth >= MAX_JSON_DEPTH {
                return Err(encode_error(format!(
                    "nesting depth exceeds {MAX_JSON_DEPTH}"
                )));
            }
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                encode_value(item, depth + 1, state, out)?;
            }
            out.push(']');
        }
        JsonValue::Object(entries) => {
            if depth >= MAX_JSON_DEPTH {
                return Err(encode_error(format!(
                    "nesting depth exceeds {MAX_JSON_DEPTH}"
                )));
            }
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_string(key, out)?;
                out.push(':');
                encode_value(item, depth + 1, state, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}
