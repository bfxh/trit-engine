//! Script parsing entry, tokenizer and token parsers.
//!
//! Split out of `script.rs` in round 107; same code, own module.

use super::*;

/// Parses script text into its operations.
///
/// Strict parsing rules are documented on the [module](self). The header must
/// be the first line and equal [`SCRIPT_HEADER`]. Comments (lines whose first
/// non-whitespace character is `#`) and blank lines are ignored; the first
/// error stops parsing and reports its 1-based line.
pub fn parse_script(text: &str) -> Result<Vec<ScriptOp>, ScriptError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(ScriptError::Parse {
            line: 0,
            message: format!(
                "script text of {} bytes exceeds {MAX_TEXT_BYTES} bytes",
                text.len()
            ),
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
    let mut lines = body.split('\n');
    let header = lines.next().unwrap_or("");
    if header != SCRIPT_HEADER {
        return Err(parse_error(1, format!("expected header {SCRIPT_HEADER:?}")));
    }
    let mut ops = Vec::new();
    for (index, raw) in lines.enumerate() {
        let line_no = index + 2;
        let trimmed = raw.trim_matches(|ch| ch == ' ' || ch == '\t');
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens = tokenize_line(trimmed).map_err(|message| parse_error(line_no, message))?;
        if tokens.is_empty() {
            continue;
        }
        ops.push(parse_op(&tokens, line_no)?);
    }
    Ok(ops)
}

pub(super) fn parse_error(line: usize, message: impl Into<String>) -> ScriptError {
    ScriptError::Parse {
        line,
        message: message.into(),
    }
}

/// Splits one command line into tokens, keeping quoted strings and bracketed
/// groups (`()`, `[]`, `{}`) together even when they contain spaces.
pub(super) fn tokenize_line(line: &str) -> Result<Vec<String>, String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut closers: Vec<char> = Vec::new();
    for ch in line.chars() {
        if in_quotes {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            has_token = true;
        } else {
            match ch {
                '"' => {
                    in_quotes = true;
                    current.push(ch);
                    has_token = true;
                }
                '(' => {
                    closers.push(')');
                    current.push(ch);
                    has_token = true;
                }
                '[' => {
                    closers.push(']');
                    current.push(ch);
                    has_token = true;
                }
                '{' => {
                    closers.push('}');
                    current.push(ch);
                    has_token = true;
                }
                ')' | ']' | '}' => {
                    match closers.pop() {
                        Some(expected) if expected == ch => {}
                        _ => return Err(format!("unbalanced {ch:?} in command line")),
                    }
                    current.push(ch);
                    has_token = true;
                }
                ' ' | '\t' => {
                    if closers.is_empty() {
                        if has_token {
                            tokens.push(std::mem::take(&mut current));
                            has_token = false;
                        }
                    } else {
                        current.push(ch);
                        has_token = true;
                    }
                }
                other => {
                    current.push(other);
                    has_token = true;
                }
            }
        }
    }
    if in_quotes {
        return Err("unterminated quoted string".to_owned());
    }
    if !closers.is_empty() {
        return Err("unbalanced brackets in command line".to_owned());
    }
    if has_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Decodes one quoted string token (`"..."` with scene text escapes).
pub(super) fn decode_quoted_string(token: &str, line: usize) -> Result<String, ScriptError> {
    let mut chars = token.chars();
    if chars.next() != Some('"') {
        return Err(parse_error(
            line,
            format!("expected a quoted string, found {token:?}"),
        ));
    }
    let mut out = String::new();
    loop {
        let Some(ch) = chars.next() else {
            return Err(parse_error(line, "unterminated quoted string"));
        };
        match ch {
            '"' => {
                if chars.next().is_some() {
                    return Err(parse_error(
                        line,
                        format!("trailing characters after quoted string: {token:?}"),
                    ));
                }
                return Ok(out);
            }
            '\\' => {
                let Some(escape) = chars.next() else {
                    return Err(parse_error(line, "unterminated escape sequence"));
                };
                match escape {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        if chars.next() != Some('{') {
                            return Err(parse_error(line, "expected '{' after \\u"));
                        }
                        let mut digits = 0usize;
                        let mut value = 0u32;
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
                        let Some(decoded) = char::from_u32(value) else {
                            return Err(parse_error(
                                line,
                                format!("\\u{{{value:x}}} is not a Unicode scalar value"),
                            ));
                        };
                        out.push(decoded);
                    }
                    other => {
                        return Err(parse_error(line, format!("illegal escape \\{other}")));
                    }
                }
            }
            ch if ch.is_control() => {
                return Err(parse_error(
                    line,
                    format!("raw control character U+{:04X} in string", ch as u32),
                ));
            }
            ch => out.push(ch),
        }
    }
}

