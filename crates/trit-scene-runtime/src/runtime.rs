//! The fixed-step runtime: owns the scene, schedule, resources, events, timers
//! and clock.

use std::collections::BTreeMap;

use trit_scene::{validate_component_name, Scene, SceneEvent};

use crate::changes::SceneChanges;
use crate::checkpoint::{
    validate_system_state_map, SceneRuntimeCheckpoint, MAX_SYSTEM_STATES_BYTES,
    MAX_SYSTEM_STATE_BYTES,
};
use crate::commands::Commands;
use crate::error::{AdvanceError, SceneRuntimeError, SystemError};
use crate::events::Events;
use crate::parallel::{ParallelContext, ParallelOutput, ParallelSystem};
use crate::resources::{Resources, MAX_RESOURCES};
use crate::schedule::{Schedule, Stage, SystemEntry, SystemKind};
use crate::system::SystemContext;
use crate::time::{validate_fixed_dt, SimTime, MAX_FIXED_DT_NS};
use crate::timers::Timers;

/// Report of one successful fixed step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepReport {
    /// Completed tick number after this step, equal to `runtime.time().tick`
    /// (the first completed step reports `tick == 1`).
    pub tick: u64,
    /// Simulated time after this step, equal to `runtime.time().elapsed_ns`.
    pub elapsed_ns: u64,
    /// Number of enabled systems executed during this step (sequential and
    /// parallel systems both count once).
    pub systems_run: usize,
    /// Number of events emitted through the runtime [`Events`] queue during
    /// this step, including records that were immediately evicted because the
    /// queue was full. Events emitted by sequential systems and events merged
    /// from parallel outputs both count.
    pub events_emitted: usize,
    /// Number of scene lifecycle events still queued in the scene's own event
    /// queue at the end of the step (`Scene::queued_event_count`).
    pub scene_events: usize,
    /// Total number of deferred [`Commands`] applied during this step, summed
    /// over sequential systems and parallel outputs.
    pub commands_applied: usize,
    /// Number of parallel groups executed during this step. A parallel group
    /// is a maximal run of consecutive enabled parallel systems in the
    /// step's execution plan; a group with a single member still counts once.
    pub parallel_groups: usize,
}

/// Report of one [`SceneRuntime::advance`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdvanceReport {
    /// Fixed steps completed during this call (never more than `max_steps`).
    pub steps_run: u32,
    /// Whole steps discarded by the spiral guard in this call: steps that the
    /// accumulated time allowed but `max_steps` did not.
    pub dropped_steps: u64,
    /// Report of the last completed step, or `None` when no step ran.
    pub last: Option<StepReport>,
    /// Sub-step remainder left in the accumulator, always `< fixed_dt_ns`.
    pub accumulator_ns: u64,
}

/// Everything a failed step restores. Clock overflow and schedule errors are
/// detected before this snapshot is used, so they never touch runtime state.
struct RuntimeSnapshot {
    scene: Scene,
    resources: Resources,
    events: Events,
    timers: Timers,
    time: SimTime,
}

/// Deterministic fixed-step runtime around a [`Scene`].
///
/// The runtime owns the scene, the [`Schedule`], [`Resources`], [`Events`],
/// [`Timers`] and the [`SimTime`] clock. See the crate documentation and
/// [`SceneRuntime::step`] for the exact semantics of time, ordering, timers,
/// command flushing, rollback, parallel groups, change detection and the
/// fixed-step accumulator.
///
/// [`SceneRuntime::checkpoint`] captures the persistent state — including the
/// private state reported by registered systems — and
/// [`SceneRuntime::restore_checkpoint`] restores it atomically; the schedule
/// itself is never part of a checkpoint.
#[derive(Debug)]
pub struct SceneRuntime {
    scene: Scene,
    schedule: Schedule,
    resources: Resources,
    events: Events,
    timers: Timers,
    time: SimTime,
    accumulator_ns: u64,
    dropped_steps: u64,
    last_report: Option<StepReport>,
    last_changes: SceneChanges,
}

impl SceneRuntime {
    /// Creates a runtime for `scene` with a fixed step of `fixed_dt_ns`
    /// nanoseconds and a default-capacity event queue.
    ///
    /// `fixed_dt_ns` must be in `1..=`[`crate::MAX_FIXED_DT_NS`]; otherwise
    /// [`SceneRuntimeError::InvalidFixedStep`] is returned. The clock starts at
    /// `tick == 0`, `elapsed_ns == 0`, `delta_ns == fixed_dt_ns`; the timer
    /// collection and the change report start empty.
    pub fn new(scene: Scene, fixed_dt_ns: u64) -> Result<Self, SceneRuntimeError> {
        Self::with_events(scene, fixed_dt_ns, Events::default())
    }

