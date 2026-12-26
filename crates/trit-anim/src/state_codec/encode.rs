//! State-machine text encoding: conditions, transitions, states, parameters and body.
//!
//! Split out of `state_codec.rs` in round 107; same code, own module.

use super::*;

/// Version number in the state machine text header.
pub const STATE_MACHINE_FORMAT_VERSION: u32 = 1;

/// Exact state machine text header line.
pub const STATE_MACHINE_HEADER: &str = "trit-anim-sm 1";

/// Maximum accepted size of one state machine text document (4 MiB).
pub const MAX_STATE_MACHINE_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of registered clips embedded in one state machine text.
pub const MAX_STATE_MACHINE_CLIPS: usize = 1024;

// ---------------------------------------------------------------------------
// Encoding helpers shared with the graph codec
// ---------------------------------------------------------------------------

/// Writes one `condition ...` line.
pub(crate) fn encode_condition(condition: &TransitionCondition, out: &mut String) {
    match condition {
        TransitionCondition::Bool {
            parameter,
            expected,
        } => {
            out.push_str("condition bool ");
            push_escaped_string(parameter, out);
            let _ = writeln!(out, " {}", bool_token(*expected));
        }
        TransitionCondition::FloatGreater { parameter, value } => {
            encode_float_condition("float_gt", parameter, *value, out);
        }
        TransitionCondition::FloatLess { parameter, value } => {
            encode_float_condition("float_lt", parameter, *value, out);
        }
        TransitionCondition::FloatGreaterOrEqual { parameter, value } => {
            encode_float_condition("float_ge", parameter, *value, out);
        }
        TransitionCondition::FloatLessOrEqual { parameter, value } => {
            encode_float_condition("float_le", parameter, *value, out);
        }
        TransitionCondition::FloatInRange {
            parameter,
            min,
            max,
        } => {
            out.push_str("condition float_in_range ");
            push_escaped_string(parameter, out);
            let _ = writeln!(out, " {} {}", canonical_f64(*min), canonical_f64(*max));
        }
        TransitionCondition::Trigger { parameter } => {
            out.push_str("condition trigger ");
            push_escaped_string(parameter, out);
            out.push('\n');
        }
        TransitionCondition::ExitTime { threshold_permille } => {
            let _ = writeln!(out, "condition exit_time {threshold_permille}");
        }
    }
}

pub(super) fn encode_float_condition(kind: &str, parameter: &str, value: f64, out: &mut String) {
    out.push_str("condition ");
    out.push_str(kind);
    out.push(' ');
    push_escaped_string(parameter, out);
    let _ = writeln!(out, " {}", canonical_f64(value));
}

/// Writes the `from`/`to`/`logic`/`fade_ns`/conditions fields of a transition
/// (without the `transition <id>` header and without the closing `end`).
pub(crate) fn encode_transition_fields(transition: &TransitionDef, out: &mut String) {
    match &transition.from {
        StateSelector::State(name) => {
            out.push_str("from state ");
            push_escaped_string(name, out);
            out.push('\n');
        }
        StateSelector::Any => out.push_str("from any\n"),
    }
    out.push_str("to ");
    push_escaped_string(&transition.to, out);
    out.push('\n');
    out.push_str("logic ");
    out.push_str(match transition.logic {
        TransitionLogic::All => "all",
        TransitionLogic::Any => "any",
    });
    out.push('\n');
    let _ = writeln!(out, "fade_ns {}", transition.fade_ns);
    for condition in &transition.conditions {
        encode_condition(condition, out);
    }
}

/// Writes one `state "<name>" "<clip>" <loop> <speed_q16>` line.
pub(crate) fn encode_state_line(state: &StateDef, out: &mut String) {
    out.push_str("state ");
    push_escaped_string(&state.name, out);
    out.push(' ');
    push_escaped_string(&state.clip, out);
    let _ = writeln!(out, " {} {}", state.loop_mode.token(), state.speed_q16);
}

/// Writes one `parameter ...` line.
pub(crate) fn encode_parameter_line(name: &str, value: ParameterValue, out: &mut String) {
    out.push_str("parameter ");
    push_escaped_string(name, out);
    match value {
        ParameterValue::Bool(flag) => {
            out.push_str(" bool ");
            out.push_str(bool_token(flag));
            out.push('\n');
        }
        ParameterValue::Float(number) => {
            let _ = writeln!(out, " float {}", canonical_f64(number));
        }
    }
}

/// Writes the body lines of a [`StateMachineDef`] (`initial_state`,
/// `next_transition_id`, states, transition blocks). The caller writes the
/// surrounding `machine "<name>"` header and the closing `end`.
pub(crate) fn encode_machine_def_body(definition: &StateMachineDef, out: &mut String) {
    match definition.initial_state() {
        Some(name) => {
            out.push_str("initial_state ");
            push_escaped_string(name, out);
            out.push('\n');
        }
        None => out.push_str("initial_state none\n"),
    }
    let _ = writeln!(
        out,
        "next_transition_id {}",
        definition.next_transition_id_raw()
    );
    for state in definition.states() {
        encode_state_line(state, out);
    }
    for transition in definition.transitions() {
        let _ = writeln!(out, "transition {}", transition.id.raw());
        encode_transition_fields(transition, out);
        out.push_str("end\n");
    }
}
