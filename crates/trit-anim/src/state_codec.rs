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

/// Version number in the state machine text header.
pub const STATE_MACHINE_FORMAT_VERSION: u32 = 1;
/// Exact state machine text header line.
pub const STATE_MACHINE_HEADER: &str = "trit-anim-sm 1";
/// Maximum accepted size of one state machine text document (4 MiB).
pub const MAX_STATE_MACHINE_TEXT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of registered clips embedded in one state machine text.
pub const MAX_STATE_MACHINE_CLIPS: usize = 1024;

fn bool_token(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

pub(crate) fn parse_loop_mode_token(token: &str, line_no: usize) -> Result<LoopMode, AnimError> {
    LoopMode::from_token(token).ok_or_else(|| {
        parse_error(
            line_no,
            format!("unknown loop mode {token:?} (expected once, loop or pingpong)"),
        )
    })
}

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

fn encode_float_condition(kind: &str, parameter: &str, value: f64, out: &mut String) {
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

// ---------------------------------------------------------------------------
// Parsing helpers shared with the graph codec
// ---------------------------------------------------------------------------

/// Parses one `clip_begin` ... `clip_end` block starting at `*index`
/// (0-based) and advances `*index` past `clip_end`.
pub(crate) fn parse_clip_block(
    lines: &[&str],
    index: &mut usize,
) -> Result<AnimationClip, AnimError> {
    let begin_line = *index + 1;
    if lines.get(*index).copied() != Some("clip_begin") {
        return Err(parse_error(begin_line, "expected `clip_begin`"));
    }
    *index += 1;
    let content_start = *index;
    let mut end_index = None;
    for (offset, line) in lines[content_start..].iter().enumerate() {
        if *line == "clip_end" {
            end_index = Some(content_start + offset);
            break;
        }
    }
    let Some(end) = end_index else {
        return Err(parse_error(
            begin_line,
            "unterminated clip block (missing clip_end)",
        ));
    };
    let end_line = end + 1;
    let mut text = String::new();
    for line in &lines[content_start..end] {
        text.push_str(line);
        text.push('\n');
    }
    let clip = AnimationClip::from_text(&text).map_err(|error| match error {
        AnimError::Parse { line, message } => {
            let outer = if line == 0 {
                begin_line
            } else {
                (begin_line + line).min(end_line)
            };
            parse_error(outer, message)
        }
        other => parse_error(begin_line, other.to_string()),
    })?;
    *index = end + 1;
    Ok(clip)
}

pub(crate) fn take_tokens_line<'a>(
    lines: &[&'a str],
    index: &mut usize,
) -> Result<(usize, Vec<&'a str>), AnimError> {
    if *index >= lines.len() {
        return Err(parse_error(
            lines.len().max(1),
            "unexpected end of document",
        ));
    }
    let line_no = *index + 1;
    let tokens = split_tokens(lines[*index], line_no)?;
    *index += 1;
    Ok((line_no, tokens))
}

fn take_keyword_tokens<'a>(
    lines: &[&'a str],
    index: &mut usize,
    keyword: &str,
) -> Result<(usize, Vec<&'a str>), AnimError> {
    let (line_no, tokens) = take_tokens_line(lines, index)?;
    if tokens.first().copied() != Some(keyword) {
        return Err(parse_error(
            line_no,
            format!("expected `{keyword}`, found {:?}", tokens.join(" ")),
        ));
    }
    Ok((line_no, tokens))
}

fn take_keyword_u64(
    lines: &[&str],
    index: &mut usize,
    keyword: &str,
) -> Result<(usize, u64), AnimError> {
    let (line_no, tokens) = take_keyword_tokens(lines, index, keyword)?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            format!("{keyword} line needs exactly one value"),
        ));
    }
    let value = parse_canonical_u64(tokens[1], line_no, keyword)?;
    Ok((line_no, value))
}

fn take_state_or_none(
    lines: &[&str],
    index: &mut usize,
    keyword: &str,
) -> Result<(usize, Option<String>), AnimError> {
    let (line_no, tokens) = take_keyword_tokens(lines, index, keyword)?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            format!("{keyword} line needs `none` or `\"<state>\"`"),
        ));
    }
    if tokens[1] == "none" {
        Ok((line_no, None))
    } else {
        let name = parse_name_token(tokens[1], line_no, "state name")?;
        Ok((line_no, Some(name)))
    }
}

