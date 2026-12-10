//! Camera pose extrapolation, the other half of predictive rendering.
//!
//! Post-render warp can only recover latency that is already known: the frame is
//! drawn with pose `A`, the camera has moved to `B` by submit time, and the warp
//! re-projects `A -> B`. To recover a *whole* frame, the render has to use a pose
//! predicted for present time and then warp back to the real one — so the quality
//! of the predictor sets the floor for the whole trick.
//!
//! Two failure modes matter more than accuracy at constant speed:
//!
//! - **overshoot**: the hand stops, the predictor keeps turning. Bounded here by
//!   [`PredictionPolicy::max_horizon_ns`].
//! - **stale input**: no sample for a while, so the "velocity" is a memory.
//!   [`PredictionPolicy::stale_after_ns`] turns prediction off entirely instead
//!   of extrapolating from noise.
//!
//! Velocity is a least-squares fit over the retained window, not a difference of
//! the last two samples: a single 1 kHz jitter sample would otherwise swing the
//! prediction by degrees. The price is lag — a reversal needs about half the
//! window to register, and until it does the predictor keeps turning the old
//! way. That is the trade this type makes, and the tests pin it down rather than
//! pretend it does not exist.

use crate::warp::shortest_delta_deg;
use crate::{wrap_deg, CameraPose};

/// Samples the predictor keeps. At 1 kHz that is 8 ms of history; enough for a
/// stable slope, short enough that a stop is noticed within one frame.
const CAPACITY: usize = 8;

/// Pitch limit, matching [`crate::CameraDrive`].
const MAX_PITCH_DEG: f32 = 89.9;

/// One camera sample as the device produced it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseSample {
    /// Host timestamp of the sample, nanoseconds.
    pub sample_ns: u64,
    /// Rotation and lens at that instant.
    pub pose: CameraPose,
}

impl PoseSample {
    /// Builds a sample.
    pub const fn new(sample_ns: u64, pose: CameraPose) -> Self {
        Self { sample_ns, pose }
    }
}

/// Limits on how far the predictor may run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PredictionPolicy {
    /// Never extrapolate further than this, however old the target time is.
    pub max_horizon_ns: u64,
    /// Clamp on estimated angular speed, degrees per second.
    pub max_rate_deg_s: f32,
    /// Stop predicting when the freshest sample is older than this.
    pub stale_after_ns: u64,
}

impl PredictionPolicy {
    /// 50 ms horizon, 720 deg/s, 100 ms staleness.
    pub const DEFAULT: Self = Self {
        max_horizon_ns: 50_000_000,
        max_rate_deg_s: 720.0,
        stale_after_ns: 100_000_000,
    };
}

impl Default for PredictionPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Extrapolates camera rotation from a short history of samples.
#[derive(Clone, Debug)]
pub struct PosePredictor {
    policy: PredictionPolicy,
    samples: [Option<PoseSample>; CAPACITY],
    /// Index the next sample goes to.
    head: usize,
    /// Number of valid samples, saturating at [`CAPACITY`].
    len: usize,
}

impl PosePredictor {
    /// Empty predictor with the given limits.
    pub fn new(policy: PredictionPolicy) -> Self {
        Self {
            policy,
            samples: [None; CAPACITY],
            head: 0,
            len: 0,
        }
    }

    /// Limits in force.
    pub fn policy(&self) -> PredictionPolicy {
        self.policy
    }

    /// Adds a sample. Returns `false` for an invalid pose, a duplicate
    /// timestamp, or one that arrives out of order — all of which would poison
    /// the slope.
    pub fn observe(&mut self, sample: PoseSample) -> bool {
        if !sample.pose.is_valid() {
            return false;
        }
        if let Some(last) = self.last() {
            if sample.sample_ns <= last.sample_ns {
                return false;
            }
        }
        self.samples[self.head] = Some(sample);
        self.head = (self.head + 1) % CAPACITY;
        self.len = (self.len + 1).min(CAPACITY);
        true
    }

    /// Freshest sample.
    pub fn last(&self) -> Option<PoseSample> {
        if self.len == 0 {
            return None;
        }
        self.samples[(self.head + CAPACITY - 1) % CAPACITY]
    }

