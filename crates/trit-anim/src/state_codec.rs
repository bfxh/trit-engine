//! Deterministic, versioned text encoding for state machines and state
//! machine definitions.
//!
//! # Full state format (`trit-anim-sm 1`)
//!
//! [`AnimationStateMachine::to_text`] writes a self-contained snapshot of the
//! complete machine: the clip registry (embedded clip texts), states,
//! transitions (with stable ids and `next_transition_id`), parameters,
//! pending triggers, current/previous state, the active-state duration and
//! the markers fired by the most recent advance, followed by the full
//! playback state of the internal player (paused flag, active layer, outgoing
//! fade layer and fade progress). Embedded layer clip snapshots preserve the
//! exact clip version a layer is playing even if the registry entry was
//! replaced after the layer started. Restoring a document therefore rebuilds
//! the exact same machine, including a running crossfade.
//!
//! ```text
//! trit-anim-sm 1
//! clip_begin
//! <trit-anim-clip 1 text of one registered clip>
//! clip_end
//! ...                                  (clips in strictly ascending name order)
//! state "<name>" "<clip>" <loop> <speed_q16>
//! ...                                  (states in strictly ascending name order)
//! transition <id>
//! from any | from state "<name>"
//! to "<name>"
//! logic all | any
//! fade_ns <u64>
//! condition ...                        (one or more)
//! end
//! ...                                  (transitions in registration order, ascending ids)
//! next_transition_id <u64>
//! parameter "<name>" bool true|false
//! parameter "<name>" float <canonical f64>
//! ...                                  (parameters in strictly ascending name order)
//! trigger "<name>"
//! ...                                  (pending triggers in strictly ascending order)
//! current none | current "<state>"
//! previous none | previous "<state>"
//! active_duration_ns <u64>
//! fired "<clip>" "<marker>" <time_ns>  (zero or more, in firing order)
//! player paused true|false
//! layer active <loop> <speed_q16> <position_ns> <include_start> <frozen>
//! clip_begin
//! <layer clip snapshot>
//! clip_end
//! layer outgoing <loop> <speed_q16> <position_ns> <include_start> <frozen>
//! clip_begin
//! <outgoing clip snapshot>
//! clip_end
//! fade <elapsed_ns> <duration_ns>
//! ```
//!
//! Optional parts: the active layer block is present exactly when the machine
//! has a current state; the outgoing layer block and the fade line are
//! present together exactly while a crossfade is running. `<loop>` is `once`,
//! `loop` or `pingpong`. Conditions are written as
//! `condition bool "<parameter>" true|false`,
//! `condition float_gt|float_lt|float_ge|float_le "<parameter>" <f64>`,
//! `condition float_in_range "<parameter>" <min> <max>`,
//! `condition trigger "<parameter>"` and
//! `condition exit_time <permille>`.
//!
//! Parsing is strict: the header, canonical numbers, ascending clip/state/
//! parameter/trigger order, ascending transition ids, the fixed section order,
//! all transition/condition rules, playback invariants (layer speed, `Once`
//! position bounds, frozen flag, fade duration, outgoing/active/previous
//! state consistency, layer snapshot clip matching the state's clip/loop/
//! speed, active duration matching the active clip) and the EOF after the
//! final optional fade line are all checked. Failures report a 1-based line
//! number (or 0 for document-wide failures) and never return a partial
//! machine. Documents larger than [`MAX_STATE_MACHINE_TEXT_BYTES`] and clip
//! registries larger than [`MAX_STATE_MACHINE_CLIPS`] are rejected.
//!
//! # Machine definition blocks (used by the graph codec)
//!
//! [`crate::AnimationGraph`] embeds [`StateMachineDef`]s without runtime
//! state or clips:
//!
//! ```text
//! machine "<name>"
//! initial_state none | initial_state "<state>"
//! next_transition_id <u64>
//! state ...                            (strictly ascending names)
//! transition ... end                   (registration order, ascending ids)
//! end
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::clip::{AnimationClip, MAX_DURATION_NS, MAX_MARKERS};
use crate::codec::{
    canonical_f64, document_lines_with_limit, parse_canonical_bool, parse_canonical_bounded_u64,
    parse_canonical_f64, parse_canonical_i32, parse_canonical_u64, parse_error, parse_name_token,
    push_escaped_string, split_tokens,
};
use crate::error::AnimError;
use crate::eval::LoopMode;
use crate::player::{AnimationPlayer, FiredMarker, PlayerLayerSnapshot, PlayerSnapshot};
use crate::state::{
    validate_condition, validate_parameter_value, validate_transition_parts, AnimationStateMachine,
    ParameterValue, StateDef, StateMachineDef, StateMachineRestore, StateSelector,
    TransitionCondition, TransitionDef, TransitionId, TransitionLogic,
    MAX_CONDITIONS_PER_TRANSITION, MAX_PARAMETERS, MAX_STATES, MAX_TRANSITIONS, MAX_TRIGGERS,
};

mod encode;
mod machine_codec;
mod parse;
mod snapshot;

pub(crate) use self::encode::{
    encode_machine_def_body, encode_parameter_line, encode_state_line, encode_transition_fields,
};
pub use self::encode::{
    MAX_STATE_MACHINE_CLIPS, MAX_STATE_MACHINE_TEXT_BYTES, STATE_MACHINE_FORMAT_VERSION,
    STATE_MACHINE_HEADER,
};
use self::parse::*;
pub(crate) use self::parse::{
    parse_clip_block, parse_loop_mode_token, parse_machine_def_block, parse_parameter_line,
    parse_state_line, take_tokens_line,
};
use self::snapshot::*;
