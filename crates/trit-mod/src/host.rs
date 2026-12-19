//! Mod host: directory scan, governance checks, stable load order, fingerprints and
//! bounded command emission.
//!
//! What this host is: an in-process governance gate (manifest, dependencies, conflicts,
//! cycles, API range, capability allowlist, entry containment) plus a deterministic script
//! runner that only produces a sorted command queue. It never holds a mutable world.
//! Governance failures reject the load; script compile errors and runtime traps disable only
//! the offending mod and are reported through [`ModHost::diagnostics`].
//!
//! What it is not: no WASM engine, no native loading, no encryption or signatures (the
//! fingerprint is a deterministic non-cryptographic digest), and the capability allowlist is
//! admission control rather than a security sandbox. Entry containment canonicalizes paths
//! once; it does not defend against a concurrent untrusted writer swapping files afterwards.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use trit_kernel::Tick;

use crate::manifest::{
    parse_manifest, ApiVersion, Authority, Capabilities, Determinism, Kind, LoadPhase, Manifest,
    ManifestError, ModId, Side, Version,
};
use crate::script::{Budgets, Command, Hook, RuntimeError, Script, ScriptState, Value};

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
pub struct Fingerprint(u128);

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

const FNV128_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

fn fnv_feed(hash: &mut u128, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u128::from(*byte);
        *hash = hash.wrapping_mul(FNV128_PRIME);
    }
}

fn fnv_str(hash: &mut u128, text: &str) {
    fnv_feed(hash, &(text.len() as u64).to_le_bytes());
    fnv_feed(hash, text.as_bytes());
}

fn fnv_opt_str(hash: &mut u128, text: Option<&str>) {
    match text {
        Some(text) => {
            fnv_feed(hash, &[1]);
            fnv_str(hash, text);
        }
        None => fnv_feed(hash, &[0]),
    }
}

fn compute_fingerprint(manifest: &Manifest, script_source: &[u8]) -> Fingerprint {
    let mut hash = FNV128_OFFSET;
    fnv_str(&mut hash, manifest.id.as_str());
    fnv_str(&mut hash, &manifest.version.to_string());
    fnv_str(&mut hash, manifest.kind.as_str());
    fnv_str(&mut hash, &manifest.api.to_string());
    fnv_str(&mut hash, manifest.side.as_str());
    fnv_str(&mut hash, manifest.authority.as_str());
    fnv_str(&mut hash, manifest.determinism.as_str());
    fnv_str(&mut hash, manifest.load_phase.as_str());
    fnv_opt_str(&mut hash, manifest.entry.script.as_deref());
    fnv_opt_str(&mut hash, manifest.entry.data.as_deref());
    for table in [
        &manifest.dependencies,
        &manifest.optional,
        &manifest.conflicts,
    ] {
        fnv_feed(&mut hash, &(table.len() as u64).to_le_bytes());
        for (id, req) in table {
            fnv_str(&mut hash, id.as_str());
            fnv_str(&mut hash, &req.to_string());
        }
    }
    for set in [&manifest.capabilities.read, &manifest.capabilities.write] {
        fnv_feed(&mut hash, &(set.len() as u64).to_le_bytes());
        for capability in set {
            fnv_str(&mut hash, capability);
        }
    }
    fnv_feed(&mut hash, &(script_source.len() as u64).to_le_bytes());
    fnv_feed(&mut hash, script_source);
    Fingerprint(hash)
}

/// Public description of one loaded mod.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedMod {
    /// Mod id.
    pub id: ModId,
    /// Mod version.
    pub version: Version,
    /// Load side.
    pub side: Side,
    /// Authority level.
    pub authority: Authority,
    /// Determinism class.
    pub determinism: Determinism,
    /// Load phase.
    pub load_phase: LoadPhase,
    /// Deterministic non-cryptographic fingerprint of manifest + script source.
    pub fingerprint: Fingerprint,
    /// Declared capabilities.
    pub capabilities: Capabilities,
    /// Optional dependencies that were present and version-compatible at load, sorted by id.
    /// Each enabled optional dependency also acts as a load-order edge, like a required one.
    pub optional_enabled: Vec<ModId>,
    /// `false` once the mod was disabled by a runtime trap; a disabled mod never runs again.
    pub active: bool,
}

