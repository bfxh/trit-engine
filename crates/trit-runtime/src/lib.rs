//! **L3 · orchestration** — the frame loop and the game's states: input, fixed step, snapshot, present, trace. Owns no bodies and draws no pixels.
//!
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

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;

use trit_kernel::prelude::*;
use trit_latency::{FrameClock, FrameTrace, LatencyReport, Marker, PresentPolicy, TraceRing};
mod checkpoint;
mod pacing;
mod resources;
mod state;
mod timers;

pub use checkpoint::{CheckpointError, RuntimeCheckpoint};
pub use pacing::{PaceReport, Pacer, Pacing};
pub use resources::ResourceCache;
pub use state::{GameState, StateMachine, TransitionError};
use timers::Timers;
pub use timers::{TimerError, TimerId};
pub use trit_input::{InputFrame as FrameInput, InputSource as FrameInputSource};
pub use trit_world::{Body, LevelPack, PackError, PackMeta, SceneError, Shape, World, WorldSet};

use trit_input::{InputFrame, InputSource};
use trit_view_adapter::{
    shape_hint, CameraDrive, CameraPoll, CameraPose, FrameOutput, InputEvent, InstanceSpec,
    PointerSample, SceneFrame, ShapeSpec, ViewAdapter, ViewBackend,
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

/// Ceiling on discrete input held for a frame that runs no step.
///
/// Events drain once per frame but can only be applied by a step, so a run of
/// frames shorter than one step queues them. The cap keeps a stalled clock from
/// growing the queue without bound; past it the oldest events are dropped and
/// counted by [`Runtime::dropped_events`].
pub const MAX_PENDING_EVENTS: usize = 1024;

/// Default ceiling on simulation steps per frame in fixed-step mode.
///
/// Eight covers a 120 Hz step at 15 fps; beyond that the loop drops the backlog
/// instead of trying to catch up (a "spiral of death" guard).
pub const DEFAULT_MAX_STEPS: u32 = 8;

/// One simulation step handed to the game's tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step<'a> {
    /// Simulation tick this step runs. Monotonic, and independent of frames.
    pub tick: Tick,
    /// Length of this step. Constant in fixed-step mode, the frame delta in
    /// variable-step mode.
    pub dt_ns: u64,
    /// Discrete input drained at the start of this frame.
    ///
    /// Only the **first** step of a frame gets the events; later steps of the
    /// same frame get an empty slice, because a key press must be applied once,
    /// not once per step. Pointer deltas are not here — they are late-latched
    /// through [`ViewBackend::latest_pointer`] after the tick.
    pub events: &'a [InputEvent],
    /// Keys held when this frame's input was polled, sorted.
    ///
    /// Unlike `events`, this is state and is handed to **every** step of the
    /// frame: a player walking while W is down must keep walking on the second
    /// fixed step, not just the step that happened to receive a key event.
    pub held: &'a [u32],
}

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
    /// Simulation steps this frame ran: 1 in variable-step mode, 0..=`max_steps`
    /// in fixed-step mode.
    pub steps: u32,
    /// Leftover fraction of a step (`0.0..1.0`), the alpha a renderer wants for
    /// interpolating between the last two states. Zero in variable-step mode.
    pub alpha: f32,
    /// Camera position the snapshot was built from.
    ///
    /// In fixed-step mode this sits between the last two step positions, at the
    /// same `alpha` the instances are interpolated with — see
    /// [`Runtime::with_position_interpolation`].
    pub render_camera: WorldPos,
}

/// What one logic-only frame produced: no snapshot, no frame, no trace.
///
/// [`Runtime::frame_with`] returns `None` instead of this when rendering is off;
/// use it when writing a server or a dedicated test loop that never wants a
/// renderer at all.
#[derive(Clone, Copy, Debug)]
pub struct LogicOutcome {
    /// Frame id this tick consumed. Ids are not reused, so a gap in the trace
    /// ring means "frames were not drawn", not "frames did not happen".
    pub frame_id: u64,
    /// Tick the world is sitting on after this frame.
    pub tick: Tick,
    /// Simulation steps this frame ran.
    pub steps: u32,
    /// Leftover fraction of a step, the same alpha a renderer would get.
    pub alpha: f32,
    /// Pose latched from the pointer, as if it were going to be drawn.
    pub pose: CameraPose,
    /// Camera position a renderer would have used.
    pub render_camera: WorldPos,
}

/// What one tick produced, shared by the render and the logic-only path.
struct TickState {
    steps: u32,
    alpha: f32,
    render_camera: WorldPos,
    snapshot_tick: Tick,
}

/// Runtime failure: the adapter or the trace rejected the frame.
#[derive(Debug)]
pub enum RuntimeError {
    /// Snapshot, frame or submit failed.
    Adapter(trit_view_adapter::AdapterError),
    /// Marker order was invalid.
    Trace(trit_latency::TraceError),
    /// The loop was asked to run a frame while shut down. See [`GameState`].
    State(GameState),
    /// An owned-world frame was requested but the runtime has no [`World`].
    NoWorld,
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Adapter(error) => write!(f, "adapter: {error}"),
            Self::Trace(error) => write!(f, "trace: {error}"),
            Self::State(state) => write!(f, "frame refused: the loop is {}", state.name()),
            Self::NoWorld => write!(
                f,
                "no world: call Runtime::with_world or attach_scene first"
            ),
        }
    }
}

impl Error for RuntimeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Adapter(error) => Some(error),
            Self::Trace(error) => Some(error),
            Self::State(_) | Self::NoWorld => None,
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

/// A stable name for a scene the loop owns.
///
/// Indices shift when a scene is removed; handles do not. A handle is never
/// reused, so a stale handle simply stops resolving instead of pointing at
/// whatever slid into its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SceneId(u32);

impl SceneId {
    /// The raw number, for logs and tests.
    pub fn get(self) -> u32 {
        self.0
    }
}

/// Maximum lifecycle and timer notifications waiting for a consumer.
pub const MAX_RUNTIME_EVENTS: usize = 1024;

