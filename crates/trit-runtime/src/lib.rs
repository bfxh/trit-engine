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

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::fmt;

use trit_kernel::prelude::*;
use trit_latency::{FrameClock, FrameTrace, LatencyReport, Marker, PresentPolicy, TraceRing};
mod checkpoint;
mod pacing;
mod resources;
mod runtime_access;
mod runtime_camera;
mod runtime_cloth;
mod runtime_config;
mod runtime_frame;
mod runtime_helpers;
mod runtime_owned;
mod runtime_scenes;
mod runtime_state;
mod runtime_types;
mod state;
mod timers;

pub use checkpoint::{CheckpointError, RuntimeCheckpoint};
pub use pacing::{PaceReport, Pacer, Pacing};
pub use resources::ResourceCache;
pub use state::{GameState, StateMachine, TransitionError};
use timers::Timers;
pub use timers::{TimerError, TimerId};
pub use trit_cloth::{self as cloth, ClothCollider, ClothSpec, ClothSystem};
pub use trit_input::{InputFrame as FrameInput, InputSource as FrameInputSource};
pub use trit_scene::Scene;
pub use trit_world::{Body, LevelPack, PackError, PackMeta, SceneError, Shape, World, WorldSet};

use trit_input::{InputFrame, InputSource};
use trit_view_adapter::{
    shape_hint, CameraDrive, CameraPoll, CameraPose, FrameOutput, InputEvent, InstanceSpec,
    PointerSample, SceneFrame, ShapeSpec, ViewAdapter, ViewBackend,
};

use self::runtime_cloth::RuntimeCloth;
pub use self::runtime_cloth::{
    cloth_proxy_body_id, cloth_world_colliders, is_cloth_proxy_body, CLOTH_PROXY_LAYER,
    CLOTH_PROXY_MARKER_ASSET,
};
pub use self::runtime_helpers::coalesce_pointer;
use self::runtime_helpers::*;
use self::runtime_types::*;
pub use self::runtime_types::{
    CameraFollow, FrameOutcome, LogicOutcome, RuntimeError, RuntimeEvent, SceneId, Step,
    DEFAULT_MAX_STEPS, DEFAULT_TRACE_RING, MAX_PENDING_EVENTS, MAX_RUNTIME_EVENTS,
    MAX_SAMPLE_SKEW_NS,
};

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
    /// Optional cloth layers keyed by runtime scene id. Each layer is stepped
    /// once after its fixed step, in ascending scene-id order.
    cloth: BTreeMap<SceneId, RuntimeCloth>,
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

/// Entity id for one cloth render patch.
///
/// Bit 63 stays clear of static instances (which always set it) and bit 62
/// marks a cloth patch; bits 32..61 carry the low bits of the cloth entity id
/// and bits 0..31 carry the surface triangle index.
pub const fn cloth_instance_id(entity: u64, face: u64) -> u64 {
    (1u64 << 62) | ((entity & 0x3fff_ffff) << 32) | (face & 0xffff_ffff)
}

#[cfg(test)]
impl Runtime {
    /// Host-axis "now" for tests that need a timestamp in the same clock domain.
    pub(crate) fn clock_host_ns_for_test(&self) -> u64 {
        self.clock.host_ns_now()
    }
}

#[cfg(test)]
mod tests;