    /// Like [`SceneRuntime::new`], but with a caller-provided event queue
    /// (for example one with a smaller capacity or existing subscriptions).
    pub fn with_events(
        scene: Scene,
        fixed_dt_ns: u64,
        events: Events,
    ) -> Result<Self, SceneRuntimeError> {
        validate_fixed_dt(fixed_dt_ns)?;
        Ok(Self {
            scene,
            schedule: Schedule::new(),
            resources: Resources::new(),
            events,
            timers: Timers::new(),
            time: SimTime {
                tick: 0,
                elapsed_ns: 0,
                delta_ns: fixed_dt_ns,
                fixed_dt_ns,
            },
            accumulator_ns: 0,
            dropped_steps: 0,
            last_report: None,
            last_changes: SceneChanges::empty(0),
        })
    }

    /// Borrows the scene.
    #[must_use]
    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Mutably borrows the scene for edits between steps.
    ///
    /// The scene's own lifecycle event queue and `next_id` are part of the
    /// scene; any edit made here is included in the snapshot taken by the next
    /// [`SceneRuntime::step`], so a failing step still rolls back to the state
    /// as it was just before that step. Such edits are not reported in
    /// [`SceneRuntime::changes`], which compares only changes made during a
    /// step.
    pub fn scene_mut(&mut self) -> &mut Scene {
        &mut self.scene
    }

    /// Borrows the schedule.
    #[must_use]
    pub fn schedule(&self) -> &Schedule {
        &self.schedule
    }

    /// Mutably borrows the schedule, for example to add, remove, enable or
    /// disable sequential or parallel systems between ticks.
    ///
    /// Ordering constraints are validated at the start of every
    /// [`SceneRuntime::step`] and [`SceneRuntime::advance`]; an invalid
    /// schedule fails there with [`SceneRuntimeError::Schedule`] and leaves the
    /// runtime untouched. [`SceneRuntime::validate`] performs the same check
    /// eagerly. The schedule is not part of checkpoints and is never touched
    /// by [`SceneRuntime::restore_checkpoint`].
    pub fn schedule_mut(&mut self) -> &mut Schedule {
        &mut self.schedule
    }

    /// Borrows the resources.
    #[must_use]
    pub fn resources(&self) -> &Resources {
        &self.resources
    }

    /// Mutably borrows the resources for edits between steps.
    ///
    /// Edits are part of the snapshot taken by the next [`SceneRuntime::step`].
    pub fn resources_mut(&mut self) -> &mut Resources {
        &mut self.resources
    }

    /// Borrows the runtime event queue (including its subscriptions).
    #[must_use]
    pub fn events(&self) -> &Events {
        &self.events
    }

    /// Mutably borrows the runtime event queue, for example to emit, drain,
    /// subscribe, poll or clear events between steps.
    ///
    /// Edits are part of the snapshot taken by the next [`SceneRuntime::step`].
    pub fn events_mut(&mut self) -> &mut Events {
        &mut self.events
    }

    /// Borrows the runtime timer collection.
    #[must_use]
    pub fn timers(&self) -> &Timers {
        &self.timers
    }

    /// Mutably borrows the timer collection for edits between steps.
    ///
    /// Edits are part of the snapshot taken by the next [`SceneRuntime::step`];
    /// timers added, removed, paused or reconfigured here are ticked by the
    /// next step's automatic `tick_all(delta_ns)` and restored by rollback.
    pub fn timers_mut(&mut self) -> &mut Timers {
        &mut self.timers
    }

    /// The change report of the most recent successful step.
    ///
    /// Starts as an empty report with `tick == 0`. Failed steps leave it
    /// untouched; [`SceneRuntime::take_changes`] resets it.
    #[must_use]
    pub fn changes(&self) -> &SceneChanges {
        &self.last_changes
    }

    /// Takes the last change report, replacing the stored report with an empty
    /// one whose `tick` equals the runtime's current `time.tick`.
    ///
    /// The returned value is the report of the most recent successful step. The
    /// empty replacement is what systems observe through
    /// [`SystemContext::changes`] during the next step until that step commits
    /// and installs its own report.
    pub fn take_changes(&mut self) -> SceneChanges {
        std::mem::replace(&mut self.last_changes, SceneChanges::empty(self.time.tick))
    }