/// A lifecycle change or a timer firing, in occurrence order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeEvent {
    /// A legal state transition completed.
    StateChanged {
        /// Previous state.
        from: GameState,
        /// Current state.
        to: GameState,
    },
    /// A scene was adopted by the runtime.
    SceneAttached(SceneId),
    /// A scene was removed and its handle became invalid.
    SceneRemoved(SceneId),
    /// The scene selected for presentation changed.
    ActiveSceneChanged {
        /// Previously selected scene, if any.
        previous: Option<SceneId>,
        /// Currently selected scene, if any.
        current: Option<SceneId>,
    },
    /// A timer expired after a simulation step completed.
    TimerFired {
        /// Timer that fired.
        id: TimerId,
        /// Completed simulation tick, on the same axis as `Step::tick`.
        tick: Tick,
    },
}

/// A camera position that follows one body after every tick.
///
/// This is deliberately generic: the loop knows a scene, a body and an eye
/// height, not "the player". A game builds it from its own controller; a
/// cutscene can drive the same body with a different eye height, and a death
/// camera can clear it with [`Runtime::set_camera_follow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraFollow {
    /// Scene the body lives in.
    pub scene: SceneId,
    /// Zone inside that scene.
    pub zone: u64,
    /// World-wide body id.
    pub body: u64,
    /// Eye height above the body's feet, millimetres.
    pub eye_mm: i64,
}

/// What the render path remembers per scene: where its camera was.
///
/// Orientation is input state (one player, one look direction); position is
/// scene state because scenes may live in different frames or origins.
#[derive(Clone, Copy, Debug)]
struct SceneView {
    camera: WorldPos,
    prev_camera: WorldPos,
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
    /// Fixed step length, or `None` for one variable step per frame.
    step_ns: Option<u64>,
    max_steps: u32,
    accumulator_ns: u64,
    dropped_steps: u64,
    next_frame: u64,
    next_tick: u64,
    last_frame_ns: Option<u64>,
    last_pose: CameraPose,
    /// Input drained on a frame that ran no step, waiting for the next one.
    pending_events: Vec<InputEvent>,
    dropped_events: u64,
    /// Camera position before the step the world is currently sitting on; the
    /// other end of the render interpolation.
    prev_camera: WorldPos,
    position_interpolation: bool,
    camera_extrapolation: bool,
    /// Whether [`Runtime::frame_with`] renders. [`Runtime::run_frame_with`] is the
    /// render path and ignores this on purpose.
    render_enabled: bool,
    rendered_frames: u64,
    skipped_frames: u64,
    /// What the game is doing. Defaults to [`GameState::Running`] so a bare loop
    /// behaves exactly as it did before this existed.
    state: StateMachine,
    /// The scenes the loop owns. Every scene is ticked once per fixed step; the
    /// frame's instances are built from the active one.
    scenes: WorldSet,
    /// Package metadata the scene set came from, if it came from a level pack.
    /// Scenes are owned here, not by the pack, so saving a running loop back to
    /// a package needs this header next to them.
    pack: Option<PackMeta>,
    /// Stable handles, parallel to the scenes' load order.
    scene_ids: Vec<SceneId>,
    /// Next handle to hand out. Never reused.
    next_scene_id: u32,
    /// Camera position per scene, parallel to `scene_ids`.
    views: Vec<SceneView>,
    /// Index into `scenes` that the render path draws. Logic ticks every scene.
    active_scene: usize,
    /// Input pushed by the caller for the next frame (see [`Runtime::frame_with_input`]).
    supplied: Option<InputFrame>,
    /// Pointer sample of that frame, held until the late latch after the tick.
    supplied_pointer: Option<PointerSample>,
    /// Keys held by the most recent supplied frame, handed to every step.
    held: Vec<u32>,
    /// Optional built-in camera follow, applied after the tick.
    camera_follow: Option<CameraFollow>,
    timers: Timers,
    notifications: VecDeque<RuntimeEvent>,
    dropped_notifications: u64,
}