/// Where and in which order a queued command was produced.
///
/// The queue is sorted by `(tick, hook, mod_id, sequence)`; `Hook::Load` sorts before
/// `Hook::Tick`. `sequence` starts at 0 for each hook call of a mod. `on_load` commands
/// carry `Tick(0)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOrigin {
    /// Tick during which the hook ran (`Tick(0)` for `on_load`).
    pub tick: Tick,
    /// Hook that emitted the command.
    pub hook: Hook,
    /// Emitting mod.
    pub mod_id: ModId,
    /// Zero-based emission index inside this hook call.
    pub sequence: u32,
}

/// A command together with its origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedCommand {
    /// Where the command came from.
    pub origin: CommandOrigin,
    /// The command itself.
    pub command: Command,
}

/// One mod's contribution to a compatibility manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModEntry {
    /// Mod id.
    pub id: ModId,
    /// Mod version.
    pub version: Version,
    /// Fingerprint of manifest + script source.
    pub fingerprint: Fingerprint,
    /// Load side.
    pub side: Side,
    /// Authority level.
    pub authority: Authority,
    /// Determinism class.
    pub determinism: Determinism,
    /// Load phase.
    pub load_phase: LoadPhase,
    /// Declared capabilities.
    pub capabilities: Capabilities,
}

/// Deterministic compatibility manifest (the `mod.lock`-style data, without hashes or
/// signatures) that a server and a client can exchange and compare with
/// [`Compatibility::compare`]. Contains every loaded mod, including mods disabled at runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compatibility {
    /// Host API version.
    pub api: ApiVersion,
    /// Loaded mods, sorted by id.
    pub mods: Vec<ModEntry>,
}

/// A difference found between two compatibility manifests (`self` is the server, `other`
/// the client).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mismatch {
    /// Host API versions differ.
    Api {
        /// Server API version.
        server: ApiVersion,
        /// Client API version.
        client: ApiVersion,
    },
    /// The client has a mod the server does not.
    MissingOnServer(ModId),
    /// The server has a mod the client does not.
    MissingOnClient(ModId),
    /// A mod's version differs.
    Version {
        /// Mod id.
        id: ModId,
        /// Server version.
        server: Version,
        /// Client version.
        client: Version,
    },
    /// A mod's declared read/write capabilities differ.
    Capabilities {
        /// Mod id.
        id: ModId,
        /// Server capabilities.
        server: Capabilities,
        /// Client capabilities.
        client: Capabilities,
    },
    /// A mod's fingerprint differs (manifest or script content differs).
    Fingerprint {
        /// Mod id.
        id: ModId,
        /// Server fingerprint.
        server: Fingerprint,
        /// Client fingerprint.
        client: Fingerprint,
    },
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api { server, client } => {
                write!(f, "api mismatch: server {server}, client {client}")
            }
            Self::MissingOnServer(id) => write!(f, "mod `{id}` is missing on the server"),
            Self::MissingOnClient(id) => write!(f, "mod `{id}` is missing on the client"),
            Self::Version {
                id,
                server,
                client,
            } => write!(f, "mod `{id}` version mismatch: server {server}, client {client}"),
            Self::Capabilities {
                id,
                server,
                client,
            } => write!(
                f,
                "mod `{id}` capability mismatch: server read {:?} write {:?}, client read {:?} write {:?}",
                server.read, server.write, client.read, client.write
            ),
            Self::Fingerprint {
                id,
                server,
                client,
            } => write!(
                f,
                "mod `{id}` fingerprint mismatch: server {server}, client {client}"
            ),
        }
    }
}

