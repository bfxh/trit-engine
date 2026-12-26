//! Host constants, import specs and `HostState` / `SceneWasmOutput` records.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

/// The only module name accepted for scene host imports.
pub(super) const HOST_MODULE: &str = "trit";

/// Maximum number of tables one scene instance may create.
pub(super) const MAX_TABLES_PER_INSTANCE: usize = 4;

/// Maximum number of linear memories one scene instance may create.
pub(super) const MAX_MEMORIES_PER_INSTANCE: usize = 1;

/// Maximum number of instances one store may create (one per `WasmSceneInstance`).
pub(super) const MAX_INSTANCES_PER_STORE: usize = 1;

pub(super) const SIG_SPAWN_ENTITY: &[ValType] = &[
    ValType::I32,
    ValType::I32,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
];

pub(super) const SIG_DESPAWN_ENTITY: &[ValType] = &[ValType::I64];

pub(super) const SIG_SET_COMPONENT_INT: &[ValType] =
    &[ValType::I64, ValType::I32, ValType::I32, ValType::I64];

pub(super) const SIG_SET_COMPONENT_VEC3I: &[ValType] = &[
    ValType::I64,
    ValType::I32,
    ValType::I32,
    ValType::I64,
    ValType::I64,
    ValType::I64,
];

pub(super) const SIG_SET_COMPONENT_TEXT: &[ValType] = &[
    ValType::I64,
    ValType::I32,
    ValType::I32,
    ValType::I32,
    ValType::I32,
];

pub(super) const SIG_SET_COMPONENT_BOOL: &[ValType] =
    &[ValType::I64, ValType::I32, ValType::I32, ValType::I32];

pub(super) const SIG_REMOVE_COMPONENT: &[ValType] = &[ValType::I64, ValType::I32, ValType::I32];

pub(super) const SIG_SET_PARENT: &[ValType] = &[ValType::I64, ValType::I64];

pub(super) const SIG_SET_TRANSFORM: &[ValType] =
    &[ValType::I64, ValType::I64, ValType::I64, ValType::I64];

pub(super) const SIG_SET_NAME: &[ValType] = &[ValType::I64, ValType::I32, ValType::I32];

pub(super) const SIG_SET_VISIBLE: &[ValType] = &[ValType::I64, ValType::I32];

pub(super) const SIG_EMIT_SIGNAL: &[ValType] = &[ValType::I32, ValType::I32];

pub(super) struct ImportSpec {
    pub(super) params: &'static [ValType],
    pub(super) signature: &'static str,
    pub(super) uses_memory: bool,
}

pub(super) fn import_spec(name: &str) -> Option<ImportSpec> {
    match name {
        "spawn_entity" => Some(ImportSpec {
            params: SIG_SPAWN_ENTITY,
            signature: "(i32, i32, i64, i64, i64, i64) -> ()",
            uses_memory: true,
        }),
        "despawn_entity" => Some(ImportSpec {
            params: SIG_DESPAWN_ENTITY,
            signature: "(i64) -> ()",
            uses_memory: false,
        }),
        "set_component_int" => Some(ImportSpec {
            params: SIG_SET_COMPONENT_INT,
            signature: "(i64, i32, i32, i64) -> ()",
            uses_memory: true,
        }),
        "set_component_vec3i" => Some(ImportSpec {
            params: SIG_SET_COMPONENT_VEC3I,
            signature: "(i64, i32, i32, i64, i64, i64) -> ()",
            uses_memory: true,
        }),
        "set_component_text" => Some(ImportSpec {
            params: SIG_SET_COMPONENT_TEXT,
            signature: "(i64, i32, i32, i32, i32) -> ()",
            uses_memory: true,
        }),
        "set_component_bool" => Some(ImportSpec {
            params: SIG_SET_COMPONENT_BOOL,
            signature: "(i64, i32, i32, i32) -> ()",
            uses_memory: true,
        }),
        "remove_component" => Some(ImportSpec {
            params: SIG_REMOVE_COMPONENT,
            signature: "(i64, i32, i32) -> ()",
            uses_memory: true,
        }),
        "set_parent" => Some(ImportSpec {
            params: SIG_SET_PARENT,
            signature: "(i64, i64) -> ()",
            uses_memory: false,
        }),
        "set_transform" => Some(ImportSpec {
            params: SIG_SET_TRANSFORM,
            signature: "(i64, i64, i64, i64) -> ()",
            uses_memory: false,
        }),
        "set_name" => Some(ImportSpec {
            params: SIG_SET_NAME,
            signature: "(i64, i32, i32) -> ()",
            uses_memory: true,
        }),
        "set_visible" => Some(ImportSpec {
            params: SIG_SET_VISIBLE,
            signature: "(i64, i32) -> ()",
            uses_memory: false,
        }),
        "emit_signal" => Some(ImportSpec {
            params: SIG_EMIT_SIGNAL,
            signature: "(i32, i32) -> ()",
            uses_memory: true,
        }),
        _ => None,
    }
}

/// Per-store host state for one [`WasmSceneInstance`].
pub(super) struct HostState {
    pub(super) limits: StoreLimits,
    pub(super) commands: Vec<SceneModCommand>,
    pub(super) max_commands: u32,
    pub(super) max_signal_bytes: usize,
    pub(super) bridge_limits: SceneBridgeLimits,
}

/// Output of one hook call: staged scene commands in call order plus extracted signals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneWasmOutput {
    /// Every staged command in call order (including `Signal` commands).
    pub commands: Vec<SceneModCommand>,
    /// Signal payloads extracted from [`SceneModCommand::Signal`] commands, in order.
    pub signals: Vec<String>,
}
