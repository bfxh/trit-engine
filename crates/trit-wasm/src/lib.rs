//! Deterministic WebAssembly mod sandbox built on the verified `wasmi` interpreter.
//!
//! The sandbox compiles binary Wasm modules, validates a strict host ABI, instantiates each
//! module in its own isolated store and runs two optional hooks (`on_load`, `on_tick`) that
//! can only stage [`trit_mod::Command`] values. Nothing touches a world, clock, filesystem,
//! network or environment: applying the returned commands is the caller's job.
//!
//! The generic-scene sibling [`WasmSceneSandbox`] keeps the same isolation model, limits
//! and poisoning rules, but validates a separate `trit` import whitelist whose host
//! functions stage [`trit_mod::SceneModCommand`] values for a [`trit_scene::Scene`] (apply
//! the returned [`SceneWasmOutput`] with `trit_mod::apply_scene_commands`). The legacy
//! ABI documented below is unchanged; [`WasmSceneSandbox`] documents the scene ABI.
//!
//! # Host import ABI
//!
//! Only imports from module `"trit"` are accepted, all functions with exact signatures (no
//! results). Every other import (WASI, `env`, unknown names, non-function imports, or
//! signature mismatches) is rejected at [`WasmSandbox::load`] with
//! [`WasmError::ForbiddenImport`]:
//!
//! | Import | Signature | Command |
//! |---|---|---|
//! | `trit.spawn_box` | `(i64 x10, i32) -> ()` = `(zone, cx, cy, cz, hx, hy, hz, vx, vy, vz, mass)` | `Command::SpawnBox` |
//! | `trit.despawn` | `(i64, i64) -> ()` = `(zone, body)` | `Command::Despawn` |
//! | `trit.teleport` | `(i64 x5) -> ()` = `(zone, body, x, y, z)` | `Command::Teleport` |
//! | `trit.set_velocity` | `(i64 x5) -> ()` = `(zone, body, vx, vy, vz)` | `Command::SetVelocity` |
//! | `trit.emit_signal` | `(i32, i32) -> ()` = `(ptr, len)` | `Command::EmitSignal` |
//!
//! `emit_signal` reads `ptr..ptr+len` from the module's exported linear memory named
//! `memory`; if `emit_signal` is imported, that export must exist and be a linear memory.
//! Argument validation: `zone > 0`; `body >= 0`; `mass >= 0` (`i32` to `u32`); every half
//! extent `> 0`; `center ± half` must not overflow `i64`; `ptr >= 0`, `len >= 0`,
//! `len <= max_signal_bytes`, the range must lie inside `memory` and decode as UTF-8.
//! Any violation traps the host call.
//!
//! # Exports
//!
//! - `memory`: optional linear memory; required when `emit_signal` is imported. Non-function
//!   imports are forbidden, so an exported memory is always defined by the module itself.
//! - `on_load`: optional `() -> ()` hook, runs at most once.
//! - `on_tick`: optional `(i64) -> ()` hook, receives the host tick verbatim.
//!
//! An exported hook with the wrong type is rejected at load time with
//! [`WasmError::InvalidExport`]. A missing hook is a no-op that returns no commands.
//!
//! # Limits, fuel and poisoning
//!
//! - Limits come from [`WasmConfig`] (see [`WasmSandboxConfig`]): module bytes, linear memory
//!   pages, table elements, fuel per hook, commands per hook, signal bytes and module name
//!   length. `wasmi`'s store limiter enforces memory/table limits at instantiation and on
//!   `memory.grow` / `table.grow` (denied growth makes `memory.grow` return `-1`).
//! - Every hook starts with `fuel_per_hook` fuel. Running out returns
//!   [`WasmError::OutOfFuel`]. Fuel metering with eager compilation makes fuel consumption
//!   per call deterministic.
//! - More than `max_commands_per_hook` staged commands in one hook traps with
//!   [`WasmError::CommandLimit`].
//! - A `start` function runs at instantiation with the limiter and a fresh fuel budget;
//!   commands it stages are discarded, and if it traps or exhausts fuel instantiation fails.
//! - The first failed hook discards all commands staged by that call and disables the
//!   [`WasmInstance`]; later hook calls return [`WasmError::Disabled`] without executing
//!   Wasm. `on_load` succeeding a second time returns [`WasmError::AlreadyLoaded`].
//!
//! # Not supported
//!
//! No WASI, system calls, threads, shared memory, multi-module linking, host file/network/
//! clock/random access, or cross-instance state sharing. Floating-point Wasm instructions are
//! not forbidden, but no floating-point value ever crosses the host ABI.
//!
//! # Example
//!
//! ```no_run
//! use trit_wasm::{WasmConfig, WasmSandbox};
//!
//! // Empty but valid Wasm binary: `\0asm` magic plus version 1.
//! const WASM: &[u8] = &[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
//! let sandbox = WasmSandbox::new(WasmConfig::default())?;
//! let module = sandbox.load("example", WASM)?;
//! let mut instance = sandbox.instantiate(&module)?;
//! let load_commands = instance.on_load()?;
//! let tick_commands = instance.on_tick(1)?;
//! # let _ = (load_commands, tick_commands);
//! # Ok::<(), trit_wasm::WasmError>(())
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod config;
mod error;
mod sandbox;
mod scene;

pub use config::{
    WasmConfig, WasmSandboxConfig, DEFAULT_FUEL_PER_HOOK, DEFAULT_MAX_COMMANDS_PER_HOOK,
    DEFAULT_MAX_MEMORY_PAGES, DEFAULT_MAX_MODULE_BYTES, DEFAULT_MAX_MODULE_NAME_BYTES,
    DEFAULT_MAX_SIGNAL_BYTES, DEFAULT_MAX_TABLE_ELEMENTS, HARD_MAX_COMMANDS_PER_HOOK,
    HARD_MAX_FUEL_PER_HOOK, HARD_MAX_MEMORY_PAGES, HARD_MAX_MODULE_BYTES,
    HARD_MAX_MODULE_NAME_BYTES, HARD_MAX_SIGNAL_BYTES, HARD_MAX_TABLE_ELEMENTS, WASM_PAGE_BYTES,
};
pub use error::WasmError;
pub use sandbox::{WasmInstance, WasmModule, WasmSandbox};
pub use scene::{SceneWasmOutput, WasmSceneInstance, WasmSceneModule, WasmSceneSandbox};
