//! The sandbox, its compiled modules and its instantiated modules.
//!
//! All WebAssembly decoding, validation, translation and execution is delegated to the
//! [`wasmi`] interpreter. This module only adds:
//!
//! - a strict import/export ABI (`trit` host functions only, exact signatures);
//! - staged [`Command`] values in host state, bounded per hook;
//! - a [`wasmi::Store`] limiter for linear memory and table growth plus instance counts;
//! - fuel metering with a fresh per-hook budget;
//! - poisoning: the first trap or failed host call disables the instance for good.
//!
//! No host function touches a world or any other external state: it only appends to
//! `HostState::commands`, and those commands are handed to the caller only when the hook
//! returns normally.

use std::fmt;

use trit_mod::Command;
use wasmi::{
    Caller, CompilationMode, Config, Engine, Extern, ExternType, FuncType, Instance, Linker,
    Module, Store, StoreLimits, StoreLimitsBuilder, TrapCode, TypedFunc, ValType,
};

use crate::config::WasmConfig;
use crate::error::{WasmError, MAX_DETAIL_BYTES, MAX_NAME_BYTES};

/// The only module name accepted for imports.
const HOST_MODULE: &str = "trit";

/// Maximum number of tables one instance may create.
const MAX_TABLES_PER_INSTANCE: usize = 4;
/// Maximum number of linear memories one instance may create.
const MAX_MEMORIES_PER_INSTANCE: usize = 1;
/// Maximum number of instances one store may create (one per `WasmInstance`).
const MAX_INSTANCES_PER_STORE: usize = 1;

/// Exact parameter types of `trit.spawn_box` (10 x `i64`, then `i32` mass).
const SIG_SPAWN_BOX: &[ValType] = &[
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I32,
];
/// Exact parameter types of `trit.despawn`.
const SIG_DESPAWN: &[ValType] = &[ValType::I64, ValType::I64];
/// Exact parameter types of `trit.teleport`.
const SIG_TELEPORT: &[ValType] = &[
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
];
/// Exact parameter types of `trit.set_velocity`.
const SIG_SET_VELOCITY: &[ValType] = &[
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
];
/// Exact parameter types of `trit.emit_signal`.
const SIG_EMIT_SIGNAL: &[ValType] = &[ValType::I32, ValType::I32];

/// Returns the expected parameter types and a human-readable signature for a host import.
fn import_spec(name: &str) -> Option<(&'static [ValType], &'static str)> {
    match name {
        "spawn_box" => Some((
            SIG_SPAWN_BOX,
            "(i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i32) -> ()",
        )),
        "despawn" => Some((SIG_DESPAWN, "(i64, i64) -> ()")),
        "teleport" => Some((SIG_TELEPORT, "(i64, i64, i64, i64, i64) -> ()")),
        "set_velocity" => Some((SIG_SET_VELOCITY, "(i64, i64, i64, i64, i64) -> ()")),
        "emit_signal" => Some((SIG_EMIT_SIGNAL, "(i32, i32) -> ()")),
        _ => None,
    }
}

/// Truncates `text` to at most `max_bytes` bytes on a character boundary, adding `...`
/// when anything was removed.
pub(crate) fn bounded(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + 3);
    out.push_str(text.get(..end).unwrap_or(""));
    out.push_str("...");
    out
}

/// A structured trap raised by one of the host functions.
///
/// It travels through `wasmi` as a boxed host error and is downcast back into
/// [`WasmError`] when the hook call returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostTrap(pub(crate) WasmError);

impl fmt::Display for HostTrap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for HostTrap {}

impl wasmi::errors::HostError for HostTrap {}

/// Per-store host state. One store (and therefore one `HostState`) exists per
/// [`WasmInstance`], so instances of the same [`WasmModule`] never share state.
struct HostState {
    /// Resource limiter installed on the store (mirrors the sandbox config).
    limits: StoreLimits,
    /// Commands staged by the hook that is currently running.
    commands: Vec<Command>,
    /// Maximum number of staged commands per hook.
    max_commands: u32,
    /// Maximum signal payload length in bytes.
    max_signal_bytes: usize,
}