/// Parses one `parameter "<name>" bool|float <value>` line.
pub(crate) fn parse_parameter_line(
    line: &str,
    line_no: usize,
) -> Result<(String, ParameterValue), AnimError> {
    let tokens = split_tokens(line, line_no)?;
    if tokens.len() != 4 || tokens.first().copied() != Some("parameter") {
        return Err(parse_error(
            line_no,
            "parameter line needs `parameter \"<name>\" bool|float <value>`",
        ));
    }
    let name = parse_name_token(tokens[1], line_no, "parameter name")?;
    let raw_value = match tokens[2] {
        "bool" => ParameterValue::Bool(parse_canonical_bool(tokens[3], line_no, "bool value")?),
        "float" => ParameterValue::Float(parse_canonical_f64(tokens[3], line_no, "float value")?),
        other => {
            return Err(parse_error(
                line_no,
                format!("unknown parameter kind {other:?}"),
            ))
        }
    };
    let value = validate_parameter_value(&name, raw_value)
        .map_err(|error| parse_error(line_no, error.to_string()))?;
    Ok((name, value))
}

pub(crate) fn parse_state_line(line: &str, line_no: usize) -> Result<StateDef, AnimError> {
    let tokens = split_tokens(line, line_no)?;
    if tokens.len() != 5 || tokens.first().copied() != Some("state") {
        return Err(parse_error(
            line_no,
            "state line needs `state \"<name>\" \"<clip>\" <loop> <speed_q16>`",
        ));
    }
    let name = parse_name_token(tokens[1], line_no, "state name")?;
    let clip = parse_name_token(tokens[2], line_no, "clip name")?;
    let loop_mode = parse_loop_mode_token(tokens[3], line_no)?;
    let speed_q16 = parse_canonical_i32(tokens[4], line_no, "speed_q16")?;
    if speed_q16 <= 0 {
        return Err(parse_error(
            line_no,
            format!("speed_q16 must be positive, got {speed_q16}"),
        ));
    }
    Ok(StateDef {
        name,
        clip,
        loop_mode,
        speed_q16,
    })
}

fn parse_condition_tokens(
    tokens: &[&str],
    line_no: usize,
) -> Result<TransitionCondition, AnimError> {
    if tokens.first().copied() != Some("condition") {
        return Err(parse_error(line_no, "expected `condition`"));
    }
    let Some(kind) = tokens.get(1).copied() else {
        return Err(parse_error(line_no, "missing condition kind"));
    };
    let need = |expected: usize| -> Result<(), AnimError> {
        if tokens.len() == expected {
            Ok(())
        } else {
            Err(parse_error(
                line_no,
                format!("condition {kind} needs {} arguments", expected - 2),
            ))
        }
    };
    match kind {
        "bool" => {
            need(4)?;
            let parameter = parse_name_token(tokens[2], line_no, "parameter name")?;
            let expected = parse_canonical_bool(tokens[3], line_no, "expected value")?;
            Ok(TransitionCondition::Bool {
                parameter,
                expected,
            })
        }
        "float_gt" | "float_lt" | "float_ge" | "float_le" => {
            need(4)?;
            let parameter = parse_name_token(tokens[2], line_no, "parameter name")?;
            let value = parse_canonical_f64(tokens[3], line_no, "comparison value")?;
            Ok(match kind {
                "float_gt" => TransitionCondition::FloatGreater { parameter, value },
                "float_lt" => TransitionCondition::FloatLess { parameter, value },
                "float_ge" => TransitionCondition::FloatGreaterOrEqual { parameter, value },
                _ => TransitionCondition::FloatLessOrEqual { parameter, value },
            })
        }
        "float_in_range" => {
            need(5)?;
            let parameter = parse_name_token(tokens[2], line_no, "parameter name")?;
            let min = parse_canonical_f64(tokens[3], line_no, "range minimum")?;
            let max = parse_canonical_f64(tokens[4], line_no, "range maximum")?;
            Ok(TransitionCondition::FloatInRange {
                parameter,
                min,
                max,
            })
        }
        "trigger" => {
            need(3)?;
            let parameter = parse_name_token(tokens[2], line_no, "parameter name")?;
            Ok(TransitionCondition::Trigger { parameter })
        }
        "exit_time" => {
            need(3)?;
            let threshold = parse_canonical_bounded_u64(tokens[2], line_no, "exit_time", 1000)?;
            let threshold_permille = u16::try_from(threshold)
                .map_err(|_| parse_error(line_no, "exit_time threshold is out of range"))?;
            Ok(TransitionCondition::ExitTime { threshold_permille })
        }
        other => Err(parse_error(
            line_no,
            format!("unknown condition kind {other:?}"),
        )),
    }
}

