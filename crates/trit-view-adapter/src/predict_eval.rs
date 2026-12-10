//! Does prediction actually help? Measured against ground-truth motion.
//!
//! The warp path has two ways to spend latency budget:
//!
//! - **hold + warp**: render with the pose latched at submit, then warp that
//!   frame to the pose known at present time. Exact in rotation, but the warp
//!   distance is the full latency, so the guard band has to cover it and the
//!   border holes are as wide as the motion.
//! - **predict + warp**: render with the pose predicted for present time, then
//!   warp the (smaller) residual. Fewer border holes, but the predictor can be
//!   wrong, and a wrong prediction makes the residual *larger* than doing
//!   nothing.
//!
//! This module answers the only question that matters for that trade — how much
//! of the latency the predictor actually removes, and on which motions it makes
//! things worse — with numbers from fixed traces instead of intuition.
//!
//! Everything here is pure arithmetic on a synthetic camera: no renderer, no
//! window, no GPU. It says nothing about how prediction *looks*; it only says how
//! far the residual is in degrees and in pixels at a given lens.

use crate::predict::{PosePredictor, PoseSample, PredictionPolicy};
use crate::warp::shortest_delta_deg;
use crate::CameraPose;

/// Reference frame size and lens for the pixel conversion. 1080p at 60 deg
/// vertical FOV gives `f = 540 / tan(30 deg) = 935.3 px` — the same `f` the warp
/// code uses, just expressed in pixels instead of NDC.
pub const REF_HEIGHT_PX: f32 = 1080.0;
/// Vertical field of view of the reference lens, degrees.
pub const REF_FOV_Y_DEG: f32 = 60.0;

/// A scripted camera motion, in yaw degrees over time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    /// Constant turn rate, the case prediction is built for.
    Constant { rate_deg_s: f32 },
    /// Sinusoidal turn: the predictor's linear fit lags the curve.
    Sine { freq_hz: f32, amp_deg: f32 },
    /// Constant rate until `at_ns`, then a dead stop: the overshoot case.
    Stop { rate_deg_s: f32, at_ns: u64 },
    /// Constant rate plus deterministic per-sample jitter: the noise case.
    Jitter { rate_deg_s: f32, jitter_deg: f32 },
}

impl Motion {
    /// Name used in reports.
    pub fn name(&self) -> String {
        match self {
            Self::Constant { rate_deg_s } => format!("constant {rate_deg_s:.0} deg/s"),
            Self::Sine { freq_hz, amp_deg } => format!("sine {freq_hz:.1} Hz +/-{amp_deg:.0} deg"),
            Self::Stop { rate_deg_s, at_ns } => {
                format!(
                    "stop at {:.0} ms, {rate_deg_s:.0} deg/s",
                    *at_ns as f32 / 1e6
                )
            }
            Self::Jitter {
                rate_deg_s,
                jitter_deg,
            } => format!("jitter +/-{jitter_deg:.1} deg on {rate_deg_s:.0} deg/s"),
        }
    }

    /// Ground-truth yaw at `t_ns`.
    pub fn yaw_at(&self, t_ns: u64) -> f32 {
        let t_s = t_ns as f64 / 1e9;
        match *self {
            Self::Constant { rate_deg_s } => rate_deg_s as f64 * t_s,
            Self::Sine { freq_hz, amp_deg } => {
                amp_deg as f64 * (std::f64::consts::TAU * freq_hz as f64 * t_s).sin()
            }
            Self::Stop { rate_deg_s, at_ns } => {
                let t = t_s.min(at_ns as f64 / 1e9);
                rate_deg_s as f64 * t
            }
            Self::Jitter {
                rate_deg_s,
                jitter_deg,
            } => rate_deg_s as f64 * t_s + jitter_deg as f64 * pseudo_noise(t_ns),
        }
        .rem_euclid(360.0) as f32
    }

    /// Ground-truth pose at `t_ns`.
    pub fn pose_at(&self, t_ns: u64) -> CameraPose {
        CameraPose {
            yaw_deg: self.yaw_at(t_ns),
            pitch_deg: 0.0,
            ..CameraPose::DEFAULT
        }
    }
}

/// Deterministic noise in `[-1, 1]` keyed on the sample time, so a trace is
/// reproducible run to run without carrying a PRNG through the API.
fn pseudo_noise(t_ns: u64) -> f64 {
    let mut x = (t_ns / 1_000_000) ^ 0x9e37_79b9_7f4a_7c15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    (x % 2001) as f64 / 1000.0 - 1.0
}

/// Sampling and framing of an evaluation run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EvalConfig {
    /// Spacing of device samples, nanoseconds (1 kHz by default).
    pub sample_period_ns: u64,
    /// Frame spacing, nanoseconds.
    pub frame_period_ns: u64,
    /// Latency being compensated: present time minus submit time, nanoseconds.
    pub horizon_ns: u64,
    /// Frames to evaluate after the warm-up.
    pub frames: usize,
}