/// Entity id for a static box in the view.
///
/// Bodies use their world-wide ids directly. Static ids are per zone, so the
/// high bit marks a static and the next 32 bits carry the zone; the low 32 bits
/// carry the static id. Zone and static ids beyond 32 bits are truncated, which
/// is far outside the engine's current id ranges.
pub const fn static_instance_id(zone: u64, id: u64) -> u64 {
    (1u64 << 63) | ((zone & 0xffff_ffff) << 32) | (id & 0xffff_ffff)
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
        self.run_frame_with(backend, instances, clear_rgba, |_, _| {})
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
    pub fn run_frame_with<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        simulate: S,
    ) -> Result<FrameOutcome, RuntimeError> {
        let dt_ns = self.take_frame_dt();
        self.run_frame_with_dt(backend, instances, clear_rgba, dt_ns, simulate)
    }

    /// One frame with an explicit frame delta.
    ///
    /// Use this when the game already owns its time source (a replay, a
    /// deterministic test, a server tick); `run_frame_with` measures the delta on
    /// the loop's own clock instead. The delta only decides how many fixed steps
    /// this frame owes; it never changes the step length.
    pub fn run_frame_with_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        dt_ns: u64,
        mut simulate: S,
    ) -> Result<FrameOutcome, RuntimeError> {
        if !self.state.state().ticks() {
            return Err(RuntimeError::State(self.state.state()));
        }
        let frame_id = self.next_frame;
        self.next_frame += 1;
        self.clock.frame(frame_id);

        self.clock.mark(Marker::SimStart);
        let tick = self.advance_world(backend, dt_ns, &mut simulate);
        let snapshot = self.adapter.build_snapshot(
            tick.snapshot_tick,
            tick.render_camera,
            self.last_pose,
            instances,
        )?;
        self.clock.mark(Marker::SimEnd);

        // Late latch: the freshest sample is read after the tick and only then
        // latched into the frame. Mark the sample with its own timestamp.
        let poll = self.poll_pointer(backend);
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
        // In fixed-step mode the accumulator fraction is the interpolation alpha;
        // anything else would render a state the world never had.
        let interpolation = if self.step_ns.is_some() {
            tick.alpha
        } else {
            self.interpolation_alpha
        };
        let mut frame =
            self.adapter
                .build_frame(snapshot, interpolation, clear_rgba, Vec::new())?;
        paste_pose(&mut frame, poll.pose)?;
        self.clock.mark(Marker::SubmitEnd);

        self.clock.mark(Marker::PresentStart);
        let output = self.adapter.submit(backend, &frame)?;
        self.clock.mark(Marker::PresentEnd);

        let trace = self.clock.finish()?;
        self.ring.push(trace);
        self.last_pose = poll.pose;
        self.rendered_frames = self.rendered_frames.saturating_add(1);

        Ok(FrameOutcome {
            output,
            pose: poll.pose,
            sample: poll.sample,
            trace,
            steps: tick.steps,
            alpha: tick.alpha,
            render_camera: tick.render_camera,
        })
    }

    /// One frame of logic only: same ticks, same input, same camera — no
    /// snapshot, no frame, no trace, and the backend is never asked to draw.
    ///
    /// This is what [`Runtime::frame_with`] runs when rendering is off. Written
    /// out separately for a server or a test loop that has no renderer at all:
    /// `instances` and `clear_rgba` are not even arguments here.
    pub fn advance_with<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        simulate: S,
    ) -> LogicOutcome {
        let dt_ns = self.take_frame_dt();
        self.advance_with_dt(backend, dt_ns, simulate)
    }

    /// [`Runtime::advance_with`] with an explicit frame delta, for replays and
    /// deterministic tests.
    pub fn advance_with_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        dt_ns: u64,
        mut simulate: S,
    ) -> LogicOutcome {
        let frame_id = self.next_frame;
        self.next_frame += 1;
        let tick = self.advance_world(backend, dt_ns, &mut simulate);
        // Still late-latch: with rendering off the camera must keep following the
        // mouse, or the first frame after re-enabling would jump by every pixel
        // the player moved in between.
        let poll = self.poll_pointer(backend);
        self.last_pose = poll.pose;
        self.skipped_frames = self.skipped_frames.saturating_add(1);

        LogicOutcome {
            frame_id,
            tick: tick.snapshot_tick,
            steps: tick.steps,
            alpha: tick.alpha,
            pose: poll.pose,
            render_camera: tick.render_camera,
        }
    }

    /// The frame entry a game loop should call: renders when rendering is on and
    /// runs logic only when it is off, without changing anything else about the
    /// frame (same tick rate, same input, same pacing).
    ///
    /// `None` means the frame was not drawn; `Some` is the frame as usual.
    pub fn frame_with<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        match self.idle_frame() {
            Ok(true) => return Ok(None),
            Ok(false) => {}
            Err(state) => return Err(RuntimeError::State(state)),
        }
        if self.render_enabled {
            Ok(Some(self.run_frame_with(
                backend, instances, clear_rgba, simulate,
            )?))
        } else {
            self.advance_with(backend, simulate);
            Ok(None)
        }
    }

    /// [`Runtime::frame_with`] with an explicit frame delta.
    pub fn frame_with_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        dt_ns: u64,
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        match self.idle_frame() {
            Ok(true) => return Ok(None),
            Ok(false) => {}
            Err(state) => return Err(RuntimeError::State(state)),
        }
        if self.render_enabled {
            Ok(Some(self.run_frame_with_dt(
                backend, instances, clear_rgba, dt_ns, simulate,
            )?))
        } else {
            self.advance_with_dt(backend, dt_ns, simulate);
            Ok(None)
        }
    }

    /// Refuse to run a frame if the loop is over, or note a frame that legally
    /// does nothing.
    ///
    /// `Ok(true)` means "this frame was consumed without ticking" (boot, paused);
    /// `Ok(false)` means the frame may run; `Err` means the loop is shut down.
    fn idle_frame(&mut self) -> Result<bool, GameState> {
        let state = self.state.state();
        if state.is_terminal() {
            return Err(state);
        }
        if state.ticks() {
            return Ok(false);
        }
        // No tick, no present, no trace — but the frame id still moves, so ids
        // stay unique across a pause and a trace gap always means "not drawn".
        self.next_frame += 1;
        self.skipped_frames = self.skipped_frames.saturating_add(1);
        Ok(true)
    }

    /// Turn rendering on or off for [`Runtime::frame_with`]. Returns whether the
    /// state changed, so a key toggle can decide to log only on a press.
    ///
    /// Cheap enough to call every frame: it flips one bool and nothing waits for
    /// the frame in flight. Ticks, input, pacing and the pointer latch keep
    /// running; only the snapshot/frame/submit path is skipped, so `report()` and
    /// `traces()` see no frame at all for the skipped ones.
    pub fn set_render_enabled(&mut self, enabled: bool) -> bool {
        let changed = self.render_enabled != enabled;
        self.render_enabled = enabled;
        changed
    }

    /// Whether [`Runtime::frame_with`] is currently drawing.
    pub fn render_enabled(&self) -> bool {
        self.render_enabled
    }

    /// Start with rendering off, for headless or benchmark runs.
    pub fn with_rendering(mut self, enabled: bool) -> Self {
        self.render_enabled = enabled;
        self
    }

    /// Give the loop a single world to own (scene 0).
    ///
    /// With a world the loop ticks it once per fixed step and builds the frame's
    /// instances from its bodies, so the caller no longer passes a body list. The
    /// instance pair handed to the renderer is `(prev_center, center)` from before
    /// this frame's steps: one frame of latency, which is exactly the pair the
    /// interpolating renderer wants.
    pub fn with_world(self, world: World) -> Self {
        let mut scenes = WorldSet::new();
        scenes.add(world);
        self.with_scenes(scenes)
    }

    /// Follow a body with the camera after every owned-world tick.
    ///
    /// The loop looks the body up in the scene, keeps the frame of the current
    /// camera, and puts the eye at `body.center + eye_mm - body.half_y`. If the
    /// scene or body disappears the camera simply stays where it was; the next
    /// `after_tick` callback can still override it.
    pub fn with_camera_follow(mut self, follow: CameraFollow) -> Self {
        self.camera_follow = Some(follow);
        self
    }

    /// Replace or clear the built-in camera follow.
    pub fn set_camera_follow(&mut self, follow: Option<CameraFollow>) {
        self.camera_follow = follow;
    }

    /// The built-in follow, if one is set.
    pub fn camera_follow(&self) -> Option<CameraFollow> {
        self.camera_follow
    }

    /// Give the loop the scenes of a level package, ticked together.
    ///
    /// The package's asset table and name are kept even though the worlds move
    /// into the loop, so [`Runtime::save_level_pack`] can write the scene set
    /// back as a package instead of a lone scene file.
    pub fn with_level_pack(self, pack: LevelPack) -> Self {
        let meta = pack.meta();
        let mut runtime = self.with_scenes(pack.into_worlds());
        runtime.pack = Some(meta);
        runtime
    }

    /// Give the loop several scenes, ticked together.
    ///
    /// Every scene is ticked once per fixed step, in load order, before the frame
    /// is built; only the active scene is drawn. That is the "logic runs, rendering
    /// can be switched off" split at scene level: `advance_owned_dt` ticks all of
    /// them and submits nothing.
    pub fn with_scenes(mut self, scenes: WorldSet) -> Self {
        let previous = self.active_scene();
        for id in self.scene_ids.clone() {
            self.notify(RuntimeEvent::SceneRemoved(id));
        }
        self.camera_follow = None;
        self.scenes = scenes;
        self.pack = None;
        self.active_scene = 0;
        self.scene_ids = (0..self.scenes.len())
            .map(|_| self.fresh_scene_id())
            .collect();
        self.views = (0..self.scenes.len())
            .map(|_| SceneView {
                camera: self.camera,
                prev_camera: self.prev_camera,
            })
            .collect();
        for id in self.scene_ids.clone() {
            self.notify(RuntimeEvent::SceneAttached(id));
        }
        let current = self.active_scene();
        if previous != current {
            self.notify(RuntimeEvent::ActiveSceneChanged { previous, current });
        }
        self
    }

    fn fresh_scene_id(&mut self) -> SceneId {
        let id = SceneId(self.next_scene_id);
        self.next_scene_id = self
            .next_scene_id
            .checked_add(1)
            .expect("scene id overflow");
        id
    }

    fn scene_index(&self, id: SceneId) -> Option<usize> {
        self.scene_ids.iter().position(|candidate| *candidate == id)
    }

    fn save_view(&mut self) {
        if let Some(view) = self.views.get_mut(self.active_scene) {
            view.camera = self.camera;
            view.prev_camera = self.prev_camera;
        }
    }

    fn load_view(&mut self, index: usize) {
        if let Some(view) = self.views.get(index).copied() {
            self.camera = view.camera;
            self.prev_camera = view.prev_camera;
        }
    }

    /// Adopt one more scene, returning its stable handle. It is not made active.
    pub fn attach_scene(&mut self, world: World) -> SceneId {
        let previous = self.active_scene();
        let index = self.scenes.add(world);
        let id = self.fresh_scene_id();
        self.scene_ids.push(id);
        self.views.push(SceneView {
            camera: self.camera,
            prev_camera: self.prev_camera,
        });
        if index == 0 {
            self.active_scene = 0;
        }
        self.notify(RuntimeEvent::SceneAttached(id));
        let current = self.active_scene();
        if previous != current {
            self.notify(RuntimeEvent::ActiveSceneChanged { previous, current });
        }
        id
    }

    /// Load one scene file and attach it, returning its stable handle.
    ///
    /// The file is the world layer's text format; the loop keeps ownership and
    /// hands back a [`SceneId`] exactly like [`Runtime::attach_scene`]. A parse
    /// error leaves the loop unchanged.
    pub fn attach_scene_file(
        &mut self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<SceneId, SceneError> {
        let world = World::load_scene(path)?;
        Ok(self.attach_scene(world))
    }

    /// The package metadata the loop's scenes came from, if any.
    pub fn pack_meta(&self) -> Option<&PackMeta> {
        self.pack.as_ref()
    }

    /// Write the loop's current scene set back out as a level package.
    ///
    /// The asset table and name come from the package the loop was built with;
    /// a loop built from bare worlds saves under the name `runtime` with no
    /// assets. Scene paths keep the original package's names while the scene
    /// count still matches, otherwise they fall back to
    /// `scenes/scene-NNN.trit`. The write is staged and renamed by
    /// [`LevelPack::save_set`], so a failure leaves `dir` untouched.
    pub fn save_level_pack(&self, dir: impl AsRef<std::path::Path>) -> Result<(), PackError> {
        let meta = self
            .pack
            .clone()
            .unwrap_or_else(|| PackMeta::new("runtime"));
        LevelPack::save_set(&meta, &self.scenes, dir)
    }

    /// Write the loop's current scene set to one text file.
    pub fn save_scenes_file(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        self.scenes.save_scenes(path)
    }

    /// Take a scene out by handle, returning its world.
    ///
    /// Handles of the remaining scenes stay valid — only indices shift. If the
    /// removed scene was the active one, the next scene at that slot (or the new
    /// last one) becomes active and its camera position is restored; removing the
    /// last scene leaves the loop with no world ([`RuntimeError::NoWorld`]).
    pub fn remove_scene(&mut self, id: SceneId) -> Option<World> {
        let index = self.scene_index(id)?;
        let previous = self.active_scene();
        let world = self.scenes.remove(index)?;
        self.scene_ids.remove(index);
        self.views.remove(index);
        if self.scenes.is_empty() {
            self.active_scene = 0;
        } else if index < self.active_scene {
            self.active_scene -= 1;
        } else if index == self.active_scene {
            self.active_scene = index.min(self.scenes.len() - 1);
            self.load_view(self.active_scene);
        }
        if self.camera_follow.is_some_and(|follow| follow.scene == id) {
            self.camera_follow = None;
        }
        self.notify(RuntimeEvent::SceneRemoved(id));
        let current = self.active_scene();
        if previous != current {
            self.notify(RuntimeEvent::ActiveSceneChanged { previous, current });
        }
        Some(world)
    }

    /// The scene set the loop owns.
    pub fn scenes(&self) -> &WorldSet {
        &self.scenes
    }

    /// The scene set, mutably. Changing the set directly bypasses handle
    /// bookkeeping; prefer [`Runtime::attach_scene`] / [`Runtime::remove_scene`].
    pub fn scenes_mut(&mut self) -> &mut WorldSet {
        &mut self.scenes
    }

    /// Stable handles, in load order.
    pub fn scene_ids(&self) -> &[SceneId] {
        &self.scene_ids
    }

    /// One scene by handle.
    pub fn scene(&self, id: SceneId) -> Option<&World> {
        self.scene_index(id)
            .and_then(|index| self.scenes.get(index))
    }

    /// One scene by handle, mutably (spawning, statics, velocities).
    pub fn scene_mut(&mut self, id: SceneId) -> Option<&mut World> {
        let index = self.scene_index(id)?;
        self.scenes.get_mut(index)
    }

    /// One scene by load-order index, for iteration.
    pub fn scene_at(&self, index: usize) -> Option<&World> {
        self.scenes.get(index)
    }

    /// Scenes the loop owns.
    pub fn scene_count(&self) -> usize {
        self.scenes.len()
    }

    /// Handle of the scene the render path draws.
    pub fn active_scene(&self) -> Option<SceneId> {
        self.scene_ids.get(self.active_scene).copied()
    }

    /// Choose the scene the render path draws by handle.
    ///
    /// Each scene remembers its camera position, so switching saves the current
    /// one and restores the target's. `false` means the handle is unknown (never
    /// attached, or its scene was removed); the previous choice stays.
    pub fn set_active_scene(&mut self, id: SceneId) -> bool {
        let Some(index) = self.scene_index(id) else {
            return false;
        };
        if index == self.active_scene {
            return true;
        }
        let previous = self.active_scene();
        self.save_view();
        self.active_scene = index;
        self.load_view(index);
        self.notify(RuntimeEvent::ActiveSceneChanged {
            previous,
            current: Some(id),
        });
        true
    }

    /// The active scene, if there is one.
    ///
    /// Kept as the single-world name: a loop built with [`Runtime::with_world`] has
    /// exactly one scene, so this is that world.
    pub fn world(&self) -> Option<&World> {
        self.scenes.get(self.active_scene)
    }

    /// The active scene, mutably.
    pub fn world_mut(&mut self) -> Option<&mut World> {
        let index = self.active_scene;
        self.scenes.get_mut(index)
    }

    /// One frame driven by the owned world: tick it, draw its bodies.
    ///
    /// `asset` is the asset id every body is drawn with; a real engine would map
    /// body kinds to assets, which is a game-side table, not a loop concern.
    pub fn frame_owned<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        clear_rgba: [f32; 4],
        asset: u64,
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        let dt_ns = self.take_frame_dt();
        self.frame_owned_dt(backend, clear_rgba, asset, dt_ns, simulate)
    }

    /// [`Runtime::frame_owned`] with an explicit frame delta.
    pub fn frame_owned_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        clear_rgba: [f32; 4],
        asset: u64,
        dt_ns: u64,
        mut simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        self.frame_owned_dt_with(
            backend,
            clear_rgba,
            asset,
            dt_ns,
            |_, _| {},
            move |camera, _, step| simulate(camera, step),
        )
    }

    /// One owned-world frame with a hook on each side of the world tick.
    ///
    /// `before_tick` runs before every fixed step with the scene set still at
    /// the previous tick's positions. That is where gameplay writes velocity
    /// (player input, AI, moving platforms driven by a script); the world tick
    /// then integrates it with collision response. `after_tick` runs after the
    /// tick and can read the moved bodies — a camera follow belongs there.
    ///
    /// [`Runtime::frame_owned_dt`] is this method with an empty `before_tick`
    /// and its `simulate` callback in `after_tick`, so existing callers keep the
    /// exact old order.
    pub fn frame_owned_dt_with<B, Before, After>(
        &mut self,
        backend: &mut B,
        clear_rgba: [f32; 4],
        asset: u64,
        dt_ns: u64,
        mut before_tick: Before,
        mut after_tick: After,
    ) -> Result<Option<FrameOutcome>, RuntimeError>
    where
        B: ViewBackend,
        Before: FnMut(&mut WorldSet, Step<'_>),
        After: FnMut(&mut WorldPos, &WorldSet, Step<'_>),
    {
        if self.scenes.is_empty() {
            return Err(RuntimeError::NoWorld);
        }
        let instances = self.owned_instances(asset);
        let follow = self
            .camera_follow
            .and_then(|follow| self.scene_index(follow.scene).map(|index| (index, follow)));
        let mut scenes = std::mem::take(&mut self.scenes);
        let result = self.frame_with_dt(backend, &instances, clear_rgba, dt_ns, |camera, step| {
            before_tick(&mut scenes, step);
            scenes.tick(step.dt_ns);
            apply_camera_follow(camera, &scenes, follow);
            after_tick(camera, &scenes, step);
        });
        self.scenes = scenes;
        result
    }

    /// Owned-world frame whose input comes from `input` instead of the backend.
    ///
    /// This is the held-key counterpart of [`Runtime::frame_owned_dt_with`]:
    /// [`Step::held`] carries the supplied set to every fixed step.
    #[allow(clippy::too_many_arguments)]
    pub fn frame_owned_with_input_dt<B, Before, After>(
        &mut self,
        backend: &mut B,
        input: InputFrame,
        clear_rgba: [f32; 4],
        asset: u64,
        dt_ns: u64,
        before_tick: Before,
        after_tick: After,
    ) -> Result<Option<FrameOutcome>, RuntimeError>
    where
        B: ViewBackend,
        Before: FnMut(&mut WorldSet, Step<'_>),
        After: FnMut(&mut WorldPos, &WorldSet, Step<'_>),
    {
        self.supply(input);
        self.frame_owned_dt_with(backend, clear_rgba, asset, dt_ns, before_tick, after_tick)
    }

    /// Logic-only frame over the owned world (no submission).
    pub fn advance_owned_dt<B: ViewBackend>(
        &mut self,
        backend: &mut B,
        dt_ns: u64,
    ) -> Result<LogicOutcome, RuntimeError> {
        if self.scenes.is_empty() {
            return Err(RuntimeError::NoWorld);
        }
        let follow = self
            .camera_follow
            .and_then(|follow| self.scene_index(follow.scene).map(|index| (index, follow)));
        let mut scenes = std::mem::take(&mut self.scenes);
        let outcome = self.advance_with_dt(backend, dt_ns, |camera, step| {
            scenes.tick(step.dt_ns);
            apply_camera_follow(camera, &scenes, follow);
        });
        self.scenes = scenes;
        Ok(outcome)
    }

    /// One instance per body, then one per static box, in zone order.
    ///
    /// A body or static with a package asset id draws with it; 0 falls back to
    /// the frame's default. Static entity ids are namespaced by
    /// [`static_instance_id`], so a static box cannot alias a body or a static in
    /// another zone. Only moving platforms carry a previous pose; a sphere also
    /// carries its orientation and the previous orientation for interpolation.
    fn owned_instances(&self, asset: u64) -> Vec<InstanceSpec> {
        let Some(world) = self
            .scenes
            .get(self.active_scene)
            .or_else(|| self.scenes.get(0))
        else {
            return Vec::new();
        };
        let frame = self.camera.frame;
        let static_count: usize = world.zones().iter().map(|zone| zone.statics().len()).sum();
        let mut instances = Vec::with_capacity(world.body_count() + static_count);
        for body in world.bodies() {
            let at = Vec3Mm::new(body.center_mm[0], body.center_mm[1], body.center_mm[2]);
            let was = Vec3Mm::new(
                body.prev_center_mm[0],
                body.prev_center_mm[1],
                body.prev_center_mm[2],
            );
            let flags = match body.shape {
                Shape::Box => shape_hint::with_box(0, body.half_mm),
                Shape::Capsule(capsule) => shape_hint::with_capsule(
                    0,
                    u32::try_from(capsule.radius_mm).unwrap_or(u32::MAX),
                    u32::try_from(capsule.half_height_mm).unwrap_or(u32::MAX),
                ),
            };
            let shape = match body.shape {
                Shape::Box => ShapeSpec::Box {
                    half_mm: body.half_mm,
                },
                Shape::Capsule(capsule) => ShapeSpec::Capsule {
                    radius_mm: capsule.radius_mm,
                    half_height_mm: capsule.half_height_mm,
                },
            };
            let rotation = body
                .is_sphere()
                .then_some((body.orientation_q30, body.prev_orientation_q30));
            instances.push(InstanceSpec {
                id: body.id,
                // A body's package asset wins; 0 means the frame default.
                asset: if body.asset == 0 { asset } else { body.asset },
                position: WorldPos::new(frame, at),
                prev_position: Some(WorldPos::new(frame, was)),
                rotation_q30: rotation.map(|rotation| rotation.0),
                prev_rotation_q30: rotation.map(|rotation| rotation.1),
                shape: Some(shape),
                flags,
            });
        }
        for zone in world.zones() {
            for wall in zone.statics() {
                let aabb = wall.aabb();
                let centre = aabb.center();
                let half = [aabb.half(0), aabb.half(1), aabb.half(2)];
                let shape = match wall.shape() {
                    Shape::Box => ShapeSpec::Box { half_mm: half },
                    Shape::Capsule(capsule) => ShapeSpec::Capsule {
                        radius_mm: capsule.radius_mm,
                        half_height_mm: capsule.half_height_mm,
                    },
                };
                let flags = match wall.shape() {
                    Shape::Box => shape_hint::with_box(0, half),
                    Shape::Capsule(capsule) => shape_hint::with_capsule(
                        0,
                        u32::try_from(capsule.radius_mm).unwrap_or(u32::MAX),
                        u32::try_from(capsule.half_height_mm).unwrap_or(u32::MAX),
                    ),
                };
                let previous = world.static_prev_aabb(wall.id());
                let static_asset = world.static_asset(wall.id()).unwrap_or(0);
                instances.push(InstanceSpec {
                    id: static_instance_id(zone.id(), wall.id()),
                    // A static's package asset wins; 0 means the frame default.
                    asset: if static_asset == 0 {
                        asset
                    } else {
                        static_asset
                    },
                    position: WorldPos::new(frame, Vec3Mm::new(centre[0], centre[1], centre[2])),
                    // Moving platforms keep the previous tick's box, so a frame
                    // between ticks can interpolate them like a body. A hand
                    // move has no entry and stays a cut.
                    prev_position: previous.map(|previous| {
                        let centre = previous.center();
                        WorldPos::new(frame, Vec3Mm::new(centre[0], centre[1], centre[2]))
                    }),
                    rotation_q30: None,
                    prev_rotation_q30: None,
                    shape: Some(shape),
                    flags,
                });
            }
        }
        instances
    }

    /// One frame whose input comes from `input` instead of the backend.
    ///
    /// This is the other half of the presentation boundary: a replay, a network
    /// feed or a test can drive the loop without pretending to be a renderer.
    /// The backend is still used for submission, but its `drain_input` and
    /// `latest_pointer` are not consulted for this frame.
    ///
    /// A frame that does not tick (`Paused`, `Boot`, `Shutdown`) drops the input
    /// instead of queueing it: nothing may leak across a pause and come out on
    /// resume.
    pub fn frame_with_input<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        input: InputFrame,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        self.supply(input);
        self.frame_with(backend, instances, clear_rgba, simulate)
    }

    /// [`Runtime::frame_with_input`] with an explicit frame delta.
    pub fn frame_with_input_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        input: InputFrame,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        dt_ns: u64,
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        self.supply(input);
        self.frame_with_dt(backend, instances, clear_rgba, dt_ns, simulate)
    }

    /// Push a frame's input through a source, then run the frame.
    ///
    /// `now_ns` is the loop's own clock axis (see [`Runtime::host_ns_now`]); a
    /// source that keeps its own timestamps filters against it.
    pub fn frame_with_source<B: ViewBackend, I: InputSource, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        input: &mut I,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        let now = self.host_ns_now();
        let frame = input.poll(now);
        self.frame_with_input(backend, frame, instances, clear_rgba, simulate)
    }

    fn supply(&mut self, input: InputFrame) {
        if self.state.state().ticks() {
            self.supplied = Some(input);
        }
        // Not ticking: the input is dropped on purpose (see frame_with_input).
    }

    /// Late-latched pointer: the frame's own sample if it carried one, else the
    /// backend's freshest.
    fn poll_pointer<B: ViewBackend>(&mut self, backend: &B) -> CameraPoll {
        if let Some(sample) = self.supplied_pointer.take() {
            let applied = self.drive.apply(sample);
            return CameraPoll {
                pose: self.drive.pose(),
                sample: applied.then_some(sample),
            };
        }
        self.adapter.poll_camera(backend, &mut self.drive)
    }

    /// What the game is doing right now.
    pub fn state(&self) -> GameState {
        self.state.state()
    }

    /// Move the game to `next`, or report the transition the table refused.
    ///
    /// The render switch follows the state: entering [`GameState::Headless`]
    /// turns [`Runtime::frame_with`] into a logic-only frame, leaving it turns the
    /// frame back on. [`Runtime::set_render_enabled`] still exists for toggles
    /// *inside* `Running` (the M1.54 key binding); this is the layer above it.
    pub fn set_state(&mut self, next: GameState) -> Result<GameState, TransitionError> {
        let from = self.state.state();
        let now = self.state.try_transition(next)?;
        self.render_enabled = now.presents();
        self.last_frame_ns = None;
        if !now.ticks() {
            self.reset_input();
            self.accumulator_ns = 0;
        }
        self.notify(RuntimeEvent::StateChanged { from, to: now });
        Ok(now)
    }

    /// Start the loop in `start` instead of [`GameState::Running`].
    ///
    /// Uses the replay path, so a host can start a paused or headless loop
    /// directly; leaving `Shutdown` is still refused.
    pub fn with_state(mut self, start: GameState) -> Self {
        if self.state.replay_to(start).is_ok() {
            self.render_enabled = start.presents();
        }
        self
    }

    /// Frames drawn so far.
    pub fn rendered_frames(&self) -> u64 {
        self.rendered_frames
    }

    /// Frames that ran logic only since construction.
    pub fn skipped_frames(&self) -> u64 {
        self.skipped_frames
    }

    /// One tick: drain input, run the fixed-step accumulator, move the render
    /// camera. Everything a frame does before it would touch a renderer.
    ///
    /// Returns the state the render path needs, so both paths run exactly the
    /// same tick code and cannot drift apart.
    fn advance_world<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        dt_ns: u64,
        simulate: &mut S,
    ) -> TickState {
        // Discrete input is drained once per frame and handed to the first step:        // it is part of the tick, so its cost belongs to `sim`, and a key press
        // must not be replayed by every step of a multi-step frame.
        // Input can only be *applied* by a step, and above the step rate many
        // frames run none. Queue instead of dropping: a key press pulled off the
        // backend on a 0-step frame would otherwise vanish.
        let drained = match self.supplied.take() {
            Some(frame) => {
                self.supplied_pointer = frame.pointer;
                self.held = frame.held;
                self.held.sort_unstable();
                self.held.dedup();
                frame.events
            }
            None => {
                self.held.clear();
                self.adapter.drain_input(backend)
            }
        };
        if !drained.is_empty() {
            self.pending_events.extend(drained);
            if self.pending_events.len() > MAX_PENDING_EVENTS {
                let excess = self.pending_events.len() - MAX_PENDING_EVENTS;
                self.pending_events.drain(..excess);
                self.dropped_events = self.dropped_events.saturating_add(excess as u64);
            }
        }
        let mut steps = 0u32;
        // Position before the last step this frame runs: the previous end of the
        // render interpolation. Frames that run no step keep the old one.
        let mut prev_camera = self.prev_camera;
        match self.step_ns {
            None => {
                let tick = self.next_tick;
                self.next_tick += 1;
                prev_camera = self.camera;
                simulate(
                    &mut self.camera,
                    Step {
                        tick: Tick(tick),
                        dt_ns,
                        events: &self.pending_events,
                        held: &self.held,
                    },
                );
                self.finish_tick(Tick(tick));
                steps = 1;
            }
            Some(step_ns) => {
                self.accumulator_ns = self.accumulator_ns.saturating_add(dt_ns);
                while self.accumulator_ns >= step_ns && steps < self.max_steps {
                    self.accumulator_ns -= step_ns;
                    let tick = self.next_tick;
                    self.next_tick += 1;
                    prev_camera = self.camera;
                    simulate(
                        &mut self.camera,
                        Step {
                            tick: Tick(tick),
                            dt_ns: step_ns,
                            events: if steps == 0 {
                                &self.pending_events
                            } else {
                                &[]
                            },
                            held: &self.held,
                        },
                    );
                    self.finish_tick(Tick(tick));
                    steps += 1;
                }
                if self.accumulator_ns >= step_ns {
                    // Spiral guard: drop the backlog rather than run it later.
                    let dropped = self.accumulator_ns / step_ns;
                    self.dropped_steps = self.dropped_steps.saturating_add(dropped);
                    self.accumulator_ns %= step_ns;
                }
            }
        }
        if steps > 0 {
            self.prev_camera = prev_camera;
            self.pending_events.clear();
        }

        let alpha = self.alpha();
        TickState {
            steps,
            alpha,
            render_camera: self.render_camera(alpha),
            snapshot_tick: Tick(self.next_tick.saturating_sub(1)),
        }
    }

    /// Schedule a one-shot or repeating timer in completed simulation ticks.
    pub fn schedule_timer(
        &mut self,
        delay_ticks: u64,
        repeat_ticks: Option<u64>,
    ) -> Result<TimerId, TimerError> {
        self.timers.schedule(delay_ticks, repeat_ticks)
    }

    /// Cancel a timer; already queued firing notifications remain observable.
    pub fn cancel_timer(&mut self, id: TimerId) -> bool {
        self.timers.cancel(id)
    }

    /// Whether a timer is still scheduled.
    pub fn timer_pending(&self, id: TimerId) -> bool {
        self.timers.contains(id)
    }

    /// Number of scheduled timers.
    pub fn timer_count(&self) -> usize {
        self.timers.len()
    }

    /// Consume lifecycle and timer notifications in occurrence order.
    pub fn drain_events(&mut self) -> impl Iterator<Item = RuntimeEvent> + '_ {
        self.notifications.drain(..)
    }

    /// Notifications dropped because the consumer did not drain the bounded queue.
    pub fn dropped_notifications(&self) -> u64 {
        self.dropped_notifications
    }

    fn notify(&mut self, event: RuntimeEvent) {
        if self.notifications.len() == MAX_RUNTIME_EVENTS {
            self.notifications.pop_front();
            self.dropped_notifications = self.dropped_notifications.saturating_add(1);
        }
        self.notifications.push_back(event);
    }

    fn finish_tick(&mut self, tick: Tick) {
        for id in self.timers.advance() {
            self.notify(RuntimeEvent::TimerFired { id, tick });
        }
    }

    /// Clear sampled and queued input after device focus is lost.
    pub fn reset_input(&mut self) {
        self.pending_events.clear();
        self.supplied = None;
        self.supplied_pointer = None;
        self.held.clear();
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

    /// Camera position the snapshot is built from: the last step position moved
    /// toward the current one by `alpha`.
    ///
    /// Frames without a step, a disabled interpolation, variable-step mode, or a
    /// frame change between the two positions all fall back to the current
    /// camera — interpolation across a rebase would be meaningless.
    fn render_camera(&self, alpha: f32) -> WorldPos {
        if !self.position_interpolation || self.step_ns.is_none() {
            return self.camera;
        }
        if self.camera_extrapolation {
            return extrapolate_world_pos(self.prev_camera, self.camera, alpha);
        }
        lerp_world_pos(self.prev_camera, self.camera, alpha)
    }

    /// Fraction of a step left in the accumulator: the alpha to interpolate
    /// between the last two simulation states. Zero in variable-step mode.
    pub fn alpha(&self) -> f32 {
        match self.step_ns {
            Some(step_ns) if step_ns > 0 => self.accumulator_ns as f32 / step_ns as f32,
            _ => 0.0,
        }
    }

    /// Step length in nanoseconds, or `None` when the loop runs one variable step
    /// per frame.
    pub fn step_ns(&self) -> Option<u64> {
        self.step_ns
    }

    /// Steps thrown away by the spiral guard since construction.
    pub fn dropped_steps(&self) -> u64 {
        self.dropped_steps
    }

    /// Discrete input dropped by the [`MAX_PENDING_EVENTS`] cap.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    /// Input waiting for the next step, drained but not applied yet.
    pub fn pending_events(&self) -> usize {
        self.pending_events.len()
    }

    /// Keys held by the most recent consumed input frame.
    pub fn held_keys(&self) -> &[u32] {
        &self.held
    }

    /// Steps run so far (equals frames in variable-step mode).
    pub fn tick_count(&self) -> u64 {
        self.next_tick
    }

    /// Frame delta measured on the loop's clock since the previous frame.
    fn take_frame_dt(&mut self) -> u64 {
        let now = self.clock.host_ns_now();
        let last = self.last_frame_ns.replace(now);
        match last {
            Some(last) if now > last => now - last,
            _ => self.step_ns.unwrap_or(0),
        }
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

/// Moves `prev` toward `now` by `alpha`, in millimetre steps.
///
/// Same arithmetic the instances get from `lssmj_view::interpolate`, so camera
/// and world land on one timeline instead of the camera stepping under a
/// smoothly interpolated world. Frames that differ (an origin rebase between the
/// two steps) cannot be mixed, so the newer position wins.
fn lerp_world_pos(prev: WorldPos, now: WorldPos, alpha: f32) -> WorldPos {
    if prev.frame != now.frame || !alpha.is_finite() || alpha >= 1.0 {
        return now;
    }
    if alpha <= 0.0 {
        return prev;
    }
    let mix = |a: i64, b: i64| -> i64 {
        let delta = b as i128 - a as i128;
        let moved = (delta as f64 * alpha as f64).round() as i128;
        (a as i128 + moved).clamp(i64::MIN as i128, i64::MAX as i128) as i64
    };
    WorldPos::new(
        now.frame,
        Vec3Mm::new(
            mix(prev.local_mm.x, now.local_mm.x),
            mix(prev.local_mm.y, now.local_mm.y),
            mix(prev.local_mm.z, now.local_mm.z),
        ),
    )
}

/// Moves `now` on by `alpha` of the last step's displacement.
///
/// The mirror image of [`lerp_world_pos`]: same guards, same integer arithmetic,
/// but the delta is added instead of retraced. Exact for constant velocity, and
/// early by up to one step when the velocity changes direction — which is the
/// whole trade.
fn extrapolate_world_pos(prev: WorldPos, now: WorldPos, alpha: f32) -> WorldPos {
    if prev.frame != now.frame || !alpha.is_finite() || alpha <= 0.0 || alpha >= 1.0 {
        return now;
    }
    let mix = |a: i64, b: i64| -> i64 {
        let delta = b as i128 - a as i128;
        let ahead = (delta as f64 * alpha as f64).round() as i128;
        (b as i128 + ahead).clamp(i64::MIN as i128, i64::MAX as i128) as i64
    };
    WorldPos::new(
        now.frame,
        Vec3Mm::new(
            mix(prev.local_mm.x, now.local_mm.x),
            mix(prev.local_mm.y, now.local_mm.y),
            mix(prev.local_mm.z, now.local_mm.z),
        ),
    )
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

/// Apply an already-resolved camera follow to the frame camera.
fn apply_camera_follow(
    camera: &mut WorldPos,
    scenes: &WorldSet,
    follow: Option<(usize, CameraFollow)>,
) {
    let Some((index, follow)) = follow else {
        return;
    };
    let Some(body) = scenes
        .get(index)
        .and_then(|world| world.zone(follow.zone))
        .and_then(|zone| zone.body(follow.body))
    else {
        return;
    };
    *camera = WorldPos::new(
        camera.frame,
        Vec3Mm::new(
            body.center_mm[0],
            body.center_mm[1] + (follow.eye_mm - body.half_mm[1]),
            body.center_mm[2],
        ),
    );
}

#[cfg(test)]
mod tests;
