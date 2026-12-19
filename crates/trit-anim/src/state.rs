//! Animation state machine: named states, typed parameters, one-shot triggers,
//! ordered conditional transitions and crossfades on top of
//! [`AnimationPlayer`].
//!
//! # Model
//!
//! An [`AnimationStateMachine`] owns a clip registry (the internal player's
//! registry), named [`StateDef`]s (each referencing a registered clip, a
//! [`LoopMode`] and a positive Q16 speed), typed parameters
//! ([`ParameterValue`]), one-shot triggers, and an ordered list of
//! [`TransitionDef`]s. The first state added to an empty machine starts
//! automatically; later states start only through transitions or
//! [`AnimationStateMachine::start_state`].
//!
//! # Advancing
//!
//! Every [`AnimationStateMachine::advance`] call performs these steps in
//! order:
//!
//! 1. The internal [`AnimationPlayer`] advances by `dt_ns`: the active layer's
//!    clip time moves (scaled by the active state's `speed_q16`), markers of
//!    the active clip fire, and any running crossfade progresses or completes.
//!    A `Once` state that reaches its duration simply stays finished at the
//!    end pose until a transition leaves it.
//! 2. Transitions are evaluated against the post-advance playback state, the
//!    current parameters and the pending trigger set. Transitions are scanned
//!    in registration order; a transition is *eligible* when its source is
//!    [`StateSelector::Any`] or names the current state, and its target is
//!    not the current state (self transitions are never taken — neither
//!    explicit `State(x) -> x` nor `Any -> x` while `x` is current). The first
//!    eligible transition whose conditions hold fires. `Any` and state-specific
//!    transitions compete purely by registration order.
//! 3. When a transition fires, the target state's clip is started from raw
//!    position `0` through [`AnimationPlayer::play`] with the transition's
//!    `fade_ns` (so `fade_ns > 0` crossfades from the outgoing layer). The
//!    old state becomes the previous state, and every [`TransitionCondition::Trigger`]
//!    parameter referenced by the fired transition is consumed (removed from
//!    the pending trigger set). Triggers referenced by transitions that did
//!    not fire stay pending.
//!
//! At most one transition fires per `advance` call, so transitions never chain
//! inside one tick. Markers of the newly entered clip fire starting with the
//! *next* `advance` (the usual [`AnimationPlayer`] rule: markers at time `0`
//! fire on the first advance after `play`, even with `dt_ns == 0`).
//!
//! # Conditions
//!
//! - `Bool`, `Float*` and `InRange` conditions read parameters; a missing
//!   parameter or a parameter of another type makes the condition `false`.
//!   `InRange` bounds are inclusive.
//! - `Trigger` is `true` while the named trigger is pending.
//! - `ExitTime` compares normalized playback progress (in per-mille,
//!   `0..=1000`) of the current state against `threshold_permille`:
//!   - `Once`: progress over the whole clip (`clip_time / duration`,
//!     clamped); it reaches `1000` when the clip finishes and stays there, so
//!     an `ExitTime { threshold_permille: 1000 }` transition fires on the
//!     advance that completes the clip.
//!   - `Loop`: progress through the current cycle (`(position % duration) /
//!     duration`); it resets to `0` on every wrap, so `1000` is never
//!     reached.
//!   - `PingPong`: progress along the current traversal (mapped clip time
//!     divided by duration); it rises `0 -> 1000` on the forward sweep and
//!     falls `1000 -> 0` on the backward sweep, reaching `1000` at the peak.
//!
//!   Progress is computed with integer floor division of
//!   `clip_time_ns * 1000 / duration_ns`; the condition holds when
//!   `progress >= threshold_permille`. `duration_ns` is the duration of the
//!   clip snapshot owned by the active layer (captured when the state was
//!   entered), so replacing a clip in the registry mid-state does not change
//!   the progress denominator until the state is entered again.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use trit_scene::Scene;