impl EvalConfig {
    /// 1 kHz samples, 120 Hz frames, one frame (8.33 ms) of latency, 240 frames.
    pub const DEFAULT: Self = Self {
        sample_period_ns: 1_000_000,
        frame_period_ns: 8_333_333,
        horizon_ns: 8_333_333,
        frames: 240,
    };

    /// Samples kept before the first evaluated frame.
    fn warmup_ns(&self) -> u64 {
        self.sample_period_ns * 8
    }
}

/// Distribution of one policy's residual on one motion.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Residual {
    /// Root-mean-square residual, degrees.
    pub rms_deg: f64,
    /// 95th percentile residual, degrees.
    pub p95_deg: f64,
    /// Worst single frame, degrees.
    pub max_deg: f64,
    /// RMS residual in pixels of the reference lens.
    pub rms_px: f64,
    /// Frames where this policy did worse than holding the submit-time pose.
    pub worse_than_hold: usize,
}

/// Both policies on one motion.
#[derive(Clone, Debug)]
pub struct MotionReport {
    pub name: String,
    /// Residual of `pose(submit)` held to present time, then warped.
    pub hold: Residual,
    /// Residual of the predicted pose, i.e. what the warp still has to cover.
    pub predict: Residual,
    /// How often the predictor produced no answer (stale input).
    pub predict_unavailable: usize,
    /// Frames evaluated.
    pub frames: usize,
}

impl MotionReport {
    /// Fraction of evaluated frames where prediction was worse than holding.
    pub fn worse_frac(&self) -> f64 {
        if self.frames == 0 {
            return 0.0;
        }
        self.predict.worse_than_hold as f64 / self.frames as f64
    }

    /// RMS improvement of prediction over holding, percent. Negative means the
    /// predictor made the residual worse.
    pub fn rms_improvement_pct(&self) -> f64 {
        if self.hold.rms_deg <= 1e-9 {
            return 0.0;
        }
        (1.0 - self.predict.rms_deg / self.hold.rms_deg) * 100.0
    }
}

/// Runs one motion through both policies.
pub fn evaluate(motion: Motion, policy: PredictionPolicy, config: EvalConfig) -> MotionReport {
    let mut predictor = PosePredictor::new(policy);
    let warmup = config.warmup_ns();
    let start = warmup;
    let end = start + config.frames as u64 * config.frame_period_ns;

    // Feed every sample up to `end`, and evaluate when a frame's submit time is
    // reached. Samples are observed *before* the frame that submits on the same
    // instant, matching a device that latches what it already has.
    let mut hold_errors = Vec::with_capacity(config.frames);
    let mut predict_errors = Vec::with_capacity(config.frames);
    let mut unavailable = 0usize;
    let mut next_frame = start;

    let mut t = 0u64;
    while t <= end {
        let pose = motion.pose_at(t);
        predictor.observe(PoseSample::new(t, pose));

        while next_frame <= t {
            let present = next_frame + config.horizon_ns;
            let truth = motion.pose_at(present).yaw_deg;
            let held = pose.yaw_deg;
            hold_errors.push(angle_between(held, truth));

            match predictor.predict(present) {
                Some(predicted) => predict_errors.push(angle_between(predicted.yaw_deg, truth)),
                None => {
                    unavailable += 1;
                    // Count as "no better than holding": the warp falls back to
                    // the latched pose.
                    predict_errors.push(angle_between(held, truth));
                }
            }
            next_frame += config.frame_period_ns;
        }
        t += config.sample_period_ns;
    }

    let hold = summarise(&hold_errors, &hold_errors);
    let predict = summarise(&predict_errors, &hold_errors);
    MotionReport {
        name: motion.name(),
        hold,
        predict,
        predict_unavailable: unavailable,
        frames: config.frames,
    }
}

/// Builds one [`Residual`]. `reference` is the hold-policy error per frame, used
/// only to count frames where this policy was worse.
fn summarise(errors: &[f64], reference: &[f64]) -> Residual {
    if errors.is_empty() {
        return Residual::default();
    }
    let n = errors.len() as f64;
    let rms = (errors.iter().map(|e| e * e).sum::<f64>() / n).sqrt();
    let mut sorted = errors.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    let p95 = sorted[((sorted.len() as f64 * 0.95) as usize).min(sorted.len() - 1)];
    let max = *sorted.last().expect("non-empty");
    let worse = errors
        .iter()
        .zip(reference.iter())
        .filter(|(e, r)| e > r)
        .count();
    Residual {
        rms_deg: rms,
        p95_deg: p95,
        max_deg: max,
        rms_px: degrees_to_px(rms),
        worse_than_hold: worse,
    }
}

