//! One-shot and repeating nanosecond timers.

use std::fmt;

/// Why a timer could not be constructed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerError {
    /// The requested duration was zero nanoseconds.
    ZeroDuration,
}

impl fmt::Display for TimerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDuration => f.write_str("timer duration must be greater than zero"),
        }
    }
}

impl std::error::Error for TimerError {}

/// A deterministic one-shot or repeating timer driven by explicit `dt` values.
///
/// The timer does not depend on systems or the runtime; it can live in a
/// system's own state or in plain caller-owned state and be ticked explicitly
/// with the step's `delta_ns`.
///
/// # Semantics
///
/// - A duration must be `> 0`.
/// - [`Timer::tick`] returns the number of periods completed during that tick:
///   `0` while paused, for `dt == 0`, or once a one-shot timer has finished.
///   A repeating timer with a large `dt` can complete many periods at once
///   (the returned count saturates at `u32::MAX`; [`Timer::times_finished`]
///   keeps the exact count up to `u64::MAX`).
/// - `elapsed_ns` is the progress inside the current period. A repeating timer
///   keeps the remainder (`0..duration_ns`); a finished one-shot timer clamps
///   it to `duration_ns`.
/// - `total_elapsed_ns` is the sum of all `dt` values actually applied while
///   the timer was running (unpaused and not finished), saturating at
///   `u64::MAX`.
/// - `remaining_ns` is `duration_ns - elapsed_ns`: `0` for a finished one-shot
///   timer, `1..=duration_ns` otherwise.
/// - A one-shot timer finishes exactly once, then ignores further ticks
///   (state, including `total_elapsed_ns`, is unchanged).
/// - A repeating timer never reports [`Timer::is_finished`]; check
///   [`Timer::times_finished`] instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timer {
    duration_ns: u64,
    repeat: bool,
    elapsed_ns: u64,
    total_elapsed_ns: u64,
    times_finished: u64,
    paused: bool,
    finished: bool,
}

impl Timer {
    /// Creates a timer with a positive duration.
    ///
    /// `repeat == false` creates a one-shot timer, `repeat == true` a
    /// repeating timer. `duration_ns` must be greater than zero.
    pub fn new(duration_ns: u64, repeat: bool) -> Result<Self, TimerError> {
        if duration_ns == 0 {
            return Err(TimerError::ZeroDuration);
        }
        Ok(Self {
            duration_ns,
            repeat,
            elapsed_ns: 0,
            total_elapsed_ns: 0,
            times_finished: 0,
            paused: false,
            finished: false,
        })
    }

    /// Creates a one-shot timer that finishes once after `duration_ns`.
    pub fn once(duration_ns: u64) -> Result<Self, TimerError> {
        Self::new(duration_ns, false)
    }

    /// Creates a repeating timer that completes every `duration_ns`.
    pub fn repeating(duration_ns: u64) -> Result<Self, TimerError> {
        Self::new(duration_ns, true)
    }

    /// Advances the timer by `dt_ns` and returns how many periods completed.
    ///
    /// Returns `0` without changing state when paused, when `dt_ns == 0`, or
    /// when a one-shot timer has already finished.
    pub fn tick(&mut self, dt_ns: u64) -> u32 {
        if self.paused || dt_ns == 0 || self.finished {
            return 0;
        }
        self.total_elapsed_ns = self.total_elapsed_ns.saturating_add(dt_ns);
        let total = u128::from(self.elapsed_ns) + u128::from(dt_ns);
        let duration = u128::from(self.duration_ns);
        if !self.repeat {
            if total >= duration {
                self.elapsed_ns = self.duration_ns;
                self.finished = true;
                self.times_finished = self.times_finished.saturating_add(1);
                return 1;
            }
            // `total < duration <= u64::MAX`, so this cannot overflow.
            self.elapsed_ns = total as u64;
            return 0;
        }
        let completions = total / duration;
        self.elapsed_ns = (total % duration) as u64;
        // `elapsed < duration` keeps `completions <= u64::MAX`.
        let completions_u64 = u64::try_from(completions).unwrap_or(u64::MAX);
        self.times_finished = self.times_finished.saturating_add(completions_u64);
        u32::try_from(completions).unwrap_or(u32::MAX)
    }