pub(crate) fn host_error(error: WasmError) -> wasmi::Error {
    wasmi::Error::host(HostTrap(error))
}

fn stage_command(state: &mut HostState, command: Command) -> Result<(), WasmError> {
    if state.commands.len() as u64 >= u64::from(state.max_commands) {
        return Err(WasmError::CommandLimit {
            limit: state.max_commands,
        });
    }
    state.commands.push(command);
    Ok(())
}

fn zone_arg(zone: i64) -> Result<u64, WasmError> {
    if zone <= 0 {
        return Err(WasmError::InvalidArgument(format!(
            "zone must be > 0, got {zone}"
        )));
    }
    Ok(zone as u64)
}

fn body_arg(body: i64) -> Result<u64, WasmError> {
    if body < 0 {
        return Err(WasmError::InvalidArgument(format!(
            "body id must be >= 0, got {body}"
        )));
    }
    Ok(body as u64)
}

fn mass_arg(mass: i32) -> Result<u32, WasmError> {
    u32::try_from(mass)
        .map_err(|_| WasmError::InvalidArgument(format!("mass must be >= 0, got {mass}")))
}

/// Validates a box: every half extent is strictly positive and `center ± half` fits in `i64`
/// on every axis.
fn check_box(center: [i64; 3], half: [i64; 3]) -> Result<(), WasmError> {
    for (axis, extent) in half.iter().enumerate() {
        if *extent <= 0 {
            return Err(WasmError::InvalidArgument(format!(
                "half extent on axis {axis} must be > 0, got {extent}"
            )));
        }
    }
    for (axis, (c, h)) in center.iter().zip(half.iter()).enumerate() {
        if c.checked_add(*h).is_none() || c.checked_sub(*h).is_none() {
            return Err(WasmError::InvalidArgument(format!(
                "center +/- half overflows i64 on axis {axis} (center {c}, half {h})"
            )));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn host_spawn_box(
    state: &mut HostState,
    zone: i64,
    cx: i64,
    cy: i64,
    cz: i64,
    hx: i64,
    hy: i64,
    hz: i64,
    vx: i64,
    vy: i64,
    vz: i64,
    mass: i32,
) -> Result<(), WasmError> {
    let zone = zone_arg(zone)?;
    let center = [cx, cy, cz];
    let half = [hx, hy, hz];
    check_box(center, half)?;
    let mass = mass_arg(mass)?;
    stage_command(
        state,
        Command::SpawnBox {
            zone,
            center_mm: center,
            half_mm: half,
            velocity_mm_s: [vx, vy, vz],
            mass,
        },
    )
}

fn host_despawn(state: &mut HostState, zone: i64, body: i64) -> Result<(), WasmError> {
    let zone = zone_arg(zone)?;
    let body = body_arg(body)?;
    stage_command(state, Command::Despawn { zone, body })
}

fn host_teleport(
    state: &mut HostState,
    zone: i64,
    body: i64,
    x: i64,
    y: i64,
    z: i64,
) -> Result<(), WasmError> {
    let zone = zone_arg(zone)?;
    let body = body_arg(body)?;
    stage_command(
        state,
        Command::Teleport {
            zone,
            body,
            center_mm: [x, y, z],
        },
    )
}

fn host_set_velocity(
    state: &mut HostState,
    zone: i64,
    body: i64,
    vx: i64,
    vy: i64,
    vz: i64,
) -> Result<(), WasmError> {
    let zone = zone_arg(zone)?;
    let body = body_arg(body)?;
    stage_command(
        state,
        Command::SetVelocity {
            zone,
            body,
            velocity_mm_s: [vx, vy, vz],
        },
    )
}

/// Reads a bounded UTF-8 byte range from the exported `memory` and stages `EmitSignal`.
///
/// Checks, in order: the exported memory exists; `ptr` and `len` are non-negative;
/// `len <= max_signal_bytes`; `ptr + len` does not overflow and ends inside the current
/// linear memory; the bytes are valid UTF-8; the per-hook command budget has room.
fn host_emit_signal(
    caller: &mut Caller<'_, HostState>,
    ptr: i32,
    len: i32,
) -> Result<(), WasmError> {
    let memory = match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => memory,
        _ => {
            return Err(WasmError::InvalidArgument(
                "emit_signal requires an exported linear memory named `memory`".to_owned(),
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
    let text = {
        let data = memory.data(&caller);
        let bytes = data.get(start..end).ok_or_else(out_of_bounds)?;
        std::str::from_utf8(bytes)
            .map_err(|_| WasmError::InvalidUtf8)?
            .to_owned()
    };
    stage_command(caller.data_mut(), Command::EmitSignal(text))
}

/// Checks that `ty` has exactly the given parameters and no results.
fn func_matches(ty: &FuncType, params: &[ValType]) -> bool {
    ty.params() == params && ty.results().is_empty()
}

/// Static check of every import: only the five `trit` functions with exact signatures.
///
/// Returns `true` when `trit.emit_signal` is imported (and therefore an exported `memory`
/// is required).
fn validate_imports(module: &Module) -> Result<bool, WasmError> {
    let mut uses_emit_signal = false;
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
        let Some((params, signature)) = import_spec(field) else {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason:
                    "unknown import; only the five documented `trit` host functions are allowed"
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
        if func.params() != params || !func.results().is_empty() {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason: format!("signature mismatch; expected {signature}"),
            });
        }
        if field == "emit_signal" {
            uses_emit_signal = true;
        }
    }
    Ok(uses_emit_signal)
}

/// Static check of the exports this sandbox understands.
///
/// - `memory`: if exported it must be a linear memory; it must be exported when
///   `emit_signal` is imported. Non-function imports are rejected by
///   [`validate_imports`], so an exported `memory` is always defined by this module.
/// - `on_load`: optional, must be a function `() -> ()`.
/// - `on_tick`: optional, must be a function `(i64) -> ()`.
///
/// Returns `(has_memory, has_on_load, has_on_tick)`.
fn validate_exports(
    module: &Module,
    uses_emit_signal: bool,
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
    if uses_emit_signal && !has_memory {
        return Err(WasmError::InvalidExport {
            name: "memory".to_owned(),
            detail: "export `memory` is required when `emit_signal` is imported".to_owned(),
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

/// A validated, compiled WebAssembly module owned by a [`WasmSandbox`].
///
/// Loading checks the import/export ABI once; the compiled module can then be instantiated
/// any number of times. Every instantiation gets its own `wasmi` store, linear memory,
/// tables, globals and staged command buffer, so instances never share mutable state.
pub struct WasmModule {
    name: String,
    module: Module,
    has_memory: bool,
    has_on_load: bool,
    has_on_tick: bool,
}

impl WasmModule {
    /// Module name supplied to [`WasmSandbox::load`].
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the module exports a hook `on_load: () -> ()`.
    pub fn has_on_load(&self) -> bool {
        self.has_on_load
    }

    /// Whether the module exports a hook `on_tick: (i64) -> ()`.
    pub fn has_on_tick(&self) -> bool {
        self.has_on_tick
    }

    /// Whether the module exports a linear memory named `memory`.
    pub fn has_memory(&self) -> bool {
        self.has_memory
    }
}

/// Compiles, validates and instantiates bounded WebAssembly modules.
///
/// The sandbox owns one `wasmi::Engine` configured with fuel metering and eager
/// compilation, plus the sandbox limits. It is cheap to keep around and can load many
/// modules and instantiate each of them repeatedly.
pub struct WasmSandbox {
    engine: Engine,
    config: WasmConfig,
    linker: Linker<HostState>,
}

impl WasmSandbox {
    /// Creates a sandbox after validating `config`.
    ///
    /// Returns [`WasmError::InvalidConfig`] if any limit is zero or above its hard cap.
    pub fn new(config: WasmConfig) -> Result<Self, WasmError> {
        config.validate()?;
        let mut wasmi_config = Config::default();
        // Deterministic per-instruction fuel accounting; eager translation means no fuel is
        // spent on lazy compilation during hook calls, so identical calls cost identical fuel.
        wasmi_config.consume_fuel(true);
        wasmi_config.compilation_mode(CompilationMode::Eager);
        // `start` functions are allowed, but they run under the store limiter and with a
        // fresh `fuel_per_hook` budget; a trapping or exhausting `start` fails instantiation.
        wasmi_config.allow_start_fn(true);
        let engine = Engine::new(&wasmi_config);

        let mut linker: Linker<HostState> = Linker::new(&engine);
        let link_error = |error: wasmi::errors::LinkerError| {
            WasmError::InvalidConfig(format!(
                "failed to define host import: {}",
                bounded(&error.to_string(), MAX_DETAIL_BYTES)
            ))
        };
        linker
            .func_wrap(
                HOST_MODULE,
                "spawn_box",
                |mut caller: Caller<'_, HostState>,
                 zone: i64,
                 cx: i64,
                 cy: i64,
                 cz: i64,
                 hx: i64,
                 hy: i64,
                 hz: i64,
                 vx: i64,
                 vy: i64,
                 vz: i64,
                 mass: i32|
                 -> Result<(), wasmi::Error> {
                    host_spawn_box(
                        caller.data_mut(),
                        zone,
                        cx,
                        cy,
                        cz,
                        hx,
                        hy,
                        hz,
                        vx,
                        vy,
                        vz,
                        mass,
                    )
                    .map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "despawn",
                |mut caller: Caller<'_, HostState>,
                 zone: i64,
                 body: i64|
                 -> Result<(), wasmi::Error> {
                    host_despawn(caller.data_mut(), zone, body).map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "teleport",
                |mut caller: Caller<'_, HostState>,
                 zone: i64,
                 body: i64,
                 x: i64,
                 y: i64,
                 z: i64|
                 -> Result<(), wasmi::Error> {
                    host_teleport(caller.data_mut(), zone, body, x, y, z).map_err(host_error)
                },
            )
            .map_err(link_error)?;
        linker
            .func_wrap(
                HOST_MODULE,
                "set_velocity",
                |mut caller: Caller<'_, HostState>,
                 zone: i64,
                 body: i64,
                 vx: i64,
                 vy: i64,
                 vz: i64|
                 -> Result<(), wasmi::Error> {
                    host_set_velocity(caller.data_mut(), zone, body, vx, vy, vz).map_err(host_error)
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
    /// Steps: module name length (`1..=max_module_name_bytes`), binary size
    /// (`<= max_module_bytes`), binary header, `wasmi` compilation and validation, strict
    /// import whitelist, and export validation. Any failure returns a [`WasmError`] without
    /// affecting the sandbox. The input must be binary WebAssembly (magic `\0asm`); WAT text
    /// is not accepted.
    pub fn load(
        &self,
        name: impl Into<String>,
        wasm_bytes: &[u8],
    ) -> Result<WasmModule, WasmError> {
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
        let uses_emit_signal = validate_imports(&module)?;
        let (has_memory, has_on_load, has_on_tick) = validate_exports(&module, uses_emit_signal)?;
        Ok(WasmModule {
            name,
            module,
            has_memory,
            has_on_load,
            has_on_tick,
        })
    }

    /// Instantiates `module` in a fresh store with fresh memory, tables, globals and fuel.
    ///
    /// The store limiter rejects linear memories larger than `max_memory_pages` pages
    /// (both at instantiation and on `memory.grow`, where Wasm receives `-1`), tables with
    /// more than `max_table_elements` elements, and extra memories/tables/instances. A
    /// module compiled by a different sandbox's engine is rejected with
    /// [`WasmError::Instantiate`] instead of panicking.
    ///
    /// A `start` function runs here with `fuel_per_hook` fuel and the limiter installed;
    /// commands it emits are discarded, and if it traps or runs out of fuel instantiation
    /// fails with the corresponding error. On success the fuel budget and staged commands
    /// are reset so the instance starts clean for `on_load`.
    pub fn instantiate(&self, module: &WasmModule) -> Result<WasmInstance, WasmError> {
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
        let host_state = HostState {
            limits,
            commands: Vec::new(),
            max_commands: self.config.max_commands_per_hook,
            max_signal_bytes: self.config.max_signal_bytes,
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
        // A `start` function is not a hook: anything it staged is dropped.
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
        Ok(WasmInstance {
            store,
            name: module.name.clone(),
            on_load,
            on_tick,
            state: InstanceState::Fresh,
            fuel_per_hook: self.config.fuel_per_hook,
        })
    }
}

/// Lifecycle state of a [`WasmInstance`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstanceState {
    /// Neither `on_load` has succeeded nor has any hook failed.
    Fresh,
    /// `on_load` succeeded once; `on_tick` may run any number of times.
    Loaded,
    /// A hook failed (trap, out of fuel, host error); no hook will run again.
    Disabled,
}

/// One instantiation of a [`WasmModule`]: an isolated store, linear memory, tables, globals
/// and hook handles.
///
/// # Hook semantics
///
/// - `on_load` may succeed at most once. A module without `on_load` treats the first call
///   as a no-op returning no commands and still counts it as loaded; a second call returns
///   [`WasmError::AlreadyLoaded`].
/// - `on_tick(tick)` may be called any number of times while the instance is not disabled,
///   including before `on_load`. A module without `on_tick` treats every call as a no-op
///   returning no commands.
/// - Every hook call starts with `fuel_per_hook` fuel and an empty command buffer. On
///   success the returned `Vec` holds exactly the commands staged during that call, in call
///   order; nothing is retained for the next call.
/// - Any error (out of fuel, Wasm trap, invalid host argument, command limit, bad signal,
///   missing/too-large memory range) discards all commands staged by that call and disables
///   the instance permanently: every later `on_load`/`on_tick` returns [`WasmError::Disabled`].
///
/// The instance is fully deterministic: no wall clock, randomness, environment, filesystem or
/// network is reachable from Wasm. The only inputs are the module bytes, the tick value and
/// the fuel/limit configuration.
pub struct WasmInstance {
    store: Store<HostState>,
    name: String,
    on_load: Option<TypedFunc<(), ()>>,
    on_tick: Option<TypedFunc<i64, ()>>,
    state: InstanceState,
    fuel_per_hook: u64,
}

impl WasmInstance {
    /// Module name supplied when the module was loaded.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Alias of [`WasmInstance::name`].
    pub fn module_name(&self) -> &str {
        &self.name
    }

    /// Whether an earlier error disabled this instance.
    pub fn is_disabled(&self) -> bool {
        self.state == InstanceState::Disabled
    }

    /// Fuel left in the store after the most recent hook (or `fuel_per_hook` right after
    /// instantiation).
    pub fn fuel_remaining(&self) -> Result<u64, WasmError> {
        self.store
            .get_fuel()
            .map_err(|error| WasmError::Trap(bounded(&error.to_string(), MAX_DETAIL_BYTES)))
    }

    /// Runs the `on_load` hook once.
    ///
    /// Returns the hook's commands, or an empty `Vec` when the module has no `on_load`
    /// export (still marking the load as consumed). A second call after a successful first
    /// call returns [`WasmError::AlreadyLoaded`]. If the hook traps or fails validation the
    /// instance becomes disabled, all commands from this call are dropped, and the specific
    /// [`WasmError`] is returned; later calls return [`WasmError::Disabled`].
    pub fn on_load(&mut self) -> Result<Vec<Command>, WasmError> {
        match self.state {
            InstanceState::Disabled => return Err(WasmError::Disabled),
            InstanceState::Loaded => return Err(WasmError::AlreadyLoaded),
            InstanceState::Fresh => {}
        }
        let Some(func) = self.on_load else {
            self.state = InstanceState::Loaded;
            return Ok(Vec::new());
        };
        if let Err(error) = self.prepare_hook() {
            self.disable();
            return Err(error);
        }
        match func.call(&mut self.store, ()) {
            Ok(()) => {
                self.state = InstanceState::Loaded;
                Ok(self.take_commands())
            }
            Err(error) => Err(self.disable_after(error)),
        }
    }

    /// Runs the `on_tick` hook with `tick`, which may be any `i64`.
    ///
    /// Returns the hook's commands, or an empty `Vec` when the module has no `on_tick`
    /// export (a no-op that does not touch fuel or state). On any trap or host validation
    /// failure the staged commands are dropped, the instance becomes disabled, and the
    /// specific [`WasmError`] is returned; later calls return [`WasmError::Disabled`].
    pub fn on_tick(&mut self, tick: i64) -> Result<Vec<Command>, WasmError> {
        if self.state == InstanceState::Disabled {
            return Err(WasmError::Disabled);
        }
        let Some(func) = self.on_tick else {
            return Ok(Vec::new());
        };
        if let Err(error) = self.prepare_hook() {
            self.disable();
            return Err(error);
        }
        match func.call(&mut self.store, tick) {
            Ok(()) => Ok(self.take_commands()),
            Err(error) => Err(self.disable_after(error)),
        }
    }

    /// Clears staged commands and resets fuel for a new hook call.
    fn prepare_hook(&mut self) -> Result<(), WasmError> {
        self.store.data_mut().commands.clear();
        self.store
            .set_fuel(self.fuel_per_hook)
            .map_err(|error| WasmError::Trap(bounded(&error.to_string(), MAX_DETAIL_BYTES)))
    }

    /// Moves the commands staged by the hook that just succeeded to the caller.
    fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.store.data_mut().commands)
    }

    /// Disables the instance without an associated error.
    fn disable(&mut self) {
        self.store.data_mut().commands.clear();
        self.state = InstanceState::Disabled;
    }

    /// Drops staged commands, disables the instance and maps the Wasm error.
    fn disable_after(&mut self, error: wasmi::Error) -> WasmError {
        self.disable();
        map_call_error(error, self.fuel_per_hook)
    }
}

/// Maps a Wasm error raised while calling a hook to a [`WasmError`].
pub(crate) fn map_call_error(error: wasmi::Error, fuel_limit: u64) -> WasmError {
    if error.as_trap_code() == Some(TrapCode::OutOfFuel) {
        return WasmError::OutOfFuel { limit: fuel_limit };
    }
    if let Some(trap) = error.downcast_ref::<HostTrap>() {
        return trap.0.clone();
    }
    WasmError::Trap(bounded(&error.to_string(), MAX_DETAIL_BYTES))
}

/// Maps a Wasm error raised while instantiating (including a trapping `start` function).
pub(crate) fn map_instantiate_error(error: wasmi::Error, fuel_limit: u64) -> WasmError {
    if error.as_trap_code() == Some(TrapCode::OutOfFuel) {
        return WasmError::OutOfFuel { limit: fuel_limit };
    }
    if let Some(trap) = error.downcast_ref::<HostTrap>() {
        return trap.0.clone();
    }
    WasmError::Instantiate(bounded(&error.to_string(), MAX_DETAIL_BYTES))
}
