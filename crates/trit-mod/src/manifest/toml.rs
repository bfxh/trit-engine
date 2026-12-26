//! Minimal TOML reader used to parse mod manifests.
//!
//! Split out of `manifest.rs` in round 107; same code, own module.

use super::*;

// ---------------------------------------------------------------------------------------------
// Restricted TOML subset parser
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(super) enum Value {
    Str(String),
    Bool(bool),
    Array(Vec<Spanned>),
    Table(Vec<(String, Spanned)>),
}

#[derive(Clone, Debug)]
pub(super) struct Spanned {
    pub(super) value: Value,
    pub(super) line: u32,
}

pub(super) struct Section {
    pub(super) path: Vec<String>,
    pub(super) header_line: u32,
    pub(super) keys: Vec<(String, Spanned)>,
}

pub(super) struct TomlParser {
    pub(super) chars: Vec<char>,
    pub(super) pos: usize,
    pub(super) line: u32,
}

impl TomlParser {
    pub(super) fn new(text: &str) -> Self {
        Self {
            chars: text.chars().collect(),
            pos: 0,
            line: 1,
        }
    }

    pub(super) fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    pub(super) fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    pub(super) fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        if ch == '\n' {
            self.line += 1;
        }
        Some(ch)
    }

    pub(super) fn error(&self, message: impl Into<String>) -> ManifestError {
        ManifestError::at(ManifestErrorCode::Syntax, self.line, message)
    }

    pub(super) fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\r')) {
            self.bump();
        }
    }

    pub(super) fn skip_comment(&mut self) {
        if self.peek() == Some('#') {
            while let Some(ch) = self.peek() {
                if ch == '\n' {
                    break;
                }
                self.bump();
            }
        }
    }

    pub(super) fn skip_ws_comments_newlines(&mut self) {
        loop {
            self.skip_inline_ws();
            match self.peek() {
                Some('\n') => {
                    self.bump();
                }
                Some('#') => self.skip_comment(),
                _ => break,
            }
        }
    }

    pub(super) fn expect_line_end(&mut self) -> Result<(), ManifestError> {
        self.skip_inline_ws();
        self.skip_comment();
        match self.peek() {
            None => Ok(()),
            Some('\n') => {
                self.bump();
                Ok(())
            }
            Some(ch) => Err(self.error(format!("unexpected trailing character `{ch}`"))),
        }
    }

    pub(super) fn parse_document(mut self) -> Result<Vec<Section>, ManifestError> {
        let mut sections: Vec<Section> = Vec::new();
        let mut current = Section {
            path: Vec::new(),
            header_line: 1,
            keys: Vec::new(),
        };
        loop {
            self.skip_ws_comments_newlines();
            match self.peek() {
                None => break,
                Some('[') => {
                    sections.push(current);
                    let line = self.line;
                    self.bump();
                    if self.peek() == Some('[') {
                        return Err(self.error("arrays of tables (`[[...]]`) are not supported"));
                    }
                    let path = self.parse_header_path()?;
                    self.skip_inline_ws();
                    if self.bump() != Some(']') {
                        return Err(self.error("expected `]` to close the table header"));
                    }
                    self.expect_line_end()?;
                    if path.is_empty() {
                        return Err(self.error("empty table header"));
                    }
                    current = Section {
                        path,
                        header_line: line,
                        keys: Vec::new(),
                    };
                }
                Some(_) => {
                    let (key, line) = self.parse_key()?;
                    self.skip_inline_ws();
                    if self.peek() == Some('.') {
                        return Err(self.error("dotted keys are not supported"));
                    }
                    if self.bump() != Some('=') {
                        return Err(self.error(format!("expected `=` after key `{key}`")));
                    }
                    self.skip_inline_ws();
                    let value = self.parse_value()?;
                    self.expect_line_end()?;
                    if current.keys.iter().any(|(existing, _)| existing == &key) {
                        return Err(ManifestError::at(
                            ManifestErrorCode::Duplicate,
                            line,
                            format!("duplicate key `{key}`"),
                        ));
                    }
                    current.keys.push((key, Spanned { value, line }));
                }
            }
        }
        sections.push(current);

        let mut seen: BTreeSet<Vec<String>> = BTreeSet::new();
        for section in &sections {
            if !section.path.is_empty() && !seen.insert(section.path.clone()) {
                return Err(ManifestError::at(
                    ManifestErrorCode::Duplicate,
                    section.header_line,
                    format!("duplicate table [{}]", section.path.join(".")),
                ));
            }
        }
        Ok(sections)
    }

    pub(super) fn parse_header_path(&mut self) -> Result<Vec<String>, ManifestError> {
        let mut path = Vec::new();
        loop {
            self.skip_inline_ws();
            let (segment, _) = self.parse_key()?;
            path.push(segment);
            self.skip_inline_ws();
            if self.peek() == Some('.') {
                self.bump();
                continue;
            }
            break;
        }
        Ok(path)
    }

    pub(super) fn parse_key(&mut self) -> Result<(String, u32), ManifestError> {
        let line = self.line;
        match self.peek() {
            Some('"') => {
                let text = self.parse_basic_string()?;
                if text.is_empty() {
                    return Err(self.error("empty quoted key"));
                }
                Ok((text, line))
            }
            Some(ch) if is_bare_key_char(ch) => {
                let mut text = String::new();
                while let Some(ch) = self.peek() {
                    if !is_bare_key_char(ch) {
                        break;
                    }
                    text.push(ch);
                    self.bump();
                }
                Ok((text, line))
            }
            Some(ch) => Err(self.error(format!(
                "unexpected character `{ch}` where a key was expected"
            ))),
            None => Err(self.error("unexpected end of file where a key was expected")),
        }
    }

    pub(super) fn parse_value(&mut self) -> Result<Value, ManifestError> {
        match self.peek() {
            Some('"') => Ok(Value::Str(self.parse_basic_string()?)),
            Some('[') => self.parse_array(),
            Some('{') => self.parse_inline_table(),
            Some('\'') => Err(self.error("literal strings (`'...'`) are not supported")),
            Some(ch) if ch.is_ascii_alphabetic() => {
                let mut word = String::new();
                while let Some(ch) = self.peek() {
                    if !ch.is_ascii_alphabetic() {
                        break;
                    }
                    word.push(ch);
                    self.bump();
                }
                match word.as_str() {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    _ => Err(self.error(format!("unsupported value `{word}`"))),
                }
            }
            Some(ch) => Err(self.error(format!("unsupported value starting with `{ch}`"))),
            None => Err(self.error("unexpected end of file where a value was expected")),
        }
    }

    pub(super) fn parse_basic_string(&mut self) -> Result<String, ManifestError> {
        let start_line = self.line;
        if self.bump() != Some('"') {
            return Err(self.error("expected `\"`"));
        }
        if self.peek() == Some('"') && self.peek_at(1) == Some('"') {
            return Err(self.error("multi-line strings (`\"\"\"...\"\"\"`) are not supported"));
        }
        let mut out = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(ManifestError::at(
                    ManifestErrorCode::Syntax,
                    start_line,
                    "unterminated string",
                ));
            };
            match ch {
                '"' => return Ok(out),
                '\n' => {
                    return Err(ManifestError::at(
                        ManifestErrorCode::Syntax,
                        start_line,
                        "unterminated string",
                    ));
                }
                '\\' => {
                    let Some(escaped) = self.bump() else {
                        return Err(ManifestError::at(
                            ManifestErrorCode::Syntax,
                            start_line,
                            "unterminated escape sequence",
                        ));
                    };
                    match escaped {
                        '\\' => out.push('\\'),
                        '"' => out.push('"'),
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        other => {
                            return Err(self.error(format!("unsupported escape `\\{other}`")));
                        }
                    }
                }
                ch if ch.is_control() && ch != '\t' => {
                    return Err(self.error("control character in string"));
                }
                ch => out.push(ch),
            }
        }
    }

    pub(super) fn parse_array(&mut self) -> Result<Value, ManifestError> {
        self.bump();
        let mut items = Vec::new();
        loop {
            self.skip_ws_comments_newlines();
            if self.peek() == Some(']') {
                self.bump();
                return Ok(Value::Array(items));
            }
            let line = self.line;
            let value = self.parse_value()?;
            items.push(Spanned { value, line });
            self.skip_ws_comments_newlines();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(']') => {
                    self.bump();
                    return Ok(Value::Array(items));
                }
                Some(ch) => {
                    return Err(self.error(format!("expected `,` or `]` in array, found `{ch}`")));
                }
                None => return Err(self.error("unterminated array")),
            }
        }
    }

    pub(super) fn parse_inline_table(&mut self) -> Result<Value, ManifestError> {
        self.bump();
        let mut entries: Vec<(String, Spanned)> = Vec::new();
        self.skip_inline_ws();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(Value::Table(entries));
        }
        loop {
            self.skip_inline_ws();
            let (key, key_line) = self.parse_key()?;
            self.skip_inline_ws();
            if self.peek() == Some('.') {
                return Err(self.error("dotted keys are not supported"));
            }
            if self.bump() != Some('=') {
                return Err(self.error(format!("expected `=` after key `{key}`")));
            }
            self.skip_inline_ws();
            let line = self.line;
            let value = self.parse_value()?;
            if entries.iter().any(|(existing, _)| existing == &key) {
                return Err(ManifestError::at(
                    ManifestErrorCode::Duplicate,
                    key_line,
                    format!("duplicate key `{key}`"),
                ));
            }
            entries.push((key, Spanned { value, line }));
            self.skip_inline_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                    self.skip_inline_ws();
                    if self.peek() == Some('}') {
                        return Err(self.error("trailing comma in inline table"));
                    }
                }
                Some('}') => {
                    self.bump();
                    return Ok(Value::Table(entries));
                }
                Some('\n') | None => return Err(self.error("unterminated inline table")),
                Some(ch) => {
                    return Err(self.error(format!(
                        "expected `,` or `}}` in inline table, found `{ch}`"
                    )));
                }
            }
        }
    }
}

pub(super) fn is_bare_key_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}
