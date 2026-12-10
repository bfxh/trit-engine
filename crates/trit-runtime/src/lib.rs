//! One frame of the game loop, in the order the engine actually runs it.
//!
//! Everything needed to drive a frame already existed as pieces: [`ViewAdapter`]
//! builds a camera-relative snapshot and submits it, [`CameraDrive`] turns
//! pointer samples into rotation, [`FrameClock`] records the latency markers and
//! [`TraceRing`] keeps the report. What was missing was the loop that puts them
//! in the right order — this crate is that loop, and it is the only place that
//! decides *when* the camera is sampled.
//!
//! Frame order (the late-latch design from `docs/LATENCY.md` §5.4):
//!
//! ```text
//! begin frame                      Marker::Input seeded with frame start
//!   sim start
//!     game tick                    player movement / physics move the camera
//!     build snapshot               instances rendered against the camera position
//!   poll pointer (after the tick)  → Marker::Input = the sample's own timestamp
//!   submit start
//!     build frame, then latch the freshest pose into it
//!   submit end
//!   present start → backend submit → present end
//! ```
//!
//! Two properties matter and are tested:
//!
//! - The pose latched into the frame is the one sampled **after** the tick, so
//!   `input age` measures real sample staleness instead of "when the loop
//!   noticed". Re-stamping the sample with `Instant::now()` is the classic way to
//!   make that stage read zero forever.
//! - `Runtime::with_smoothing` changes the pose that is latched, not the number
//!   of frames in flight: the pipeline stages stay the same and the cost shows up
//!   as tracking lag (`docs/LATENCY.md` §5.12–§5.13), which is why the two
//!   numbers must be read together.

#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt;

use trit_kernel::prelude::*;
use trit_latency::{FrameClock, FrameTrace, LatencyReport, Marker, PresentPolicy, TraceRing};
use trit_view_adapter::{
    CameraDrive, CameraPose, FrameOutput, InstanceSpec, PointerSample, SceneFrame, ViewAdapter,
    ViewBackend,
};

/// How many frames the report keeps.
pub const DEFAULT_TRACE_RING: usize = 600;

/// How far a device timestamp may run ahead of the loop's own axis.
///
/// Devices stamp samples with their own clock. On Windows the two axes differ by
/// a few microseconds of quantization, enough to make `submit start` look earlier
/// than the sample it consumed and reject the frame. Skew inside this window is
/// clamped to "now"; anything larger is a real desync and still fails as
/// `SampleAfterSubmit`.
pub const MAX_SAMPLE_SKEW_NS: u64 = 100_000;

/// What one [`Runtime::run_frame`] produced.
#[derive(Clone, Debug)]
pub struct FrameOutcome {
    /// Backend output for the submitted frame.
    pub output: FrameOutput,
    /// Pose that was latched into the frame.
    pub pose: CameraPose,
    /// Sample this frame consumed, if the device produced a new one.
    pub sample: Option<PointerSample>,
    /// Validated trace for this frame.
    pub trace: FrameTrace,
}

/// Runtime failure: the adapter or the trace rejected the frame.
#[derive(Debug)]
pub enum RuntimeError {
    /// Snapshot, frame or submit failed.
    Adapter(trit_view_adapter::AdapterError),
    /// Marker order was invalid.
    Trace(trit_latency::TraceError),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Adapter(error) => write!(f, "adapter: {error}"),
            Self::Trace(error) => write!(f, "trace: {error}"),
        }
    }
}

impl Error for RuntimeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Adapter(error) => Some(error),
            Self::Trace(error) => Some(error),
        }
    }
}

impl From<trit_view_adapter::AdapterError> for RuntimeError {
    fn from(error: trit_view_adapter::AdapterError) -> Self {
        Self::Adapter(error)
    }
}

impl From<trit_latency::TraceError> for RuntimeError {
    fn from(error: trit_latency::TraceError) -> Self {
        Self::Trace(error)
    }
}

/// The frame loop: one tick in, one submitted frame out, one trace kept.
#[derive(Debug)]
pub struct Runtime {
    adapter: ViewAdapter,
    drive: CameraDrive,
    clock: FrameClock,
    ring: TraceRing,
    camera: WorldPos,
    policy: PresentPolicy,
    interpolation_alpha: f32,
    next_tick: u64,
    last_pose: CameraPose,
}

