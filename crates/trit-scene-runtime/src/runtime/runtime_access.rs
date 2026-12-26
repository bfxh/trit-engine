//! `SceneRuntime`: constructors and accessors for scene, schedule, resources, events, timers, time and reports.
//!
//! Split out of `runtime.rs` in round 107; same code, own module.

use super::*;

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
}
