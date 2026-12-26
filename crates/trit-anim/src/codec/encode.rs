//! Clip text encoding: errors, escaping, properties, values, tracks and document lines.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

/// Version number in the clip text header.
pub const CLIP_FORMAT_VERSION: u32 = 1;

/// Exact clip text header line.
pub const CLIP_HEADER: &str = "trit-anim-clip 1";

pub(super) static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn parse_error(line: usize, message: impl Into<String>) -> AnimError {
    AnimError::Parse {
        line,
        message: message.into(),
    }
}

pub(super) fn io_error(action: &str, path: &Path, error: &std::io::Error) -> AnimError {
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

pub(super) fn encode_property(property: &TrackProperty, out: &mut String) {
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

pub(super) fn encode_value(value: &KeyframeValue, out: &mut String) {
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

pub(super) fn encode_track(track: &Track, out: &mut String) {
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
pub(super) fn document_lines(text: &str) -> Result<Vec<&str>, AnimError> {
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