impl Runtime {
    /// Build a loop over `graph`, with the camera anchored at `camera`.
    ///
    /// `sensitivity_deg_per_px` and `max_pitch_deg` are the same knobs as
    /// [`CameraDrive::new`]; smoothing is opt-in through
    /// [`Runtime::with_smoothing`].
    pub fn new(
        graph: FrameGraph,
        camera: WorldPos,
        sensitivity_deg_per_px: f32,
        max_pitch_deg: f32,
    ) -> Self {
        Self {
            adapter: ViewAdapter::new(graph),
            drive: CameraDrive::new(sensitivity_deg_per_px, max_pitch_deg),
            clock: FrameClock::new(),
            ring: TraceRing::new(DEFAULT_TRACE_RING),
            camera,
            policy: PresentPolicy::LOW_LATENCY,
            interpolation_alpha: 1.0,
            next_tick: 0,
            last_pose: CameraPose::DEFAULT,
        }
    }

    /// Smooth the latched camera pose; see [`CameraDrive::with_smoothing`].
    pub fn with_smoothing(mut self, alpha: f32) -> Self {
        self.drive = self.drive.with_smoothing(alpha);
        self
    }

    /// Presentation policy this loop claims. It does not change the order of the
    /// loop; a frontend that queues more frames will show it in `Stage::Queue`.
    pub fn with_policy(mut self, policy: PresentPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Interpolation factor handed to `build_frame` (1.0 = no interpolation).
    pub fn with_interpolation(mut self, alpha: f32) -> Self {
        self.interpolation_alpha = alpha;
        self
    }

    /// Runs one frame.
    ///
    /// `instances` is the visible set for this tick, in world space; the adapter
    /// makes them camera-relative. The loop marks `sim start/end` around the
    /// snapshot build, samples the pointer *after* the tick, then builds and
    /// latches the frame before submitting it.
    pub fn run_frame<B: ViewBackend>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
    ) -> Result<FrameOutcome, RuntimeError> {
        self.run_frame_with(backend, instances, clear_rgba, |_| {})
    }

    /// One frame with the game's own tick run inside it.
    ///
    /// # Pointer contract
    ///
    /// `backend.latest_pointer()` must return the newest sample the loop has not
    /// consumed yet, and its `dx_px`/`dy_px` are applied in full. A device that
    /// reports faster than the frame rate (1 kHz mice on a 120 Hz loop) therefore
    /// has to coalesce: sum the deltas of every report since the last frame and
    /// keep the newest timestamp. Handing over only the last report's delta
    /// silently drops the rest of the motion. [`coalesce_pointer`] does the fold;
    /// the timestamp stays the newest because that is when the summed motion was
    /// complete.
    ///
    /// `simulate` is called between `sim start` and `sim end`, before the
    /// snapshot is built, and owns the camera position for the duration: moving
    /// the player, physics, scripted camera motion, animation-driven offsets all
    /// belong there. Doing that work *after* `run_frame` returns would put it
    /// outside the `sim` stage and, worse, after the snapshot was taken, so the
    /// frame would render last tick's camera.
    pub fn run_frame_with<B: ViewBackend, S: FnOnce(&mut WorldPos)>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        simulate: S,
    ) -> Result<FrameOutcome, RuntimeError> {
        let tick = self.next_tick;
        self.next_tick += 1;
        self.clock.frame(tick);

        self.clock.mark(Marker::SimStart);
        simulate(&mut self.camera);
        let snapshot =
            self.adapter
                .build_snapshot(Tick(tick), self.camera, self.last_pose, instances)?;
        self.clock.mark(Marker::SimEnd);

        // Late latch: the freshest sample is read after the tick and only then
        // latched into the frame. Mark the sample with its own timestamp.
        let poll = self.adapter.poll_camera(backend, &mut self.drive);
        if let Some(sample) = poll.sample {
            // The sample keeps its own timestamp, but a sub-100 us overshoot from
            // clock skew between the device axis and the loop axis is clamped to
            // "now" (see `MAX_SAMPLE_SKEW_NS`).
            let now = self.clock.host_ns_now();
            let stamp = if sample.sample_ns > now && sample.sample_ns - now <= MAX_SAMPLE_SKEW_NS {
                now
            } else {
                sample.sample_ns
            };
            self.clock.mark_sample(Marker::Input, stamp);
        }

        self.clock.mark(Marker::SubmitStart);
        let mut frame =
            self.adapter
                .build_frame(snapshot, self.interpolation_alpha, clear_rgba, Vec::new())?;
        paste_pose(&mut frame, poll.pose)?;
        self.clock.mark(Marker::SubmitEnd);

        self.clock.mark(Marker::PresentStart);
        let output = self.adapter.submit(backend, &frame)?;
        self.clock.mark(Marker::PresentEnd);

        let trace = self.clock.finish()?;
        self.ring.push(trace);
        self.last_pose = poll.pose;

        Ok(FrameOutcome {
            output,
            pose: poll.pose,
            sample: poll.sample,
            trace,
        })
    }

    /// Report over the frames kept in the ring.
    pub fn report(&self) -> LatencyReport {
        self.ring.report()
    }

    /// The ring itself, for callers that want to render CSV or their own table.
    pub fn traces(&self) -> &TraceRing {
        &self.ring
    }

    /// Camera position the last frame rendered from.
    pub fn camera(&self) -> WorldPos {
        self.camera
    }

    /// The camera drive, for debug overlays that want aim *and* shown pose.
    pub fn drive(&self) -> &CameraDrive {
        &self.drive
    }

    /// Host-axis "now" on the loop's clock.
    ///
    /// Devices that stamp their own samples should read this instead of calling
    /// `Instant::now()` themselves: it is the same axis the trace uses, so a
    /// sample stamped here shows its real age in `input age` / latch age.
    pub fn host_ns_now(&self) -> u64 {
        self.clock.host_ns_now()
    }

    /// Policy this loop runs under.
    pub fn policy(&self) -> PresentPolicy {
        self.policy
    }
}