/// Absolute angular difference, degrees, along the shortest way around.
fn angle_between(a: f32, b: f32) -> f64 {
    shortest_delta_deg(a, b).abs() as f64
}

/// Converts an angular offset to pixels of the reference lens.
///
/// `f_px = (height / 2) / tan(fov_y / 2)`; the horizontal scale happens to be
/// the same because the aspect ratio cancels.
pub fn degrees_to_px(deg: f64) -> f64 {
    let f_px = (REF_HEIGHT_PX as f64 / 2.0) / (REF_FOV_Y_DEG as f64 / 2.0).to_radians().tan();
    f_px * deg.to_radians().tan()
}

/// The motions worth showing in a report: slow look, fast flick, pan that stops,
/// wobble, and a noisy hand.
pub fn default_motions() -> Vec<Motion> {
    vec![
        Motion::Constant { rate_deg_s: 90.0 },
        Motion::Constant { rate_deg_s: 400.0 },
        Motion::Sine {
            freq_hz: 0.5,
            amp_deg: 30.0,
        },
        Motion::Sine {
            freq_hz: 2.0,
            amp_deg: 10.0,
        },
        Motion::Stop {
            rate_deg_s: 120.0,
            at_ns: 1_000_000_000,
        },
        Motion::Jitter {
            rate_deg_s: 60.0,
            jitter_deg: 0.5,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_rate_prediction_removes_most_of_the_residual() {
        let report = evaluate(
            Motion::Constant { rate_deg_s: 90.0 },
            PredictionPolicy::DEFAULT,
            EvalConfig::DEFAULT,
        );
        // Holding for one frame at 90 deg/s leaves 0.75 deg; the fit sees the
        // slope and should cut that by more than an order of magnitude.
        assert!(
            report.hold.rms_deg > 0.7,
            "hold rms {}",
            report.hold.rms_deg
        );
        assert!(
            report.predict.rms_deg < report.hold.rms_deg * 0.1,
            "predict rms {} vs hold {}",
            report.predict.rms_deg,
            report.hold.rms_deg
        );
        assert_eq!(report.predict_unavailable, 0);
    }

    #[test]
    fn a_stop_overshoots_but_not_past_the_held_error() {
        let report = evaluate(
            Motion::Stop {
                rate_deg_s: 120.0,
                at_ns: 1_000_000_000,
            },
            PredictionPolicy::DEFAULT,
            EvalConfig::DEFAULT,
        );
        // The window is 8 ms and the horizon is one frame (8.33 ms), so the
        // overshoot a stop can produce is bounded by ~8 ms of motion — never more
        // than the full-frame error holding leaves. This test pins that relation:
        // it holds for these numbers and would break if the window outgrew the
        // horizon.
        assert!(
            report.predict.max_deg <= report.hold.max_deg + 1e-3,
            "predict max {} vs hold max {}",
            report.predict.max_deg,
            report.hold.max_deg
        );
        assert!(
            report.predict.max_deg < 2.0,
            "overshoot too large: {}",
            report.predict.max_deg
        );
        assert!(
            report.worse_frac() < 0.05,
            "prediction worse on {}% of frames",
            report.worse_frac() * 100.0
        );
    }

    #[test]
    fn jitter_makes_prediction_a_coin_flip() {
        // A steady pan with half a degree of per-sample noise: the gain collapses
        // and prediction wins and loses about equally often. Pinned so nobody
        // "fixes" the predictor into looking good on this trace.
        let report = evaluate(
            Motion::Jitter {
                rate_deg_s: 60.0,
                jitter_deg: 0.5,
            },
            PredictionPolicy::DEFAULT,
            EvalConfig::DEFAULT,
        );
        assert!(
            report.rms_improvement_pct() < 10.0,
            "unexpected gain {}%",
            report.rms_improvement_pct()
        );
        assert!(
            report.worse_frac() > 0.2 && report.worse_frac() < 0.6,
            "worse on {}% of frames, expected a coin flip",
            report.worse_frac() * 100.0
        );
        // Neither catastrophic: the residual stays bounded by the noise itself.
        assert!(
            report.predict.rms_deg < 1.5,
            "prediction amplified the noise to {} deg",
            report.predict.rms_deg
        );
    }

    #[test]
    fn pixels_match_the_reference_lens() {
        // 1 deg at 60 deg vertical FOV on a 1080p frame is ~16.3 px.
        let px = degrees_to_px(1.0);
        assert!((px - 16.33).abs() < 0.05, "1 deg = {px} px");
        // Small-angle sanity: doubling the angle roughly doubles the pixels.
        let doubled = degrees_to_px(2.0);
        assert!((doubled / px - 2.0).abs() < 0.02);
    }
}
