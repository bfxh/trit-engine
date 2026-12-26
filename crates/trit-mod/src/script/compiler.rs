//! Compiler: statements -> bytecode (`Op`) with the per-hook budgets checked.
//!
//! Split out of `script.rs` in round 106; same code, own module.

use super::*;

// ---------------------------------------------------------------------------------------------
// Compiler
// ---------------------------------------------------------------------------------------------

pub(super) struct FieldSpec {
    name: &'static str,
    vector: bool,
}

pub(super) fn command_spec(kind: EmitKind) -> &'static [FieldSpec] {
    const SPAWN: &[FieldSpec] = &[
        FieldSpec {
            name: "zone",
            vector: false,
        },
        FieldSpec {
            name: "center",
            vector: true,
        },
        FieldSpec {
            name: "half",
            vector: true,
        },
        FieldSpec {
            name: "velocity",
            vector: true,
        },
        FieldSpec {
            name: "mass",
            vector: false,
        },
    ];
    const DESPAWN: &[FieldSpec] = &[
        FieldSpec {
            name: "zone",
            vector: false,
        },
        FieldSpec {
            name: "body",
            vector: false,
        },
    ];
    const TELEPORT: &[FieldSpec] = &[
        FieldSpec {
            name: "zone",
            vector: false,
        },
        FieldSpec {
            name: "body",
            vector: false,
        },
        FieldSpec {
            name: "center",
            vector: true,
        },
    ];
    const SET_VELOCITY: &[FieldSpec] = &[
        FieldSpec {
            name: "zone",
            vector: false,
        },
        FieldSpec {
            name: "body",
            vector: false,
        },
        FieldSpec {
            name: "velocity",
            vector: true,
        },
    ];
    const SIGNAL: &[FieldSpec] = &[FieldSpec {
        name: "text",
        vector: false,
    }];
    const SCENE_SPAWN: &[FieldSpec] = &[
        FieldSpec {
            name: "name",
            vector: false,
        },
        FieldSpec {
            name: "parent",
            vector: false,
        },
        FieldSpec {
            name: "x",
            vector: false,
        },
        FieldSpec {
            name: "y",
            vector: false,
        },
        FieldSpec {
            name: "z",
            vector: false,
        },
    ];
    const SCENE_DESPAWN: &[FieldSpec] = &[FieldSpec {
        name: "entity",
        vector: false,
    }];
    const SCENE_SET_COMPONENT: &[FieldSpec] = &[
        FieldSpec {
            name: "entity",
            vector: false,
        },
        FieldSpec {
            name: "name",
            vector: false,
        },
        FieldSpec {
            name: "value",
            vector: false,
        },
    ];
    const SCENE_SET_COMPONENT_VEC3: &[FieldSpec] = &[
        FieldSpec {
            name: "entity",
            vector: false,
        },
        FieldSpec {
            name: "name",
            vector: false,
        },
        FieldSpec {
            name: "value",
            vector: true,
        },
    ];
    const SCENE_REMOVE_COMPONENT: &[FieldSpec] = &[
        FieldSpec {
            name: "entity",
            vector: false,
        },
        FieldSpec {
            name: "name",
            vector: false,
        },
    ];
    const SCENE_SET_PARENT: &[FieldSpec] = &[
        FieldSpec {
            name: "entity",
            vector: false,
        },
        FieldSpec {
            name: "parent",
            vector: false,
        },
    ];
    const SCENE_SET_TRANSFORM: &[FieldSpec] = &[
        FieldSpec {
            name: "entity",
            vector: false,
        },
        FieldSpec {
            name: "x",
            vector: false,
        },
        FieldSpec {
            name: "y",
            vector: false,
        },
        FieldSpec {
            name: "z",
            vector: false,
        },
    ];
    const SCENE_SET_NAME: &[FieldSpec] = &[
        FieldSpec {
            name: "entity",
            vector: false,
        },
        FieldSpec {
            name: "name",
            vector: false,
        },
    ];
    const SCENE_SET_VISIBLE: &[FieldSpec] = &[
        FieldSpec {
            name: "entity",
            vector: false,
        },
        FieldSpec {
            name: "visible",
            vector: false,
        },
    ];
    match kind {
        EmitKind::World(CommandKind::SpawnBox) => SPAWN,
        EmitKind::World(CommandKind::Despawn) => DESPAWN,
        EmitKind::World(CommandKind::Teleport) => TELEPORT,
        EmitKind::World(CommandKind::SetVelocity) => SET_VELOCITY,
        EmitKind::World(CommandKind::Signal) => SIGNAL,
        EmitKind::Scene(SceneCommandKind::Spawn) => SCENE_SPAWN,
        EmitKind::Scene(SceneCommandKind::Despawn) => SCENE_DESPAWN,
        EmitKind::Scene(SceneCommandKind::SetComponent) => SCENE_SET_COMPONENT,
        EmitKind::Scene(SceneCommandKind::SetComponentVec3) => SCENE_SET_COMPONENT_VEC3,
        EmitKind::Scene(SceneCommandKind::RemoveComponent) => SCENE_REMOVE_COMPONENT,
        EmitKind::Scene(SceneCommandKind::SetParent) => SCENE_SET_PARENT,
        EmitKind::Scene(SceneCommandKind::SetTransform) => SCENE_SET_TRANSFORM,
        EmitKind::Scene(SceneCommandKind::SetName) => SCENE_SET_NAME,
        EmitKind::Scene(SceneCommandKind::SetVisible) => SCENE_SET_VISIBLE,
        EmitKind::Scene(SceneCommandKind::Signal) => SIGNAL,
    }
}

