//! `SceneRuntime`: fixed-step advance, step and parallel group execution.
//!
//! Split out of `runtime.rs` in round 107; same code, own module.

use super::*;

impl SceneRuntime {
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
    pub(super) fn run_parallel_group(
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