    /// A copy of the current clock.
    #[must_use]
    pub fn time(&self) -> SimTime {
        self.time
    }

    /// The configured fixed step in nanoseconds.
    #[must_use]
    pub fn fixed_dt_ns(&self) -> u64 {
        self.time.fixed_dt_ns
    }

    /// Completed fixed-step count (`time.tick`).
    #[must_use]
    pub fn tick_count(&self) -> u64 {
        self.time.tick
    }

    /// Unconsumed frame time in nanoseconds (always `< fixed_dt_ns` after an
    /// `advance` call on an unchanged fixed step).
    #[must_use]
    pub fn accumulator_ns(&self) -> u64 {
        self.accumulator_ns
    }

    /// Cumulative whole steps discarded by the spiral guard across all
    /// [`SceneRuntime::advance`] calls (saturating).
    #[must_use]
    pub fn dropped_steps(&self) -> u64 {
        self.dropped_steps
    }

    /// Report of the most recent successful step; unchanged by failed steps.
    #[must_use]
    pub fn last_report(&self) -> Option<StepReport> {
        self.last_report
    }

    /// Discards any accumulated sub-step time. Completed ticks and the
    /// cumulative dropped-step counter are unchanged.
    pub fn reset_accumulator(&mut self) {
        self.accumulator_ns = 0;
    }

