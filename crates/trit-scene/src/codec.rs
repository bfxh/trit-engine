//! Deterministic, versioned text persistence for scenes and prefabs.
//!
//! Scene format (`trit-scene 1`):
//!
//! ```text
//! trit-scene 1
//! next_id <u64>
//! entity <id>
//! parent none|<parent-id>
//! children [<child-id> ...]
//! component <name> <value>          (zero or more)
//! end
//! ...                               (entities in ascending id order)
//! ```
//!
//! A prefab uses the same entity blocks without `children` and with local ids
//! `0..n-1` (parent ids must be smaller than the child id):
//!
//! ```text
//! trit-prefab 1
//! name "<escaped>"
//! entity 0
//! parent none
//! component <name> <value>
//! end
//! ```
//!
//! Values use a compact grammar: `null`, `true`, `false`, `int:<dec>`,
//! `float:<finite>`, `text:"<escaped>"`, `vec3i(x,y,z)`, `list[...]`,
//! `map{"key":value,...}`. Strings escape `\\`, `\"`, `\n`, `\r`, `\t` and
//! other control characters as `\u{hex}`; all other Unicode is written raw.
//! Components, map keys and entity ids are written in ascending order.
//!
//! Parsing is strict: the header, canonical integer spelling, record order,
//! escapes, value limits, component rules, duplicate ids, hierarchy
//! consistency, cycles, depth, capacity and `next_id > every used id` are all
//! checked before any `Scene` or `Prefab` is built. A trailing newline is
//! accepted and written; extra blank lines, raw carriage returns and trailing
//! data are rejected. Documents larger than [`MAX_TEXT_BYTES`] are rejected
//! before parsing.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

use crate::events::SceneEvent;
use crate::id::EntityId;
use crate::limits::{
    SceneLimits, MAX_COLLECTION_LEN, MAX_STRING_BYTES, MAX_TEXT_BYTES, MAX_VALUE_DEPTH,
    MAX_VALUE_NODES, MAX_VALUE_TEXT_BYTES,
};
use crate::scene::{Entity, Scene, SceneError};
use crate::value::{validate_component_name, ComponentValue};

/// Version number in the scene text header.
pub const SCENE_FORMAT_VERSION: u32 = 1;
/// Version number in the prefab text header.
pub const PREFAB_FORMAT_VERSION: u32 = 1;
/// Exact scene header line.
pub const SCENE_HEADER: &str = "trit-scene 1";
/// Exact prefab header line.
pub const PREFAB_HEADER: &str = "trit-prefab 1";

fn parse_error(line: usize, message: impl Into<String>) -> SceneError {
    SceneError::Parse {
        line,
        message: message.into(),
    }
}

