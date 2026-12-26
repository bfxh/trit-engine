//! `StateMachineDef`, restore records and condition evaluation helpers.
//!
//! Split out of `state.rs` in round 107; same code, own module.

use super::*;

/// Parts needed to rebuild an [`AnimationStateMachine`] from parsed text.
pub(crate) struct StateMachineRestore {
    pub(crate) player: AnimationPlayer,
    pub(crate) states: BTreeMap<String, StateDef>,
    pub(crate) transitions: Vec<TransitionDef>,
    pub(crate) next_transition_id: u64,
    pub(crate) parameters: BTreeMap<String, ParameterValue>,
    pub(crate) triggers: BTreeSet<String>,
    pub(crate) current: Option<String>,
    pub(crate) previous: Option<String>,
    pub(crate) active_duration_ns: u64,
    pub(crate) last_fired_markers: Vec<FiredMarker>,
}

/// A state machine definition without clips, parameters or runtime state.
///
/// This is the editable, serializable description used by
/// [`crate::AnimationGraph`]: named states referencing clips by name (resolved
/// against a clip registry when validated or instantiated), ordered
/// conditional transitions with stable ids and an explicit initial state.
/// Parameters and triggers are not stored here — transition conditions refer
/// to parameter names that the graph declares with default values.
///
/// The first state added to an empty definition automatically becomes the
/// initial state; [`StateMachineDef::set_initial_state`] changes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StateMachineDef {
    pub(super) states: BTreeMap<String, StateDef>,
    pub(super) transitions: Vec<TransitionDef>,
    pub(super) next_transition_id: u64,
    pub(super) initial_state: Option<String>,
}

impl StateMachineDef {
    /// Creates an empty definition with no states or transitions.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a state definition.
    ///
    /// # Validation
    ///
    /// - `name`: shared name rule, not already registered
    ///   ([`AnimError::InvalidName`], [`AnimError::DuplicateState`]).
    /// - `clip`: shared name rule for a clip name; clip existence is checked
    ///   against a graph's clip registry, not here.
    /// - `speed_q16`: strictly positive ([`AnimError::InvalidSpeed`]).
    /// - At most [`MAX_STATES`] states ([`AnimError::LimitExceeded`]).
    ///
    /// The first state added becomes the initial state.
    pub fn add_state(
        &mut self,
        name: &str,
        clip: &str,
        loop_mode: LoopMode,
        speed_q16: i32,
    ) -> Result<(), AnimError> {
        validate_name("state name", name)?;
        if self.states.contains_key(name) {
            return Err(AnimError::DuplicateState(name.to_owned()));
        }
        if speed_q16 <= 0 {
            return Err(AnimError::InvalidSpeed(speed_q16));
        }
        validate_name("clip name", clip)?;
        if self.states.len() >= MAX_STATES {
            return Err(AnimError::LimitExceeded {
                what: "states",
                limit: MAX_STATES,
                actual: self.states.len() + 1,
            });
        }
        self.states.insert(
            name.to_owned(),
            StateDef {
                name: name.to_owned(),
                clip: clip.to_owned(),
                loop_mode,
                speed_q16,
            },
        );
        if self.initial_state.is_none() {
            self.initial_state = Some(name.to_owned());
        }
        Ok(())
    }

    /// Looks up a state definition by name.
    #[must_use]
    pub fn state(&self, name: &str) -> Option<&StateDef> {
        self.states.get(name)
    }

    /// State definitions in ascending name order.
    pub fn states(&self) -> impl Iterator<Item = &StateDef> {
        self.states.values()
    }

    /// Registered state names in ascending order.
    #[must_use]
    pub fn state_names(&self) -> Vec<&str> {
        self.states.keys().map(String::as_str).collect()
    }

    /// Number of registered states.
    #[must_use]
    pub fn state_count(&self) -> usize {
        self.states.len()
    }

    /// The state started when the definition is instantiated, if any.
    #[must_use]
    pub fn initial_state(&self) -> Option<&str> {
        self.initial_state.as_deref()
    }

