#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! **Generic scene runtime** — deterministic fixed-step scheduling, systems,
//! queries, resources, events, timers, deferred commands, change detection,
//! parallel systems and checkpoints for [`trit_scene::Scene`].
//!
//! This crate is `std`-only, has no dependencies besides `trit-scene`, and is
//! independent of any body-physics data or World frame loop.
//!
//! - **Time** ([`SimTime`], [`SceneRuntime::step`]): a fixed step of
//!   `fixed_dt_ns` nanoseconds in `1..=`[`MAX_FIXED_DT_NS`]. While step `k`
//!   (0-based) runs, systems see `ctx.time.tick == k` and
//!   `elapsed_ns == k * fixed_dt_ns`; after a successful step `tick` becomes
//!   `k + 1` and `elapsed_ns` grows by `delta_ns == fixed_dt_ns`.
//! - **Schedule** ([`Schedule`], [`Stage`], [`Order`]): sequential and
//!   parallel systems are grouped by stage (`First < PreUpdate < Update <
//!   PostUpdate < Last`) and share one namespace and one constraint graph.
//!   Within a stage explicit `before`/`after` constraints are resolved by
//!   Kahn's algorithm, always picking the smallest registration index among
//!   ready systems. The order is validated by [`Schedule::ordered_systems`]
//!   and again at the start of every [`SceneRuntime::step`] /
//!   [`SceneRuntime::advance`].
//! - **Atomic steps** ([`SceneRuntime::step`]): before running any system the
//!   runtime snapshots the scene, resources, events, timers and clock. If any
//!   system returns `Err` or a command flush fails, all five are restored to
//!   their pre-step state and [`SceneRuntimeError::SystemFailed`] or
//!   [`SceneRuntimeError::CommandFailed`] names the stage, system and error.
//!   State stored inside systems themselves is not rolled back. A clock
//!   overflow is reported as [`SceneRuntimeError::TimeOverflow`] before any
//!   system runs.
//! - **Timers** ([`Timer`], [`Timers`]): one-shot and repeating nanosecond
//!   timers. The runtime owns a named [`Timers`] collection; every step ticks
//!   all timers by `step_time.delta_ns` in ascending name order **before**
//!   systems run, so `ctx.timers` is already advanced. Rollback restores the
//!   collection.
//! - **Deferred commands** ([`Commands`], [`CommandTarget`],
//!   [`PendingEntity`]): each sequential system (and each parallel system
//!   output) gets its own FIFO command queue. After the execution unit
//!   succeeds, the runtime applies its commands in FIFO order so later systems
//!   and stages see the result; a failing command rolls back the whole step
//!   with [`SceneRuntimeError::CommandFailed`]. Pending entity handles created
//!   by `spawn`/`instantiate_prefab` can be referenced by later commands of
//!   the same queue and never leak across systems or steps.
//! - **Change detection** ([`SceneChanges`]): after each successful step the
//!   runtime compares the pre-step scene snapshot with the final scene
//!   (including direct edits and command flushes) and stores a deterministic,
//!   bounded report of spawned/despawned entities, component changes and
//!   reparented entities. Systems read the previous successful step's report
//!   through `ctx.changes`; [`SceneRuntime::changes`] and
//!   [`SceneRuntime::take_changes`] expose it between steps. Failed steps
//!   leave the report untouched.
//! - **Parallel systems** ([`ParallelSystem`], [`ParallelContext`],
//!   [`ParallelOutput`]): consecutive enabled parallel systems in the plan
//!   run as one group on scoped threads with read-only snapshots of scene,
//!   resources, timers and previous changes, returning validated events and
//!   commands that are merged in plan order. Group members never see each
//!   other's effects; sequential systems and parallel groups form barriers.
//! - **Event subscriptions** ([`EventFilter`], [`SubscriptionId`],
//!   [`Events::subscribe`], [`Events::poll_events`]): sequence-based
//!   subscriptions receive only events emitted after subscribing, never return
//!   a record twice, count capacity-evicted unread matches as missed, and are
//!   part of rollback and checkpoints.
//! - **Checkpoints** ([`SceneRuntimeCheckpoint`]): deterministic versioned
//!   text capturing canonical scene text, resources, events (with counters and
//!   subscriptions), timers, clock, accumulator, dropped steps and — in
//!   version 2 — the private state reported by registered systems
//!   ([`System::save_state`] / [`ParallelSystem::save_state`], saved and
//!   restored in ascending system-name byte order for all registered systems,
//!   enabled or disabled). A checkpoint with no system state emits the exact
//!   version 1 bytes (`trit-scene-runtime-checkpoint 1`); otherwise version 2
//!   text (`trit-scene-runtime-checkpoint 2`, bounded by
//!   [`MAX_CHECKPOINT_BYTES`], per-state limit [`MAX_SYSTEM_STATE_BYTES`],
//!   total state limit [`MAX_SYSTEM_STATES_BYTES`]). `from_text` accepts both
//!   versions; `to_text_v2`/`try_to_text_v2` always emit version 2 for
//!   migration. [`SceneRuntime::restore_checkpoint`] validates everything
//!   first, rejects unknown system names with
//!   [`SceneRuntimeError::CheckpointSystemMismatch`], loads system states in
//!   name order with rollback on failure, and replaces runtime state
//!   atomically; fixed-step mismatches are rejected with
//!   [`SceneRuntimeError::CheckpointFixedStepMismatch`]. The schedule itself
//!   is never part of a checkpoint; version 1 checkpoints (no system states)
//!   never call `load_state` and preserve current system state.
//! - **Fixed-step accumulator** ([`SceneRuntime::advance`]): frame time is
//!   accumulated in `accumulator_ns`; whole fixed steps run up to `max_steps`
//!   (the spiral guard). Excess whole steps are discarded and counted in
//!   `dropped_steps`, while the sub-step remainder stays in the accumulator.
//! - **Queries** ([`SceneQuery`]): validated composable filters returning
//!   matching [`trit_scene::EntityId`]s in ascending order.
//! - **Resources** ([`Resources`]): named, validated
//!   [`trit_scene::ComponentValue`]s in a deterministic `BTreeMap` with a
//!   capacity of [`MAX_RESOURCES`].
//! - **Events** ([`Events`], [`EventRecord`]): a bounded FIFO queue that drops
//!   the oldest record on overflow and counts drops. It is independent of the
//!   scene's own lifecycle event queue ([`trit_scene::SceneEvent`]).

