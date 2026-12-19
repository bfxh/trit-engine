//! Parallel systems: read-only execution over a step snapshot with deferred
//! commands and events.

use trit_scene::{validate_component_name, ComponentValue, EntityId, Scene, SceneError};

use crate::changes::SceneChanges;
use crate::commands::Commands;
use crate::error::SystemError;
use crate::events::EventError;
use crate::query::SceneQuery;
use crate::resources::Resources;
use crate::time::SimTime;
use crate::timers::Timers;

/// A unit of simulation logic that runs concurrently with adjacent parallel
/// systems over a read-only snapshot of the step.
///
/// Unlike [`crate::System`], a `ParallelSystem` cannot mutate the scene,
/// resources, events, timers or change report directly. It receives a
/// [`ParallelContext`] with shared read-only references and returns a
/// [`ParallelOutput`] carrying deferred [`Commands`] and events:
///
/// - Every consecutive run of enabled parallel systems in the step's
///   execution plan forms one parallel group executed simultaneously on
///   scoped threads ([`crate::SceneRuntime::step`]). All systems in a group
///   observe the exact same snapshot: the scene, resources, timers and
///   previous-step changes as they were when the group started, after all
///   earlier sequential systems and groups flushed their commands. A system
///   never sees another group member's commands or events.
/// - A sequential system or a parallel group forms a barrier: its outputs are
///   merged and its commands flushed before the next unit runs.
/// - Outputs are merged in deterministic plan order after every thread of the
///   group has finished: all events first (stamped with `step_time.tick`),
///   then each system's command queue in plan order.
/// - If any system returns `Err`, the first error in plan order is reported
///   as [`crate::SceneRuntimeError::SystemFailed`] after all threads of the
///   group finished, and the whole step is rolled back (scene, resources,
///   events, timers and clock; the change report keeps the previous successful
///   step). Commands and events produced by other systems in the group are
///   discarded.
/// - A panic inside [`ParallelSystem::run`] is not caught: the scoped thread's
///   panic payload is resumed on the stepping thread after the remaining
///   scoped threads finish, and no rollback is performed for that step. State
///   stored inside systems (sequential or parallel) is never rolled back.
///
/// Systems keep their own state across steps through `&mut self`.
///
/// Like [`crate::System`], a `ParallelSystem` may persist private state across
/// checkpoints by overriding [`ParallelSystem::save_state`] and
/// [`ParallelSystem::load_state`]. Both methods have the same defaults,
/// ordering, size limits and failure-atomicity contract as the sequential
/// [`System`] methods: the runtime saves and restores parallel systems by
/// registered name in ascending byte order together with sequential systems,
/// including disabled ones. The blanket implementation for closures keeps the
/// stateless defaults (`save_state` returns `None`, `load_state` accepts only
/// the empty string).
pub trait ParallelSystem: Send {
    /// Runs the system for one step against a read-only snapshot.
    ///
    /// Returning `Err` fails the whole step after every system in the same
    /// parallel group has finished.
    fn run(&mut self, ctx: &ParallelContext<'_>) -> Result<ParallelOutput, SystemError>;

    /// Captures this system's private state for a checkpoint.
    ///
    /// Returns `None` by default; see [`crate::System::save_state`] for the
    /// exact checkpoint semantics, limits and ordering.
    fn save_state(&self) -> Option<String> {
        None
    }

    /// Restores private state previously returned by
    /// [`ParallelSystem::save_state`].
    ///
    /// The default implementation accepts only the empty string and rejects
    /// any non-empty state with `"system does not accept state"`. Must be
    /// failure-atomic: on `Err` the system's own state must be unchanged. See
    /// [`crate::System::load_state`].
    fn load_state(&mut self, state: &str) -> Result<(), String> {
        if state.is_empty() {
            Ok(())
        } else {
            Err("system does not accept state".to_owned())
        }
    }
}

impl<F> ParallelSystem for F
where
    F: FnMut(&ParallelContext<'_>) -> Result<ParallelOutput, SystemError> + Send,
{
    fn run(&mut self, ctx: &ParallelContext<'_>) -> Result<ParallelOutput, SystemError> {
        self(ctx)
    }
}

/// Read-only view of the runtime handed to each [`ParallelSystem`].
///
/// All references point at the snapshot taken when the parallel group starts:
/// the timer collection has already been ticked for the current step, and
/// `changes` is the previous successful step's change report (see
/// [`crate::SystemContext::changes`]). No member of a parallel group can
/// observe mutations made by another member.
pub struct ParallelContext<'a> {
    /// Clock at the start of the current step (`tick` is the 0-based step
    /// index; `delta_ns == fixed_dt_ns`).
    pub time: &'a SimTime,
    /// Read-only scene after all earlier units have been flushed.
    pub scene: &'a Scene,
    /// Read-only named resources.
    pub resources: &'a Resources,
    /// Read-only named timers, already ticked for this step.
    pub timers: &'a Timers,
    /// Change report of the previous successful step (empty at tick `0` on the
    /// first step).
    pub changes: &'a SceneChanges,
}

impl ParallelContext<'_> {
    /// Runs `query` against the current scene (helper around
    /// [`SceneQuery::run`]).
    pub fn query(&self, query: &SceneQuery) -> Result<Vec<EntityId>, SceneError> {
        query.run(self.scene)
    }

    /// The 0-based index of the step being executed (`self.time.tick`).
    #[must_use]
    pub fn step_tick(&self) -> u64 {
        self.time.tick
    }
}

/// Deferred effects produced by one [`ParallelSystem`]: a [`Commands`] queue
/// and a list of events to emit.
///
/// `ParallelOutput` is constructible (`new` / `Default`), and every effect
/// goes through validating helpers: [`ParallelOutput::commands_mut`] returns
/// the command queue (whose enqueue methods validate names, values and
/// transforms), and [`ParallelOutput::emit`] validates the event name and
/// payload exactly like [`crate::Events::emit`]. When the runtime merges the
/// output,
/// events are appended in `emit` order stamped with the step tick, then the
/// command queue is flushed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParallelOutput {
    commands: Commands,
    events: Vec<(String, ComponentValue)>,
}

impl ParallelOutput {
    /// Creates an empty output (no commands, no events).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues an event to emit when the step's events are merged.
    ///
    /// The name must satisfy the component-name rule (`[a-z0-9_.-]`, 1..=64
    /// bytes) and the payload must pass [`ComponentValue::validate`]. A
    /// rejected call changes nothing.
    pub fn emit(
        &mut self,
        name: &str,
        payload: impl Into<ComponentValue>,
    ) -> Result<(), EventError> {
        validate_component_name(name).map_err(|_| EventError::InvalidName(name.to_owned()))?;
        let payload = payload.into();
        payload.validate().map_err(EventError::InvalidValue)?;
        self.events.push((name.to_owned(), payload));
        Ok(())
    }

    /// Borrows the deferred command queue.
    #[must_use]
    pub fn commands(&self) -> &Commands {
        &self.commands
    }

    /// Mutably borrows the deferred command queue to enqueue commands.
    pub fn commands_mut(&mut self) -> &mut Commands {
        &mut self.commands
    }

    /// Borrows the queued `(name, payload)` events in emit order.
    #[must_use]
    pub fn events(&self) -> &[(String, ComponentValue)] {
        &self.events
    }

    /// Consumes the output, returning `(commands, events)` where `events` is
    /// the `(name, payload)` list in emit order.
    #[must_use]
    pub fn into_parts(self) -> (Commands, Vec<(String, ComponentValue)>) {
        (self.commands, self.events)
    }
}