use crate::apply::ApplyReport;
use crate::clip::{validate_name, AnimationClip};
use crate::error::AnimError;
use crate::eval::{ClipPose, LoopMode};
use crate::player::{AnimationPlayer, FiredMarker, PlayOptions, PlayerState, DEFAULT_SPEED_Q16};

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
pub struct TransitionId(u64);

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
    player: AnimationPlayer,
    states: BTreeMap<String, StateDef>,
    transitions: Vec<TransitionDef>,
    next_transition_id: u64,
    parameters: BTreeMap<String, ParameterValue>,
    triggers: BTreeSet<String>,
    current: Option<String>,
    previous: Option<String>,
    /// Duration of the clip snapshot owned by the active player layer, captured
    /// when the layer was started. `ExitTime` uses this instead of re-reading
    /// the registry so replacing a clip mid-state cannot change progress.
    active_duration_ns: u64,
    last_fired_markers: Vec<FiredMarker>,
}

impl AnimationStateMachine {
    /// Creates an empty state machine with no states, clips, transitions or
    /// parameters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    // ------------------------------------------------------------------
    // Clip registry (delegates to the internal player)
    // ------------------------------------------------------------------

    /// Registers a clip under its name, replacing and returning any previous
    /// clip with the same name (the same replacement semantics as
    /// [`AnimationPlayer::add_clip`]).
    ///
    /// States reference clips by name and resolve them when entered, so a
    /// replacement is picked up by future state entries while layers that are
    /// already playing keep their snapshot.
    pub fn add_clip(&mut self, clip: AnimationClip) -> Option<AnimationClip> {
        self.player.add_clip(clip)
    }

    /// Looks up a registered clip by name.
    #[must_use]
    pub fn clip(&self, name: &str) -> Option<&AnimationClip> {
        self.player.clip(name)
    }

    /// Registered clip names in ascending order.
    #[must_use]
    pub fn clip_names(&self) -> Vec<&str> {
        self.player.clip_names()
    }

    // ------------------------------------------------------------------
    // States
    // ------------------------------------------------------------------

