//! Host config, diagnostics, load error and fingerprint records.
//!
//! Split out of `host.rs` in round 107; same code, own module.

use super::*;

/// Host configuration: provided API version, capability allowlist and budgets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostConfig {
    /// API version this host provides.
    pub api: ApiVersion,
    /// Capabilities a mod may declare (read or write); anything else is denied at load.
    pub allow_capabilities: BTreeSet<String>,
    /// Compile-time and runtime budgets.
    pub budgets: Budgets,
}

impl HostConfig {
    /// Configuration with the given API version, an empty capability allowlist and default
    /// budgets.
    pub fn new(api: ApiVersion) -> Self {
        Self {
            api,
            allow_capabilities: BTreeSet::new(),
            budgets: Budgets::default(),
        }
    }

    /// Add one allowed capability.
    pub fn allow(mut self, capability: &str) -> Self {
        self.allow_capabilities.insert(capability.to_owned());
        self
    }

    /// Replace the budgets.
    pub fn with_budgets(mut self, budgets: Budgets) -> Self {
        self.budgets = budgets;
        self
    }
}

impl Default for HostConfig {
    fn default() -> Self {
        Self::new(ApiVersion::new(1, 0, 0))
    }
}

/// Diagnostic codes produced at load time and at run time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiagCode {
    /// The mod root directory could not be read.
    ScanFailed,
    /// `mod.toml` could not be read, was too large or was not UTF-8.
    ManifestRead,
    /// `mod.toml` failed parsing or semantic validation.
    ManifestInvalid,
    /// An entry path escaped the mod directory, was missing or was not a regular file.
    EntryPath,
    /// Two packages declare the same mod id.
    DuplicateId,
    /// The manifest kind is not hostable (only `script` is).
    UnsupportedKind,
    /// The declared API range does not accept the host API version.
    ApiIncompatible,
    /// A declared read/write capability is not in the host allowlist.
    CapabilityDenied,
    /// A required dependency is not loaded.
    MissingDependency,
    /// A loaded dependency does not satisfy the declared version constraint.
    VersionMismatch,
    /// The dependency graph contains a cycle.
    Cycle,
    /// An active mod matches a declared conflict.
    Conflict,
    /// The script failed to compile.
    ScriptCompile,
    /// Runtime trap: division or remainder by zero.
    DivisionByZero,
    /// Runtime trap: checked integer arithmetic overflowed.
    Overflow,
    /// Runtime trap: per-hook instruction budget exhausted.
    InstructionBudget,
    /// Runtime trap: operand stack depth limit exceeded.
    StackBudget,
    /// Runtime trap: per-hook command budget exceeded.
    CommandBudget,
    /// Runtime trap: pending command queue limit exceeded.
    QueueBudget,
    /// Runtime trap: operand type mismatch.
    TypeError,
    /// Runtime trap: variable read before initialization.
    UninitializedVariable,
    /// Runtime trap: invalid emit command argument.
    InvalidCommand,
    /// Runtime trap: tick does not fit in `i64`.
    TickOverflow,
    /// Defensive: corrupt bytecode or script state.
    RuntimeCorrupt,
}

impl DiagCode {
    /// Stable lowercase name used in diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ScanFailed => "scan_failed",
            Self::ManifestRead => "manifest_read",
            Self::ManifestInvalid => "manifest_invalid",
            Self::EntryPath => "entry_path",
            Self::DuplicateId => "duplicate_id",
            Self::UnsupportedKind => "unsupported_kind",
            Self::ApiIncompatible => "api_incompatible",
            Self::CapabilityDenied => "capability_denied",
            Self::MissingDependency => "missing_dependency",
            Self::VersionMismatch => "version_mismatch",
            Self::Cycle => "cycle",
            Self::Conflict => "conflict",
            Self::ScriptCompile => "script_compile",
            Self::DivisionByZero => "division_by_zero",
            Self::Overflow => "overflow",
            Self::InstructionBudget => "instruction_budget",
            Self::StackBudget => "stack_budget",
            Self::CommandBudget => "command_budget",
            Self::QueueBudget => "queue_budget",
            Self::TypeError => "type_error",
            Self::UninitializedVariable => "uninitialized_variable",
            Self::InvalidCommand => "invalid_command",
            Self::TickOverflow => "tick_overflow",
            Self::RuntimeCorrupt => "runtime_corrupt",
        }
    }

    pub(crate) fn from_runtime(error: &RuntimeError) -> Self {
        match error {
            RuntimeError::InstructionBudget { .. } => Self::InstructionBudget,
            RuntimeError::StackOverflow { .. } => Self::StackBudget,
            RuntimeError::CommandBudget { .. } => Self::CommandBudget,
            RuntimeError::DivisionByZero => Self::DivisionByZero,
            RuntimeError::Overflow => Self::Overflow,
            RuntimeError::TypeMismatch { .. } => Self::TypeError,
            RuntimeError::UninitializedVariable(_) => Self::UninitializedVariable,
            RuntimeError::InvalidArgument(_) => Self::InvalidCommand,
            RuntimeError::TickOverflow => Self::TickOverflow,
            RuntimeError::StackUnderflow | RuntimeError::Corrupt(_) => Self::RuntimeCorrupt,
        }
    }
}

impl fmt::Display for DiagCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A load-time or run-time diagnostic. `mod_id` is `None` for host-level problems.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Diagnostic {
    /// Mod the diagnostic belongs to, when known.
    pub mod_id: Option<ModId>,
    /// Machine-readable code.
    pub code: DiagCode,
    /// Human-readable detail.
    pub message: String,
}

impl Diagnostic {
    /// Build a diagnostic.
    pub fn new(mod_id: Option<ModId>, code: DiagCode, message: impl Into<String>) -> Self {
        Self {
            mod_id,
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.mod_id {
            Some(id) => write!(f, "{id}: [{}] {}", self.code, self.message),
            None => write!(f, "<host>: [{}] {}", self.code, self.message),
        }
    }
}

/// Failed load: one or more diagnostics, sorted deterministically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError {
    /// All problems found, sorted by `(mod_id, code, message)`.
    pub diagnostics: Vec<Diagnostic>,
}

impl LoadError {
    pub(crate) fn from(mut diagnostics: Vec<Diagnostic>) -> Self {
        diagnostics.sort();
        diagnostics.dedup();
        Self { diagnostics }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "mod load failed ({} problem(s)):",
            self.diagnostics.len()
        )?;
        for (index, diagnostic) in self.diagnostics.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            write!(f, "  {diagnostic}")?;
        }
        Ok(())
    }
}

impl std::error::Error for LoadError {}

/// Deterministic, non-cryptographic 128-bit fingerprint (FNV-1a with a 128-bit state).
///
/// It covers the canonical manifest fields (id, version, kind, api, side, authority,
/// determinism, load phase, entry paths, dependencies, optional dependencies, conflicts,
/// read/write capabilities) and the script source bytes. It is for detecting differences
/// between a server and a client, not for authentication or integrity against attackers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint(pub(super) u128);

impl Fingerprint {
    /// 32 lowercase hex digits.
    pub fn to_hex(self) -> String {
        format!("{:032x}", self.0)
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}