/// Parses one `transition <id>` ... `end` block starting at `start_index` and
/// returns the transition and the index just past `end`.
fn parse_transition_block(
    lines: &[&str],
    start_index: usize,
    states: &BTreeMap<String, StateDef>,
) -> Result<(TransitionDef, usize), AnimError> {
    let start_line = start_index + 1;
    if start_index >= lines.len() {
        return Err(parse_error(start_line, "expected `transition <id>`"));
    }
    let tokens = split_tokens(lines[start_index], start_line)?;
    if tokens.len() != 2 || tokens.first().copied() != Some("transition") {
        return Err(parse_error(start_line, "expected `transition <id>`"));
    }
    let raw_id = parse_canonical_u64(tokens[1], start_line, "transition id")?;
    let id = TransitionId::from_raw(raw_id);
    let mut index = start_index + 1;

    let (from_line, tokens) = take_keyword_tokens(lines, &mut index, "from")?;
    let from = match tokens.as_slice() {
        [_, kind] if *kind == "any" => StateSelector::Any,
        [_, kind, name_token] if *kind == "state" => {
            StateSelector::State(parse_name_token(name_token, from_line, "state name")?)
        }
        _ => {
            return Err(parse_error(
                from_line,
                "from line needs `any` or `state \"<name>\"`",
            ))
        }
    };
    let (to_line, tokens) = take_keyword_tokens(lines, &mut index, "to")?;
    if tokens.len() != 2 {
        return Err(parse_error(to_line, "to line needs `\"<state>\"`"));
    }
    let to = parse_name_token(tokens[1], to_line, "state name")?;
    let (logic_line, tokens) = take_keyword_tokens(lines, &mut index, "logic")?;
    let logic = match tokens.as_slice() {
        [_, kind] if *kind == "all" => TransitionLogic::All,
        [_, kind] if *kind == "any" => TransitionLogic::Any,
        _ => return Err(parse_error(logic_line, "logic must be `all` or `any`")),
    };
    let (fade_line, tokens) = take_keyword_tokens(lines, &mut index, "fade_ns")?;
    if tokens.len() != 2 {
        return Err(parse_error(
            fade_line,
            "fade_ns line needs exactly one value",
        ));
    }
    let fade_ns = parse_canonical_u64(tokens[1], fade_line, "fade_ns")?;

    let mut conditions = Vec::new();
    loop {
        let Some(line) = lines.get(index).copied() else {
            return Err(parse_error(
                start_line,
                "unterminated transition block (missing end)",
            ));
        };
        let line_no = index + 1;
        if line == "end" {
            index += 1;
            break;
        }
        if !(line == "condition" || line.starts_with("condition ")) {
            return Err(parse_error(
                line_no,
                format!("expected `condition ...` or `end`, found {line:?}"),
            ));
        }
        if conditions.len() >= MAX_CONDITIONS_PER_TRANSITION {
            return Err(parse_error(
                line_no,
                format!("transition has more than {MAX_CONDITIONS_PER_TRANSITION} conditions"),
            ));
        }
        let tokens = split_tokens(line, line_no)?;
        let condition = parse_condition_tokens(&tokens, line_no)?;
        validate_condition(&condition).map_err(|error| parse_error(line_no, error.to_string()))?;
        conditions.push(condition);
        index += 1;
    }
    validate_transition_parts(&from, &to, &conditions, states)
        .map_err(|error| parse_error(start_line, error.to_string()))?;
    Ok((
        TransitionDef {
            id,
            from,
            to,
            conditions,
            logic,
            fade_ns,
        },
        index,
    ))
}

