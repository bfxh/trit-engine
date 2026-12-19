//! Generic scene WebAssembly ABI on top of the verified `wasmi` interpreter.
//!
//! [`WasmSceneSandbox`] is the generic-scene sibling of [`crate::WasmSandbox`]. It keeps
//! the same isolation model — one store per instance, strict import whitelist, fuel
//! metering, store limiter, per-hook command budget, poisoned instances on the first
//! failure — but its host imports stage [`SceneModCommand`] values instead of legacy
//! [`trit_mod::Command`] values. The legacy sandbox, its ABI and its tests are unchanged.
//!
//! # Host import ABI
//!
//! Only imports from module `"trit"` are accepted, all functions with exact signatures (no
//! results). Every other import (WASI, `env`, legacy names, unknown names, non-function
//! imports or signature mismatches) is rejected at [`WasmSceneSandbox::load`] with
//! [`WasmError::ForbiddenImport`].
//!
//! | Import | Signature | Command |
//! |---|---|---|
//! | `trit.spawn_entity` | `(i32, i32, i64, i64, i64, i64) -> ()` = `(name_ptr, name_len, parent, tx, ty, tz)` | `Spawn` |
//! | `trit.despawn_entity` | `(i64) -> ()` = `(entity)` | `Despawn` |
//! | `trit.set_component_int` | `(i64, i32, i32, i64) -> ()` = `(entity, name_ptr, name_len, value)` | `SetComponent` (`Int`) |
//! | `trit.set_component_vec3i` | `(i64, i32, i32, i64, i64, i64) -> ()` = `(entity, name_ptr, name_len, x, y, z)` | `SetComponent` (`Vec3i`) |
//! | `trit.set_component_text` | `(i64, i32, i32, i32, i32) -> ()` = `(entity, name_ptr, name_len, ptr, len)` | `SetComponent` (`Text`) |
//! | `trit.set_component_bool` | `(i64, i32, i32, i32) -> ()` = `(entity, name_ptr, name_len, value)` | `SetComponent` (`Bool`) |
//! | `trit.remove_component` | `(i64, i32, i32) -> ()` = `(entity, name_ptr, name_len)` | `RemoveComponent` |
//! | `trit.set_parent` | `(i64, i64) -> ()` = `(entity, parent)` | `SetParent` |
//! | `trit.set_transform` | `(i64, i64, i64, i64) -> ()` = `(entity, tx, ty, tz)` | `SetTransform` (pure translation) |
//! | `trit.set_name` | `(i64, i32, i32) -> ()` = `(entity, ptr, len)` | `SetName` |
//! | `trit.set_visible` | `(i64, i32) -> ()` = `(entity, visible)` | `SetVisible` |
//! | `trit.emit_signal` | `(i32, i32) -> ()` = `(ptr, len)` | `Signal` |
//!
//! Byte ranges are read from the module's exported linear memory named `memory`; if any
//! import that carries a byte range is used, that export must exist and be a linear memory.
//! Argument rules:
//!
//! - `entity >= 1`; `parent == 0` means no parent, `parent > 0` is an entity id, negative
//!   values are invalid;
//! - `visible` and boolean component values must be `0` or `1`;
//! - every pointer and length is non-negative, `len <= max_signal_bytes`, `ptr + len` fits
//!   the current linear memory and the bytes decode as UTF-8;
//! - `spawn_entity` treats `name_len == 0` as `name = None` (the pointer is still range
//!   checked);
//! - component names, string values, signals and transforms are validated against
//!   [`trit_mod::scene_bridge::validate_command`] with limits derived from [`WasmConfig`]
//!   (`max_signal_bytes` for signal/name/text payloads). Any violation traps the host call.
//!
//! # Exports
//!
//! - `memory`: optional linear memory; required when a byte-range import is used.
//! - `on_load`: optional `() -> ()` hook, runs at most once.
//! - `on_tick`: optional `(i64) -> ()` hook, receives the host tick verbatim.
//!
//! A required export with the wrong type is rejected at load time with
//! [`WasmError::InvalidExport`]. A missing hook is a no-op returning an empty
//! [`SceneWasmOutput`].
//!
//! # Output and application
//!
//! Every hook call returns a [`SceneWasmOutput`] holding the staged [`SceneModCommand`]
//! list in call order plus the signal payloads extracted from `Signal` commands. The
//! sandbox never touches a [`trit_scene::Scene`]: apply the output with
//! [`trit_mod::scene_bridge::apply_scene_commands`] (atomic batch semantics, including
//! rollback on missing entities, cycles or scene limits).
//!
//! # Limits, fuel and poisoning
//!
//! Limits come from [`WasmConfig`] (validated by [`WasmConfig::validate`]): module bytes,
//! linear memory pages, table elements, fuel per hook, commands per hook, signal/text bytes
//! and module name length. The store limiter denies memory/table growth beyond the limits
//! (`memory.grow` returns `-1`). Every hook starts with `fuel_per_hook` fuel; running out
//! returns [`WasmError::OutOfFuel`]. A `start` function runs under the limiter with fresh
//! fuel, its staged commands are discarded, and a trapping `start` fails instantiation.
//!
//! Any host-call error or trap (out of fuel, command limit, invalid argument, bad UTF-8,
//! out-of-bounds range, Wasm trap) discards every command staged by that call and disables
//! the [`WasmSceneInstance`] permanently; later calls return [`WasmError::Disabled`].
//! `on_load` succeeding a second time returns [`WasmError::AlreadyLoaded`].
//!
//! No WASI, system calls, threads, shared memory, host file/network/clock/random access or
//! cross-instance state sharing is available.

