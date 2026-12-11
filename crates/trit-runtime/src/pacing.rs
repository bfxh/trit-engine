//! Waiting for the next frame without letting the wait show up as jitter.
//!
//! A frame loop that wants 120 Hz has to wait 8.33 ms somewhere. `thread::sleep`
//! is the obvious way and the wrong one for a latency budget: it guarantees a
//! *minimum* wait, and every microsecond it overshoots lands directly in the age of
//! the pixels (they cannot be handed over before the loop wakes up). On a
//! general-purpose OS the overshoot is not small and not constant — a 120 Hz loop
//! paced with `sleep` wakes late by tens of microseconds on a quiet Linux box and
//! by whole milliseconds when anything else is running.
//!
//! This module makes the trade explicit instead of implicit:
//!
//! - [`Pacing::Sleep`] — sleep the whole wait. Cheapest, jitter = the OS timer.
//! - [`Pacing::Hybrid`] — sleep until `spin_ns` before the deadline, then spin.
//!   The spin is bounded by a constant, so the cost is known; the jitter becomes
//!   the cost of a `yield`/`spin_loop`, which is ~ns instead of ~µs.
//! - [`Pacing::Spin`] — spin the whole wait. Only sane for sub-millisecond waits.
//! - [`Pacing::Free`] — no wait at all: benchmarks and tests.
//!
//! [`Pacer::wait`] returns what actually happened ([`PaceReport`]), so a demo can
//! report the overshoot distribution instead of asserting it is fine.

use std::hint::spin_loop;
use std::thread;
use std::time::{Duration, Instant};

/// How the loop waits for its next deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pacing {
    /// Return immediately. Frame time is whatever the work took.
    Free,
    /// `thread::sleep` for the whole wait.
    Sleep,
    /// Sleep until `spin_ns` before the deadline, then spin the rest.
    Hybrid { spin_ns: u64 },
    /// Spin for the whole wait.
    Spin,
}

impl Pacing {
    /// The spin window to start with on the platform this was measured on.
    ///
    /// The window only has to cover *one* wake-up, and how long that is depends on
    /// the OS sleep implementation, so the number is per platform and measured
    /// (LATENCY.md §5.21 for Linux, §5.24 for Windows), not guessed:
    ///
    /// - Linux, 2 vCPU: `sleep` returns within 65–90 µs, so 300 µs covers it and
    ///   costs 2.7 % CPU; a 100 µs window is narrower than the wake itself.
    /// - Windows 11, same box class: `sleep` returns within 290–500 µs, so a
    ///   300 µs window is still inside the wake — the residual tail is exactly
    ///   the window (p90 198 µs) — while 1 ms reaches 0.3 µs at 8.4 % CPU.
    ///
    /// If a port lands somewhere else, `pacing_demo` is the thing to run: the
    /// right window is the first one whose p90 stops tracking the window size.
    pub const DEFAULT: Pacing = Pacing::Hybrid {
        spin_ns: if cfg!(target_os = "windows") {
            1_000_000
        } else {
            300_000
        },
    };

    /// A short name for reports.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Sleep => "sleep",
            Self::Hybrid { .. } => "hybrid",
            Self::Spin => "spin",
        }
    }
}

/// What one wait actually did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PaceReport {
    /// Wall time from entering `wait` to returning.
    pub waited_ns: u64,
    /// Of which spent inside `thread::sleep`.
    pub slept_ns: u64,
    /// Of which spent spinning.
    pub spun_ns: u64,
    /// Return time minus the later of (deadline, entry): the pacer's own error.
    ///
    /// Negative means it returned early (only `Free` does). A loop that arrives
    /// after its deadline gets `0` here and the overrun in [`PaceReport::overrun_ns`],
    /// so "the pacer woke late" and "the frame took too long" stay separate numbers.
    pub wake_ns: i64,
    /// How far past the deadline the deadline already was on entry.
    pub overrun_ns: u64,
}

/// A frame pacer on a fixed period.
///
/// Deadlines are computed from the origin, not from the previous wake, so a late
/// frame does not push every later frame back: `next = origin + n · period`.
/// A frame that is more than one period late resynchronises instead of sprinting
/// through a backlog — for a display loop, catching up by drawing three frames
/// back to back is worse than starting clean.
pub struct Pacer {
    period_ns: u64,
    origin: Instant,
    next_ns: u64,
    pacing: Pacing,
}

impl Pacer {
    /// A pacer on `period_ns`, starting now, using [`Pacing::DEFAULT`].
    pub fn new(period_ns: u64) -> Self {
        Self::with_pacing(period_ns, Pacing::DEFAULT)
    }

    /// A pacer on `period_ns` with an explicit policy.
    pub fn with_pacing(period_ns: u64, pacing: Pacing) -> Self {
        assert!(period_ns > 0, "frame period must be positive");
        Self {
            period_ns,
            origin: Instant::now(),
            next_ns: period_ns,
            pacing,
        }
    }

    /// Change the policy without resetting the phase.
    pub fn set_pacing(&mut self, pacing: Pacing) {
        self.pacing = pacing;
    }

    /// Policy in force.
    pub fn pacing(&self) -> Pacing {
        self.pacing
    }

    /// Frame period in nanoseconds.
    pub fn period_ns(&self) -> u64 {
        self.period_ns
    }

    /// Nanoseconds from the origin to the next deadline.
    pub fn next_deadline_ns(&self) -> u64 {
        self.next_ns
    }

    /// Restart the phase from now.
    pub fn reset(&mut self) {
        self.origin = Instant::now();
        self.next_ns = self.period_ns;
    }

