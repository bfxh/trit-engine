//! Unified animation graph model: a self-contained clip registry, weighted
//! graph layers (blend-tree layers or state-machine layers), state machine
//! definitions and typed parameters, with validation, deterministic
//! `trit-anim-graph 1` text serialization and a runnable instantiation.
//!
//! # Model
//!
//! An [`AnimationGraph`] is the editable, serializable description:
//!
//! - `clips`: named validated [`AnimationClip`]s (same-name replacement);
//! - `parameters`: typed default [`ParameterValue`]s shared by tree layers and
//!   used to initialize every state machine instance;
//! - `layers`: an ordered list of [`AnimationGraphLayer`]s, each with a unique
//!   name, a non-negative `weight_q16`, a strictly positive `speed_q16` and a
//!   [`GraphLayerSource`] that is either a [`BlendTree`] or the name of a
//!   state machine defined in the graph;
//! - `state_machines`: named [`StateMachineDef`]s (states, ordered
//!   transitions, initial state) stored in ascending name order.
//!
//! The graph structure is acyclic by construction: layers reference blend
//! trees and state machines by name, state machines reference clips and
//! states, and neither trees nor state machines can reference layers or other
//! state machines. Every such reference is checked by
//! [`AnimationGraph::validate`].
//!
//! # Validation
//!
//! [`AnimationGraph::validate`] checks, in addition to the structural rules
//! enforced while editing:
//!
//! - every clip registry entry is valid and matches its key;
//! - layer names are unique, weights non-negative, speeds positive, trees
//!   valid, there are at most [`MAX_LAYERS`] layers and each state machine is
//!   the source of at most one layer;
//! - every clip referenced by a layer tree or a state resolves in `clips`
//!   ([`AnimError::UnknownClip`]);
//! - every parameter referenced by a `Blend1D`/`Blend2D` node or a transition
//!   condition is declared in `parameters` ([`AnimError::UnknownParameter`])
//!   with the required type: `Float` for blend nodes and float comparisons /
//!   ranges, `Bool` for `Bool` conditions. Type conflicts return
//!   [`AnimError::InvalidParameter`]; triggers and `ExitTime` do not reference
//!   parameters;
//! - every layer machine source names a registered state machine
//!   ([`AnimError::UnknownStateMachine`]); there are at most
//!   [`MAX_GRAPH_MACHINES`] machines and [`MAX_GRAPH_CLIPS`] clips;
//! - every state machine definition passes
//!   [`StateMachineDef::validate_structure`] and every state clip resolves.
//!
//! # Running a graph
//!
//! [`AnimationGraph::instantiate`] validates the graph and returns a
//! [`RunningAnimationGraph`]:
//!
//! - Every state machine definition becomes its own [`AnimationStateMachine`]
//!   with the graph's clips registered, the graph's default parameters copied
//!   into its own parameter map (machines keep independent parameter values
//!   and triggers), and its initial state started at raw position `0` (no
//!   markers fired yet).
//! - Every tree layer starts with raw clock `time_ns = 0`; every machine layer
//!   starts at its machine's initial state.
//! - [`RunningAnimationGraph::advance`] advances every tree layer clock by
//!   `effective_dt_ns(dt_ns, layer.speed_q16)` (the same Q16 rounding as
//!   [`crate::AnimationLayerStack`]) and advances every state machine once:
//!   a machine referenced by a layer receives
//!   `effective_dt_ns(dt_ns, layer.speed_q16)` (state speeds still apply
//!   inside the machine); a machine not referenced by any layer receives raw
//!   `dt_ns`. The report lists every machine in ascending machine-name order.
//! - [`RunningAnimationGraph::sample`] samples each layer with positive
//!   weight — tree layers through [`BlendTree::sample`] at the layer clock
//!   with the graph's layer parameter map, machine layers through the
//!   machine's `current_pose` — and folds the contributing poses in layer
//!   order with normalized weights exactly like [`crate::AnimationLayerStack`].
//!   Zero-weight layers are skipped (not sampled) but still advance. An empty
//!   graph or a graph with no positive-weight layer samples to an empty pose.
//! - [`RunningAnimationGraph::apply`] samples and applies atomically through
//!   [`crate::apply_pose`].
//! - [`RunningAnimationGraph::set_parameter`] (and `set_bool`/`set_float`)
//!   updates the layer parameter map and propagates the value to every state
//!   machine atomically: all type/limit checks run before any mutation. Use
//!   [`RunningAnimationGraph::set_machine_parameter`] to override a single
//!   machine and [`RunningAnimationGraph::trigger`] /
//!   [`RunningAnimationGraph::trigger_machine`] to arm triggers.
//!
//! # Text format (`trit-anim-graph 1`)
//!
//! ```text
//! trit-anim-graph 1
//! clip_begin
//! <trit-anim-clip 1 text>
//! clip_end
//! ...                                  (clips in strictly ascending name order)
//! parameter "<name>" bool true|false
//! parameter "<name>" float <canonical f64>
//! ...                                  (parameters in strictly ascending name order)
//! layer "<name>" <weight_q16> <speed_q16> tree
//! <tree encoding>
//! layer "<name>" <weight_q16> <speed_q16> machine "<machine name>"
//! ...                                  (layers in registration order)
//! machine "<name>"
//! initial_state none | initial_state "<state>"
//! next_transition_id <u64>
//! state "<name>" "<clip>" <loop> <speed_q16>
//! transition <id>
//! from any | from state "<name>"
//! to "<name>"
//! logic all | any
//! fade_ns <u64>
//! condition ...
//! end
//! end
//! ...                                  (machines in strictly ascending name order)
//! ```
//!
//! A tree encoding is a pre-order sequence of lines:
//!
//! - `tree clip "<clip>" <loop>`
//! - `tree blend <child_count>` followed by, for each child, `child
//!   <weight_q16>` and the child's tree encoding
//! - `tree blend1d "<parameter>" <point_count>` followed by, for each point,
//!   `point <at>` and the point's tree encoding
//! - `tree blend2d "<x_parameter>" "<y_parameter>" <point_count>` followed by,
//!   for each point, `point2d <x> <y>` and the point's tree encoding
//!
//! `<loop>` is `once`, `loop` or `pingpong`; floats use the canonical decimal
//! form (`-0.0` written as `0`). Parsing is strict: section order, ascending
//! clip/parameter/machine order, tree counts/depth/node limits, canonical
//! numbers, names, transition rules and trailing data are all checked, and
//! the assembled graph is passed through [`AnimationGraph::validate`].
//! Cross-reference failures found by that final validation are reported as
//! [`AnimError::Parse`] with line `0`. Documents larger than
//! [`MAX_GRAPH_TEXT_BYTES`] are rejected.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use trit_scene::Scene;

