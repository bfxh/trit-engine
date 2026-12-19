//! Scene mod host: governance and deterministic scene-dialect scripts that emit
//! [`SceneModCommand`] values and drive a host [`Scene`] through the atomic bridge.
//!
//! [`SceneModHost`] is the scene counterpart of [`crate::host::ModHost`]. It reuses the
//! same manifest governance, stable load order, fingerprints, compatibility manifests,
//! budgets, persistent variables, diagnostics and `on_load` / `on_tick` lifecycle, but it
//! compiles scripts with [`crate::script::Script::compile_scene`] and never produces the
//! legacy world [`Command`](crate::Command) values. The legacy [`ModHost`] and its world
//! command path are unchanged.
//!
//! # Applying commands
//!
//! Hooks only append [`QueuedSceneCommand`] values to a sorted pending queue (sorted by
//! `(tick, hook, mod_id, sequence)`, exactly like [`ModHost`](crate::host::ModHost)).
//! [`SceneModHost::load`] runs every `on_load` hook and leaves its commands pending in the
//! queue, readable through [`SceneModHost::commands`] or removable with
//! [`SceneModHost::drain_commands`] for callers that want to apply them themselves.
//!
//! [`SceneModHost::tick`] advances the host tick by one (starting at `Tick(1)`),
//! [`SceneModHost::tick_at`] runs an explicit tick. Both:
//!
//! 1. run `on_tick` for every active mod with `load_phase = "runtime"` (world-phase mods
//!    only run `on_load`, whose commands carry `Tick(0)` / `Hook::Load`);
//! 2. drain the pending queue and split it into consecutive per-mod batches in queue order
//!    (so all commands of one mod for one hook form one batch);
//! 3. apply each batch atomically with [`apply_scene_commands`]. A batch is rolled back as
//!    a whole when any command fails; the other mods' batches still apply, the failing mod
//!    is disabled with [`DiagCode::InvalidCommand`] and a diagnostic, and the failure is
//!    recorded in the tick report and in [`SceneModHost::events`].
//!
//! A script trap (budget, type error, invalid argument, ...) disables only the offending
//! mod and drops its staged commands, exactly like [`ModHost`](crate::host::ModHost); a
//! pending-queue overflow disables the offending mod with [`DiagCode::QueueBudget`].
//!
//! # Events
//!
//! [`SceneModHost::events`] is an append-only chronological log of what the host applied:
//! [`SceneModEvent::Applied`] carries the [`SceneBridgeReport`] (including signal payloads
//! and effects), [`SceneModEvent::BridgeFailed`] carries the rollback error and
//! [`SceneModEvent::Disabled`] records every disabled mod. Scene lifecycle events
//! ([`trit_scene::SceneEvent`]) stay in the target [`Scene`]'s own event queue.

use std::collections::BTreeMap;
use std::path::Path;

use trit_kernel::Tick;
use trit_scene::Scene;

use crate::host::{
    enabled_optional, prepare_candidates, CommandOrigin, Compatibility, DiagCode, Diagnostic,
    HostConfig, LoadError, LoadedMod, ModEntry,
};
use crate::manifest::{ApiVersion, LoadPhase, ModId};
use crate::scene_bridge::{
    apply_scene_commands, SceneBridgeError, SceneBridgeLimits, SceneBridgeReport, SceneModCommand,
};
use crate::script::{Budgets, Hook, Script, ScriptState, Value};

/// One emitted scene command together with where and in which order it was produced.
///
/// Ordering matches [`crate::host::QueuedCommand`]: sorted by
/// `(tick, hook, mod_id, sequence)`; `Hook::Load` sorts before `Hook::Tick`; `on_load`
/// commands carry `Tick(0)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedSceneCommand {
    /// Where the command came from.
    pub origin: CommandOrigin,
    /// The command itself.
    pub command: SceneModCommand,
}

/// One failed per-mod bridge batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneBridgeFailure {
    /// Mod whose batch failed.
    pub mod_id: ModId,
    /// Why the batch was rejected; the scene was rolled back to its pre-batch state.
    pub error: SceneBridgeError,
}

/// Result of one [`SceneModHost::tick`] or [`SceneModHost::tick_at`] call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneTickReport {
    /// Host tick that was executed.
    pub tick: Tick,
    /// Number of queued commands drained and passed to the bridge this call.
    pub commands: usize,
    /// Successful per-mod bridge reports in application order.
    pub reports: Vec<SceneBridgeReport>,
    /// Failed per-mod batches in application order (each was rolled back atomically).
    pub failures: Vec<SceneBridgeFailure>,
    /// Mods disabled during this call (script trap, queue overflow or bridge failure), in
    /// disable order.
    pub disabled: Vec<ModId>,
}

