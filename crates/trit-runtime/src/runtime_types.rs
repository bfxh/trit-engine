//! Runtime constants, step/outcome/state records, errors, scene ids and events.

use super::*;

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
pub(super) struct TickState {
    pub(super) steps: u32,
    pub(super) alpha: f32,
    pub(super) render_camera: WorldPos,
    pub(super) snapshot_tick: Tick,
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
    /// A cloth layer failed while stepping or validating its scene.
    Cloth(String),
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
            Self::Cloth(error) => write!(f, "cloth: {error}"),
        }
    }
}

impl Error for RuntimeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Adapter(error) => Some(error),
            Self::Trace(error) => Some(error),
            Self::State(_) | Self::NoWorld | Self::Cloth(_) => None,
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
pub struct SceneId(pub(super) u32);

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
pub(super) struct SceneView {
    pub(super) camera: WorldPos,
    pub(super) prev_camera: WorldPos,
}