use std::collections::BTreeMap;
use std::fmt;

use trit_mod::scene_bridge::{validate_command_with_limits, SceneBridgeLimits, SceneModCommand};
use trit_scene::{ComponentValue, EntityId, Transform};
use wasmi::{
    Caller, CompilationMode, Config, Engine, Extern, ExternType, FuncType, Instance, Linker,
    Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc, ValType,
};

use crate::config::WasmConfig;
use crate::error::{WasmError, MAX_DETAIL_BYTES, MAX_NAME_BYTES};
use crate::sandbox::{bounded, host_error, map_call_error, map_instantiate_error};

/// The only module name accepted for scene host imports.
const HOST_MODULE: &str = "trit";

/// Maximum number of tables one scene instance may create.
const MAX_TABLES_PER_INSTANCE: usize = 4;
/// Maximum number of linear memories one scene instance may create.
const MAX_MEMORIES_PER_INSTANCE: usize = 1;
/// Maximum number of instances one store may create (one per `WasmSceneInstance`).
const MAX_INSTANCES_PER_STORE: usize = 1;

const SIG_SPAWN_ENTITY: &[ValType] = &[
    ValType::I32,
    ValType::I32,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
];
const SIG_DESPAWN_ENTITY: &[ValType] = &[ValType::I64];
const SIG_SET_COMPONENT_INT: &[ValType] = &[ValType::I64, ValType::I32, ValType::I32, ValType::I64];
const SIG_SET_COMPONENT_VEC3I: &[ValType] = &[
    ValType::I64,
    ValType::I32,
    ValType::I32,
    ValType::I64,
    ValType::I64,
    ValType::I64,
];
const SIG_SET_COMPONENT_TEXT: &[ValType] = &[
    ValType::I64,
    ValType::I32,
    ValType::I32,
    ValType::I32,
    ValType::I32,
];
const SIG_SET_COMPONENT_BOOL: &[ValType] =
    &[ValType::I64, ValType::I32, ValType::I32, ValType::I32];
const SIG_REMOVE_COMPONENT: &[ValType] = &[ValType::I64, ValType::I32, ValType::I32];
const SIG_SET_PARENT: &[ValType] = &[ValType::I64, ValType::I64];
const SIG_SET_TRANSFORM: &[ValType] = &[ValType::I64, ValType::I64, ValType::I64, ValType::I64];
const SIG_SET_NAME: &[ValType] = &[ValType::I64, ValType::I32, ValType::I32];
const SIG_SET_VISIBLE: &[ValType] = &[ValType::I64, ValType::I32];
const SIG_EMIT_SIGNAL: &[ValType] = &[ValType::I32, ValType::I32];

