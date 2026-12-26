//! `SceneRuntime`: checkpoint capture, restore, validation and scene event draining.
//!
//! Split out of `runtime.rs` in round 107; same code, own module.

use super::*;

impl SceneRuntime {
    /// Captures the complete persistent state of the runtime as a
    /// [`SceneRuntimeCheckpoint`].
    ///
    /// The checkpoint stores canonical scene text ([`Scene::try_to_text`]),
    /// resources, events (capacity, queue, counters, sequence number and
    /// subscriptions), timers, clock, accumulator remainder, dropped-step
    /// counter and the private state reported by registered systems.
    /// `last_report` and the change report are not captured; the schedule
    /// itself is not captured.
    ///
    /// # System states
    ///
    /// [`System::save_state`](crate::System::save_state) is called on **every
    /// registered system** (sequential and parallel, enabled and disabled) in
    /// ascending system-name byte order. Each `Some(state)` is stored under the
    /// system's registered name; `None` means "no state", while `Some("")` is a
    /// real empty state that is stored and later passed to `load_state("")`.
    /// The resulting checkpoint serializes as version 2 text when at least one
    /// system reports state and as byte-identical version 1 text otherwise.
    ///
    /// Fails with [`SceneRuntimeError::InvalidCheckpoint`] if the scene text
    /// exceeds the scene text limit or if the accumulator remainder is not
    /// below `fixed_dt_ns` (only reachable after lowering `fixed_dt_ns` with
    /// [`SceneRuntime::set_time`] without resetting the accumulator). Fails
    /// with [`SceneRuntimeError::InvalidSystemState`] if a system reports a
    /// state larger than [`crate::MAX_SYSTEM_STATE_BYTES`] or if the combined
    /// states exceed [`crate::MAX_SYSTEM_STATES_BYTES`]. The
    /// [`crate::MAX_CHECKPOINT_BYTES`] limit applies when the checkpoint is
    /// serialized ([`SceneRuntimeCheckpoint::try_to_text`]) or parsed
    /// ([`SceneRuntimeCheckpoint::from_text`]).
    pub fn checkpoint(&self) -> Result<SceneRuntimeCheckpoint, SceneRuntimeError> {
        let scene_text = self.scene.try_to_text().map_err(|error| {
            SceneRuntimeError::InvalidCheckpoint(format!(
                "scene text could not be captured: {error}"
            ))
        })?;
        if self.accumulator_ns >= self.time.fixed_dt_ns {
            return Err(SceneRuntimeError::InvalidCheckpoint(format!(
                "accumulator_ns {} must be below fixed_dt_ns {}",
                self.accumulator_ns, self.time.fixed_dt_ns
            )));
        }
        let system_states = self.capture_system_states()?;
        Ok(SceneRuntimeCheckpoint {
            scene_text,
            resources: self.resources.clone(),
            events: self.events.clone(),
            timers: self.timers.clone(),
            time: self.time,
            accumulator_ns: self.accumulator_ns,
            dropped_steps: self.dropped_steps,
            system_states,
            emit_v2: false,
        })
    }

    /// Calls `save_state()` on every registered system in ascending system-name
    /// byte order and validates the per-state and total size limits.
    pub(super) fn capture_system_states(
        &self,
    ) -> Result<BTreeMap<String, String>, SceneRuntimeError> {
        let mut states = BTreeMap::new();
        let mut total_state_bytes = 0usize;
        for index in self.schedule.indices_by_name() {
            let Some(state) = self.schedule.save_state_at(index) else {
                continue;
            };
            let name = self.schedule.name_at(index);
            if state.len() > MAX_SYSTEM_STATE_BYTES {
                return Err(SceneRuntimeError::InvalidSystemState {
                    system: name.to_owned(),
                    message: format!(
                        "state of {} bytes exceeds the {MAX_SYSTEM_STATE_BYTES}-byte limit",
                        state.len()
                    ),
                });
            }
            total_state_bytes = total_state_bytes.checked_add(state.len()).ok_or_else(|| {
                SceneRuntimeError::InvalidSystemState {
                    system: name.to_owned(),
                    message: "total system state size overflow".to_owned(),
                }
            })?;
            if total_state_bytes > MAX_SYSTEM_STATES_BYTES {
                return Err(SceneRuntimeError::InvalidSystemState {
                    system: name.to_owned(),
                    message: format!(
                        "total system state exceeds the {MAX_SYSTEM_STATES_BYTES}-byte limit"
                    ),
                });
            }
            states.insert(name.to_owned(), state);
        }
        Ok(states)
    }