    /// Sets the initial state.
    ///
    /// # Errors
    ///
    /// Returns [`AnimError::UnknownState`] when `name` is not registered.
    pub fn set_initial_state(&mut self, name: &str) -> Result<(), AnimError> {
        if !self.states.contains_key(name) {
            return Err(AnimError::UnknownState(name.to_owned()));
        }
        self.initial_state = Some(name.to_owned());
        Ok(())
    }

    /// Registers a transition evaluated after all previously registered
    /// transitions. Validation matches
    /// [`AnimationStateMachine::add_transition`].
    pub fn add_transition(
        &mut self,
        from: StateSelector,
        to: impl Into<String>,
        conditions: Vec<TransitionCondition>,
        logic: TransitionLogic,
        fade_ns: u64,
    ) -> Result<TransitionId, AnimError> {
        let to = to.into();
        validate_transition_parts(&from, &to, &conditions, &self.states)?;
        if self.transitions.len() >= MAX_TRANSITIONS {
            return Err(AnimError::LimitExceeded {
                what: "transitions",
                limit: MAX_TRANSITIONS,
                actual: self.transitions.len() + 1,
            });
        }
        let id = TransitionId(self.next_transition_id);
        self.next_transition_id += 1;
        self.transitions.push(TransitionDef {
            id,
            from,
            to,
            conditions,
            logic,
            fade_ns,
        });
        Ok(id)
    }

    /// Removes the transition with the given id, returning whether it existed.
    /// Identifiers are never reused.
    pub fn remove_transition(&mut self, id: TransitionId) -> bool {
        let Some(index) = self
            .transitions
            .iter()
            .position(|transition| transition.id == id)
        else {
            return false;
        };
        self.transitions.remove(index);
        true
    }

    /// Registered transitions in registration order.
    #[must_use]
    pub fn transitions(&self) -> &[TransitionDef] {
        &self.transitions
    }

    /// Looks up a registered transition by id.
    #[must_use]
    pub fn transition(&self, id: TransitionId) -> Option<&TransitionDef> {
        self.transitions
            .iter()
            .find(|transition| transition.id == id)
    }

    /// The next transition identifier that would be assigned.
    pub(crate) fn next_transition_id_raw(&self) -> u64 {
        self.next_transition_id
    }

    /// Rebuilds a definition from validated parts and checks every structural
    /// rule.
    pub(crate) fn from_parts(
        states: BTreeMap<String, StateDef>,
        transitions: Vec<TransitionDef>,
        next_transition_id: u64,
        initial_state: Option<String>,
    ) -> Result<Self, AnimError> {
        let definition = Self {
            states,
            transitions,
            next_transition_id,
            initial_state,
        };
        definition.validate_structure()?;
        Ok(definition)
    }

    /// Re-checks every structural rule of the definition: state names,
    /// speeds, clip-name syntax, transition ids (strictly ascending and below
    /// `next_transition_id`), transition sources/targets/conditions and the
    /// initial state.
    ///
    /// Clip existence and parameter declarations are graph-level checks and
    /// are not performed here.
    pub fn validate_structure(&self) -> Result<(), AnimError> {
        if self.states.len() > MAX_STATES {
            return Err(AnimError::LimitExceeded {
                what: "states",
                limit: MAX_STATES,
                actual: self.states.len(),
            });
        }
        for (name, state) in &self.states {
            validate_name("state name", name)?;
            if name != &state.name {
                return Err(AnimError::InvalidStateMachine(format!(
                    "state map key {name:?} does not match state name {:?}",
                    state.name
                )));
            }
            validate_name("clip name", &state.clip)?;
            if state.speed_q16 <= 0 {
                return Err(AnimError::InvalidSpeed(state.speed_q16));
            }
        }
        if self.transitions.len() > MAX_TRANSITIONS {
            return Err(AnimError::LimitExceeded {
                what: "transitions",
                limit: MAX_TRANSITIONS,
                actual: self.transitions.len(),
            });
        }
        let mut previous_id: Option<u64> = None;
        for transition in &self.transitions {
            let raw = transition.id.raw();
            if raw >= self.next_transition_id {
                return Err(AnimError::InvalidStateMachine(format!(
                    "transition id {raw} must be below next_transition_id {}",
                    self.next_transition_id
                )));
            }
            if let Some(previous) = previous_id {
                if raw <= previous {
                    return Err(AnimError::InvalidStateMachine(format!(
                        "transition ids must be strictly ascending, found {previous} followed by {raw}"
                    )));
                }
            }
            previous_id = Some(raw);
            validate_transition_parts(
                &transition.from,
                &transition.to,
                &transition.conditions,
                &self.states,
            )?;
        }
        match (&self.initial_state, self.states.is_empty()) {
            (None, true) => Ok(()),
            (None, false) => Err(AnimError::InvalidStateMachine(
                "a definition with states requires an initial state".to_owned(),
            )),
            (Some(initial), true) => Err(AnimError::UnknownState(initial.clone())),
            (Some(initial), false) => {
                if self.states.contains_key(initial) {
                    Ok(())
                } else {
                    Err(AnimError::UnknownState(initial.clone()))
                }
            }
        }
    }
}