struct ImportSpec {
    params: &'static [ValType],
    signature: &'static str,
    uses_memory: bool,
}

fn import_spec(name: &str) -> Option<ImportSpec> {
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
struct HostState {
    limits: StoreLimits,
    commands: Vec<SceneModCommand>,
    max_commands: u32,
    max_signal_bytes: usize,
    bridge_limits: SceneBridgeLimits,
}

/// Output of one hook call: staged scene commands in call order plus extracted signals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneWasmOutput {
    /// Every staged command in call order (including `Signal` commands).
    pub commands: Vec<SceneModCommand>,
    /// Signal payloads extracted from [`SceneModCommand::Signal`] commands, in order.
    pub signals: Vec<String>,
}

/// Reads a bounded UTF-8 string from the exported linear memory `memory`.
fn read_memory_string(
    caller: &mut Caller<'_, HostState>,
    ptr: i32,
    len: i32,
) -> Result<String, WasmError> {
    let memory = match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => memory,
        _ => {
            return Err(WasmError::InvalidArgument(
                "scene host imports with byte ranges require an exported linear memory named `memory`"
                    .to_owned(),
            ));
        }
    };
    let max_signal_bytes = caller.data().max_signal_bytes;
    let memory_size = memory.data(&caller).len();
    let out_of_bounds = || WasmError::SignalOutOfBounds {
        ptr,
        len,
        memory_size,
    };
    if ptr < 0 || len < 0 {
        return Err(out_of_bounds());
    }
    let len_usize = usize::try_from(len).map_err(|_| out_of_bounds())?;
    if len_usize > max_signal_bytes {
        return Err(WasmError::SignalTooLarge {
            len: len_usize,
            max: max_signal_bytes,
        });
    }
    let start = usize::try_from(ptr).map_err(|_| out_of_bounds())?;
    let end = start.checked_add(len_usize).ok_or_else(out_of_bounds)?;
    if end > memory_size {
        return Err(out_of_bounds());
    }
    let data = memory.data(&caller);
    let bytes = data.get(start..end).ok_or_else(out_of_bounds)?;
    std::str::from_utf8(bytes)
        .map_err(|_| WasmError::InvalidUtf8)
        .map(str::to_owned)
}

fn entity_arg(entity: i64) -> Result<EntityId, WasmError> {
    if entity < 1 {
        return Err(WasmError::InvalidArgument(format!(
            "entity id must be >= 1, got {entity}"
        )));
    }
    EntityId::new(entity as u64)
        .ok_or_else(|| WasmError::InvalidArgument(format!("invalid entity id {entity}")))
}

fn parent_arg(parent: i64) -> Result<Option<EntityId>, WasmError> {
    if parent < 0 {
        return Err(WasmError::InvalidArgument(format!(
            "parent must be 0 (none) or an entity id >= 1, got {parent}"
        )));
    }
    if parent == 0 {
        return Ok(None);
    }
    EntityId::new(parent as u64)
        .map(Some)
        .ok_or_else(|| WasmError::InvalidArgument(format!("invalid parent id {parent}")))
}

fn bool_arg(value: i32, what: &str) -> Result<bool, WasmError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(WasmError::InvalidArgument(format!(
            "{what} must be 0 or 1, got {other}"
        ))),
    }
}

fn stage_command(state: &mut HostState, command: SceneModCommand) -> Result<(), WasmError> {
    validate_command_with_limits(&command, None, &state.bridge_limits).map_err(|error| {
        WasmError::InvalidArgument(bounded(&error.to_string(), MAX_DETAIL_BYTES))
    })?;
    if state.commands.len() as u64 >= u64::from(state.max_commands) {
        return Err(WasmError::CommandLimit {
            limit: state.max_commands,
        });
    }
    state.commands.push(command);
    Ok(())
}

