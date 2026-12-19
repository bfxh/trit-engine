//! Sandbox resource limits and their validation.

use crate::error::WasmError;

/// WebAssembly linear memory page size in bytes (64 KiB).
pub const WASM_PAGE_BYTES: usize = 65_536;

/// Default maximum wasm module size in bytes (4 MiB).
pub const DEFAULT_MAX_MODULE_BYTES: usize = 4 * 1024 * 1024;
/// Default maximum linear memory size in pages (64 pages = 4 MiB).
pub const DEFAULT_MAX_MEMORY_PAGES: u32 = 64;
/// Default maximum number of elements in one table.
pub const DEFAULT_MAX_TABLE_ELEMENTS: u32 = 1_024;
/// Default fuel granted to each hook call.
pub const DEFAULT_FUEL_PER_HOOK: u64 = 100_000;
/// Default maximum number of commands one hook call may stage.
pub const DEFAULT_MAX_COMMANDS_PER_HOOK: u32 = 1_024;
/// Default maximum signal payload length in bytes.
pub const DEFAULT_MAX_SIGNAL_BYTES: usize = 1_024;
/// Default maximum module name length in bytes.
pub const DEFAULT_MAX_MODULE_NAME_BYTES: usize = 64;

/// Hard upper bound for `max_module_bytes` (64 MiB).
pub const HARD_MAX_MODULE_BYTES: usize = 64 * 1024 * 1024;
/// Hard upper bound for `max_memory_pages` (1024 pages = 64 MiB).
pub const HARD_MAX_MEMORY_PAGES: u32 = 1_024;
/// Hard upper bound for `max_table_elements`.
pub const HARD_MAX_TABLE_ELEMENTS: u32 = 1_048_576;
/// Hard upper bound for `fuel_per_hook`.
pub const HARD_MAX_FUEL_PER_HOOK: u64 = 1_000_000_000;
/// Hard upper bound for `max_commands_per_hook`.
pub const HARD_MAX_COMMANDS_PER_HOOK: u32 = 65_536;
/// Hard upper bound for `max_signal_bytes` (1 MiB).
pub const HARD_MAX_SIGNAL_BYTES: usize = 1_048_576;
/// Hard upper bound for `max_module_name_bytes`.
pub const HARD_MAX_MODULE_NAME_BYTES: usize = 256;

/// Resource limits for a [`crate::WasmSandbox`].
///
/// [`Default`] is always safe and valid: 4 MiB modules, 64 pages (4 MiB) of linear memory
/// per instance, 1024 table elements, 100 000 fuel and 1024 commands per hook, 1024-byte
/// signals and 64-byte module names. Every field must be non-zero and at most its `HARD_MAX_*`
/// bound; [`WasmConfig::validate`] (also called by [`crate::WasmSandbox::new`]) enforces this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmConfig {
    /// Maximum accepted wasm binary size in bytes.
    pub max_module_bytes: usize,
    /// Maximum linear memory size per instance in 64 KiB pages.
    pub max_memory_pages: u32,
    /// Maximum number of elements in one table.
    pub max_table_elements: u32,
    /// Fuel granted at the start of every hook call (and to the `start` function).
    pub fuel_per_hook: u64,
    /// Maximum number of commands one hook call may stage.
    pub max_commands_per_hook: u32,
    /// Maximum `emit_signal` payload length in bytes.
    pub max_signal_bytes: usize,
    /// Maximum module name length in bytes (names must also be non-empty).
    pub max_module_name_bytes: usize,
}

/// Alias for [`WasmConfig`], kept for callers that prefer the longer name.
pub type WasmSandboxConfig = WasmConfig;