pub(crate) fn validate_condition(condition: &TransitionCondition) -> Result<(), AnimError> {
    fn finite(value: f64, label: &str) -> Result<(), AnimError> {
        if value.is_finite() {
            Ok(())
        } else {
            Err(AnimError::InvalidTransition(format!(
                "{label} must be finite, got {value}"
            )))
        }
    }
    match condition {
        TransitionCondition::Bool { parameter, .. }
        | TransitionCondition::Trigger { parameter } => validate_name("parameter name", parameter),
        TransitionCondition::FloatGreater { parameter, value }
        | TransitionCondition::FloatLess { parameter, value }
        | TransitionCondition::FloatGreaterOrEqual { parameter, value }
        | TransitionCondition::FloatLessOrEqual { parameter, value } => {
            validate_name("parameter name", parameter)?;
            finite(*value, "comparison value")
        }
        TransitionCondition::FloatInRange {
            parameter,
            min,
            max,
        } => {
            validate_name("parameter name", parameter)?;
            finite(*min, "range minimum")?;
            finite(*max, "range maximum")?;
            if min > max {
                return Err(AnimError::InvalidTransition(format!(
                    "InRange minimum {min} exceeds maximum {max}"
                )));
            }
            Ok(())
        }
        TransitionCondition::ExitTime { threshold_permille } => {
            if *threshold_permille > 1000 {
                Err(AnimError::InvalidTransition(format!(
                    "ExitTime threshold_permille {threshold_permille} exceeds 1000"
                )))
            } else {
                Ok(())
            }
        }
    }
}

pub(super) fn condition_holds(
    condition: &TransitionCondition,
    parameters: &BTreeMap<String, ParameterValue>,
    triggers: &BTreeSet<String>,
    player_state: &PlayerState,
    clip_duration_ns: u64,
) -> bool {
    match condition {
        TransitionCondition::Bool {
            parameter,
            expected,
        } => matches!(
            parameters.get(parameter),
            Some(ParameterValue::Bool(actual)) if actual == expected
        ),
        TransitionCondition::FloatGreater { parameter, value } => matches!(
            parameters.get(parameter),
            Some(ParameterValue::Float(actual)) if *actual > *value
        ),
        TransitionCondition::FloatLess { parameter, value } => matches!(
            parameters.get(parameter),
            Some(ParameterValue::Float(actual)) if *actual < *value
        ),
        TransitionCondition::FloatGreaterOrEqual { parameter, value } => matches!(
            parameters.get(parameter),
            Some(ParameterValue::Float(actual)) if *actual >= *value
        ),
        TransitionCondition::FloatLessOrEqual { parameter, value } => matches!(
            parameters.get(parameter),
            Some(ParameterValue::Float(actual)) if *actual <= *value
        ),
        TransitionCondition::FloatInRange {
            parameter,
            min,
            max,
        } => matches!(
            parameters.get(parameter),
            Some(ParameterValue::Float(actual)) if *actual >= *min && *actual <= *max
        ),
        TransitionCondition::Trigger { parameter } => triggers.contains(parameter),
        TransitionCondition::ExitTime { threshold_permille } => {
            if clip_duration_ns == 0 {
                return false;
            }
            let progress = (u128::from(player_state.clip_time_ns) * 1000
                / u128::from(clip_duration_ns))
            .min(1000) as u16;
            progress >= *threshold_permille
        }
    }
}
