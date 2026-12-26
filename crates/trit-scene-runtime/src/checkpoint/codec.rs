//! Checkpoint value encoding/parsing helpers, `ValueParser` and `LineReader`.
//!
//! Split out of `checkpoint.rs` in round 107; same code, own module.

use super::*;

/// Validates a system-state map outside of text parsing: names must satisfy
/// the schedule's system-name rule, each state must fit
/// [`MAX_SYSTEM_STATE_BYTES`], the sum must fit [`MAX_SYSTEM_STATES_BYTES`]
/// and the number of entries must fit [`MAX_SYSTEMS`].
pub(crate) fn validate_system_state_map(
    system_states: &BTreeMap<String, String>,
) -> Result<(), SceneRuntimeError> {
    if system_states.len() > MAX_SYSTEMS {
        let system = system_states
            .keys()
            .nth(MAX_SYSTEMS)
            .cloned()
            .unwrap_or_default();
        return Err(SceneRuntimeError::InvalidSystemState {
            system,
            message: format!(
                "system state count {} exceeds the limit of {MAX_SYSTEMS}",
                system_states.len()
            ),
        });
    }
    let mut total = 0usize;
    for (name, state) in system_states {
        validate_system_name(name).map_err(|_| SceneRuntimeError::InvalidSystemState {
            system: name.clone(),
            message: format!("invalid system name {name:?}"),
        })?;
        if state.len() > MAX_SYSTEM_STATE_BYTES {
            return Err(SceneRuntimeError::InvalidSystemState {
                system: name.clone(),
                message: format!(
                    "state of {} bytes exceeds the {MAX_SYSTEM_STATE_BYTES}-byte limit",
                    state.len()
                ),
            });
        }
        total = total.checked_add(state.len()).ok_or_else(|| {
            SceneRuntimeError::InvalidSystemState {
                system: name.clone(),
                message: "total system state size overflow".to_owned(),
            }
        })?;
        if total > MAX_SYSTEM_STATES_BYTES {
            return Err(SceneRuntimeError::InvalidSystemState {
                system: name.clone(),
                message: format!(
                    "total system state exceeds the {MAX_SYSTEM_STATES_BYTES}-byte limit"
                ),
            });
        }
    }
    Ok(())
}

pub(super) fn bool_text(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

pub(super) fn push_escaped_char(ch: char, out: &mut String) {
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

pub(super) fn encode_escaped_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        push_escaped_char(ch, out);
    }
    out.push('"');
}

pub(super) fn encode_value(value: &ComponentValue, out: &mut String) {
    match value {
        ComponentValue::Null => out.push_str("null"),
        ComponentValue::Bool(true) => out.push_str("true"),
        ComponentValue::Bool(false) => out.push_str("false"),
        ComponentValue::Int(number) => {
            let _ = write!(out, "int:{number}");
        }
        ComponentValue::Float(number) => {
            let _ = write!(out, "float:{number}");
        }
        ComponentValue::Text(text) => {
            out.push_str("text:");
            encode_escaped_string(text, out);
        }
        ComponentValue::Vec3i([x, y, z]) => {
            let _ = write!(out, "vec3i({x},{y},{z})");
        }
        ComponentValue::List(items) => {
            out.push_str("list[");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                encode_value(item, out);
            }
            out.push(']');
        }
        ComponentValue::Map(entries) => {
            out.push_str("map{");
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                encode_escaped_string(key, out);
                out.push(':');
                encode_value(item, out);
            }
            out.push('}');
        }
    }
}

pub(super) fn parse_canonical_i64(token: &str, what: &str) -> Result<i64, String> {
    if token.is_empty() {
        return Err(format!("{what} is missing"));
    }
    let value: i64 = token
        .parse()
        .map_err(|_| format!("{what} {token:?} is not an i64"))?;
    if value.to_string() != token {
        return Err(format!("{what} {token:?} is not written canonically"));
    }
    Ok(value)
}

pub(super) fn parse_canonical_u64(
    token: &str,
    what: &str,
    line: usize,
) -> Result<u64, SceneRuntimeError> {
    if token.is_empty() {
        return Err(invalid(format!("line {line}: {what} is missing")));
    }
    let value: u64 = token
        .parse()
        .map_err(|_| invalid(format!("line {line}: {what} {token:?} is not a u64")))?;
    if value.to_string() != token {
        return Err(invalid(format!(
            "line {line}: {what} {token:?} is not written canonically"
        )));
    }
    Ok(value)
}

