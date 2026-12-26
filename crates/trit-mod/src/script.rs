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

mod build;
mod commands;
mod script_impl;
mod types;

use self::build::*;
pub use self::commands::{Command, CompileError, Op, RuntimeError};
pub use self::script_impl::{Script, ScriptState};
use self::types::*;
pub use self::types::{Budgets, CommandKind, Hook, SceneCommandKind, Value};

mod compiler;
mod lexer;
mod parser;

#[cfg(test)]
mod tests;
