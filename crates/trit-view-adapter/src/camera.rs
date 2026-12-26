//! `CameraPose`, drive state, smoothing and angle wrap helpers.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Camera rotation and lens, sampled on its own clock instead of the world tick.
///
/// Position stays in [`WorldPos`] because it must be composed through the frame
/// graph; rotation and lens are pure view state and can be replaced at the very
/// last moment before submission.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraPose {
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub fov_y_deg: f32,
    pub near_m: f32,
    pub far_m: f32,
}

impl CameraPose {
    /// Zero rotation, 60 degree vertical FOV, 0.1 m to 10 km.
    pub const DEFAULT: Self = Self {
        yaw_deg: 0.0,
        pitch_deg: 0.0,
        fov_y_deg: 60.0,
        near_m: 0.1,
        far_m: 10_000.0,
    };

    /// Pose with the default lens and the given rotation.
    pub fn new(yaw_deg: f32, pitch_deg: f32) -> Self {
        Self {
            yaw_deg,
            pitch_deg,
            ..Self::DEFAULT
        }
    }

    /// Whether every field is finite and the lens is usable.
    pub fn is_valid(&self) -> bool {
        self.yaw_deg.is_finite()
            && self.pitch_deg.is_finite()
            && self.fov_y_deg.is_finite()
            && self.fov_y_deg > 0.0
            && self.fov_y_deg < 180.0
            && self.near_m.is_finite()
            && self.near_m > 0.0
            && self.far_m.is_finite()
            && self.far_m > self.near_m
    }
}

impl Default for CameraPose {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Turns raw pointer deltas into camera rotation, one sample at a time.
///
/// The camera reads the backend's freshest sample after the world tick and
/// before submission, so it never waits for a `drain_input` batch. Because that
/// channel is a snapshot rather than a queue, the drive de-duplicates on
/// `sample_ns`: replaying a sample can never double the rotation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraDrive {
    pub(super) yaw_deg: f32,
    pub(super) pitch_deg: f32,
    pub(super) yaw_target_deg: f32,
    pub(super) pitch_target_deg: f32,
    pub(super) sensitivity_deg_per_px: f32,
    pub(super) max_pitch_deg: f32,
    pub(super) last_sample_ns: Option<u64>,
    /// Smoothing time constant in nanoseconds; `None` is a straight 1:1 map.
    pub(super) smoothing_tau_ns: Option<f64>,
}

/// Persistent camera drive state, without a device timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraDriveState {
    /// Displayed yaw in degrees.
    pub yaw_deg: f32,
    /// Displayed pitch in degrees.
    pub pitch_deg: f32,
    /// Target yaw in degrees.
    pub yaw_target_deg: f32,
    /// Target pitch in degrees.
    pub pitch_target_deg: f32,
    /// Degrees per pointer pixel.
    pub sensitivity_deg_per_px: f32,
    /// Symmetric pitch limit in degrees.
    pub max_pitch_deg: f32,
    /// Positive smoothing time constant, or no smoothing.
    pub smoothing_tau_ns: Option<f64>,
}

impl CameraDrive {
    /// Snapshot rotation and settings, excluding the device clock.
    pub fn snapshot(&self) -> CameraDriveState {
        CameraDriveState {
            yaw_deg: self.yaw_deg,
            pitch_deg: self.pitch_deg,
            yaw_target_deg: self.yaw_target_deg,
            pitch_target_deg: self.pitch_target_deg,
            sensitivity_deg_per_px: self.sensitivity_deg_per_px,
            max_pitch_deg: self.max_pitch_deg,
            smoothing_tau_ns: self.smoothing_tau_ns,
        }
    }

    /// Restore valid state exactly, starting a fresh device timestamp axis.
    pub fn from_state(state: CameraDriveState) -> Option<Self> {
        if !state.yaw_deg.is_finite()
            || !(-180.0..180.0).contains(&state.yaw_deg)
            || !state.yaw_target_deg.is_finite()
            || !(-180.0..180.0).contains(&state.yaw_target_deg)
            || !state.max_pitch_deg.is_finite()
            || !(0.0..=89.9).contains(&state.max_pitch_deg)
            || !state.pitch_deg.is_finite()
            || state.pitch_deg.abs() > state.max_pitch_deg
            || !state.pitch_target_deg.is_finite()
            || state.pitch_target_deg.abs() > state.max_pitch_deg
            || !state.sensitivity_deg_per_px.is_finite()
            || state
                .smoothing_tau_ns
                .is_some_and(|tau| !tau.is_finite() || tau <= 0.0)
        {
            return None;
        }
        Some(Self {
            yaw_deg: state.yaw_deg,
            pitch_deg: state.pitch_deg,
            yaw_target_deg: state.yaw_target_deg,
            pitch_target_deg: state.pitch_target_deg,
            sensitivity_deg_per_px: state.sensitivity_deg_per_px,
            max_pitch_deg: state.max_pitch_deg,
            last_sample_ns: None,
            smoothing_tau_ns: state.smoothing_tau_ns,
        })
    }

