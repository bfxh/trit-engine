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

mod def;
mod machine_params;
mod machine_setup;
mod machine_step;
mod types;

pub use self::def::StateMachineDef;
use self::def::*;
pub(crate) use self::def::{validate_condition, StateMachineRestore};
pub(crate) use self::machine_setup::validate_transition_parts;
pub(crate) use self::types::validate_parameter_value;
pub use self::types::{
    AnimationStateMachine, ParameterValue, StateAdvanceReport, StateDef, StateSelector,
    TransitionCondition, TransitionDef, TransitionId, TransitionLogic,
    MAX_CONDITIONS_PER_TRANSITION, MAX_PARAMETERS, MAX_STATES, MAX_TRANSITIONS, MAX_TRIGGERS,
};
