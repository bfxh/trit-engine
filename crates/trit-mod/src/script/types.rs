//! Script value / command / op enums, budgets, hooks, dialects and their impls.
//!
//! Split out of `script.rs` in round 107; same code, own module.

use super::*;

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
pub(super) enum EmitKind {
    World(CommandKind),
    Scene(SceneCommandKind),
}

impl EmitKind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::World(kind) => kind.name(),
            Self::Scene(kind) => kind.name(),
        }
    }

    pub(super) fn op(self) -> Op {
        match self {
            Self::World(kind) => Op::Emit(kind),
            Self::Scene(kind) => Op::EmitScene(kind),
        }
    }
}

/// The command dialect a compiled script produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Dialect {
    World,
    Scene,
}