fn host_spawn_entity(
    caller: &mut Caller<'_, HostState>,
    name_ptr: i32,
    name_len: i32,
    parent: i64,
    tx: i64,
    ty: i64,
    tz: i64,
) -> Result<(), WasmError> {
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let name = if name.is_empty() { None } else { Some(name) };
    let parent = parent_arg(parent)?;
    let command = SceneModCommand::Spawn {
        name,
        parent,
        transform: Some(Transform::from_translation([tx, ty, tz])),
        components: BTreeMap::new(),
    };
    stage_command(caller.data_mut(), command)
}

fn host_despawn_entity(caller: &mut Caller<'_, HostState>, entity: i64) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    stage_command(caller.data_mut(), SceneModCommand::Despawn { entity })
}

fn host_set_component_int(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
    value: i64,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let command = SceneModCommand::SetComponent {
        entity,
        name,
        value: ComponentValue::Int(value),
    };
    stage_command(caller.data_mut(), command)
}

fn host_set_component_vec3i(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
    x: i64,
    y: i64,
    z: i64,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let command = SceneModCommand::SetComponent {
        entity,
        name,
        value: ComponentValue::Vec3i([x, y, z]),
    };
    stage_command(caller.data_mut(), command)
}

fn host_set_component_text(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
    ptr: i32,
    len: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let text = read_memory_string(caller, ptr, len)?;
    let command = SceneModCommand::SetComponent {
        entity,
        name,
        value: ComponentValue::Text(text),
    };
    stage_command(caller.data_mut(), command)
}

fn host_set_component_bool(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
    value: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let visible = bool_arg(value, "component bool value")?;
    let command = SceneModCommand::SetComponent {
        entity,
        name,
        value: ComponentValue::Bool(visible),
    };
    stage_command(caller.data_mut(), command)
}

fn host_remove_component(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    stage_command(
        caller.data_mut(),
        SceneModCommand::RemoveComponent { entity, name },
    )
}

fn host_set_parent(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    parent: i64,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let parent = parent_arg(parent)?;
    stage_command(
        caller.data_mut(),
        SceneModCommand::SetParent { entity, parent },
    )
}

fn host_set_transform(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    tx: i64,
    ty: i64,
    tz: i64,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let command = SceneModCommand::SetTransform {
        entity,
        transform: Transform::from_translation([tx, ty, tz]),
    };
    stage_command(caller.data_mut(), command)
}

fn host_set_name(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    ptr: i32,
    len: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, ptr, len)?;
    stage_command(caller.data_mut(), SceneModCommand::SetName { entity, name })
}

fn host_set_visible(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    visible: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let visible = bool_arg(visible, "visible")?;
    stage_command(
        caller.data_mut(),
        SceneModCommand::SetVisible { entity, visible },
    )
}

fn host_emit_signal(
    caller: &mut Caller<'_, HostState>,
    ptr: i32,
    len: i32,
) -> Result<(), WasmError> {
    let text = read_memory_string(caller, ptr, len)?;
    stage_command(caller.data_mut(), SceneModCommand::Signal(text))
}

fn func_matches(ty: &FuncType, params: &[ValType]) -> bool {
    ty.params() == params && ty.results().is_empty()
}

/// Static check of every import: only the twelve `trit` scene functions with exact
/// signatures. Returns `true` when any imported function carries a byte range (and
/// therefore requires an exported `memory`).
fn validate_imports(module: &Module) -> Result<bool, WasmError> {
    let mut uses_memory = false;
    for import in module.imports() {
        let module_name = import.module();
        let field = import.name();
        if module_name != HOST_MODULE {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason: "only imports from module `trit` are allowed".to_owned(),
            });
        }
        let Some(spec) = import_spec(field) else {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason:
                    "unknown import; only the documented `trit` scene host functions are allowed"
                        .to_owned(),
            });
        };
        let ExternType::Func(func) = import.ty() else {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason: "import must be a function; memories, tables and globals are forbidden"
                    .to_owned(),
            });
        };
        if func.params() != spec.params || !func.results().is_empty() {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason: format!("signature mismatch; expected {}", spec.signature),
            });
        }
        if spec.uses_memory {
            uses_memory = true;
        }
    }
    Ok(uses_memory)
}

