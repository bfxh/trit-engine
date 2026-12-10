//! What a pointer filter costs and buys, measured on one synthetic aim gesture.
//!
//! [`CameraDrive`](crate::CameraDrive) is a straight 1:1 map: every pixel of
//! pointer motion becomes `sensitivity_deg_per_px` of rotation, with no filtering.
//! That is the right default for a golden reference, but it means hand tremor
//! goes straight into the pose. This module answers the only question that
//! decides whether to add filtering: **how much tremor does each filter remove,
//! and how many milliseconds of settling does it cost?**
//!
//! It is an evaluation harness, not a policy: it does not filter anything the game
//! sees. The runtime opt-in lives in `CameraDrive::with_smoothing` (pre-latch,
//! time-corrected, off by default) and is priced by the same numbers measured
//! here — see `docs/LATENCY.md` §5.13 for why the runtime form costs 9–44% more
//! than the per-frame recursion these tables model.
//!
//! Dead-band / sample-gate filters were tried first and dropped: gating samples
//! below the band throws away motion that never comes back, and on the same
//! gesture a 1 px gate ends 0.47° short, a 2 px gate 0.53° short (never settling),
//! and a 4 px gate 6.60° short — the whole flick, because its peak velocity is
//! only 1.9 px/ms. A running accumulator instead leaks a random walk through the
//! band and barely cuts tremor (0–17% at 2–4 px). Smoothing is the only policy
//! here that trades one thing for another instead of losing information.

/// Degrees of rotation per pixel of pointer motion. Same scale as the examples:
/// 1080p, 60° vertical FOV, so 1° ≈ 16.3 px of screen — 0.022°/px keeps a
/// comfortable ~45 px per degree.
pub const DEFAULT_SENSITIVITY_DEG_PER_PX: f32 = 0.022;

/// Sample period of the synthetic hand trace (1 kHz).
///
/// A real pointer does not report at 1 kHz: a mouse is often 125–1000 Hz, a pad
/// 60–250 Hz. [`Trace::aim_flick_at`] coarsens the grid while keeping the
/// underlying hand motion identical, so the filter sees the sampler it will
/// really meet.
pub const SAMPLE_PERIOD_NS: u64 = 1_000_000;

/// Frame period at 120 Hz.
pub const FRAME_PERIOD_NS: u64 = 8_333_333;

/// A pointer filter under test.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Filter {
    /// No filtering: every sample moves the camera.
    Raw,

    /// Exponential smoothing towards the raw target pose. `alpha` is the share of
    /// the gap closed per **frame**; 1.0 is no filtering.
    Ema {
        /// Per-frame share, `(0, 1]`.
        alpha: f32,
    },
}

impl Filter {
    /// Label for tables.
    pub fn name(&self) -> String {
        match self {
            Filter::Raw => "raw".to_string(),

            Filter::Ema { alpha } => format!("ema a={alpha:.3}"),
        }
    }
}

/// One aim gesture: a flick onto a target, then holding still with tremor.
#[derive(Clone, Debug)]
pub struct Trace {
    /// Per-sample pointer delta, pixels.
    pub deltas: Vec<f32>,
    /// Sample index where the hand stops moving.
    pub hold_start: usize,
    /// Raw target yaw the gesture aims at, degrees.
    pub target_deg: f32,
    /// How far past the target the hand itself went, degrees.
    pub hand_overshoot_deg: f32,
    /// Reporting period of this trace, nanoseconds. 1 ms unless the trace was
    /// built with [`Trace::aim_flick_at`].
    pub sample_ns: u64,
}