impl Compatibility {
    /// Compare a server manifest (`self`) with a client manifest (`other`).
    ///
    /// The result starts with an [`Mismatch::Api`] entry when the API versions differ, then
    /// walks the union of mod ids in sorted order reporting, per mod: missing on one side,
    /// otherwise version, capabilities and fingerprint differences (each reported when it
    /// differs). An empty result means the two sides are compatible.
    pub fn compare(&self, other: &Compatibility) -> Vec<Mismatch> {
        let mut mismatches = Vec::new();
        if self.api != other.api {
            mismatches.push(Mismatch::Api {
                server: self.api,
                client: other.api,
            });
        }
        let server: BTreeMap<&ModId, &ModEntry> =
            self.mods.iter().map(|entry| (&entry.id, entry)).collect();
        let client: BTreeMap<&ModId, &ModEntry> =
            other.mods.iter().map(|entry| (&entry.id, entry)).collect();
        let mut ids: BTreeSet<&ModId> = BTreeSet::new();
        ids.extend(server.keys().copied());
        ids.extend(client.keys().copied());
        for id in ids {
            match (server.get(id), client.get(id)) {
                (Some(_), None) => mismatches.push(Mismatch::MissingOnClient(id.clone())),
                (None, Some(_)) => mismatches.push(Mismatch::MissingOnServer(id.clone())),
                (Some(server_entry), Some(client_entry)) => {
                    if server_entry.version != client_entry.version {
                        mismatches.push(Mismatch::Version {
                            id: id.clone(),
                            server: server_entry.version,
                            client: client_entry.version,
                        });
                    }
                    if server_entry.capabilities != client_entry.capabilities {
                        mismatches.push(Mismatch::Capabilities {
                            id: id.clone(),
                            server: server_entry.capabilities.clone(),
                            client: client_entry.capabilities.clone(),
                        });
                    }
                    if server_entry.fingerprint != client_entry.fingerprint {
                        mismatches.push(Mismatch::Fingerprint {
                            id: id.clone(),
                            server: server_entry.fingerprint,
                            client: client_entry.fingerprint,
                        });
                    }
                }
                (None, None) => {}
            }
        }
        mismatches
    }
}

pub(crate) fn enabled_optional(
    manifest: &Manifest,
    versions: &BTreeMap<ModId, Version>,
) -> Vec<ModId> {
    let mut enabled = Vec::new();
    for (dependency, req) in &manifest.optional {
        if let Some(version) = versions.get(dependency) {
            if req.matches(*version) {
                enabled.push(dependency.clone());
            }
        }
    }
    enabled
}

