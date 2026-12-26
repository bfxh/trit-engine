//! `AnimationStateMachine` text serialization impl.
//!
//! Split out of `state_codec.rs` in round 107; same code, own module.

use super::*;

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