    /// Retained samples, oldest first.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether nothing has been observed yet.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Retained samples, oldest first.
    pub fn samples(&self) -> impl Iterator<Item = PoseSample> + '_ {
        let start = (self.head + CAPACITY - self.len) % CAPACITY;
        (0..self.len)
            .map(move |i| self.samples[(start + i) % CAPACITY].expect("window is contiguous"))
    }

    /// Estimated angular speed `[yaw, pitch]` in degrees per second.
    ///
    /// Yaw is measured along the shortest way around, so crossing ±180 does not
    /// register as a 360 degree spin.
    pub fn rate_deg_s(&self) -> [f32; 2] {
        self.fit_rate().unwrap_or([0.0, 0.0])
    }

    /// Pose extrapolated to `at_ns`.
    ///
    /// `None` when nothing has been observed, or when the freshest sample is
    /// older than [`PredictionPolicy::stale_after_ns`]. A time before the last
    /// sample returns the last pose unchanged — extrapolating backwards is never
    /// what the caller wants.
    pub fn predict(&self, at_ns: u64) -> Option<CameraPose> {
        let last = self.last()?;
        if at_ns < last.sample_ns {
            return Some(last.pose);
        }
        let age = at_ns - last.sample_ns;
        if age > self.policy.stale_after_ns {
            return None;
        }
        let horizon = age.min(self.policy.max_horizon_ns);
        let [yaw_rate, pitch_rate] = self.rate_deg_s();
        let yaw_rate = yaw_rate.clamp(-self.policy.max_rate_deg_s, self.policy.max_rate_deg_s);
        let pitch_rate = pitch_rate.clamp(-self.policy.max_rate_deg_s, self.policy.max_rate_deg_s);
        let dt_s = horizon as f32 / 1e9;
        Some(CameraPose {
            yaw_deg: wrap_deg(last.pose.yaw_deg + yaw_rate * dt_s),
            pitch_deg: (last.pose.pitch_deg + pitch_rate * dt_s)
                .clamp(-MAX_PITCH_DEG, MAX_PITCH_DEG),
            ..last.pose
        })
    }

    /// Least-squares slope of yaw and pitch against time.
    fn fit_rate(&self) -> Option<[f32; 2]> {
        if self.len < 2 {
            return None;
        }
        let last = self.last()?;
        let mut points = [(0.0_f64, 0.0_f64, 0.0_f64); CAPACITY];
        let mut count = 0;
        let (mut sum_t, mut sum_yaw, mut sum_pitch) = (0.0_f64, 0.0_f64, 0.0_f64);
        for sample in self.samples() {
            let t = (sample.sample_ns as f64 - last.sample_ns as f64) / 1e9;
            let yaw = shortest_delta_deg(last.pose.yaw_deg, sample.pose.yaw_deg) as f64;
            let pitch = (sample.pose.pitch_deg - last.pose.pitch_deg) as f64;
            points[count] = (t, yaw, pitch);
            count += 1;
            sum_t += t;
            sum_yaw += yaw;
            sum_pitch += pitch;
        }
        let n = count as f64;
        let (t_mean, yaw_mean, pitch_mean) = (sum_t / n, sum_yaw / n, sum_pitch / n);
        let (mut num_yaw, mut num_pitch, mut den) = (0.0_f64, 0.0_f64, 0.0_f64);
        for (t, yaw, pitch) in points.iter().take(count) {
            let dt = t - t_mean;
            num_yaw += dt * (yaw - yaw_mean);
            num_pitch += dt * (pitch - pitch_mean);
            den += dt * dt;
        }
        if den <= 1e-12 {
            return None;
        }
        Some([(num_yaw / den) as f32, (num_pitch / den) as f32])
    }
}

