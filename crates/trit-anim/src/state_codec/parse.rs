//! State-machine text parsing: token helpers, clip blocks, parameters, states, conditions, transitions and body.
//!
//! Split out of `state_codec.rs` in round 107; same code, own module.

use super::*;

pub(super) fn bool_token(value: bool) -> &'static str {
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

pub(super) fn take_keyword_tokens<'a>(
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

pub(super) fn take_keyword_u64(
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

pub(super) fn take_state_or_none(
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

pub(super) fn parse_condition_tokens(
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
pub(super) fn parse_transition_block(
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
