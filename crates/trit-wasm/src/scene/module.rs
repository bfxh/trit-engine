//! `WasmSceneModule`, `WasmSceneSandbox`, `WasmSceneInstance` and their impls.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

/// A validated, compiled scene WebAssembly module owned by a [`WasmSceneSandbox`].
pub struct WasmSceneModule {
    pub(super) name: String,
    pub(super) module: Module,
    pub(super) has_memory: bool,
    pub(super) has_on_load: bool,
    pub(super) has_on_tick: bool,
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
    pub(super) engine: Engine,
    pub(super) config: WasmConfig,
    pub(super) linker: Linker<HostState>,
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
pub(super) enum SceneInstanceState {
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
    pub(super) store: Store<HostState>,
    pub(super) name: String,
    pub(super) on_load: Option<TypedFunc<(), ()>>,
    pub(super) on_tick: Option<TypedFunc<i64, ()>>,
    pub(super) state: SceneInstanceState,
    pub(super) fuel_per_hook: u64,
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

    pub(super) fn prepare_hook(&mut self) -> Result<(), WasmError> {
        self.store.data_mut().commands.clear();
        self.store
            .set_fuel(self.fuel_per_hook)
            .map_err(|error| WasmError::Trap(bounded(&error.to_string(), MAX_DETAIL_BYTES)))
    }

    pub(super) fn take_output(&mut self) -> SceneWasmOutput {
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

    pub(super) fn disable(&mut self) {
        self.store.data_mut().commands.clear();
        self.state = SceneInstanceState::Disabled;
    }

    pub(super) fn disable_after(&mut self, error: wasmi::Error) -> WasmError {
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
