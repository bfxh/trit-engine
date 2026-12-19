//! Error type returned by every fallible sandbox operation.

use std::fmt;

/// Maximum number of bytes kept in free-form error detail strings.
pub(crate) const MAX_DETAIL_BYTES: usize = 160;

/// Maximum number of bytes kept when echoing a Wasm import or export name.
pub(crate) const MAX_NAME_BYTES: usize = 96;

/// Everything that can go wrong while loading, instantiating or running a sandboxed module.
///
/// Every variant is plain data (`Clone + Eq`), carries bounded detail text and implements
/// [`fmt::Display`]. A variant that describes a hook trap (`OutOfFuel`, `CommandLimit`,
/// `SignalTooLarge`, `SignalOutOfBounds`, `InvalidArgument`, `InvalidUtf8`, `Trap`) also
/// disables the [`crate::WasmInstance`] it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WasmError {
    /// A [`crate::WasmConfig`] field was zero, above its hard cap, or otherwise invalid.
    InvalidConfig(String),
    /// The module name was empty or longer than `max_module_name_bytes`.
    InvalidName {
        /// Actual name length in bytes.
        len: usize,
        /// Configured maximum in bytes.
        max: usize,
    },
    /// The wasm bytes were larger than `max_module_bytes`.
    ModuleTooLarge {
        /// Actual module size in bytes.
        size: usize,
        /// Configured maximum in bytes.
        max: usize,
    },
    /// `wasmi` rejected the bytes as malformed, invalid or untranslatable Wasm.
    Compile(String),
    /// An import was not one of the five exact `trit` host functions.
    ForbiddenImport {
        /// Import module name (bounded).
        module: String,
        /// Import field name (bounded).
        name: String,
        /// Why the import was rejected.
        reason: String,
    },
    /// A required export was missing or had the wrong type or signature.
    InvalidExport {
        /// Export name.
        name: String,
        /// Why the export was rejected.
        detail: String,
    },
    /// Instantiation or a `start` function failed (resource limit, missing host item,
    /// non-fuel trap in `start`, ...).
    Instantiate(String),
    /// A Wasm trap or host-function trap without a more specific variant occurred.
    Trap(String),
    /// The hook ran out of fuel. Every hook starts with `limit` fuel.
    OutOfFuel {
        /// Configured `fuel_per_hook`.
        limit: u64,
    },
    /// The hook tried to stage more than `max_commands_per_hook` commands.
    CommandLimit {
        /// Configured command limit per hook.
        limit: u32,
    },
    /// `emit_signal` was called with a length above `max_signal_bytes`.
    SignalTooLarge {
        /// Requested length in bytes.
        len: usize,
        /// Configured maximum in bytes.
        max: usize,
    },
    /// `emit_signal` was called with a negative pointer or length, an overflowing range,
    /// or a range outside the exported linear memory.
    SignalOutOfBounds {
        /// Raw pointer argument (bytes from the start of `memory`).
        ptr: i32,
        /// Raw length argument in bytes.
        len: i32,
        /// Current size of the exported linear memory in bytes.
        memory_size: usize,
    },
    /// A host import argument failed validation (zone, body, half extents, mass, box
    /// overflow, ...).
    InvalidArgument(String),
    /// The bytes selected by `emit_signal` were not valid UTF-8.
    InvalidUtf8,
    /// The instance was disabled by an earlier failed hook and cannot run any more hooks.
    Disabled,
    /// `on_load` was already called successfully; it may succeed only once.
    AlreadyLoaded,
}

impl fmt::Display for WasmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(message) => write!(f, "invalid wasm sandbox config: {message}"),
            Self::InvalidName { len, max } => {
                write!(f, "invalid module name: {len} bytes (must be 1..={max})")
            }
            Self::ModuleTooLarge { size, max } => {
                write!(f, "wasm module is {size} bytes, limit is {max}")
            }
            Self::Compile(message) => write!(f, "wasm compile error: {message}"),
            Self::ForbiddenImport {
                module,
                name,
                reason,
            } => write!(f, "forbidden import `{module}`.`{name}`: {reason}"),
            Self::InvalidExport { name, detail } => {
                write!(f, "invalid export `{name}`: {detail}")
            }
            Self::Instantiate(message) => write!(f, "wasm instantiation failed: {message}"),
            Self::Trap(message) => write!(f, "wasm trap: {message}"),
            Self::OutOfFuel { limit } => {
                write!(f, "fuel exhausted (limit {limit} per hook)")
            }
            Self::CommandLimit { limit } => {
                write!(f, "command limit exceeded (limit {limit} per hook)")
            }
            Self::SignalTooLarge { len, max } => {
                write!(f, "signal is {len} bytes, limit is {max}")
            }
            Self::SignalOutOfBounds {
                ptr,
                len,
                memory_size,
            } => write!(
                f,
                "signal range ptr={ptr} len={len} is outside linear memory of {memory_size} bytes"
            ),
            Self::InvalidArgument(message) => write!(f, "invalid host argument: {message}"),
            Self::InvalidUtf8 => f.write_str("signal bytes are not valid UTF-8"),
            Self::Disabled => f.write_str("wasm instance is disabled after an earlier error"),
            Self::AlreadyLoaded => f.write_str("on_load has already been called"),
        }
    }
}

impl std::error::Error for WasmError {}