/// Parses one canonical double-quoted string token at the start of `input`
/// using the same strict grammar as component value strings, returning the
/// decoded text and the unconsumed remainder.
pub(super) fn parse_canonical_quoted_token(input: &str) -> Result<(String, &str), String> {
    let mut parser = ValueParser::new(input);
    let value = parser.parse_string()?;
    Ok((value, parser.remaining()))
}

pub(super) fn parse_usize(
    token: &str,
    what: &str,
    line: usize,
) -> Result<usize, SceneRuntimeError> {
    let value = parse_canonical_u64(token, what, line)?;
    usize::try_from(value)
        .map_err(|_| invalid(format!("line {line}: {what} {token:?} is out of range")))
}

pub(super) fn parse_bool(token: &str, what: &str, line: usize) -> Result<bool, SceneRuntimeError> {
    match token {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(invalid(format!(
            "line {line}: {what} must be `true` or `false`, found {token:?}"
        ))),
    }
}

pub(super) struct ValueParser<'a> {
    pub(super) input: &'a str,
    pub(super) position: usize,
    pub(super) nodes: usize,
    pub(super) text_bytes: usize,
}

impl<'a> ValueParser<'a> {
    pub(super) fn new(input: &'a str) -> Self {
        Self {
            input,
            position: 0,
            nodes: 0,
            text_bytes: 0,
        }
    }

