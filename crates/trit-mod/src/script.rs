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

// ---------------------------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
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

struct Lexer {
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

fn lex(source: &str) -> Result<Vec<(Token, u32)>, CompileError> {
    Lexer {
        chars: source.chars().collect(),
        pos: 0,
        line: 1,
    }
    .lex()
}

// ---------------------------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum UnOp {
    Not,
    Neg,
}

#[derive(Clone, Copy, Debug)]
enum BinOp {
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
enum Expr {
    Int(i64),
    Bool(bool),
    Str(String),
    Tick,
    Var(String),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
}

#[derive(Debug)]
enum EmitValue {
    Scalar(Expr),
    Vec3([Expr; 3]),
}

#[derive(Debug)]
struct EmitArg {
    name: String,
    value: EmitValue,
    line: u32,
}

#[derive(Debug)]
enum StmtKind {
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
struct Stmt {
    kind: StmtKind,
    line: u32,
}

#[derive(Debug)]
struct HookDef {
    hook: Hook,
    body: Vec<Stmt>,
}

struct Parser {
    tokens: Vec<(Token, u32)>,
    pos: usize,
    dialect: Dialect,
}

impl Parser {
    fn new(tokens: Vec<(Token, u32)>, dialect: Dialect) -> Self {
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

    fn parse_program(&mut self) -> Result<Vec<HookDef>, CompileError> {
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

// ---------------------------------------------------------------------------------------------
// Compiler
// ---------------------------------------------------------------------------------------------

struct FieldSpec {
    name: &'static str,
    vector: bool,
}

fn command_spec(kind: EmitKind) -> &'static [FieldSpec] {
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

fn collect_assignments(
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

struct Compiler<'a> {
    budgets: &'a Budgets,
    code: Vec<Op>,
    slots: &'a BTreeMap<String, usize>,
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

    fn compile_stmts(&mut self, stmts: &[Stmt]) -> Result<(), CompileError> {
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

#[cfg(test)]
mod tests {
    use super::*;

    const TICK_0: Tick = Tick(0);

    fn budgets() -> Budgets {
        Budgets::default()
    }

    fn run(
        source: &str,
        hook: Hook,
        tick: Tick,
    ) -> Result<(Vec<Command>, Script, ScriptState), RuntimeError> {
        let script = Script::compile(source, &budgets()).expect("compile");
        let mut state = script.new_state();
        let commands = script.execute(hook, &mut state, tick, &budgets())?;
        Ok((commands, script, state))
    }

    #[test]
    fn arithmetic_and_if_else_and_signal() {
        let source = r#"
            # comment
            fn on_load {
                x = 2 + 3 * 4
                y = (x - 2) / 2
                if y == 6 {
                    emit signal(text = "six")
                } else {
                    emit signal(text = "other")
                }
            }
        "#;
        let (commands, script, state) = run(source, Hook::Load, TICK_0).unwrap();
        assert_eq!(commands, vec![Command::EmitSignal("six".to_owned())]);
        assert_eq!(script.variable(&state, "x"), Some(&Value::Int(14)));
        assert_eq!(script.variable(&state, "y"), Some(&Value::Int(6)));
        assert_eq!(
            script
                .code(Hook::Load)
                .unwrap()
                .iter()
                .filter(|op| matches!(op, Op::JumpIfFalse(_)))
                .count(),
            1
        );
        assert!(script.code(Hook::Tick).is_none());
    }

    #[test]
    fn while_loop_and_persistent_variables_across_calls() {
        let source = r#"
            fn on_load {
                total = 0
                i = 0
            }
            fn on_tick {
                while i < 10 {
                    total = total + i
                    i = i + 1
                }
            }
        "#;
        let script = Script::compile(source, &budgets()).unwrap();
        let mut state = script.new_state();
        script
            .execute(Hook::Load, &mut state, TICK_0, &budgets())
            .unwrap();
        script
            .execute(Hook::Tick, &mut state, Tick(1), &budgets())
            .unwrap();
        assert_eq!(script.variable(&state, "total"), Some(&Value::Int(45)));
        script
            .execute(Hook::Tick, &mut state, Tick(2), &budgets())
            .unwrap();
        assert_eq!(script.variable(&state, "total"), Some(&Value::Int(45)));
        assert_eq!(script.variable(&state, "i"), Some(&Value::Int(10)));
    }

    #[test]
    fn tick_builtin_reads_the_kernel_tick() {
        let source = r#"
            fn on_tick {
                if tick == 7 {
                    emit signal(text = "seven")
                }
                seen = tick
            }
        "#;
        let (commands, script, state) = run(source, Hook::Tick, Tick(7)).unwrap();
        assert_eq!(commands, vec![Command::EmitSignal("seven".to_owned())]);
        assert_eq!(script.variable(&state, "seen"), Some(&Value::Int(7)));
        let (commands, _, _) = run(source, Hook::Tick, Tick(8)).unwrap();
        assert!(commands.is_empty());
    }

    #[test]
    fn logic_and_comparisons_and_short_circuit() {
        let source = r#"
            fn on_load {
                a = true && false || !false
                b = 1 < 2 && 2 <= 2 && 3 > 2 && 3 >= 3 && 1 != 2
                c = false && (1 / 0 == 0)
                d = true || (1 / 0 == 0)
                if a && b && !c && d {
                    emit signal(text = "ok")
                }
            }
        "#;
        let (commands, script, state) = run(source, Hook::Load, TICK_0).unwrap();
        assert_eq!(commands, vec![Command::EmitSignal("ok".to_owned())]);
        assert_eq!(script.variable(&state, "a"), Some(&Value::Bool(true)));
        assert_eq!(script.variable(&state, "c"), Some(&Value::Bool(false)));
        assert_eq!(script.variable(&state, "d"), Some(&Value::Bool(true)));
    }

    #[test]
    fn all_command_kinds_are_emitted_in_order() {
        let source = r#"
            fn on_load {
                zone = 3
                emit spawn_box(zone = zone, center = [-1, 500, 2], half = [50, 60, 70], velocity = [1, 2, 3], mass = 9)
                emit teleport(zone = 3, body = 11, center = [10, 20, 30])
                emit set_velocity(zone = 3, body = 11, velocity = [-5, 0, 5])
                emit despawn(zone = 3, body = 11)
                emit signal(text = "done")
            }
        "#;
        let (commands, _, _) = run(source, Hook::Load, TICK_0).unwrap();
        assert_eq!(
            commands,
            vec![
                Command::SpawnBox {
                    zone: 3,
                    center_mm: [-1, 500, 2],
                    half_mm: [50, 60, 70],
                    velocity_mm_s: [1, 2, 3],
                    mass: 9,
                },
                Command::Teleport {
                    zone: 3,
                    body: 11,
                    center_mm: [10, 20, 30],
                },
                Command::SetVelocity {
                    zone: 3,
                    body: 11,
                    velocity_mm_s: [-5, 0, 5],
                },
                Command::Despawn { zone: 3, body: 11 },
                Command::EmitSignal("done".to_owned()),
            ]
        );
    }

    #[test]
    fn division_by_zero_traps_and_drops_staged_commands() {
        let source = r#"
            fn on_tick {
                emit signal(text = "before")
                x = 10 / 0
                emit signal(text = "after")
            }
        "#;
        let script = Script::compile(source, &budgets()).unwrap();
        let mut state = script.new_state();
        let err = script
            .execute(Hook::Tick, &mut state, Tick(1), &budgets())
            .unwrap_err();
        assert_eq!(err, RuntimeError::DivisionByZero);
        let err = Script::compile("fn on_tick { x = 5 % 0 }", &budgets())
            .unwrap()
            .execute(Hook::Tick, &mut script.new_state(), Tick(1), &budgets())
            .unwrap_err();
        assert_eq!(err, RuntimeError::DivisionByZero);
    }

    #[test]
    fn arithmetic_overflow_traps() {
        let cases = [
            "fn on_load { x = 9223372036854775807 + 1 }",
            "fn on_load { x = -9223372036854775808 - 1 }",
            "fn on_load { x = 9223372036854775807 * 2 }",
            "fn on_load { x = -(-9223372036854775808) }",
            "fn on_load { x = -9223372036854775808 / -1 }",
            "fn on_load { x = -9223372036854775808 % -1 }",
        ];
        for source in cases {
            let script = Script::compile(source, &budgets()).unwrap();
            let err = script
                .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
                .unwrap_err();
            assert_eq!(err, RuntimeError::Overflow, "{source}");
        }
        // i64::MIN literal folds through unary minus and is usable as a value.
        let script =
            Script::compile("fn on_load { x = -9223372036854775808 }", &budgets()).unwrap();
        let mut state = script.new_state();
        script
            .execute(Hook::Load, &mut state, TICK_0, &budgets())
            .unwrap();
        assert_eq!(script.variable(&state, "x"), Some(&Value::Int(i64::MIN)));
    }

    #[test]
    fn type_errors_and_uninitialized_reads_trap() {
        let script = Script::compile("fn on_load { x = 1 + true }", &budgets()).unwrap();
        let err = script
            .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
            .unwrap_err();
        assert!(matches!(err, RuntimeError::TypeMismatch { op: "add", .. }));

        let script = Script::compile("fn on_load { if 1 { x = 1 } }", &budgets()).unwrap();
        let err = script
            .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
            .unwrap_err();
        assert!(matches!(
            err,
            RuntimeError::TypeMismatch { op: "branch", .. }
        ));

        let script = Script::compile("fn on_load { x = 1 == \"a\" }", &budgets()).unwrap();
        let err = script
            .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
            .unwrap_err();
        assert!(matches!(err, RuntimeError::TypeMismatch { op: "eq", .. }));

        let script = Script::compile(
            "fn on_load { if false { maybe = 1 } y = maybe + 1 }",
            &budgets(),
        )
        .unwrap();
        let err = script
            .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
            .unwrap_err();
        assert_eq!(err, RuntimeError::UninitializedVariable("maybe".to_owned()));
    }

    #[test]
    fn instruction_budget_and_stack_budget_trap() {
        let tight = Budgets {
            max_instructions_per_hook: 20,
            ..Budgets::default()
        };
        let script = Script::compile("fn on_tick { while true { x = 1 } }", &tight).unwrap();
        let err = script
            .execute(Hook::Tick, &mut script.new_state(), Tick(1), &tight)
            .unwrap_err();
        assert_eq!(err, RuntimeError::InstructionBudget { limit: 20 });

        let shallow = Budgets {
            max_stack_depth: 4,
            ..Budgets::default()
        };
        let script =
            Script::compile("fn on_load { x = 1 + (1 + (1 + (1 + (1 + 1)))) }", &shallow).unwrap();
        let err = script
            .execute(Hook::Load, &mut script.new_state(), TICK_0, &shallow)
            .unwrap_err();
        assert_eq!(err, RuntimeError::StackOverflow { limit: 4 });
    }

    #[test]
    fn command_budget_traps_on_the_extra_emit() {
        let tight = Budgets {
            max_commands_per_hook: 3,
            ..Budgets::default()
        };
        let script = Script::compile(
            "fn on_load { i = 0 while i < 5 { emit signal(text = \"x\") i = i + 1 } }",
            &tight,
        )
        .unwrap();
        let err = script
            .execute(Hook::Load, &mut script.new_state(), TICK_0, &tight)
            .unwrap_err();
        assert_eq!(err, RuntimeError::CommandBudget { limit: 3 });
    }

    #[test]
    fn invalid_command_arguments_trap() {
        let cases = [
            (
                "fn on_load { emit spawn_box(zone = -1, center = [0,0,0], half = [1,1,1], velocity = [0,0,0], mass = 1) }",
                "zone",
            ),
            (
                "fn on_load { emit spawn_box(zone = 1, center = [0,0,0], half = [1,-1,1], velocity = [0,0,0], mass = 1) }",
                "half",
            ),
            (
                "fn on_load { emit spawn_box(zone = 1, center = [0,0,0], half = [1,1,1], velocity = [0,0,0], mass = 5000000000) }",
                "mass",
            ),
            (
                "fn on_load { emit signal(text = 5) }",
                "string",
            ),
            (
                "fn on_load { emit despawn(zone = 1, body = -2) }",
                "body",
            ),
            (
                "fn on_load { emit teleport(zone = 1, body = 1, center = [true, 0, 0]) }",
                "int",
            ),
        ];
        for (source, needle) in cases {
            let script = Script::compile(source, &budgets()).unwrap();
            let err = script
                .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
                .unwrap_err();
            match err {
                RuntimeError::InvalidArgument(message) => {
                    assert!(message.contains(needle), "{message} lacks {needle}");
                }
                other => panic!("expected InvalidArgument, got {other:?}"),
            }
        }
    }

    #[test]
    fn tick_overflow_traps_only_when_tick_is_loaded() {
        let script = Script::compile("fn on_tick { x = tick }", &budgets()).unwrap();
        let err = script
            .execute(
                Hook::Tick,
                &mut script.new_state(),
                Tick(u64::MAX),
                &budgets(),
            )
            .unwrap_err();
        assert_eq!(err, RuntimeError::TickOverflow);

        let script = Script::compile("fn on_tick { x = 1 }", &budgets()).unwrap();
        let mut state = script.new_state();
        script
            .execute(Hook::Tick, &mut state, Tick(u64::MAX), &budgets())
            .unwrap();
        assert_eq!(script.variable(&state, "x"), Some(&Value::Int(1)));
    }

    #[test]
    fn strings_booleans_and_equality() {
        let source = r#"
            fn on_load {
                a = "hi\n"
                b = a == "hi\n"
                c = true != false
                if b && c {
                    emit signal(text = a)
                }
            }
        "#;
        let (commands, script, state) = run(source, Hook::Load, TICK_0).unwrap();
        assert_eq!(commands, vec![Command::EmitSignal("hi\n".to_owned())]);
        assert_eq!(
            script.variable(&state, "a"),
            Some(&Value::Str("hi\n".to_owned()))
        );
        assert_eq!(script.variable(&state, "b"), Some(&Value::Bool(true)));
    }

    #[test]
    fn compile_errors_are_reported_with_lines() {
        let cases: &[(&str, &str)] = &[
            ("fn on_load { x = }", "expected an expression"),
            ("fn on_load { x = 1 ", "unterminated block"),
            ("fn on_load {} fn on_load {}", "duplicate hook"),
            ("fn on_nope {}", "unknown hook"),
            ("fn on_load { tick = 1 }", "cannot assign to `tick`"),
            ("fn on_load { y = x + 1 }", "never assigned"),
            (
                "fn on_load { x = 1 } fn on_tick { emit signal(text = \"unterminated) }",
                "unterminated string",
            ),
            ("fn on_load { x = 1 + 2 } garbage", "expected `fn"),
            (
                "fn on_load { if true { x = 1 } else if false { x = 2 } }",
                "expected `{`",
            ),
            ("fn on_load { X = 1 }", "lowercase"),
            ("fn on_load { x = 9223372036854775808 }", "out of range"),
            ("fn on_load { emit nope(x = 1) }", "unknown emit command"),
            ("fn on_load { emit signal() }", "missing field `text`"),
            (
                "fn on_load { emit signal(text = \"a\", text = \"b\") }",
                "duplicate field",
            ),
            (
                "fn on_load { emit signal(text = \"a\", extra = 1) }",
                "unknown field",
            ),
            (
                "fn on_load { emit despawn(zone = [1,2,3], body = 1) }",
                "scalar",
            ),
            (
                "fn on_load { emit teleport(zone = 1, body = 1, center = 5) }",
                "vector",
            ),
            ("fn on_load { x = 1 < 2 < 3 }", "expected a statement"),
            ("fn on_load { x = 1 & 2 }", "expected `&&`"),
        ];
        for (source, needle) in cases {
            let err = Script::compile(source, &budgets()).unwrap_err();
            assert!(
                err.message.contains(needle),
                "source {source:?}: error {err} lacks {needle:?}"
            );
            assert!(err.line >= 1, "{err}");
        }
    }

    #[test]
    fn compile_budgets_are_enforced() {
        let small = Budgets {
            max_source_bytes: 40,
            max_variables: 2,
            max_variable_name_len: 6,
            max_value_len: 5,
            ..Budgets::default()
        };
        let err = Script::compile("fn on_load { a = 1 b = 2 c = 3 }", &small).unwrap_err();
        assert!(err.message.contains("too many variables"), "{err}");

        let err = Script::compile("fn on_load { abcdefg = 1 }", &small).unwrap_err();
        assert!(err.message.contains("variable name"), "{err}");

        let err = Script::compile("fn on_load { a = \"123456\" }", &small).unwrap_err();
        assert!(err.message.contains("string literal"), "{err}");

        let normal = Budgets::default();
        let long = format!("fn on_load {{ a = \"{}\" }}", "x".repeat(300));
        let err = Script::compile(&long, &normal).unwrap_err();
        assert!(err.message.contains("string literal is 300 bytes"), "{err}");

        let oversized = format!("fn on_load {{ a = 1 }}{}", " ".repeat(40));
        let err = Script::compile(&oversized, &small).unwrap_err();
        assert_eq!(err.line, 0);
        assert!(err.message.contains("source is"), "{err}");

        let err = Script::compile(
            &format!("fn on_load {{ a = 1 }}\n{}", "#".repeat(70_000)),
            &normal,
        )
        .unwrap_err();
        assert!(err.message.contains("source is"), "{err}");
    }
}
