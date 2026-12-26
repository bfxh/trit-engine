//! `Runtime`: construction and builder-style configuration.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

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
            step_ns: None,
            max_steps: DEFAULT_MAX_STEPS,
            accumulator_ns: 0,
            dropped_steps: 0,
            next_frame: 0,
            next_tick: 0,
            last_frame_ns: None,
            last_pose: CameraPose::DEFAULT,
            pending_events: Vec::new(),
            dropped_events: 0,
            prev_camera: camera,
            position_interpolation: true,
            camera_extrapolation: false,
            render_enabled: true,
            rendered_frames: 0,
            skipped_frames: 0,
            state: StateMachine::new(),
            scenes: WorldSet::new(),
            pack: None,
            scene_ids: Vec::new(),
            next_scene_id: 1,
            views: Vec::new(),
            active_scene: 0,
            supplied: None,
            supplied_pointer: None,
            held: Vec::new(),
            camera_follow: None,
            timers: Timers::default(),
            notifications: VecDeque::new(),
            dropped_notifications: 0,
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
    ///
    /// In fixed-step mode this value is ignored: the loop interpolates instances
    /// with the accumulator fraction ([`Runtime::alpha`]), which is the only
    /// correct alpha for a fixed step.
    pub fn with_interpolation(mut self, alpha: f32) -> Self {
        self.interpolation_alpha = alpha;
        self
    }

    /// Build the snapshot from the interpolated camera position. On by default.
    ///
    /// The camera *position* moves with the tick, so above the step rate a raw
    /// camera jumps a whole step between frames while the instances around it are
    /// interpolated — the world lurches because the origin moves discretely.
    /// Lifting the camera onto the same alpha the instances use puts both on one
    /// timeline and costs nothing extra: no extra state, no extra latency beyond
    /// the one step the instances already pay.
    ///
    /// Camera *rotation* is not interpolated, by design: it comes from the raw
    /// pointer stream and is latched late (`docs/LATENCY.md` §5.4, §5.16). Turning
    /// this off reproduces the pre-M1.39 stepped camera, for measurement only.
    pub fn with_position_interpolation(mut self, enabled: bool) -> Self {
        self.position_interpolation = enabled;
        self
    }

    /// Put the rendered camera *ahead* of the last step instead of behind it.
    ///
    /// Interpolation is honest but late: `lerp(prev, cur, alpha)` shows the camera
    /// where it was one whole step ago, so a 60 Hz step under 120 Hz frames costs a
    /// fixed 16.7 ms of camera lag. Extrapolation spends the same `alpha` forward
    /// instead — `cur + alpha * (cur - prev)` — which is exact while the camera
    /// moves at a constant velocity and wrong the moment the velocity changes.
    ///
    /// Off by default, and it needs [`Runtime::with_position_interpolation`] on:
    /// without a previous step position there is nothing to extrapolate along.
    /// A frame change between the two steps falls back to `cur` — extrapolating
    /// across an origin rebase would invent a delta that never existed.
    ///
    /// The cost is one step of overshoot per direction change, in the direction the
    /// camera just left (`docs/LATENCY.md` §5.20 measures both sides).
    pub fn with_camera_extrapolation(mut self, enabled: bool) -> Self {
        self.camera_extrapolation = enabled;
        self
    }

    /// Run the simulation on a fixed step of `hz`.
    ///
    /// Frame time is accumulated and turned into whole steps, so the world ticks
    /// at the same rate whether the frame loop runs at 60, 120 or 144 Hz — this is
    /// the knob that makes `simulate` frame-rate independent. Without it the loop
    /// runs exactly one variable-length step per frame and the world speeds up
    /// and slows down with the frame rate.
    ///
    /// The remainder stays in the accumulator and shows up as
    /// [`Runtime::alpha`]; a long stall is capped at [`Runtime::with_max_steps`]
    /// steps per frame and the rest is dropped (counted by
    /// [`Runtime::dropped_steps`]).
    pub fn with_fixed_step_hz(mut self, hz: f64) -> Self {
        assert!(hz.is_finite() && hz > 0.0, "step rate must be positive");
        self.step_ns = Some((1e9 / hz).round().max(1.0) as u64);
        self
    }

    /// Fixed step in nanoseconds; see [`Runtime::with_fixed_step_hz`].
    pub fn with_fixed_step_ns(mut self, step_ns: u64) -> Self {
        assert!(step_ns > 0, "step must be positive");
        self.step_ns = Some(step_ns);
        self
    }

    /// Ceiling on steps per frame in fixed-step mode. Default
    /// [`DEFAULT_MAX_STEPS`].
    pub fn with_max_steps(mut self, max_steps: u32) -> Self {
        assert!(max_steps > 0, "at least one step per frame must be allowed");
        self.max_steps = max_steps;
        self
    }
}