/// Chronological host-level record of what [`SceneModHost`] applied or disabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneModEvent {
    /// A per-mod batch was applied atomically.
    Applied {
        /// Origin tick stamped on the commands.
        tick: Tick,
        /// Origin hook stamped on the commands.
        hook: Hook,
        /// Mod that emitted the batch.
        mod_id: ModId,
        /// Bridge report (effects, spawned count and signals).
        report: SceneBridgeReport,
    },
    /// A per-mod batch failed and was rolled back atomically by the bridge.
    BridgeFailed {
        /// Origin tick stamped on the commands.
        tick: Tick,
        /// Origin hook stamped on the commands.
        hook: Hook,
        /// Mod that emitted the batch.
        mod_id: ModId,
        /// Bridge error; the scene was restored to its pre-batch state.
        error: SceneBridgeError,
    },
    /// A mod was disabled by a trap, queue overflow or rejected batch.
    Disabled {
        /// Tick during which the mod was disabled.
        tick: Tick,
        /// Disabled mod.
        mod_id: ModId,
        /// Diagnostic code (`QueueBudget`, `CommandBudget`, `InvalidCommand`, ...).
        code: DiagCode,
        /// Human-readable detail.
        message: String,
    },
}

#[derive(Clone, Debug)]
struct LoadedSceneRuntime {
    script: Script,
    state: ScriptState,
}

/// Governance-checked mods running scene-dialect scripts against a host [`Scene`].
///
/// See the [module documentation](self) for lifecycle, atomic bridge application, failure
/// isolation and event semantics.
#[derive(Clone, Debug)]
pub struct SceneModHost {
    api: ApiVersion,
    budgets: Budgets,
    bridge_limits: SceneBridgeLimits,
    infos: Vec<LoadedMod>,
    runtimes: Vec<LoadedSceneRuntime>,
    index_by_id: BTreeMap<ModId, usize>,
    queue: Vec<QueuedSceneCommand>,
    diagnostics: Vec<Diagnostic>,
    events: Vec<SceneModEvent>,
    next_tick: u64,
}

impl SceneModHost {
    /// Loads mods from `root` with default [`SceneBridgeLimits`].
    ///
    /// The scan, governance checks, diagnostics, load order, script fault isolation and
    /// fingerprint compatibility rules are identical to [`crate::host::ModHost::load`];
    /// scripts are compiled against the scene emit dialect
    /// ([`Script::compile_scene`]) and every `on_load` hook runs once in load order. Its
    /// commands stay pending in [`SceneModHost::commands`] until applied by
    /// [`SceneModHost::tick`] or drained by the caller.
    pub fn load(root: &Path, config: &HostConfig) -> Result<Self, LoadError> {
        Self::load_with_bridge_limits(root, config, SceneBridgeLimits::default())
    }

