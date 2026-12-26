//! Lexer: source text -> `(Token, line)` stream.
//!
//! Split out of `script.rs` in round 106; same code, own module.

use super::*;

// ---------------------------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Token {
    Ident(String),
    Int(u64),
    Str(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Assign,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    AndAnd,
    OrOr,
}

pub(super) struct Lexer {
    chars: Vec<char>,
    pos: usize,
    line: u32,
}

impl Lexer {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        if ch == '\n' {
            self.line += 1;
        }
        Some(ch)
    }

    fn error(&self, message: impl Into<String>) -> CompileError {
        CompileError::new(self.line, message)
    }

    fn lex_string(&mut self) -> Result<String, CompileError> {
        let start_line = self.line;
        self.bump();
        let mut out = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(CompileError::new(start_line, "unterminated string"));
            };
            match ch {
                '"' => return Ok(out),
                '\n' => return Err(CompileError::new(start_line, "unterminated string")),
                '\\' => {
                    let Some(escaped) = self.bump() else {
                        return Err(CompileError::new(start_line, "unterminated escape"));
                    };
                    match escaped {
                        '\\' => out.push('\\'),
                        '"' => out.push('"'),
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        other => {
                            return Err(CompileError::new(
                                start_line,
                                format!("unsupported escape `\\{other}`"),
                            ));
                        }
                    }
                }
                ch if ch.is_control() && ch != '\t' => {
                    return Err(CompileError::new(start_line, "control character in string"));
                }
                ch => out.push(ch),
            }
        }
    }

    fn lex(mut self) -> Result<Vec<(Token, u32)>, CompileError> {
        let mut tokens = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '\n' {
                self.bump();
                continue;
            }
            if ch == ' ' || ch == '\t' || ch == '\r' {
                self.bump();
                continue;
            }
            if ch == '#' {
                while let Some(ch) = self.peek() {
                    if ch == '\n' {
                        break;
                    }
                    self.bump();
                }
                continue;
            }
            let line = self.line;
            let token = match ch {
                '"' => Token::Str(self.lex_string()?),
                '0'..='9' => {
                    let mut digits = String::new();
                    while let Some(ch) = self.peek() {
                        if !ch.is_ascii_digit() {
                            break;
                        }
                        digits.push(ch);
                        self.bump();
                    }
                    if self
                        .peek()
                        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
                    {
                        return Err(self.error("invalid integer literal"));
                    }
                    let value = digits
                        .parse::<u64>()
                        .map_err(|_| self.error("integer literal is out of range"))?;
                    Token::Int(value)
                }
                'A'..='Z' => {
                    return Err(self.error("identifiers must be lowercase"));
                }
                'a'..='z' | '_' => {
                    let mut word = String::new();
                    while let Some(ch) = self.peek() {
                        if !(ch.is_ascii_alphanumeric() || ch == '_') {
                            break;
                        }
                        if ch.is_ascii_uppercase() {
                            return Err(self.error("identifiers must be lowercase"));
                        }
                        word.push(ch);
                        self.bump();
                    }
                    Token::Ident(word)
                }
                '(' => {
                    self.bump();
                    Token::LParen
                }
                ')' => {
                    self.bump();
                    Token::RParen
                }
                '{' => {
                    self.bump();
                    Token::LBrace
                }
                '}' => {
                    self.bump();
                    Token::RBrace
                }
                '[' => {
                    self.bump();
                    Token::LBracket
                }
                ']' => {
                    self.bump();
                    Token::RBracket
                }
                ',' => {
                    self.bump();
                    Token::Comma
                }
                '+' => {
                    self.bump();
                    Token::Plus
                }
                '-' => {
                    self.bump();
                    Token::Minus
                }
                '*' => {
                    self.bump();
                    Token::Star
                }
                '/' => {
                    self.bump();
                    Token::Slash
                }
                '%' => {
                    self.bump();
                    Token::Percent
                }
                '=' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        Token::Eq
                    } else {
                        Token::Assign
                    }
                }
                '!' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        Token::Ne
                    } else {
                        Token::Bang
                    }
                }
                '<' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        Token::Le
                    } else {
                        Token::Lt
                    }
                }
                '>' => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        Token::Ge
                    } else {
                        Token::Gt
                    }
                }
                '&' => {
                    self.bump();
                    if self.peek() == Some('&') {
                        self.bump();
                        Token::AndAnd
                    } else {
                        return Err(self.error("expected `&&`"));
                    }
                }
                '|' => {
                    self.bump();
                    if self.peek() == Some('|') {
                        self.bump();
                        Token::OrOr
                    } else {
                        return Err(self.error("expected `||`"));
                    }
                }
                other => {
                    return Err(self.error(format!("unexpected character `{other}`")));
                }
            };
            tokens.push((token, line));
        }
        Ok(tokens)
    }
}

pub(super) fn lex(source: &str) -> Result<Vec<(Token, u32)>, CompileError> {
    Lexer {
        chars: source.chars().collect(),
        pos: 0,
        line: 1,
    }
    .lex()
}
