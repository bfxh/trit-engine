//! Deterministic integer/bool scripting language compiled to bytecode.
//!
//! # Language
//!
//! A script defines up to two hooks, `on_load` and `on_tick`; each hook is
//! `fn NAME { statement* }`. Statements are:
//!
//! - `name = expr` — assign a variable (variables are 64-bit signed integers, booleans or
//!   strings, global to the mod and persistent across hooks and ticks);
//! - `if expr { ... } [else { ... }]` — branch (the condition must be a boolean);
//! - `while expr { ... }` — loop (bounded by the per-hook instruction budget);
//! - `emit COMMAND(field = value, ...)` — queue a command (see below).
//!
//! Expressions: decimal integer literals (`0..=9223372036854775807`, with unary `-`),
//! `true`, `false`, basic strings (`"..."` with `\\ \" \n \t \r` escapes), variables, `tick`
//! (the current `trit_kernel::Tick` as an integer; `0` during `on_load`), parentheses, unary
//! `!` and `-`, arithmetic `+ - * / %` (checked; division by zero and overflow trap),
//! comparisons `== != < <= > >=`, and short-circuit `&&` / `||`. Arithmetic and ordered
//! comparisons require integers; `==`/`!=` compare two values of the same type; branches and
//! logic require booleans. The language has no IO, clock, random, network or filesystem access.
//!
//! Emit commands (fields are named, in any order, each exactly once):
//!
//! - `emit spawn_box(zone = INT, center = [x, y, z], half = [x, y, z], velocity = [x, y, z], mass = INT)`
//! - `emit despawn(zone = INT, body = INT)`
//! - `emit teleport(zone = INT, body = INT, center = [x, y, z])`
//! - `emit set_velocity(zone = INT, body = INT, velocity = [x, y, z])`
//! - `emit signal(text = STRING)`
//!
//! `zone`/`body` must be non-negative and fit `u64`, `mass` must fit `u32`, `half` entries
//! must be non-negative; violations trap. A trapped hook call is aborted and its staged
//! commands are dropped; the host disables that mod with a diagnostic.
//!
//! # Scene dialect
//!
//! [`Script::compile_scene`] compiles the same language against a second, non-overlapping
//! set of emit commands that produce [`SceneModCommand`] values instead of [`Command`]
//! values ([`Script::execute_scene`]):
//!
//! - `emit spawn(name = STRING, parent = INT, x = INT, y = INT, z = INT)` — parent `0`
//!   means no parent; the transform is a pure translation `[x, y, z]`;
//! - `emit despawn(entity = INT)` / `emit set_parent(entity = INT, parent = INT)`;
//! - `emit set_component(entity = INT, name = STRING, value = SCALAR)` — an `int`, `bool` or
//!   `string` value is stored as `Int`, `Bool` or `Text`;
//! - `emit set_component_vec3(entity = INT, name = STRING, value = [x, y, z])`;
//! - `emit remove_component(entity = INT, name = STRING)`;
//! - `emit set_transform(entity = INT, x = INT, y = INT, z = INT)`;
//! - `emit set_name(entity = INT, name = STRING)` / `emit set_visible(entity = INT, visible = BOOL)`;
//! - `emit signal(text = STRING)`.
//!
//! Entity arguments are raw identifiers `>= 1`; `parent = 0` detaches / spawns at the root.
//! Every emitted scene command is validated statically by
//! [`crate::scene_bridge::validate_command`] before it is staged; a violation traps with
//! [`RuntimeError::InvalidArgument`]. World and scene emit names are rejected in the other
//! dialect, and calling [`Script::execute`] on a scene script (or [`Script::execute_scene`] on
//! a world script) returns [`RuntimeError::Corrupt`].
//!
//! Budgets: at most `max_instructions_per_hook` bytecode instructions execute per hook call
//! (every opcode counts, including jumps); the operand stack holds at most `max_stack_depth`
//! values; at most `max_variables` variables, `max_variable_name_len`-byte names,
//! `max_value_len`-byte string literals and `max_source_bytes` source bytes are accepted at
//! compile time; at most `max_commands_per_hook` commands may be emitted by one hook call.

