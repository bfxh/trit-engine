#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! **Generic scene animation** — deterministic keyframe clips, sampling,
//! playback, markers, crossfades, state machines, blend trees, layers and
//! event bindings for [`trit_scene::Scene`].
//!
//! This crate is `std`-only and depends only on `trit-scene`.
//!
//! - **Clip model** ([`AnimationClip`]): integer-nanosecond timelines, tracks
//!   targeting typed transform properties (`Translation`, `Rotation`, `Scale`)
//!   or named components, strictly ascending keyframes with easing
//!   ([`Interpolation`]), and ordered named [`Marker`]s. Every clip is
//!   validated and stored in canonical order at construction.
//! - **Sampling** ([`AnimationClip::evaluate`], [`AnimationClip::sample`]):
//!   pure functions mapping time through a [`LoopMode`] and interpolating each
//!   track into a [`ClipPose`]. Integer tracks round to nearest with ties away
//!   from zero and clamp to the endpoint range, scale stays strictly positive,
//!   floats stay finite, and rotations use shortest-arc Q30 quaternion slerp.
//! - **Applying** ([`apply_pose`], [`AnimationClip::apply_sample`]): merges
//!   typed transform tracks per entity on top of the current transform,
//!   preserves untouched components, skips missing entities (reported in
//!   [`ApplyReport`]) and is atomic — any scene failure restores the scene
//!   verbatim.
//! - **Playback** ([`AnimationPlayer`]): a clip registry, `play`/`stop`/`pause`/
//!   `resume`/`seek`/`advance`/`apply`, Q16 time scaling, `Once`/`Loop`/
//!   `PingPong` looping, deterministic marker firing ([`AdvanceReport`]) and
//!   crossfades between clips that blend poses per value type.
//! - **State machine** ([`AnimationStateMachine`]): named states over
//!   registered clips, typed [`ParameterValue`] parameters, one-shot triggers,
//!   ordered conditional transitions ([`TransitionCondition`] with
//!   [`TransitionLogic`]) including `Any` sources and per-loop-mode exit-time
//!   checks, crossfades through the internal player, and a single transition
//!   per advance ([`StateAdvanceReport`]).
//! - **Blend trees** ([`BlendTree`], [`sample_blend_tree`]): recursive
//!   `Clip`, weighted `Blend`, parameter-driven `Blend1D` and inverse-distance
//!   `Blend2D` nodes sampled at a shared layer time, with per-type blending
//!   identical to the player crossfade.
//! - **Layers** ([`AnimationLayerStack`]): an ordered stack of weighted blend
//!   trees with independent Q16 speed-scaled layer clocks, mixed into one pose
//!   and applied atomically.
//! - **Events** ([`AnimationEventRouter`], [`AnimEventBinding`]): marker-to-
//!   event bindings with optional per-clip filters, validated event names and
//!   [`trit_scene::ComponentValue`] payloads; routed [`AnimationEvent`]s are
//!   plain names plus scene values.
//! - **Root motion** ([`extract_root_motion`], [`sample_root_motion`],
//!   [`RootMotionAccumulator`], [`apply_root_motion`]): removal of root
//!   translation/rotation tracks into in-place clips, deltas relative to clip
//!   time `0` (saturating translation, shortest-arc Q30 rotation), loop-aware
//!   accumulation and atomic local-transform application.
//! - **IK metadata** ([`IkMetadata`], [`IkChain`]): validated chain
//!   descriptions (root, joints, effector, optional pole, weight, iterations,
//!   tolerance), optional scene existence/hierarchy checks and `trit-anim-ik 1`
//!   text.
//! - **State machine definitions and text** ([`StateMachineDef`],
//!   [`AnimationStateMachine::to_text`], [`AnimationStateMachine::from_text`]):
//!   editable machine definitions and self-contained `trit-anim-sm 1`
//!   snapshots (clips, states, transitions, parameters, triggers, current
//!   state and full player/crossfade state).
//! - **Animation graph** ([`AnimationGraph`], [`RunningAnimationGraph`]): a
//!   self-contained, editable graph of clips, typed parameters, weighted
//!   blend-tree or state-machine layers and state machine definitions, with
//!   validation, `trit-anim-graph 1` text and deterministic advance/sample/
//!   apply execution.
//! - **Text** ([`AnimationClip::to_text`], [`AnimationClip::from_text`],
//!   [`AnimationClip::save`], [`AnimationClip::load`]): strict, versioned
//!   `trit-anim-clip 1` text with canonical ordering, canonical numbers and
//!   byte-stable round trips.
//!
//! All limits are collected as crate constants such as [`MAX_DURATION_NS`],
//! [`MAX_TRACKS`], [`MAX_KEYFRAMES_PER_TRACK`], [`MAX_TOTAL_KEYFRAMES`],
//! [`MAX_MARKERS`] and [`MAX_CLIP_TEXT_BYTES`] for clips, [`MAX_STATES`],
//! [`MAX_TRANSITIONS`], [`MAX_PARAMETERS`], [`MAX_TRIGGERS`] and
//! [`MAX_CONDITIONS_PER_TRANSITION`] for the state machine,
//! [`MAX_BLEND_DEPTH`], [`MAX_BLEND_NODES`], [`MAX_BLEND_CHILDREN`],
//! [`MAX_BLEND_POINTS`], [`MAX_BLEND_2D_POINTS`] and [`MAX_LAYERS`] for blend
//! trees and layers, [`MAX_EVENT_BINDINGS`] and [`MAX_ROUTED_EVENTS`] for
//! event routing, [`MAX_IK_CHAINS`], [`MAX_IK_JOINTS`],
//! [`MAX_IK_JOINTS_PER_CHAIN`] and [`MAX_IK_ITERATIONS`] for IK metadata, and
//! [`MAX_GRAPH_CLIPS`], [`MAX_GRAPH_MACHINES`], [`MAX_STATE_MACHINE_CLIPS`],
//! [`MAX_IK_TEXT_BYTES`], [`MAX_STATE_MACHINE_TEXT_BYTES`] and
//! [`MAX_GRAPH_TEXT_BYTES`] for the additional text codecs.

