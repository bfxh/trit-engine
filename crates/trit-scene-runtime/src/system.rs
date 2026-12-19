//! The [`System`] trait and the per-system [`SystemContext`].

use trit_scene::{ComponentValue, EntityId, Scene, SceneError};

use crate::changes::SceneChanges;
use crate::commands::Commands;
use crate::error::SystemError;
use crate::events::Events;
use crate::query::SceneQuery;
use crate::resources::Resources;
use crate::time::SimTime;
use crate::timers::Timers;

/// A unit of simulation logic executed once per fixed step.
///
/// Systems keep their own state across steps through `&mut self`. That state
/// is **not** rolled back when a step fails; only scene, resources, events,
/// timers and clock are transactional (see [`crate::SceneRuntime::step`]).
/// Systems may edit the scene directly through [`SystemContext::scene`] or
/// enqueue deferred mutations in [`SystemContext::commands`], which the runtime
/// applies in FIFO order right after the system returns `Ok`.
///
/// Any closure `FnMut(&mut SystemContext<'_>) -> Result<(), SystemError>` is
/// also a `System`.
///
/// # System state and checkpoints
///
/// A system may persist its private state across
/// [`crate::SceneRuntime::checkpoint`] /
/// [`crate::SceneRuntime::restore_checkpoint`] by implementing
/// [`System::save_state`] and [`System::load_state`]. Both methods are
/// optional; the defaults make a system stateless (`save_state` returns `None`
/// and `load_state` accepts only the empty string).
///
/// - [`SceneRuntime::checkpoint`](crate::SceneRuntime::checkpoint) calls
///   `save_state()` on **every registered system** (sequential and parallel,
///   enabled or disabled) in ascending system-name byte order. A returned
///   `Some(state)` is stored under the system's registered name; `None` means
///   "no state". `Some("")` is a real, stored state and is distinct from
///   `None`.
/// - State text is arbitrary UTF-8. Each state is limited to
///   [`MAX_SYSTEM_STATE_BYTES`](crate::MAX_SYSTEM_STATE_BYTES) (256 KiB) and
///   the sum of all system states in one checkpoint is limited to
///   [`MAX_SYSTEM_STATES_BYTES`](crate::MAX_SYSTEM_STATES_BYTES) (32 MiB); a
///   larger state makes `SceneRuntime::checkpoint` fail with
///   [`SceneRuntimeError::InvalidSystemState`](crate::SceneRuntimeError::InvalidSystemState).
/// - [`SceneRuntime::restore_checkpoint`](crate::SceneRuntime::restore_checkpoint)
///   calls `load_state(state)` in ascending system-name byte order for every
///   entry of the checkpoint's system-state map, after validating that each
///   name is registered in the runtime's schedule (enabled or disabled).
///   Checkpoints without any system state (all version 1 checkpoints, and
///   version 2 checkpoints with an empty `system_states` section) never call
///   `load_state`; they leave the runtime's current system state untouched.
/// - `load_state` **must be failure-atomic**: when it returns `Err`, the
///   system must leave its own state unchanged. The runtime backs up every
///   target system with `save_state()` before calling any `load_state`; if a
///   later `load_state` fails, previously loaded systems are restored from
///   those backups (best effort, in reverse order) and the runtime's own data
///   stays untouched. A system whose `save_state()` returns `None` provides no
///   backup and therefore cannot be rolled back by the runtime — such a system
///   is responsible for its own failure atomicity.
/// - Backups restored with `load_state(backup)` follow the same contract; a
///   backup restoration failure is ignored so that every earlier system gets a
///   chance to be restored.
///
/// State is only saved and restored through checkpoints; regular steps never
/// call these methods.
pub trait System {
    /// Runs the system for one step.
    ///
    /// Returning `Err` aborts the step: all remaining systems are skipped and
    /// the runtime restores scene, resources, events, timers and clock to their
    /// pre-step state before reporting the failure. Commands queued before the
    /// error are discarded; commands of a successful system are flushed
    /// immediately after it returns, and a flush failure also rolls the step
    /// back (reported as [`crate::SceneRuntimeError::CommandFailed`]).
    fn run(&mut self, ctx: &mut SystemContext<'_>) -> Result<(), SystemError>;

    /// Captures this system's private state for a checkpoint.
    ///
    /// Returning `None` (the default) means the system has no state to store.
    /// Returning `Some(text)` stores `text` under the system's registered
    /// name; `Some("")` is a valid (non-empty) entry that will later be passed
    /// to [`System::load_state`] as `""`. The text must not exceed
    /// [`MAX_SYSTEM_STATE_BYTES`](crate::MAX_SYSTEM_STATE_BYTES).
    fn save_state(&self) -> Option<String> {
        None
    }

    /// Restores private state previously returned by [`System::save_state`].
    ///
    /// The default implementation accepts only the empty string (matching a
    /// stateless system) and rejects any non-empty state with
    /// `"system does not accept state"`. A stateful system must implement both
    /// `save_state` and `load_state`.
    ///
    /// **Failure atomicity:** if `load_state` returns `Err`, it must leave the
    /// system's own state unchanged. The runtime relies on this to keep
    /// checkpoint restore atomic when a later system fails to load.
    fn load_state(&mut self, state: &str) -> Result<(), String> {
        if state.is_empty() {
            Ok(())
        } else {
            Err("system does not accept state".to_owned())
        }
    }
}

impl<F> System for F
where
    F: FnMut(&mut SystemContext<'_>) -> Result<(), SystemError>,
{
    fn run(&mut self, ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
        self(ctx)
    }
}

/// Everything one system may read or modify during a step.
///
/// While step `k` (0-based) executes, `time.tick == k` and
/// `time.elapsed_ns == k * fixed_dt_ns`; `time.delta_ns == time.fixed_dt_ns`.
/// After the step succeeds, the runtime advances the clock by one tick.
///
/// Before any system runs, the runtime ticks every timer in `timers` by
/// `time.delta_ns`, so systems observe the already-advanced timer state.
/// Commands queued in `commands` are applied when this system returns `Ok`;
/// `changes` is the previous successful step's change report.
pub struct SystemContext<'a> {
    /// Clock at the start of the current step (`tick` is the 0-based step index).
    pub time: &'a SimTime,
    /// Mutable access to the scene.
    pub scene: &'a mut Scene,
    /// Mutable access to named resources.
    pub resources: &'a mut Resources,
    /// Mutable access to the runtime event queue.
    pub events: &'a mut Events,
    /// Mutable access to the runtime timer collection, already ticked for the
    /// current step by `time.delta_ns`.
    pub timers: &'a mut Timers,
    /// Deferred command queue for this system only. It starts empty, and the
    /// runtime flushes it in FIFO order immediately after the system returns
    /// `Ok`; pending handles never carry over to other systems or steps.
    pub commands: &'a mut Commands,
    /// Read-only change report of the **previous** successful step:
    /// after step `k - 1` committed, `changes.tick == k` and its records
    /// describe how step `k - 1` changed the scene (including its command
    /// flushes). On the first step (and right after construction, restore or
    /// [`crate::SceneRuntime::take_changes`]) it is an empty report with
    /// `tick == time.tick`. The report for the current step is produced after
    /// all systems and flushes complete and becomes visible to the next step
    /// through this field and [`crate::SceneRuntime::changes`].
    pub changes: &'a SceneChanges,
}

impl SystemContext<'_> {
    /// Runs `query` against the current scene (helper around [`SceneQuery::run`]).
    pub fn query(&self, query: &SceneQuery) -> Result<Vec<EntityId>, SceneError> {
        query.run(self.scene)
    }

    /// The 0-based index of the step being executed (`self.time.tick`).
    #[must_use]
    pub fn step_tick(&self) -> u64 {
        self.time.tick
    }

    /// Emits an event stamped with the current step tick (`self.time.tick`).
    ///
    /// Shorthand for `self.events.emit(self.time.tick, name, payload)`.
    pub fn emit(
        &mut self,
        name: &str,
        payload: impl Into<ComponentValue>,
    ) -> Result<(), SystemError> {
        let tick = self.time.tick;
        self.events
            .emit(tick, name, payload)
            .map_err(SystemError::from)
    }
}
