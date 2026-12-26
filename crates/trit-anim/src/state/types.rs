//! State-machine constants, parameter/state/transition records and the `AnimationStateMachine` struct.
//!
//! Split out of `state.rs` in round 107; same code, own module.

use super::*;

/// Maximum number of states in one state machine.
pub const MAX_STATES: usize = 256;

/// Maximum number of transitions in one state machine.
pub const MAX_TRANSITIONS: usize = 1024;

/// Maximum number of distinct parameters in one state machine or layer stack.
pub const MAX_PARAMETERS: usize = 256;

/// Maximum number of simultaneously pending triggers.
pub const MAX_TRIGGERS: usize = 256;

/// Maximum number of conditions on one transition.
pub const MAX_CONDITIONS_PER_TRANSITION: usize = 32;

/// A typed state-machine parameter value.
///
/// `Float` values must be finite; [`AnimationStateMachine::set_parameter`]
/// (and the layer-stack equivalent) rejects non-finite floats. Equality treats
/// `-0.0` and `+0.0` as equal (the setters canonicalize `-0.0` to `+0.0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParameterValue {
    /// Boolean parameter.
    Bool(bool),
    /// Finite 64-bit float parameter.
    Float(f64),
}

impl ParameterValue {
    /// Short variant name (`bool` or `float`) for diagnostics.
    #[must_use]
    pub fn kind(self) -> &'static str {
        match self {
            Self::Bool(_) => "bool",
            Self::Float(_) => "float",
        }
    }

    /// The boolean value, if this is `Bool`.
    #[must_use]
    pub fn as_bool(self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(value),
            _ => None,
        }
    }

    /// The float value, if this is `Float`.
    #[must_use]
    pub fn as_f64(self) -> Option<f64> {
        match self {
            Self::Float(value) => Some(value),
            _ => None,
        }
    }
}

/// Validates a parameter value and canonicalizes `-0.0` to `+0.0`.
pub(crate) fn validate_parameter_value(
    name: &str,
    value: ParameterValue,
) -> Result<ParameterValue, AnimError> {
    match value {
        ParameterValue::Bool(flag) => Ok(ParameterValue::Bool(flag)),
        ParameterValue::Float(number) => {
            if number.is_finite() {
                Ok(ParameterValue::Float(if number == 0.0 {
                    0.0
                } else {
                    number
                }))
            } else {
                Err(AnimError::InvalidParameter {
                    name: name.to_owned(),
                    reason: format!("float {number} must be finite"),
                })
            }
        }
    }
}

/// The definition of one state: the clip it plays, how it loops and its speed.
///
/// `speed_q16` is a Q16 time scale (`1.0 == 65536`, see [`DEFAULT_SPEED_Q16`])
/// and must be strictly positive; [`StateDef::new`] uses the default speed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateDef {
    /// State name (1 to 64 bytes, no control characters).
    pub name: String,
    /// Name of the registered clip the state plays.
    pub clip: String,
    /// How the clip loops while the state is active.
    pub loop_mode: LoopMode,
    /// Time scale in Q16; strictly positive.
    pub speed_q16: i32,
}

impl StateDef {
    /// Builds a state definition with the default playback speed
    /// ([`DEFAULT_SPEED_Q16`]).
    #[must_use]
    pub fn new(name: impl Into<String>, clip: impl Into<String>, loop_mode: LoopMode) -> Self {
        Self {
            name: name.into(),
            clip: clip.into(),
            loop_mode,
            speed_q16: DEFAULT_SPEED_Q16,
        }
    }

    /// Returns this definition with a different `speed_q16`.
    #[must_use]
    pub fn with_speed_q16(mut self, speed_q16: i32) -> Self {
        self.speed_q16 = speed_q16;
        self
    }
}

/// Which states a transition can leave from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StateSelector {
    /// Only from the named state.
    State(String),
    /// From any state (except the transition's own target, because self
    /// transitions are never taken).
    Any,
}

impl StateSelector {
    /// Convenience constructor for [`StateSelector::State`].
    #[must_use]
    pub fn state(name: impl Into<String>) -> Self {
        Self::State(name.into())
    }

    /// Whether this selector matches `state`.
    #[must_use]
    pub fn matches(&self, state: &str) -> bool {
        match self {
            Self::State(name) => name == state,
            Self::Any => true,
        }
    }
}

/// How the conditions of one transition are combined.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransitionLogic {
    /// Every condition must hold.
    All,
    /// At least one condition must hold.
    Any,
}

