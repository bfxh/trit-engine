//! Canonical integer / float parsing, tuples, keyframe values, properties and name checks.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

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

pub(super) fn parse_canonical_i64(token: &str, line: usize, what: &str) -> Result<i64, AnimError> {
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

pub(super) fn parse_tuple<'a>(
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

pub(super) fn parse_keyframe_value(token: &str, line: usize) -> Result<KeyframeValue, AnimError> {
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

pub(super) fn parse_property(token: &str, line: usize) -> Result<TrackProperty, AnimError> {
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

pub(super) fn check_name_text(what: &str, name: &str, line: usize) -> Result<(), AnimError> {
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