use std::collections::BTreeMap;
use std::fmt;

use trit_kernel::Tick;
use trit_scene::{ComponentValue, EntityId, Transform};

use crate::scene_bridge::{validate_command, SceneModCommand};

use self::compiler::*;
use self::lexer::*;
use self::parser::*;

mod compiler;
mod lexer;
mod parser;

/// Resource limits for compiling and running scripts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Budgets {
    /// Maximum `mod.toml` size in bytes.
    pub max_manifest_bytes: usize,
    /// Maximum script source size in bytes.
    pub max_source_bytes: usize,
    /// Maximum bytecode instructions executed per hook call.
    pub max_instructions_per_hook: u32,
    /// Maximum operand stack depth.
    pub max_stack_depth: u32,
    /// Maximum number of variables per script.
    pub max_variables: u32,
    /// Maximum variable name length in bytes.
    pub max_variable_name_len: u32,
    /// Maximum string literal / string value length in bytes.
    pub max_value_len: u32,
    /// Maximum commands emitted by one hook call of one mod.
    pub max_commands_per_hook: u32,
    /// Maximum commands the host queue may hold before refusing more.
    pub max_pending_commands: u32,
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            max_manifest_bytes: 65_536,
            max_source_bytes: 65_536,
            max_instructions_per_hook: 10_000,
            max_stack_depth: 64,
            max_variables: 64,
            max_variable_name_len: 32,
            max_value_len: 256,
            max_commands_per_hook: 256,
            max_pending_commands: 4_096,
        }
    }
}

/// Script lifecycle hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Hook {
    /// Runs once when the mod is loaded.
    Load,
    /// Runs once per host tick.
    Tick,
}

impl Hook {
    /// Keyword name in script source (`on_load` / `on_tick`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Load => "on_load",
            Self::Tick => "on_tick",
        }
    }
}

impl fmt::Display for Hook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A script variable value (and the type of emit arguments before validation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// 64-bit signed integer.
    Int(i64),
    /// Boolean.
    Bool(bool),
    /// UTF-8 string (only literals exist in the language).
    Str(String),
}

impl Value {
    /// Type name used in diagnostics.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Int(_) => "int",
            Self::Bool(_) => "bool",
            Self::Str(_) => "string",
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(value) => write!(f, "{value}"),
            Self::Bool(value) => write!(f, "{value}"),
            Self::Str(value) => write!(f, "{value:?}"),
        }
    }
}

/// Kind of emitted command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandKind {
    /// Spawn a box body.
    SpawnBox,
    /// Remove a body.
    Despawn,
    /// Move a body to a new centre.
    Teleport,
    /// Replace a body's velocity.
    SetVelocity,
    /// Emit a named signal.
    Signal,
}

impl CommandKind {
    /// Emit name used in script source.
    pub fn name(self) -> &'static str {
        match self {
            Self::SpawnBox => "spawn_box",
            Self::Despawn => "despawn",
            Self::Teleport => "teleport",
            Self::SetVelocity => "set_velocity",
            Self::Signal => "signal",
        }
    }

    /// Number of flattened values an emit of this kind leaves on the stack.
    pub fn arg_count(self) -> usize {
        match self {
            Self::SpawnBox => 11,
            Self::Despawn => 2,
            Self::Teleport => 5,
            Self::SetVelocity => 5,
            Self::Signal => 1,
        }
    }
}