    pub(super) fn remaining(&self) -> &'a str {
        &self.input[self.position..]
    }

    pub(super) fn eat(&mut self, literal: &str) -> bool {
        if self.remaining().starts_with(literal) {
            self.position += literal.len();
            true
        } else {
            false
        }
    }

    pub(super) fn expect_char(&mut self, expected: char) -> Result<(), String> {
        if self.remaining().starts_with(expected) {
            self.position += expected.len_utf8();
            Ok(())
        } else {
            Err(format!("expected {expected:?}"))
        }
    }

    pub(super) fn take_atom(&mut self) -> &'a str {
        let bytes = self.remaining().as_bytes();
        let mut end = 0usize;
        while end < bytes.len() && !matches!(bytes[end], b',' | b']' | b'}' | b')') {
            end += 1;
        }
        let atom = &self.remaining()[..end];
        self.position += end;
        atom
    }

    pub(super) fn push_char(&mut self, out: &mut String, ch: char) -> Result<(), String> {
        if out.len() + ch.len_utf8() > MAX_STRING_BYTES {
            return Err(format!("string exceeds the {MAX_STRING_BYTES}-byte limit"));
        }
        self.text_bytes = self.text_bytes.saturating_add(ch.len_utf8());
        if self.text_bytes > MAX_VALUE_TEXT_BYTES {
            return Err(format!(
                "value text exceeds the {MAX_VALUE_TEXT_BYTES}-byte limit"
            ));
        }
        out.push(ch);
        Ok(())
    }

    pub(super) fn parse_string(&mut self) -> Result<String, String> {
        self.expect_char('"')?;
        let mut out = String::new();
        loop {
            let Some(ch) = self.remaining().chars().next() else {
                return Err("unterminated string".to_owned());
            };
            match ch {
                '"' => {
                    self.position += 1;
                    return Ok(out);
                }
                '\\' => {
                    let start = self.position;
                    self.position += 1;
                    let Some(escape) = self.remaining().chars().next() else {
                        return Err("unterminated escape sequence".to_owned());
                    };
                    self.position += escape.len_utf8();
                    let decoded = match escape {
                        '\\' => '\\',
                        '"' => '"',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'u' => {
                            self.expect_char('{')?;
                            let mut digits = String::new();
                            loop {
                                let Some(next) = self.remaining().chars().next() else {
                                    return Err("unterminated \\u{...} escape".to_owned());
                                };
                                if next == '}' {
                                    self.position += 1;
                                    break;
                                }
                                let valid = next.is_ascii_digit() || ('a'..='f').contains(&next);
                                if !valid {
                                    return Err(format!(
                                        "invalid or non-canonical hex digit {next:?} in \\u{{...}} escape"
                                    ));
                                }
                                digits.push(next);
                                if digits.len() > 6 {
                                    return Err("\\u{...} escape has more than 6 digits".to_owned());
                                }
                                self.position += 1;
                            }
                            if digits.is_empty() {
                                return Err("\\u{} escape has no digits".to_owned());
                            }
                            if digits.len() > 1 && digits.starts_with('0') {
                                return Err("\\u{...} escape has leading zeros".to_owned());
                            }
                            let value = u32::from_str_radix(&digits, 16)
                                .map_err(|_| format!("invalid \\u{{{digits}}} escape"))?;
                            let Some(decoded) = char::from_u32(value) else {
                                return Err(format!(
                                    "\\u{{{value:x}}} is not a Unicode scalar value"
                                ));
                            };
                            decoded
                        }
                        other => return Err(format!("illegal escape \\{other}")),
                    };
                    let mut canonical = String::new();
                    push_escaped_char(decoded, &mut canonical);
                    if canonical != self.input[start..self.position] {
                        return Err(format!(
                            "non-canonical string escape {:?}",
                            &self.input[start..self.position]
                        ));
                    }
                    self.push_char(&mut out, decoded)?;
                }
                ch if ch.is_control() => {
                    return Err(format!(
                        "raw control character U+{:04X} in string",
                        ch as u32
                    ));
                }
                ch => {
                    self.position += ch.len_utf8();
                    self.push_char(&mut out, ch)?;
                }
            }
        }
    }

    pub(super) fn parse_i64_atom(&mut self, what: &str) -> Result<i64, String> {
        let token = self.take_atom();
        parse_canonical_i64(token, what)
    }

    pub(super) fn parse_value(&mut self, depth: usize) -> Result<ComponentValue, String> {
        if depth > MAX_VALUE_DEPTH {
            return Err(format!(
                "value nesting exceeds the depth limit of {MAX_VALUE_DEPTH}"
            ));
        }
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_VALUE_NODES {
            return Err(format!("value exceeds the {MAX_VALUE_NODES}-node limit"));
        }
        if self.eat("null") {
            Ok(ComponentValue::Null)
        } else if self.eat("true") {
            Ok(ComponentValue::Bool(true))
        } else if self.eat("false") {
            Ok(ComponentValue::Bool(false))
        } else if self.eat("int:") {
            let token = self.take_atom();
            Ok(ComponentValue::Int(parse_canonical_i64(token, "int")?))
        } else if self.eat("float:") {
            let token = self.take_atom();
            if token.is_empty()
                || token
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control())
            {
                return Err(format!("invalid float {token:?}"));
            }
            let value: f64 = token
                .parse()
                .map_err(|_| format!("invalid float {token:?}"))?;
            if !value.is_finite() {
                return Err(format!("float {token:?} is not finite"));
            }
            if value.to_string() != token {
                return Err(format!("float {token:?} is not written canonically"));
            }
            Ok(ComponentValue::Float(value))
        } else if self.eat("text:") {
            Ok(ComponentValue::Text(self.parse_string()?))
        } else if self.eat("vec3i(") {
            let x = self.parse_i64_atom("vec3i x")?;
            self.expect_char(',')?;
            let y = self.parse_i64_atom("vec3i y")?;
            self.expect_char(',')?;
            let z = self.parse_i64_atom("vec3i z")?;
            self.expect_char(')')?;
            Ok(ComponentValue::Vec3i([x, y, z]))
        } else if self.eat("list[") {
            let mut items = Vec::new();
            if self.eat("]") {
                return Ok(ComponentValue::List(items));
            }
            loop {
                if items.len() >= MAX_COLLECTION_LEN {
                    return Err(format!("list exceeds the {MAX_COLLECTION_LEN}-entry limit"));
                }
                items.push(self.parse_value(depth + 1)?);
                if self.eat(",") {
                    continue;
                }
                if self.eat("]") {
                    break;
                }
                return Err("expected ',' or ']' in list".to_owned());
            }
            Ok(ComponentValue::List(items))
        } else if self.eat("map{") {
            let mut entries: BTreeMap<String, ComponentValue> = BTreeMap::new();
            if self.eat("}") {
                return Ok(ComponentValue::Map(entries));
            }
            loop {
                if entries.len() >= MAX_COLLECTION_LEN {
                    return Err(format!("map exceeds the {MAX_COLLECTION_LEN}-entry limit"));
                }
                let key = self.parse_string()?;
                self.expect_char(':')?;
                let value = self.parse_value(depth + 1)?;
                if entries
                    .keys()
                    .next_back()
                    .is_some_and(|previous| previous >= &key)
                {
                    return Err(format!(
                        "map key {key:?} is duplicated or out of ascending order"
                    ));
                }
                entries.insert(key, value);
                if self.eat(",") {
                    continue;
                }
                if self.eat("}") {
                    break;
                }
                return Err("expected ',' or '}' in map".to_owned());
            }
            Ok(ComponentValue::Map(entries))
        } else {
            Err("expected a component value".to_owned())
        }
    }

    pub(super) fn finish(self) -> Result<(), String> {
        if self.position == self.input.len() {
            Ok(())
        } else {
            Err(format!(
                "trailing characters after value: {:?}",
                self.remaining()
            ))
        }
    }
}

