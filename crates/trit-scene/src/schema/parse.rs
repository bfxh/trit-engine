//! Schema token parsing and codec error mapping helpers.
//!
//! Split out of `schema.rs` in round 107; same code, own module.

use super::*;

pub(super) fn schema_parse_error(line: usize, message: impl Into<String>) -> SchemaError {
    SchemaError::Parse {
        line,
        message: message.into(),
    }
}

pub(super) fn map_codec_error(error: SceneError) -> SchemaError {
    match error {
        SceneError::TextTooLarge { bytes, limit } => SchemaError::TextTooLarge { bytes, limit },
        SceneError::Parse { line, message } => SchemaError::Parse { line, message },
        other => SchemaError::Parse {
            line: 0,
            message: other.to_string(),
        },
    }
}

pub(super) fn encode_kind(kind: &ValueKind, out: &mut String) {
    match kind {
        ValueKind::Bool => out.push_str("bool"),
        ValueKind::Int { min, max } => {
            let _ = write!(out, "int {min} {max}");
        }
        ValueKind::Float { min, max } => {
            let _ = write!(out, "float {min} {max}");
        }
        ValueKind::Text { max_bytes } => {
            let _ = write!(out, "text {max_bytes}");
        }
        ValueKind::Vec3i { min, max } => {
            out.push_str("vec3i ");
            match min {
                Some(value) => {
                    let _ = write!(out, "{value}");
                }
                None => out.push_str("none"),
            }
            out.push(' ');
            match max {
                Some(value) => {
                    let _ = write!(out, "{value}");
                }
                None => out.push_str("none"),
            }
        }
        ValueKind::Transform => out.push_str("transform"),
        ValueKind::Any => out.push_str("any"),
    }
}

pub(super) fn parse_canonical_u64_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<u64, SchemaError> {
    if token.is_empty() {
        return Err(schema_parse_error(line, format!("{what} is missing")));
    }
    let value: u64 = token
        .parse()
        .map_err(|_| schema_parse_error(line, format!("{what} {token:?} is not a u64")))?;
    if value.to_string() != token {
        return Err(schema_parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

pub(super) fn parse_canonical_i64_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<i64, SchemaError> {
    if token.is_empty() {
        return Err(schema_parse_error(line, format!("{what} is missing")));
    }
    let value: i64 = token
        .parse()
        .map_err(|_| schema_parse_error(line, format!("{what} {token:?} is not an i64")))?;
    if value.to_string() != token {
        return Err(schema_parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

pub(super) fn parse_canonical_f64_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<f64, SchemaError> {
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(schema_parse_error(
            line,
            format!("invalid {what} {token:?}"),
        ));
    }
    let value: f64 = token
        .parse()
        .map_err(|_| schema_parse_error(line, format!("invalid {what} {token:?}")))?;
    if !value.is_finite() {
        return Err(schema_parse_error(
            line,
            format!("{what} {token:?} is not finite"),
        ));
    }
    if value.to_string() != token {
        return Err(schema_parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

pub(super) fn parse_optional_i64_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<Option<i64>, SchemaError> {
    if token == "none" {
        Ok(None)
    } else {
        parse_canonical_i64_token(token, line, what).map(Some)
    }
}

pub(super) fn parse_kind(rest: &str, line: usize) -> Result<ValueKind, SchemaError> {
    let tokens: Vec<&str> = rest.split(' ').collect();
    if tokens.iter().any(|token| token.is_empty()) {
        return Err(schema_parse_error(line, "kind line has an empty field"));
    }
    let head = tokens.first().copied().unwrap_or("");
    let kind = match (head, tokens.len()) {
        ("bool", 1) => ValueKind::Bool,
        ("int", 3) => ValueKind::Int {
            min: parse_canonical_i64_token(tokens[1], line, "int min")?,
            max: parse_canonical_i64_token(tokens[2], line, "int max")?,
        },
        ("float", 3) => ValueKind::Float {
            min: parse_canonical_f64_token(tokens[1], line, "float min")?,
            max: parse_canonical_f64_token(tokens[2], line, "float max")?,
        },
        ("text", 2) => {
            let raw = parse_canonical_u64_token(tokens[1], line, "text max_bytes")?;
            let max_bytes = usize::try_from(raw).map_err(|_| {
                schema_parse_error(line, format!("text max_bytes {raw} is outside usize range"))
            })?;
            ValueKind::Text { max_bytes }
        }
        ("vec3i", 3) => ValueKind::Vec3i {
            min: parse_optional_i64_token(tokens[1], line, "vec3i min")?,
            max: parse_optional_i64_token(tokens[2], line, "vec3i max")?,
        },
        ("transform", 1) => ValueKind::Transform,
        ("any", 1) => ValueKind::Any,
        _ => return Err(schema_parse_error(line, format!("invalid kind {rest:?}"))),
    };
    if let Some(message) = kind.bounds_error() {
        return Err(schema_parse_error(
            line,
            format!("invalid {} bounds: {message}", kind.name()),
        ));
    }
    Ok(kind)
}