pub(super) fn parse_u64_token(token: &str, line: usize, what: &str) -> Result<u64, ScriptError> {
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

pub(super) fn parse_entity_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<EntityId, ScriptError> {
    let raw = parse_u64_token(token, line, what)?;
    EntityId::new(raw).ok_or_else(|| parse_error(line, format!("{what} must be non-zero")))
}

pub(super) fn parse_optional_entity(
    token: &str,
    line: usize,
    what: &str,
) -> Result<Option<EntityId>, ScriptError> {
    if token == "none" {
        Ok(None)
    } else {
        parse_entity_token(token, line, what).map(Some)
    }
}

pub(super) fn parse_optional_text(
    token: &str,
    line: usize,
    what: &str,
) -> Result<Option<String>, ScriptError> {
    if token == "none" {
        Ok(None)
    } else {
        decode_quoted_string(token, line)
            .map(Some)
            .map_err(|error| reword_quoted_error(error, what))
    }
}

pub(super) fn parse_required_text(
    token: &str,
    line: usize,
    what: &str,
) -> Result<String, ScriptError> {
    decode_quoted_string(token, line).map_err(|error| reword_quoted_error(error, what))
}

pub(super) fn reword_quoted_error(error: ScriptError, what: &str) -> ScriptError {
    match error {
        ScriptError::Parse { line, message } => parse_error(line, format!("{what}: {message}")),
        other => other,
    }
}

pub(super) fn parse_component_name_token(token: &str, line: usize) -> Result<String, ScriptError> {
    validate_component_name(token)
        .map_err(|_| parse_error(line, format!("invalid component name {token:?}")))?;
    Ok(token.to_owned())
}

/// Parses one canonical component value using the `trit-scene` value parser by
/// embedding it in a minimal canonical scene text.
pub(super) fn parse_component_value_token(
    token: &str,
    line: usize,
) -> Result<ComponentValue, ScriptError> {
    if token.is_empty() {
        return Err(parse_error(line, "missing component value"));
    }
    let text = format!(
        "{SCENE_HEADER}\nnext_id 2\nentity 1\nparent none\nchildren\ncomponent probe {token}\nend\n"
    );
    let scene = Scene::from_text(&text).map_err(|error| {
        parse_error(line, format!("invalid component value {token:?}: {error}"))
    })?;
    let probe = EntityId::new(1).expect("literal one is non-zero");
    scene
        .entity(probe)
        .and_then(|entity| entity.component("probe").cloned())
        .ok_or_else(|| parse_error(line, "component value parser produced no value"))
}

pub(super) fn parse_optional_transform(
    token: &str,
    line: usize,
    what: &str,
) -> Result<Option<Transform>, ScriptError> {
    if token == "none" {
        Ok(None)
    } else {
        parse_transform_token(token, line, what).map(Some)
    }
}

pub(super) fn parse_transform_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<Transform, ScriptError> {
    let value = parse_component_value_token(token, line)?;
    Transform::from_component_value(&value)
        .map_err(|error| parse_error(line, format!("invalid {what}: {error}")))
}

pub(super) fn parse_bool_token(token: &str, line: usize) -> Result<bool, ScriptError> {
    match token {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(parse_error(
            line,
            format!("expected true or false, found {other:?}"),
        )),
    }
}

pub(super) fn parse_component_pairs(
    tokens: &[String],
    line: usize,
) -> Result<BTreeMap<String, ComponentValue>, ScriptError> {
    if !tokens.len().is_multiple_of(2) {
        return Err(parse_error(
            line,
            "component arguments must be <name> <value> pairs",
        ));
    }
    let mut values = BTreeMap::new();
    let mut index = 0usize;
    while index < tokens.len() {
        let name = parse_component_name_token(&tokens[index], line)?;
        let value = parse_component_value_token(&tokens[index + 1], line)?;
        if values.insert(name.clone(), value).is_some() {
            return Err(parse_error(
                line,
                format!("duplicate component name {name:?}"),
            ));
        }
        index += 2;
    }
    Ok(values)
}