/// Check module metadata and compute the deterministic load order.
///
/// This is the pure graph half of [`ModHost::load`], usable on its own for planning:
/// duplicate ids, missing required dependencies, version mismatches, conflicts and cycles
/// are reported as diagnostics (all sorted, nothing loaded when any problem exists).
///
/// Optional dependencies are enabled when the target is present and its version satisfies
/// the constraint; otherwise they are silently inactive (neither an error nor an edge).
/// Conflicts only trigger when the conflicting id is present and its version satisfies the
/// constraint (so `*` means "any loaded version").
///
/// Order: Kahn's algorithm; dependencies (required and enabled optional) always precede
/// dependents, and among all currently ready mods the smallest `(load_phase rank, id)` wins,
/// with phases ordered `data < registry < world < runtime` and ids ordered lexicographically.
pub fn stable_load_order(manifests: &[Manifest]) -> Result<Vec<ModId>, LoadError> {
    let mut diagnostics = Vec::new();
    let mut by_id: BTreeMap<ModId, &Manifest> = BTreeMap::new();
    for manifest in manifests {
        if by_id.insert(manifest.id.clone(), manifest).is_some() {
            diagnostics.push(Diagnostic::new(
                Some(manifest.id.clone()),
                DiagCode::DuplicateId,
                format!("duplicate mod id `{}`", manifest.id),
            ));
        }
    }
    if !diagnostics.is_empty() {
        return Err(LoadError::from(diagnostics));
    }

    let versions: BTreeMap<ModId, Version> = by_id
        .iter()
        .map(|(id, manifest)| (id.clone(), manifest.version))
        .collect();
    let mut optional_enabled: BTreeMap<ModId, Vec<ModId>> = BTreeMap::new();
    for (id, manifest) in &by_id {
        for (dependency, req) in &manifest.dependencies {
            match by_id.get(dependency) {
                None => diagnostics.push(Diagnostic::new(
                    Some(id.clone()),
                    DiagCode::MissingDependency,
                    format!("`{id}` requires `{dependency}` {req}, which is not loaded"),
                )),
                Some(target) => {
                    if !req.matches(target.version) {
                        diagnostics.push(Diagnostic::new(
                            Some(id.clone()),
                            DiagCode::VersionMismatch,
                            format!(
                                "`{id}` requires `{dependency}` {req}, found {}",
                                target.version
                            ),
                        ));
                    }
                }
            }
        }
        optional_enabled.insert(id.clone(), enabled_optional(manifest, &versions));
        for (other, req) in &manifest.conflicts {
            if let Some(target) = by_id.get(other) {
                if req.matches(target.version) {
                    diagnostics.push(Diagnostic::new(
                        Some(id.clone()),
                        DiagCode::Conflict,
                        format!(
                            "`{id}` conflicts with `{other}` {} (constraint {req})",
                            target.version
                        ),
                    ));
                }
            }
        }
    }
    if !diagnostics.is_empty() {
        return Err(LoadError::from(diagnostics));
    }

    let mut indegree: BTreeMap<ModId, usize> = by_id.keys().map(|id| (id.clone(), 0)).collect();
    let mut dependents: BTreeMap<ModId, BTreeSet<ModId>> = BTreeMap::new();
    for (id, manifest) in &by_id {
        let mut dependencies: BTreeSet<ModId> = manifest.dependencies.keys().cloned().collect();
        if let Some(enabled) = optional_enabled.get(id) {
            dependencies.extend(enabled.iter().cloned());
        }
        for dependency in dependencies {
            if by_id.contains_key(&dependency) {
                if let Some(count) = indegree.get_mut(id) {
                    *count += 1;
                }
                dependents.entry(dependency).or_default().insert(id.clone());
            }
        }
    }

    let mut ready: BinaryHeap<Reverse<(u8, ModId)>> = BinaryHeap::new();
    for (id, &count) in &indegree {
        if count == 0 {
            let phase = by_id
                .get(id)
                .map_or(0, |manifest| manifest.load_phase.rank());
            ready.push(Reverse((phase, id.clone())));
        }
    }
    let mut order: Vec<ModId> = Vec::new();
    while let Some(Reverse((_, id))) = ready.pop() {
        order.push(id.clone());
        if let Some(children) = dependents.get(&id) {
            for child in children {
                if let Some(count) = indegree.get_mut(child) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        let phase = by_id
                            .get(child)
                            .map_or(0, |manifest| manifest.load_phase.rank());
                        ready.push(Reverse((phase, child.clone())));
                    }
                }
            }
        }
    }

    if order.len() != by_id.len() {
        let placed: BTreeSet<&ModId> = order.iter().collect();
        let leftover: BTreeSet<ModId> = by_id
            .keys()
            .filter(|id| !placed.contains(id))
            .cloned()
            .collect();
        let mut path: Vec<ModId> = Vec::new();
        let mut seen_at: BTreeMap<ModId, usize> = BTreeMap::new();
        let Some(start) = leftover.iter().next().cloned() else {
            return Err(LoadError::from(vec![Diagnostic::new(
                None,
                DiagCode::Cycle,
                "dependency cycle detected".to_owned(),
            )]));
        };
        let mut current = start;
        loop {
            if let Some(&index) = seen_at.get(&current) {
                let mut cycle = path[index..].to_vec();
                cycle.push(path[index].clone());
                let text = cycle
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" -> ");
                diagnostics.push(Diagnostic::new(
                    cycle.first().cloned(),
                    DiagCode::Cycle,
                    format!("dependency cycle (each mod depends on the next): {text}"),
                ));
                break;
            }
            seen_at.insert(current.clone(), path.len());
            path.push(current.clone());
            let Some(manifest) = by_id.get(&current) else {
                break;
            };
            let mut dependencies: BTreeSet<ModId> = manifest.dependencies.keys().cloned().collect();
            if let Some(enabled) = optional_enabled.get(&current) {
                dependencies.extend(enabled.iter().cloned());
            }
            let next = dependencies
                .into_iter()
                .find(|dependency| leftover.contains(dependency));
            match next {
                Some(next) => current = next,
                None => break,
            }
        }
        return Err(LoadError::from(diagnostics));
    }
    Ok(order)
}

pub(crate) struct Candidate {
    pub(crate) dir_name: String,
    pub(crate) manifest: Manifest,
    pub(crate) fingerprint: Fingerprint,
    pub(crate) script_source: String,
    pub(crate) compile_error: Option<String>,
}

#[derive(Clone, Debug)]
struct LoadedRuntime {
    script: Script,
    state: ScriptState,
}

/// The loaded mod set: governance already applied, scripts ready, no world in sight.
#[derive(Clone, Debug)]
pub struct ModHost {
    api: ApiVersion,
    budgets: Budgets,
    infos: Vec<LoadedMod>,
    runtimes: Vec<LoadedRuntime>,
    index_by_id: BTreeMap<ModId, usize>,
    queue: Vec<QueuedCommand>,
    diagnostics: Vec<Diagnostic>,
}