/// Splits a document into lines, rejecting oversized input, raw CR bytes and an
/// extra empty trailing line. One final `\n` is optional and consumed.
pub(crate) fn document_lines(text: &str) -> Result<Vec<&str>, SceneError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(SceneError::TextTooLarge {
            bytes: text.len(),
            limit: MAX_TEXT_BYTES,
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

pub(crate) fn encode_escaped_string(text: &str, out: &mut String) {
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

pub(crate) fn encode_value(value: &ComponentValue, out: &mut String) {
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

pub(crate) fn parse_canonical_u64_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<u64, SceneError> {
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

pub(crate) fn parse_canonical_i64_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<i64, SceneError> {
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

fn parse_entity_id_token(token: &str, line: usize, what: &str) -> Result<EntityId, SceneError> {
    let raw = parse_canonical_u64_token(token, line, what)?;
    EntityId::new(raw).ok_or_else(|| parse_error(line, format!("{what} must be non-zero")))
}

/// Recursive-descent parser for one value expression.
pub(crate) struct ValueParser<'a> {
    input: &'a str,
    position: usize,
    line: usize,
    nodes: usize,
    text_bytes: usize,
}

impl<'a> ValueParser<'a> {
    pub(crate) fn new(input: &'a str, line: usize) -> Self {
        Self {
            input,
            position: 0,
            line,
            nodes: 0,
            text_bytes: 0,
        }
    }

    fn fail(&self, message: impl Into<String>) -> SceneError {
        parse_error(self.line, message)
    }

    fn remaining(&self) -> &'a str {
        &self.input[self.position..]
    }

    /// The unparsed remainder of the input.
    pub(crate) fn rest(&self) -> &'a str {
        self.remaining()
    }

    fn eat(&mut self, literal: &str) -> bool {
        if self.remaining().starts_with(literal) {
            self.position += literal.len();
            true
        } else {
            false
        }
    }

    fn expect_char(&mut self, expected: char) -> Result<(), SceneError> {
        if self.remaining().starts_with(expected) {
            self.position += expected.len_utf8();
            Ok(())
        } else {
            Err(self.fail(format!("expected {expected:?}")))
        }
    }

    fn take_atom(&mut self) -> &'a str {
        let bytes = self.remaining().as_bytes();
        let mut end = 0usize;
        while end < bytes.len() && !matches!(bytes[end], b',' | b']' | b'}' | b')') {
            end += 1;
        }
        let atom = &self.remaining()[..end];
        self.position += end;
        atom
    }

    fn push_char(&mut self, out: &mut String, ch: char) -> Result<(), SceneError> {
        if out.len() + ch.len_utf8() > MAX_STRING_BYTES {
            return Err(self.fail(format!("string exceeds the {MAX_STRING_BYTES}-byte limit")));
        }
        self.text_bytes = self.text_bytes.saturating_add(ch.len_utf8());
        if self.text_bytes > MAX_VALUE_TEXT_BYTES {
            return Err(self.fail(format!(
                "value text exceeds the {MAX_VALUE_TEXT_BYTES}-byte limit"
            )));
        }
        out.push(ch);
        Ok(())
    }

    pub(crate) fn parse_string(&mut self) -> Result<String, SceneError> {
        self.expect_char('"')?;
        let mut out = String::new();
        loop {
            let Some(ch) = self.remaining().chars().next() else {
                return Err(self.fail("unterminated string"));
            };
            match ch {
                '"' => {
                    self.position += 1;
                    return Ok(out);
                }
                '\\' => {
                    self.position += 1;
                    let Some(escape) = self.remaining().chars().next() else {
                        return Err(self.fail("unterminated escape sequence"));
                    };
                    self.position += escape.len_utf8();
                    match escape {
                        '\\' => self.push_char(&mut out, '\\')?,
                        '"' => self.push_char(&mut out, '"')?,
                        'n' => self.push_char(&mut out, '\n')?,
                        'r' => self.push_char(&mut out, '\r')?,
                        't' => self.push_char(&mut out, '\t')?,
                        'u' => {
                            self.expect_char('{')?;
                            let mut digits = 0usize;
                            let mut value = 0u32;
                            loop {
                                let Some(next) = self.remaining().chars().next() else {
                                    return Err(self.fail("unterminated \\u{...} escape"));
                                };
                                if next == '}' {
                                    self.position += 1;
                                    break;
                                }
                                let Some(digit) = next.to_digit(16) else {
                                    return Err(self.fail(format!(
                                        "invalid hex digit {next:?} in \\u{{...}} escape"
                                    )));
                                };
                                digits += 1;
                                if digits > 6 {
                                    return Err(self.fail("\\u{...} escape has more than 6 digits"));
                                }
                                self.position += 1;
                                value = value * 16 + digit;
                            }
                            if digits == 0 {
                                return Err(self.fail("\\u{} escape has no digits"));
                            }
                            let Some(decoded) = char::from_u32(value) else {
                                return Err(self.fail(format!(
                                    "\\u{{{value:x}}} is not a Unicode scalar value"
                                )));
                            };
                            self.push_char(&mut out, decoded)?;
                        }
                        other => {
                            return Err(self.fail(format!("illegal escape \\{other}")));
                        }
                    }
                }
                ch if ch.is_control() => {
                    return Err(self.fail(format!(
                        "raw control character U+{:04X} in string",
                        ch as u32
                    )));
                }
                ch => {
                    self.position += ch.len_utf8();
                    self.push_char(&mut out, ch)?;
                }
            }
        }
    }

    pub(crate) fn parse_value(&mut self, depth: usize) -> Result<ComponentValue, SceneError> {
        if depth > MAX_VALUE_DEPTH {
            return Err(self.fail(format!(
                "value nesting exceeds the depth limit of {MAX_VALUE_DEPTH}"
            )));
        }
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_VALUE_NODES {
            return Err(self.fail(format!("value exceeds the {MAX_VALUE_NODES}-node limit")));
        }
        if self.eat("null") {
            Ok(ComponentValue::Null)
        } else if self.eat("true") {
            Ok(ComponentValue::Bool(true))
        } else if self.eat("false") {
            Ok(ComponentValue::Bool(false))
        } else if self.eat("int:") {
            let token = self.take_atom();
            Ok(ComponentValue::Int(parse_canonical_i64_token(
                token, self.line, "int",
            )?))
        } else if self.eat("float:") {
            let token = self.take_atom();
            if token.is_empty()
                || token
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control())
            {
                return Err(self.fail(format!("invalid float {token:?}")));
            }
            let value: f64 = token
                .parse()
                .map_err(|_| self.fail(format!("invalid float {token:?}")))?;
            if !value.is_finite() {
                return Err(self.fail(format!("float {token:?} is not finite")));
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
                    return Err(
                        self.fail(format!("list exceeds the {MAX_COLLECTION_LEN}-entry limit"))
                    );
                }
                items.push(self.parse_value(depth + 1)?);
                if self.eat(",") {
                    continue;
                }
                if self.eat("]") {
                    break;
                }
                return Err(self.fail("expected ',' or ']' in list"));
            }
            Ok(ComponentValue::List(items))
        } else if self.eat("map{") {
            let mut entries = BTreeMap::new();
            if self.eat("}") {
                return Ok(ComponentValue::Map(entries));
            }
            loop {
                if entries.len() >= MAX_COLLECTION_LEN {
                    return Err(
                        self.fail(format!("map exceeds the {MAX_COLLECTION_LEN}-entry limit"))
                    );
                }
                let key = self.parse_string()?;
                self.expect_char(':')?;
                let value = self.parse_value(depth + 1)?;
                if entries.insert(key.clone(), value).is_some() {
                    return Err(self.fail(format!("duplicate map key {key:?}")));
                }
                if self.eat(",") {
                    continue;
                }
                if self.eat("}") {
                    break;
                }
                return Err(self.fail("expected ',' or '}' in map"));
            }
            Ok(ComponentValue::Map(entries))
        } else {
            Err(self.fail("expected a component value"))
        }
    }

    fn parse_i64_atom(&mut self, what: &str) -> Result<i64, SceneError> {
        let token = self.take_atom();
        parse_canonical_i64_token(token, self.line, what)
    }

    pub(crate) fn finish(self) -> Result<(), SceneError> {
        if self.position == self.input.len() {
            Ok(())
        } else {
            Err(parse_error(
                self.line,
                format!("trailing characters after value: {:?}", self.remaining()),
            ))
        }
    }
}