use crate::apply::{apply_pose, ApplyReport};
use crate::blend::{
    blend_weighted_poses, BlendChild, BlendContext, BlendPoint, BlendPoint2D, BlendTree,
    MAX_BLEND_2D_POINTS, MAX_BLEND_CHILDREN, MAX_BLEND_DEPTH, MAX_BLEND_NODES, MAX_BLEND_POINTS,
};
use crate::clip::{validate_name, AnimationClip};
use crate::codec::{
    canonical_f64, document_lines_with_limit, parse_canonical_bounded_u64, parse_canonical_f64,
    parse_canonical_i32, parse_error, parse_name_token, push_escaped_string, split_tokens,
};
use crate::error::AnimError;
use crate::eval::ClipPose;
use crate::layers::MAX_LAYERS;
use crate::player::effective_dt_ns;
use crate::state::{
    validate_parameter_value, AnimationStateMachine, ParameterValue, StateAdvanceReport,
    StateMachineDef, TransitionCondition, MAX_PARAMETERS, MAX_TRIGGERS,
};
use crate::state_codec::{
    encode_machine_def_body, encode_parameter_line, parse_clip_block, parse_loop_mode_token,
    parse_machine_def_block, parse_parameter_line, take_tokens_line,
};

mod graph_clips;
mod graph_layers;
mod graph_machines;
mod graph_validate;
mod running;
mod text;
mod types;

use self::running::*;
pub use self::running::{
    GraphAdvanceReport, GraphFiredMarker, MachineAdvanceReport, RunningAnimationGraph,
};
pub use self::types::{
    AnimationGraph, AnimationGraphLayer, GraphLayerSource, GRAPH_FORMAT_VERSION, GRAPH_HEADER,
    MAX_GRAPH_CLIPS, MAX_GRAPH_MACHINES, MAX_GRAPH_TEXT_BYTES,
};