impl Default for PosePredictor {
    fn default() -> Self {
        Self::new(PredictionPolicy::DEFAULT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ns: u64, yaw: f32, pitch: f32) -> PoseSample {
        PoseSample::new(ns, CameraPose::new(yaw, pitch))
    }

    /// Observe one sample per millisecond, `step_deg` apart.
    fn ramp(n: u64, step_deg: f32) -> PosePredictor {
        let mut predictor = PosePredictor::default();
        for i in 0..n {
            assert!(predictor.observe(sample(i * 1_000_000, i as f32 * step_deg, 0.0)));
        }
        predictor
    }

    #[test]
    fn constant_rate_is_extrapolated() {
        // 0.1 deg per ms = 100 deg/s.
        let predictor = ramp(8, 0.1);
        assert!((predictor.rate_deg_s()[0] - 100.0).abs() < 0.5);

        let last_ns = 7_000_000;
        let predicted = predictor.predict(last_ns + 8_000_000).expect("fresh");
        assert!(
            (predicted.yaw_deg - 1.5).abs() < 0.05,
            "expected 1.5 deg, got {}",
            predicted.yaw_deg
        );
        // Lens and near/far must survive untouched.
        assert_eq!(predicted.fov_y_deg, CameraPose::DEFAULT.fov_y_deg);
    }

    #[test]
    fn predicting_at_the_last_sample_returns_it() {
        let predictor = ramp(4, 0.25);
        let predicted = predictor.predict(3_000_000).expect("fresh");
        assert!((predicted.yaw_deg - 0.75).abs() < 1e-4);
    }

    #[test]
    fn yaw_wrap_does_not_become_a_full_turn() {
        let mut predictor = PosePredictor::default();
        assert!(predictor.observe(sample(0, 179.0, 0.0)));
        assert!(predictor.observe(sample(10_000_000, -180.0, 0.0)));
        // 179 -> 180 is +1 deg, i.e. 100 deg/s.
        assert!((predictor.rate_deg_s()[0] - 100.0).abs() < 0.5);

        let predicted = predictor.predict(20_000_000).expect("fresh");
        assert!(
            (predicted.yaw_deg + 179.0).abs() < 0.05,
            "expected -179, got {}",
            predicted.yaw_deg
        );
    }

    #[test]
    fn absurd_rates_are_clamped() {
        let mut predictor = PosePredictor::default();
        assert!(predictor.observe(sample(0, 0.0, 0.0)));
        assert!(predictor.observe(sample(1_000_000, 90.0, 0.0)));
        // 90 deg in 1 ms is 90000 deg/s; the policy allows 720.
        assert!((predictor.rate_deg_s()[0] - 90_000.0).abs() < 500.0);

        let predicted = predictor.predict(11_000_000).expect("fresh");
        assert!(
            predicted.yaw_deg <= 90.0 + 720.0 * 0.010 + 1e-3,
            "prediction ran past the clamp: {}",
            predicted.yaw_deg
        );
        assert!(predicted.yaw_deg > 90.0);
    }

    #[test]
    fn horizon_is_clamped() {
        // A long staleness window, so the horizon is what actually limits us.
        let mut predictor = PosePredictor::new(PredictionPolicy {
            max_horizon_ns: 50_000_000,
            stale_after_ns: 2_000_000_000,
            ..PredictionPolicy::DEFAULT
        });
        for i in 0..8_u64 {
            assert!(predictor.observe(sample(i * 1_000_000, i as f32 * 0.1, 0.0)));
        }
        let far = predictor.predict(1_000_000_000).expect("within staleness");
        // 50 ms at 100 deg/s, not the 993 ms asked for.
        assert!(
            (far.yaw_deg - (0.7 + 5.0)).abs() < 0.1,
            "expected the horizon clamp, got {}",
            far.yaw_deg
        );
    }

    #[test]
    fn stale_samples_stop_prediction() {
        let predictor = ramp(4, 0.1);
        assert!(predictor.predict(3_000_000 + 200_000_000).is_none());
        // Just inside the staleness window still predicts.
        assert!(predictor.predict(3_000_000 + 90_000_000).is_some());
    }

    #[test]
    fn out_of_order_and_invalid_samples_are_ignored() {
        let mut predictor = PosePredictor::default();
        assert!(predictor.observe(sample(10, 0.0, 0.0)));
        assert!(
            !predictor.observe(sample(10, 5.0, 0.0)),
            "duplicate timestamp"
        );
        assert!(!predictor.observe(sample(5, 5.0, 0.0)), "older timestamp");
        let mut broken = CameraPose::new(1.0, 0.0);
        broken.fov_y_deg = 0.0;
        assert!(!predictor.observe(PoseSample::new(20, broken)));
        assert_eq!(predictor.len(), 1);
        assert!((predictor.last().expect("one").pose.yaw_deg).abs() < 1e-6);
    }

    #[test]
    fn fit_lags_a_reversal_then_flips() {
        // Rise, then fall. The window fit cannot turn on a coin: this is the
        // documented price of rejecting single-sample jitter, not a bug.
        let mut predictor = PosePredictor::default();
        for (i, yaw) in [0.0_f32, 1.0, 2.0, 1.5, 1.0].iter().enumerate() {
            assert!(predictor.observe(sample(i as u64 * 10_000_000, *yaw, 0.0)));
        }
        let lagging = predictor.rate_deg_s()[0];
        assert!(
            lagging > 0.0,
            "still rising on a 5-sample window: {lagging}"
        );
        assert!(
            lagging < 60.0,
            "the reversal must already have cut the slope, got {lagging}"
        );

        // Three more falling samples are enough to flip the sign.
        for (i, yaw) in [0.5_f32, 0.0, -0.5].iter().enumerate() {
            assert!(predictor.observe(sample((5 + i) as u64 * 10_000_000, *yaw, 0.0)));
        }
        let flipped = predictor.rate_deg_s()[0];
        assert!(flipped < 0.0, "slope should have flipped, got {flipped}");

        let predicted = predictor.predict(80_000_000).expect("fresh");
        assert!(
            predicted.yaw_deg < -0.5,
            "prediction should keep moving down, got {}",
            predicted.yaw_deg
        );
    }
}