pub(crate) fn parse_value_full(input: &str, line: usize) -> Result<ComponentValue, SceneError> {
    let mut parser = ValueParser::new(input, line);
    let value = parser.parse_value(0)?;
    parser.finish()?;
    value
        .validate()
        .map_err(|error| parse_error(line, error.to_string()))?;
    Ok(value)
}

pub(crate) fn parse_quoted_string_full(input: &str, line: usize) -> Result<String, SceneError> {
    let mut parser = ValueParser::new(input, line);
    let value = parser.parse_string()?;
    parser.finish()?;
    Ok(value)
}

struct ParsedEntity {
    id: EntityId,
    line: usize,
    parent: Option<EntityId>,
    children: Vec<EntityId>,
    components: BTreeMap<String, ComponentValue>,
}

impl Scene {
    /// Serializes the whole scene deterministically as version 1 text.
    ///
    /// The result includes all entities, hierarchy (including child order),
    /// components, and `next_id`. It always ends with a newline. This method
    /// cannot fail; use [`Scene::try_to_text`] to enforce [`MAX_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(SCENE_HEADER);
        out.push('\n');
        let _ = writeln!(out, "next_id {}", self.next_id);
        for entity in self.entities.values() {
            let _ = writeln!(out, "entity {}", entity.id);
            match entity.parent {
                Some(parent) => {
                    let _ = writeln!(out, "parent {parent}");
                }
                None => out.push_str("parent none\n"),
            }
            out.push_str("children");
            for child in &entity.children {
                let _ = write!(out, " {child}");
            }
            out.push('\n');
            for (name, value) in &entity.components {
                out.push_str("component ");
                out.push_str(name);
                out.push(' ');
                encode_value(value, &mut out);
                out.push('\n');
            }
            out.push_str("end\n");
        }
        out
    }

    /// Like [`Scene::to_text`], but rejects a document above [`MAX_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, SceneError> {
        let text = self.to_text();
        if text.len() > MAX_TEXT_BYTES {
            return Err(SceneError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a scene from version 1 text with default limits.
    ///
    /// Parsing and validation complete before any scene is built; failures
    /// never produce a partial scene.
    pub fn from_text(text: &str) -> Result<Scene, SceneError> {
        Self::from_text_with_limits(text, SceneLimits::default())
    }

    /// Parses a scene from text, applying custom entity, component, hierarchy
    /// and event-queue limits. Text-size and value limits remain the crate-wide
    /// constants.
    pub fn from_text_with_limits(text: &str, limits: SceneLimits) -> Result<Scene, SceneError> {
        let lines = document_lines(text)?;
        if lines.first().copied() != Some(SCENE_HEADER) {
            return Err(parse_error(1, format!("expected header {SCENE_HEADER:?}")));
        }
        if lines.len() < 2 {
            return Err(parse_error(2, "missing next_id line"));
        }
        let next_line = lines[1];
        let next_token = next_line
            .strip_prefix("next_id ")
            .ok_or_else(|| parse_error(2, "expected `next_id <u64>`"))?;
        if next_token.contains(' ') {
            return Err(parse_error(2, "unexpected fields after next_id"));
        }
        let next_id = parse_canonical_u64_token(next_token, 2, "next_id")?;
        if next_id == 0 {
            return Err(parse_error(2, "next_id must be non-zero"));
        }

        let mut parsed: Vec<ParsedEntity> = Vec::new();
        let mut seen_ids: HashSet<EntityId> = HashSet::new();
        let mut index = 2usize;
        while index < lines.len() {
            let line_no = index + 1;
            let line = lines[index];
            let id_token = line
                .strip_prefix("entity ")
                .ok_or_else(|| parse_error(line_no, format!("unknown field {line:?}")))?;
            if id_token.contains(' ') {
                return Err(parse_error(line_no, "unexpected fields after entity id"));
            }
            let id = parse_entity_id_token(id_token, line_no, "entity id")?;
            if !seen_ids.insert(id) {
                return Err(parse_error(line_no, format!("duplicate entity id {id}")));
            }
            if parsed.len() >= limits.max_entities {
                return Err(parse_error(
                    line_no,
                    format!("entity count exceeds the limit of {}", limits.max_entities),
                ));
            }
            index += 1;

            if index >= lines.len() {
                return Err(parse_error(line_no, "missing parent line"));
            }
            let parent_line = lines[index];
            let parent_line_no = index + 1;
            let parent = if parent_line == "parent none" {
                None
            } else if let Some(token) = parent_line.strip_prefix("parent ") {
                if token.contains(' ') {
                    return Err(parse_error(
                        parent_line_no,
                        "unexpected fields after parent id",
                    ));
                }
                Some(parse_entity_id_token(token, parent_line_no, "parent id")?)
            } else {
                return Err(parse_error(
                    parent_line_no,
                    format!("expected `parent none` or `parent <id>`, found {parent_line:?}"),
                ));
            };
            index += 1;

            if index >= lines.len() {
                return Err(parse_error(parent_line_no, "missing children line"));
            }
            let children_line = lines[index];
            let children_line_no = index + 1;
            let children_suffix = if children_line == "children" {
                None
            } else if let Some(suffix) = children_line.strip_prefix("children ") {
                if suffix.is_empty() {
                    return Err(parse_error(
                        children_line_no,
                        "trailing space after children line",
                    ));
                }
                Some(suffix)
            } else {
                return Err(parse_error(
                    children_line_no,
                    format!("expected children line, found {children_line:?}"),
                ));
            };
            let mut children = Vec::new();
            let mut child_set = HashSet::new();
            if let Some(children_suffix) = children_suffix {
                for token in children_suffix.split(' ') {
                    if token.is_empty() {
                        return Err(parse_error(
                            children_line_no,
                            "empty child id (repeated space?)",
                        ));
                    }
                    let child = parse_entity_id_token(token, children_line_no, "child id")?;
                    if !child_set.insert(child) {
                        return Err(parse_error(
                            children_line_no,
                            format!("duplicate child id {child}"),
                        ));
                    }
                    children.push(child);
                }
            }
            index += 1;

            let mut components = BTreeMap::new();
            loop {
                if index >= lines.len() {
                    return Err(parse_error(
                        line_no,
                        "unterminated entity block (missing end)",
                    ));
                }
                let block_line = lines[index];
                let block_line_no = index + 1;
                if block_line == "end" {
                    index += 1;
                    break;
                }
                let Some(rest) = block_line.strip_prefix("component ") else {
                    return Err(parse_error(
                        block_line_no,
                        format!("unknown field {block_line:?} in entity block"),
                    ));
                };
                let Some((name, value_text)) = rest.split_once(' ') else {
                    return Err(parse_error(
                        block_line_no,
                        "component line needs a name and a value",
                    ));
                };
                validate_component_name(name).map_err(|_| {
                    parse_error(block_line_no, format!("invalid component name {name:?}"))
                })?;
                if components.contains_key(name) {
                    return Err(parse_error(
                        block_line_no,
                        format!("duplicate component {name:?}"),
                    ));
                }
                if components.len() >= limits.max_components_per_entity {
                    return Err(parse_error(
                        block_line_no,
                        format!(
                            "component count exceeds the limit of {}",
                            limits.max_components_per_entity
                        ),
                    ));
                }
                if value_text.is_empty() {
                    return Err(parse_error(block_line_no, "missing component value"));
                }
                let value = parse_value_full(value_text, block_line_no)?;
                components.insert(name.to_owned(), value);
                index += 1;
            }

            parsed.push(ParsedEntity {
                id,
                line: line_no,
                parent,
                children,
                components,
            });
        }

        // `next_id` must be strictly greater than every used identifier.
        if let Some(max_id) = parsed.iter().map(|entity| entity.id.0).max() {
            if next_id <= max_id {
                return Err(parse_error(
                    2,
                    format!("next_id {next_id} must be greater than the largest used id {max_id}"),
                ));
            }
        }

        // Map ids to positions for hierarchy validation.
        let mut index_by_id: HashMap<EntityId, usize> = HashMap::with_capacity(parsed.len());
        for (position, entity) in parsed.iter().enumerate() {
            index_by_id.insert(entity.id, position);
        }
        let mut listed_children: HashMap<EntityId, EntityId> = HashMap::new();
        for entity in &parsed {
            for &child in &entity.children {
                if child == entity.id {
                    return Err(parse_error(entity.line, "entity lists itself as a child"));
                }
                let Some(&child_position) = index_by_id.get(&child) else {
                    return Err(parse_error(
                        entity.line,
                        format!("child {child} does not exist"),
                    ));
                };
                if parsed[child_position].parent != Some(entity.id) {
                    return Err(parse_error(
                        entity.line,
                        format!("parent/children mismatch for child {child}"),
                    ));
                }
                if let Some(previous) = listed_children.insert(child, entity.id) {
                    return Err(parse_error(
                        entity.line,
                        format!(
                            "child {child} is listed under both {previous} and {}",
                            entity.id
                        ),
                    ));
                }
            }
            if let Some(parent) = entity.parent {
                if parent == entity.id {
                    return Err(parse_error(entity.line, "entity is its own parent"));
                }
                let Some(&parent_position) = index_by_id.get(&parent) else {
                    return Err(parse_error(
                        entity.line,
                        format!("parent {parent} does not exist"),
                    ));
                };
                if !parsed[parent_position].children.contains(&entity.id) {
                    return Err(parse_error(
                        entity.line,
                        format!("parent {parent} does not list child {}", entity.id),
                    ));
                }
            }
        }

        // Detect parent cycles with a three-colour walk.
        let mut state: HashMap<EntityId, u8> = HashMap::with_capacity(parsed.len());
        for entity in &parsed {
            if state.get(&entity.id).copied().unwrap_or(0) == 2 {
                continue;
            }
            let mut path = Vec::new();
            let mut cursor = Some(entity.id);
            while let Some(current) = cursor {
                match state.get(&current).copied().unwrap_or(0) {
                    1 => {
                        let line = index_by_id
                            .get(&current)
                            .map_or(entity.line, |&position| parsed[position].line);
                        return Err(parse_error(line, "hierarchy contains a cycle"));
                    }
                    2 => break,
                    _ => {
                        state.insert(current, 1);
                        path.push(current);
                        cursor = parsed[index_by_id[&current]].parent;
                    }
                }
            }
            for current in path {
                state.insert(current, 2);
            }
        }

        // Compute depths with memoisation and enforce the hierarchy limit.
        let mut depths: HashMap<EntityId, usize> = HashMap::with_capacity(parsed.len());
        for entity in &parsed {
            if depths.contains_key(&entity.id) {
                continue;
            }
            let mut path = Vec::new();
            let mut cursor = Some(entity.id);
            while let Some(current) = cursor {
                if depths.contains_key(&current) {
                    break;
                }
                path.push(current);
                cursor = parsed[index_by_id[&current]].parent;
            }
            let base_depth = match cursor {
                Some(known) => depths[&known] + 1,
                None => 0,
            };
            for (offset, current) in path.iter().rev().enumerate() {
                depths.insert(*current, base_depth + offset);
            }
        }
        for entity in &parsed {
            let depth = depths[&entity.id];
            if depth > limits.max_hierarchy_depth {
                return Err(parse_error(
                    entity.line,
                    format!(
                        "hierarchy depth {depth} exceeds the limit of {}",
                        limits.max_hierarchy_depth
                    ),
                ));
            }
        }

        let mut entities = BTreeMap::new();
        for entity in parsed {
            entities.insert(
                entity.id,
                Entity {
                    id: entity.id,
                    parent: entity.parent,
                    children: entity.children,
                    components: entity.components,
                },
            );
        }
        Ok(Scene {
            entities,
            next_id,
            events: VecDeque::<SceneEvent>::new(),
            dropped_events: 0,
            limits,
            event_seq: 0,
            next_subscription_id: 1,
            subscriptions: BTreeMap::new(),
        })
    }
}
