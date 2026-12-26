//! Parser: token stream -> statements / expressions (`Stmt`, `Expr`, `Expr` ops).
//!
//! Split out of `script.rs` in round 106; same code, own module.

use super::*;

// ---------------------------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub(super) enum UnOp {
    Not,
    Neg,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Debug)]
pub(super) enum Expr {
    Int(i64),
    Bool(bool),
    Str(String),
    Tick,
    Var(String),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
}

#[derive(Debug)]
pub(super) enum EmitValue {
    Scalar(Expr),
    Vec3([Expr; 3]),
}

#[derive(Debug)]
pub(super) struct EmitArg {
    pub(super) name: String,
    pub(super) value: EmitValue,
    pub(super) line: u32,
}

#[derive(Debug)]
pub(super) enum StmtKind {
    Assign {
        name: String,
        value: Expr,
    },
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    Emit {
        command: EmitKind,
        args: Vec<EmitArg>,
    },
}

#[derive(Debug)]
pub(super) struct Stmt {
    pub(super) kind: StmtKind,
    pub(super) line: u32,
}

#[derive(Debug)]
pub(super) struct HookDef {
    pub(super) hook: Hook,
    pub(super) body: Vec<Stmt>,
}

pub(super) struct Parser {
    tokens: Vec<(Token, u32)>,
    pos: usize,
    dialect: Dialect,
}

impl Parser {
    pub(super) fn new(tokens: Vec<(Token, u32)>, dialect: Dialect) -> Self {
        Self {
            tokens,
            pos: 0,
            dialect,
        }
    }

    fn peek(&self) -> Option<&(Token, u32)> {
        self.tokens.get(self.pos)
    }

    fn line(&self) -> u32 {
        self.tokens
            .get(self.pos)
            .or_else(|| self.tokens.last())
            .map(|(_, line)| *line)
            .unwrap_or(1)
    }

    fn bump(&mut self) -> Option<(Token, u32)> {
        let token = self.tokens.get(self.pos).cloned()?;
        self.pos += 1;
        Some(token)
    }

    fn error(&self, message: impl Into<String>) -> CompileError {
        CompileError::new(self.line(), message)
    }

    fn error_at(&self, line: u32, message: impl Into<String>) -> CompileError {
        CompileError::new(line, message)
    }

    fn peek_ident(&self) -> Option<&str> {
        match self.peek() {
            Some((Token::Ident(word), _)) => Some(word.as_str()),
            _ => None,
        }
    }

    fn expect_symbol(
        &mut self,
        want: &Token,
        text: &str,
        context: &str,
    ) -> Result<(), CompileError> {
        match self.peek() {
            Some((token, _)) if token == want => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(self.error(format!("expected `{text}` {context}"))),
        }
    }

    pub(super) fn parse_program(&mut self) -> Result<Vec<HookDef>, CompileError> {
        let mut hooks = Vec::new();
        while let Some((_, line)) = self.peek().cloned() {
            match self.peek_ident() {
                Some("fn") => {
                    self.bump();
                }
                _ => return Err(self.error_at(line, "expected `fn on_load` or `fn on_tick`")),
            }
            let (name, name_line) = match self.bump() {
                Some((Token::Ident(word), line)) => (word, line),
                _ => return Err(self.error("expected hook name after `fn`")),
            };
            let hook = match name.as_str() {
                "on_load" => Hook::Load,
                "on_tick" => Hook::Tick,
                other => {
                    return Err(self.error_at(
                        name_line,
                        format!("unknown hook `{other}` (expected `on_load` or `on_tick`)"),
                    ));
                }
            };
            if hooks.iter().any(|def: &HookDef| def.hook == hook) {
                return Err(self.error_at(name_line, format!("duplicate hook `{}`", hook.name())));
            }
            let body = self.parse_block(&format!("after `fn {name}`"))?;
            hooks.push(HookDef { hook, body });
        }
        Ok(hooks)
    }

    fn parse_block(&mut self, context: &str) -> Result<Vec<Stmt>, CompileError> {
        self.expect_symbol(&Token::LBrace, "{", context)?;
        let mut body = Vec::new();
        loop {
            match self.peek() {
                Some((Token::RBrace, _)) => {
                    self.pos += 1;
                    return Ok(body);
                }
                None => return Err(self.error("unterminated block: expected `}`")),
                _ => body.push(self.parse_stmt()?),
            }
        }
    }

