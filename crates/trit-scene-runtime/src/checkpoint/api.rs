//! `SceneRuntimeCheckpoint`: accessors and builders.
//!
//! Split out of `checkpoint.rs` in round 107; same code, own module.

use super::*;

impl SceneRuntimeCheckpoint {
    /// The captured canonical scene text.
    #[must_use]
    pub fn scene_text(&self) -> &str {
        &self.scene_text
    }

    /// The captured named resources.
    #[must_use]
    pub fn resources(&self) -> &Resources {
        &self.resources
    }

    /// The captured runtime event queue including counters, sequence number
    /// and subscriptions.
    #[must_use]
    pub fn events(&self) -> &Events {
        &self.events
    }

    /// The captured named timers.
    #[must_use]
    pub fn timers(&self) -> &Timers {
        &self.timers
    }

    /// The captured simulation clock.
    #[must_use]
    pub fn time(&self) -> SimTime {
        self.time
    }

    /// The configured fixed step stored in the captured clock, in nanoseconds.
    #[must_use]
    pub fn fixed_dt_ns(&self) -> u64 {
        self.time.fixed_dt_ns
    }

    /// The captured accumulator remainder in nanoseconds.
    #[must_use]
    pub fn accumulator_ns(&self) -> u64 {
        self.accumulator_ns
    }

    /// The captured cumulative dropped-step counter.
    #[must_use]
    pub fn dropped_steps(&self) -> u64 {
        self.dropped_steps
    }

    /// The captured private state of registered systems, keyed by registered
    /// system name in ascending byte order.
    ///
    /// A map entry with an empty string value is a real state (`Some("")` from
    /// `save_state`) and is distinct from a missing entry (`None`).
    #[must_use]
    pub fn system_states(&self) -> &BTreeMap<String, String> {
        &self.system_states
    }

    /// Text format version emitted by [`SceneRuntimeCheckpoint::to_text`]:
    /// `2` when this checkpoint carries any system state or was parsed from /
    /// converted to version 2 text, `1` otherwise.
    #[must_use]
    pub fn format_version(&self) -> u32 {
        if self.emit_v2 || !self.system_states.is_empty() {
            2
        } else {
            1
        }
    }

    /// Returns a copy of this checkpoint with `system_states` attached.
    ///
    /// Every name must satisfy the schedule's system-name rule (1..=64 bytes,
    /// no control characters), each state must be at most
    /// [`MAX_SYSTEM_STATE_BYTES`] and the sum of all states must be at most
    /// [`MAX_SYSTEM_STATES_BYTES`]; violations return
    /// [`SceneRuntimeError::InvalidSystemState`]. Attaching a non-empty map
    /// makes [`SceneRuntimeCheckpoint::to_text`] emit version 2 text; attaching
    /// an empty map leaves the emitted version unchanged. This builder does
    /// not check the names against any schedule.
    pub fn with_system_states(
        mut self,
        system_states: BTreeMap<String, String>,
    ) -> Result<Self, SceneRuntimeError> {
        validate_system_state_map(&system_states)?;
        if !system_states.is_empty() {
            self.emit_v2 = true;
        }
        self.system_states = system_states;
        Ok(self)
    }
}