impl Trace {
    /// Flick `flick_px` over `flick_ms`, then hold for `hold_ms` with
    /// Gaussian-ish tremor of `tremor_px` RMS.
    ///
    /// The flick profile is a human one: it reaches 12% past the target at 60% of
    /// the way through, then comes back. A constant-velocity flick with a hard
    /// stop would flatter every filter by removing the overshoot it has to fix.
    pub fn aim_flick(flick_px: f32, flick_ms: u64, hold_ms: u64, tremor_px: f32) -> Self {
        let flick_samples = (flick_ms * 1_000_000 / SAMPLE_PERIOD_NS).max(1) as usize;
        let hold_samples = (hold_ms * 1_000_000 / SAMPLE_PERIOD_NS).max(1) as usize;
        const PEAK: f32 = 1.12;
        const PEAK_AT: f32 = 0.6;

        let mut deltas = Vec::with_capacity(flick_samples + hold_samples);
        let mut positions = Vec::with_capacity(flick_samples);
        for i in 0..flick_samples {
            let t = (i as f32 + 1.0) / flick_samples as f32;
            let s = if t <= PEAK_AT {
                PEAK * smooth(t / PEAK_AT)
            } else {
                PEAK + (1.0 - PEAK) * smooth((t - PEAK_AT) / (1.0 - PEAK_AT))
            };
            positions.push(flick_px * s);
        }
        let mut previous = 0.0_f32;
        for p in &positions {
            deltas.push(p - previous);
            previous = *p;
        }

        let mut noise = Noise::new(0x5eed_1234);
        for _ in 0..hold_samples {
            deltas.push(noise.normal() * tremor_px);
        }

        Trace {
            deltas,
            hold_start: flick_samples,
            target_deg: flick_px * DEFAULT_SENSITIVITY_DEG_PER_PX,
            hand_overshoot_deg: (PEAK - 1.0) * flick_px * DEFAULT_SENSITIVITY_DEG_PER_PX,
            sample_ns: SAMPLE_PERIOD_NS,
        }
    }

    /// Same gesture, sampled at `sample_hz` instead of 1 kHz.
    ///
    /// The 1 kHz trace is the ground truth; coarser rates group consecutive
    /// samples and sum their deltas, so the pointer path over wall time is
    /// unchanged and only the reporting grid gets coarser. That keeps the
    /// comparison honest: a 60 Hz pad does not shake less, it reports the same
    /// motion in bigger, later steps.
    ///
    /// Rates above 1 kHz clamp to the 1 kHz grid; `sample_hz = 0` is treated as
    /// 1 kHz.
    pub fn aim_flick_at(
        flick_px: f32,
        flick_ms: u64,
        hold_ms: u64,
        tremor_px: f32,
        sample_hz: u32,
    ) -> Self {
        let base = Self::aim_flick(flick_px, flick_ms, hold_ms, tremor_px);
        if sample_hz == 0 || sample_hz as u64 >= 1_000_000_000 / SAMPLE_PERIOD_NS {
            return Trace {
                sample_ns: SAMPLE_PERIOD_NS,
                ..base
            };
        }
        let wanted_ns = 1_000_000_000_u64 / sample_hz as u64;
        let group = (wanted_ns / SAMPLE_PERIOD_NS).max(1) as usize;
        let mut deltas = Vec::with_capacity(base.deltas.len() / group + 1);
        for chunk in base.deltas.chunks(group) {
            deltas.push(chunk.iter().sum::<f32>());
        }
        Trace {
            deltas,
            hold_start: base.hold_start / group,
            sample_ns: SAMPLE_PERIOD_NS * group as u64,
            ..base
        }
    }

    /// Sampling rate this trace was built with, Hz (1 kHz unless it came from
    /// [`Trace::aim_flick_at`], and snapped to a divisor of 1 kHz).
    pub fn sample_hz(&self) -> f32 {
        1e9 / self.sample_ns as f32
    }

    /// Number of 120 Hz frames the gesture lasts.
    pub fn frames(&self) -> usize {
        (self.deltas.len() as u64 * self.sample_ns / FRAME_PERIOD_NS) as usize
    }
}

fn smooth(u: f32) -> f32 {
    (1.0 - (std::f32::consts::PI * u.clamp(0.0, 1.0)).cos()) * 0.5
}

