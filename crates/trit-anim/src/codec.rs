//! Deterministic, versioned text encoding for animation clips.
//!
//! Clip format (`trit-anim-clip 1`):
//!
//! ```text
//! trit-anim-clip 1
//! name "<escaped>"
//! duration_ns <u64>
//! track <entity> <property>
//! key <time_ns> <interpolation> <value>
//! ...                                  (one or more keys, strictly ascending)
//! end
//! marker <time_ns> "<escaped>"         (zero or more)
//! ```
//!
//! `<property>` is `translation`, `rotation`, `scale` or `component:<name>`.
//! Track blocks are written in ascending `(entity, property)` order
//! (`translation` < `rotation` < `scale` < `component:<name>`), markers in
//! strictly ascending `(time_ns, name)` order, and both may be absent.
//!
//! `<interpolation>` is one of `step`, `linear`, `easein`, `easeout`,
//! `easeinout`, `smoothstep`.
//!
//! `<value>` uses a compact single-token grammar:
//!
//! - `vec3i(<i64>,<i64>,<i64>)`
//! - `quat(<i32>,<i32>,<i32>,<i32>)`
//! - `scale(<i32>,<i32>,<i32>)`
//! - `float:<canonical>`
//! - `int:<i64>`
//! - `bool:true` / `bool:false`
//! - `text:"<escaped>"`
//!
//! Strings escape `\\`, `\"`, `\n`, `\r`, `\t` and other control characters as
//! `\u{hex}`; all other Unicode is written raw. Integers are written in plain
//! canonical decimal (no `+`, no leading zeros, no `-0`). Floats are written in
//! Rust's shortest round-trip decimal form (never exponent notation, `-0.0`
//! canonicalized to `0`); a float token is accepted only when it parses to a
//! finite value whose canonical rendering equals the token byte for byte.
//!
//! Parsing is strict: header, names, canonical numbers, canonical track and
//! marker order, escapes, value grammar, property/value type agreement,
//! quaternion unit norms, positive scales, finite floats, limits, the `end`
//! terminator and the absence of trailing data are all checked before a clip is
//! built. Failures never yield a partial clip. A single trailing newline is
//! accepted and always written.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_scene::{validate_component_name, EntityId, COMPONENT_TRANSFORM};

use crate::clip::{
    check_keyframe_value, validate_name, AnimationClip, Interpolation, Keyframe, KeyframeValue,
    Marker, Track, TrackProperty, TrackTarget, MAX_CLIP_TEXT_BYTES, MAX_DURATION_NS,
    MAX_KEYFRAMES_PER_TRACK, MAX_KEYFRAME_TEXT_BYTES, MAX_MARKERS, MAX_NAME_BYTES,
    MAX_TOTAL_KEYFRAMES, MAX_TRACKS,
};
use crate::error::AnimError;

/// Version number in the clip text header.
pub const CLIP_FORMAT_VERSION: u32 = 1;
/// Exact clip text header line.
pub const CLIP_HEADER: &str = "trit-anim-clip 1";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn parse_error(line: usize, message: impl Into<String>) -> AnimError {
    AnimError::Parse {
        line,
        message: message.into(),
    }
}

fn io_error(action: &str, path: &Path, error: &std::io::Error) -> AnimError {
    AnimError::Io(format!("{action} {}: {error}", path.display()))
}

pub(crate) fn push_escaped_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

fn encode_property(property: &TrackProperty, out: &mut String) {
    match property {
        TrackProperty::Translation => out.push_str("translation"),
        TrackProperty::Rotation => out.push_str("rotation"),
        TrackProperty::Scale => out.push_str("scale"),
        TrackProperty::Component(name) => {
            out.push_str("component:");
            out.push_str(name);
        }
    }
}