impl fmt::Display for CommandKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Kind of scene command emitted by a scene-dialect script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SceneCommandKind {
    /// Spawn an entity with an optional name, parent and translation.
    Spawn,
    /// Despawn an entity and its descendants.
    Despawn,
    /// Store a scalar (`Int`, `Bool` or `Text`) component.
    SetComponent,
    /// Store a `Vec3i` component.
    SetComponentVec3,
    /// Remove a component.
    RemoveComponent,
    /// Reparent an entity (`parent = 0` detaches).
    SetParent,
    /// Replace an entity's translation.
    SetTransform,
    /// Set an entity's name.
    SetName,
    /// Set an entity's visibility.
    SetVisible,
    /// Emit a signal.
    Signal,
}

impl SceneCommandKind {
    /// Emit name used in scene script source.
    pub fn name(self) -> &'static str {
        match self {
            Self::Spawn => "spawn",
            Self::Despawn => "despawn",
            Self::SetComponent => "set_component",
            Self::SetComponentVec3 => "set_component_vec3",
            Self::RemoveComponent => "remove_component",
            Self::SetParent => "set_parent",
            Self::SetTransform => "set_transform",
            Self::SetName => "set_name",
            Self::SetVisible => "set_visible",
            Self::Signal => "signal",
        }
    }

    /// Number of flattened values an emit of this kind leaves on the stack.
    pub fn arg_count(self) -> usize {
        match self {
            Self::Spawn => 5,
            Self::Despawn => 1,
            Self::SetComponent => 3,
            Self::SetComponentVec3 => 5,
            Self::RemoveComponent => 2,
            Self::SetParent => 2,
            Self::SetTransform => 4,
            Self::SetName => 2,
            Self::SetVisible => 2,
            Self::Signal => 1,
        }
    }
}

impl fmt::Display for SceneCommandKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Internal emit-command tag: which dialect an `emit` statement belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EmitKind {
    World(CommandKind),
    Scene(SceneCommandKind),
}

impl EmitKind {
    fn name(self) -> &'static str {
        match self {
            Self::World(kind) => kind.name(),
            Self::Scene(kind) => kind.name(),
        }
    }

    fn op(self) -> Op {
        match self {
            Self::World(kind) => Op::Emit(kind),
            Self::Scene(kind) => Op::EmitScene(kind),
        }
    }
}

/// The command dialect a compiled script produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialect {
    World,
    Scene,
}

/// A world-agnostic command produced by a script. The host only queues these; applying
/// them to a world is the caller's job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Spawn a box body in `zone`.
    SpawnBox {
        /// Target zone id.
        zone: u64,
        /// Box centre in millimetres.
        center_mm: [i64; 3],
        /// Non-negative half extents in millimetres.
        half_mm: [i64; 3],
        /// Initial velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
        /// Mass; `0` means immovable.
        mass: u32,
    },
    /// Remove a body from a zone.
    Despawn {
        /// Target zone id.
        zone: u64,
        /// Body id.
        body: u64,
    },
    /// Teleport a body to a new centre.
    Teleport {
        /// Target zone id.
        zone: u64,
        /// Body id.
        body: u64,
        /// New centre in millimetres.
        center_mm: [i64; 3],
    },
    /// Replace a body's velocity.
    SetVelocity {
        /// Target zone id.
        zone: u64,
        /// Body id.
        body: u64,
        /// New velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
    },
    /// Emit a signal with a text payload.
    EmitSignal(String),
}