    /// Like [`SceneModHost::load`] with explicit bridge limits used by every tick.
    pub fn load_with_bridge_limits(
        root: &Path,
        config: &HostConfig,
        bridge_limits: SceneBridgeLimits,
    ) -> Result<Self, LoadError> {
        let (candidates, order, versions) = prepare_candidates(root, config)?;
        let by_id: BTreeMap<ModId, &crate::host::Candidate> = candidates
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
                match Script::compile_scene(&candidate.script_source, &config.budgets) {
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
            runtimes.push(LoadedSceneRuntime { script, state });
            index_by_id.insert(id.clone(), index);
        }

        let mut host = Self {
            api: config.api,
            budgets: config.budgets.clone(),
            bridge_limits,
            infos,
            runtimes,
            index_by_id,
            queue: Vec::new(),
            diagnostics: compile_diagnostics,
            events: Vec::new(),
            next_tick: 1,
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

    /// Bridge limits applied by every tick.
    pub fn bridge_limits(&self) -> &SceneBridgeLimits {
        &self.bridge_limits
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

    /// Runtime diagnostics recorded so far: compile failures, runtime traps, queue
    /// overflows and bridge rejections, in chronological order.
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

    /// Pending queued scene commands, sorted by `(tick, hook, mod_id, sequence)`.
    ///
    /// After [`SceneModHost::load`] this holds the `on_load` commands; [`SceneModHost::tick`]
    /// drains the queue and applies it, so the queue is empty right after a tick unless the
    /// caller queued nothing.
    pub fn commands(&self) -> &[QueuedSceneCommand] {
        &self.queue
    }

    /// Takes every pending queued scene command, leaving the queue empty.
    ///
    /// The caller becomes responsible for applying them (for example through
    /// [`apply_scene_commands`]) or discarding them.
    pub fn drain_commands(&mut self) -> Vec<QueuedSceneCommand> {
        std::mem::take(&mut self.queue)
    }

    /// Chronological log of applied batches, bridge failures and mod disables.
    pub fn events(&self) -> &[SceneModEvent] {
        &self.events
    }

    /// Signal payloads from every successfully applied batch, in application order.
    pub fn signals(&self) -> Vec<String> {
        let mut out = Vec::new();
        for event in &self.events {
            if let SceneModEvent::Applied { report, .. } = event {
                out.extend(report.signals.iter().cloned());
            }
        }
        out
    }

    /// The tick [`SceneModHost::tick`] will run next (starts at `Tick(1)`).
    pub fn next_tick(&self) -> Tick {
        Tick(self.next_tick)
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

    /// Runs the next host tick (starting at `Tick(1)`, increasing by one per call) against
    /// `scene`: executes runtime-phase `on_tick` hooks, drains the pending queue and
    /// applies each per-mod batch atomically through the bridge.
    pub fn tick(&mut self, scene: &mut Scene) -> SceneTickReport {
        let tick = Tick(self.next_tick);
        self.tick_at(tick, scene)
    }

    /// Runs an explicit host tick against `scene`.
    ///
    /// Same semantics as [`SceneModHost::tick`] with the supplied tick value. The tick used
    /// by the next [`SceneModHost::tick`] call becomes `max(next_tick, tick + 1)`.
    pub fn tick_at(&mut self, tick: Tick, scene: &mut Scene) -> SceneTickReport {
        self.next_tick = self.next_tick.max(tick.0.saturating_add(1));
        let mut report = SceneTickReport {
            tick,
            ..SceneTickReport::default()
        };
        for index in 0..self.infos.len() {
            let Some(info) = self.infos.get(index) else {
                continue;
            };
            if info.active && info.load_phase == LoadPhase::Runtime {
                if let Some(id) = self.run_hook(index, Hook::Tick, tick) {
                    report.disabled.push(id);
                }
            }
        }

        let queued = std::mem::take(&mut self.queue);
        report.commands = queued.len();
        let mut failed_mods: std::collections::BTreeSet<ModId> = std::collections::BTreeSet::new();
        let mut start = 0usize;
        while start < queued.len() {
            let origin_tick = queued[start].origin.tick;
            let origin_hook = queued[start].origin.hook;
            let mod_id = queued[start].origin.mod_id.clone();
            let mut end = start + 1;
            while end < queued.len() {
                let other = &queued[end].origin;
                if other.tick == origin_tick && other.hook == origin_hook && other.mod_id == mod_id
                {
                    end += 1;
                } else {
                    break;
                }
            }
            let commands: Vec<SceneModCommand> = queued[start..end]
                .iter()
                .map(|queued| queued.command.clone())
                .collect();
            if failed_mods.contains(&mod_id) {
                // A bridge failure earlier in this drain disabled the mod; remaining
                // batches of the same mod from the drained queue are dropped.
                start = end;
                continue;
            }
            match apply_scene_commands(scene, &commands, &self.bridge_limits) {
                Ok(applied) => {
                    report.reports.push(applied.clone());
                    self.events.push(SceneModEvent::Applied {
                        tick: origin_tick,
                        hook: origin_hook,
                        mod_id,
                        report: applied,
                    });
                }
                Err(error) => {
                    let message = format!(
                        "bridge rejected {origin_hook} commands from {mod_id} at tick {}: {error}",
                        origin_tick.0
                    );
                    report.failures.push(SceneBridgeFailure {
                        mod_id: mod_id.clone(),
                        error: error.clone(),
                    });
                    self.events.push(SceneModEvent::BridgeFailed {
                        tick: origin_tick,
                        hook: origin_hook,
                        mod_id: mod_id.clone(),
                        error,
                    });
                    failed_mods.insert(mod_id.clone());
                    if let Some(&index) = self.index_by_id.get(&mod_id) {
                        if self.disable(index, tick, DiagCode::InvalidCommand, message) {
                            report.disabled.push(mod_id);
                        }
                    }
                }
            }
            start = end;
        }
        report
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

    fn disable(&mut self, index: usize, tick: Tick, code: DiagCode, message: String) -> bool {
        let Some(info) = self.infos.get_mut(index) else {
            return false;
        };
        if !info.active {
            return false;
        }
        info.active = false;
        let mod_id = info.id.clone();
        self.diagnostics
            .push(Diagnostic::new(Some(mod_id.clone()), code, message.clone()));
        self.events.push(SceneModEvent::Disabled {
            tick,
            mod_id,
            code,
            message,
        });
        true
    }

    fn run_hook(&mut self, index: usize, hook: Hook, tick: Tick) -> Option<ModId> {
        let info = self.infos.get(index)?;
        if !info.active {
            return None;
        }
        let id = info.id.clone();
        let runtime = self.runtimes.get_mut(index)?;
        let result = runtime
            .script
            .execute_scene(hook, &mut runtime.state, tick, &self.budgets);
        match result {
            Ok(commands) => {
                if commands.is_empty() {
                    return None;
                }
                let pending = self.queue.len().saturating_add(commands.len());
                if pending > self.budgets.max_pending_commands as usize {
                    let message = format!(
                        "{hook} at tick {} would queue {pending} scene commands, exceeding the pending limit {}",
                        tick.0, self.budgets.max_pending_commands
                    );
                    self.disable(index, tick, DiagCode::QueueBudget, message);
                    return Some(id);
                }
                for (sequence, command) in commands.into_iter().enumerate() {
                    self.queue.push(QueuedSceneCommand {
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
                None
            }
            Err(err) => {
                let code = DiagCode::from_runtime(&err);
                let message = format!("{hook} at tick {}: {err}", tick.0);
                self.disable(index, tick, code, message);
                Some(id)
            }
        }
    }
}