/// Folds a fresh device report into the pending sample a frame will consume.
///
/// Deltas add up, the timestamp is the later one: the summed motion is only
/// complete at the newest report.
pub fn coalesce_pointer(pending: Option<PointerSample>, report: PointerSample) -> PointerSample {
    match pending {
        None => report,
        Some(pending) => PointerSample::new(
            pending.sample_ns.max(report.sample_ns),
            pending.dx_px + report.dx_px,
            pending.dy_px + report.dy_px,
        ),
    }
}

fn paste_pose(frame: &mut SceneFrame, pose: CameraPose) -> Result<(), RuntimeError> {
    ViewAdapter::latch_camera_rotation(frame, pose)?;
    Ok(())
}

#[cfg(test)]
impl Runtime {
    /// Host-axis "now" for tests that need a timestamp in the same clock domain.
    pub(crate) fn clock_host_ns_for_test(&self) -> u64 {
        self.clock.host_ns_now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_latency::{Stage, TraceError};
    use trit_view_adapter::{HashBackend, PointerSample};

    fn graph() -> FrameGraph {
        let mut frames = FrameGraph::new();
        let universe = frames
            .add_root("Universe", FrameKind::Universe)
            .expect("root");
        let sol = frames
            .add_child(
                universe,
                "Sol",
                FrameKind::StarSystem,
                FrameTransform::from_translation(Vec3Mm::ZERO),
            )
            .expect("sol");
        let terra = frames
            .add_child(
                sol,
                "Terra",
                FrameKind::Planet,
                FrameTransform::from_translation(Vec3Mm::new(149_597_870_700_000, 0, 0)),
            )
            .expect("terra");
        frames
            .add_child(
                terra,
                "Terra.Landing",
                FrameKind::LandingZone,
                FrameTransform::from_translation(Vec3Mm::new(0, 6_371_000_000, 0)),
            )
            .expect("landing");
        frames
    }

    fn camera_pos(frames: &FrameGraph) -> WorldPos {
        let landing = frames
            .iter()
            .find(|frame| frame.name() == "Terra.Landing")
            .expect("landing");
        WorldPos::new(landing.id(), Vec3Mm::new(10_000, 0, 0))
    }

    fn instances() -> Vec<InstanceSpec> {
        Vec::new()
    }

    #[test]
    fn a_few_microseconds_of_device_skew_does_not_reject_the_frame() {
        let frames = graph();
        let camera = camera_pos(&frames);
        let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
        let mut backend = HashBackend::default();

        // Device clock runs 30 us ahead of the loop axis.
        let stamp = runtime.host_ns_now() + 30_000;
        backend = backend.with_pointer(PointerSample::new(stamp, 1.0, 0.0));
        let outcome = runtime
            .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
            .expect("skew inside the tolerance is clamped, not rejected");
        outcome.trace.validate().expect("valid trace");
        assert!(outcome.trace.latch_age() < 1_000_000);

        // A real desync is still an error.
        let stamp = runtime.host_ns_now() + 10_000_000;
        backend = backend.with_pointer(PointerSample::new(stamp, 1.0, 0.0));
        let error = runtime
            .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
            .unwrap_err();
        assert!(matches!(
            error,
            RuntimeError::Trace(TraceError::SampleAfterSubmit { .. })
        ));
    }

    #[test]
    fn coalescing_keeps_every_delta_and_the_newest_timestamp() {
        let first = PointerSample::new(1_000, 1.5, -0.5);
        let folded = coalesce_pointer(None, first);
        assert_eq!(folded, first);

        let second = PointerSample::new(1_500, 2.0, 1.0);
        let folded = coalesce_pointer(Some(folded), second);
        assert_eq!(folded.sample_ns, 1_500);
        assert_eq!((folded.dx_px, folded.dy_px), (3.5, 0.5));

        // Out-of-order delivery still keeps the later timestamp, so `apply` does
        // not mistake the folded sample for a replay.
        let folded = coalesce_pointer(Some(folded), PointerSample::new(1_200, 1.0, 0.0));
        assert_eq!(folded.sample_ns, 1_500);
        assert_eq!((folded.dx_px, folded.dy_px), (4.5, 0.5));
    }

    #[test]
    fn the_game_tick_moves_the_camera_the_frame_renders_from() {
        let frames = graph();
        let camera = camera_pos(&frames);
        let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
        let mut backend = HashBackend::default();

        let outcome = runtime
            .run_frame_with(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0], |camera| {
                camera.local_mm = Vec3Mm::new(11_000, 0, 0);
            })
            .expect("frame");
        // The tick runs before the snapshot, so this frame already renders from
        // the moved camera rather than the previous frame's.
        assert_eq!(runtime.camera().local_mm, Vec3Mm::new(11_000, 0, 0));
        assert!(outcome.trace.stage(Stage::Sim) > 0);
    }