/// Parses one `machine "<name>"` ... `end` block of the graph text format.
/// Returns the machine name and definition, and advances `*index` past the
/// closing `end`.
pub(crate) fn parse_machine_def_block(
    lines: &[&str],
    index: &mut usize,
) -> Result<(String, StateMachineDef), AnimError> {
    let block_line = *index + 1;
    if *index >= lines.len() {
        return Err(parse_error(block_line, "expected `machine \"<name>\"`"));
    }
    let tokens = split_tokens(lines[*index], block_line)?;
    if tokens.len() != 2 || tokens.first().copied() != Some("machine") {
        return Err(parse_error(block_line, "expected `machine \"<name>\"`"));
    }
    let name = parse_name_token(tokens[1], block_line, "state machine name")?;
    *index += 1;

    let (initial_line, initial_tokens) = take_keyword_tokens(lines, index, "initial_state")?;
    if initial_tokens.len() != 2 {
        return Err(parse_error(
            initial_line,
            "initial_state line needs `none` or `\"<state>\"`",
        ));
    }
    let initial_state = if initial_tokens[1] == "none" {
        None
    } else {
        Some(parse_name_token(
            initial_tokens[1],
            initial_line,
            "state name",
        )?)
    };

    let (_, next_transition_id) = take_keyword_u64(lines, index, "next_transition_id")?;

    let mut states: BTreeMap<String, StateDef> = BTreeMap::new();
    while let Some(line) = lines.get(*index).copied() {
        if !line.starts_with("state ") {
            break;
        }
        let line_no = *index + 1;
        let state = parse_state_line(line, line_no)?;
        if states.len() >= MAX_STATES {
            return Err(parse_error(
                line_no,
                format!("state count exceeds the limit of {MAX_STATES}"),
            ));
        }
        if let Some(previous) = states.keys().next_back() {
            if state.name <= *previous {
                return Err(parse_error(
                    line_no,
                    "states must be written in strictly ascending name order",
                ));
            }
        }
        states.insert(state.name.clone(), state);
        *index += 1;
    }

    let mut transitions: Vec<TransitionDef> = Vec::new();
    while let Some(line) = lines.get(*index).copied() {
        if !(line == "transition" || line.starts_with("transition ")) {
            break;
        }
        let start_line = *index + 1;
        let (transition, next_index) = parse_transition_block(lines, *index, &states)?;
        if transitions.len() >= MAX_TRANSITIONS {
            return Err(parse_error(
                start_line,
                format!("transition count exceeds the limit of {MAX_TRANSITIONS}"),
            ));
        }
        if let Some(previous) = transitions.last() {
            if transition.id.raw() <= previous.id.raw() {
                return Err(parse_error(
                    start_line,
                    "transition ids must be strictly ascending",
                ));
            }
        }
        if transition.id.raw() >= next_transition_id {
            return Err(parse_error(
                start_line,
                format!(
                    "transition id {} must be below next_transition_id {next_transition_id}",
                    transition.id.raw()
                ),
            ));
        }
        transitions.push(transition);
        *index = next_index;
    }

    if *index >= lines.len() {
        return Err(parse_error(
            block_line,
            "unterminated machine block (missing end)",
        ));
    }
    let end_line = *index + 1;
    if lines[*index] != "end" {
        return Err(parse_error(
            end_line,
            format!("expected `end`, found {:?}", lines[*index]),
        ));
    }
    *index += 1;

    match (&initial_state, states.is_empty()) {
        (None, true) => {}
        (None, false) => {
            return Err(parse_error(
                initial_line,
                "a machine with states requires an initial_state",
            ));
        }
        (Some(state), true) => {
            return Err(parse_error(
                initial_line,
                format!("initial_state {state:?} is not registered"),
            ));
        }
        (Some(state), false) => {
            if !states.contains_key(state) {
                return Err(parse_error(
                    initial_line,
                    format!("initial_state {state:?} is not registered"),
                ));
            }
        }
    }
    let definition =
        StateMachineDef::from_parts(states, transitions, next_transition_id, initial_state)
            .map_err(|error| parse_error(block_line, error.to_string()))?;
    Ok((name, definition))
}

// ---------------------------------------------------------------------------
// Full state machine text
// ---------------------------------------------------------------------------

fn encode_layer_snapshot(kind: &str, layer: &PlayerLayerSnapshot, out: &mut String) {
    let _ = writeln!(
        out,
        "layer {kind} {} {} {} {} {}",
        layer.loop_mode.token(),
        layer.speed_q16,
        layer.position_ns,
        bool_token(layer.include_start),
        bool_token(layer.frozen)
    );
    out.push_str("clip_begin\n");
    out.push_str(&layer.clip.to_text());
    out.push_str("clip_end\n");
}