fn encode_value(value: &KeyframeValue, out: &mut String) {
    match value {
        KeyframeValue::Vec3i([x, y, z]) => {
            let _ = write!(out, "vec3i({x},{y},{z})");
        }
        KeyframeValue::QuatQ30([x, y, z, w]) => {
            let _ = write!(out, "quat({x},{y},{z},{w})");
        }
        KeyframeValue::ScaleQ16([x, y, z]) => {
            let _ = write!(out, "scale({x},{y},{z})");
        }
        KeyframeValue::Float(number) => {
            let canonical = if *number == 0.0 { 0.0 } else { *number };
            let _ = write!(out, "float:{canonical}");
        }
        KeyframeValue::Int(number) => {
            let _ = write!(out, "int:{number}");
        }
        KeyframeValue::Bool(true) => out.push_str("bool:true"),
        KeyframeValue::Bool(false) => out.push_str("bool:false"),
        KeyframeValue::Text(text) => {
            out.push_str("text:");
            push_escaped_string(text, out);
        }
    }
}

fn encode_track(track: &Track, out: &mut String) {
    out.push_str("track ");
    let _ = write!(out, "{} ", track.target.entity);
    encode_property(&track.target.property, out);
    out.push('\n');
    for key in &track.keyframes {
        let _ = write!(out, "key {} ", key.time_ns);
        out.push_str(key.interpolation.token());
        out.push(' ');
        encode_value(&key.value, out);
        out.push('\n');
    }
    out.push_str("end\n");
}

/// Splits a document into lines, rejecting oversized input, raw CR bytes and an
/// extra empty trailing line. One final `\n` is optional and consumed.
fn document_lines(text: &str) -> Result<Vec<&str>, AnimError> {
    document_lines_with_limit(text, MAX_CLIP_TEXT_BYTES)
}

/// Like [`document_lines`] but with an explicit byte limit, used by the state
/// machine, IK and graph text codecs.
pub(crate) fn document_lines_with_limit(text: &str, limit: usize) -> Result<Vec<&str>, AnimError> {
    if text.len() > limit {
        return Err(AnimError::TextTooLarge {
            bytes: text.len(),
            limit,
        });
    }
    if let Some(offset) = text.find('\r') {
        let line = text[..offset].bytes().filter(|&byte| byte == b'\n').count() + 1;
        return Err(parse_error(
            line,
            "raw carriage return is not allowed; use the \\r escape inside strings",
        ));
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    Ok(body.split('\n').collect())
}

/// Splits one text line into single-space separated tokens. Quoted strings
/// (double quotes with backslash escapes) stay inside one token. Leading,
/// trailing and repeated spaces are rejected so the grammar stays canonical.
pub(crate) fn split_tokens(line: &str, line_no: usize) -> Result<Vec<&str>, AnimError> {
    if line.is_empty() {
        return Err(parse_error(line_no, "empty line"));
    }
    if line.starts_with(' ') || line.ends_with(' ') {
        return Err(parse_error(
            line_no,
            "leading or trailing spaces are not allowed",
        ));
    }
    let bytes = line.as_bytes();
    let mut tokens = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (offset, &byte) in bytes.iter().enumerate() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_quotes = false;
            }
            continue;
        }
        match byte {
            b'"' => {
                if offset != start {
                    return Err(parse_error(
                        line_no,
                        "quotes are only allowed at the start of a token",
                    ));
                }
                in_quotes = true;
            }
            b' ' => {
                if offset == start {
                    return Err(parse_error(
                        line_no,
                        "repeated spaces are not allowed between tokens",
                    ));
                }
                tokens.push(&line[start..offset]);
                start = offset + 1;
            }
            _ => {}
        }
    }
    if in_quotes {
        return Err(parse_error(line_no, "unterminated string"));
    }
    if start >= line.len() {
        return Err(parse_error(line_no, "trailing space is not allowed"));
    }
    tokens.push(&line[start..]);
    Ok(tokens)
}

/// Decodes one token that must be a double-quoted string.
pub(crate) fn parse_quoted_token(
    token: &str,
    line_no: usize,
    max_bytes: usize,
    what: &str,
) -> Result<String, AnimError> {
    if !token.starts_with('"') {
        return Err(parse_error(
            line_no,
            format!("{what} must be enclosed in double quotes"),
        ));
    }
    parse_quoted_full(token, line_no, max_bytes, what)
}