    #[test]
    fn a_frame_produces_a_valid_trace_and_advances_the_tick() {
        let frames = graph();
        let camera = camera_pos(&frames);
        let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
        let mut backend = HashBackend::default();

        let first = runtime
            .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
            .expect("frame");
        assert_eq!(first.trace.frame_id(), 0);
        assert_eq!(first.output.frame_id, 0);
        first.trace.validate().expect("valid trace");

        let second = runtime
            .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
            .expect("frame");
        assert_eq!(second.trace.frame_id(), 1);
        assert_eq!(runtime.traces().len(), 2);
    }

    #[test]
    fn the_loop_marks_input_with_the_sample_timestamp_not_the_poll_time() {
        let frames = graph();
        let camera = camera_pos(&frames);
        let mut runtime = Runtime::new(frames, camera, 0.022, 89.0);
        // A sample stamped 5 ms in the past must show up as input age, not zero.
        let now = runtime.clock_host_ns_for_test();
        let sample = PointerSample::new(now.saturating_sub(5_000_000), 10.0, 0.0);
        let mut backend = HashBackend::default().with_pointer(sample);

        let outcome = runtime
            .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
            .expect("frame");
        assert_eq!(outcome.sample.map(|s| s.sample_ns), Some(sample.sample_ns));
        assert_eq!(outcome.trace.at(Marker::Input), sample.sample_ns);
        // The pose latched is the one this sample produced.
        assert!((outcome.pose.yaw_deg - 10.0 * 0.022).abs() < 1e-4);
    }

    #[test]
    fn smoothing_changes_the_latched_pose_and_not_the_pipeline() {
        let frames = graph();
        let camera = camera_pos(&frames);
        let mut plain = Runtime::new(frames, camera, 0.022, 89.0);
        let frames = graph();
        let camera = camera_pos(&frames);
        let mut smoothed = Runtime::new(frames, camera, 0.022, 89.0).with_smoothing(0.5);

        let mut backend_a = HashBackend::default();
        let mut backend_b = HashBackend::default();
        for _ in 0..60 {
            // Same wall-clock stamp for both loops: the pipeline must not depend
            // on whether the filter is on. A tight loop can produce duplicate
            // stamps on a coarse clock; `apply` rejects those for both alike.
            let sample = PointerSample::new(plain.clock_host_ns_for_test(), 1.0, 0.0);
            backend_a = backend_a.with_pointer(sample);
            backend_b = backend_b.with_pointer(sample);
            plain
                .run_frame(&mut backend_a, &instances(), [0.0, 0.0, 0.0, 1.0])
                .expect("plain");
            smoothed
                .run_frame(&mut backend_b, &instances(), [0.0, 0.0, 0.0, 1.0])
                .expect("smoothed");
        }
        assert_eq!(plain.report().frames, smoothed.report().frames);
        // The queue stage is a property of the loop/policy, not of the filter.
        assert_eq!(plain.policy(), smoothed.policy());

        // One frame, one 10 px report: the first sample has no predecessor, so
        // the filter uses one reference frame of dt and `alpha = 0.5` means the
        // latched pose is exactly half the aim. Deterministic on any clock.
        let frames = graph();
        let camera = camera_pos(&frames);
        let mut fresh = Runtime::new(frames, camera, 0.022, 89.0).with_smoothing(0.5);
        let mut backend = HashBackend::default();
        backend = backend.with_pointer(PointerSample::new(fresh.host_ns_now(), 10.0, 0.0));
        let outcome = fresh
            .run_frame(&mut backend, &instances(), [0.0, 0.0, 0.0, 1.0])
            .expect("frame");
        assert!((fresh.drive().yaw_target_deg() - 0.22).abs() < 1e-4);
        assert!((outcome.pose.yaw_deg - 0.11).abs() < 1e-4);
    }
}