fn parse_layer_snapshot(
    lines: &[&str],
    index: &mut usize,
    kind: &str,
) -> Result<(usize, PlayerLayerSnapshot), AnimError> {
    let (line_no, tokens) = take_tokens_line(lines, index)?;
    if tokens.len() != 7 || tokens[0] != "layer" || tokens[1] != kind {
        return Err(parse_error(
            line_no,
            format!(
                "expected `layer {kind} <loop> <speed_q16> <position_ns> <include_start> <frozen>`"
            ),
        ));
    }
    let loop_mode = parse_loop_mode_token(tokens[2], line_no)?;
    let speed_q16 = parse_canonical_i32(tokens[3], line_no, "speed_q16")?;
    if speed_q16 <= 0 {
        return Err(parse_error(
            line_no,
            format!("speed_q16 must be positive, got {speed_q16}"),
        ));
    }
    let position_ns = parse_canonical_u64(tokens[4], line_no, "position_ns")?;
    let include_start = parse_canonical_bool(tokens[5], line_no, "include_start")?;
    let frozen = parse_canonical_bool(tokens[6], line_no, "frozen")?;
    if lines.get(*index).copied() != Some("clip_begin") {
        return Err(parse_error(
            line_no,
            "layer line must be followed by a clip_begin ... clip_end snapshot",
        ));
    }
    let clip = parse_clip_block(lines, index)?;
    let duration = clip.duration_ns();
    match loop_mode {
        LoopMode::Once => {
            if position_ns > duration {
                return Err(parse_error(
                    line_no,
                    format!(
                        "once layer position {position_ns} ns exceeds clip duration {duration} ns"
                    ),
                ));
            }
            let expected_frozen = position_ns >= duration;
            if frozen != expected_frozen {
                return Err(parse_error(
                    line_no,
                    "once layer frozen flag does not match its position",
                ));
            }
        }
        LoopMode::Loop | LoopMode::PingPong => {
            if frozen {
                return Err(parse_error(line_no, "looping layer cannot be frozen"));
            }
        }
    }
    if include_start && position_ns != 0 {
        return Err(parse_error(
            line_no,
            "include_start is only valid at position 0",
        ));
    }
    Ok((
        line_no,
        PlayerLayerSnapshot {
            clip,
            loop_mode,
            speed_q16,
            position_ns,
            include_start,
            frozen,
        },
    ))
}