/// Decodes one token that must be a quoted string satisfying the shared name
/// rule.
pub(crate) fn parse_name_token(
    token: &str,
    line_no: usize,
    what: &'static str,
) -> Result<String, AnimError> {
    let name = parse_quoted_token(token, line_no, MAX_NAME_BYTES, what)?;
    validate_name(what, &name).map_err(|error| parse_error(line_no, error.to_string()))?;
    Ok(name)
}

/// Parses a canonical decimal entity identifier (non-zero).
pub(crate) fn parse_entity_token(
    token: &str,
    line_no: usize,
    what: &str,
) -> Result<EntityId, AnimError> {
    let raw = parse_canonical_u64(token, line_no, what)?;
    EntityId::new(raw).ok_or_else(|| parse_error(line_no, format!("{what} must be non-zero")))
}

/// Parses a canonical boolean token (`true` or `false`).
pub(crate) fn parse_canonical_bool(
    token: &str,
    line_no: usize,
    what: &str,
) -> Result<bool, AnimError> {
    match token {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(parse_error(
            line_no,
            format!("{what} must be `true` or `false`, found {token:?}"),
        )),
    }
}

/// Parses a canonical unsigned 64-bit token and checks it fits `limit`.
pub(crate) fn parse_canonical_bounded_u64(
    token: &str,
    line_no: usize,
    what: &str,
    limit: u64,
) -> Result<u64, AnimError> {
    let value = parse_canonical_u64(token, line_no, what)?;
    if value > limit {
        return Err(parse_error(
            line_no,
            format!("{what} {value} exceeds the limit of {limit}"),
        ));
    }
    Ok(value)
}