mod apply;
mod blend;
mod clip;
mod codec;
mod error;
mod eval;
mod events;
mod graph;
mod ik;
mod layers;
mod player;
mod root_motion;
mod state;
mod state_codec;

pub use apply::{apply_pose, ApplyReport};
pub use blend::{
    sample_blend_tree, BlendChild, BlendContext, BlendPoint, BlendPoint2D, BlendTree,
    BLEND2D_DISTANCE_EPSILON, MAX_BLEND_2D_POINTS, MAX_BLEND_CHILDREN, MAX_BLEND_DEPTH,
    MAX_BLEND_NODES, MAX_BLEND_POINTS,
};
pub use clip::{
    quaternion_is_unit, AnimationClip, Interpolation, Keyframe, KeyframeValue, Marker, Track,
    TrackProperty, TrackTarget, MAX_CLIP_TEXT_BYTES, MAX_DURATION_NS, MAX_KEYFRAMES_PER_TRACK,
    MAX_KEYFRAME_TEXT_BYTES, MAX_MARKERS, MAX_NAME_BYTES, MAX_TOTAL_KEYFRAMES, MAX_TRACKS,
};
pub use codec::{CLIP_FORMAT_VERSION, CLIP_HEADER};
pub use error::AnimError;
pub use eval::{ClipPose, LoopMode};
pub use events::{
    AnimEventBinding, AnimationEvent, AnimationEventRouter, BindingId, MAX_EVENT_BINDINGS,
    MAX_ROUTED_EVENTS,
};
pub use graph::{
    AnimationGraph, AnimationGraphLayer, GraphAdvanceReport, GraphFiredMarker, GraphLayerSource,
    MachineAdvanceReport, RunningAnimationGraph, GRAPH_FORMAT_VERSION, GRAPH_HEADER,
    MAX_GRAPH_CLIPS, MAX_GRAPH_MACHINES, MAX_GRAPH_TEXT_BYTES,
};
pub use ik::{
    solve_ik_chain, solve_ik_chain_scene, IkChain, IkMetadata, IkSolution, DEFAULT_IK_ITERATIONS,
    DEFAULT_IK_TOLERANCE_MM, IK_FORMAT_VERSION, IK_HEADER, MAX_IK_CHAINS, MAX_IK_ITERATIONS,
    MAX_IK_JOINTS, MAX_IK_JOINTS_PER_CHAIN, MAX_IK_TEXT_BYTES, MIN_IK_ITERATIONS,
};
pub use layers::{AnimationLayer, AnimationLayerStack, MAX_LAYERS};
pub use player::{
    AdvanceReport, AnimationPlayer, FiredMarker, PlayOptions, PlayerState, DEFAULT_SPEED_Q16,
};
pub use root_motion::{
    apply_root_motion, extract_root_motion, sample_root_motion, sample_root_motion_between,
    RootMotionAccumulator, RootMotionConfig, RootMotionSample, SceneRootMotionReport,
};
pub use state::{
    AnimationStateMachine, ParameterValue, StateAdvanceReport, StateDef, StateMachineDef,
    StateSelector, TransitionCondition, TransitionDef, TransitionId, TransitionLogic,
    MAX_CONDITIONS_PER_TRANSITION, MAX_PARAMETERS, MAX_STATES, MAX_TRANSITIONS, MAX_TRIGGERS,
};
pub use state_codec::{
    MAX_STATE_MACHINE_CLIPS, MAX_STATE_MACHINE_TEXT_BYTES, STATE_MACHINE_FORMAT_VERSION,
    STATE_MACHINE_HEADER,
};
