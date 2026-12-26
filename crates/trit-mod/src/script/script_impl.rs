//! `Script`, `ScriptState` and the main `Script` impl block.
//!
//! Split out of `script.rs` in round 107; same code, own module.

use super::*;

/// A compiled script: bytecode for each hook plus the shared variable table.
#[derive(Clone, Debug)]
pub struct Script {
    pub(super) dialect: Dialect,
    pub(super) load: Option<Vec<Op>>,
    pub(super) tick: Option<Vec<Op>>,
    pub(super) names: Vec<String>,
    pub(super) slots: BTreeMap<String, usize>,
}

/// Persistent variable state for one script instance.
#[derive(Clone, Debug)]
pub struct ScriptState {
    pub(super) slots: Vec<Option<Value>>,
}

impl Script {
    /// Compile script source under the given compile-time budgets.
    ///
    /// Syntax: see the module documentation. Both hooks are optional; a hook may be defined
    /// at most once. Variables are created by assignment and may be read from either hook;
    /// reading a variable that no assignment mentions is a compile error. Exceeding
    /// `max_source_bytes`, `max_variables`, `max_variable_name_len` or `max_value_len` is
    /// also reported as a [`CompileError`]; [`crate::host::ModHost`] disables that mod with a
    /// diagnostic instead of failing the whole load.
    pub fn compile(source: &str, budgets: &Budgets) -> Result<Self, CompileError> {
        Self::compile_with(source, budgets, Dialect::World)
    }

    /// Compile script source against the scene emit dialect, producing [`SceneModCommand`]
    /// values through [`Script::execute_scene`].
    ///
    /// The syntax, budgets, variable table and error reporting are identical to
    /// [`Script::compile`]; only the accepted `emit` command names and the produced command
    /// type differ (see the module documentation).
    pub fn compile_scene(source: &str, budgets: &Budgets) -> Result<Self, CompileError> {
        Self::compile_with(source, budgets, Dialect::Scene)
    }

    pub(super) fn compile_with(
        source: &str,
        budgets: &Budgets,
        dialect: Dialect,
    ) -> Result<Self, CompileError> {
        if source.len() > budgets.max_source_bytes {
            return Err(CompileError::new(
                0,
                format!(
                    "source is {} bytes, limit is {}",
                    source.len(),
                    budgets.max_source_bytes
                ),
            ));
        }
        let tokens = lex(source)?;
        let mut parser = Parser::new(tokens, dialect);
        let hooks = parser.parse_program()?;

        let mut names = Vec::new();
        let mut slots = BTreeMap::new();
        for hook in &hooks {
            collect_assignments(&hook.body, budgets, &mut names, &mut slots)?;
        }

        let mut load = None;
        let mut tick = None;
        for hook in &hooks {
            let mut compiler = Compiler {
                budgets,
                code: Vec::new(),
                slots: &slots,
            };
            compiler.compile_stmts(&hook.body)?;
            match hook.hook {
                Hook::Load => load = Some(compiler.code),
                Hook::Tick => tick = Some(compiler.code),
            }
        }
        Ok(Self {
            dialect,
            load,
            tick,
            names,
            slots,
        })
    }

    /// A script with no hooks and no variables (used as the inert body of a disabled mod).
    pub(crate) fn empty() -> Self {
        Self {
            dialect: Dialect::World,
            load: None,
            tick: None,
            names: Vec::new(),
            slots: BTreeMap::new(),
        }
    }

    /// Whether the script defines `hook`.
    pub fn has_hook(&self, hook: Hook) -> bool {
        self.code(hook).is_some()
    }

    /// Bytecode of `hook`, if defined.
    pub fn code(&self, hook: Hook) -> Option<&[Op]> {
        match hook {
            Hook::Load => self.load.as_deref(),
            Hook::Tick => self.tick.as_deref(),
        }
    }

    /// Variable names in slot order.
    pub fn variable_names(&self) -> &[String] {
        &self.names
    }

    /// Fresh, all-uninitialized variable state for this script.
    pub fn new_state(&self) -> ScriptState {
        ScriptState {
            slots: vec![None; self.names.len()],
        }
    }

