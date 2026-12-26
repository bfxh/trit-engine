//! Token splitting, quoted tokens and canonical scalar parsing helpers.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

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

pub(super) fn push_bounded(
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
