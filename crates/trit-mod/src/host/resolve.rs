//! Loaded-mod records, compatibility checks and stable load ordering.
//!
//! Split out of `host.rs` in round 107; same code, own module.

use super::*;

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