/// Static check of exports: optional `memory` (required when a byte-range import is used),
/// optional `on_load: () -> ()` and optional `on_tick: (i64) -> ()`.
fn validate_exports(
    module: &Module,
    requires_memory: bool,
) -> Result<(bool, bool, bool), WasmError> {
    let mut has_memory = false;
    if let Some(ty) = module.get_export("memory") {
        if ty.memory().is_none() {
            return Err(WasmError::InvalidExport {
                name: "memory".to_owned(),
                detail: "export `memory` must be a linear memory".to_owned(),
            });
        }
        has_memory = true;
    }
    if requires_memory && !has_memory {
        return Err(WasmError::InvalidExport {
            name: "memory".to_owned(),
            detail: "export `memory` is required when a byte-range scene import is used".to_owned(),
        });
    }
    let mut has_on_load = false;
    if let Some(ty) = module.get_export("on_load") {
        match ty.func() {
            Some(func) if func_matches(func, &[]) => has_on_load = true,
            _ => {
                return Err(WasmError::InvalidExport {
                    name: "on_load".to_owned(),
                    detail: "export `on_load` must have type () -> ()".to_owned(),
                });
            }
        }
    }
    let mut has_on_tick = false;
    if let Some(ty) = module.get_export("on_tick") {
        match ty.func() {
            Some(func) if func_matches(func, &[ValType::I64]) => has_on_tick = true,
            _ => {
                return Err(WasmError::InvalidExport {
                    name: "on_tick".to_owned(),
                    detail: "export `on_tick` must have type (i64) -> ()".to_owned(),
                });
            }
        }
    }
    Ok((has_memory, has_on_load, has_on_tick))
}

/// A validated, compiled scene WebAssembly module owned by a [`WasmSceneSandbox`].
pub struct WasmSceneModule {
    name: String,
    module: Module,
    has_memory: bool,
    has_on_load: bool,
    has_on_tick: bool,
}

impl WasmSceneModule {
    /// Module name supplied to [`WasmSceneSandbox::load`].
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the module exports `on_load: () -> ()`.
    pub fn has_on_load(&self) -> bool {
        self.has_on_load
    }

    /// Whether the module exports `on_tick: (i64) -> ()`.
    pub fn has_on_tick(&self) -> bool {
        self.has_on_tick
    }

    /// Whether the module exports a linear memory named `memory`.
    pub fn has_memory(&self) -> bool {
        self.has_memory
    }
}

/// Compiles, validates and instantiates bounded scene WebAssembly modules.
///
/// Mirrors [`crate::WasmSandbox`] with the generic-scene ABI documented at the
/// [module level](self). Each instantiation gets its own store, linear memory, tables,
/// globals and staged command buffer.
pub struct WasmSceneSandbox {
    engine: Engine,
    config: WasmConfig,
    linker: Linker<HostState>,
}

