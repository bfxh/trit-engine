//! **L1 · contract** — engine → view: the snapshot the renderer is allowed to see, and the backend it talks to.
//!
//! D-03 adapter: engine -> LSSMJ view contract.
//!
//! Canonical view types live in `lssmj-view` (LSSMJ). This crate only maps
//! kernel `WorldPos` to camera-relative `InstanceView` and builds
//! `SceneFrame`; it must not define a second view contract. Since `view-api/1`
//! the exact box / capsule is carried in [`InstanceView::shape`]. The legacy
//! [`shape_hint`] bits in `flags` are still populated for backends that have not
//! moved to the shape slot, but the shape slot wins when both are present.
//!
//! Boundary:
//! - engine owns `WorldSnapshot`, tick, physics, replay hash;
//! - LSSMJ owns `ViewSnapshot` / `SceneFrame` / `FrameOutput` / input;
//! - this adapter is the only engine-side bridge.

#![forbid(unsafe_code)]

mod camera_feel;
mod predict;
mod predict_eval;
pub mod shape_hint;
mod warp;
mod warp_cpu;

use std::error::Error;
use std::fmt;

use trit_kernel::prelude::*;

pub use camera_feel::{
    evaluate as evaluate_feel, input_age_ms, tracking_lag_continuous_ms, tracking_lag_ms,
    FeelReport, Filter, InputAge, Trace, DEFAULT_SENSITIVITY_DEG_PER_PX,
};
pub use lssmj_view::{
    interpolate, interpolate_rotation, AssetId, CameraState, EntityId, FrameOutput, HitEntry,
    InputEvent, InputKind, InstanceView, PointerSample, SceneFrame, ShapeView, UiItem, ViewBackend,
    ViewError, ViewSnapshot, VIEW_API_VERSION,
};
pub use predict::{PosePredictor, PoseSample, PredictionPolicy};
pub use predict_eval::{
    default_motions, degrees_to_px, evaluate, EvalConfig, Motion, MotionReport, Residual,
};
pub use warp::{DepthWarp, WarpPlan, WarpSource};
pub use warp_cpu::{
    fill_holes, warp_frame, DepthFrame, FillStats, FrameError, Hole, HoleFill, WarpedFrame,
};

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
    yaw_deg: f32,
    pitch_deg: f32,
    yaw_target_deg: f32,
    pitch_target_deg: f32,
    sensitivity_deg_per_px: f32,
    max_pitch_deg: f32,
    last_sample_ns: Option<u64>,
    /// Smoothing time constant in nanoseconds; `None` is a straight 1:1 map.
    smoothing_tau_ns: Option<f64>,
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

fn wrap_deg(deg: f32) -> f32 {
    let wrapped = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if wrapped == 180.0 {
        -180.0
    } else {
        wrapped
    }
}

/// Exact shape in engine millimetres, before conversion to the view contract.
///
/// Kept integral so [`InstanceSpec`] stays `Eq` and no precision is lost before
/// the adapter converts to metres. `Box` half extents and `Capsule` radius /
/// segment half-height must be positive (capsule half-height may be zero for a
/// sphere); the adapter rejects anything else instead of emitting an invalid
/// frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeSpec {
    /// Axis-aligned box half extents, millimetres.
    Box { half_mm: [i64; 3] },
    /// Vertical capsule radius and segment half-height, millimetres.
    Capsule { radius_mm: i64, half_height_mm: i64 },
}

impl ShapeSpec {
    /// Whether the dimensions can describe a real shape.
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Box { half_mm } => half_mm.iter().all(|half| *half > 0),
            Self::Capsule {
                radius_mm,
                half_height_mm,
            } => *radius_mm > 0 && *half_height_mm >= 0,
        }
    }

    /// Converts to the view contract's exact metre representation.
    pub fn to_view(self) -> ShapeView {
        match self {
            Self::Box { half_mm } => ShapeView::Box {
                half_m: [
                    half_mm[0] as f32 / 1_000.0,
                    half_mm[1] as f32 / 1_000.0,
                    half_mm[2] as f32 / 1_000.0,
                ],
            },
            Self::Capsule {
                radius_mm,
                half_height_mm,
            } => ShapeView::Capsule {
                radius_m: radius_mm as f32 / 1_000.0,
                half_height_m: half_height_mm as f32 / 1_000.0,
            },
        }
    }
}