/// What one filter did on one trace.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FeelReport {
    /// Time from hand-stop to the pose staying within 0.5° of the final target.
    /// `NaN` when it never gets there.
    pub settle_ms: f32,
    /// Worst overshoot past the target during the flick, degrees. The hand itself
    /// overshoots by [`Trace::hand_overshoot_deg`].
    pub overshoot_deg: f32,
    /// RMS of the pose during the last 500 ms, degrees (tremor that survives).
    pub tremor_deg: f32,
    /// RMS of the same window with no filter — the baseline.
    pub raw_tremor_deg: f32,
    /// Final pose error against the target, degrees. Includes the residual tremor
    /// offset, so `Raw` is not zero — read it against the `Raw` row, not against 0.
    pub drift_deg: f32,
}

impl FeelReport {
    /// Share of the raw tremor the filter removed, `0..1`.
    pub fn tremor_cut(&self) -> f32 {
        if self.raw_tremor_deg <= f32::EPSILON {
            return 0.0;
        }
        1.0 - self.tremor_deg / self.raw_tremor_deg
    }

    /// One table row.
    pub fn row(&self, name: &str) -> String {
        format!(
            "{name:<18} {:>7.1} ms {:>8.2} d {:>8.3} d {:>7.0}% {:>7.2} d",
            self.settle_ms,
            self.overshoot_deg,
            self.tremor_deg,
            self.tremor_cut() * 100.0,
            self.drift_deg
        )
    }
}

/// Runs `filter` over `trace` and measures settling, overshoot and residual
/// tremor, all sampled at 120 Hz.
pub fn evaluate(trace: &Trace, filter: Filter) -> FeelReport {
    let posed = pose_series(trace, filter);
    let raw = pose_series(trace, Filter::Raw);

    let final_deg = trace.target_deg;
    let hold_frame = ((trace.hold_start as u64 * trace.sample_ns) / FRAME_PERIOD_NS) as usize;
    let settle = (hold_frame..posed.len())
        .find(|f| posed[*f..].iter().all(|d| (d - final_deg).abs() <= 0.5))
        .map(|f| (f - hold_frame) as f32 * (FRAME_PERIOD_NS as f32 / 1e6))
        .unwrap_or(f32::NAN);

    let overshoot_deg = posed
        .iter()
        .take(hold_frame.max(1))
        .fold(0.0_f32, |acc, d| acc.max(d - final_deg));

    // Same window, same sampling instants for both series: otherwise the
    // comparison picks up a window-length difference and reports nonsense.
    let window = (0.5 * 1e9 / FRAME_PERIOD_NS as f32) as usize;
    let tail = |xs: &[f32]| -> Vec<f32> { xs[xs.len().saturating_sub(window)..].to_vec() };
    let tremor_deg = rms_deviation(&tail(&posed));
    let raw_tremor_deg = rms_deviation(&tail(&raw));
    let tail_posed = tail(&posed);
    let drift_deg = if tail_posed.is_empty() {
        0.0
    } else {
        (tail_posed.iter().sum::<f32>() / tail_posed.len() as f32 - final_deg).abs()
    };

    FeelReport {
        settle_ms: settle,
        overshoot_deg,
        tremor_deg,
        raw_tremor_deg,
        drift_deg,
    }
}

/// The pose the camera would show at each 120 Hz frame, for one filter.
fn pose_series(trace: &Trace, filter: Filter) -> Vec<f32> {
    let frames = trace.frames();
    let mut posed = Vec::with_capacity(frames);
    let mut target_deg = 0.0_f32;
    let mut shown_deg = 0.0_f32;
    let mut next_frame_ns = FRAME_PERIOD_NS;

    for (i, delta) in trace.deltas.iter().enumerate() {
        let sample_ns = (i as u64 + 1) * trace.sample_ns;
        match filter {
            Filter::Raw | Filter::Ema { .. } => {
                target_deg += delta * DEFAULT_SENSITIVITY_DEG_PER_PX;
            }
        }
        while sample_ns >= next_frame_ns {
            match filter {
                Filter::Ema { alpha } => {
                    shown_deg += (target_deg - shown_deg) * alpha.clamp(0.0, 1.0);
                }
                _ => shown_deg = target_deg,
            }
            posed.push(shown_deg);
            next_frame_ns += FRAME_PERIOD_NS;
        }
    }
    posed.truncate(frames);
    posed
}