impl ModHost {
    /// Scan `root`, validate every immediate subdirectory containing `mod.toml`, compile the
    /// scripts, run `on_load` once for each mod in load order and return the host.
    ///
    /// Load-time policy failures (bad manifest, escaping or missing entry, duplicate id,
    /// unhostable kind, API mismatch, denied capability, missing/incompatible dependency,
    /// conflict, cycle) reject the whole load with every diagnostic found.
    ///
    /// Script faults are isolated to their mod: a script that fails to compile (syntax,
    /// semantic or compile-budget errors) or traps during `on_load` is kept in the load order
    /// but marked inactive, with a diagnostic in [`ModHost::diagnostics`]; every other mod
    /// still loads and runs. A disabled mod never runs again.
    ///
    /// Only `kind = "script"` mods are hostable; `native`, `data`, `asset` and `game` are
    /// rejected with [`DiagCode::UnsupportedKind`] (this crate has no native/WASM/data loader).
    pub fn load(root: &Path, config: &HostConfig) -> Result<Self, LoadError> {
        let (candidates, order, versions) = prepare_candidates(root, config)?;
        let by_id: BTreeMap<ModId, &Candidate> = candidates
            .iter()
            .map(|candidate| (candidate.manifest.id.clone(), candidate))
            .collect();
        let mut infos = Vec::new();
        let mut runtimes = Vec::new();
        let mut index_by_id = BTreeMap::new();
        let mut compile_diagnostics: Vec<Diagnostic> = Vec::new();
        for id in &order {
            let Some(candidate) = by_id.get(id) else {
                continue;
            };
            let manifest = &candidate.manifest;
            let (script, active) = if let Some(message) = &candidate.compile_error {
                compile_diagnostics.push(Diagnostic::new(
                    Some(id.clone()),
                    DiagCode::ScriptCompile,
                    message.clone(),
                ));
                (Script::empty(), false)
            } else {
                match Script::compile(&candidate.script_source, &config.budgets) {
                    Ok(script) => (script, true),
                    Err(err) => {
                        compile_diagnostics.push(Diagnostic::new(
                            Some(id.clone()),
                            DiagCode::ScriptCompile,
                            format!("compile: {err}"),
                        ));
                        (Script::empty(), false)
                    }
                }
            };
            let state = script.new_state();
            let index = infos.len();
            infos.push(LoadedMod {
                id: id.clone(),
                version: manifest.version,
                side: manifest.side,
                authority: manifest.authority,
                determinism: manifest.determinism,
                load_phase: manifest.load_phase,
                fingerprint: candidate.fingerprint,
                capabilities: manifest.capabilities.clone(),
                optional_enabled: enabled_optional(manifest, &versions),
                active,
            });
            runtimes.push(LoadedRuntime { script, state });
            index_by_id.insert(id.clone(), index);
        }

        let mut host = Self {
            api: config.api,
            budgets: config.budgets.clone(),
            infos,
            runtimes,
            index_by_id,
            queue: Vec::new(),
            diagnostics: compile_diagnostics,
        };
        for index in 0..host.infos.len() {
            host.run_hook(index, Hook::Load, Tick(0));
        }
        Ok(host)
    }

    /// API version this host was configured with.
    pub fn api(&self) -> ApiVersion {
        self.api
    }

    /// Budgets this host was configured with.
    pub fn budgets(&self) -> &Budgets {
        &self.budgets
    }

    /// Loaded mods in load order.
    pub fn mods(&self) -> &[LoadedMod] {
        &self.infos
    }

    /// Loaded mod by id.
    pub fn get(&self, id: &ModId) -> Option<&LoadedMod> {
        let &index = self.index_by_id.get(id)?;
        self.infos.get(index)
    }

    /// Runtime diagnostics recorded so far: compile failures and runtime traps, one entry per
    /// mod disabled, in chronological load/tick order.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Current value of a mod variable, or `None` when the mod/variable is unknown or the
    /// variable has not been assigned yet.
    pub fn variable(&self, id: &ModId, name: &str) -> Option<&Value> {
        let &index = self.index_by_id.get(id)?;
        let runtime = self.runtimes.get(index)?;
        runtime.script.variable(&runtime.state, name)
    }

