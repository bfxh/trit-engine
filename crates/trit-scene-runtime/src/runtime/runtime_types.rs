//! `StepReport`, `AdvanceReport`, `RuntimeSnapshot`, `SceneRuntime` and small slice helpers.
//!
//! Split out of `runtime.rs` in round 107; same code, own module.

use super::*;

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
pub(super) struct RuntimeSnapshot {
    pub(super) scene: Scene,
    pub(super) resources: Resources,
    pub(super) events: Events,
    pub(super) timers: Timers,
    pub(super) time: SimTime,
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
    pub(super) scene: Scene,
    pub(super) schedule: Schedule,
    pub(super) resources: Resources,
    pub(super) events: Events,
    pub(super) timers: Timers,
    pub(super) time: SimTime,
    pub(super) accumulator_ns: u64,
    pub(super) dropped_steps: u64,
    pub(super) last_report: Option<StepReport>,
    pub(super) last_changes: SceneChanges,
}

pub(super) fn split_slice_at<T>(slice: &mut [T], mid: usize) -> (&mut [T], &mut [T]) {
    slice.split_at_mut(mid)
}

pub(super) fn split_first_entry<T>(slice: &mut [T]) -> (&mut T, &mut [T]) {
    let (first, rest) = slice
        .split_first_mut()
        .expect("parallel group schedule index is in range");
    (first, rest)
}