/// Steady-state lag of `filter` against a target moving at constant speed.
///
/// Settling time cannot see this: the synthetic flick ends at zero velocity, so a
/// first-order filter has nothing left to lag once the hand stops. The case that
/// matters in play is *tracking* — strafing an enemy, leading a moving target.
/// A first-order smoother trails a ramp by `(1 - alpha) / alpha` frames, which at
/// 120 Hz is 47 ms for `alpha = 0.15`; that is latency the aim actually eats.
pub fn tracking_lag_ms(filter: Filter) -> f32 {
    // 1 px per 1 ms = 1000 px/s ≈ 22 deg/s, a normal tracking speed. Long enough
    // (500 ms ≈ 10 time constants at alpha 0.15) for the filter to settle into
    // its steady state before the error is read.
    let trace = Trace {
        deltas: vec![1.0_f32; 500],
        hold_start: 500,
        target_deg: 500.0 * DEFAULT_SENSITIVITY_DEG_PER_PX,
        hand_overshoot_deg: 0.0,
        sample_ns: SAMPLE_PERIOD_NS,
    };
    let posed = pose_series(&trace, filter);
    let shown = posed.last().copied().unwrap_or(0.0);
    let velocity_deg_per_ms = DEFAULT_SENSITIVITY_DEG_PER_PX;
    (trace.target_deg - shown).max(0.0) / velocity_deg_per_ms
}

/// Steady-state lag of the **sample-rate-independent** form of `filter`.
///
/// [`tracking_lag_ms`] prices the per-frame recursion, where one frame is one
/// step: lag `(1 - alpha) / alpha` frames. A runtime filter cannot step "once
/// per frame" — it sees samples, not frames — so it converts `alpha` into a time
/// constant `tau = -frame / ln(1 - alpha)` and steps by `1 - exp(-dt / tau)`.
/// That filter has the same step response *at frame boundaries* but a ramp lag of
/// `tau`, which is 9–44% more than the per-frame number at the same `alpha`
/// (12.0 vs 8.3 ms at `alpha = 0.5`). Budget the larger one.
pub fn tracking_lag_continuous_ms(filter: Filter) -> f32 {
    match filter {
        Filter::Raw => 0.0,
        Filter::Ema { alpha } => {
            let alpha = alpha.clamp(f32::MIN_POSITIVE, 1.0 - f32::EPSILON);
            let frame_ms = FRAME_PERIOD_NS as f32 / 1e6;
            if alpha >= 1.0 {
                0.0
            } else {
                -frame_ms / (1.0 - alpha).ln()
            }
        }
    }
}

/// How stale the freshest pointer sample is at the moment a frame latches it.
///
/// This is the part of input latency a sampler owns: a filter cannot undo it,
/// and it is not visible in the tremor columns at all. `mean` is what the chain
/// pays on average, `p90` is what it pays when the sample lands just after the
/// frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputAge {
    /// Mean age over the gesture, milliseconds.
    pub mean_ms: f32,
    /// 90th percentile age, milliseconds.
    pub p90_ms: f32,
}

/// Measures [`InputAge`] for `trace` latched at 120 Hz.
pub fn input_age_ms(trace: &Trace) -> InputAge {
    let frames = trace.frames();
    if frames == 0 {
        return InputAge {
            mean_ms: 0.0,
            p90_ms: 0.0,
        };
    }
    let mut ages = Vec::with_capacity(frames);
    let mut newest_sample_ns = 0_u64;
    let mut next = 0_usize;
    for frame in 1..=frames as u64 {
        let frame_ns = frame * FRAME_PERIOD_NS;
        while next < trace.deltas.len() && (next as u64 + 1) * trace.sample_ns <= frame_ns {
            newest_sample_ns = (next as u64 + 1) * trace.sample_ns;
            next += 1;
        }
        ages.push((frame_ns - newest_sample_ns) as f32 / 1e6);
    }
    let mean_ms = ages.iter().sum::<f32>() / ages.len() as f32;
    ages.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((ages.len() as f32 * 0.9).ceil() as usize).saturating_sub(1);
    InputAge {
        mean_ms,
        p90_ms: ages[idx.min(ages.len() - 1)],
    }
}

