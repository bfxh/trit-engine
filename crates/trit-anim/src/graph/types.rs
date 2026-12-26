//! Graph constants, layer sources, graph layer records and the `AnimationGraph` struct.
//!
//! Split out of `graph.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) clips: BTreeMap<String, AnimationClip>,
    pub(super) layers: Vec<AnimationGraphLayer>,
    pub(super) state_machines: BTreeMap<String, StateMachineDef>,
    pub(super) parameters: BTreeMap<String, ParameterValue>,
}