    /// Drive with the given sensitivity and a symmetric pitch limit.
    pub fn new(sensitivity_deg_per_px: f32, max_pitch_deg: f32) -> Self {
        Self {
            yaw_deg: 0.0,
            pitch_deg: 0.0,
            yaw_target_deg: 0.0,
            pitch_target_deg: 0.0,
            sensitivity_deg_per_px,
            max_pitch_deg: max_pitch_deg.abs().min(89.9),
            last_sample_ns: None,
            smoothing_tau_ns: None,
        }
    }

    /// Smooth the *latched* pose, before hit-testing, with a first-order filter.
    ///
    /// `alpha` is the share of the gap closed per frame at
    /// [`SMOOTHING_REFERENCE_HZ`]. The filter runs per sample with a
    /// time-corrected coefficient (`1 - exp(-dt / tau)`), so the same `alpha`
    /// behaves the same whatever the pointer reports at — a 1 kHz mouse and a
    /// 125 Hz pad settle on the same curve instead of the pad smoothing less.
    ///
    /// This is deliberately **pre-latch**: the pose the game hits-tests is the
    /// pose on screen. Filtering after the latch (smoothed display, raw hits)
    /// desyncs aim from the crosshair, which is a worse bug than the lag.
    ///
    /// What it costs is *tracking* lag, not settling time: a first-order filter
    /// trails a target moving at constant speed by `(1 - alpha) / alpha` frames.
    /// At 120 Hz that is 46.9 ms for `alpha = 0.15` and 8.1 ms for `alpha = 0.5`;
    /// see `docs/LATENCY.md` §5.12. Keep `alpha >= 0.5` unless the game never
    /// tracks a moving target. Values outside `(0, 1)` turn smoothing off.
    pub fn with_smoothing(mut self, alpha: f32) -> Self {
        if alpha.is_finite() && alpha > 0.0 && alpha < 1.0 {
            // tau = -frame / ln(1 - alpha)
            let frame_ns = 1e9 / SMOOTHING_REFERENCE_HZ as f64;
            self.smoothing_tau_ns = Some(-frame_ns / (1.0 - alpha as f64).ln());
        } else {
            self.smoothing_tau_ns = None;
        }
        self
    }

    /// Raw (unsmoothed) yaw target, degrees, wrapped to `[-180, 180)`.
    ///
    /// Equal to [`CameraDrive::yaw_deg`] when smoothing is off. Useful for debug
    /// overlays that want to show both the aim and the shown pose.
    pub fn yaw_target_deg(&self) -> f32 {
        self.yaw_target_deg
    }

    /// Current yaw in degrees, wrapped to `[-180, 180)`.
    pub fn yaw_deg(&self) -> f32 {
        self.yaw_deg
    }

    /// Current pitch in degrees, clamped by the drive's limit.
    pub fn pitch_deg(&self) -> f32 {
        self.pitch_deg
    }

    /// Pose to hand to [`ViewAdapter::latch_camera_rotation`].
    pub fn pose(&self) -> CameraPose {
        CameraPose {
            yaw_deg: self.yaw_deg,
            pitch_deg: self.pitch_deg,
            ..CameraPose::DEFAULT
        }
    }

    /// Applies a sample at most once, keyed by `sample_ns`.
    ///
    /// Returns whether the camera moved. Non-finite deltas and replayed or
    /// out-of-order samples are ignored.
    pub fn apply(&mut self, sample: PointerSample) -> bool {
        if !sample.is_valid() {
            return false;
        }
        if self
            .last_sample_ns
            .is_some_and(|last| sample.sample_ns <= last)
        {
            return false;
        }
        let previous_ns = self.last_sample_ns;
        self.last_sample_ns = Some(sample.sample_ns);

        let delta = sample.dx_px * self.sensitivity_deg_per_px;
        self.yaw_target_deg = wrap_deg(self.yaw_target_deg + delta);
        self.pitch_target_deg = (self.pitch_target_deg
            - sample.dy_px * self.sensitivity_deg_per_px)
            .clamp(-self.max_pitch_deg, self.max_pitch_deg);

        let Some(tau_ns) = self.smoothing_tau_ns else {
            self.yaw_deg = self.yaw_target_deg;
            self.pitch_deg = self.pitch_target_deg;
            return true;
        };

        // Time-corrected: one frame's worth of alpha per reference frame of wall
        // time, no matter how often the device reports.
        let dt_ns = previous_ns.map_or(1e9 / SMOOTHING_REFERENCE_HZ as f64, |last| {
            (sample.sample_ns.saturating_sub(last)) as f64
        });
        let step = 1.0 - (-dt_ns / tau_ns).exp();
        let yaw_step = wrap_deg(self.yaw_target_deg - self.yaw_deg) as f64 * step;
        let pitch_step = (self.pitch_target_deg - self.pitch_deg) as f64 * step;
        self.yaw_deg = wrap_deg(self.yaw_deg + yaw_step as f32);
        self.pitch_deg =
            (self.pitch_deg + pitch_step as f32).clamp(-self.max_pitch_deg, self.max_pitch_deg);
        yaw_step.abs() > 1e-6 || pitch_step.abs() > 1e-6
    }
}

/// Reference frame rate the per-frame `alpha` is defined at (see
/// [`CameraDrive::with_smoothing`]).
pub const SMOOTHING_REFERENCE_HZ: f32 = 120.0;

pub(super) fn wrap_deg(deg: f32) -> f32 {
    let wrapped = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if wrapped == 180.0 {
        -180.0
    } else {
        wrapped
    }
}