/// Engine-side instance input before it is made camera-relative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstanceSpec {
    pub id: u64,
    pub asset: u64,
    pub position: WorldPos,
    pub prev_position: Option<WorldPos>,
    /// Optional orientation as a unit quaternion `[x, y, z, w]` in Q30.
    ///
    /// Kept integral for the same reason as [`ShapeSpec`]: `InstanceSpec` stays
    /// `Eq` and no precision is lost before the adapter converts to `f32`.
    pub rotation_q30: Option<[i32; 4]>,
    /// Previous tick's orientation, for view interpolation.
    pub prev_rotation_q30: Option<[i32; 4]>,
    /// Exact shape, or `None` to keep the legacy asset/envelope path.
    pub shape: Option<ShapeSpec>,
    /// Backend flags. [`shape_hint`] still reserves bits 8..32 for the legacy
    /// quantized fallback; bits 0..8 stay free.
    pub flags: u32,
}

#[derive(Debug)]
pub enum AdapterError {
    Kernel(KernelError),
    View(ViewError),
    FrameIdExhausted,
    /// Camera pose is non-finite or the lens is unusable.
    InvalidPose(CameraPose),
    /// A shape dimension is zero, negative, or otherwise unusable.
    InvalidShape(ShapeSpec),
    /// A rotation is not a finite unit quaternion in Q30.
    InvalidRotation([i32; 4]),
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel(error) => write!(f, "kernel: {error}"),
            Self::View(error) => write!(f, "view: {error}"),
            Self::FrameIdExhausted => f.write_str("view frame id exhausted"),
            Self::InvalidPose(pose) => write!(f, "invalid camera pose: {pose:?}"),
            Self::InvalidShape(shape) => write!(f, "invalid instance shape: {shape:?}"),
            Self::InvalidRotation(rotation) => {
                write!(f, "invalid instance rotation: {rotation:?}")
            }
        }
    }
}

impl Error for AdapterError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Kernel(error) => Some(error),
            Self::View(error) => Some(error),
            Self::FrameIdExhausted => None,
            Self::InvalidPose(_) => None,
            Self::InvalidShape(_) => None,
            Self::InvalidRotation(_) => None,
        }
    }
}

impl From<KernelError> for AdapterError {
    fn from(error: KernelError) -> Self {
        Self::Kernel(error)
    }
}

impl From<ViewError> for AdapterError {
    fn from(error: ViewError) -> Self {
        Self::View(error)
    }
}

/// Q30 is the engine's integral unit-quaternion scale: `1 << 30`.
const QUAT_ONE: i32 = 1 << 30;

/// Convert a Q30 unit quaternion to the view contract's `f32` components.
fn q30_to_view(rotation: [i32; 4]) -> Result<[f32; 4], AdapterError> {
    let norm_sq: i128 = rotation
        .iter()
        .map(|value| (*value as i128) * (*value as i128))
        .sum();
    let norm = norm_sq.isqrt();
    if (norm - QUAT_ONE as i128).abs() > QUAT_ONE as i128 / 1_000 {
        return Err(AdapterError::InvalidRotation(rotation));
    }
    Ok([
        rotation[0] as f32 / QUAT_ONE as f32,
        rotation[1] as f32 / QUAT_ONE as f32,
        rotation[2] as f32 / QUAT_ONE as f32,
        rotation[3] as f32 / QUAT_ONE as f32,
    ])
}

/// Engine-side adapter. It owns the kernel frame graph and turns authoritative
/// positions into camera-relative `InstanceView`s.
#[derive(Debug)]
pub struct ViewAdapter {
    graph: FrameGraph,
    next_view_frame_id: u64,
}