/// One condition of a transition.
///
/// Parameter names follow the shared name rule (1 to 64 bytes, no control
/// characters). Float constants must be finite; `InRange` bounds are
/// inclusive and require `min <= max`; `ExitTime` thresholds are per-mille in
/// `0..=1000`. Conditions on parameters that are unset or hold another type
/// evaluate to `false`.
#[derive(Clone, Debug, PartialEq)]
pub enum TransitionCondition {
    /// A `Bool` parameter equals `expected`.
    Bool {
        /// Parameter name.
        parameter: String,
        /// Required value.
        expected: bool,
    },
    /// A `Float` parameter is strictly greater than `value`.
    FloatGreater {
        /// Parameter name.
        parameter: String,
        /// Exclusive lower bound.
        value: f64,
    },
    /// A `Float` parameter is strictly less than `value`.
    FloatLess {
        /// Parameter name.
        parameter: String,
        /// Exclusive upper bound.
        value: f64,
    },
    /// A `Float` parameter is greater than or equal to `value`.
    FloatGreaterOrEqual {
        /// Parameter name.
        parameter: String,
        /// Inclusive lower bound.
        value: f64,
    },
    /// A `Float` parameter is less than or equal to `value`.
    FloatLessOrEqual {
        /// Parameter name.
        parameter: String,
        /// Inclusive upper bound.
        value: f64,
    },
    /// A `Float` parameter lies in `[min, max]` (both bounds inclusive).
    FloatInRange {
        /// Parameter name.
        parameter: String,
        /// Inclusive lower bound.
        min: f64,
        /// Inclusive upper bound.
        max: f64,
    },
    /// The named one-shot trigger is pending.
    Trigger {
        /// Trigger name.
        parameter: String,
    },
    /// Normalized progress of the current state reached `threshold_permille`
    /// (in `0..=1000`; see the module documentation for the per-loop-mode
    /// meaning of progress).
    ExitTime {
        /// Progress threshold in per-mille (`0..=1000`).
        threshold_permille: u16,
    },
}

/// Stable identifier of a registered transition.
///
/// Identifiers are handed out in ascending order starting at `0` and are never
/// reused, even after [`AnimationStateMachine::remove_transition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransitionId(pub(super) u64);

impl TransitionId {
    /// The underlying numeric identifier.
    #[must_use]
    pub fn raw(self) -> u64 {
        self.0
    }

    /// Rebuilds an identifier from its raw value (used by the text codecs
    /// after validating id ordering).
    pub(crate) const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

impl fmt::Display for TransitionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "transition-{}", self.0)
    }
}

/// A registered transition.
#[derive(Clone, Debug, PartialEq)]
pub struct TransitionDef {
    /// Stable identifier.
    pub id: TransitionId,
    /// Source selector (`State(name)` or `Any`).
    pub from: StateSelector,
    /// Target state name.
    pub to: String,
    /// Non-empty list of conditions (at most
    /// [`MAX_CONDITIONS_PER_TRANSITION`]).
    pub conditions: Vec<TransitionCondition>,
    /// How `conditions` are combined.
    pub logic: TransitionLogic,
    /// Crossfade duration in real nanoseconds; `0` switches immediately.
    pub fade_ns: u64,
}

/// What one [`AnimationStateMachine::advance`] call did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateAdvanceReport {
    /// State that is current after this advance (`None` when the machine has
    /// no state).
    pub current_state: Option<String>,
    /// State that was left by a transition during *this* advance; `None` when
    /// no transition happened in this call.
    pub previous_state: Option<String>,
    /// Whether a transition fired during this advance.
    pub transitioned: bool,
    /// Whether a crossfade completed during this advance (mirrors
    /// [`crate::AdvanceReport::transition_finished`]). A transition with
    /// `fade_ns == 0` sets `transitioned` but not `transition_finished`.
    pub transition_finished: bool,
    /// Markers fired by the active clip during this advance, in firing order
    /// (the pre-transition clip if a transition fired in the same call).
    pub fired_markers: Vec<FiredMarker>,
}

/// A deterministic animation state machine over an internal
/// [`AnimationPlayer`].
///
/// See the module documentation for the state, transition and condition
/// semantics. Clips are registered with [`AnimationStateMachine::add_clip`]
/// (same-name replacement semantics as the player: the previous clip is
/// returned, registered states resolve clips by name when they are entered,
/// and already playing layers keep their snapshot until replaced).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnimationStateMachine {
    pub(super) player: AnimationPlayer,
    pub(super) states: BTreeMap<String, StateDef>,
    pub(super) transitions: Vec<TransitionDef>,
    pub(super) next_transition_id: u64,
    pub(super) parameters: BTreeMap<String, ParameterValue>,
    pub(super) triggers: BTreeSet<String>,
    pub(super) current: Option<String>,
    pub(super) previous: Option<String>,
    /// Duration of the clip snapshot owned by the active player layer, captured
    /// when the layer was started. `ExitTime` uses this instead of re-reading
    /// the registry so replacing a clip mid-state cannot change progress.
    pub(super) active_duration_ns: u64,
    pub(super) last_fired_markers: Vec<FiredMarker>,
}