/// Bytecode instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Push an integer constant.
    PushInt(i64),
    /// Push a boolean constant.
    PushBool(bool),
    /// Push a string constant.
    PushStr(String),
    /// Push the current tick as an integer (fails on ticks above `i64::MAX`).
    LoadTick,
    /// Push a variable's value; traps when the variable is still uninitialized.
    LoadVar(u32),
    /// Pop a value into a variable slot.
    StoreVar(u32),
    /// Checked integer addition.
    Add,
    /// Checked integer subtraction.
    Sub,
    /// Checked integer multiplication.
    Mul,
    /// Checked integer division; zero divisor traps.
    Div,
    /// Checked integer remainder; zero divisor traps.
    Rem,
    /// Checked integer negation.
    Neg,
    /// Equality on two values of the same type.
    Eq,
    /// Inequality on two values of the same type.
    Ne,
    /// Integer less-than.
    Lt,
    /// Integer less-or-equal.
    Le,
    /// Integer greater-than.
    Gt,
    /// Integer greater-or-equal.
    Ge,
    /// Boolean negation.
    Not,
    /// Unconditional jump to an absolute instruction index.
    Jump(u32),
    /// Pop a boolean; jump when false.
    JumpIfFalse(u32),
    /// Pop a boolean; jump when true.
    JumpIfTrue(u32),
    /// Pop the command's flattened arguments and emit a command.
    Emit(CommandKind),
    /// Pop the scene command's flattened arguments and emit a scene command (scene-dialect
    /// scripts only).
    EmitScene(SceneCommandKind),
}

/// Compile error with a 1-based source line (`0` for whole-file limits).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    /// 1-based source line, or `0` when not tied to a line.
    pub line: u32,
    /// Human-readable detail.
    pub message: String,
}

impl CompileError {
    fn new(line: u32, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for CompileError {}

/// Runtime trap raised while executing a hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeError {
    /// Instruction budget exhausted (`limit` instructions already executed).
    InstructionBudget {
        /// Configured limit.
        limit: u32,
    },
    /// Operand stack would exceed its limit.
    StackOverflow {
        /// Configured limit.
        limit: u32,
    },
    /// Hook emitted more commands than allowed.
    CommandBudget {
        /// Configured limit.
        limit: u32,
    },
    /// Integer division or remainder by zero.
    DivisionByZero,
    /// Checked integer arithmetic overflowed.
    Overflow,
    /// Operand type did not match what the operation requires.
    TypeMismatch {
        /// Operation name.
        op: &'static str,
        /// Required type.
        expected: &'static str,
        /// Actual type.
        found: &'static str,
    },
    /// Variable read before any branch assigned it.
    UninitializedVariable(String),
    /// Emit command argument was out of range or had the wrong type.
    InvalidArgument(String),
    /// `tick` does not fit in a signed 64-bit integer.
    TickOverflow,
    /// Defensive: bytecode underflowed the operand stack.
    StackUnderflow,
    /// Defensive: bytecode or state was internally inconsistent.
    Corrupt(String),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InstructionBudget { limit } => {
                write!(f, "instruction budget exceeded (limit {limit} per hook)")
            }
            Self::StackOverflow { limit } => {
                write!(f, "stack depth exceeded (limit {limit})")
            }
            Self::CommandBudget { limit } => {
                write!(f, "command budget exceeded (limit {limit} per hook)")
            }
            Self::DivisionByZero => f.write_str("division by zero"),
            Self::Overflow => f.write_str("integer overflow"),
            Self::TypeMismatch {
                op,
                expected,
                found,
            } => write!(f, "{op}: expected {expected}, found {found}"),
            Self::UninitializedVariable(name) => {
                write!(f, "variable `{name}` is read before being initialized")
            }
            Self::InvalidArgument(message) => f.write_str(message),
            Self::TickOverflow => f.write_str("tick does not fit in i64"),
            Self::StackUnderflow => f.write_str("operand stack underflow"),
            Self::Corrupt(message) => write!(f, "corrupt script execution: {message}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

/// A compiled script: bytecode for each hook plus the shared variable table.
#[derive(Clone, Debug)]
pub struct Script {
    dialect: Dialect,
    load: Option<Vec<Op>>,
    tick: Option<Vec<Op>>,
    names: Vec<String>,
    slots: BTreeMap<String, usize>,
}

/// Persistent variable state for one script instance.
#[derive(Clone, Debug)]
pub struct ScriptState {
    slots: Vec<Option<Value>>,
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

    fn compile_with(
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

    fn ensure_dialect(&self, expected: Dialect) -> Result<(), RuntimeError> {
        if self.dialect == expected {
            Ok(())
        } else {
            Err(RuntimeError::Corrupt(
                "script was compiled for a different emit dialect".to_owned(),
            ))
        }
    }

    fn run(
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

/// One command emitted by the interpreter before it is routed to its dialect's result type.
enum Emitted {
    World(Command),
    Scene(SceneModCommand),
}

fn pop_command_args(stack: &mut Vec<Value>, count: usize) -> Result<Vec<Value>, RuntimeError> {
    if stack.len() < count {
        return Err(RuntimeError::StackUnderflow);
    }
    let start = stack.len() - count;
    Ok(stack.drain(start..).collect())
}

fn push(stack: &mut Vec<Value>, value: Value, budgets: &Budgets) -> Result<(), RuntimeError> {
    if stack.len() as u64 >= u64::from(budgets.max_stack_depth) {
        return Err(RuntimeError::StackOverflow {
            limit: budgets.max_stack_depth,
        });
    }
    stack.push(value);
    Ok(())
}

fn pop(stack: &mut Vec<Value>) -> Result<Value, RuntimeError> {
    stack.pop().ok_or(RuntimeError::StackUnderflow)
}

fn int_of(value: &Value, op: &'static str) -> Result<i64, RuntimeError> {
    match value {
        Value::Int(number) => Ok(*number),
        other => Err(RuntimeError::TypeMismatch {
            op,
            expected: "int",
            found: other.type_name(),
        }),
    }
}

fn pop_ints(stack: &mut Vec<Value>, op: &'static str) -> Result<(i64, i64), RuntimeError> {
    let rhs = pop(stack)?;
    let lhs = pop(stack)?;
    Ok((int_of(&lhs, op)?, int_of(&rhs, op)?))
}

fn non_negative_u64(value: &Value, command: &str, field: &str) -> Result<u64, RuntimeError> {
    let Value::Int(number) = value else {
        return Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be an int, found {}",
            value.type_name()
        )));
    };
    if *number < 0 {
        return Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be non-negative, found {number}"
        )));
    }
    Ok(*number as u64)
}