    /// Registers a state.
    ///
    /// # Validation
    ///
    /// - `name`: 1 to 64 bytes, no control characters, not already registered
    ///   ([`AnimError::InvalidName`], [`AnimError::DuplicateState`]).
    /// - `speed_q16`: strictly positive ([`AnimError::InvalidSpeed`]).
    /// - `clip`: must already be registered ([`AnimError::UnknownClip`]).
    /// - At most [`MAX_STATES`] states ([`AnimError::LimitExceeded`]).
    ///
    /// The first state added to a machine without a current state starts
    /// automatically from position `0` (immediate, no crossfade). Adding
    /// further states does not change the current state.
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
        if self.player.clip(clip).is_none() {
            return Err(AnimError::UnknownClip(clip.to_owned()));
        }
        if self.states.len() >= MAX_STATES {
            return Err(AnimError::LimitExceeded {
                what: "states",
                limit: MAX_STATES,
                actual: self.states.len() + 1,
            });
        }
        let def = StateDef {
            name: name.to_owned(),
            clip: clip.to_owned(),
            loop_mode,
            speed_q16,
        };
        if self.current.is_none() {
            let duration_ns = self.player.clip(clip).map_or(0, AnimationClip::duration_ns);
            self.player.play(
                clip,
                PlayOptions {
                    loop_mode,
                    fade_ns: 0,
                    restart: true,
                    speed_q16,
                },
            )?;
            self.active_duration_ns = duration_ns;
            self.current = Some(name.to_owned());
        }
        self.states.insert(name.to_owned(), def);
        Ok(())
    }

    /// Looks up a state definition by name.
    #[must_use]
    pub fn state(&self, name: &str) -> Option<&StateDef> {
        self.states.get(name)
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

    /// Switches immediately to the named state, restarting its clip from raw
    /// position `0` without a crossfade.
    ///
    /// The previously current state becomes the previous state; restarting
    /// the state that is already current clears the previous state. Any
    /// running crossfade is cancelled and markers of the new clip start
    /// firing on the next `advance`.
    ///
    /// # Errors
    ///
    /// Returns [`AnimError::UnknownState`] when `name` is not registered.
    pub fn start_state(&mut self, name: &str) -> Result<(), AnimError> {
        let Some(def) = self.states.get(name).cloned() else {
            return Err(AnimError::UnknownState(name.to_owned()));
        };
        let duration_ns = self
            .player
            .clip(&def.clip)
            .map_or(0, AnimationClip::duration_ns);
        self.player.play(
            &def.clip,
            PlayOptions {
                loop_mode: def.loop_mode,
                fade_ns: 0,
                restart: true,
                speed_q16: def.speed_q16,
            },
        )?;
        self.active_duration_ns = duration_ns;
        let old = self.current.replace(def.name);
        self.previous = if old.as_deref() == Some(name) {
            None
        } else {
            old
        };
        Ok(())
    }

    // ------------------------------------------------------------------
    // Transitions
    // ------------------------------------------------------------------

    /// Registers a transition evaluated after all previously registered
    /// transitions.
    ///
    /// # Validation
    ///
    /// - `to` must name a registered state ([`AnimError::UnknownState`]); a
    ///   [`StateSelector::State`] source must be registered too.
    /// - A transition from `State(x)` to `x` is rejected as a self transition
    ///   ([`AnimError::InvalidTransition`]); `Any` transitions are silently
    ///   skipped at run time while their target is the current state.
    /// - `conditions` must contain between `1` and
    ///   [`MAX_CONDITIONS_PER_TRANSITION`] conditions
    ///   ([`AnimError::InvalidTransition`], [`AnimError::LimitExceeded`]).
    ///   Empty conditions are rejected so transitions cannot fire
    ///   unconditionally and cause jitter.
    /// - Every condition is validated: parameter names follow the shared name
    ///   rule, float constants must be finite, `InRange` requires
    ///   `min <= max`, and `ExitTime` thresholds must be `<= 1000`.
    /// - At most [`MAX_TRANSITIONS`] transitions may be registered.
    ///
    /// `fade_ns` is the crossfade duration in real nanoseconds used when the
    /// transition fires (`0` switches immediately).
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

    // ------------------------------------------------------------------
    // Parameters and triggers
    // ------------------------------------------------------------------

    /// Sets a parameter from a [`ParameterValue`].
    ///
    /// Parameter names follow the shared name rule (1 to 64 bytes, no control
    /// characters). `Float` values must be finite. Changing a parameter to a
    /// different type is an error ([`AnimError::InvalidParameter`]); setting a
    /// new name beyond [`MAX_PARAMETERS`] returns
    /// [`AnimError::LimitExceeded`].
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

    /// Sets a `Bool` parameter (see [`Self::set_parameter`]).
    pub fn set_bool(&mut self, name: &str, value: bool) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Bool(value))
    }

    /// Sets a `Float` parameter (see [`Self::set_parameter`]); `value` must be
    /// finite.
    pub fn set_float(&mut self, name: &str, value: f64) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Float(value))
    }

    /// Looks up a parameter value.
    #[must_use]
    pub fn parameter(&self, name: &str) -> Option<ParameterValue> {
        self.parameters.get(name).copied()
    }

    /// All parameters in ascending name order.
    #[must_use]
    pub fn parameters(&self) -> &BTreeMap<String, ParameterValue> {
        &self.parameters
    }

    /// Marks the named trigger as pending.
    ///
    /// Trigger names are validated with the shared name rule and live in a
    /// set that is independent of the parameters: a trigger may share a name
    /// with a parameter and does not affect its type. Setting an already
    /// pending trigger is idempotent. At most [`MAX_TRIGGERS`] triggers can
    /// be pending at once.
    pub fn trigger(&mut self, name: &str) -> Result<(), AnimError> {
        validate_name("trigger name", name)?;
        if !self.triggers.contains(name) && self.triggers.len() >= MAX_TRIGGERS {
            return Err(AnimError::LimitExceeded {
                what: "triggers",
                limit: MAX_TRIGGERS,
                actual: self.triggers.len() + 1,
            });
        }
        self.triggers.insert(name.to_owned());
        Ok(())
    }

    /// Whether the named trigger is currently pending.
    #[must_use]
    pub fn is_trigger_set(&self, name: &str) -> bool {
        self.triggers.contains(name)
    }

    /// Pending trigger names in ascending order.
    #[must_use]
    pub fn pending_triggers(&self) -> Vec<&str> {
        self.triggers.iter().map(String::as_str).collect()
    }

    // ------------------------------------------------------------------
    // Playback
    // ------------------------------------------------------------------

    /// Advances the machine by `dt_ns` real nanoseconds and returns what
    /// happened.
    ///
    /// The internal player advances first (playback time, markers, crossfade
    /// progress), then the transitions are evaluated once in registration
    /// order against the post-advance state. See the module documentation for
    /// the full semantics. At most one transition fires per call.
    pub fn advance(&mut self, dt_ns: u64) -> StateAdvanceReport {
        let player_report = self.player.advance(dt_ns);
        self.last_fired_markers
            .clone_from(&player_report.fired_markers);
        let mut report = StateAdvanceReport {
            current_state: self.current.clone(),
            previous_state: None,
            transitioned: false,
            transition_finished: player_report.transition_finished,
            fired_markers: player_report.fired_markers,
        };
        let Some(current_name) = self.current.clone() else {
            return report;
        };
        let Some(player_state) = self.player.state() else {
            return report;
        };
        if !self.states.contains_key(&current_name) {
            return report;
        }
        let clip_duration_ns = self.active_duration_ns;
        let mut chosen: Option<usize> = None;
        for (index, transition) in self.transitions.iter().enumerate() {
            if !transition.from.matches(&current_name) || transition.to == current_name {
                continue;
            }
            let holds = match transition.logic {
                TransitionLogic::All => transition.conditions.iter().all(|condition| {
                    condition_holds(
                        condition,
                        &self.parameters,
                        &self.triggers,
                        &player_state,
                        clip_duration_ns,
                    )
                }),
                TransitionLogic::Any => transition.conditions.iter().any(|condition| {
                    condition_holds(
                        condition,
                        &self.parameters,
                        &self.triggers,
                        &player_state,
                        clip_duration_ns,
                    )
                }),
            };
            if holds {
                chosen = Some(index);
                break;
            }
        }
        let Some(index) = chosen else {
            return report;
        };
        let transition = self.transitions[index].clone();
        let Some(target) = self.states.get(&transition.to).cloned() else {
            return report;
        };
        let target_duration_ns = self
            .player
            .clip(&target.clip)
            .map_or(0, AnimationClip::duration_ns);
        let started = self.player.play(
            &target.clip,
            PlayOptions {
                loop_mode: target.loop_mode,
                fade_ns: transition.fade_ns,
                restart: true,
                speed_q16: target.speed_q16,
            },
        );
        if started.is_err() {
            return report;
        }
        self.active_duration_ns = target_duration_ns;
        for condition in &transition.conditions {
            if let TransitionCondition::Trigger { parameter } = condition {
                self.triggers.remove(parameter);
            }
        }
        self.previous = Some(current_name.clone());
        self.current = Some(transition.to.clone());
        report.previous_state = Some(current_name);
        report.transitioned = true;
        report.current_state = self.current.clone();
        report
    }

    /// Samples the current (possibly crossfading) pose without touching a
    /// scene.
    pub fn current_pose(&self) -> Result<ClipPose, AnimError> {
        self.player.current_pose()
    }

    /// Samples the current pose and applies it to `scene` atomically by
    /// delegating to [`AnimationPlayer::apply`] (see [`crate::apply_pose`]).
    ///
    /// # Errors
    ///
    /// Sampling and scene errors are returned unchanged; on a scene error the
    /// scene is restored verbatim.
    pub fn apply(&self, scene: &mut Scene) -> Result<ApplyReport, AnimError> {
        self.player.apply(scene)
    }

    /// Moves the active layer's raw playhead to `time_ns` (clamped to the
    /// active clip's duration), delegating to [`AnimationPlayer::seek`].
    ///
    /// Markers at or before the new position are treated as already passed
    /// and are not fired retroactively. `ExitTime` conditions use the seeked
    /// playback progress on the next advance.
    ///
    /// # Errors
    ///
    /// Returns [`AnimError::NoActiveClip`] when no state is active.
    pub fn seek(&mut self, time_ns: u64) -> Result<(), AnimError> {
        self.player.seek(time_ns)
    }

    // ------------------------------------------------------------------
    // Read-only queries
    // ------------------------------------------------------------------

    /// Name of the current state, if any.
    #[must_use]
    pub fn current_state(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// The state that was active before the current state (the source of the
    /// most recent transition or `start_state` switch). Persists across
    /// advances until the next transition; `None` before the first switch.
    #[must_use]
    pub fn previous_state(&self) -> Option<&str> {
        self.previous.as_deref()
    }

    /// Name of the active clip in the internal player, if any. While a
    /// crossfade is running this is the incoming (target state's) clip.
    #[must_use]
    pub fn active_clip(&self) -> Option<&str> {
        self.player.active_clip()
    }

    /// Whether a crossfade is currently in progress in the internal player.
    #[must_use]
    pub fn is_transitioning(&self) -> bool {
        self.player.state().is_some_and(|state| state.fading)
    }

    /// Clip-local playback time of the active layer after loop mapping, in
    /// `[0, duration_ns]`, or `None` when no state is active.
    #[must_use]
    pub fn state_time_ns(&self) -> Option<u64> {
        self.player.state().map(|state| state.clip_time_ns)
    }

    /// Raw playhead position of the active layer in nanoseconds, or `None`
    /// when no state is active.
    #[must_use]
    pub fn state_position_ns(&self) -> Option<u64> {
        self.player.state().map(|state| state.position_ns)
    }

    /// A snapshot of the internal player's active layer.
    #[must_use]
    pub fn player_state(&self) -> Option<PlayerState> {
        self.player.state()
    }

    /// Markers reported by the most recent [`Self::advance`] call (empty
    /// before the first advance).
    #[must_use]
    pub fn fired_markers(&self) -> &[FiredMarker] {
        &self.last_fired_markers
    }

    // ------------------------------------------------------------------
    // Crate-internal accessors used by the text codec
    // ------------------------------------------------------------------

    pub(crate) fn player_internal(&self) -> &AnimationPlayer {
        &self.player
    }

    pub(crate) fn states_internal(&self) -> &BTreeMap<String, StateDef> {
        &self.states
    }

    pub(crate) fn next_transition_id_internal(&self) -> u64 {
        self.next_transition_id
    }

    pub(crate) fn triggers_internal(&self) -> &BTreeSet<String> {
        &self.triggers
    }

    pub(crate) fn active_duration_ns_internal(&self) -> u64 {
        self.active_duration_ns
    }

    pub(crate) fn from_restore(restore: StateMachineRestore) -> Self {
        Self {
            player: restore.player,
            states: restore.states,
            transitions: restore.transitions,
            next_transition_id: restore.next_transition_id,
            parameters: restore.parameters,
            triggers: restore.triggers,
            current: restore.current,
            previous: restore.previous,
            active_duration_ns: restore.active_duration_ns,
            last_fired_markers: restore.last_fired_markers,
        }
    }
}