    /// Restores the initial state: elapsed and total time `0`, no completions,
    /// not finished and not paused. Duration and repeat mode are unchanged.
    pub fn reset(&mut self) {
        self.elapsed_ns = 0;
        self.total_elapsed_ns = 0;
        self.times_finished = 0;
        self.paused = false;
        self.finished = false;
    }

    /// Pauses the timer; [`Timer::tick`] returns `0` and changes nothing until
    /// [`Timer::resume`] is called. Idempotent.
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// Resumes a paused timer. Idempotent.
    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// Whether the timer is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Configured period in nanoseconds.
    #[must_use]
    pub fn duration_ns(&self) -> u64 {
        self.duration_ns
    }

    /// Whether the timer repeats after each completion.
    #[must_use]
    pub fn is_repeating(&self) -> bool {
        self.repeat
    }

    /// Progress inside the current period (`0..duration_ns`, or `duration_ns`
    /// for a finished one-shot timer).
    #[must_use]
    pub fn elapsed_ns(&self) -> u64 {
        self.elapsed_ns
    }

    /// Total applied (unpaused) time in nanoseconds, saturating.
    #[must_use]
    pub fn total_elapsed_ns(&self) -> u64 {
        self.total_elapsed_ns
    }

    /// Total completed periods (for a one-shot timer: `0` or `1`).
    #[must_use]
    pub fn times_finished(&self) -> u64 {
        self.times_finished
    }

    /// Whether a one-shot timer has completed. Always `false` for repeating
    /// timers.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Time until the next completion: `duration_ns - elapsed_ns`.
    #[must_use]
    pub fn remaining_ns(&self) -> u64 {
        self.duration_ns - self.elapsed_ns
    }

    /// Rebuilds a timer from explicitly stored state, validating every
    /// invariant maintained by [`Timer::tick`], [`Timer::reset`],
    /// [`Timer::pause`] and [`Timer::resume`].
    ///
    /// Used by checkpoint parsing; not part of the public API.
    pub(crate) fn from_parts(
        duration_ns: u64,
        repeat: bool,
        elapsed_ns: u64,
        total_elapsed_ns: u64,
        times_finished: u64,
        paused: bool,
        finished: bool,
    ) -> Result<Self, String> {
        let timer = Self {
            duration_ns,
            repeat,
            elapsed_ns,
            total_elapsed_ns,
            times_finished,
            paused,
            finished,
        };
        timer.validate_state()?;
        Ok(timer)
    }

    /// Checks that the stored fields satisfy the timer invariants.
    ///
    /// Used by checkpoint validation; not part of the public API.
    pub(crate) fn validate_state(&self) -> Result<(), String> {
        if self.duration_ns == 0 {
            return Err("timer duration must be greater than zero".to_owned());
        }
        if self.repeat {
            if self.finished {
                return Err("a repeating timer cannot be finished".to_owned());
            }
            if self.elapsed_ns >= self.duration_ns {
                return Err("a repeating timer's elapsed_ns must be below its duration".to_owned());
            }
            if self.total_elapsed_ns < self.elapsed_ns {
                return Err("timer total_elapsed_ns cannot be below elapsed_ns".to_owned());
            }
        } else if self.finished {
            if self.times_finished != 1 {
                return Err("a finished one-shot timer must report one completion".to_owned());
            }
            if self.elapsed_ns != self.duration_ns {
                return Err(
                    "a finished one-shot timer must have elapsed_ns equal to its duration"
                        .to_owned(),
                );
            }
            if self.total_elapsed_ns < self.duration_ns {
                return Err(
                    "a finished one-shot timer's total_elapsed_ns must reach its duration"
                        .to_owned(),
                );
            }
        } else {
            if self.times_finished != 0 {
                return Err("an unfinished one-shot timer must report no completions".to_owned());
            }
            if self.elapsed_ns >= self.duration_ns {
                return Err(
                    "an unfinished one-shot timer's elapsed_ns must be below its duration"
                        .to_owned(),
                );
            }
            if self.total_elapsed_ns != self.elapsed_ns {
                return Err(
                    "an unfinished one-shot timer's total_elapsed_ns must equal elapsed_ns"
                        .to_owned(),
                );
            }
        }
        Ok(())
    }
}