pub(super) fn collect_assignments(
    stmts: &[Stmt],
    budgets: &Budgets,
    names: &mut Vec<String>,
    slots: &mut BTreeMap<String, usize>,
) -> Result<(), CompileError> {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Assign { name, .. } => {
                if name.len() as u64 > u64::from(budgets.max_variable_name_len) {
                    return Err(CompileError::new(
                        stmt.line,
                        format!(
                            "variable name `{name}` is {} bytes, limit is {}",
                            name.len(),
                            budgets.max_variable_name_len
                        ),
                    ));
                }
                if !slots.contains_key(name) {
                    if names.len() as u64 >= u64::from(budgets.max_variables) {
                        return Err(CompileError::new(
                            stmt.line,
                            format!("too many variables (limit {})", budgets.max_variables),
                        ));
                    }
                    let slot = names.len();
                    names.push(name.clone());
                    slots.insert(name.clone(), slot);
                }
            }
            StmtKind::If {
                then_body,
                else_body,
                ..
            } => {
                collect_assignments(then_body, budgets, names, slots)?;
                collect_assignments(else_body, budgets, names, slots)?;
            }
            StmtKind::While { body, .. } => {
                collect_assignments(body, budgets, names, slots)?;
            }
            StmtKind::Emit { .. } => {}
        }
    }
    Ok(())
}

pub(super) struct Compiler<'a> {
    pub(super) budgets: &'a Budgets,
    pub(super) code: Vec<Op>,
    pub(super) slots: &'a BTreeMap<String, usize>,
}