/// Validates the parts of a transition against a state table, shared by
/// [`AnimationStateMachine::add_transition`] and
/// [`StateMachineDef::add_transition`].
pub(crate) fn validate_transition_parts(
    from: &StateSelector,
    to: &str,
    conditions: &[TransitionCondition],
    states: &BTreeMap<String, StateDef>,
) -> Result<(), AnimError> {
    if !states.contains_key(to) {
        return Err(AnimError::UnknownState(to.to_owned()));
    }
    if let StateSelector::State(source) = from {
        if !states.contains_key(source) {
            return Err(AnimError::UnknownState(source.clone()));
        }
        if source == to {
            return Err(AnimError::InvalidTransition(format!(
                "self transition from state {to:?} is not allowed"
            )));
        }
    }
    if conditions.is_empty() {
        return Err(AnimError::InvalidTransition(
            "a transition requires at least one condition".to_owned(),
        ));
    }
    if conditions.len() > MAX_CONDITIONS_PER_TRANSITION {
        return Err(AnimError::LimitExceeded {
            what: "transition conditions",
            limit: MAX_CONDITIONS_PER_TRANSITION,
            actual: conditions.len(),
        });
    }
    for condition in conditions {
        validate_condition(condition)?;
    }
    Ok(())
}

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
    states: BTreeMap<String, StateDef>,
    transitions: Vec<TransitionDef>,
    next_transition_id: u64,
    initial_state: Option<String>,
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

fn condition_holds(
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