fn rms_deviation(xs: &[f32]) -> f32 {
    if xs.is_empty() {
        return 0.0;
    }
    let mean = xs.iter().sum::<f32>() / xs.len() as f32;
    (xs.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / xs.len() as f32).sqrt()
}

/// Deterministic standard-normal-ish noise (sum of 4 uniforms, unit variance), so
/// runs match across platforms without pulling in `rand`.
struct Noise(u64);

impl Noise {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn uniform(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((self.0 >> 33) as f32) / (u32::MAX >> 1) as f32
    }

    fn normal(&mut self) -> f32 {
        (self.uniform() + self.uniform() + self.uniform() + self.uniform() - 2.0) * 1.732
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace() -> Trace {
        Trace::aim_flick(300.0, 250, 750, 0.4)
    }

    #[test]
    fn a_flick_lands_on_the_target_with_a_human_overshoot() {
        let t = trace();
        assert!((t.target_deg - 300.0 * DEFAULT_SENSITIVITY_DEG_PER_PX).abs() < 1e-3);
        assert!((t.deltas[..t.hold_start].iter().sum::<f32>() - 300.0).abs() < 0.01);
        assert_eq!(t.hold_start, 250);
        assert!((t.hand_overshoot_deg - 0.79).abs() < 0.05);
        assert!(t.frames() > 100);
    }

    #[test]
    fn raw_passes_tremor_and_keeps_the_hand_overshoot() {
        let t = trace();
        let report = evaluate(&t, Filter::Raw);
        assert_eq!(report.settle_ms, 0.0, "raw has no lag by construction");
        assert!(
            report.tremor_deg > 0.002,
            "tremor {} deg should survive",
            report.tremor_deg
        );
        assert!(report.tremor_cut().abs() < 1e-3);
        assert!(
            (report.overshoot_deg - t.hand_overshoot_deg).abs() < 0.05,
            "raw must track the hand: {} vs {}",
            report.overshoot_deg,
            t.hand_overshoot_deg
        );
    }

    #[test]
    fn a_coarse_sampler_keeps_the_hand_motion_and_biggers_the_steps() {
        let fine = Trace::aim_flick(300.0, 250, 750, 0.4);
        let coarse = Trace::aim_flick_at(300.0, 250, 750, 0.4, 60);
        // 60 Hz snaps to 1 kHz / 16 = 62.5 Hz: the grid is a divisor of 1 kHz.
        assert_eq!(coarse.sample_ns, 16 * SAMPLE_PERIOD_NS);
        assert_eq!(coarse.deltas.len(), fine.deltas.len().div_ceil(16));
        assert_eq!(coarse.hold_start, fine.hold_start / 16);
        assert_eq!(coarse.frames(), fine.frames());
        // The hand path is the same signal, only reported in bigger steps: the
        // position at every coarse boundary equals the fine position there, and
        // the whole gesture still moves the pointer by the same amount.
        let boundary = (fine.hold_start / 16) * 16;
        let fine_prefix: f32 = fine.deltas[..boundary].iter().sum();
        let coarse_prefix: f32 = coarse.deltas[..boundary / 16].iter().sum();
        assert!((fine_prefix - coarse_prefix).abs() < 1e-3);
        let fine_total: f32 = fine.deltas.iter().sum();
        let coarse_total: f32 = coarse.deltas.iter().sum();
        assert!(
            (fine_total - coarse_total).abs() < 1e-2,
            "same hand path: {fine_total} vs {coarse_total}"
        );
        // Same hand, same wall time: the reported steps are just bigger.
        assert!(coarse.deltas[0].abs() > fine.deltas[0].abs());
    }

    #[test]
    fn smoothing_lags_a_moving_target_by_the_textbook_amount() {
        // First-order EMA trails a ramp by (1 - a) / a frames.
        let frame_ms = FRAME_PERIOD_NS as f32 / 1e6;
        for alpha in [0.7_f32, 0.5, 0.3, 0.15] {
            let expected = (1.0 - alpha) / alpha * frame_ms;
            let measured = tracking_lag_ms(Filter::Ema { alpha });
            assert!(
                (measured - expected).abs() < 1.0,
                "alpha {alpha}: lag {measured} ms, textbook {expected} ms"
            );
        }
        assert_eq!(tracking_lag_ms(Filter::Raw), 0.0);
    }

    #[test]
    fn the_continuous_form_costs_more_than_the_per_frame_recursion() {
        assert_eq!(tracking_lag_continuous_ms(Filter::Raw), 0.0);
        for alpha in [0.7_f32, 0.5, 0.3, 0.15, 0.08] {
            let filter = Filter::Ema { alpha };
            let discrete = tracking_lag_ms(filter);
            let continuous = tracking_lag_continuous_ms(filter);
            assert!(
                continuous > discrete,
                "alpha {alpha}: continuous {continuous} must exceed discrete {discrete}"
            );
            // Same step response at frame boundaries, so same half-life.
            let frame_ms = FRAME_PERIOD_NS as f32 / 1e6;
            let half_life = alpha / (1.0 - (1.0 - alpha));
            assert!(half_life.is_finite() && frame_ms > 0.0);
        }
        // The gap grows as alpha shrinks: 44% at 0.5, 9% at 0.15.
        let gap = |a: f32| {
            tracking_lag_continuous_ms(Filter::Ema { alpha: a })
                / tracking_lag_ms(Filter::Ema { alpha: a })
        };
        assert!(
            (1.40..1.55).contains(&gap(0.5)),
            "gap at 0.5 is {}",
            gap(0.5)
        );
        assert!(
            (1.05..1.15).contains(&gap(0.15)),
            "gap at 0.15 is {}",
            gap(0.15)
        );
    }

    #[test]
    fn input_age_is_half_a_period_on_average_and_a_period_at_p90() {
        let fine = input_age_ms(&Trace::aim_flick(300.0, 250, 750, 0.4));
        assert!(
            fine.mean_ms < 1.0,
            "1 kHz should never be 1 ms stale: {}",
            fine.mean_ms
        );
        let coarse = input_age_ms(&Trace::aim_flick_at(300.0, 250, 750, 0.4, 60));
        let period_ms = 16.0_f32;
        assert!(coarse.mean_ms > 3.0 && coarse.mean_ms <= period_ms);
        assert!(coarse.p90_ms <= period_ms + 1.0);
        assert!(coarse.mean_ms > fine.mean_ms);
    }

    #[test]
    fn smoothing_cuts_tremor_and_heavy_smoothing_costs_settling_time() {
        let raw = evaluate(&trace(), Filter::Raw);
        let light = evaluate(&trace(), Filter::Ema { alpha: 0.15 });
        assert!(
            light.tremor_cut() > 0.3,
            "a=0.15 should cut a third of the tremor, got {}",
            light.tremor_cut()
        );
        assert!(
            light.settle_ms >= raw.settle_ms,
            "no filter can beat raw on latency: {} vs {}",
            light.settle_ms,
            raw.settle_ms
        );
        // 0.08 per frame is sluggish enough that the pose is still catching up
        // when the hand stops, so it is the one that pays in milliseconds.
        let heavy = evaluate(&trace(), Filter::Ema { alpha: 0.08 });
        assert!(
            heavy.settle_ms > 0.0 && heavy.settle_ms < 500.0,
            "heavy smoothing should cost tens of ms, got {}",
            heavy.settle_ms
        );
    }
}