impl ViewAdapter {
    pub fn new(graph: FrameGraph) -> Self {
        Self {
            graph,
            next_view_frame_id: 0,
        }
    }

    pub fn graph(&self) -> &FrameGraph {
        &self.graph
    }

    pub fn build_snapshot(
        &self,
        tick: Tick,
        camera: WorldPos,
        pose: CameraPose,
        instances: &[InstanceSpec],
    ) -> Result<ViewSnapshot, AdapterError> {
        if !pose.is_valid() {
            return Err(AdapterError::InvalidPose(pose));
        }
        let mut views = Vec::with_capacity(instances.len());
        for spec in instances {
            let transform_m = self.graph.render_relative(camera, spec.position)?;
            let prev_transform_m = match spec.prev_position {
                Some(previous) => Some(self.graph.render_relative(camera, previous)?),
                None => None,
            };
            let shape = match spec.shape {
                Some(shape) if shape.is_valid() => Some(shape.to_view()),
                Some(shape) => return Err(AdapterError::InvalidShape(shape)),
                None => None,
            };
            let rotation = spec.rotation_q30.map(q30_to_view).transpose()?;
            let prev_rotation = spec.prev_rotation_q30.map(q30_to_view).transpose()?;
            views.push(InstanceView {
                id: EntityId::new(spec.id),
                asset: AssetId::new(spec.asset),
                transform_m,
                prev_transform_m,
                rotation,
                prev_rotation,
                shape,
                flags: spec.flags,
            });
        }

        let view_frame = lssmj_view::FrameId::new(camera.frame.get());
        Ok(ViewSnapshot {
            tick: tick.0,
            frame_id: view_frame,
            camera: CameraState {
                frame: view_frame,
                yaw_deg: pose.yaw_deg,
                pitch_deg: pose.pitch_deg,
                fov_y_deg: pose.fov_y_deg,
                near_m: pose.near_m,
                far_m: pose.far_m,
            },
            instances: views,
        })
    }

    /// Replaces camera rotation and lens right before submission.
    ///
    /// Rotation-only is deliberate: `InstanceView::transform_m` is camera
    /// *position* relative, so moving the camera would invalidate every entry
    /// and needs a rebuild. Rotation and lens are pure view state, so they can
    /// be latched after command recording without touching the instance list.
    ///
    /// Returns whether anything changed.
    pub fn latch_camera_rotation(
        frame: &mut SceneFrame,
        pose: CameraPose,
    ) -> Result<bool, AdapterError> {
        if !pose.is_valid() {
            return Err(AdapterError::InvalidPose(pose));
        }
        let camera = &mut frame.snapshot.camera;
        let changed = camera.yaw_deg != pose.yaw_deg
            || camera.pitch_deg != pose.pitch_deg
            || camera.fov_y_deg != pose.fov_y_deg
            || camera.near_m != pose.near_m
            || camera.far_m != pose.far_m;
        if changed {
            camera.yaw_deg = pose.yaw_deg;
            camera.pitch_deg = pose.pitch_deg;
            camera.fov_y_deg = pose.fov_y_deg;
            camera.near_m = pose.near_m;
            camera.far_m = pose.far_m;
            frame.validate()?;
        }
        Ok(changed)
    }

    pub fn build_frame(
        &mut self,
        snapshot: ViewSnapshot,
        alpha: f32,
        clear_rgba: [f32; 4],
        ui: Vec<UiItem>,
    ) -> Result<SceneFrame, AdapterError> {
        if !alpha.is_finite() || !(0.0..=1.0).contains(&alpha) {
            return Err(AdapterError::View(ViewError::InvalidAlpha(alpha)));
        }
        let frame_id = self.next_view_frame_id;
        self.next_view_frame_id = self
            .next_view_frame_id
            .checked_add(1)
            .ok_or(AdapterError::FrameIdExhausted)?;
        let frame = SceneFrame {
            frame_id,
            snapshot,
            alpha,
            clear_rgba,
            ui,
        };
        frame.validate()?;
        Ok(frame)
    }