mod changes;
mod checkpoint;
mod commands;
mod error;
mod events;
mod parallel;
mod query;
mod resources;
mod runtime;
mod schedule;
mod system;
mod time;
mod timer;
mod timers;

pub use changes::{ComponentChange, ComponentChangeKind, SceneChanges, MAX_CHANGE_RECORDS};
pub use checkpoint::{
    SceneRuntimeCheckpoint, CHECKPOINT_HEADER, CHECKPOINT_HEADER_V2, MAX_CHECKPOINT_BYTES,
    MAX_SYSTEM_STATES_BYTES, MAX_SYSTEM_STATE_BYTES,
};
pub use commands::{CommandError, CommandTarget, Commands, PendingEntity, MAX_COMMANDS};
pub use error::{AdvanceError, SceneRuntimeError, SystemError};
pub use events::{
    EventError, EventFilter, EventRecord, Events, SubscriptionId, DEFAULT_EVENT_CAPACITY,
    MAX_EVENT_CAPACITY, MAX_SUBSCRIPTIONS,
};
pub use parallel::{ParallelContext, ParallelOutput, ParallelSystem};
pub use query::SceneQuery;
pub use resources::{Resources, MAX_RESOURCES};
pub use runtime::{AdvanceReport, SceneRuntime, StepReport};
pub use schedule::{Order, Schedule, ScheduleError, Stage, MAX_SYSTEMS, MAX_SYSTEM_NAME_BYTES};
pub use system::{System, SystemContext};
pub use time::{SimTime, MAX_FIXED_DT_NS};
pub use timer::{Timer, TimerError};
pub use timers::{Timers, MAX_TIMERS};
