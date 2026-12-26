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

mod host;
mod host_fns;
mod module;
mod validate;

pub use self::host::SceneWasmOutput;
use self::host::*;
use self::host_fns::*;
pub use self::module::{WasmSceneInstance, WasmSceneModule, WasmSceneSandbox};
use self::validate::*;