impl Default for WasmConfig {
    fn default() -> Self {
        Self {
            max_module_bytes: DEFAULT_MAX_MODULE_BYTES,
            max_memory_pages: DEFAULT_MAX_MEMORY_PAGES,
            max_table_elements: DEFAULT_MAX_TABLE_ELEMENTS,
            fuel_per_hook: DEFAULT_FUEL_PER_HOOK,
            max_commands_per_hook: DEFAULT_MAX_COMMANDS_PER_HOOK,
            max_signal_bytes: DEFAULT_MAX_SIGNAL_BYTES,
            max_module_name_bytes: DEFAULT_MAX_MODULE_NAME_BYTES,
        }
    }
}

impl WasmConfig {
    /// Safe default limits; identical to [`WasmConfig::default`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Maximum linear memory size per instance in bytes (`max_memory_pages * 64 KiB`).
    pub fn max_memory_bytes(&self) -> usize {
        usize::try_from(self.max_memory_pages)
            .unwrap_or(usize::MAX)
            .saturating_mul(WASM_PAGE_BYTES)
    }

    /// Getter for [`WasmConfig::max_module_bytes`].
    pub fn max_module_bytes(&self) -> usize {
        self.max_module_bytes
    }

    /// Getter for [`WasmConfig::max_memory_pages`].
    pub fn max_memory_pages(&self) -> u32 {
        self.max_memory_pages
    }

    /// Getter for [`WasmConfig::max_table_elements`].
    pub fn max_table_elements(&self) -> u32 {
        self.max_table_elements
    }

    /// Getter for [`WasmConfig::fuel_per_hook`].
    pub fn fuel_per_hook(&self) -> u64 {
        self.fuel_per_hook
    }

    /// Getter for [`WasmConfig::max_commands_per_hook`].
    pub fn max_commands_per_hook(&self) -> u32 {
        self.max_commands_per_hook
    }

    /// Getter for [`WasmConfig::max_signal_bytes`].
    pub fn max_signal_bytes(&self) -> usize {
        self.max_signal_bytes
    }

    /// Getter for [`WasmConfig::max_module_name_bytes`].
    pub fn max_module_name_bytes(&self) -> usize {
        self.max_module_name_bytes
    }

    /// Checks that every limit is non-zero and within its hard upper bound.
    ///
    /// Returns [`WasmError::InvalidConfig`] naming the first offending field.
    pub fn validate(&self) -> Result<(), WasmError> {
        check_limit(
            "max_module_bytes",
            u64::try_from(self.max_module_bytes).unwrap_or(u64::MAX),
            HARD_MAX_MODULE_BYTES as u64,
        )?;
        check_limit(
            "max_memory_pages",
            u64::from(self.max_memory_pages),
            u64::from(HARD_MAX_MEMORY_PAGES),
        )?;
        check_limit(
            "max_table_elements",
            u64::from(self.max_table_elements),
            u64::from(HARD_MAX_TABLE_ELEMENTS),
        )?;
        check_limit("fuel_per_hook", self.fuel_per_hook, HARD_MAX_FUEL_PER_HOOK)?;
        check_limit(
            "max_commands_per_hook",
            u64::from(self.max_commands_per_hook),
            u64::from(HARD_MAX_COMMANDS_PER_HOOK),
        )?;
        check_limit(
            "max_signal_bytes",
            u64::try_from(self.max_signal_bytes).unwrap_or(u64::MAX),
            HARD_MAX_SIGNAL_BYTES as u64,
        )?;
        check_limit(
            "max_module_name_bytes",
            u64::try_from(self.max_module_name_bytes).unwrap_or(u64::MAX),
            HARD_MAX_MODULE_NAME_BYTES as u64,
        )?;
        Ok(())
    }
}

fn check_limit(name: &'static str, value: u64, hard_max: u64) -> Result<(), WasmError> {
    if value == 0 {
        return Err(WasmError::InvalidConfig(format!(
            "{name} must be at least 1"
        )));
    }
    if value > hard_max {
        return Err(WasmError::InvalidConfig(format!(
            "{name} = {value} exceeds the hard limit {hard_max}"
        )));
    }
    Ok(())
}