fn int_arg(value: &Value, command: &str, field: &str) -> Result<i64, RuntimeError> {
    match value {
        Value::Int(number) => Ok(*number),
        other => Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be an int, found {}",
            other.type_name()
        ))),
    }
}

fn vec3_arg(args: &[Value], command: &str, field: &str) -> Result<[i64; 3], RuntimeError> {
    let Some(slice) = args.first_chunk::<3>() else {
        return Err(RuntimeError::Corrupt(format!(
            "{command}: missing vector arguments for {field}"
        )));
    };
    Ok([
        int_arg(&slice[0], command, field)?,
        int_arg(&slice[1], command, field)?,
        int_arg(&slice[2], command, field)?,
    ])
}

fn build_command(
    kind: CommandKind,
    args: &[Value],
    budgets: &Budgets,
) -> Result<Command, RuntimeError> {
    if args.len() != kind.arg_count() {
        return Err(RuntimeError::Corrupt(format!(
            "{kind}: expected {} arguments, found {}",
            kind.arg_count(),
            args.len()
        )));
    }
    match kind {
        CommandKind::SpawnBox => {
            let Some(rest) = args.get(1..) else {
                return Err(RuntimeError::StackUnderflow);
            };
            let zone = non_negative_u64(&args[0], "spawn_box", "zone")?;
            let center = vec3_arg(rest, "spawn_box", "center")?;
            let half = vec3_arg(&rest[3..], "spawn_box", "half")?;
            if half.iter().any(|extent| *extent < 0) {
                return Err(RuntimeError::InvalidArgument(
                    "spawn_box: half extents must be non-negative".to_owned(),
                ));
            }
            let velocity = vec3_arg(&rest[6..], "spawn_box", "velocity")?;
            let mass_raw = non_negative_u64(&args[10], "spawn_box", "mass")?;
            let mass = u32::try_from(mass_raw).map_err(|_| {
                RuntimeError::InvalidArgument(format!(
                    "spawn_box: mass {mass_raw} does not fit u32"
                ))
            })?;
            Ok(Command::SpawnBox {
                zone,
                center_mm: center,
                half_mm: half,
                velocity_mm_s: velocity,
                mass,
            })
        }
        CommandKind::Despawn => Ok(Command::Despawn {
            zone: non_negative_u64(&args[0], "despawn", "zone")?,
            body: non_negative_u64(&args[1], "despawn", "body")?,
        }),
        CommandKind::Teleport => {
            let zone = non_negative_u64(&args[0], "teleport", "zone")?;
            let body = non_negative_u64(&args[1], "teleport", "body")?;
            let center = vec3_arg(&args[2..], "teleport", "center")?;
            Ok(Command::Teleport {
                zone,
                body,
                center_mm: center,
            })
        }
        CommandKind::SetVelocity => {
            let zone = non_negative_u64(&args[0], "set_velocity", "zone")?;
            let body = non_negative_u64(&args[1], "set_velocity", "body")?;
            let velocity = vec3_arg(&args[2..], "set_velocity", "velocity")?;
            Ok(Command::SetVelocity {
                zone,
                body,
                velocity_mm_s: velocity,
            })
        }
        CommandKind::Signal => match &args[0] {
            Value::Str(text) => {
                if text.len() as u64 > u64::from(budgets.max_value_len) {
                    return Err(RuntimeError::InvalidArgument(format!(
                        "signal: text is {} bytes, limit is {}",
                        text.len(),
                        budgets.max_value_len
                    )));
                }
                Ok(Command::EmitSignal(text.clone()))
            }
            other => Err(RuntimeError::InvalidArgument(format!(
                "signal: text must be a string, found {}",
                other.type_name()
            ))),
        },
    }
}

