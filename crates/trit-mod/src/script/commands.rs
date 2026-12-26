//! `Command`, `Op`, compile and runtime error types.
//!
//! Split out of `script.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) fn new(line: u32, message: impl Into<String>) -> Self {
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