impl WasmSceneSandbox {
    /// Creates a sandbox after validating `config`.
    pub fn new(config: WasmConfig) -> Result<Self, WasmError> {
        config.validate()?;
        let mut wasmi_config = Config::default();
        wasmi_config.consume_fuel(true);
        wasmi_config.compilation_mode(CompilationMode::Eager);
        wasmi_config.allow_start_fn(true);
        let engine = Engine::new(&wasmi_config);

        let mut linker: Linker<HostState> = Linker::new(&engine);
        let link_error = |error: wasmi::errors::LinkerError| {
            WasmError::InvalidConfig(format!(
                "failed to define scene host import: {}",
                bounded(&error.to_string(), MAX_DETAIL_BYTES)
            ))
        };
        linker
            .func_wrap(
                HOST_MODULE,
                "spawn_entity",
                |mut caller: Caller<'_, HostState>,
                 name_ptr: i32,
                 name_len: i32,
                 parent: i64,
                 tx: i64,
                 ty: i64,
                 tz: i64|
                 -> Result<(), wasmi::Error> {
                    host_spawn_entity(&mut caller, name_ptr, name_len, parent, tx, ty, tz)
                        .map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "despawn_entity",
                |mut caller: Caller<'_, HostState>, entity: i64| -> Result<(), wasmi::Error> {
                    host_despawn_entity(&mut caller, entity).map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "set_component_int",
                |mut caller: Caller<'_, HostState>,
                 entity: i64,
                 name_ptr: i32,
                 name_len: i32,
                 value: i64|
                 -> Result<(), wasmi::Error> {
                    host_set_component_int(&mut caller, entity, name_ptr, name_len, value)
                        .map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "set_component_vec3i",
                |mut caller: Caller<'_, HostState>,
                 entity: i64,
                 name_ptr: i32,
                 name_len: i32,
                 x: i64,
                 y: i64,
                 z: i64|
                 -> Result<(), wasmi::Error> {
                    host_set_component_vec3i(&mut caller, entity, name_ptr, name_len, x, y, z)
                        .map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "set_component_text",
                |mut caller: Caller<'_, HostState>,
                 entity: i64,
                 name_ptr: i32,
                 name_len: i32,
                 ptr: i32,
                 len: i32|
                 -> Result<(), wasmi::Error> {
                    host_set_component_text(&mut caller, entity, name_ptr, name_len, ptr, len)
                        .map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "set_component_bool",
                |mut caller: Caller<'_, HostState>,
                 entity: i64,
                 name_ptr: i32,
                 name_len: i32,
                 value: i32|
                 -> Result<(), wasmi::Error> {
                    host_set_component_bool(&mut caller, entity, name_ptr, name_len, value)
                        .map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "remove_component",
                |mut caller: Caller<'_, HostState>,
                 entity: i64,
                 name_ptr: i32,
                 name_len: i32|
                 -> Result<(), wasmi::Error> {
                    host_remove_component(&mut caller, entity, name_ptr, name_len)
                        .map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "set_parent",
                |mut caller: Caller<'_, HostState>,
                 entity: i64,
                 parent: i64|
                 -> Result<(), wasmi::Error> {
                    host_set_parent(&mut caller, entity, parent).map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "set_transform",
                |mut caller: Caller<'_, HostState>,
                 entity: i64,
                 tx: i64,
                 ty: i64,
                 tz: i64|
                 -> Result<(), wasmi::Error> {
                    host_set_transform(&mut caller, entity, tx, ty, tz).map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "set_name",
                |mut caller: Caller<'_, HostState>,
                 entity: i64,
                 ptr: i32,
                 len: i32|
                 -> Result<(), wasmi::Error> {
                    host_set_name(&mut caller, entity, ptr, len).map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "set_visible",
                |mut caller: Caller<'_, HostState>,
                 entity: i64,
                 visible: i32|
                 -> Result<(), wasmi::Error> {
                    host_set_visible(&mut caller, entity, visible).map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "emit_signal",
                |mut caller: Caller<'_, HostState>,
                 ptr: i32,
                 len: i32|
                 -> Result<(), wasmi::Error> {
                    host_emit_signal(&mut caller, ptr, len).map_err(host_error)
                },
            )
            .map_err(link_error)?;

        Ok(Self {
            engine,
            config,
            linker,
        })
    }

    /// The validated configuration this sandbox was created with.
    pub fn config(&self) -> &WasmConfig {
        &self.config
    }

    /// Loads (compiles and validates) a binary wasm module under `name`.
    ///
    /// Steps: module name length, binary size, `\0asm` header, `wasmi` compilation and
    /// validation, strict import whitelist and export validation. The input must be binary
    /// WebAssembly; WAT text is not accepted.
    pub fn load(
        &self,
        name: impl Into<String>,
        wasm_bytes: &[u8],
    ) -> Result<WasmSceneModule, WasmError> {
        let name = name.into();
        if name.is_empty() || name.len() > self.config.max_module_name_bytes {
            return Err(WasmError::InvalidName {
                len: name.len(),
                max: self.config.max_module_name_bytes,
            });
        }
        if wasm_bytes.len() > self.config.max_module_bytes {
            return Err(WasmError::ModuleTooLarge {
                size: wasm_bytes.len(),
                max: self.config.max_module_bytes,
            });
        }
        if wasm_bytes.len() < 8 || wasm_bytes.get(..4) != Some(&b"\0asm"[..]) {
            return Err(WasmError::Compile(
                "input is not a wasm binary (missing \\0asm header)".to_owned(),
            ));
        }
        let module = Module::new(&self.engine, wasm_bytes)
            .map_err(|error| WasmError::Compile(bounded(&error.to_string(), MAX_DETAIL_BYTES)))?;
        let uses_memory = validate_imports(&module)?;
        let (has_memory, has_on_load, has_on_tick) = validate_exports(&module, uses_memory)?;
        Ok(WasmSceneModule {
            name,
            module,
            has_memory,
            has_on_load,
            has_on_tick,
        })
    }

    /// Instantiates `module` in a fresh store with fresh memory, tables, globals and fuel.
    ///
    /// A `start` function runs under the limiter and a fresh `fuel_per_hook` budget; the
    /// commands it stages are discarded and a trap or fuel exhaustion fails instantiation.
    pub fn instantiate(&self, module: &WasmSceneModule) -> Result<WasmSceneInstance, WasmError> {
        if !Engine::same(&self.engine, module.module.engine()) {
            return Err(WasmError::Instantiate(
                "module was compiled by a different sandbox engine".to_owned(),
            ));
        }
        let limits = StoreLimitsBuilder::new()
            .memory_size(self.config.max_memory_bytes())
            .table_elements(self.config.max_table_elements as usize)
            .instances(MAX_INSTANCES_PER_STORE)
            .memories(MAX_MEMORIES_PER_INSTANCE)
            .tables(MAX_TABLES_PER_INSTANCE)
            .build();
        let bridge_limits = SceneBridgeLimits {
            max_commands_per_batch: self.config.max_commands_per_hook as usize,
            max_signal_bytes: self.config.max_signal_bytes,
            max_name_bytes: self.config.max_signal_bytes,
        };
        let host_state = HostState {
            limits,
            commands: Vec::new(),
            max_commands: self.config.max_commands_per_hook,
            max_signal_bytes: self.config.max_signal_bytes,
            bridge_limits,
        };
        let mut store = Store::new(&self.engine, host_state);
        store.limiter(|state| &mut state.limits);
        store.set_fuel(self.config.fuel_per_hook).map_err(|error| {
            WasmError::Instantiate(bounded(&error.to_string(), MAX_DETAIL_BYTES))
        })?;
        let instance: Instance = match self
            .linker
            .instantiate_and_start(&mut store, &module.module)
        {
            Ok(instance) => instance,
            Err(error) => return Err(map_instantiate_error(error, self.config.fuel_per_hook)),
        };
        store.data_mut().commands.clear();
        store.set_fuel(self.config.fuel_per_hook).map_err(|error| {
            WasmError::Instantiate(bounded(&error.to_string(), MAX_DETAIL_BYTES))
        })?;
        let on_load = if module.has_on_load {
            Some(
                instance
                    .get_typed_func::<(), ()>(&store, "on_load")
                    .map_err(|error| {
                        WasmError::Instantiate(bounded(&error.to_string(), MAX_DETAIL_BYTES))
                    })?,
            )
        } else {
            None
        };
        let on_tick = if module.has_on_tick {
            Some(
                instance
                    .get_typed_func::<i64, ()>(&store, "on_tick")
                    .map_err(|error| {
                        WasmError::Instantiate(bounded(&error.to_string(), MAX_DETAIL_BYTES))
                    })?,
            )
        } else {
            None
        };
        Ok(WasmSceneInstance {
            store,
            name: module.name.clone(),
            on_load,
            on_tick,
            state: SceneInstanceState::Fresh,
            fuel_per_hook: self.config.fuel_per_hook,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SceneInstanceState {
    Fresh,
    Loaded,
    Disabled,
}

/// One instantiation of a [`WasmSceneModule`].
///
/// Hook semantics match [`crate::WasmInstance`]: `on_load` succeeds at most once
/// (`AlreadyLoaded` on a second call), `on_tick` may be called any number of times, every
/// hook starts with `fuel_per_hook` fuel and an empty command buffer, and the first error
/// discards the call's staged output and disables the instance permanently (`Disabled` on
/// every later call). Output is deterministic: the only inputs are the module bytes, the
/// tick and the configuration.
pub struct WasmSceneInstance {
    store: Store<HostState>,
    name: String,
    on_load: Option<TypedFunc<(), ()>>,
    on_tick: Option<TypedFunc<i64, ()>>,
    state: SceneInstanceState,
    fuel_per_hook: u64,
}

impl WasmSceneInstance {
    /// Module name supplied when the module was loaded.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Alias of [`WasmSceneInstance::name`].
    pub fn module_name(&self) -> &str {
        &self.name
    }

    /// Whether an earlier error disabled this instance.
    pub fn is_disabled(&self) -> bool {
        self.state == SceneInstanceState::Disabled
    }

    /// Fuel left in the store after the most recent hook (or `fuel_per_hook` right after
    /// instantiation).
    pub fn fuel_remaining(&self) -> Result<u64, WasmError> {
        self.store
            .get_fuel()
            .map_err(|error| WasmError::Trap(bounded(&error.to_string(), MAX_DETAIL_BYTES)))
    }

    /// Runs the `on_load` hook once and returns its staged scene commands.
    pub fn on_load(&mut self) -> Result<SceneWasmOutput, WasmError> {
        match self.state {
            SceneInstanceState::Disabled => return Err(WasmError::Disabled),
            SceneInstanceState::Loaded => return Err(WasmError::AlreadyLoaded),
            SceneInstanceState::Fresh => {}
        }
        let Some(func) = self.on_load else {
            self.state = SceneInstanceState::Loaded;
            return Ok(SceneWasmOutput::default());
        };
        if let Err(error) = self.prepare_hook() {
            self.disable();
            return Err(error);
        }
        match func.call(&mut self.store, ()) {
            Ok(()) => {
                self.state = SceneInstanceState::Loaded;
                Ok(self.take_output())
            }
            Err(error) => Err(self.disable_after(error)),
        }
    }

    /// Runs the `on_tick` hook with `tick` and returns its staged scene commands.
    pub fn on_tick(&mut self, tick: i64) -> Result<SceneWasmOutput, WasmError> {
        if self.state == SceneInstanceState::Disabled {
            return Err(WasmError::Disabled);
        }
        let Some(func) = self.on_tick else {
            return Ok(SceneWasmOutput::default());
        };
        if let Err(error) = self.prepare_hook() {
            self.disable();
            return Err(error);
        }
        match func.call(&mut self.store, tick) {
            Ok(()) => Ok(self.take_output()),
            Err(error) => Err(self.disable_after(error)),
        }
    }

    fn prepare_hook(&mut self) -> Result<(), WasmError> {
        self.store.data_mut().commands.clear();
        self.store
            .set_fuel(self.fuel_per_hook)
            .map_err(|error| WasmError::Trap(bounded(&error.to_string(), MAX_DETAIL_BYTES)))
    }

    fn take_output(&mut self) -> SceneWasmOutput {
        let commands = std::mem::take(&mut self.store.data_mut().commands);
        let signals = commands
            .iter()
            .filter_map(|command| match command {
                SceneModCommand::Signal(text) => Some(text.clone()),
                _ => None,
            })
            .collect();
        SceneWasmOutput { commands, signals }
    }

    fn disable(&mut self) {
        self.store.data_mut().commands.clear();
        self.state = SceneInstanceState::Disabled;
    }

    fn disable_after(&mut self, error: wasmi::Error) -> WasmError {
        self.disable();
        map_call_error(error, self.fuel_per_hook)
    }
}

impl fmt::Debug for WasmSceneInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WasmSceneInstance")
            .field("name", &self.name)
            .field("state", &self.state)
            .field("fuel_per_hook", &self.fuel_per_hook)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for WasmSceneModule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WasmSceneModule")
            .field("name", &self.name)
            .field("has_memory", &self.has_memory)
            .field("has_on_load", &self.has_on_load)
            .field("has_on_tick", &self.has_on_tick)
            .finish_non_exhaustive()
    }
}