fn string_arg(value: &Value, command: &str, field: &str) -> Result<String, RuntimeError> {
    match value {
        Value::Str(text) => Ok(text.clone()),
        other => Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be a string, found {}",
            other.type_name()
        ))),
    }
}

fn bool_arg(value: &Value, command: &str, field: &str) -> Result<bool, RuntimeError> {
    match value {
        Value::Bool(flag) => Ok(*flag),
        other => Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be a bool, found {}",
            other.type_name()
        ))),
    }
}

fn entity_arg(value: &Value, command: &str, field: &str) -> Result<EntityId, RuntimeError> {
    let raw = int_arg(value, command, field)?;
    if raw < 1 {
        return Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be an entity id >= 1, found {raw}"
        )));
    }
    u64::try_from(raw)
        .ok()
        .and_then(EntityId::new)
        .ok_or_else(|| {
            RuntimeError::InvalidArgument(format!(
                "{command}: {field} entity id {raw} is out of range"
            ))
        })
}

fn optional_parent_arg(
    value: &Value,
    command: &str,
    field: &str,
) -> Result<Option<EntityId>, RuntimeError> {
    let raw = int_arg(value, command, field)?;
    if raw < 0 {
        return Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be 0 (none) or a positive entity id, found {raw}"
        )));
    }
    if raw == 0 {
        return Ok(None);
    }
    u64::try_from(raw)
        .ok()
        .and_then(EntityId::new)
        .map(Some)
        .ok_or_else(|| {
            RuntimeError::InvalidArgument(format!(
                "{command}: {field} entity id {raw} is out of range"
            ))
        })
}