    /// Current value of `name`, or `None` when unknown or still uninitialized.
    pub fn variable<'a>(&self, state: &'a ScriptState, name: &str) -> Option<&'a Value> {
        let &slot = self.slots.get(name)?;
        state.slots.get(slot).and_then(Option::as_ref)
    }

    /// Execute `hook` against `state`, returning the commands it emitted.
    ///
    /// A missing hook returns no commands. Any trap aborts the call and returns `Err`;
    /// commands emitted earlier in the same call are not returned. Variable writes made
    /// before the trap stay in `state`, but the host disables a mod on its first trap.
    /// Calling this on a script compiled with [`Script::compile_scene`] returns
    /// [`RuntimeError::Corrupt`].
    pub fn execute(
        &self,
        hook: Hook,
        state: &mut ScriptState,
        tick: Tick,
        budgets: &Budgets,
    ) -> Result<Vec<Command>, RuntimeError> {
        self.ensure_dialect(Dialect::World)?;
        let emitted = self.run(hook, state, tick, budgets)?;
        let mut commands = Vec::with_capacity(emitted.len());
        for item in emitted {
            match item {
                Emitted::World(command) => commands.push(command),
                Emitted::Scene(_) => {
                    return Err(RuntimeError::Corrupt(
                        "scene command emitted by a world script".to_owned(),
                    ));
                }
            }
        }
        Ok(commands)
    }

    /// Execute `hook` against `state`, returning the scene commands it emitted.
    ///
    /// Identical execution, budgets, traps and variable persistence to
    /// [`Script::execute`], but for scripts compiled with [`Script::compile_scene`].
    /// Calling this on a world script returns [`RuntimeError::Corrupt`].
    pub fn execute_scene(
        &self,
        hook: Hook,
        state: &mut ScriptState,
        tick: Tick,
        budgets: &Budgets,
    ) -> Result<Vec<SceneModCommand>, RuntimeError> {
        self.ensure_dialect(Dialect::Scene)?;
        let emitted = self.run(hook, state, tick, budgets)?;
        let mut commands = Vec::with_capacity(emitted.len());
        for item in emitted {
            match item {
                Emitted::Scene(command) => commands.push(command),
                Emitted::World(_) => {
                    return Err(RuntimeError::Corrupt(
                        "world command emitted by a scene script".to_owned(),
                    ));
                }
            }
        }
        Ok(commands)
    }

    pub(super) fn ensure_dialect(&self, expected: Dialect) -> Result<(), RuntimeError> {
        if self.dialect == expected {
            Ok(())
        } else {
            Err(RuntimeError::Corrupt(
                "script was compiled for a different emit dialect".to_owned(),
            ))
        }
    }

    pub(super) fn run(
        &self,
        hook: Hook,
        state: &mut ScriptState,
        tick: Tick,
        budgets: &Budgets,
    ) -> Result<Vec<Emitted>, RuntimeError> {
        let Some(code) = self.code(hook) else {
            return Ok(Vec::new());
        };
        if state.slots.len() != self.names.len() {
            return Err(RuntimeError::Corrupt(
                "script state does not belong to this script".to_owned(),
            ));
        }
        let mut stack: Vec<Value> = Vec::new();
        let mut commands: Vec<Emitted> = Vec::new();
        let mut pc: usize = 0;
        let mut executed: u32 = 0;
        while pc < code.len() {
            if executed >= budgets.max_instructions_per_hook {
                return Err(RuntimeError::InstructionBudget {
                    limit: budgets.max_instructions_per_hook,
                });
            }
            executed += 1;
            let Some(op) = code.get(pc) else {
                return Err(RuntimeError::Corrupt(
                    "program counter out of range".to_owned(),
                ));
            };
            pc += 1;
            match op {
                Op::PushInt(value) => push(&mut stack, Value::Int(*value), budgets)?,
                Op::PushBool(value) => push(&mut stack, Value::Bool(*value), budgets)?,
                Op::PushStr(value) => {
                    push(&mut stack, Value::Str(value.clone()), budgets)?;
                }
                Op::LoadTick => {
                    let value = i64::try_from(tick.0).map_err(|_| RuntimeError::TickOverflow)?;
                    push(&mut stack, Value::Int(value), budgets)?;
                }
                Op::LoadVar(slot) => {
                    let index = *slot as usize;
                    let value = match state.slots.get(index) {
                        Some(Some(value)) => value.clone(),
                        Some(None) => {
                            let name = self
                                .names
                                .get(index)
                                .cloned()
                                .unwrap_or_else(|| format!("#{index}"));
                            return Err(RuntimeError::UninitializedVariable(name));
                        }
                        None => {
                            return Err(RuntimeError::Corrupt(
                                "variable slot out of range".to_owned(),
                            ));
                        }
                    };
                    push(&mut stack, value, budgets)?;
                }
                Op::StoreVar(slot) => {
                    let value = pop(&mut stack)?;
                    let index = *slot as usize;
                    let Some(target) = state.slots.get_mut(index) else {
                        return Err(RuntimeError::Corrupt(
                            "variable slot out of range".to_owned(),
                        ));
                    };
                    *target = Some(value);
                }
                Op::Add => {
                    let (a, b) = pop_ints(&mut stack, "add")?;
                    let value = a.checked_add(b).ok_or(RuntimeError::Overflow)?;
                    push(&mut stack, Value::Int(value), budgets)?;
                }
                Op::Sub => {
                    let (a, b) = pop_ints(&mut stack, "sub")?;
                    let value = a.checked_sub(b).ok_or(RuntimeError::Overflow)?;
                    push(&mut stack, Value::Int(value), budgets)?;
                }
                Op::Mul => {
                    let (a, b) = pop_ints(&mut stack, "mul")?;
                    let value = a.checked_mul(b).ok_or(RuntimeError::Overflow)?;
                    push(&mut stack, Value::Int(value), budgets)?;
                }
                Op::Div => {
                    let (a, b) = pop_ints(&mut stack, "div")?;
                    if b == 0 {
                        return Err(RuntimeError::DivisionByZero);
                    }
                    let value = a.checked_div(b).ok_or(RuntimeError::Overflow)?;
                    push(&mut stack, Value::Int(value), budgets)?;
                }
                Op::Rem => {
                    let (a, b) = pop_ints(&mut stack, "rem")?;
                    if b == 0 {
                        return Err(RuntimeError::DivisionByZero);
                    }
                    let value = a.checked_rem(b).ok_or(RuntimeError::Overflow)?;
                    push(&mut stack, Value::Int(value), budgets)?;
                }
                Op::Neg => {
                    let value = pop(&mut stack)?;
                    let a = int_of(&value, "neg")?;
                    let value = a.checked_neg().ok_or(RuntimeError::Overflow)?;
                    push(&mut stack, Value::Int(value), budgets)?;
                }
                Op::Eq | Op::Ne => {
                    let rhs = pop(&mut stack)?;
                    let lhs = pop(&mut stack)?;
                    let equal = match (&lhs, &rhs) {
                        (Value::Int(a), Value::Int(b)) => a == b,
                        (Value::Bool(a), Value::Bool(b)) => a == b,
                        (Value::Str(a), Value::Str(b)) => a == b,
                        _ => {
                            return Err(RuntimeError::TypeMismatch {
                                op: "eq",
                                expected: lhs.type_name(),
                                found: rhs.type_name(),
                            });
                        }
                    };
                    let result = if matches!(op, Op::Eq) { equal } else { !equal };
                    push(&mut stack, Value::Bool(result), budgets)?;
                }
                Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                    let (a, b) = pop_ints(&mut stack, "compare")?;
                    let result = match op {
                        Op::Lt => a < b,
                        Op::Le => a <= b,
                        Op::Gt => a > b,
                        _ => a >= b,
                    };
                    push(&mut stack, Value::Bool(result), budgets)?;
                }
                Op::Not => {
                    let value = pop(&mut stack)?;
                    let Value::Bool(flag) = value else {
                        return Err(RuntimeError::TypeMismatch {
                            op: "not",
                            expected: "bool",
                            found: value.type_name(),
                        });
                    };
                    push(&mut stack, Value::Bool(!flag), budgets)?;
                }
                Op::Jump(target) => pc = *target as usize,
                Op::JumpIfFalse(target) => {
                    let value = pop(&mut stack)?;
                    let Value::Bool(flag) = value else {
                        return Err(RuntimeError::TypeMismatch {
                            op: "branch",
                            expected: "bool",
                            found: value.type_name(),
                        });
                    };
                    if !flag {
                        pc = *target as usize;
                    }
                }
                Op::JumpIfTrue(target) => {
                    let value = pop(&mut stack)?;
                    let Value::Bool(flag) = value else {
                        return Err(RuntimeError::TypeMismatch {
                            op: "branch",
                            expected: "bool",
                            found: value.type_name(),
                        });
                    };
                    if flag {
                        pc = *target as usize;
                    }
                }
                Op::Emit(kind) => {
                    let args = pop_command_args(&mut stack, kind.arg_count())?;
                    let command = build_command(*kind, &args, budgets)?;
                    if commands.len() as u64 >= u64::from(budgets.max_commands_per_hook) {
                        return Err(RuntimeError::CommandBudget {
                            limit: budgets.max_commands_per_hook,
                        });
                    }
                    commands.push(Emitted::World(command));
                }
                Op::EmitScene(kind) => {
                    let args = pop_command_args(&mut stack, kind.arg_count())?;
                    let command = build_scene_command(*kind, &args, budgets)?;
                    if commands.len() as u64 >= u64::from(budgets.max_commands_per_hook) {
                        return Err(RuntimeError::CommandBudget {
                            limit: budgets.max_commands_per_hook,
                        });
                    }
                    commands.push(Emitted::Scene(command));
                }
            }
        }
        Ok(commands)
    }
}
