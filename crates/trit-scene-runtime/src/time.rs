//! Simulation clock for the deterministic fixed-step runtime.

use crate::error::SceneRuntimeError;

/// Largest accepted fixed step: one second in nanoseconds.
pub const MAX_FIXED_DT_NS: u64 = 1_000_000_000;

/// Deterministic simulation clock of a fixed step.
///
/// - `tick` is the number of completed fixed steps. Outside a step it is also
///   the 0-based index of the next step. While step `k` runs, a system sees
///   `ctx.time.tick == k` (the step has not completed yet); after the step
///   succeeds `tick` becomes `k + 1`.
/// - `elapsed_ns` is simulated time accumulated by completed steps. During
///   step `k` it equals `k * fixed_dt_ns` (the time at the start of the step);
///   after the step succeeds it grows by `delta_ns`.
/// - `delta_ns` is the step size applied by the current step; the runtime
///   always keeps it equal to `fixed_dt_ns`.
/// - `fixed_dt_ns` is the configured fixed step, `1..=MAX_FIXED_DT_NS`.
///
/// A brand new runtime starts at `tick == 0`, `elapsed_ns == 0`,
/// `delta_ns == fixed_dt_ns`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SimTime {
    /// Completed fixed steps (also the 0-based index of the step in progress).
    pub tick: u64,
    /// Simulated time of completed steps, in nanoseconds.
    pub elapsed_ns: u64,
    /// Step size added by the current step; equals `fixed_dt_ns`.
    pub delta_ns: u64,
    /// Configured fixed step, in nanoseconds.
    pub fixed_dt_ns: u64,
}

/// Validates a fixed step size against `1..=MAX_FIXED_DT_NS`.
pub(crate) fn validate_fixed_dt(fixed_dt_ns: u64) -> Result<(), SceneRuntimeError> {
    if (1..=MAX_FIXED_DT_NS).contains(&fixed_dt_ns) {
        Ok(())
    } else {
        Err(SceneRuntimeError::InvalidFixedStep {
            fixed_dt_ns,
            max_ns: MAX_FIXED_DT_NS,
        })
    }
}