    pub fn submit<B: ViewBackend>(
        &self,
        backend: &mut B,
        frame: &SceneFrame,
    ) -> Result<FrameOutput, AdapterError> {
        backend.submit(frame).map_err(AdapterError::View)
    }

    /// Takes the input batch LSSMJ routed for the next tick. The engine turns
    /// these raw `InputEvent`s into commands; the adapter does not interpret UI
    /// semantics or mutate world state.
    pub fn drain_input<B: ViewBackend>(&self, backend: &mut B) -> Vec<InputEvent> {
        backend.drain_input()
    }

    /// Reads the backend's freshest pointer sample and advances `drive`.
    ///
    /// Call after the world tick and immediately before
    /// [`ViewAdapter::latch_camera_rotation`]; waiting for `drain_input` instead
    /// would cost up to a full tick of camera latency.
    ///
    /// [`CameraPoll::sample`] is the sample this frame actually consumed. Pass
    /// its `sample_ns` to `FrameClock::mark_sample(Marker::Input, ..)` before the
    /// remaining markers: the sample carries the timestamp, the loop must not
    /// re-stamp it with "when I noticed it", or `input age` reads zero forever.
    pub fn poll_camera<B: ViewBackend>(&self, backend: &B, drive: &mut CameraDrive) -> CameraPoll {
        let sample = backend
            .latest_pointer()
            .filter(|sample| drive.apply(*sample));
        CameraPoll {
            pose: drive.pose(),
            sample,
        }
    }
}

/// Outcome of one [`ViewAdapter::poll_camera`] call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraPoll {
    /// Pose after consuming whatever the backend had.
    pub pose: CameraPose,
    /// The sample this poll consumed, or `None` when nothing new arrived
    /// (no sample, a replayed `sample_ns`, or a non-finite delta).
    pub sample: Option<PointerSample>,
}

/// Deterministic fake backend used by the golden case. A real LSSMJ backend
/// must produce the same `FrameOutput` for the same `SceneFrame`.
#[derive(Debug, Default)]
pub struct HashBackend {
    inputs: Vec<InputEvent>,
    pointer: Option<PointerSample>,
    submits: u64,
}

impl HashBackend {
    pub fn with_inputs(inputs: Vec<InputEvent>) -> Self {
        Self {
            inputs,
            pointer: None,
            submits: 0,
        }
    }

    pub fn with_pointer(mut self, pointer: PointerSample) -> Self {
        self.pointer = Some(pointer);
        self
    }

    /// Frames this backend was asked to draw. A loop that skips rendering must
    /// leave it unchanged.
    pub fn submits(&self) -> u64 {
        self.submits
    }
}

impl ViewBackend for HashBackend {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        frame.validate()?;
        self.submits += 1;
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        mix_u64(&mut hash, frame.frame_id);
        mix_u32(&mut hash, frame.snapshot.tick as u32);
        mix_u32(&mut hash, frame.snapshot.frame_id.get() as u32);
        mix_f32(&mut hash, frame.alpha);
        for channel in frame.clear_rgba {
            mix_f32(&mut hash, channel);
        }
        for instance in &frame.snapshot.instances {
            mix_u64(&mut hash, instance.id.get());
            mix_u64(&mut hash, instance.asset.get());
            for value in interpolate(instance, frame.alpha) {
                mix_f32(&mut hash, value);
            }
            if let Some(rotation) = interpolate_rotation(instance, frame.alpha) {
                for value in rotation {
                    mix_f32(&mut hash, value);
                }
            }
            mix_u32(&mut hash, instance.flags);
        }
        let hits = frame
            .ui
            .iter()
            .map(|item| HitEntry {
                id: item.id,
                rect: item.rect,
            })
            .collect();

        Ok(FrameOutput {
            frame_id: frame.frame_id,
            width: 640,
            height: 480,
            pixels_hash: hash,
            hits,
        })
    }

    fn drain_input(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.inputs)
    }

    fn latest_pointer(&self) -> Option<PointerSample> {
        self.pointer
    }
}