impl Compiler<'_> {
    fn here(&self) -> u32 {
        self.code.len().min(u32::MAX as usize) as u32
    }

    fn emit(&mut self, op: Op) -> usize {
        let index = self.code.len();
        self.code.push(op);
        index
    }

    fn patch_jump(&mut self, index: usize, target: u32) {
        if let Some(slot) = self.code.get_mut(index) {
            match slot {
                Op::Jump(existing) => *existing = target,
                Op::JumpIfFalse(existing) => *existing = target,
                Op::JumpIfTrue(existing) => *existing = target,
                _ => {}
            }
        }
    }

    pub(super) fn compile_stmts(&mut self, stmts: &[Stmt]) -> Result<(), CompileError> {
        for stmt in stmts {
            self.compile_stmt(stmt)?;
        }
        Ok(())
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), CompileError> {
        match &stmt.kind {
            StmtKind::Assign { name, value } => {
                let Some(&slot) = self.slots.get(name) else {
                    return Err(CompileError::new(
                        stmt.line,
                        format!("internal: missing slot for `{name}`"),
                    ));
                };
                self.compile_expr(value, stmt.line)?;
                let slot = u32::try_from(slot)
                    .map_err(|_| CompileError::new(stmt.line, "variable slot overflow"))?;
                self.emit(Op::StoreVar(slot));
                Ok(())
            }
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                self.compile_expr(cond, stmt.line)?;
                let jump_false = self.emit(Op::JumpIfFalse(0));
                self.compile_stmts(then_body)?;
                if else_body.is_empty() {
                    let end = self.here();
                    self.patch_jump(jump_false, end);
                } else {
                    let jump_end = self.emit(Op::Jump(0));
                    let else_start = self.here();
                    self.patch_jump(jump_false, else_start);
                    self.compile_stmts(else_body)?;
                    let end = self.here();
                    self.patch_jump(jump_end, end);
                }
                Ok(())
            }
            StmtKind::While { cond, body } => {
                let loop_start = self.here();
                self.compile_expr(cond, stmt.line)?;
                let jump_false = self.emit(Op::JumpIfFalse(0));
                self.compile_stmts(body)?;
                self.emit(Op::Jump(loop_start));
                let end = self.here();
                self.patch_jump(jump_false, end);
                Ok(())
            }
            StmtKind::Emit { command, args } => {
                let spec = command_spec(*command);
                for arg in args {
                    if args.iter().filter(|other| other.name == arg.name).count() > 1 {
                        return Err(CompileError::new(
                            arg.line,
                            format!("duplicate field `{}` in emit {}", arg.name, command.name()),
                        ));
                    }
                    if !spec.iter().any(|field| field.name == arg.name) {
                        return Err(CompileError::new(
                            arg.line,
                            format!("unknown field `{}` for emit {}", arg.name, command.name()),
                        ));
                    }
                }
                for field in spec {
                    let Some(arg) = args.iter().find(|arg| arg.name == field.name) else {
                        return Err(CompileError::new(
                            stmt.line,
                            format!("emit {} is missing field `{}`", command.name(), field.name),
                        ));
                    };
                    match (&arg.value, field.vector) {
                        (EmitValue::Scalar(expr), false) => {
                            self.compile_expr(expr, arg.line)?;
                        }
                        (EmitValue::Vec3(exprs), true) => {
                            for expr in exprs {
                                self.compile_expr(expr, arg.line)?;
                            }
                        }
                        (EmitValue::Scalar(_), true) => {
                            return Err(CompileError::new(
                                arg.line,
                                format!(
                                    "emit {} field `{}` must be a [x, y, z] vector",
                                    command.name(),
                                    field.name
                                ),
                            ));
                        }
                        (EmitValue::Vec3(_), false) => {
                            return Err(CompileError::new(
                                arg.line,
                                format!(
                                    "emit {} field `{}` must be a scalar expression",
                                    command.name(),
                                    field.name
                                ),
                            ));
                        }
                    }
                }
                self.emit(command.op());
                Ok(())
            }
        }
    }

    fn compile_expr(&mut self, expr: &Expr, line: u32) -> Result<(), CompileError> {
        match expr {
            Expr::Int(value) => {
                self.emit(Op::PushInt(*value));
            }
            Expr::Bool(value) => {
                self.emit(Op::PushBool(*value));
            }
            Expr::Str(text) => {
                if text.len() as u64 > u64::from(self.budgets.max_value_len) {
                    return Err(CompileError::new(
                        line,
                        format!(
                            "string literal is {} bytes, limit is {}",
                            text.len(),
                            self.budgets.max_value_len
                        ),
                    ));
                }
                self.emit(Op::PushStr(text.clone()));
            }
            Expr::Tick => {
                self.emit(Op::LoadTick);
            }
            Expr::Var(name) => {
                let Some(&slot) = self.slots.get(name) else {
                    return Err(CompileError::new(
                        line,
                        format!("variable `{name}` is read but never assigned"),
                    ));
                };
                let slot = u32::try_from(slot)
                    .map_err(|_| CompileError::new(line, "variable slot overflow"))?;
                self.emit(Op::LoadVar(slot));
            }
            Expr::Unary(op, inner) => {
                self.compile_expr(inner, line)?;
                self.emit(match op {
                    UnOp::Not => Op::Not,
                    UnOp::Neg => Op::Neg,
                });
            }
            Expr::Binary(BinOp::And, lhs, rhs) => {
                self.compile_expr(lhs, line)?;
                let jump_false = self.emit(Op::JumpIfFalse(0));
                self.compile_expr(rhs, line)?;
                let jump_end = self.emit(Op::Jump(0));
                let false_at = self.here();
                self.patch_jump(jump_false, false_at);
                self.emit(Op::PushBool(false));
                let end = self.here();
                self.patch_jump(jump_end, end);
            }
            Expr::Binary(BinOp::Or, lhs, rhs) => {
                self.compile_expr(lhs, line)?;
                let jump_true = self.emit(Op::JumpIfTrue(0));
                self.compile_expr(rhs, line)?;
                let jump_end = self.emit(Op::Jump(0));
                let true_at = self.here();
                self.patch_jump(jump_true, true_at);
                self.emit(Op::PushBool(true));
                let end = self.here();
                self.patch_jump(jump_end, end);
            }
            Expr::Binary(op, lhs, rhs) => {
                self.compile_expr(lhs, line)?;
                self.compile_expr(rhs, line)?;
                let Some(opcode) = (match op {
                    BinOp::Add => Some(Op::Add),
                    BinOp::Sub => Some(Op::Sub),
                    BinOp::Mul => Some(Op::Mul),
                    BinOp::Div => Some(Op::Div),
                    BinOp::Rem => Some(Op::Rem),
                    BinOp::Eq => Some(Op::Eq),
                    BinOp::Ne => Some(Op::Ne),
                    BinOp::Lt => Some(Op::Lt),
                    BinOp::Le => Some(Op::Le),
                    BinOp::Gt => Some(Op::Gt),
                    BinOp::Ge => Some(Op::Ge),
                    BinOp::And | BinOp::Or => None,
                }) else {
                    return Err(CompileError::new(
                        line,
                        "internal: logical operator was not lowered",
                    ));
                };
                self.emit(opcode);
            }
        }
        Ok(())
    }
}