    /// Run `on_tick` for every active mod in load order that has `load_phase = "runtime"`;
    /// `world`-phase mods only run `on_load` (their initial commands use tick 0).
    ///
    /// Commands are appended to the queue, stamped `(tick, Hook::Tick, mod_id, sequence)`
    /// and re-sorted with `(tick, hook, mod_id, sequence)`. A mod that traps is disabled
    /// and its commands from this call are dropped; the remaining mods still run.
    pub fn tick(&mut self, tick: Tick) {
        for index in 0..self.infos.len() {
            let Some(info) = self.infos.get(index) else {
                continue;
            };
            if info.active && info.load_phase == LoadPhase::Runtime {
                self.run_hook(index, Hook::Tick, tick);
            }
        }
    }

    /// Commands waiting in the queue, sorted by `(tick, hook, mod_id, sequence)`.
    pub fn queued_commands(&self) -> &[QueuedCommand] {
        &self.queue
    }

    /// Take all queued commands, leaving the queue empty.
    pub fn drain_commands(&mut self) -> Vec<QueuedCommand> {
        std::mem::take(&mut self.queue)
    }

    /// Deterministic compatibility manifest of every loaded mod (sorted by id).
    pub fn compatibility(&self) -> Compatibility {
        let mut mods: Vec<ModEntry> = self
            .infos
            .iter()
            .map(|info| ModEntry {
                id: info.id.clone(),
                version: info.version,
                fingerprint: info.fingerprint,
                side: info.side,
                authority: info.authority,
                determinism: info.determinism,
                load_phase: info.load_phase,
                capabilities: info.capabilities.clone(),
            })
            .collect();
        mods.sort_by(|a, b| a.id.cmp(&b.id));
        Compatibility {
            api: self.api,
            mods,
        }
    }

    fn sort_queue(&mut self) {
        self.queue.sort_by(|a, b| {
            (
                a.origin.tick,
                a.origin.hook,
                a.origin.mod_id.as_str(),
                a.origin.sequence,
            )
                .cmp(&(
                    b.origin.tick,
                    b.origin.hook,
                    b.origin.mod_id.as_str(),
                    b.origin.sequence,
                ))
        });
    }

    fn disable(&mut self, index: usize, code: DiagCode, message: String) {
        let Some(info) = self.infos.get_mut(index) else {
            return;
        };
        if !info.active {
            return;
        }
        info.active = false;
        let mod_id = Some(info.id.clone());
        self.diagnostics
            .push(Diagnostic::new(mod_id, code, message));
    }

    fn run_hook(&mut self, index: usize, hook: Hook, tick: Tick) {
        let Some(info) = self.infos.get(index) else {
            return;
        };
        if !info.active {
            return;
        }
        let id = info.id.clone();
        let Some(runtime) = self.runtimes.get_mut(index) else {
            return;
        };
        let result = runtime
            .script
            .execute(hook, &mut runtime.state, tick, &self.budgets);
        match result {
            Ok(commands) => {
                if commands.is_empty() {
                    return;
                }
                let pending = self.queue.len().saturating_add(commands.len());
                if pending > self.budgets.max_pending_commands as usize {
                    self.disable(
                        index,
                        DiagCode::QueueBudget,
                        format!(
                            "{hook} at tick {} would queue {pending} commands, exceeding the pending limit {}",
                            tick.0, self.budgets.max_pending_commands
                        ),
                    );
                    return;
                }
                for (sequence, command) in commands.into_iter().enumerate() {
                    self.queue.push(QueuedCommand {
                        origin: CommandOrigin {
                            tick,
                            hook,
                            mod_id: id.clone(),
                            sequence: u32::try_from(sequence).unwrap_or(u32::MAX),
                        },
                        command,
                    });
                }
                self.sort_queue();
            }
            Err(err) => {
                let code = DiagCode::from_runtime(&err);
                self.disable(index, code, format!("{hook} at tick {}: {err}", tick.0));
            }
        }
    }
}

/// Scans `root`, validates package policy and computes the deterministic load order.
///
/// Shared by [`ModHost::load`] and [`crate::scene_host::SceneModHost::load`]: everything
/// up to (but excluding) script compilation and `on_load` execution. Returns the sorted
/// candidates, the stable load order and the id -> version map used for optional
/// dependency activation.
/// Prepared candidates, load order and id -> version map for optional dependencies.
pub(crate) type PreparedCandidates = (Vec<Candidate>, Vec<ModId>, BTreeMap<ModId, Version>);