fn mix_u64(state: &mut u64, value: u64) {
    *state ^= value;
    *state = state.wrapping_mul(0x100_0000_01b3);
}

fn mix_u32(state: &mut u64, value: u32) {
    mix_u64(state, u64::from(value));
}

fn mix_f32(state: &mut u64, value: f32) {
    mix_u32(state, value.to_bits());
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_kernel::{FrameKind, FrameTransform, Vec3Mm};

    fn graph() -> (FrameGraph, FrameId, FrameId) {
        let mut graph = FrameGraph::new();
        let system = graph.add_root("system", FrameKind::StarSystem).unwrap();
        let planet = graph
            .add_child(
                system,
                "planet",
                FrameKind::Planet,
                FrameTransform::from_translation(Vec3Mm::new(100_000, 0, 0)),
            )
            .unwrap();
        (graph, system, planet)
    }

    fn approx(actual: [f32; 3], expected: [f32; 3]) {
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
        }
    }

    fn spec(planet: FrameId, prev: bool) -> InstanceSpec {
        InstanceSpec {
            id: 42,
            asset: 7,
            position: WorldPos::new(planet, Vec3Mm::new(1_000, 2_000, 3_000)),
            prev_position: prev.then(|| WorldPos::new(planet, Vec3Mm::new(-1_000, -2_000, -3_000))),
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: None,
            flags: 0b101,
        }
    }

    #[test]
    fn camera_relative_positions_use_kernel_composition() {
        let (graph, system, planet) = graph();
        let adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(9),
                WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
                CameraPose::default(),
                &[spec(planet, false)],
            )
            .unwrap();

        assert_eq!(snapshot.tick, 9);
        assert_eq!(snapshot.frame_id.get(), system.get());
        assert_eq!(snapshot.instances.len(), 1);
        approx(snapshot.instances[0].transform_m, [101.0, 2.0, 3.0]);
        assert_eq!(snapshot.instances[0].prev_transform_m, None);
    }

    #[test]
    fn exact_shape_slot_carries_dimensions_past_the_legacy_hint_ceiling() {
        let (graph, system, planet) = graph();
        let adapter = ViewAdapter::new(graph);
        let mut boxed = spec(planet, false);
        boxed.shape = Some(ShapeSpec::Box {
            half_mm: [20_000, 500, 500],
        });
        let mut capsule = spec(planet, false);
        capsule.id = 43;
        capsule.shape = Some(ShapeSpec::Capsule {
            radius_mm: 4_000,
            half_height_mm: 12_000,
        });

        let snapshot = adapter
            .build_snapshot(
                Tick(9),
                WorldPos::new(system, Vec3Mm::ZERO),
                CameraPose::default(),
                &[boxed, capsule],
            )
            .unwrap();

        assert_eq!(
            snapshot.instances[0].shape,
            Some(ShapeView::Box {
                half_m: [20.0, 0.5, 0.5]
            })
        );
        assert_eq!(
            snapshot.instances[1].shape,
            Some(ShapeView::Capsule {
                radius_m: 4.0,
                half_height_m: 12.0
            })
        );
    }

    #[test]
    fn invalid_shape_is_rejected_before_a_frame_is_built() {
        let (graph, system, planet) = graph();
        let adapter = ViewAdapter::new(graph);
        let mut bad = spec(planet, false);
        bad.shape = Some(ShapeSpec::Box {
            half_mm: [1_000, 0, 1_000],
        });
        let error = adapter
            .build_snapshot(
                Tick(9),
                WorldPos::new(system, Vec3Mm::ZERO),
                CameraPose::default(),
                &[bad],
            )
            .unwrap_err();
        assert!(matches!(error, AdapterError::InvalidShape(_)));
    }

    #[test]
    fn frame_id_increments_and_interpolates_at_half_alpha() {
        let (graph, system, planet) = graph();
        let mut adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(1),
                WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
                CameraPose::default(),
                &[spec(planet, true)],
            )
            .unwrap();

        let frame = adapter
            .build_frame(
                snapshot.clone(),
                0.5,
                [0.0, 0.0, 0.0, 1.0],
                vec![UiItem {
                    id: 7,
                    rect: [10.0, 20.0, 30.0, 40.0],
                }],
            )
            .unwrap();
        assert_eq!(frame.frame_id, 0);
        approx(
            interpolate(&frame.snapshot.instances[0], frame.alpha),
            [100.0, 0.0, 0.0],
        );

        let next = adapter
            .build_frame(snapshot, 0.5, [0.0, 0.0, 0.0, 1.0], vec![])
            .unwrap();
        assert_eq!(next.frame_id, 1);
    }

    #[test]
    fn golden_backend_is_deterministic_and_returns_hits() {
        let (graph, system, planet) = graph();
        let mut adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(3),
                WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
                CameraPose::default(),
                &[spec(planet, true)],
            )
            .unwrap();
        let frame = adapter
            .build_frame(
                snapshot,
                0.25,
                [0.1, 0.2, 0.3, 1.0],
                vec![UiItem {
                    id: 11,
                    rect: [1.0, 2.0, 3.0, 4.0],
                }],
            )
            .unwrap();

        let mut backend = HashBackend::default();
        let first = adapter.submit(&mut backend, &frame).unwrap();
        let second = adapter.submit(&mut backend, &frame).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.frame_id, 0);
        assert_eq!(first.width, 640);
        assert_eq!(first.hits.len(), 1);
        assert_eq!(first.hits[0].id, 11);
    }

    #[test]
    fn adapter_drains_routed_input_once() {
        let (graph, _, _) = graph();
        let adapter = ViewAdapter::new(graph);
        let mut backend = HashBackend::with_inputs(vec![InputEvent {
            frame_id: 5,
            kind: InputKind::Pointer,
            hit: Some(9),
            text: Some("down".to_owned()),
        }]);

        let first = adapter.drain_input(&mut backend);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].frame_id, 5);
        assert_eq!(first[0].hit, Some(9));
        assert!(adapter.drain_input(&mut backend).is_empty());
    }

    #[test]
    fn camera_pose_reaches_the_snapshot() {
        let (graph, system, planet) = graph();
        let adapter = ViewAdapter::new(graph);
        let pose = CameraPose::new(37.5, -12.0);
        let snapshot = adapter
            .build_snapshot(
                Tick(1),
                WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
                pose,
                &[spec(planet, false)],
            )
            .unwrap();

        assert_eq!(snapshot.camera.yaw_deg, 37.5);
        assert_eq!(snapshot.camera.pitch_deg, -12.0);
        assert_eq!(snapshot.camera.fov_y_deg, 60.0);
    }

    #[test]
    fn invalid_pose_is_rejected() {
        let (graph, system, _) = graph();
        let adapter = ViewAdapter::new(graph);
        let pose = CameraPose {
            fov_y_deg: 0.0,
            ..CameraPose::DEFAULT
        };
        let error = adapter
            .build_snapshot(Tick(1), WorldPos::new(system, Vec3Mm::ZERO), pose, &[])
            .unwrap_err();
        assert!(matches!(error, AdapterError::InvalidPose(_)));
    }

    #[test]
    fn late_latch_replaces_rotation_without_touching_instances() {
        let (graph, system, planet) = graph();
        let mut adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(1),
                WorldPos::new(system, Vec3Mm::ZERO),
                CameraPose::DEFAULT,
                &[spec(planet, true)],
            )
            .unwrap();
        let mut frame = adapter
            .build_frame(snapshot, 0.5, [0.0; 4], vec![])
            .unwrap();
        let before = frame.snapshot.instances[0];

        let changed =
            ViewAdapter::latch_camera_rotation(&mut frame, CameraPose::new(90.0, 5.0)).unwrap();

        assert!(changed);
        assert_eq!(frame.snapshot.camera.yaw_deg, 90.0);
        assert_eq!(frame.snapshot.camera.pitch_deg, 5.0);
        assert_eq!(frame.snapshot.instances[0], before);
        assert!(frame.validate().is_ok());

        let again =
            ViewAdapter::latch_camera_rotation(&mut frame, CameraPose::new(90.0, 5.0)).unwrap();
        assert!(!again);
    }

    #[test]
    fn late_latch_rejects_non_finite_rotation() {
        let (graph, system, planet) = graph();
        let mut adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(1),
                WorldPos::new(system, Vec3Mm::ZERO),
                CameraPose::DEFAULT,
                &[spec(planet, false)],
            )
            .unwrap();
        let mut frame = adapter
            .build_frame(snapshot, 0.0, [0.0; 4], vec![])
            .unwrap();

        let error = ViewAdapter::latch_camera_rotation(
            &mut frame,
            CameraPose {
                yaw_deg: f32::NAN,
                ..CameraPose::DEFAULT
            },
        )
        .unwrap_err();
        assert!(matches!(error, AdapterError::InvalidPose(_)));
        assert_eq!(frame.snapshot.camera.yaw_deg, 0.0);
    }

    #[test]
    fn camera_drive_applies_sensitivity_and_clamps_pitch() {
        let mut drive = CameraDrive::new(0.1, 80.0);
        assert!(drive.apply(PointerSample::new(1, 100.0, 0.0)));
        assert!((drive.yaw_deg() - 10.0).abs() < 1e-4);
        assert_eq!(drive.pitch_deg(), 0.0);

        // dy is screen-down positive, so looking up means a negative delta.
        assert!(drive.apply(PointerSample::new(2, 0.0, -2000.0)));
        assert_eq!(drive.pitch_deg(), 80.0);

        assert!(drive.apply(PointerSample::new(3, 0.0, 4000.0)));
        assert_eq!(drive.pitch_deg(), -80.0);
    }

    #[test]
    fn camera_drive_ignores_replayed_and_invalid_samples() {
        let mut drive = CameraDrive::new(0.1, 80.0);
        assert!(drive.apply(PointerSample::new(10, 10.0, 0.0)));
        assert!(!drive.apply(PointerSample::new(10, 10.0, 0.0)));
        assert!(!drive.apply(PointerSample::new(9, 10.0, 0.0)));
        assert!(!drive.apply(PointerSample::new(11, f32::NAN, 0.0)));
        assert!((drive.yaw_deg() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn camera_drive_smoothing_closes_half_the_gap_per_reference_frame() {
        let frame_ns = (1e9 / SMOOTHING_REFERENCE_HZ as f64) as u64;
        let mut drive = CameraDrive::new(1.0, 80.0).with_smoothing(0.5);
        assert!(drive.apply(PointerSample::new(1, 10.0, 0.0)));
        assert!(
            (drive.yaw_deg() - 5.0).abs() < 0.02,
            "first sample should land halfway, got {}",
            drive.yaw_deg()
        );
        assert!((drive.yaw_target_deg() - 10.0).abs() < 1e-4);

        assert!(drive.apply(PointerSample::new(1 + frame_ns, 0.0, 0.0)));
        assert!(
            (drive.yaw_deg() - 7.5).abs() < 0.05,
            "one frame later should be at 7.5, got {}",
            drive.yaw_deg()
        );

        // alpha = 1 is the identity: no lag, same as before smoothing existed.
        let mut plain = CameraDrive::new(1.0, 80.0).with_smoothing(1.0);
        assert!(plain.apply(PointerSample::new(1, 10.0, 0.0)));
        assert!((plain.yaw_deg() - 10.0).abs() < 1e-4);
    }

    #[test]
    fn smoothing_is_time_correct_at_any_sample_rate() {
        // The same 0.25 px/ms sweep, reported at 1 kHz and at 250 Hz, must reach
        // the same pose: alpha is per reference frame, the filter converts by dt.
        let mut fast = CameraDrive::new(1.0, 89.0).with_smoothing(0.5);
        let mut slow = CameraDrive::new(1.0, 89.0).with_smoothing(0.5);
        for i in 1..=200 {
            fast.apply(PointerSample::new(i * 1_000_000, 0.25, 0.0));
        }
        for i in 1..=50 {
            slow.apply(PointerSample::new(i * 4_000_000, 1.0, 0.0));
        }
        assert!(
            (fast.yaw_deg() - slow.yaw_deg()).abs() < 0.5,
            "{} vs {}",
            fast.yaw_deg(),
            slow.yaw_deg()
        );
        // 50 deg of target, one time constant (12.1 ms) of lag at 0.25 deg/ms.
        assert!((fast.yaw_target_deg() - 50.0).abs() < 1e-3);
        assert!((fast.yaw_target_deg() - fast.yaw_deg() - 3.0).abs() < 0.6);
    }

    #[test]
    fn camera_drive_smoothing_costs_the_documented_tracking_lag() {
        // §5.13: the runtime steps by dt, so it pays tau = 12.0 ms at a=0.5,
        // not the 8.3 ms of a filter that steps once per frame.
        let mut drive = CameraDrive::new(0.022, 89.0).with_smoothing(0.5);
        for i in 1..=500 {
            drive.apply(PointerSample::new(i * 1_000_000, 1.0, 0.0));
        }
        let lag_ms = (drive.yaw_target_deg() - drive.yaw_deg()) / 0.022;
        assert!((lag_ms - 12.0).abs() < 1.0, "runtime lag {lag_ms} ms");

        // And the runtime must agree with the continuous-time model that priced
        // it (the per-frame recursion is the cheaper abstract one).
        let model_ms =
            crate::camera_feel::tracking_lag_continuous_ms(crate::camera_feel::Filter::Ema {
                alpha: 0.5,
            });
        assert!(
            (lag_ms - model_ms).abs() < 1.0,
            "runtime {lag_ms} ms vs model {model_ms} ms"
        );
    }

    #[test]
    fn camera_drive_wraps_yaw() {
        let mut drive = CameraDrive::new(1.0, 80.0);
        assert!(drive.apply(PointerSample::new(1, 200.0, 0.0)));
        assert!((drive.yaw_deg() + 160.0).abs() < 1e-3);
        assert!(drive.apply(PointerSample::new(2, 200.0, 0.0)));
        assert!(drive.yaw_deg() < 180.0 && drive.yaw_deg() >= -180.0);
        assert!((drive.yaw_deg() - 40.0).abs() < 1e-3);
    }

    #[test]
    fn poll_camera_reads_the_backend_sample() {
        let (graph, _, _) = graph();
        let adapter = ViewAdapter::new(graph);
        let backend = HashBackend::default().with_pointer(PointerSample::new(7, 50.0, -25.0));
        let mut drive = CameraDrive::new(0.2, 80.0);

        let poll = adapter.poll_camera(&backend, &mut drive);
        assert!((poll.pose.yaw_deg - 10.0).abs() < 1e-4);
        assert!((poll.pose.pitch_deg - 5.0).abs() < 1e-4);
        // The consumed sample is handed back so the frame can mark its timestamp.
        assert_eq!(poll.sample.map(|s| s.sample_ns), Some(7));

        // Polling again before the device produces a new sample must not move it.
        let again = adapter.poll_camera(&backend, &mut drive);
        assert_eq!(poll.pose, again.pose);
        assert_eq!(again.sample, None);
    }

    #[test]
    fn invalid_alpha_is_rejected() {
        let (graph, system, planet) = graph();
        let mut adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(1),
                WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
                CameraPose::default(),
                &[spec(planet, false)],
            )
            .unwrap();

        for alpha in [1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let error = adapter
                .build_frame(snapshot.clone(), alpha, [0.0; 4], vec![])
                .unwrap_err();
            assert!(matches!(
                error,
                AdapterError::View(ViewError::InvalidAlpha(_))
            ));
        }
    }
}
