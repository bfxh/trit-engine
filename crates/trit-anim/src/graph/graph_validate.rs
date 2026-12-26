//! `AnimationGraph`: validation and instantiation.
//!
//! Split out of `graph.rs` in round 107; same code, own module.

use super::*;

impl AnimationGraph {
    pub(super) fn expect_parameter_type(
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

    pub(super) fn validate_tree_refs(&self, tree: &BlendTree) -> Result<(), AnimError> {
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

    pub(super) fn validate_condition_refs(
        &self,
        condition: &TransitionCondition,
    ) -> Result<(), AnimError> {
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
