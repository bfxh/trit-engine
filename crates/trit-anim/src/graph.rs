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

/// Version number in the graph text header.
pub const GRAPH_FORMAT_VERSION: u32 = 1;
/// Exact graph text header line.
pub const GRAPH_HEADER: &str = "trit-anim-graph 1";
/// Maximum accepted size of one graph text document (4 MiB).
pub const MAX_GRAPH_TEXT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of clips in one graph.
pub const MAX_GRAPH_CLIPS: usize = 1024;
/// Maximum number of state machine definitions in one graph.
pub const MAX_GRAPH_MACHINES: usize = 32;

/// Where one graph layer takes its pose from.
#[derive(Clone, Debug, PartialEq)]
pub enum GraphLayerSource {
    /// A blend tree sampled at the layer's own raw clock.
    Tree(BlendTree),
    /// The current pose of the named state machine registered in the graph.
    StateMachine(String),
}

impl GraphLayerSource {
    /// Builds a [`GraphLayerSource::Tree`] source.
    #[must_use]
    pub fn tree(tree: BlendTree) -> Self {
        Self::Tree(tree)
    }

    /// Builds a [`GraphLayerSource::StateMachine`] source.
    #[must_use]
    pub fn state_machine(name: impl Into<String>) -> Self {
        Self::StateMachine(name.into())
    }
}

/// One editable graph layer definition.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationGraphLayer {
    /// Layer name (1 to 64 bytes, no control characters, unique in the graph).
    pub name: String,
    /// Non-negative mix weight in Q16 (`1.0 == 65536`).
    pub weight_q16: i32,
    /// Strictly positive Q16 time scale; scales tree layer clocks and the
    /// `dt_ns` fed to a machine layer's state machine.
    pub speed_q16: i32,
    /// Pose source of this layer.
    pub source: GraphLayerSource,
}

impl AnimationGraphLayer {
    /// Builds a layer backed by a blend tree.
    #[must_use]
    pub fn tree(name: impl Into<String>, weight_q16: i32, speed_q16: i32, tree: BlendTree) -> Self {
        Self {
            name: name.into(),
            weight_q16,
            speed_q16,
            source: GraphLayerSource::Tree(tree),
        }
    }

    /// Builds a layer backed by the named state machine.
    #[must_use]
    pub fn state_machine(
        name: impl Into<String>,
        weight_q16: i32,
        speed_q16: i32,
        machine: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            weight_q16,
            speed_q16,
            source: GraphLayerSource::StateMachine(machine.into()),
        }
    }

    /// Validates the layer name, weight, speed, source name syntax and (for
    /// tree sources) the blend tree shape. Cross references to clips,
    /// parameters and state machines are checked by
    /// [`AnimationGraph::validate`].
    pub fn validate_shape(&self) -> Result<(), AnimError> {
        validate_name("layer name", &self.name)?;
        if self.weight_q16 < 0 {
            return Err(AnimError::InvalidLayer {
                name: self.name.clone(),
                reason: format!("weight_q16 must be non-negative, got {}", self.weight_q16),
            });
        }
        if self.speed_q16 <= 0 {
            return Err(AnimError::InvalidSpeed(self.speed_q16));
        }
        match &self.source {
            GraphLayerSource::Tree(tree) => tree.validate(),
            GraphLayerSource::StateMachine(machine) => validate_name("state machine name", machine),
        }
    }
}

/// A self-contained, editable animation graph definition.
///
/// See the module documentation for the model, validation rules, runtime
/// semantics and text format.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnimationGraph {
    clips: BTreeMap<String, AnimationClip>,
    layers: Vec<AnimationGraphLayer>,
    state_machines: BTreeMap<String, StateMachineDef>,
    parameters: BTreeMap<String, ParameterValue>,
}

impl AnimationGraph {
    /// Creates an empty graph with no clips, layers, machines or parameters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    // ------------------------------------------------------------------
    // Clips
    // ------------------------------------------------------------------

    /// Registers a clip under its name, replacing and returning any previous
    /// clip with the same name.
    pub fn add_clip(&mut self, clip: AnimationClip) -> Option<AnimationClip> {
        self.clips.insert(clip.name().to_owned(), clip)
    }

    /// Removes and returns the clip registered under `name`, if any. Layers
    /// or states still referencing the name fail [`Self::validate`] with
    /// [`AnimError::UnknownClip`] until a clip with that name is added again.
    pub fn remove_clip(&mut self, name: &str) -> Option<AnimationClip> {
        self.clips.remove(name)
    }

    /// Looks up a registered clip by name.
    #[must_use]
    pub fn clip(&self, name: &str) -> Option<&AnimationClip> {
        self.clips.get(name)
    }

    /// Registered clip names in ascending order.
    #[must_use]
    pub fn clip_names(&self) -> Vec<&str> {
        self.clips.keys().map(String::as_str).collect()
    }

    // ------------------------------------------------------------------
    // Parameters
    // ------------------------------------------------------------------

    /// Sets a graph parameter (shared by tree layers and used as the default
    /// for every state machine instance).
    ///
    /// # Errors
    ///
    /// Same rules as [`AnimationStateMachine::set_parameter`]: shared name
    /// rule, finite floats, no type changes on an existing name, at most
    /// [`MAX_PARAMETERS`] parameters.
    pub fn set_parameter(&mut self, name: &str, value: ParameterValue) -> Result<(), AnimError> {
        validate_name("parameter name", name)?;
        let value = validate_parameter_value(name, value)?;
        if let Some(existing) = self.parameters.get(name) {
            if existing.kind() != value.kind() {
                return Err(AnimError::InvalidParameter {
                    name: name.to_owned(),
                    reason: format!(
                        "parameter is {}, cannot set {}",
                        existing.kind(),
                        value.kind()
                    ),
                });
            }
        } else if self.parameters.len() >= MAX_PARAMETERS {
            return Err(AnimError::LimitExceeded {
                what: "parameters",
                limit: MAX_PARAMETERS,
                actual: self.parameters.len() + 1,
            });
        }
        self.parameters.insert(name.to_owned(), value);
        Ok(())
    }