    /// Wait for the next deadline and advance it by one period.
    pub fn wait(&mut self) -> PaceReport {
        let started = Instant::now();
        let deadline = self.origin + Duration::from_nanos(self.next_ns);
        let overrun_ns = started.saturating_duration_since(deadline).as_nanos() as u64;
        let mut slept_ns = 0u64;
        let mut spun_ns = 0u64;

        match self.pacing {
            Pacing::Free => {}
            Pacing::Sleep => slept_ns += sleep_until(deadline),
            Pacing::Spin => spun_ns += spin_until(deadline),
            Pacing::Hybrid { spin_ns } => {
                let spin_start = deadline
                    .checked_sub(Duration::from_nanos(spin_ns))
                    .unwrap_or(deadline);
                if spin_start > started {
                    slept_ns += sleep_until(spin_start);
                }
                spun_ns += spin_until(deadline);
            }
        }

        let elapsed = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        // Wake error is relative to the later of deadline and entry: an
        // overrunning loop is already past its deadline and must not be billed
        // for it here.
        let now_ns = self.origin.elapsed().as_nanos().min(i64::MAX as u128) as i64;
        let target_ns = if overrun_ns > 0 {
            started
                .duration_since(self.origin)
                .as_nanos()
                .min(i64::MAX as u128) as i64
        } else {
            self.next_ns as i64
        };
        let wake_ns = now_ns - target_ns;

        // Advance one period. If we are more than a period late, resynchronise
        // from here instead of trying to catch up.
        self.next_ns = self.next_ns.saturating_add(self.period_ns);
        let now_u64 = now_ns.max(0) as u64;
        if now_u64 > self.next_ns.saturating_add(self.period_ns) {
            self.next_ns = now_u64.saturating_add(self.period_ns);
        }

        PaceReport {
            waited_ns: elapsed,
            slept_ns,
            spun_ns,
            wake_ns,
            overrun_ns,
        }
    }
}

fn sleep_until(deadline: Instant) -> u64 {
    let now = Instant::now();
    if deadline <= now {
        return 0;
    }
    let requested = deadline - now;
    thread::sleep(requested);
    requested.as_nanos().min(u64::MAX as u128) as u64
}

fn spin_until(deadline: Instant) -> u64 {
    let started = Instant::now();
    while Instant::now() < deadline {
        spin_loop();
    }
    started.elapsed().as_nanos().min(u64::MAX as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_overrunning_loop_is_not_billed_to_the_pacer() {
        // Deadline 500 µs, but `wait` is only entered after 2 ms: the pacer
        // returns at once (no wait), reports the 1.5 ms overrun, and zero wake
        // error — the lateness belongs to the work, not to the timer.
        let mut pacer = Pacer::with_pacing(500_000, Pacing::Sleep);
        std::thread::sleep(Duration::from_millis(2));
        let report = pacer.wait();
        assert!(
            report.overrun_ns >= 1_400_000,
            "overrun {}",
            report.overrun_ns
        );
        assert_eq!(report.slept_ns, 0);
        assert!(report.wake_ns.abs() < 200_000, "wake {}", report.wake_ns);
    }

    #[test]
    fn a_free_pacer_returns_at_once_and_keeps_the_grid() {
        let mut pacer = Pacer::with_pacing(1_000_000, Pacing::Free);
        let first = pacer.wait();
        assert!(first.waited_ns < 1_000_000, "free pacing waited");
        assert_eq!(first.overrun_ns, 0);
        assert_eq!(pacer.next_deadline_ns(), 2_000_000);
        pacer.wait();
        assert_eq!(pacer.next_deadline_ns(), 3_000_000);
    }

    #[test]
    fn hybrid_spends_at_most_the_spin_budget_spinning() {
        // 2 ms period, 500 µs of spin: the wait is roughly 2 ms, and the spin is
        // bounded by the budget (plus scheduling noise on the machine).
        let mut pacer = Pacer::with_pacing(2_000_000, Pacing::Hybrid { spin_ns: 500_000 });
        let report = pacer.wait();
        assert!(
            report.waited_ns >= 1_900_000,
            "waited only {} ns",
            report.waited_ns
        );
        assert!(
            report.spun_ns <= 1_500_000,
            "spun {} ns with a 500 µs budget",
            report.spun_ns
        );
    }

    #[test]
    fn wake_error_is_measured_against_the_deadline() {
        // Free pacing returns immediately, so it is a whole period *early*.
        let mut free = Pacer::with_pacing(1_000_000, Pacing::Free);
        let report = free.wait();
        assert!(
            report.wake_ns <= -900_000 && report.wake_ns >= -1_100_000,
            "wake {} ns",
            report.wake_ns
        );
        // Sleeping lands on the deadline within scheduler noise.
        let mut sleeping = Pacer::with_pacing(2_000_000, Pacing::Sleep);
        let report = sleeping.wait();
        assert!(report.wake_ns >= -100_000, "wake {} ns", report.wake_ns);
        assert!(report.wake_ns < 2_000_000, "wake {} ns", report.wake_ns);
    }

    #[test]
    fn a_long_stall_resynchronises_instead_of_sprinting() {
        let mut pacer = Pacer::with_pacing(1_000_000, Pacing::Free);
        std::thread::sleep(Duration::from_millis(5));
        pacer.wait();
        // Five periods behind: the deadline must move past now, not stay in the
        // past (which would make every following frame "late" forever).
        assert!(
            pacer.next_deadline_ns() > 5_000_000,
            "next deadline {} ns",
            pacer.next_deadline_ns()
        );
    }
}
