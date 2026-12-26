//! Advance reports, running graph state and the `RunningAnimationGraph` impl.
//!
//! Split out of `graph.rs` in round 107; same code, own module.

use super::*;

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
pub(super) struct RunningLayer {
    pub(super) name: String,
    pub(super) weight_q16: i32,
    pub(super) speed_q16: i32,
    pub(super) source: GraphLayerSource,
    pub(super) time_ns: u64,
}

/// A validated, runnable instance of an [`AnimationGraph`].
///
/// Created by [`AnimationGraph::instantiate`]. The instance owns its clip
/// registry copy, layer parameter map, layer clocks and independent
/// [`AnimationStateMachine`] instances, so several running instances of the
/// same graph never share mutable state.
#[derive(Clone, Debug, PartialEq)]
pub struct RunningAnimationGraph {
    pub(super) clips: BTreeMap<String, AnimationClip>,
    pub(super) parameters: BTreeMap<String, ParameterValue>,
    pub(super) layers: Vec<RunningLayer>,
    pub(super) machines: BTreeMap<String, AnimationStateMachine>,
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