    fn parse_stmt(&mut self) -> Result<Stmt, CompileError> {
        let line = self.line();
        let Some(word) = self.peek_ident().map(str::to_owned) else {
            return Err(self.error("expected a statement"));
        };
        match word.as_str() {
            "if" => {
                self.bump();
                let cond = self.parse_expr()?;
                let then_body = self.parse_block("after `if` condition")?;
                let else_body = if self.peek_ident() == Some("else") {
                    self.bump();
                    self.parse_block("after `else`")?
                } else {
                    Vec::new()
                };
                Ok(Stmt {
                    kind: StmtKind::If {
                        cond,
                        then_body,
                        else_body,
                    },
                    line,
                })
            }
            "while" => {
                self.bump();
                let cond = self.parse_expr()?;
                let body = self.parse_block("after `while` condition")?;
                Ok(Stmt {
                    kind: StmtKind::While { cond, body },
                    line,
                })
            }
            "emit" => {
                self.bump();
                let (command_name, command_line) = match self.bump() {
                    Some((Token::Ident(name), line)) => (name, line),
                    _ => return Err(self.error("expected a command name after `emit`")),
                };
                let command = match self.dialect {
                    Dialect::World => match command_name.as_str() {
                        "spawn_box" => EmitKind::World(CommandKind::SpawnBox),
                        "despawn" => EmitKind::World(CommandKind::Despawn),
                        "teleport" => EmitKind::World(CommandKind::Teleport),
                        "set_velocity" => EmitKind::World(CommandKind::SetVelocity),
                        "signal" => EmitKind::World(CommandKind::Signal),
                        other => {
                            return Err(self.error_at(
                                command_line,
                                format!("unknown emit command `{other}`"),
                            ));
                        }
                    },
                    Dialect::Scene => match command_name.as_str() {
                        "spawn" => EmitKind::Scene(SceneCommandKind::Spawn),
                        "despawn" => EmitKind::Scene(SceneCommandKind::Despawn),
                        "set_component" => EmitKind::Scene(SceneCommandKind::SetComponent),
                        "set_component_vec3" => EmitKind::Scene(SceneCommandKind::SetComponentVec3),
                        "remove_component" => EmitKind::Scene(SceneCommandKind::RemoveComponent),
                        "set_parent" => EmitKind::Scene(SceneCommandKind::SetParent),
                        "set_transform" => EmitKind::Scene(SceneCommandKind::SetTransform),
                        "set_name" => EmitKind::Scene(SceneCommandKind::SetName),
                        "set_visible" => EmitKind::Scene(SceneCommandKind::SetVisible),
                        "signal" => EmitKind::Scene(SceneCommandKind::Signal),
                        other => {
                            return Err(self.error_at(
                                command_line,
                                format!("unknown emit command `{other}`"),
                            ));
                        }
                    },
                };
                self.expect_symbol(&Token::LParen, "(", "after emit command name")?;
                let mut args = Vec::new();
                if matches!(self.peek(), Some((Token::RParen, _))) {
                    self.pos += 1;
                } else {
                    loop {
                        let (name, arg_line) = match self.bump() {
                            Some((Token::Ident(name), line)) => (name, line),
                            _ => return Err(self.error("expected an argument name")),
                        };
                        self.expect_symbol(&Token::Assign, "=", "after argument name")?;
                        let value = if matches!(self.peek(), Some((Token::LBracket, _))) {
                            self.bump();
                            let x = self.parse_expr()?;
                            self.expect_symbol(&Token::Comma, ",", "in vector literal")?;
                            let y = self.parse_expr()?;
                            self.expect_symbol(&Token::Comma, ",", "in vector literal")?;
                            let z = self.parse_expr()?;
                            self.expect_symbol(&Token::RBracket, "]", "at end of vector literal")?;
                            EmitValue::Vec3([x, y, z])
                        } else {
                            EmitValue::Scalar(self.parse_expr()?)
                        };
                        args.push(EmitArg {
                            name,
                            value,
                            line: arg_line,
                        });
                        match self.peek() {
                            Some((Token::Comma, _)) => {
                                self.pos += 1;
                            }
                            Some((Token::RParen, _)) => {
                                self.pos += 1;
                                break;
                            }
                            _ => return Err(self.error("expected `,` or `)` in emit arguments")),
                        }
                    }
                }
                Ok(Stmt {
                    kind: StmtKind::Emit { command, args },
                    line,
                })
            }
            "fn" => Err(self.error_at(line, "nested `fn` is not allowed")),
            "else" => Err(self.error_at(line, "`else` without a matching `if`")),
            "true" | "false" | "tick" => {
                Err(self.error_at(line, format!("cannot assign to `{word}`")))
            }
            _ => {
                self.bump();
                if !matches!(self.peek(), Some((Token::Assign, _))) {
                    return Err(self.error(format!(
                        "expected `=` after `{word}` (only assignments, `if`, `while` and `emit` are statements)"
                    )));
                }
                self.pos += 1;
                let value = self.parse_expr()?;
                Ok(Stmt {
                    kind: StmtKind::Assign { name: word, value },
                    line,
                })
            }
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, CompileError> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_and()?;
        while matches!(self.peek(), Some((Token::OrOr, _))) {
            self.pos += 1;
            let rhs = self.parse_and()?;
            lhs = Expr::Binary(BinOp::Or, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_comparison()?;
        while matches!(self.peek(), Some((Token::AndAnd, _))) {
            self.pos += 1;
            let rhs = self.parse_comparison()?;
            lhs = Expr::Binary(BinOp::And, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_comparison(&mut self) -> Result<Expr, CompileError> {
        let lhs = self.parse_additive()?;
        let op = match self.peek() {
            Some((Token::Eq, _)) => Some(BinOp::Eq),
            Some((Token::Ne, _)) => Some(BinOp::Ne),
            Some((Token::Lt, _)) => Some(BinOp::Lt),
            Some((Token::Le, _)) => Some(BinOp::Le),
            Some((Token::Gt, _)) => Some(BinOp::Gt),
            Some((Token::Ge, _)) => Some(BinOp::Ge),
            _ => None,
        };
        let Some(op) = op else {
            return Ok(lhs);
        };
        self.pos += 1;
        let rhs = self.parse_additive()?;
        Ok(Expr::Binary(op, Box::new(lhs), Box::new(rhs)))
    }

    fn parse_additive(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Some((Token::Plus, _)) => BinOp::Add,
                Some((Token::Minus, _)) => BinOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_multiplicative()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, CompileError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some((Token::Star, _)) => BinOp::Mul,
                Some((Token::Slash, _)) => BinOp::Div,
                Some((Token::Percent, _)) => BinOp::Rem,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_unary()?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, CompileError> {
        match self.peek() {
            Some((Token::Bang, _)) => {
                self.pos += 1;
                let inner = self.parse_unary()?;
                Ok(Expr::Unary(UnOp::Not, Box::new(inner)))
            }
            Some((Token::Minus, _)) => {
                self.pos += 1;
                if let Some((Token::Int(raw), line)) = self.peek().cloned() {
                    self.pos += 1;
                    let value = if raw <= i64::MAX as u64 {
                        -(raw as i64)
                    } else if raw == (i64::MAX as u64) + 1 {
                        i64::MIN
                    } else {
                        return Err(self.error_at(line, "integer literal is out of range for i64"));
                    };
                    return Ok(Expr::Int(value));
                }
                let inner = self.parse_unary()?;
                Ok(Expr::Unary(UnOp::Neg, Box::new(inner)))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, CompileError> {
        let Some((token, line)) = self.bump() else {
            return Err(self.error("expected an expression"));
        };
        match token {
            Token::Int(raw) => {
                if raw > i64::MAX as u64 {
                    return Err(self.error_at(line, "integer literal is out of range for i64"));
                }
                Ok(Expr::Int(raw as i64))
            }
            Token::Str(text) => Ok(Expr::Str(text)),
            Token::Ident(word) => match word.as_str() {
                "true" => Ok(Expr::Bool(true)),
                "false" => Ok(Expr::Bool(false)),
                "tick" => Ok(Expr::Tick),
                "if" | "else" | "while" | "emit" | "fn" => {
                    Err(self.error_at(line, format!("unexpected keyword `{word}` in expression")))
                }
                _ => Ok(Expr::Var(word)),
            },
            Token::LParen => {
                let inner = self.parse_expr()?;
                self.expect_symbol(&Token::RParen, ")", "to close `(`")?;
                Ok(inner)
            }
            _ => Err(self.error_at(line, "expected an expression")),
        }
    }
}