/// Canonical rendering of a finite `f64`: Rust's shortest round-trip decimal
/// form with `-0.0` canonicalized to `0`.
pub(crate) fn canonical_f64(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Canonical rendering of a finite `f32`: Rust's shortest round-trip decimal
/// form with `-0.0` canonicalized to `0`.
pub(crate) fn canonical_f32(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Parses a canonical finite `f32` token (the canonical rendering must equal
/// the token byte for byte).
pub(crate) fn parse_canonical_f32(
    token: &str,
    line_no: usize,
    what: &str,
) -> Result<f32, AnimError> {
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(parse_error(line_no, format!("invalid {what} {token:?}")));
    }
    let value: f32 = token
        .parse()
        .map_err(|_| parse_error(line_no, format!("invalid {what} {token:?}")))?;
    if !value.is_finite() {
        return Err(parse_error(
            line_no,
            format!("{what} {token:?} is not finite"),
        ));
    }
    if canonical_f32(value).to_string() != token {
        return Err(parse_error(
            line_no,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(canonical_f32(value))
}

fn push_bounded(
    out: &mut String,
    ch: char,
    max_bytes: usize,
    line: usize,
    what: &str,
) -> Result<(), AnimError> {
    if out.len() + ch.len_utf8() > max_bytes {
        return Err(parse_error(
            line,
            format!("{what} exceeds the {max_bytes}-byte limit"),
        ));
    }
    out.push(ch);
    Ok(())
}

/// Parses a complete double-quoted string with escapes from `input`; trailing
/// characters after the closing quote are rejected.
pub(crate) fn parse_quoted_full(
    input: &str,
    line: usize,
    max_bytes: usize,
    what: &str,
) -> Result<String, AnimError> {
    let mut chars = input.chars();
    if chars.next() != Some('"') {
        return Err(parse_error(
            line,
            format!("{what} must be enclosed in double quotes"),
        ));
    }
    let mut out = String::new();
    loop {
        let Some(ch) = chars.next() else {
            return Err(parse_error(line, "unterminated string"));
        };
        match ch {
            '"' => {
                if chars.next().is_some() {
                    return Err(parse_error(
                        line,
                        format!("trailing characters after {what}"),
                    ));
                }
                return Ok(out);
            }
            '\\' => {
                let Some(escape) = chars.next() else {
                    return Err(parse_error(line, "unterminated escape sequence"));
                };
                let decoded = match escape {
                    '\\' => '\\',
                    '"' => '"',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        if chars.next() != Some('{') {
                            return Err(parse_error(line, "\\u escape must be followed by '{'"));
                        }
                        let mut value = 0u32;
                        let mut digits = 0usize;
                        loop {
                            let Some(next) = chars.next() else {
                                return Err(parse_error(line, "unterminated \\u{...} escape"));
                            };
                            if next == '}' {
                                break;
                            }
                            let Some(digit) = next.to_digit(16) else {
                                return Err(parse_error(
                                    line,
                                    format!("invalid hex digit {next:?} in \\u{{...}} escape"),
                                ));
                            };
                            digits += 1;
                            if digits > 6 {
                                return Err(parse_error(
                                    line,
                                    "\\u{...} escape has more than 6 digits",
                                ));
                            }
                            value = value * 16 + digit;
                        }
                        if digits == 0 {
                            return Err(parse_error(line, "\\u{} escape has no digits"));
                        }
                        char::from_u32(value).ok_or_else(|| {
                            parse_error(
                                line,
                                format!("\\u{{{value:x}}} is not a Unicode scalar value"),
                            )
                        })?
                    }
                    other => {
                        return Err(parse_error(line, format!("illegal escape \\{other}")));
                    }
                };
                push_bounded(&mut out, decoded, max_bytes, line, what)?;
            }
            ch if ch.is_control() => {
                return Err(parse_error(
                    line,
                    format!("raw control character U+{:04X} in string", ch as u32),
                ));
            }
            ch => push_bounded(&mut out, ch, max_bytes, line, what)?,
        }
    }
}

pub(crate) fn parse_canonical_u64(token: &str, line: usize, what: &str) -> Result<u64, AnimError> {
    if token.is_empty() {
        return Err(parse_error(line, format!("{what} is missing")));
    }
    let value: u64 = token
        .parse()
        .map_err(|_| parse_error(line, format!("{what} {token:?} is not a u64")))?;
    if value.to_string() != token {
        return Err(parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

fn parse_canonical_i64(token: &str, line: usize, what: &str) -> Result<i64, AnimError> {
    if token.is_empty() {
        return Err(parse_error(line, format!("{what} is missing")));
    }
    let value: i64 = token
        .parse()
        .map_err(|_| parse_error(line, format!("{what} {token:?} is not an i64")))?;
    if value.to_string() != token {
        return Err(parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

pub(crate) fn parse_canonical_i32(token: &str, line: usize, what: &str) -> Result<i32, AnimError> {
    if token.is_empty() {
        return Err(parse_error(line, format!("{what} is missing")));
    }
    let value: i32 = token
        .parse()
        .map_err(|_| parse_error(line, format!("{what} {token:?} is not an i32")))?;
    if value.to_string() != token {
        return Err(parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

pub(crate) fn parse_canonical_f64(token: &str, line: usize, what: &str) -> Result<f64, AnimError> {
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(parse_error(line, format!("invalid {what} {token:?}")));
    }
    let value: f64 = token
        .parse()
        .map_err(|_| parse_error(line, format!("invalid {what} {token:?}")))?;
    if !value.is_finite() {
        return Err(parse_error(line, format!("{what} {token:?} is not finite")));
    }
    if canonical_f64(value).to_string() != token {
        return Err(parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(canonical_f64(value))
}

fn parse_tuple<'a>(
    token: &'a str,
    prefix: &str,
    line: usize,
    what: &str,
) -> Result<Option<Vec<&'a str>>, AnimError> {
    let Some(rest) = token.strip_prefix(prefix) else {
        return Ok(None);
    };
    let Some(inner) = rest.strip_suffix(')') else {
        return Err(parse_error(
            line,
            format!("unterminated {what} value {token:?}"),
        ));
    };
    Ok(Some(inner.split(',').collect()))
}

fn parse_keyframe_value(token: &str, line: usize) -> Result<KeyframeValue, AnimError> {
    if let Some(parts) = parse_tuple(token, "vec3i(", line, "vec3i")? {
        if parts.len() != 3 {
            return Err(parse_error(line, "vec3i needs exactly 3 integers"));
        }
        let x = parse_canonical_i64(parts[0], line, "vec3i x")?;
        let y = parse_canonical_i64(parts[1], line, "vec3i y")?;
        let z = parse_canonical_i64(parts[2], line, "vec3i z")?;
        return Ok(KeyframeValue::Vec3i([x, y, z]));
    }
    if let Some(parts) = parse_tuple(token, "quat(", line, "quat")? {
        if parts.len() != 4 {
            return Err(parse_error(line, "quat needs exactly 4 integers"));
        }
        let x = parse_canonical_i32(parts[0], line, "quat x")?;
        let y = parse_canonical_i32(parts[1], line, "quat y")?;
        let z = parse_canonical_i32(parts[2], line, "quat z")?;
        let w = parse_canonical_i32(parts[3], line, "quat w")?;
        return Ok(KeyframeValue::QuatQ30([x, y, z, w]));
    }
    if let Some(parts) = parse_tuple(token, "scale(", line, "scale")? {
        if parts.len() != 3 {
            return Err(parse_error(line, "scale needs exactly 3 integers"));
        }
        let x = parse_canonical_i32(parts[0], line, "scale x")?;
        let y = parse_canonical_i32(parts[1], line, "scale y")?;
        let z = parse_canonical_i32(parts[2], line, "scale z")?;
        return Ok(KeyframeValue::ScaleQ16([x, y, z]));
    }
    if let Some(rest) = token.strip_prefix("float:") {
        return Ok(KeyframeValue::Float(parse_canonical_f64(
            rest, line, "float",
        )?));
    }
    if let Some(rest) = token.strip_prefix("int:") {
        return Ok(KeyframeValue::Int(parse_canonical_i64(rest, line, "int")?));
    }
    if token == "bool:true" {
        return Ok(KeyframeValue::Bool(true));
    }
    if token == "bool:false" {
        return Ok(KeyframeValue::Bool(false));
    }
    if let Some(rest) = token.strip_prefix("text:") {
        let text = parse_quoted_full(rest, line, MAX_KEYFRAME_TEXT_BYTES, "text value")?;
        return Ok(KeyframeValue::Text(text));
    }
    Err(parse_error(
        line,
        format!("unknown keyframe value {token:?}"),
    ))
}

fn parse_property(token: &str, line: usize) -> Result<TrackProperty, AnimError> {
    match token {
        "translation" => Ok(TrackProperty::Translation),
        "rotation" => Ok(TrackProperty::Rotation),
        "scale" => Ok(TrackProperty::Scale),
        _ => {
            let Some(name) = token.strip_prefix("component:") else {
                return Err(parse_error(
                    line,
                    format!("unknown track property {token:?}"),
                ));
            };
            if validate_component_name(name).is_err() {
                return Err(parse_error(
                    line,
                    format!("invalid component name {name:?}"),
                ));
            }
            if name == COMPONENT_TRANSFORM {
                return Err(parse_error(
                    line,
                    format!("component track {name:?} is reserved; use the typed transform tracks"),
                ));
            }
            Ok(TrackProperty::Component(name.to_owned()))
        }
    }
}

fn check_name_text(what: &str, name: &str, line: usize) -> Result<(), AnimError> {
    if name.is_empty() {
        return Err(parse_error(line, format!("{what} must not be empty")));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(parse_error(
            line,
            format!("{what} exceeds the {MAX_NAME_BYTES}-byte limit"),
        ));
    }
    if let Some(control) = name.chars().find(|ch| ch.is_control()) {
        return Err(parse_error(
            line,
            format!("{what} contains control character U+{:04X}", control as u32),
        ));
    }
    Ok(())
}

impl AnimationClip {
    /// Serializes the clip deterministically as `trit-anim-clip 1` text.
    ///
    /// Tracks are written in canonical target order, markers in their stored
    /// `(time_ns, name)` order, and the result always ends with a newline.
    /// This method cannot fail; use [`AnimationClip::try_to_text`] to enforce
    /// [`MAX_CLIP_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(CLIP_HEADER);
        out.push('\n');
        out.push_str("name ");
        push_escaped_string(self.name(), &mut out);
        out.push('\n');
        let _ = writeln!(out, "duration_ns {}", self.duration_ns());
        for track in self.tracks() {
            encode_track(track, &mut out);
        }
        for marker in self.markers() {
            let _ = write!(out, "marker {} ", marker.time_ns);
            push_escaped_string(&marker.name, &mut out);
            out.push('\n');
        }
        out
    }

    /// Like [`AnimationClip::to_text`], but rejects output larger than
    /// [`MAX_CLIP_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, AnimError> {
        let text = self.to_text();
        if text.len() > MAX_CLIP_TEXT_BYTES {
            return Err(AnimError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_CLIP_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a clip from `trit-anim-clip 1` text strictly.
    ///
    /// Every rule of [`AnimationClip::new`] plus the canonical grammar is
    /// enforced; failures report a 1-based line number (or 0 for document-wide
    /// failures) and never return a partial clip.
    pub fn from_text(text: &str) -> Result<AnimationClip, AnimError> {
        let lines = document_lines(text)?;
        if lines.first().copied() != Some(CLIP_HEADER) {
            return Err(parse_error(1, format!("expected header {CLIP_HEADER:?}")));
        }
        if lines.len() < 2 {
            return Err(parse_error(2, "missing name line"));
        }
        let name_rest = lines[1]
            .strip_prefix("name ")
            .ok_or_else(|| parse_error(2, "expected `name \"...\"`"))?;
        let name = parse_quoted_full(name_rest, 2, MAX_NAME_BYTES, "clip name")?;
        check_name_text("clip name", &name, 2)?;

        if lines.len() < 3 {
            return Err(parse_error(3, "missing duration_ns line"));
        }
        let duration_rest = lines[2]
            .strip_prefix("duration_ns ")
            .ok_or_else(|| parse_error(3, "expected `duration_ns <u64>`"))?;
        let duration_ns = parse_canonical_u64(duration_rest, 3, "duration_ns")?;
        if duration_ns == 0 || duration_ns > MAX_DURATION_NS {
            return Err(parse_error(
                3,
                format!("duration {duration_ns} ns must be in 1..={MAX_DURATION_NS} ns"),
            ));
        }

        let mut tracks: Vec<Track> = Vec::new();
        let mut markers: Vec<Marker> = Vec::new();
        let mut previous_target: Option<TrackTarget> = None;
        let mut previous_marker: Option<(u64, String)> = None;
        let mut total_keyframes = 0usize;
        let mut index = 3usize;

        while index < lines.len() {
            let line_no = index + 1;
            let line = lines[index];
            if let Some(rest) = line.strip_prefix("track ") {
                if tracks.len() >= MAX_TRACKS {
                    return Err(parse_error(
                        line_no,
                        format!("track count exceeds the limit of {MAX_TRACKS}"),
                    ));
                }
                let mut parts = rest.split(' ');
                let entity_token = parts.next().unwrap_or("");
                let property_token = parts.next().unwrap_or("");
                if entity_token.is_empty() || property_token.is_empty() || parts.next().is_some() {
                    return Err(parse_error(
                        line_no,
                        "track line needs exactly `<entity> <property>`",
                    ));
                }
                let raw_entity = parse_canonical_u64(entity_token, line_no, "entity id")?;
                let entity = EntityId::new(raw_entity)
                    .ok_or_else(|| parse_error(line_no, "entity id must be non-zero"))?;
                let property = parse_property(property_token, line_no)?;
                let target = TrackTarget::new(entity, property);
                if let Some(previous) = &previous_target {
                    if target == *previous {
                        return Err(parse_error(line_no, format!("duplicate track {target}")));
                    }
                    if target < *previous {
                        return Err(parse_error(
                            line_no,
                            format!(
                                "track {target} is out of order; tracks must be written in ascending (entity, property) order"
                            ),
                        ));
                    }
                }
                previous_target = Some(target.clone());
                index += 1;

                let mut keyframes: Vec<Keyframe> = Vec::new();
                let mut first_kind: Option<std::mem::Discriminant<KeyframeValue>> = None;
                let mut previous_time: Option<u64> = None;
                let mut closed = false;
                while index < lines.len() {
                    let key_line_no = index + 1;
                    let key_line = lines[index];
                    if key_line == "end" {
                        index += 1;
                        closed = true;
                        break;
                    }
                    let Some(key_rest) = key_line.strip_prefix("key ") else {
                        return Err(parse_error(
                            key_line_no,
                            format!(
                                "expected `key <time_ns> <interpolation> <value>` or `end`, found {key_line:?}"
                            ),
                        ));
                    };
                    if keyframes.len() >= MAX_KEYFRAMES_PER_TRACK {
                        return Err(parse_error(
                            key_line_no,
                            format!("track has more than {MAX_KEYFRAMES_PER_TRACK} keyframes"),
                        ));
                    }
                    let Some((time_token, value_part)) = key_rest.split_once(' ') else {
                        return Err(parse_error(
                            key_line_no,
                            "key line needs a time, an interpolation and a value",
                        ));
                    };
                    let Some((interpolation_token, value_token)) = value_part.split_once(' ')
                    else {
                        return Err(parse_error(
                            key_line_no,
                            "key line needs an interpolation and a value",
                        ));
                    };
                    let time_ns = parse_canonical_u64(time_token, key_line_no, "keyframe time")?;
                    if time_ns > duration_ns {
                        return Err(parse_error(
                            key_line_no,
                            format!(
                                "keyframe time {time_ns} ns is beyond the clip duration {duration_ns} ns"
                            ),
                        ));
                    }
                    if let Some(previous) = previous_time {
                        if time_ns <= previous {
                            return Err(parse_error(
                                key_line_no,
                                format!(
                                    "keyframe time {time_ns} ns is not strictly after the previous key time {previous} ns"
                                ),
                            ));
                        }
                    }
                    previous_time = Some(time_ns);
                    let interpolation =
                        Interpolation::from_token(interpolation_token).ok_or_else(|| {
                            parse_error(
                                key_line_no,
                                format!("unknown interpolation {interpolation_token:?}"),
                            )
                        })?;
                    if value_token.is_empty() {
                        return Err(parse_error(key_line_no, "missing keyframe value"));
                    }
                    let value = parse_keyframe_value(value_token, key_line_no)?;
                    check_keyframe_value(&target.property, &value)
                        .map_err(|reason| parse_error(key_line_no, reason))?;
                    let kind = std::mem::discriminant(&value);
                    match first_kind {
                        None => first_kind = Some(kind),
                        Some(expected) if expected != kind => {
                            return Err(parse_error(
                                key_line_no,
                                format!(
                                    "keyframe value type {} differs from the track's first keyframe",
                                    value.kind()
                                ),
                            ));
                        }
                        Some(_) => {}
                    }
                    total_keyframes += 1;
                    if total_keyframes > MAX_TOTAL_KEYFRAMES {
                        return Err(parse_error(
                            key_line_no,
                            format!(
                                "total keyframe count exceeds the limit of {MAX_TOTAL_KEYFRAMES}"
                            ),
                        ));
                    }
                    keyframes.push(Keyframe::new(time_ns, value, interpolation));
                    index += 1;
                }
                if !closed {
                    return Err(parse_error(
                        line_no,
                        "unterminated track block (missing end)",
                    ));
                }
                if keyframes.is_empty() {
                    return Err(parse_error(
                        line_no,
                        format!("track {target} has no keyframes"),
                    ));
                }
                tracks.push(Track::new(target, keyframes));
            } else if let Some(rest) = line.strip_prefix("marker ") {
                if markers.len() >= MAX_MARKERS {
                    return Err(parse_error(
                        line_no,
                        format!("marker count exceeds the limit of {MAX_MARKERS}"),
                    ));
                }
                let Some((time_token, name_text)) = rest.split_once(' ') else {
                    return Err(parse_error(
                        line_no,
                        "marker line needs `<time_ns> \"<name>\"`",
                    ));
                };
                let time_ns = parse_canonical_u64(time_token, line_no, "marker time")?;
                if time_ns > duration_ns {
                    return Err(parse_error(
                        line_no,
                        format!(
                            "marker time {time_ns} ns is beyond the clip duration {duration_ns} ns"
                        ),
                    ));
                }
                let marker_name =
                    parse_quoted_full(name_text, line_no, MAX_NAME_BYTES, "marker name")?;
                check_name_text("marker name", &marker_name, line_no)?;
                if let Some((previous_time, previous_name)) = &previous_marker {
                    if (time_ns, marker_name.as_str()) <= (*previous_time, previous_name.as_str()) {
                        return Err(parse_error(
                            line_no,
                            "markers must be written in strictly increasing (time_ns, name) order",
                        ));
                    }
                }
                previous_marker = Some((time_ns, marker_name.clone()));
                markers.push(Marker::new(time_ns, marker_name));
                index += 1;
            } else {
                return Err(parse_error(line_no, format!("unknown field {line:?}")));
            }
        }

        AnimationClip::new(name, duration_ns, tracks, markers)
            .map_err(|error| parse_error(0, error.to_string()))
    }

    /// Atomically writes the clip as `trit-anim-clip 1` text to `path`.
    ///
    /// The text is checked against [`MAX_CLIP_TEXT_BYTES`], written to a unique
    /// temporary file in the destination directory, synced, and renamed over
    /// `path`. On any failure the temporary file is removed and `path` keeps its
    /// previous contents.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), AnimError> {
        let path = path.as_ref();
        let text = self.try_to_text()?;
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let mut last_error: Option<AnimError> = None;
        for _ in 0..32 {
            let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let mut temp_name = OsString::from(".");
            temp_name.push(
                path.file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("clip")),
            );
            temp_name.push(format!(".tmp-{}-{counter}", std::process::id()));
            let temp_path = parent.join(temp_name);
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(io_error("create temporary file for", &temp_path, &error))
                }
            };
            let written = file
                .write_all(text.as_bytes())
                .and_then(|()| file.sync_all());
            drop(file);
            if let Err(error) = written {
                let _ = fs::remove_file(&temp_path);
                return Err(io_error("write temporary file", &temp_path, &error));
            }
            if let Err(error) = fs::rename(&temp_path, path) {
                let _ = fs::remove_file(&temp_path);
                last_error = Some(io_error("replace", path, &error));
                break;
            }
            return Ok(());
        }
        Err(last_error.unwrap_or_else(|| {
            AnimError::Io(format!(
                "could not create a unique temporary file next to {}",
                path.display()
            ))
        }))
    }

    /// Loads a clip from a `trit-anim-clip 1` file written by
    /// [`AnimationClip::save`] (or any valid clip text).
    ///
    /// Files larger than [`MAX_CLIP_TEXT_BYTES`] are rejected before reading
    /// their full contents.
    pub fn load(path: impl AsRef<Path>) -> Result<AnimationClip, AnimError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(|error| io_error("read", path, &error))?;
        if metadata.len() > MAX_CLIP_TEXT_BYTES as u64 {
            return Err(AnimError::TextTooLarge {
                bytes: usize::try_from(metadata.len()).unwrap_or(usize::MAX),
                limit: MAX_CLIP_TEXT_BYTES,
            });
        }
        let bytes = fs::read(path).map_err(|error| io_error("read", path, &error))?;
        if bytes.len() > MAX_CLIP_TEXT_BYTES {
            return Err(AnimError::TextTooLarge {
                bytes: bytes.len(),
                limit: MAX_CLIP_TEXT_BYTES,
            });
        }
        let text = String::from_utf8(bytes).map_err(|_| AnimError::Parse {
            line: 0,
            message: "clip text is not valid UTF-8".to_owned(),
        })?;
        AnimationClip::from_text(&text)
    }
}
