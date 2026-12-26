//! `ModHost` runtime state and its impl.
//!
//! Split out of `host.rs` in round 107; same code, own module.

use super::*;

pub(crate) struct Candidate {
    pub(crate) dir_name: String,
    pub(crate) manifest: Manifest,
    pub(crate) fingerprint: Fingerprint,
    pub(crate) script_source: String,
    pub(crate) compile_error: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct LoadedRuntime {
    pub(super) script: Script,
    pub(super) state: ScriptState,
}

/// The loaded mod set: governance already applied, scripts ready, no world in sight.
#[derive(Clone, Debug)]
pub struct ModHost {
    pub(super) api: ApiVersion,
    pub(super) budgets: Budgets,
    pub(super) infos: Vec<LoadedMod>,
    pub(super) runtimes: Vec<LoadedRuntime>,
    pub(super) index_by_id: BTreeMap<ModId, usize>,
    pub(super) queue: Vec<QueuedCommand>,
    pub(super) diagnostics: Vec<Diagnostic>,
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

    pub(super) fn sort_queue(&mut self) {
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

    pub(super) fn disable(&mut self, index: usize, code: DiagCode, message: String) {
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

    pub(super) fn run_hook(&mut self, index: usize, hook: Hook, tick: Tick) {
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