pub(crate) fn prepare_candidates(
    root: &Path,
    config: &HostConfig,
) -> Result<PreparedCandidates, LoadError> {
    let read_dir = fs::read_dir(root).map_err(|err| {
        LoadError::from(vec![Diagnostic::new(
            None,
            DiagCode::ScanFailed,
            format!("cannot read mod directory `{}`: {err}", root.display()),
        )])
    })?;
    let mut scan_diagnostics: Vec<Diagnostic> = Vec::new();
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    for entry in read_dir {
        match entry {
            Ok(entry) => {
                let path = entry.path();
                if path.is_dir() && path.join("mod.toml").is_file() {
                    dirs.push((entry.file_name().to_string_lossy().into_owned(), path));
                }
            }
            Err(err) => scan_diagnostics.push(Diagnostic::new(
                None,
                DiagCode::ScanFailed,
                format!("cannot read an entry of `{}`: {err}", root.display()),
            )),
        }
    }
    if !scan_diagnostics.is_empty() {
        return Err(LoadError::from(scan_diagnostics));
    }
    dirs.sort();

    let mut candidates: Vec<Candidate> = Vec::new();
    for (dir_name, dir) in &dirs {
        match scan_package(dir, dir_name, config) {
            Ok(candidate) => candidates.push(candidate),
            Err(mut diagnostics) => scan_diagnostics.append(&mut diagnostics),
        }
    }
    if !scan_diagnostics.is_empty() {
        return Err(LoadError::from(scan_diagnostics));
    }

    candidates.sort_by(|a, b| {
        a.manifest
            .id
            .cmp(&b.manifest.id)
            .then_with(|| a.dir_name.cmp(&b.dir_name))
    });

    let mut duplicate_diagnostics = Vec::new();
    let mut start = 0;
    while start < candidates.len() {
        let mut end = start + 1;
        while end < candidates.len() && candidates[end].manifest.id == candidates[start].manifest.id
        {
            end += 1;
        }
        if end - start > 1 {
            for candidate in &candidates[start..end] {
                duplicate_diagnostics.push(Diagnostic::new(
                    Some(candidate.manifest.id.clone()),
                    DiagCode::DuplicateId,
                    format!(
                        "duplicate mod id `{}` (directory `{}`)",
                        candidate.manifest.id, candidate.dir_name
                    ),
                ));
            }
        }
        start = end;
    }
    if !duplicate_diagnostics.is_empty() {
        return Err(LoadError::from(duplicate_diagnostics));
    }

    let mut policy_diagnostics = Vec::new();
    for candidate in &candidates {
        let manifest = &candidate.manifest;
        let id = Some(manifest.id.clone());
        if manifest.kind != Kind::Script {
            policy_diagnostics.push(Diagnostic::new(
                id.clone(),
                DiagCode::UnsupportedKind,
                format!(
                    "kind `{}` is not hostable: this host runs `script` mods only (no native or data loader)",
                    manifest.kind
                ),
            ));
        }
        if !manifest.api.matches(config.api) {
            policy_diagnostics.push(Diagnostic::new(
                id.clone(),
                DiagCode::ApiIncompatible,
                format!(
                    "requires api {} but the host provides {}",
                    manifest.api, config.api
                ),
            ));
        }
        let mut declared: BTreeSet<&String> = BTreeSet::new();
        declared.extend(manifest.capabilities.read.iter());
        declared.extend(manifest.capabilities.write.iter());
        for capability in declared {
            if !config.allow_capabilities.contains(capability) {
                policy_diagnostics.push(Diagnostic::new(
                    id.clone(),
                    DiagCode::CapabilityDenied,
                    format!("capability `{capability}` is not in the host allowlist"),
                ));
            }
        }
    }
    if !policy_diagnostics.is_empty() {
        return Err(LoadError::from(policy_diagnostics));
    }

    let manifests: Vec<Manifest> = candidates
        .iter()
        .map(|candidate| candidate.manifest.clone())
        .collect();
    let order = stable_load_order(&manifests)?;
    let versions: BTreeMap<ModId, Version> = candidates
        .iter()
        .map(|candidate| (candidate.manifest.id.clone(), candidate.manifest.version))
        .collect();
    Ok((candidates, order, versions))
}