    /// Restores a checkpoint captured by [`SceneRuntime::checkpoint`] or
    /// parsed by [`SceneRuntimeCheckpoint::from_text`].
    ///
    /// The checkpoint's fixed step must equal this runtime's fixed step,
    /// otherwise [`SceneRuntimeError::CheckpointFixedStepMismatch`] is
    /// returned (this check always comes first). Every part of the checkpoint
    /// is validated completely before any runtime field is replaced: the clock
    /// (`delta_ns == fixed_dt_ns`, fixed step in range), accumulator
    /// (`accumulator_ns < fixed_dt_ns`), scene text (parsed with
    /// [`Scene::from_text`], enforcing the scene text limit), resources
    /// (names, values, capacity), events (capacity, queue length, record
    /// names/payloads, counters, sequence, subscriptions), timers (names and
    /// timer invariants), and the system-state map (name validity and size
    /// limits). Every name in `checkpoint.system_states()` must be registered
    /// in this runtime's schedule — enabled or disabled systems both count; an
    /// unknown name is rejected with
    /// [`SceneRuntimeError::CheckpointSystemMismatch`]. All of these checks
    /// happen before any state is changed; failures return
    /// [`SceneRuntimeError::InvalidCheckpoint`],
    /// [`SceneRuntimeError::InvalidSystemState`] or
    /// [`SceneRuntimeError::CheckpointSystemMismatch`] and leave the runtime
    /// and every system completely unchanged.
    ///
    /// # System states
    ///
    /// If `checkpoint.system_states()` is empty (every version 1 checkpoint and
    /// every version 2 checkpoint with `system_states 0`), `load_state` is
    /// **never called**: the runtime's current system state is preserved
    /// untouched, which is the version 1 compatibility semantics.
    ///
    /// Otherwise, after every non-system check passed, target systems are
    /// backed up with `save_state()` (in ascending system-name byte order) and
    /// then `load_state(state)` is called in the same ascending name order.
    /// If any `load_state` returns `Err`, previously loaded systems are rolled
    /// back in reverse order by calling `load_state(backup)` for each backup
    /// that was `Some` (a backup failure is ignored so every other system gets
    /// a chance to be restored; systems whose `save_state` returned `None`
    /// have no backup), the failing system's own state is left as its
    /// `load_state` left it — `load_state` must be failure-atomic and leave its
    /// state unchanged on `Err` — and
    /// [`SceneRuntimeError::InvalidSystemState`] naming the failing system and
    /// its message is returned with all runtime-owned data unchanged
    /// (including `last_report` and the change report).
    ///
    /// On success the scene, resources, events, timers, clock, accumulator
    /// and dropped-step counter are replaced. `last_report` becomes `None` and
    /// the change report is reset to an empty report at the restored tick.
    /// The schedule (registered systems, stages, constraints, enabled flags)
    /// is never replaced. Because the scene is rebuilt from canonical text
    /// with [`Scene::from_text`], the restored scene uses default limits and
    /// starts with an empty lifecycle event queue and zero dropped scene
    /// events. Event subscriptions and sequence numbers are restored from the
    /// checkpoint, so polling after a restore continues exactly as it would
    /// have at capture time.
    pub fn restore_checkpoint(
        &mut self,
        checkpoint: &SceneRuntimeCheckpoint,
    ) -> Result<(), SceneRuntimeError> {
        let expected = self.time.fixed_dt_ns;
        let found = checkpoint.time.fixed_dt_ns;
        if found != expected {
            return Err(SceneRuntimeError::CheckpointFixedStepMismatch { expected, found });
        }
        if found == 0 || found > MAX_FIXED_DT_NS {
            return Err(SceneRuntimeError::InvalidCheckpoint(format!(
                "fixed_dt_ns {found} is outside 1..={MAX_FIXED_DT_NS}"
            )));
        }
        if checkpoint.time.delta_ns != found {
            return Err(SceneRuntimeError::InvalidCheckpoint(format!(
                "delta_ns ({}) must equal fixed_dt_ns ({found})",
                checkpoint.time.delta_ns
            )));
        }
        if checkpoint.accumulator_ns >= found {
            return Err(SceneRuntimeError::InvalidCheckpoint(format!(
                "accumulator_ns {} must be below fixed_dt_ns {found}",
                checkpoint.accumulator_ns
            )));
        }

        let scene = Scene::from_text(&checkpoint.scene_text)
            .map_err(|error| SceneRuntimeError::InvalidCheckpoint(format!("scene: {error}")))?;

        if checkpoint.resources.len() > MAX_RESOURCES {
            return Err(SceneRuntimeError::InvalidCheckpoint(format!(
                "resource count {} exceeds the limit of {MAX_RESOURCES}",
                checkpoint.resources.len()
            )));
        }
        let mut resources = Resources::new();
        for (name, value) in checkpoint.resources.iter() {
            validate_component_name(name).map_err(|_| {
                SceneRuntimeError::InvalidCheckpoint(format!("invalid resource name {name:?}"))
            })?;
            value.validate().map_err(|error| {
                SceneRuntimeError::InvalidCheckpoint(format!("invalid resource {name:?}: {error}"))
            })?;
            let _ = resources.insert(name, value.clone()).map_err(|error| {
                SceneRuntimeError::InvalidCheckpoint(format!("resource {name:?}: {error}"))
            })?;
        }

        checkpoint.events.validate().map_err(|message| {
            SceneRuntimeError::InvalidCheckpoint(format!("events: {message}"))
        })?;
        checkpoint.timers.validate().map_err(|message| {
            SceneRuntimeError::InvalidCheckpoint(format!("timers: {message}"))
        })?;

        // Validate the system-state map (names, sizes) and that every named
        // system is registered in this runtime, enabled or disabled.
        validate_system_state_map(&checkpoint.system_states)?;
        let mut targets: Vec<(usize, &str, &str)> =
            Vec::with_capacity(checkpoint.system_states.len());
        for (name, state) in &checkpoint.system_states {
            let index = self.schedule.index_of(name).ok_or_else(|| {
                SceneRuntimeError::CheckpointSystemMismatch {
                    system: name.clone(),
                }
            })?;
            targets.push((index, name.as_str(), state.as_str()));
        }

        // Apply system states in ascending name order with rollback. An empty
        // map (version 1 checkpoints and v2 checkpoints without states) leaves
        // every system untouched and never calls `load_state`.
        if !targets.is_empty() {
            let backups: Vec<Option<String>> = targets
                .iter()
                .map(|&(index, _, _)| self.schedule.save_state_at(index))
                .collect();
            for (position, &(index, name, state)) in targets.iter().enumerate() {
                if let Err(message) = self.schedule.load_state_at(index, state) {
                    // Restore systems that were already loaded, in reverse
                    // order. The failing system must have left its own state
                    // unchanged (load_state failure atomicity); systems with a
                    // `None` backup cannot be restored by the runtime.
                    for rollback in (0..position).rev() {
                        if let Some(backup) = &backups[rollback] {
                            let _ = self.schedule.load_state_at(targets[rollback].0, backup);
                        }
                    }
                    return Err(SceneRuntimeError::InvalidSystemState {
                        system: name.to_owned(),
                        message,
                    });
                }
            }
        }

        // All validation and system state loading succeeded; commit the
        // restored runtime state atomically.
        self.scene = scene;
        self.resources = resources;
        self.events = checkpoint.events.clone();
        self.timers = checkpoint.timers.clone();
        self.time = checkpoint.time;
        self.accumulator_ns = checkpoint.accumulator_ns;
        self.dropped_steps = checkpoint.dropped_steps;
        self.last_report = None;
        self.last_changes = SceneChanges::empty(checkpoint.time.tick);
        Ok(())
    }

    /// Validates the schedule's ordering constraints without running anything.
    ///
    /// Equivalent to `self.schedule().ordered_systems().map(|_| ())`.
    pub fn validate(&self) -> Result<(), SceneRuntimeError> {
        self.schedule
            .execution_plan()
            .map(|_| ())
            .map_err(SceneRuntimeError::Schedule)
    }

    /// Drains the scene's own lifecycle event queue, oldest-first.
    /// `Scene::dropped_events` is not reset.
    pub fn drain_scene_events(&mut self) -> Vec<SceneEvent> {
        self.scene.drain_events().collect()
    }

    pub(super) fn restore(&mut self, snapshot: RuntimeSnapshot) {
        self.scene = snapshot.scene;
        self.resources = snapshot.resources;
        self.events = snapshot.events;
        self.timers = snapshot.timers;
        self.time = snapshot.time;
    }
}