    /// Replaces the simulation clock, for example when constructing overflow
    /// edge cases.
    ///
    /// `time.fixed_dt_ns` must be in `1..=`[`crate::MAX_FIXED_DT_NS`] and
    /// `time.delta_ns` must equal `time.fixed_dt_ns`. The accumulator and the
    /// dropped-step counter are not modified; changing `fixed_dt_ns` here does
    /// not rescale an existing accumulator remainder (if it makes the
    /// remainder `>= fixed_dt_ns`, [`SceneRuntime::checkpoint`] rejects the
    /// state until the accumulator is reset or advanced again).
    pub fn set_time(&mut self, time: SimTime) -> Result<(), SceneRuntimeError> {
        validate_fixed_dt(time.fixed_dt_ns)?;
        if time.delta_ns != time.fixed_dt_ns {
            return Err(SceneRuntimeError::InvalidTime(format!(
                "delta_ns ({}) must equal fixed_dt_ns ({})",
                time.delta_ns, time.fixed_dt_ns
            )));
        }
        self.time = time;
        Ok(())
    }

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
    fn capture_system_states(&self) -> Result<BTreeMap<String, String>, SceneRuntimeError> {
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

    fn restore(&mut self, snapshot: RuntimeSnapshot) {
        self.scene = snapshot.scene;
        self.resources = snapshot.resources;
        self.events = snapshot.events;
        self.timers = snapshot.timers;
        self.time = snapshot.time;
    }

    /// Runs one deterministic fixed step.
    ///
    /// 1. The schedule order is validated. A schedule error returns
    ///    [`SceneRuntimeError::Schedule`] and changes nothing.
    /// 2. Clock overflow (`tick + 1` or `elapsed_ns + delta_ns`) is checked.
    ///    On overflow [`SceneRuntimeError::TimeOverflow`] is returned before
    ///    any system runs and nothing changes.
    /// 3. The scene, resources, events, timers and clock are snapshotted.
    /// 4. Every timer in `timers` is ticked once with `step_time.delta_ns`
    ///    (`Timers::tick_all`, ascending name order) **before** any system
    ///    runs. Systems therefore see the already-advanced timer state.
    /// 5. Enabled systems run in validated order. Sequential systems receive a
    ///    [`SystemContext`] with mutable access to scene, resources, events
    ///    and timers, an empty per-system [`Commands`] queue, and the
    ///    previous successful step's [`SceneChanges`]. Each system sees the
    ///    pre-step clock: for step `k` (0-based) `time.tick == k`,
    ///    `time.elapsed_ns == k * fixed_dt_ns` and `time.delta_ns ==
    ///    fixed_dt_ns`.
    /// 6. Maximal runs of consecutive enabled parallel systems in the plan
    ///    form parallel groups that run simultaneously on scoped threads with
    ///    read-only [`ParallelContext`] snapshots (the readers see the scene,
    ///    resources, ticked timers and previous changes at the moment the group
    ///    starts, including all earlier flushes; group members never see each
    ///    other's effects). All threads of a group run to completion; the first
    ///    `Err` in plan order fails the step with
    ///    [`SceneRuntimeError::SystemFailed`]. On success, all emitted events
    ///    are merged into the runtime queue in plan order (stamped with the
    ///    step's 0-based tick), then each output's [`Commands`] are flushed in
    ///    plan order. A flush failure fails the step with
    ///    [`SceneRuntimeError::CommandFailed`].
    /// 7. A sequential system's [`Commands`] are applied in FIFO order
    ///    immediately after that system returns `Ok`, so later systems and
    ///    stages see the result. A command failure fails the step with
    ///    [`SceneRuntimeError::CommandFailed`] naming the stage, system and
    ///    [`crate::CommandError`].
    /// 8. If a system or command fails, the scene, resources, events, timers
    ///    and clock are restored to the snapshot (the accumulator and
    ///    `last_changes` are untouched), the remaining systems are skipped,
    ///    and the error is returned. State stored inside systems is *not*
    ///    rolled back, and command queues are discarded so pending handles
    ///    never leak into later steps. A panic inside a parallel system is not
    ///    caught; it propagates out of `step` after the group's threads finish
    ///    (see [`ParallelSystem`]) without rolling the step back.
    /// 9. On success `time.tick` increases by one, `time.elapsed_ns` grows by
    ///    `time.delta_ns`, and the [`StepReport`] describes the completed step
    ///    (`report.tick == k + 1`) including `systems_run`, `events_emitted`,
    ///    `scene_events`, `commands_applied` and `parallel_groups`. The scene
    ///    snapshot taken in step 3 is compared with the final scene (after all
    ///    direct edits and command flushes) and stored as the new change
    ///    report with `tick == next_tick`, visible to the next step through
    ///    [`SystemContext::changes`] and via [`SceneRuntime::changes`].
    pub fn step(&mut self) -> Result<StepReport, SceneRuntimeError> {
        let plan = self
            .schedule
            .execution_plan()
            .map_err(SceneRuntimeError::Schedule)?;
        let overflow = SceneRuntimeError::TimeOverflow {
            tick: self.time.tick,
            elapsed_ns: self.time.elapsed_ns,
            delta_ns: self.time.delta_ns,
        };
        let next_tick = self.time.tick.checked_add(1).ok_or(overflow.clone())?;
        let next_elapsed = self
            .time
            .elapsed_ns
            .checked_add(self.time.delta_ns)
            .ok_or(overflow)?;

        let snapshot = RuntimeSnapshot {
            scene: self.scene.clone(),
            resources: self.resources.clone(),
            events: self.events.clone(),
            timers: self.timers.clone(),
            time: self.time,
        };
        let step_time = self.time;
        let emitted_before = self.events.emitted_total();

        // Automatic timer tick: before any system runs.
        let _ = self.timers.tick_all(step_time.delta_ns);

        let mut systems_run = 0usize;
        let mut commands_applied = 0usize;
        let mut parallel_groups = 0usize;
        let mut cursor = 0usize;
        while cursor < plan.len() {
            let vec_index = plan[cursor];
            if self.schedule.systems[vec_index].is_parallel() {
                let start = cursor;
                while cursor < plan.len() && self.schedule.systems[plan[cursor]].is_parallel() {
                    cursor += 1;
                }
                let group = &plan[start..cursor];
                systems_run += group.len();
                parallel_groups += 1;
                let meta: Vec<(Stage, String)> = group
                    .iter()
                    .map(|&index| {
                        let entry = &self.schedule.systems[index];
                        (entry.stage, entry.name.clone())
                    })
                    .collect();
                let outputs = match self.run_parallel_group(group, &step_time) {
                    Ok(outputs) => outputs,
                    Err((offset, error)) => {
                        let (stage, system) = meta[offset].clone();
                        self.restore(snapshot);
                        return Err(SceneRuntimeError::SystemFailed {
                            stage,
                            system,
                            error,
                        });
                    }
                };
                let mut command_batches: Vec<Commands> = Vec::with_capacity(outputs.len());
                for (offset, output) in outputs.into_iter().enumerate() {
                    let (commands, events) = output.into_parts();
                    for (event_name, payload) in events {
                        if let Err(error) = self.events.emit(step_time.tick, &event_name, payload) {
                            let (stage, system) = meta[offset].clone();
                            self.restore(snapshot);
                            return Err(SceneRuntimeError::SystemFailed {
                                stage,
                                system,
                                error: SystemError::from(error),
                            });
                        }
                    }
                    command_batches.push(commands);
                }
                for (offset, mut commands) in command_batches.into_iter().enumerate() {
                    let count = commands.len();
                    if let Err(error) = commands.apply(&mut self.scene) {
                        let (stage, system) = meta[offset].clone();
                        self.restore(snapshot);
                        return Err(SceneRuntimeError::CommandFailed {
                            stage,
                            system,
                            error,
                        });
                    }
                    commands_applied += count;
                }
            } else {
                cursor += 1;
                systems_run += 1;
                let (stage, name) = {
                    let entry = &self.schedule.systems[vec_index];
                    (entry.stage, entry.name.clone())
                };
                let mut commands = Commands::new();
                let result = {
                    let last_changes = &self.last_changes;
                    let mut ctx = SystemContext {
                        time: &step_time,
                        scene: &mut self.scene,
                        resources: &mut self.resources,
                        events: &mut self.events,
                        timers: &mut self.timers,
                        commands: &mut commands,
                        changes: last_changes,
                    };
                    match &mut self.schedule.systems[vec_index].kind {
                        SystemKind::Sequential(system) => system.run(&mut ctx),
                        SystemKind::Parallel(_) => unreachable!("parallel entries are grouped"),
                    }
                };
                match result {
                    Ok(()) => {
                        let count = commands.len();
                        if let Err(error) = commands.apply(&mut self.scene) {
                            self.restore(snapshot);
                            return Err(SceneRuntimeError::CommandFailed {
                                stage,
                                system: name,
                                error,
                            });
                        }
                        commands_applied += count;
                    }
                    Err(error) => {
                        self.restore(snapshot);
                        return Err(SceneRuntimeError::SystemFailed {
                            stage,
                            system: name,
                            error,
                        });
                    }
                }
            }
        }

        self.time.tick = next_tick;
        self.time.elapsed_ns = next_elapsed;
        let changes = SceneChanges::diff(&snapshot.scene, &self.scene, next_tick);
        let emitted = self.events.emitted_total().saturating_sub(emitted_before);
        let report = StepReport {
            tick: next_tick,
            elapsed_ns: next_elapsed,
            systems_run,
            events_emitted: usize::try_from(emitted).unwrap_or(usize::MAX),
            scene_events: self.scene.queued_event_count(),
            commands_applied,
            parallel_groups,
        };
        self.last_changes = changes;
        self.last_report = Some(report);
        Ok(report)
    }

    /// Runs one parallel group on scoped threads.
    ///
    /// Returns outputs in plan order on success, or the plan offset and error
    /// of the first failing system in plan order. Every thread of the group is
    /// joined before returning (or before a panic is resumed).
    fn run_parallel_group(
        &mut self,
        group: &[usize],
        step_time: &SimTime,
    ) -> Result<Vec<ParallelOutput>, (usize, SystemError)> {
        let plan_len = group.len();
        let mut by_schedule_index: Vec<usize> = (0..plan_len).collect();
        by_schedule_index.sort_by_key(|&offset| group[offset]);

        let mut remaining: &mut [SystemEntry] = &mut self.schedule.systems;
        let mut base = 0usize;
        let mut sorted: Vec<(usize, &mut SystemEntry)> = Vec::with_capacity(plan_len);
        for &offset in &by_schedule_index {
            let vec_index = group[offset];
            let (_, tail) = split_slice_at(remaining, vec_index - base);
            let (entry, tail) = split_first_entry(tail);
            sorted.push((offset, entry));
            remaining = tail;
            base = vec_index + 1;
        }
        let mut slots: Vec<Option<&mut (dyn ParallelSystem + 'static)>> =
            (0..plan_len).map(|_| None).collect();
        for (offset, entry) in sorted {
            match &mut entry.kind {
                SystemKind::Parallel(system) => slots[offset] = Some(system.as_mut()),
                SystemKind::Sequential(_) => {
                    unreachable!("parallel group contains a sequential system")
                }
            }
        }

        let time = *step_time;
        let ctx = ParallelContext {
            time: &time,
            scene: &self.scene,
            resources: &self.resources,
            timers: &self.timers,
            changes: &self.last_changes,
        };
        let ctx = &ctx;
        let results: Vec<Result<ParallelOutput, SystemError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = slots
                .into_iter()
                .map(|slot| {
                    let system = slot.expect("parallel group slot is filled");
                    scope.spawn(move || system.run(ctx))
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| match handle.join() {
                    Ok(result) => result,
                    Err(payload) => std::panic::resume_unwind(payload),
                })
                .collect()
        });

        let mut outputs = Vec::with_capacity(plan_len);
        let mut first_error: Option<(usize, SystemError)> = None;
        for (offset, result) in results.into_iter().enumerate() {
            match result {
                Ok(output) => outputs.push(output),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some((offset, error));
                    }
                }
            }
        }
        if let Some((offset, error)) = first_error {
            return Err((offset, error));
        }
        Ok(outputs)
    }

    /// Advances the fixed-step accumulator by one frame and runs due steps.
    ///
    /// Semantics:
    ///
    /// - `max_steps == 0` is rejected with
    ///   [`SceneRuntimeError::InvalidMaxSteps`] (wrapped in [`AdvanceError`]);
    ///   the accumulator is unchanged.
    /// - The schedule is validated first; an invalid order fails with
    ///   [`SceneRuntimeError::Schedule`] and leaves the accumulator unchanged.
    /// - `frame_dt_ns == 0` runs no steps and returns an empty report
    ///   (`steps_run == 0`, `last == None`).
    /// - Frame time is added to `accumulator_ns` with saturating arithmetic.
    ///   `wanted = accumulator_ns / fixed_dt_ns` whole steps are due;
    ///   `to_run = min(wanted, max_steps)` steps are executed with
    ///   [`SceneRuntime::step`] and the remaining `wanted - to_run` whole steps
    ///   are discarded by the spiral guard and added to the cumulative
    ///   `dropped_steps` counter.
    /// - After the call the accumulator holds only the sub-step remainder
    ///   (`accumulator_ns % fixed_dt_ns`, always `< fixed_dt_ns`), whether the
    ///   whole steps ran, were dropped, or were abandoned by a failure.
    /// - Each executed step is committed independently: if step `k` fails,
    ///   steps `0..k` stay applied, step `k` is rolled back to its pre-step
    ///   state, and the returned [`AdvanceError`] carries
    ///   `steps_run == k`, `dropped_steps` for this call, the accumulator
    ///   remainder and the underlying [`SceneRuntimeError`]. Steps planned but
    ///   not reached are abandoned (not counted as dropped).
    pub fn advance(
        &mut self,
        frame_dt_ns: u64,
        max_steps: u32,
    ) -> Result<AdvanceReport, AdvanceError> {
        let fail = |steps_run: u32, dropped_steps: u64, accumulator_ns: u64, error| AdvanceError {
            steps_run,
            dropped_steps,
            accumulator_ns,
            error,
        };
        if max_steps == 0 {
            return Err(fail(
                0,
                0,
                self.accumulator_ns,
                SceneRuntimeError::InvalidMaxSteps,
            ));
        }
        if let Err(error) = self.validate() {
            return Err(fail(0, 0, self.accumulator_ns, error));
        }
        if frame_dt_ns == 0 {
            return Ok(AdvanceReport {
                steps_run: 0,
                dropped_steps: 0,
                last: None,
                accumulator_ns: self.accumulator_ns,
            });
        }

        let fixed_dt_ns = self.time.fixed_dt_ns;
        let total = self.accumulator_ns.saturating_add(frame_dt_ns);
        let wanted = total / fixed_dt_ns;
        let to_run = wanted.min(u64::from(max_steps));
        let dropped = wanted - to_run;
        self.accumulator_ns = total % fixed_dt_ns;
        self.dropped_steps = self.dropped_steps.saturating_add(dropped);

        let mut steps_run: u32 = 0;
        let mut last: Option<StepReport> = None;
        for _ in 0..to_run {
            match self.step() {
                Ok(report) => {
                    steps_run += 1;
                    last = Some(report);
                }
                Err(error) => {
                    return Err(fail(steps_run, dropped, self.accumulator_ns, error));
                }
            }
        }
        Ok(AdvanceReport {
            steps_run,
            dropped_steps: dropped,
            last,
            accumulator_ns: self.accumulator_ns,
        })
    }
}

fn split_slice_at<T>(slice: &mut [T], mid: usize) -> (&mut [T], &mut [T]) {
    slice.split_at_mut(mid)
}

fn split_first_entry<T>(slice: &mut [T]) -> (&mut T, &mut [T]) {
    let (first, rest) = slice
        .split_first_mut()
        .expect("parallel group schedule index is in range");
    (first, rest)
}