impl AnimationStateMachine {
    /// Serializes the machine as a self-contained `trit-anim-sm 1` document.
    ///
    /// The output contains the clip registry, states, transitions, parameters,
    /// triggers, current/previous state, active duration, last fired markers
    /// and the complete internal player snapshot (including any running
    /// crossfade). It always ends with a newline. This method cannot fail;
    /// use [`AnimationStateMachine::try_to_text`] to enforce
    /// [`MAX_STATE_MACHINE_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(STATE_MACHINE_HEADER);
        out.push('\n');
        let player = self.player_internal();
        for clip in player.clips_internal().values() {
            out.push_str("clip_begin\n");
            out.push_str(&clip.to_text());
            out.push_str("clip_end\n");
        }
        for state in self.states_internal().values() {
            encode_state_line(state, &mut out);
        }
        for transition in self.transitions() {
            let _ = writeln!(out, "transition {}", transition.id.raw());
            encode_transition_fields(transition, &mut out);
            out.push_str("end\n");
        }
        let _ = writeln!(
            out,
            "next_transition_id {}",
            self.next_transition_id_internal()
        );
        for (name, value) in self.parameters() {
            encode_parameter_line(name, *value, &mut out);
        }
        for trigger in self.triggers_internal() {
            out.push_str("trigger ");
            push_escaped_string(trigger, &mut out);
            out.push('\n');
        }
        match self.current_state() {
            Some(name) => {
                out.push_str("current ");
                push_escaped_string(name, &mut out);
                out.push('\n');
            }
            None => out.push_str("current none\n"),
        }
        match self.previous_state() {
            Some(name) => {
                out.push_str("previous ");
                push_escaped_string(name, &mut out);
                out.push('\n');
            }
            None => out.push_str("previous none\n"),
        }
        let _ = writeln!(
            out,
            "active_duration_ns {}",
            self.active_duration_ns_internal()
        );
        for marker in self.fired_markers() {
            out.push_str("fired ");
            push_escaped_string(&marker.clip, &mut out);
            out.push(' ');
            push_escaped_string(&marker.name, &mut out);
            let _ = writeln!(out, " {}", marker.time_ns);
        }
        let snapshot = player.snapshot();
        let _ = writeln!(out, "player paused {}", bool_token(snapshot.paused));
        if let Some(layer) = &snapshot.current {
            encode_layer_snapshot("active", layer, &mut out);
        }
        if let Some(layer) = &snapshot.outgoing {
            encode_layer_snapshot("outgoing", layer, &mut out);
        }
        if let Some((elapsed, duration)) = snapshot.fade {
            let _ = writeln!(out, "fade {elapsed} {duration}");
        }
        out
    }

    /// Like [`AnimationStateMachine::to_text`], but rejects output larger
    /// than [`MAX_STATE_MACHINE_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, AnimError> {
        let text = self.to_text();
        if text.len() > MAX_STATE_MACHINE_TEXT_BYTES {
            return Err(AnimError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_STATE_MACHINE_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a complete state machine from `trit-anim-sm 1` text strictly.
    ///
    /// See the module documentation for the grammar and every checked
    /// invariant. Failures report a 1-based line number (or 0 for
    /// document-wide failures) and never return a partial machine.
    pub fn from_text(text: &str) -> Result<AnimationStateMachine, AnimError> {
        let lines = document_lines_with_limit(text, MAX_STATE_MACHINE_TEXT_BYTES)?;
        if lines.first().copied() != Some(STATE_MACHINE_HEADER) {
            return Err(parse_error(
                1,
                format!("expected header {STATE_MACHINE_HEADER:?}"),
            ));
        }
        let mut index = 1usize;

        // Clips.
        let mut clips: BTreeMap<String, AnimationClip> = BTreeMap::new();
        while lines.get(index).copied() == Some("clip_begin") {
            let begin_line = index + 1;
            let clip = parse_clip_block(&lines, &mut index)?;
            if clips.len() >= MAX_STATE_MACHINE_CLIPS {
                return Err(parse_error(
                    begin_line,
                    format!("clip count exceeds the limit of {MAX_STATE_MACHINE_CLIPS}"),
                ));
            }
            if let Some(previous) = clips.keys().next_back() {
                if clip.name() <= previous.as_str() {
                    return Err(parse_error(
                        begin_line,
                        "clips must be written in strictly ascending name order",
                    ));
                }
            }
            clips.insert(clip.name().to_owned(), clip);
        }

        // States.
        let mut states: BTreeMap<String, StateDef> = BTreeMap::new();
        while let Some(line) = lines.get(index).copied() {
            if !line.starts_with("state ") {
                break;
            }
            let line_no = index + 1;
            let state = parse_state_line(line, line_no)?;
            if states.len() >= MAX_STATES {
                return Err(parse_error(
                    line_no,
                    format!("state count exceeds the limit of {MAX_STATES}"),
                ));
            }
            if let Some(previous) = states.keys().next_back() {
                if state.name <= *previous {
                    return Err(parse_error(
                        line_no,
                        "states must be written in strictly ascending name order",
                    ));
                }
            }
            if !clips.contains_key(&state.clip) {
                return Err(parse_error(
                    line_no,
                    format!(
                        "state {:?} references unregistered clip {:?}",
                        state.name, state.clip
                    ),
                ));
            }
            states.insert(state.name.clone(), state);
            index += 1;
        }

        // Transitions.
        let mut transitions: Vec<TransitionDef> = Vec::new();
        let mut transition_lines: Vec<usize> = Vec::new();
        while let Some(line) = lines.get(index).copied() {
            if !(line == "transition" || line.starts_with("transition ")) {
                break;
            }
            let start_line = index + 1;
            let (transition, next_index) = parse_transition_block(&lines, index, &states)?;
            if transitions.len() >= MAX_TRANSITIONS {
                return Err(parse_error(
                    start_line,
                    format!("transition count exceeds the limit of {MAX_TRANSITIONS}"),
                ));
            }
            if let Some(previous) = transitions.last() {
                if transition.id.raw() <= previous.id.raw() {
                    return Err(parse_error(
                        start_line,
                        "transition ids must be strictly ascending",
                    ));
                }
            }
            transitions.push(transition);
            transition_lines.push(start_line);
            index = next_index;
        }
        let (_, next_transition_id) = take_keyword_u64(&lines, &mut index, "next_transition_id")?;
        for (transition, &line_no) in transitions.iter().zip(&transition_lines) {
            if transition.id.raw() >= next_transition_id {
                return Err(parse_error(
                    line_no,
                    format!(
                        "transition id {} must be below next_transition_id {next_transition_id}",
                        transition.id.raw()
                    ),
                ));
            }
        }

        // Parameters.
        let mut parameters: BTreeMap<String, ParameterValue> = BTreeMap::new();
        while let Some(line) = lines.get(index).copied() {
            if !line.starts_with("parameter ") {
                break;
            }
            let line_no = index + 1;
            let (name, value) = parse_parameter_line(line, line_no)?;
            if parameters.len() >= MAX_PARAMETERS {
                return Err(parse_error(
                    line_no,
                    format!("parameter count exceeds the limit of {MAX_PARAMETERS}"),
                ));
            }
            if let Some(previous) = parameters.keys().next_back() {
                if name <= *previous {
                    return Err(parse_error(
                        line_no,
                        "parameters must be written in strictly ascending name order",
                    ));
                }
            }
            parameters.insert(name, value);
            index += 1;
        }

        // Triggers.
        let mut triggers: BTreeSet<String> = BTreeSet::new();
        while let Some(line) = lines.get(index).copied() {
            if !line.starts_with("trigger ") {
                break;
            }
            let line_no = index + 1;
            let tokens = split_tokens(line, line_no)?;
            if tokens.len() != 2 {
                return Err(parse_error(line_no, "trigger line needs `\"<name>\"`"));
            }
            let name = parse_name_token(tokens[1], line_no, "trigger name")?;
            if triggers.len() >= MAX_TRIGGERS {
                return Err(parse_error(
                    line_no,
                    format!("pending trigger count exceeds the limit of {MAX_TRIGGERS}"),
                ));
            }
            if let Some(previous) = triggers.iter().next_back() {
                if name <= *previous {
                    return Err(parse_error(
                        line_no,
                        "triggers must be written in strictly ascending name order",
                    ));
                }
            }
            triggers.insert(name);
            index += 1;
        }

        // Current / previous state.
        let (current_line, current) = take_state_or_none(&lines, &mut index, "current")?;
        if let Some(name) = &current {
            if !states.contains_key(name) {
                return Err(parse_error(
                    current_line,
                    format!("current state {name:?} is not registered"),
                ));
            }
        }
        let (previous_line, previous) = take_state_or_none(&lines, &mut index, "previous")?;
        if let Some(name) = &previous {
            if !states.contains_key(name) {
                return Err(parse_error(
                    previous_line,
                    format!("previous state {name:?} is not registered"),
                ));
            }
        }
        if previous.is_some() && current.is_none() {
            return Err(parse_error(
                previous_line,
                "a previous state requires a current state",
            ));
        }
        if current.is_some() && current == previous {
            return Err(parse_error(
                previous_line,
                "previous state must differ from the current state",
            ));
        }
        let (duration_line, active_duration_ns) =
            take_keyword_u64(&lines, &mut index, "active_duration_ns")?;

        // Fired markers.
        let mut last_fired_markers: Vec<FiredMarker> = Vec::new();
        let mut first_fired_line: Option<usize> = None;
        while let Some(line) = lines.get(index).copied() {
            if !line.starts_with("fired ") {
                break;
            }
            let line_no = index + 1;
            let tokens = split_tokens(line, line_no)?;
            if tokens.len() != 4 {
                return Err(parse_error(
                    line_no,
                    "fired line needs `\"<clip>\" \"<marker>\" <time_ns>`",
                ));
            }
            if last_fired_markers.len() >= MAX_MARKERS {
                return Err(parse_error(
                    line_no,
                    format!("fired marker count exceeds the limit of {MAX_MARKERS}"),
                ));
            }
            let clip = parse_name_token(tokens[1], line_no, "clip name")?;
            let name = parse_name_token(tokens[2], line_no, "marker name")?;
            let time_ns =
                parse_canonical_bounded_u64(tokens[3], line_no, "marker time", MAX_DURATION_NS)?;
            if first_fired_line.is_none() {
                first_fired_line = Some(line_no);
            }
            last_fired_markers.push(FiredMarker {
                clip,
                name,
                time_ns,
            });
            index += 1;
        }

        // Player paused line.
        let (player_line, tokens) = take_keyword_tokens(&lines, &mut index, "player")?;
        if tokens.len() != 3 || tokens[1] != "paused" {
            return Err(parse_error(
                player_line,
                "expected `player paused true|false`",
            ));
        }
        let paused = parse_canonical_bool(tokens[2], player_line, "paused")?;

        // Optional active and outgoing layers.
        let mut active_layer: Option<(usize, PlayerLayerSnapshot)> = None;
        if lines
            .get(index)
            .is_some_and(|line| line.starts_with("layer active "))
        {
            active_layer = Some(parse_layer_snapshot(&lines, &mut index, "active")?);
        }
        let mut outgoing_layer: Option<(usize, PlayerLayerSnapshot)> = None;
        if lines
            .get(index)
            .is_some_and(|line| line.starts_with("layer outgoing "))
        {
            if active_layer.is_none() {
                return Err(parse_error(
                    index + 1,
                    "an outgoing layer requires an active layer",
                ));
            }
            outgoing_layer = Some(parse_layer_snapshot(&lines, &mut index, "outgoing")?);
        }
        let mut fade: Option<(u64, u64)> = None;
        let mut fade_line = 0usize;
        if let Some(line) = lines.get(index).copied() {
            if line == "fade" || line.starts_with("fade ") {
                fade_line = index + 1;
                let tokens = split_tokens(line, fade_line)?;
                if tokens.len() != 3 {
                    return Err(parse_error(
                        fade_line,
                        "fade line needs `<elapsed_ns> <duration_ns>`",
                    ));
                }
                let elapsed = parse_canonical_u64(tokens[1], fade_line, "fade elapsed")?;
                let duration = parse_canonical_u64(tokens[2], fade_line, "fade duration")?;
                if duration == 0 || elapsed > duration {
                    return Err(parse_error(
                        fade_line,
                        "fade requires duration > 0 and elapsed <= duration",
                    ));
                }
                fade = Some((elapsed, duration));
                index += 1;
            }
        }
        if index < lines.len() {
            return Err(parse_error(
                index + 1,
                format!("unexpected trailing content {:?}", lines[index]),
            ));
        }
        if outgoing_layer.is_some() != fade.is_some() {
            if let Some((line_no, _)) = &outgoing_layer {
                return Err(parse_error(
                    lines.len().max(1),
                    format!("outgoing layer at line {line_no} requires a fade line"),
                ));
            }
            return Err(parse_error(fade_line, "fade requires an outgoing layer"));
        }

        // Cross-section semantic checks.
        match (&current, &active_layer) {
            (None, Some((line_no, _))) => {
                return Err(parse_error(
                    *line_no,
                    "an active layer requires a current state",
                ));
            }
            (Some(name), None) => {
                return Err(parse_error(
                    duration_line,
                    format!("current state {name:?} requires an active layer"),
                ));
            }
            (None, None) => {
                if active_duration_ns != 0 {
                    return Err(parse_error(
                        duration_line,
                        "active_duration_ns must be 0 without a current state",
                    ));
                }
                if let Some(line_no) = first_fired_line {
                    return Err(parse_error(
                        line_no,
                        "fired markers require a current state",
                    ));
                }
            }
            (Some(name), Some((layer_line, layer))) => {
                if let Some(state) = states.get(name) {
                    if layer.clip.name() != state.clip {
                        return Err(parse_error(
                            *layer_line,
                            format!(
                                "active layer clip {:?} does not match current state clip {:?}",
                                layer.clip.name(),
                                state.clip
                            ),
                        ));
                    }
                    if layer.loop_mode != state.loop_mode {
                        return Err(parse_error(
                            *layer_line,
                            "active layer loop mode does not match its state",
                        ));
                    }
                    if layer.speed_q16 != state.speed_q16 {
                        return Err(parse_error(
                            *layer_line,
                            "active layer speed_q16 does not match its state",
                        ));
                    }
                }
                if active_duration_ns != layer.clip.duration_ns() {
                    return Err(parse_error(
                        duration_line,
                        format!(
                            "active_duration_ns {active_duration_ns} does not match active clip duration {}",
                            layer.clip.duration_ns()
                        ),
                    ));
                }
            }
        }
        if let (Some(previous_name), Some((out_line, outgoing))) = (&previous, &outgoing_layer) {
            if let Some(previous_def) = states.get(previous_name) {
                if outgoing.clip.name() != previous_def.clip {
                    return Err(parse_error(
                        *out_line,
                        format!(
                            "outgoing layer clip {:?} does not match previous state clip {:?}",
                            outgoing.clip.name(),
                            previous_def.clip
                        ),
                    ));
                }
                if outgoing.loop_mode != previous_def.loop_mode {
                    return Err(parse_error(
                        *out_line,
                        "outgoing layer loop mode does not match the previous state",
                    ));
                }
                if outgoing.speed_q16 != previous_def.speed_q16 {
                    return Err(parse_error(
                        *out_line,
                        "outgoing layer speed_q16 does not match the previous state",
                    ));
                }
            }
        }

        let snapshot = PlayerSnapshot {
            current: active_layer.map(|(_, layer)| layer),
            outgoing: outgoing_layer.map(|(_, layer)| layer),
            fade,
            paused,
        };
        let player = AnimationPlayer::restore(clips, snapshot)
            .map_err(|error| parse_error(player_line, error.to_string()))?;
        Ok(AnimationStateMachine::from_restore(StateMachineRestore {
            player,
            states,
            transitions,
            next_transition_id,
            parameters,
            triggers,
            current,
            previous,
            active_duration_ns,
            last_fired_markers,
        }))
    }
}