    /// Sets a `Bool` graph parameter (see [`Self::set_parameter`]).
    pub fn set_bool(&mut self, name: &str, value: bool) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Bool(value))
    }

    /// Sets a `Float` graph parameter (see [`Self::set_parameter`]).
    pub fn set_float(&mut self, name: &str, value: f64) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Float(value))
    }

    /// Looks up a graph parameter value.
    #[must_use]
    pub fn parameter(&self, name: &str) -> Option<ParameterValue> {
        self.parameters.get(name).copied()
    }

    /// All graph parameters in ascending name order.
    #[must_use]
    pub fn parameters(&self) -> &BTreeMap<String, ParameterValue> {
        &self.parameters
    }

    // ------------------------------------------------------------------
    // Layers
    // ------------------------------------------------------------------

    /// Adds a layer at the end of the layer list.
    ///
    /// Validates the layer shape ([`AnimationGraphLayer::validate_shape`]),
    /// layer-name uniqueness and the [`MAX_LAYERS`] limit. Clip, parameter
    /// and state machine references are checked by [`Self::validate`] (or
    /// [`Self::instantiate`]).
    pub fn add_layer(&mut self, layer: AnimationGraphLayer) -> Result<(), AnimError> {
        layer.validate_shape()?;
        if self
            .layers
            .iter()
            .any(|existing| existing.name == layer.name)
        {
            return Err(AnimError::InvalidLayer {
                name: layer.name.clone(),
                reason: "a layer with this name is already registered".to_owned(),
            });
        }
        if self.layers.len() >= MAX_LAYERS {
            return Err(AnimError::LimitExceeded {
                what: "layers",
                limit: MAX_LAYERS,
                actual: self.layers.len() + 1,
            });
        }
        self.layers.push(layer);
        Ok(())
    }

    /// Removes and returns whether the layer named `name` existed. Remaining
    /// layers keep their order.
    pub fn remove_layer(&mut self, name: &str) -> bool {
        let Some(index) = self.layers.iter().position(|layer| layer.name == name) else {
            return false;
        };
        self.layers.remove(index);
        true
    }

    /// Updates the weight of the layer named `name`.
    pub fn set_layer_weight(&mut self, name: &str, weight_q16: i32) -> Result<(), AnimError> {
        let Some(layer) = self.layers.iter_mut().find(|layer| layer.name == name) else {
            return Err(AnimError::UnknownLayer(name.to_owned()));
        };
        if weight_q16 < 0 {
            return Err(AnimError::InvalidLayer {
                name: name.to_owned(),
                reason: format!("weight_q16 must be non-negative, got {weight_q16}"),
            });
        }
        layer.weight_q16 = weight_q16;
        Ok(())
    }

    /// Looks up a layer by name.
    #[must_use]
    pub fn layer(&self, name: &str) -> Option<&AnimationGraphLayer> {
        self.layers.iter().find(|layer| layer.name == name)
    }

    /// All layers in registration order.
    #[must_use]
    pub fn layers(&self) -> &[AnimationGraphLayer] {
        &self.layers
    }

    /// Layer names in registration order.
    #[must_use]
    pub fn layer_names(&self) -> Vec<&str> {
        self.layers
            .iter()
            .map(|layer| layer.name.as_str())
            .collect()
    }

    // ------------------------------------------------------------------
    // State machines
    // ------------------------------------------------------------------

    /// Registers a state machine definition under `name`.
    ///
    /// # Errors
    ///
    /// - [`AnimError::InvalidName`]: the machine name violates the shared name
    ///   rule.
    /// - [`AnimError::InvalidGraph`]: a machine with this name is already
    ///   registered.
    /// - [`AnimError::LimitExceeded`]: more than [`MAX_GRAPH_MACHINES`]
    ///   machines.
    /// - Structural definition errors from
    ///   [`StateMachineDef::validate_structure`].
    pub fn add_state_machine(
        &mut self,
        name: &str,
        definition: StateMachineDef,
    ) -> Result<(), AnimError> {
        validate_name("state machine name", name)?;
        if self.state_machines.contains_key(name) {
            return Err(AnimError::InvalidGraph(format!(
                "state machine {name:?} is already registered"
            )));
        }
        definition.validate_structure()?;
        if self.state_machines.len() >= MAX_GRAPH_MACHINES {
            return Err(AnimError::LimitExceeded {
                what: "graph state machines",
                limit: MAX_GRAPH_MACHINES,
                actual: self.state_machines.len() + 1,
            });
        }
        self.state_machines.insert(name.to_owned(), definition);
        Ok(())
    }

    /// Removes and returns the state machine definition named `name`, if any.
    /// Layers referencing it fail [`Self::validate`] with
    /// [`AnimError::UnknownStateMachine`] until it is added again.
    pub fn remove_state_machine(&mut self, name: &str) -> Option<StateMachineDef> {
        self.state_machines.remove(name)
    }

    /// Looks up a state machine definition by name.
    #[must_use]
    pub fn state_machine(&self, name: &str) -> Option<&StateMachineDef> {
        self.state_machines.get(name)
    }

    /// State machine names in ascending order.
    #[must_use]
    pub fn state_machine_names(&self) -> Vec<&str> {
        self.state_machines.keys().map(String::as_str).collect()
    }

    // ------------------------------------------------------------------
    // Validation
    // ------------------------------------------------------------------

    fn expect_parameter_type(
        &self,
        name: &str,
        expected: &str,
        what: &str,
    ) -> Result<(), AnimError> {
        match self.parameters.get(name) {
            None => Err(AnimError::UnknownParameter(name.to_owned())),
            Some(ParameterValue::Bool(_)) if expected == "bool" => Ok(()),
            Some(ParameterValue::Float(_)) if expected == "float" => Ok(()),
            Some(value) => Err(AnimError::InvalidParameter {
                name: name.to_owned(),
                reason: format!(
                    "{what} requires a {expected} parameter, found {}",
                    value.kind()
                ),
            }),
        }
    }

    fn validate_tree_refs(&self, tree: &BlendTree) -> Result<(), AnimError> {
        match tree {
            BlendTree::Clip { clip, .. } => {
                if self.clips.contains_key(clip) {
                    Ok(())
                } else {
                    Err(AnimError::UnknownClip(clip.clone()))
                }
            }
            BlendTree::Blend { children } => {
                for child in children {
                    self.validate_tree_refs(&child.tree)?;
                }
                Ok(())
            }
            BlendTree::Blend1D { parameter, points } => {
                self.expect_parameter_type(parameter, "float", "a Blend1D node")?;
                for point in points {
                    self.validate_tree_refs(&point.tree)?;
                }
                Ok(())
            }
            BlendTree::Blend2D {
                x_parameter,
                y_parameter,
                points,
            } => {
                self.expect_parameter_type(x_parameter, "float", "a Blend2D node")?;
                self.expect_parameter_type(y_parameter, "float", "a Blend2D node")?;
                for point in points {
                    self.validate_tree_refs(&point.tree)?;
                }
                Ok(())
            }
        }
    }

    fn validate_condition_refs(&self, condition: &TransitionCondition) -> Result<(), AnimError> {
        match condition {
            TransitionCondition::Bool { parameter, .. } => {
                self.expect_parameter_type(parameter, "bool", "a Bool condition")
            }
            TransitionCondition::FloatGreater { parameter, .. }
            | TransitionCondition::FloatLess { parameter, .. }
            | TransitionCondition::FloatGreaterOrEqual { parameter, .. }
            | TransitionCondition::FloatLessOrEqual { parameter, .. }
            | TransitionCondition::FloatInRange { parameter, .. } => {
                self.expect_parameter_type(parameter, "float", "a Float condition")
            }
            TransitionCondition::Trigger { .. } | TransitionCondition::ExitTime { .. } => Ok(()),
        }
    }

    /// Re-checks every graph rule: limits, parameter declarations, layer
    /// names/weights/speeds/trees, state machine definitions, clip references
    /// and parameter declaration/type agreement. See the module documentation
    /// for the full list.
    pub fn validate(&self) -> Result<(), AnimError> {
        if self.clips.len() > MAX_GRAPH_CLIPS {
            return Err(AnimError::LimitExceeded {
                what: "graph clips",
                limit: MAX_GRAPH_CLIPS,
                actual: self.clips.len(),
            });
        }
        for (name, clip) in &self.clips {
            clip.validate()?;
            if clip.name() != name {
                return Err(AnimError::InvalidGraph(format!(
                    "clip registry key {name:?} does not match clip name {:?}",
                    clip.name()
                )));
            }
        }
        if self.parameters.len() > MAX_PARAMETERS {
            return Err(AnimError::LimitExceeded {
                what: "parameters",
                limit: MAX_PARAMETERS,
                actual: self.parameters.len(),
            });
        }
        for (name, value) in &self.parameters {
            validate_name("parameter name", name)?;
            validate_parameter_value(name, *value)?;
        }
        if self.state_machines.len() > MAX_GRAPH_MACHINES {
            return Err(AnimError::LimitExceeded {
                what: "graph state machines",
                limit: MAX_GRAPH_MACHINES,
                actual: self.state_machines.len(),
            });
        }
        for (name, definition) in &self.state_machines {
            validate_name("state machine name", name)?;
            definition.validate_structure()?;
            for state in definition.states() {
                if !self.clips.contains_key(&state.clip) {
                    return Err(AnimError::UnknownClip(state.clip.clone()));
                }
            }
            for transition in definition.transitions() {
                for condition in &transition.conditions {
                    self.validate_condition_refs(condition)?;
                }
            }
        }
        if self.layers.len() > MAX_LAYERS {
            return Err(AnimError::LimitExceeded {
                what: "layers",
                limit: MAX_LAYERS,
                actual: self.layers.len(),
            });
        }
        let mut layer_names: BTreeSet<&str> = BTreeSet::new();
        let mut machine_sources: BTreeSet<&str> = BTreeSet::new();
        for layer in &self.layers {
            layer.validate_shape()?;
            if !layer_names.insert(layer.name.as_str()) {
                return Err(AnimError::InvalidLayer {
                    name: layer.name.clone(),
                    reason: "a layer with this name is already registered".to_owned(),
                });
            }
            match &layer.source {
                GraphLayerSource::Tree(tree) => self.validate_tree_refs(tree)?,
                GraphLayerSource::StateMachine(machine) => {
                    if !self.state_machines.contains_key(machine) {
                        return Err(AnimError::UnknownStateMachine(machine.clone()));
                    }
                    if !machine_sources.insert(machine.as_str()) {
                        return Err(AnimError::InvalidGraph(format!(
                            "state machine {machine:?} is the source of more than one layer"
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Instantiation
    // ------------------------------------------------------------------

    /// Validates the graph and builds an independent running instance.
    ///
    /// Every machine receives a copy of the clip registry, the graph's default
    /// parameters and its initial state started at raw position `0`; every
    /// tree layer starts with clock `0`. See the module documentation for the
    /// advance, sampling and parameter semantics of
    /// [`RunningAnimationGraph`].
    pub fn instantiate(&self) -> Result<RunningAnimationGraph, AnimError> {
        self.validate()?;
        let mut machines: BTreeMap<String, AnimationStateMachine> = BTreeMap::new();
        for (name, definition) in &self.state_machines {
            let mut machine = AnimationStateMachine::new();
            for clip in self.clips.values() {
                machine.add_clip(clip.clone());
            }
            if let Some(initial) = definition.initial_state() {
                if let Some(state) = definition.state(initial) {
                    machine.add_state(
                        &state.name,
                        &state.clip,
                        state.loop_mode,
                        state.speed_q16,
                    )?;
                }
            }
            for state in definition.states() {
                if Some(state.name.as_str()) == definition.initial_state() {
                    continue;
                }
                machine.add_state(&state.name, &state.clip, state.loop_mode, state.speed_q16)?;
            }
            for (parameter, value) in &self.parameters {
                machine.set_parameter(parameter, *value)?;
            }
            for transition in definition.transitions() {
                machine.add_transition(
                    transition.from.clone(),
                    transition.to.clone(),
                    transition.conditions.clone(),
                    transition.logic,
                    transition.fade_ns,
                )?;
            }
            machines.insert(name.clone(), machine);
        }
        let layers = self
            .layers
            .iter()
            .map(|layer| RunningLayer {
                name: layer.name.clone(),
                weight_q16: layer.weight_q16,
                speed_q16: layer.speed_q16,
                source: layer.source.clone(),
                time_ns: 0,
            })
            .collect();
        Ok(RunningAnimationGraph {
            clips: self.clips.clone(),
            parameters: self.parameters.clone(),
            layers,
            machines,
        })
    }
}

/// One state machine entry of a [`GraphAdvanceReport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineAdvanceReport {
    /// Machine name.
    pub machine: String,
    /// What that machine's advance reported.
    pub report: StateAdvanceReport,
}

/// One marker fired by a graph state machine during
/// [`RunningAnimationGraph::advance`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphFiredMarker {
    /// Machine whose active clip fired the marker.
    pub machine: String,
    /// Clip that owns the marker.
    pub clip: String,
    /// Marker name.
    pub name: String,
    /// Marker time in clip-local nanoseconds.
    pub time_ns: u64,
}

/// What one [`RunningAnimationGraph::advance`] call did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphAdvanceReport {
    /// One entry per state machine, in ascending machine-name order.
    pub machines: Vec<MachineAdvanceReport>,
}

impl GraphAdvanceReport {
    /// Looks up the report of the named machine.
    #[must_use]
    pub fn machine(&self, name: &str) -> Option<&StateAdvanceReport> {
        self.machines
            .iter()
            .find(|entry| entry.machine == name)
            .map(|entry| &entry.report)
    }

    /// Whether any state machine fired a transition during this advance.
    #[must_use]
    pub fn transitioned(&self) -> bool {
        self.machines.iter().any(|entry| entry.report.transitioned)
    }

    /// All markers fired during this advance, in machine-name order and then
    /// firing order.
    #[must_use]
    pub fn fired_markers(&self) -> Vec<GraphFiredMarker> {
        let mut out = Vec::new();
        for entry in &self.machines {
            for marker in &entry.report.fired_markers {
                out.push(GraphFiredMarker {
                    machine: entry.machine.clone(),
                    clip: marker.clip.clone(),
                    name: marker.name.clone(),
                    time_ns: marker.time_ns,
                });
            }
        }
        out
    }
}

/// One instantiated running layer.
#[derive(Clone, Debug, PartialEq)]
struct RunningLayer {
    name: String,
    weight_q16: i32,
    speed_q16: i32,
    source: GraphLayerSource,
    time_ns: u64,
}

/// A validated, runnable instance of an [`AnimationGraph`].
///
/// Created by [`AnimationGraph::instantiate`]. The instance owns its clip
/// registry copy, layer parameter map, layer clocks and independent
/// [`AnimationStateMachine`] instances, so several running instances of the
/// same graph never share mutable state.
#[derive(Clone, Debug, PartialEq)]
pub struct RunningAnimationGraph {
    clips: BTreeMap<String, AnimationClip>,
    parameters: BTreeMap<String, ParameterValue>,
    layers: Vec<RunningLayer>,
    machines: BTreeMap<String, AnimationStateMachine>,
}

impl RunningAnimationGraph {
    /// Advances every layer and every state machine by `dt_ns` real
    /// nanoseconds and reports each machine's result.
    ///
    /// Tree layer clocks advance by `effective_dt_ns(dt_ns,
    /// layer.speed_q16)` with saturating addition. A state machine referenced
    /// by a layer advances by `effective_dt_ns(dt_ns, layer.speed_q16)`; a
    /// machine not referenced by any layer advances by raw `dt_ns`. Machines
    /// are advanced in ascending machine-name order and reported in that
    /// order.
    pub fn advance(&mut self, dt_ns: u64) -> GraphAdvanceReport {
        let mut machine_steps: BTreeMap<String, u64> = BTreeMap::new();
        for layer in &mut self.layers {
            let effective = effective_dt_ns(dt_ns, layer.speed_q16);
            match &layer.source {
                GraphLayerSource::Tree(_) => {
                    layer.time_ns = layer.time_ns.saturating_add(effective);
                }
                GraphLayerSource::StateMachine(name) => {
                    machine_steps.insert(name.clone(), effective);
                }
            }
        }
        let mut reports = Vec::with_capacity(self.machines.len());
        for (name, machine) in &mut self.machines {
            let step = machine_steps.get(name).copied().unwrap_or(dt_ns);
            let report = machine.advance(step);
            reports.push(MachineAdvanceReport {
                machine: name.clone(),
                report,
            });
        }
        GraphAdvanceReport { machines: reports }
    }

    /// Samples the blended pose of all layers with a positive weight.
    ///
    /// Layers are evaluated at their own clocks / machine poses and folded in
    /// layer order with normalized Q16 weights (the same left-associative
    /// fold as [`crate::AnimationLayerStack`]). Zero-weight layers are
    /// skipped. Returns an empty pose when no layer has a positive weight.
    pub fn sample(&self) -> Result<ClipPose, AnimError> {
        let mut weighted: Vec<(f64, ClipPose)> = Vec::new();
        for layer in &self.layers {
            if layer.weight_q16 <= 0 {
                continue;
            }
            let pose = match &layer.source {
                GraphLayerSource::Tree(tree) => {
                    let context = BlendContext {
                        clips: &self.clips,
                        parameters: &self.parameters,
                        time_ns: layer.time_ns,
                    };
                    tree.sample(&context)?
                }
                GraphLayerSource::StateMachine(name) => {
                    let Some(machine) = self.machines.get(name) else {
                        return Err(AnimError::UnknownStateMachine(name.clone()));
                    };
                    machine.current_pose()?
                }
            };
            weighted.push((f64::from(layer.weight_q16), pose));
        }
        blend_weighted_poses(&weighted)
    }

    /// Samples the blended pose and applies it to `scene` atomically through
    /// [`crate::apply_pose`]. Sampling errors leave the scene untouched and
    /// scene write errors restore the scene verbatim.
    pub fn apply(&self, scene: &mut Scene) -> Result<ApplyReport, AnimError> {
        let pose = self.sample()?;
        apply_pose(scene, &pose)
    }

    /// Looks up the running state machine named `name`.
    #[must_use]
    pub fn machine(&self, name: &str) -> Option<&AnimationStateMachine> {
        self.machines.get(name)
    }

    /// Mutable access to the running state machine named `name`.
    pub fn machine_mut(&mut self, name: &str) -> Option<&mut AnimationStateMachine> {
        self.machines.get_mut(name)
    }

    /// Names of all running state machines in ascending order.
    #[must_use]
    pub fn machine_names(&self) -> Vec<&str> {
        self.machines.keys().map(String::as_str).collect()
    }

    /// The layer parameter map (used by tree layers).
    #[must_use]
    pub fn parameters(&self) -> &BTreeMap<String, ParameterValue> {
        &self.parameters
    }

    /// Looks up a layer parameter value.
    #[must_use]
    pub fn parameter(&self, name: &str) -> Option<ParameterValue> {
        self.parameters.get(name).copied()
    }

    /// Sets a parameter on the layer parameter map and on every state
    /// machine, atomically.
    ///
    /// All name, type and limit checks run before any mutation; a parameter
    /// that already exists with a different type in the layer parameter map
    /// or in any machine makes the call fail with
    /// [`AnimError::InvalidParameter`] and leave everything unchanged.
    pub fn set_parameter(&mut self, name: &str, value: ParameterValue) -> Result<(), AnimError> {
        validate_name("parameter name", name)?;
        let value = validate_parameter_value(name, value)?;
        if let Some(existing) = self.parameters.get(name) {
            if existing.kind() != value.kind() {
                return Err(AnimError::InvalidParameter {
                    name: name.to_owned(),
                    reason: format!(
                        "parameter is {}, cannot set {}",
                        existing.kind(),
                        value.kind()
                    ),
                });
            }
        } else if self.parameters.len() >= MAX_PARAMETERS {
            return Err(AnimError::LimitExceeded {
                what: "parameters",
                limit: MAX_PARAMETERS,
                actual: self.parameters.len() + 1,
            });
        }
        for machine in self.machines.values() {
            if let Some(existing) = machine.parameter(name) {
                if existing.kind() != value.kind() {
                    return Err(AnimError::InvalidParameter {
                        name: name.to_owned(),
                        reason: format!(
                            "parameter is {}, cannot set {}",
                            existing.kind(),
                            value.kind()
                        ),
                    });
                }
            } else if machine.parameters().len() >= MAX_PARAMETERS {
                return Err(AnimError::LimitExceeded {
                    what: "parameters",
                    limit: MAX_PARAMETERS,
                    actual: machine.parameters().len() + 1,
                });
            }
        }
        self.parameters.insert(name.to_owned(), value);
        for machine in self.machines.values_mut() {
            machine.set_parameter(name, value)?;
        }
        Ok(())
    }

    /// Sets a `Bool` parameter on the layer map and every machine (see
    /// [`Self::set_parameter`]).
    pub fn set_bool(&mut self, name: &str, value: bool) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Bool(value))
    }

    /// Sets a `Float` parameter on the layer map and every machine (see
    /// [`Self::set_parameter`]).
    pub fn set_float(&mut self, name: &str, value: f64) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Float(value))
    }

    /// Sets a parameter on one state machine only.
    ///
    /// # Errors
    ///
    /// [`AnimError::UnknownStateMachine`] for a missing machine, otherwise
    /// the [`AnimationStateMachine::set_parameter`] errors.
    pub fn set_machine_parameter(
        &mut self,
        machine: &str,
        name: &str,
        value: ParameterValue,
    ) -> Result<(), AnimError> {
        let Some(target) = self.machines.get_mut(machine) else {
            return Err(AnimError::UnknownStateMachine(machine.to_owned()));
        };
        target.set_parameter(name, value)
    }

    /// Sets a `Bool` parameter on one state machine (see
    /// [`Self::set_machine_parameter`]).
    pub fn set_machine_bool(
        &mut self,
        machine: &str,
        name: &str,
        value: bool,
    ) -> Result<(), AnimError> {
        self.set_machine_parameter(machine, name, ParameterValue::Bool(value))
    }

    /// Sets a `Float` parameter on one state machine (see
    /// [`Self::set_machine_parameter`]).
    pub fn set_machine_float(
        &mut self,
        machine: &str,
        name: &str,
        value: f64,
    ) -> Result<(), AnimError> {
        self.set_machine_parameter(machine, name, ParameterValue::Float(value))
    }

    /// Arms a trigger on every state machine, atomically.
    ///
    /// All name and pending-trigger limit checks run before any mutation.
    pub fn trigger(&mut self, name: &str) -> Result<(), AnimError> {
        validate_name("trigger name", name)?;
        for machine in self.machines.values() {
            if !machine.is_trigger_set(name) && machine.pending_triggers().len() >= MAX_TRIGGERS {
                return Err(AnimError::LimitExceeded {
                    what: "triggers",
                    limit: MAX_TRIGGERS,
                    actual: machine.pending_triggers().len() + 1,
                });
            }
        }
        for machine in self.machines.values_mut() {
            machine.trigger(name)?;
        }
        Ok(())
    }

    /// Arms a trigger on one state machine only.
    ///
    /// # Errors
    ///
    /// [`AnimError::UnknownStateMachine`] for a missing machine, otherwise
    /// the [`AnimationStateMachine::trigger`] errors.
    pub fn trigger_machine(&mut self, machine: &str, trigger: &str) -> Result<(), AnimError> {
        let Some(target) = self.machines.get_mut(machine) else {
            return Err(AnimError::UnknownStateMachine(machine.to_owned()));
        };
        target.trigger(trigger)
    }

    /// Layer names in registration order.
    #[must_use]
    pub fn layer_names(&self) -> Vec<&str> {
        self.layers
            .iter()
            .map(|layer| layer.name.as_str())
            .collect()
    }

    /// Current weight of the layer named `name`.
    #[must_use]
    pub fn layer_weight(&self, name: &str) -> Option<i32> {
        self.layers
            .iter()
            .find(|layer| layer.name == name)
            .map(|layer| layer.weight_q16)
    }

    /// Updates the weight of the layer named `name` at run time.
    pub fn set_layer_weight(&mut self, name: &str, weight_q16: i32) -> Result<(), AnimError> {
        let Some(layer) = self.layers.iter_mut().find(|layer| layer.name == name) else {
            return Err(AnimError::UnknownLayer(name.to_owned()));
        };
        if weight_q16 < 0 {
            return Err(AnimError::InvalidLayer {
                name: name.to_owned(),
                reason: format!("weight_q16 must be non-negative, got {weight_q16}"),
            });
        }
        layer.weight_q16 = weight_q16;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Text codec
// ---------------------------------------------------------------------------

fn encode_graph_tree(tree: &BlendTree, out: &mut String) {
    match tree {
        BlendTree::Clip { clip, loop_mode } => {
            out.push_str("tree clip ");
            push_escaped_string(clip, out);
            let _ = writeln!(out, " {}", loop_mode.token());
        }
        BlendTree::Blend { children } => {
            let _ = writeln!(out, "tree blend {}", children.len());
            for child in children {
                let _ = writeln!(out, "child {}", child.weight_q16);
                encode_graph_tree(&child.tree, out);
            }
        }
        BlendTree::Blend1D { parameter, points } => {
            out.push_str("tree blend1d ");
            push_escaped_string(parameter, out);
            let _ = writeln!(out, " {}", points.len());
            for point in points {
                let _ = writeln!(out, "point {}", canonical_f64(point.at));
                encode_graph_tree(&point.tree, out);
            }
        }
        BlendTree::Blend2D {
            x_parameter,
            y_parameter,
            points,
        } => {
            out.push_str("tree blend2d ");
            push_escaped_string(x_parameter, out);
            out.push(' ');
            push_escaped_string(y_parameter, out);
            let _ = writeln!(out, " {}", points.len());
            for point in points {
                let _ = writeln!(
                    out,
                    "point2d {} {}",
                    canonical_f64(point.x),
                    canonical_f64(point.y)
                );
                encode_graph_tree(&point.tree, out);
            }
        }
    }
}

fn parse_graph_tree(
    lines: &[&str],
    index: &mut usize,
    depth: usize,
    nodes: &mut usize,
) -> Result<BlendTree, AnimError> {
    if *index >= lines.len() {
        return Err(parse_error(
            lines.len().max(1),
            "unexpected end of document while reading a blend tree",
        ));
    }
    let line_no = *index + 1;
    let tokens = split_tokens(lines[*index], line_no)?;
    if tokens.len() < 2 || tokens[0] != "tree" {
        return Err(parse_error(line_no, "expected `tree <kind> ...`"));
    }
    if depth > MAX_BLEND_DEPTH {
        return Err(parse_error(
            line_no,
            format!("blend tree depth exceeds the limit of {MAX_BLEND_DEPTH}"),
        ));
    }
    *nodes += 1;
    if *nodes > MAX_BLEND_NODES {
        return Err(parse_error(
            line_no,
            format!("blend tree node count exceeds the limit of {MAX_BLEND_NODES}"),
        ));
    }
    let kind = tokens[1];
    *index += 1;
    match kind {
        "clip" => {
            if tokens.len() != 4 {
                return Err(parse_error(line_no, "tree clip needs `\"<clip>\" <loop>`"));
            }
            let clip = parse_name_token(tokens[2], line_no, "clip name")?;
            let loop_mode = parse_loop_mode_token(tokens[3], line_no)?;
            Ok(BlendTree::Clip { clip, loop_mode })
        }
        "blend" => {
            if tokens.len() != 3 {
                return Err(parse_error(line_no, "tree blend needs `<child_count>`"));
            }
            let count = parse_canonical_bounded_u64(
                tokens[2],
                line_no,
                "child count",
                MAX_BLEND_CHILDREN as u64,
            )? as usize;
            if count < 2 {
                return Err(parse_error(line_no, "tree blend needs at least 2 children"));
            }
            let mut children = Vec::with_capacity(count);
            for _ in 0..count {
                let (child_line, child_tokens) = take_tokens_line(lines, index)?;
                if child_tokens.len() != 2 || child_tokens[0] != "child" {
                    return Err(parse_error(child_line, "expected `child <weight_q16>`"));
                }
                let weight_q16 = parse_canonical_i32(child_tokens[1], child_line, "weight_q16")?;
                if weight_q16 < 0 {
                    return Err(parse_error(
                        child_line,
                        format!("blend child weight_q16 must be non-negative, got {weight_q16}"),
                    ));
                }
                let tree = parse_graph_tree(lines, index, depth + 1, nodes)?;
                children.push(BlendChild::new(weight_q16, tree));
            }
            Ok(BlendTree::Blend { children })
        }
        "blend1d" => {
            if tokens.len() != 4 {
                return Err(parse_error(
                    line_no,
                    "tree blend1d needs `\"<parameter>\" <point_count>`",
                ));
            }
            let parameter = parse_name_token(tokens[2], line_no, "parameter name")?;
            let count = parse_canonical_bounded_u64(
                tokens[3],
                line_no,
                "point count",
                MAX_BLEND_POINTS as u64,
            )? as usize;
            if count == 0 {
                return Err(parse_error(
                    line_no,
                    "tree blend1d needs at least one point",
                ));
            }
            let mut points = Vec::with_capacity(count);
            for _ in 0..count {
                let (point_line, point_tokens) = take_tokens_line(lines, index)?;
                if point_tokens.len() != 2 || point_tokens[0] != "point" {
                    return Err(parse_error(point_line, "expected `point <at>`"));
                }
                let at = parse_canonical_f64(point_tokens[1], point_line, "point value")?;
                let tree = parse_graph_tree(lines, index, depth + 1, nodes)?;
                points.push(BlendPoint::new(at, tree));
            }
            Ok(BlendTree::Blend1D { parameter, points })
        }
        "blend2d" => {
            if tokens.len() != 5 {
                return Err(parse_error(
                    line_no,
                    "tree blend2d needs `\"<x_parameter>\" \"<y_parameter>\" <point_count>`",
                ));
            }
            let x_parameter = parse_name_token(tokens[2], line_no, "parameter name")?;
            let y_parameter = parse_name_token(tokens[3], line_no, "parameter name")?;
            let count = parse_canonical_bounded_u64(
                tokens[4],
                line_no,
                "point count",
                MAX_BLEND_2D_POINTS as u64,
            )? as usize;
            if count == 0 {
                return Err(parse_error(
                    line_no,
                    "tree blend2d needs at least one point",
                ));
            }
            let mut points = Vec::with_capacity(count);
            for _ in 0..count {
                let (point_line, point_tokens) = take_tokens_line(lines, index)?;
                if point_tokens.len() != 3 || point_tokens[0] != "point2d" {
                    return Err(parse_error(point_line, "expected `point2d <x> <y>`"));
                }
                let x = parse_canonical_f64(point_tokens[1], point_line, "point x")?;
                let y = parse_canonical_f64(point_tokens[2], point_line, "point y")?;
                let tree = parse_graph_tree(lines, index, depth + 1, nodes)?;
                points.push(BlendPoint2D::new(x, y, tree));
            }
            Ok(BlendTree::Blend2D {
                x_parameter,
                y_parameter,
                points,
            })
        }
        other => Err(parse_error(
            line_no,
            format!("unknown tree node kind {other:?}"),
        )),
    }
}

impl AnimationGraph {
    /// Serializes the graph deterministically as `trit-anim-graph 1` text.
    ///
    /// Clips, parameters and state machines are written in ascending name
    /// order and layers in registration order; the output always ends with a
    /// newline. This method cannot fail; use [`AnimationGraph::try_to_text`]
    /// to enforce [`MAX_GRAPH_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(GRAPH_HEADER);
        out.push('\n');
        for clip in self.clips.values() {
            out.push_str("clip_begin\n");
            out.push_str(&clip.to_text());
            out.push_str("clip_end\n");
        }
        for (name, value) in &self.parameters {
            encode_parameter_line(name, *value, &mut out);
        }
        for layer in &self.layers {
            out.push_str("layer ");
            push_escaped_string(&layer.name, &mut out);
            let _ = write!(out, " {} {} ", layer.weight_q16, layer.speed_q16);
            match &layer.source {
                GraphLayerSource::Tree(tree) => {
                    out.push_str("tree\n");
                    encode_graph_tree(tree, &mut out);
                }
                GraphLayerSource::StateMachine(machine) => {
                    out.push_str("machine ");
                    push_escaped_string(machine, &mut out);
                    out.push('\n');
                }
            }
        }
        for (name, definition) in &self.state_machines {
            out.push_str("machine ");
            push_escaped_string(name, &mut out);
            out.push('\n');
            encode_machine_def_body(definition, &mut out);
            out.push_str("end\n");
        }
        out
    }

    /// Like [`AnimationGraph::to_text`], but rejects output larger than
    /// [`MAX_GRAPH_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, AnimError> {
        let text = self.to_text();
        if text.len() > MAX_GRAPH_TEXT_BYTES {
            return Err(AnimError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_GRAPH_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses `trit-anim-graph 1` text strictly.
    ///
    /// See the module documentation for the grammar and every checked rule.
    /// Failures report a 1-based line number, or `0` for the final
    /// cross-reference validation, and never return a partial graph.
    pub fn from_text(text: &str) -> Result<AnimationGraph, AnimError> {
        let lines = document_lines_with_limit(text, MAX_GRAPH_TEXT_BYTES)?;
        if lines.first().copied() != Some(GRAPH_HEADER) {
            return Err(parse_error(1, format!("expected header {GRAPH_HEADER:?}")));
        }
        let mut graph = AnimationGraph::new();
        let mut index = 1usize;

        // Clips.
        while lines.get(index).copied() == Some("clip_begin") {
            let begin_line = index + 1;
            let clip = parse_clip_block(&lines, &mut index)?;
            if graph.clips.len() >= MAX_GRAPH_CLIPS {
                return Err(parse_error(
                    begin_line,
                    format!("clip count exceeds the limit of {MAX_GRAPH_CLIPS}"),
                ));
            }
            if let Some(previous) = graph.clips.keys().next_back() {
                if clip.name() <= previous.as_str() {
                    return Err(parse_error(
                        begin_line,
                        "clips must be written in strictly ascending name order",
                    ));
                }
            }
            graph.clips.insert(clip.name().to_owned(), clip);
        }

        // Parameters.
        while let Some(line) = lines.get(index).copied() {
            if !line.starts_with("parameter ") {
                break;
            }
            let line_no = index + 1;
            let (name, value) = parse_parameter_line(line, line_no)?;
            if graph.parameters.len() >= MAX_PARAMETERS {
                return Err(parse_error(
                    line_no,
                    format!("parameter count exceeds the limit of {MAX_PARAMETERS}"),
                ));
            }
            if let Some(previous) = graph.parameters.keys().next_back() {
                if name <= *previous {
                    return Err(parse_error(
                        line_no,
                        "parameters must be written in strictly ascending name order",
                    ));
                }
            }
            graph.parameters.insert(name, value);
            index += 1;
        }

        // Layers.
        while let Some(line) = lines.get(index).copied() {
            if !line.starts_with("layer ") {
                break;
            }
            let layer_line = index + 1;
            let tokens = split_tokens(line, layer_line)?;
            if tokens.len() != 5 && tokens.len() != 6 {
                return Err(parse_error(
                    layer_line,
                    "layer line needs `layer \"<name>\" <weight_q16> <speed_q16> tree|machine ...`",
                ));
            }
            if tokens.first().copied() != Some("layer") {
                return Err(parse_error(layer_line, "expected `layer`"));
            }
            let name = parse_name_token(tokens[1], layer_line, "layer name")?;
            let weight_q16 = parse_canonical_i32(tokens[2], layer_line, "weight_q16")?;
            let speed_q16 = parse_canonical_i32(tokens[3], layer_line, "speed_q16")?;
            index += 1;
            let source = match tokens[4] {
                "tree" => {
                    if tokens.len() != 5 {
                        return Err(parse_error(
                            layer_line,
                            "tree layer line has trailing tokens",
                        ));
                    }
                    let mut nodes = 0usize;
                    let tree = parse_graph_tree(&lines, &mut index, 1, &mut nodes)?;
                    tree.validate()
                        .map_err(|error| parse_error(layer_line, error.to_string()))?;
                    GraphLayerSource::Tree(tree)
                }
                "machine" => {
                    if tokens.len() != 6 {
                        return Err(parse_error(
                            layer_line,
                            "machine layer line needs `machine \"<machine name>\"`",
                        ));
                    }
                    let machine = parse_name_token(tokens[5], layer_line, "state machine name")?;
                    GraphLayerSource::StateMachine(machine)
                }
                other => {
                    return Err(parse_error(
                        layer_line,
                        format!("unknown layer source {other:?} (expected tree or machine)"),
                    ));
                }
            };
            graph
                .add_layer(AnimationGraphLayer {
                    name,
                    weight_q16,
                    speed_q16,
                    source,
                })
                .map_err(|error| parse_error(layer_line, error.to_string()))?;
        }

        // State machines.
        let mut last_machine: Option<String> = None;
        while index < lines.len() {
            let block_line = index + 1;
            let line = lines[index];
            if !(line == "machine" || line.starts_with("machine ")) {
                return Err(parse_error(
                    block_line,
                    format!("expected `machine \"<name>\"`, found {line:?}"),
                ));
            }
            let (name, definition) = parse_machine_def_block(&lines, &mut index)?;
            if let Some(previous) = &last_machine {
                if name <= *previous {
                    return Err(parse_error(
                        block_line,
                        "state machines must be written in strictly ascending name order",
                    ));
                }
            }
            if graph.state_machines.len() >= MAX_GRAPH_MACHINES {
                return Err(parse_error(
                    block_line,
                    format!("state machine count exceeds the limit of {MAX_GRAPH_MACHINES}"),
                ));
            }
            last_machine = Some(name.clone());
            graph
                .add_state_machine(&name, definition)
                .map_err(|error| parse_error(block_line, error.to_string()))?;
        }

        graph
            .validate()
            .map_err(|error| parse_error(0, error.to_string()))?;
        Ok(graph)
    }
}