pub(super) fn parse_value_text(
    text: &str,
    line: usize,
) -> Result<ComponentValue, SceneRuntimeError> {
    let mut parser = ValueParser::new(text);
    let value = parser
        .parse_value(0)
        .map_err(|message| invalid(format!("line {line}: {message}")))?;
    parser
        .finish()
        .map_err(|message| invalid(format!("line {line}: {message}")))?;
    value
        .validate()
        .map_err(|error| invalid(format!("line {line}: invalid value: {error}")))?;
    Ok(value)
}

pub(super) struct LineReader<'a> {
    pub(super) text: &'a str,
    pub(super) position: usize,
    pub(super) line_number: usize,
}

impl<'a> LineReader<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        Self {
            text,
            position: 0,
            line_number: 0,
        }
    }

    pub(super) fn peek_line_number(&self) -> usize {
        self.line_number + 1
    }

    pub(super) fn line_number(&self) -> usize {
        self.line_number
    }

    pub(super) fn next_line(&mut self) -> Result<&'a str, SceneRuntimeError> {
        if self.position >= self.text.len() {
            return Err(invalid(format!(
                "line {}: unexpected end of checkpoint",
                self.line_number + 1
            )));
        }
        let rest = &self.text[self.position..];
        let Some(end) = rest.find('\n') else {
            return Err(invalid(format!(
                "line {}: line is not terminated by a newline",
                self.line_number + 1
            )));
        };
        let line = &rest[..end];
        if line.contains('\r') {
            return Err(invalid(format!(
                "line {}: raw carriage return is not allowed",
                self.line_number + 1
            )));
        }
        self.position += end + 1;
        self.line_number += 1;
        Ok(line)
    }

    pub(super) fn remaining(&self) -> &'a str {
        &self.text[self.position..]
    }

    /// Reads a length-prefixed block of exactly `len` UTF-8 bytes starting at
    /// the current position, followed by exactly one `\n` terminator.
    ///
    /// `header_line` is the line number of the block header, used in errors.
    /// The block bytes are arbitrary UTF-8 (they may contain newlines and
    /// control characters); a length that splits a code point, truncation and
    /// a missing terminator are rejected.
    pub(super) fn read_block(
        &mut self,
        len: usize,
        what: &str,
        header_line: usize,
    ) -> Result<&'a str, SceneRuntimeError> {
        let start = self.position;
        let end = start.checked_add(len).ok_or_else(|| {
            invalid(format!(
                "line {header_line}: {what} length {len} overflows the document position"
            ))
        })?;
        if end > self.text.len() {
            return Err(invalid(format!(
                "line {header_line}: {what} is truncated (expected {len} bytes, found {})",
                self.text.len() - start
            )));
        }
        let block = self.text.get(start..end).ok_or_else(|| {
            invalid(format!(
                "line {header_line}: {what} length {len} splits a UTF-8 code point"
            ))
        })?;
        if self.text.as_bytes().get(end) != Some(&b'\n') {
            return Err(invalid(format!(
                "line {header_line}: {what} must be followed by a single newline terminator"
            )));
        }
        self.position = end + 1;
        let embedded_newlines = block.bytes().filter(|&byte| byte == b'\n').count();
        self.line_number = self.line_number.saturating_add(1 + embedded_newlines);
        Ok(block)
    }

    pub(super) fn tokens_exact(
        &mut self,
        keyword: &str,
        count: usize,
    ) -> Result<(usize, Vec<&'a str>, &'a str), SceneRuntimeError> {
        let line_no = self.peek_line_number();
        let line = self.next_line()?;
        let rest = line
            .strip_prefix(keyword)
            .and_then(|rest| rest.strip_prefix(' '))
            .ok_or_else(|| {
                invalid(format!(
                    "line {line_no}: expected `{keyword} ...`, found {line:?}"
                ))
            })?;
        let tokens: Vec<&str> = rest.split(' ').collect();
        if tokens.len() != count || tokens.iter().any(|token| token.is_empty()) {
            return Err(invalid(format!(
                "line {line_no}: `{keyword}` expects {count} field(s), found {line:?}"
            )));
        }
        Ok((line_no, tokens, line))
    }

    pub(super) fn scalar_u64(&mut self, keyword: &str) -> Result<u64, SceneRuntimeError> {
        let (line_no, tokens, _) = self.tokens_exact(keyword, 1)?;
        parse_canonical_u64(tokens[0], keyword, line_no)
    }

    pub(super) fn scalar_usize(&mut self, keyword: &str) -> Result<usize, SceneRuntimeError> {
        let (line_no, tokens, _) = self.tokens_exact(keyword, 1)?;
        parse_usize(tokens[0], keyword, line_no)
    }
}