pub(crate) fn scan_package(
    dir: &Path,
    dir_name: &str,
    config: &HostConfig,
) -> Result<Candidate, Vec<Diagnostic>> {
    let base = fs::canonicalize(dir).map_err(|err| {
        vec![Diagnostic::new(
            None,
            DiagCode::EntryPath,
            format!("mod directory `{dir_name}` cannot be resolved: {err}"),
        )]
    })?;
    let manifest_bytes = fs::read(base.join("mod.toml")).map_err(|err| {
        vec![Diagnostic::new(
            None,
            DiagCode::ManifestRead,
            format!("`{dir_name}/mod.toml` cannot be read: {err}"),
        )]
    })?;
    if manifest_bytes.len() > config.budgets.max_manifest_bytes {
        return Err(vec![Diagnostic::new(
            None,
            DiagCode::ManifestRead,
            format!(
                "`{dir_name}/mod.toml` is {} bytes, limit is {}",
                manifest_bytes.len(),
                config.budgets.max_manifest_bytes
            ),
        )]);
    }
    let manifest_text = String::from_utf8(manifest_bytes).map_err(|_| {
        vec![Diagnostic::new(
            None,
            DiagCode::ManifestRead,
            format!("`{dir_name}/mod.toml` is not valid UTF-8"),
        )]
    })?;
    let manifest = parse_manifest(&manifest_text).map_err(|err: ManifestError| {
        vec![Diagnostic::new(
            None,
            DiagCode::ManifestInvalid,
            format!("`{dir_name}/mod.toml`: {err}"),
        )]
    })?;

    let mod_id = Some(manifest.id.clone());
    let mut diagnostics = Vec::new();
    let mut script_source = String::new();
    let mut script_bytes: Vec<u8> = Vec::new();
    let mut compile_error: Option<String> = None;

    if manifest.kind == Kind::Script {
        match &manifest.entry.script {
            Some(relative) => match resolve_entry(&base, relative, false) {
                Ok(path) => match fs::read(&path) {
                    Ok(bytes) => match String::from_utf8(bytes.clone()) {
                        Ok(text) => {
                            script_source = text;
                            script_bytes = bytes;
                        }
                        Err(_) => {
                            script_bytes = bytes;
                            compile_error =
                                Some(format!("entry.script `{relative}` is not valid UTF-8"));
                        }
                    },
                    Err(err) => diagnostics.push(Diagnostic::new(
                        mod_id.clone(),
                        DiagCode::EntryPath,
                        format!("entry.script `{relative}` cannot be read: {err}"),
                    )),
                },
                Err(why) => diagnostics.push(Diagnostic::new(
                    mod_id.clone(),
                    DiagCode::EntryPath,
                    format!("entry.script `{relative}` {why}"),
                )),
            },
            None => diagnostics.push(Diagnostic::new(
                mod_id.clone(),
                DiagCode::EntryPath,
                "kind `script` requires entry.script".to_owned(),
            )),
        }
        if let Some(relative) = &manifest.entry.data {
            if let Err(why) = resolve_entry(&base, relative, true) {
                diagnostics.push(Diagnostic::new(
                    mod_id.clone(),
                    DiagCode::EntryPath,
                    format!("entry.data `{relative}` {why}"),
                ));
            }
        }
    }

    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }

    let fingerprint = compute_fingerprint(&manifest, &script_bytes);
    Ok(Candidate {
        dir_name: dir_name.to_owned(),
        manifest,
        fingerprint,
        script_source,
        compile_error,
    })
}

/// Resolve an entry path against the canonical mod directory: canonicalize (following
/// symlinks), require the result to stay under `base`, then require a regular file (or a
/// file/directory when `allow_dir`). Lexical safety (`..`, absolute paths) was already
/// enforced by manifest parsing; this is the filesystem half of the check.
fn resolve_entry(base: &Path, relative: &str, allow_dir: bool) -> Result<PathBuf, String> {
    let joined = base.join(relative);
    let canonical =
        fs::canonicalize(&joined).map_err(|err| format!("cannot be resolved: {err}"))?;
    if !canonical.starts_with(base) {
        return Err("escapes the mod directory".to_owned());
    }
    let metadata = fs::metadata(&canonical).map_err(|err| format!("cannot be inspected: {err}"))?;
    if metadata.is_dir() {
        if allow_dir {
            return Ok(canonical);
        }
        return Err("is a directory, expected a regular file".to_owned());
    }
    if !metadata.is_file() {
        return Err("is not a regular file".to_owned());
    }
    Ok(canonical)
}
