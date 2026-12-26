//! Checkpoint constants, error helper and the `SceneRuntimeCheckpoint` record.
//!
//! Split out of `checkpoint.rs` in round 107; same code, own module.

use super::*;

/// Largest accepted checkpoint text document (32 MiB).
pub const MAX_CHECKPOINT_BYTES: usize = 32 * 1024 * 1024;

/// Exact first line of a version 1 checkpoint text document.
pub const CHECKPOINT_HEADER: &str = "trit-scene-runtime-checkpoint 1";

/// Exact first line of a version 2 checkpoint text document.
pub const CHECKPOINT_HEADER_V2: &str = "trit-scene-runtime-checkpoint 2";

/// Largest accepted state text of a single system in a checkpoint (256 KiB).
pub const MAX_SYSTEM_STATE_BYTES: usize = 256 * 1024;

/// Largest accepted sum of all system state texts in one checkpoint (32 MiB).
pub const MAX_SYSTEM_STATES_BYTES: usize = 32 * 1024 * 1024;

pub(super) fn invalid(message: impl Into<String>) -> SceneRuntimeError {
    SceneRuntimeError::InvalidCheckpoint(message.into())
}

/// A complete, validated snapshot of a runtime's persistent state.
///
/// # Captured state
///
/// - The scene as canonical text ([`Scene::to_text`], bounded by
///   [`Scene::try_to_text`]).
/// - Named [`Resources`].
/// - The runtime [`Events`] queue: capacity, queued records, dropped and
///   emitted counters, the event sequence number, the next subscription id and
///   every subscription (filter, cursor and missed counter).
/// - Named [`Timers`] (each timer's full state).
/// - The [`SimTime`] clock, the accumulator remainder and the cumulative
///   dropped-step counter.
/// - The private state reported by registered systems ([`crate::System::save_state`]
///   / [`crate::ParallelSystem::save_state`]), keyed by registered system name
///   in a [`BTreeMap`] (ascending byte order).
///
/// # Not captured
///
/// The [`crate::Schedule`] itself (which systems exist, their stage, order
/// constraints, enabled flag and code) is never part of a checkpoint and is
/// never replaced by [`crate::SceneRuntime::restore_checkpoint`]. Systems are
/// only restored through their own `load_state` method when the checkpoint
/// carries system states; see [`crate::System`] for the ordering, limits and
/// failure-atomicity contract. In particular, only the runtime-owned
/// [`Timers`] collection is captured: a [`Timer`] kept inside a system's own
/// state is system state and must be serialized by that system itself.
/// `last_report` is not stored and becomes `None` after restore. The last
/// change report is not stored and is reset to an empty report at the restored
/// tick. The scene's own lifecycle event queue (`SceneEvent`s) and its
/// `dropped_events` counter are not part of the canonical scene text:
/// restoring parses the scene with [`Scene::from_text`], so the restored scene
/// starts with default limits, an empty lifecycle event queue and zero dropped
/// scene events.
#[derive(Clone, Debug)]
pub struct SceneRuntimeCheckpoint {
    pub(crate) scene_text: String,
    pub(crate) resources: Resources,
    pub(crate) events: Events,
    pub(crate) timers: Timers,
    pub(crate) time: SimTime,
    pub(crate) accumulator_ns: u64,
    pub(crate) dropped_steps: u64,
    pub(crate) system_states: BTreeMap<String, String>,
    /// `true` when this checkpoint was parsed from version 2 text: `to_text`
    /// then keeps emitting version 2 even if the state map is empty.
    pub(crate) emit_v2: bool,
}

/// Checkpoints compare by captured state: scene, resources, events, timers,
/// clock, accumulator, dropped steps and system states. The text version a
/// checkpoint emits (`to_text` vs `to_text_v2`) is not part of its state, so a
/// version 1 checkpoint and a version 2 checkpoint with the same data and no
/// system states compare equal.
impl PartialEq for SceneRuntimeCheckpoint {
    fn eq(&self, other: &Self) -> bool {
        self.scene_text == other.scene_text
            && self.resources == other.resources
            && self.events == other.events
            && self.timers == other.timers
            && self.time == other.time
            && self.accumulator_ns == other.accumulator_ns
            && self.dropped_steps == other.dropped_steps
            && self.system_states == other.system_states
    }
}

impl Eq for SceneRuntimeCheckpoint {}