fn build_scene_command(
    kind: SceneCommandKind,
    args: &[Value],
    budgets: &Budgets,
) -> Result<SceneModCommand, RuntimeError> {
    if args.len() != kind.arg_count() {
        return Err(RuntimeError::Corrupt(format!(
            "{kind}: expected {} arguments, found {}",
            kind.arg_count(),
            args.len()
        )));
    }
    let command = match kind {
        SceneCommandKind::Spawn => {
            let name = string_arg(&args[0], "spawn", "name")?;
            let parent = optional_parent_arg(&args[1], "spawn", "parent")?;
            let x = int_arg(&args[2], "spawn", "x")?;
            let y = int_arg(&args[3], "spawn", "y")?;
            let z = int_arg(&args[4], "spawn", "z")?;
            SceneModCommand::Spawn {
                name: Some(name),
                parent,
                transform: Some(Transform::from_translation([x, y, z])),
                components: BTreeMap::new(),
            }
        }
        SceneCommandKind::Despawn => SceneModCommand::Despawn {
            entity: entity_arg(&args[0], "despawn", "entity")?,
        },
        SceneCommandKind::SetComponent => {
            let entity = entity_arg(&args[0], "set_component", "entity")?;
            let name = string_arg(&args[1], "set_component", "name")?;
            let value = match &args[2] {
                Value::Int(number) => ComponentValue::Int(*number),
                Value::Bool(flag) => ComponentValue::Bool(*flag),
                Value::Str(text) => {
                    if text.len() as u64 > u64::from(budgets.max_value_len) {
                        return Err(RuntimeError::InvalidArgument(format!(
                            "set_component: value is {} bytes, limit is {}",
                            text.len(),
                            budgets.max_value_len
                        )));
                    }
                    ComponentValue::Text(text.clone())
                }
            };
            SceneModCommand::SetComponent {
                entity,
                name,
                value,
            }
        }
        SceneCommandKind::SetComponentVec3 => {
            let entity = entity_arg(&args[0], "set_component_vec3", "entity")?;
            let name = string_arg(&args[1], "set_component_vec3", "name")?;
            let x = int_arg(&args[2], "set_component_vec3", "x")?;
            let y = int_arg(&args[3], "set_component_vec3", "y")?;
            let z = int_arg(&args[4], "set_component_vec3", "z")?;
            SceneModCommand::SetComponent {
                entity,
                name,
                value: ComponentValue::Vec3i([x, y, z]),
            }
        }
        SceneCommandKind::RemoveComponent => SceneModCommand::RemoveComponent {
            entity: entity_arg(&args[0], "remove_component", "entity")?,
            name: string_arg(&args[1], "remove_component", "name")?,
        },
        SceneCommandKind::SetParent => SceneModCommand::SetParent {
            entity: entity_arg(&args[0], "set_parent", "entity")?,
            parent: optional_parent_arg(&args[1], "set_parent", "parent")?,
        },
        SceneCommandKind::SetTransform => {
            let entity = entity_arg(&args[0], "set_transform", "entity")?;
            let x = int_arg(&args[1], "set_transform", "x")?;
            let y = int_arg(&args[2], "set_transform", "y")?;
            let z = int_arg(&args[3], "set_transform", "z")?;
            SceneModCommand::SetTransform {
                entity,
                transform: Transform::from_translation([x, y, z]),
            }
        }
        SceneCommandKind::SetName => SceneModCommand::SetName {
            entity: entity_arg(&args[0], "set_name", "entity")?,
            name: string_arg(&args[1], "set_name", "name")?,
        },
        SceneCommandKind::SetVisible => SceneModCommand::SetVisible {
            entity: entity_arg(&args[0], "set_visible", "entity")?,
            visible: bool_arg(&args[1], "set_visible", "visible")?,
        },
        SceneCommandKind::Signal => {
            SceneModCommand::Signal(string_arg(&args[0], "signal", "text")?)
        }
    };
    validate_command(&command, None)
        .map_err(|error| RuntimeError::InvalidArgument(format!("{}: {error}", kind.name())))?;
    Ok(command)
}

#[cfg(test)]
mod tests;
