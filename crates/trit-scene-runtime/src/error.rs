//! Error types returned by systems, schedules and the runtime.

use std::fmt;

use trit_scene::SceneError;

use crate::commands::CommandError;
use crate::events::EventError;
use crate::schedule::{ScheduleError, Stage};

/// A lightweight failure returned by a [`crate::System`].
///
/// Any system error aborts the current step and triggers the runtime rollback
/// of scene, resources, events and clock. It can be built from `&str`,
/// `String`, [`SceneError`], [`EventError`] or [`SceneRuntimeError`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemError {
    message: String,
}

impl SystemError {
    /// Creates an error with a human-readable message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The stored message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for SystemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SystemError {}

impl From<&str> for SystemError {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for SystemError {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<SceneError> for SystemError {
    fn from(value: SceneError) -> Self {
        Self::new(value.to_string())
    }
}

impl From<EventError> for SystemError {
    fn from(value: EventError) -> Self {
        Self::new(value.to_string())
    }
}

impl From<SceneRuntimeError> for SystemError {
    fn from(value: SceneRuntimeError) -> Self {
        Self::new(value.to_string())
    }
}

impl From<ScheduleError> for SystemError {
    fn from(value: ScheduleError) -> Self {
        Self::new(value.to_string())
    }
}

/// Why a runtime operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneRuntimeError {
    /// `fixed_dt_ns` was `0` or larger than [`crate::MAX_FIXED_DT_NS`].
    InvalidFixedStep {
        /// The rejected step size in nanoseconds.
        fixed_dt_ns: u64,
        /// Largest accepted step size in nanoseconds.
        max_ns: u64,
    },
    /// [`crate::SceneRuntime::advance`] was called with `max_steps == 0`.
    InvalidMaxSteps,
    /// A clock installed with [`crate::SceneRuntime::set_time`] is inconsistent.
    InvalidTime(String),
    /// Advancing the clock would overflow `tick` or `elapsed_ns`.
    ///
    /// The runtime checks this before running any system, so nothing was
    /// modified and no system ran.
    TimeOverflow {
        /// Completed ticks before the step.
        tick: u64,
        /// Elapsed simulated time before the step.
        elapsed_ns: u64,
        /// Step size that could not be added.
        delta_ns: u64,
    },
    /// A resource store exceeded its capacity.
    LimitExceeded {
        /// What was being limited (`resources`).
        what: &'static str,
        /// The configured limit.
        limit: usize,
    },
    /// A resource name breaks the `[a-z0-9_.-]`, 1..=64 byte rule.
    InvalidResourceName(String),
    /// A resource value failed [`trit_scene::ComponentValue::validate`].
    InvalidResourceValue(SceneError),
    /// A timer name breaks the `[a-z0-9_.-]`, 1..=64 byte rule.
    InvalidTimerName(String),
    /// The schedule's ordering constraints are invalid.
    Schedule(ScheduleError),
    /// A system returned an error; the step was rolled back.
    SystemFailed {
        /// Stage of the failing system.
        stage: Stage,
        /// Name of the failing system.
        system: String,
        /// Error returned by the system.
        error: SystemError,
    },
    /// Flushing a system's deferred [`crate::Commands`] failed while applying
    /// a command; the step was rolled back.
    CommandFailed {
        /// Stage of the system whose command queue failed.
        stage: Stage,
        /// Name of the system whose command queue failed.
        system: String,
        /// Why the command could not be applied.
        error: CommandError,
    },
    /// A checkpoint was restored into a runtime with a different fixed step.
    CheckpointFixedStepMismatch {
        /// Fixed step configured on the destination runtime, in nanoseconds.
        expected: u64,
        /// Fixed step stored in the checkpoint, in nanoseconds.
        found: u64,
    },
    /// A checkpoint is structurally invalid or failed validation (bad text,
    /// out-of-range fields, invalid scene/resources/events/timers, ...).
    InvalidCheckpoint(String),
    /// A checkpoint text document is larger than [`crate::MAX_CHECKPOINT_BYTES`].
    CheckpointTooLarge {
        /// Actual byte size of the document.
        bytes: usize,
        /// Maximum accepted byte size.
        limit: usize,
    },
    /// A system produced or rejected an invalid state string.
    ///
    /// Returned by [`crate::SceneRuntime::checkpoint`] when `save_state`
    /// returns a state above [`crate::MAX_SYSTEM_STATE_BYTES`] or when the
    /// combined states exceed [`crate::MAX_SYSTEM_STATES_BYTES`], and by
    /// [`crate::SceneRuntime::restore_checkpoint`] when a system's
    /// `load_state` returns `Err`.
    InvalidSystemState {
        /// Registered name of the system.
        system: String,
        /// Why the state was rejected.
        message: String,
    },
    /// A checkpoint carries state for a system that is not registered in the
    /// destination runtime's schedule (enabled or disabled).
    ///
    /// Nothing was modified when this is returned.
    CheckpointSystemMismatch {
        /// System name found in the checkpoint.
        system: String,
    },
}

impl fmt::Display for SceneRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFixedStep {
                fixed_dt_ns,
                max_ns,
            } => write!(
                f,
                "fixed step of {fixed_dt_ns} ns is outside 1..={max_ns} ns"
            ),
            Self::InvalidMaxSteps => f.write_str("max_steps must be greater than zero"),
            Self::InvalidTime(message) => write!(f, "invalid simulation time: {message}"),
            Self::TimeOverflow {
                tick,
                elapsed_ns,
                delta_ns,
            } => write!(
                f,
                "simulation time overflow at tick {tick} (elapsed {elapsed_ns} ns + {delta_ns} ns)"
            ),
            Self::LimitExceeded { what, limit } => {
                write!(f, "{what} limit of {limit} exceeded")
            }
            Self::InvalidResourceName(name) => write!(f, "invalid resource name {name:?}"),
            Self::InvalidResourceValue(error) => write!(f, "invalid resource value: {error}"),
            Self::InvalidTimerName(name) => write!(f, "invalid timer name {name:?}"),
            Self::Schedule(error) => write!(f, "schedule error: {error}"),
            Self::SystemFailed {
                stage,
                system,
                error,
            } => write!(f, "system {system:?} in stage {stage} failed: {error}"),
            Self::CommandFailed {
                stage,
                system,
                error,
            } => write!(
                f,
                "command flush for system {system:?} in stage {stage} failed: {error}"
            ),
            Self::CheckpointFixedStepMismatch { expected, found } => write!(
                f,
                "checkpoint fixed step of {found} ns does not match runtime fixed step of {expected} ns"
            ),
            Self::InvalidCheckpoint(message) => write!(f, "invalid checkpoint: {message}"),
            Self::CheckpointTooLarge { bytes, limit } => {
                write!(f, "checkpoint of {bytes} bytes exceeds {limit} bytes")
            }
            Self::InvalidSystemState { system, message } => {
                write!(f, "invalid state for system {system:?}: {message}")
            }
            Self::CheckpointSystemMismatch { system } => {
                write!(f, "checkpoint has state for unknown system {system:?}")
            }
        }
    }
}

impl std::error::Error for SceneRuntimeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidResourceValue(error) => Some(error),
            Self::Schedule(error) => Some(error),
            Self::SystemFailed { error, .. } => Some(error),
            Self::CommandFailed { error, .. } => Some(error),
            _ => None,
        }
    }
}

impl From<ScheduleError> for SceneRuntimeError {
    fn from(value: ScheduleError) -> Self {
        Self::Schedule(value)
    }
}

/// Failure returned by [`crate::SceneRuntime::advance`].
///
/// It records how many fixed steps completed before the failure, so the caller
/// knows exactly which state the runtime is in after a partial call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvanceError {
    /// Fixed steps that completed successfully in this call and were kept.
    pub steps_run: u32,
    /// Whole steps discarded by the spiral guard in this call.
    pub dropped_steps: u64,
    /// Accumulator remainder left after this call (always `< fixed_dt_ns`).
    pub accumulator_ns: u64,
    /// The underlying failure (a system failure or a clock overflow).
    pub error: SceneRuntimeError,
}

impl fmt::Display for AdvanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "advance failed after {} completed step(s): {}",
            self.steps_run, self.error
        )
    }
}

impl std::error::Error for AdvanceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl From<AdvanceError> for SceneRuntimeError {
    fn from(value: AdvanceError) -> Self {
        value.error
    }
}
