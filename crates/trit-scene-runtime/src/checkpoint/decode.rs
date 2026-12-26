//! `SceneRuntimeCheckpoint`: text deserialization.
//!
//! Split out of `checkpoint.rs` in round 107; same code, own module.

use super::*;

impl SceneRuntimeCheckpoint {
    /// Parses and fully validates a checkpoint from version 1 or version 2
    /// text.
    ///
    /// Every field, value, counter, subscription, timer, system-state entry
    /// and the embedded scene text are validated before the checkpoint is
    /// returned; failures return [`SceneRuntimeError::InvalidCheckpoint`] (or
    /// [`SceneRuntimeError::CheckpointTooLarge`] when the input exceeds
    /// [`MAX_CHECKPOINT_BYTES`]). Version 1 documents yield an empty system
    /// state map; version 2 documents carry their `system_states` section and
    /// remember that they are version 2, so [`SceneRuntimeCheckpoint::to_text`]
    /// re-emits canonical version 2 bytes. Any header version other than 1 or
    /// 2 (including future versions) is rejected. The embedded scene text
    /// block is length prefixed and must occupy exactly the remaining bytes of
    /// the document, so truncation, injected fields or trailing data are
    /// rejected. The parsed scene is re-serialized canonically, so a parsed
    /// checkpoint always carries canonical scene text.
    pub fn from_text(text: &str) -> Result<Self, SceneRuntimeError> {
        if text.len() > MAX_CHECKPOINT_BYTES {
            return Err(SceneRuntimeError::CheckpointTooLarge {
                bytes: text.len(),
                limit: MAX_CHECKPOINT_BYTES,
            });
        }
        let mut reader = LineReader::new(text);
        let header = reader.next_line()?;
        let version = match header {
            CHECKPOINT_HEADER => 1u8,
            CHECKPOINT_HEADER_V2 => 2u8,
            other => {
                if let Some(rest) = other.strip_prefix("trit-scene-runtime-checkpoint ") {
                    return Err(invalid(format!(
                        "line 1: unsupported checkpoint version {rest:?} (expected 1 or 2)"
                    )));
                }
                return Err(invalid(format!(
                    "line 1: expected header {CHECKPOINT_HEADER:?} or {CHECKPOINT_HEADER_V2:?}, found {other:?}"
                )));
            }
        };

        let (line_no, time_tokens, _) = reader.tokens_exact("time", 4)?;
        let tick = parse_canonical_u64(time_tokens[0], "time tick", line_no)?;
        let elapsed_ns = parse_canonical_u64(time_tokens[1], "time elapsed_ns", line_no)?;
        let delta_ns = parse_canonical_u64(time_tokens[2], "time delta_ns", line_no)?;
        let fixed_dt_ns = parse_canonical_u64(time_tokens[3], "time fixed_dt_ns", line_no)?;
        if fixed_dt_ns == 0 || fixed_dt_ns > MAX_FIXED_DT_NS {
            return Err(invalid(format!(
                "line {line_no}: fixed_dt_ns {fixed_dt_ns} is outside 1..={MAX_FIXED_DT_NS}"
            )));
        }
        if delta_ns != fixed_dt_ns {
            return Err(invalid(format!(
                "line {line_no}: delta_ns ({delta_ns}) must equal fixed_dt_ns ({fixed_dt_ns})"
            )));
        }
        let time = SimTime {
            tick,
            elapsed_ns,
            delta_ns,
            fixed_dt_ns,
        };

        let accumulator_ns = reader.scalar_u64("accumulator_ns")?;
        if accumulator_ns >= fixed_dt_ns {
            return Err(invalid(format!(
                "line {}: accumulator_ns {accumulator_ns} must be below fixed_dt_ns {fixed_dt_ns}",
                reader.line_number()
            )));
        }
        let dropped_steps = reader.scalar_u64("dropped_steps")?;

        let resource_count = reader.scalar_usize("resources")?;
        if resource_count > MAX_RESOURCES {
            return Err(invalid(format!(
                "line {}: resource count {resource_count} exceeds the limit of {MAX_RESOURCES}",
                reader.line_number()
            )));
        }
        let mut resources = Resources::new();
        let mut previous_resource: Option<String> = None;
        for _ in 0..resource_count {
            let line_no = reader.peek_line_number();
            let line = reader.next_line()?;
            let rest = line.strip_prefix("resource ").ok_or_else(|| {
                invalid(format!(
                    "line {line_no}: expected `resource <name> <value>`, found {line:?}"
                ))
            })?;
            let (name, value_text) = rest.split_once(' ').ok_or_else(|| {
                invalid(format!(
                    "line {line_no}: resource line needs a name and a value"
                ))
            })?;
            if name.is_empty() || value_text.is_empty() {
                return Err(invalid(format!(
                    "line {line_no}: resource line needs a name and a value"
                )));
            }
            validate_component_name(name)
                .map_err(|_| invalid(format!("line {line_no}: invalid resource name {name:?}")))?;
            if previous_resource
                .as_deref()
                .is_some_and(|previous| previous >= name)
            {
                return Err(invalid(format!(
                    "line {line_no}: resources must be unique and in ascending name order"
                )));
            }
            let value = parse_value_text(value_text, line_no)?;
            resources
                .insert(name, value)
                .map_err(|error| invalid(format!("line {line_no}: {error}")))?;
            previous_resource = Some(name.to_owned());
        }

        let timer_count = reader.scalar_usize("timers")?;
        if timer_count > MAX_TIMERS {
            return Err(invalid(format!(
                "line {}: timer count {timer_count} exceeds the limit of {MAX_TIMERS}",
                reader.line_number()
            )));
        }
        let mut timers = Timers::new();
        let mut previous_timer: Option<String> = None;
        for _ in 0..timer_count {
            let (line_no, tokens, _) = reader.tokens_exact("timer", 8)?;
            let name = tokens[0];
            validate_component_name(name)
                .map_err(|_| invalid(format!("line {line_no}: invalid timer name {name:?}")))?;
            if previous_timer
                .as_deref()
                .is_some_and(|previous| previous >= name)
            {
                return Err(invalid(format!(
                    "line {line_no}: timers must be unique and in ascending name order"
                )));
            }
            let duration_ns = parse_canonical_u64(tokens[1], "timer duration_ns", line_no)?;
            let repeat = parse_bool(tokens[2], "timer repeat", line_no)?;
            let elapsed_ns = parse_canonical_u64(tokens[3], "timer elapsed_ns", line_no)?;
            let total_elapsed_ns =
                parse_canonical_u64(tokens[4], "timer total_elapsed_ns", line_no)?;
            let times_finished = parse_canonical_u64(tokens[5], "timer times_finished", line_no)?;
            let paused = parse_bool(tokens[6], "timer paused", line_no)?;
            let finished = parse_bool(tokens[7], "timer finished", line_no)?;
            let timer = Timer::from_parts(
                duration_ns,
                repeat,
                elapsed_ns,
                total_elapsed_ns,
                times_finished,
                paused,
                finished,
            )
            .map_err(|message| invalid(format!("line {line_no}: {message}")))?;
            timers
                .insert(name, timer)
                .map_err(|error| invalid(format!("line {line_no}: {error}")))?;
            previous_timer = Some(name.to_owned());
        }

        let events_capacity = reader.scalar_usize("events_capacity")?;
        if events_capacity == 0 || events_capacity > MAX_EVENT_CAPACITY {
            return Err(invalid(format!(
                "line {}: event capacity {events_capacity} is outside 1..={MAX_EVENT_CAPACITY}",
                reader.line_number()
            )));
        }
        let events_dropped = reader.scalar_u64("events_dropped")?;
        let events_emitted_total = reader.scalar_u64("events_emitted_total")?;
        let events_next_seq = reader.scalar_u64("events_next_seq")?;
        let events_next_subscription_id = reader.scalar_u64("events_next_subscription_id")?;
        let event_count = reader.scalar_usize("events")?;
        if event_count > events_capacity {
            return Err(invalid(format!(
                "line {}: event count {event_count} exceeds capacity {events_capacity}",
                reader.line_number()
            )));
        }
        if events_next_seq < event_count as u64 {
            return Err(invalid(format!(
                "line {}: events_next_seq {events_next_seq} is smaller than the event count {event_count}",
                reader.line_number()
            )));
        }
        let first_seq = events_next_seq - event_count as u64;
        let mut queue = Vec::with_capacity(event_count);
        for index in 0..event_count {
            let line_no = reader.peek_line_number();
            let line = reader.next_line()?;
            let rest = line.strip_prefix("event ").ok_or_else(|| {
                invalid(format!(
                    "line {line_no}: expected `event <seq> <tick> <name> <value>`, found {line:?}"
                ))
            })?;
            let (seq_token, rest) = rest.split_once(' ').ok_or_else(|| {
                invalid(format!(
                    "line {line_no}: event line needs a seq, tick, name and value"
                ))
            })?;
            let (tick_token, rest) = rest.split_once(' ').ok_or_else(|| {
                invalid(format!(
                    "line {line_no}: event line needs a seq, tick, name and value"
                ))
            })?;
            let (name, value_text) = rest.split_once(' ').ok_or_else(|| {
                invalid(format!(
                    "line {line_no}: event line needs a seq, tick, name and value"
                ))
            })?;
            if seq_token.is_empty()
                || tick_token.is_empty()
                || name.is_empty()
                || value_text.is_empty()
            {
                return Err(invalid(format!(
                    "line {line_no}: event line needs a seq, tick, name and value"
                )));
            }
            let seq = parse_canonical_u64(seq_token, "event seq", line_no)?;
            let expected_seq = first_seq.saturating_add(index as u64);
            if seq != expected_seq {
                return Err(invalid(format!(
                    "line {line_no}: event seq {seq} is out of order (expected {expected_seq})"
                )));
            }
            let tick = parse_canonical_u64(tick_token, "event tick", line_no)?;
            validate_component_name(name)
                .map_err(|_| invalid(format!("line {line_no}: invalid event name {name:?}")))?;
            let payload = parse_value_text(value_text, line_no)?;
            queue.push(EventRecord {
                tick,
                name: name.to_owned(),
                payload,
            });
        }

        let subscription_count = reader.scalar_usize("subscriptions")?;
        if subscription_count > MAX_SUBSCRIPTIONS {
            return Err(invalid(format!(
                "line {}: subscription count {subscription_count} exceeds the limit of {MAX_SUBSCRIPTIONS}",
                reader.line_number()
            )));
        }
        let mut subscriptions = Vec::with_capacity(subscription_count);
        let mut previous_subscription = 0u64;
        for _ in 0..subscription_count {
            let line_no = reader.peek_line_number();
            let line = reader.next_line()?;
            let rest = line.strip_prefix("subscription ").ok_or_else(|| {
                invalid(format!(
                    "line {line_no}: expected `subscription <id> <cursor_seq> <missed_events> all|name <name>`, found {line:?}"
                ))
            })?;
            let tokens: Vec<&str> = rest.split(' ').collect();
            if (tokens.len() != 4 && tokens.len() != 5)
                || tokens.iter().any(|token| token.is_empty())
            {
                return Err(invalid(format!(
                    "line {line_no}: malformed subscription record {line:?}"
                )));
            }
            let id = parse_canonical_u64(tokens[0], "subscription id", line_no)?;
            if id == 0 {
                return Err(invalid(format!(
                    "line {line_no}: subscription id must be non-zero"
                )));
            }
            if id <= previous_subscription {
                return Err(invalid(format!(
                    "line {line_no}: subscription ids must be unique and in ascending order"
                )));
            }
            let cursor = parse_canonical_u64(tokens[1], "subscription cursor", line_no)?;
            let missed = parse_canonical_u64(tokens[2], "subscription missed_events", line_no)?;
            let filter = match tokens[3] {
                "all" => {
                    if tokens.len() != 4 {
                        return Err(invalid(format!(
                            "line {line_no}: unexpected fields after `all` subscription filter"
                        )));
                    }
                    EventFilter::All
                }
                "name" => {
                    if tokens.len() != 5 {
                        return Err(invalid(format!(
                            "line {line_no}: `name` subscription filter needs a name"
                        )));
                    }
                    let name = tokens[4];
                    validate_component_name(name).map_err(|_| {
                        invalid(format!(
                            "line {line_no}: invalid subscription filter name {name:?}"
                        ))
                    })?;
                    EventFilter::Name(name.to_owned())
                }
                other => {
                    return Err(invalid(format!(
                        "line {line_no}: unknown subscription filter {other:?}"
                    )));
                }
            };
            previous_subscription = id;
            subscriptions.push(SubscriptionSnapshot {
                id,
                filter,
                next_seq: cursor,
                missed,
            });
        }

        let mut system_states = BTreeMap::new();
        if version == 2 {
            let count_line = reader.peek_line_number();
            let state_count = reader.scalar_usize("system_states")?;
            if state_count > MAX_SYSTEMS {
                return Err(invalid(format!(
                    "line {count_line}: system state count {state_count} exceeds the limit of {MAX_SYSTEMS}"
                )));
            }
            let mut previous_state: Option<String> = None;
            let mut total_state_bytes = 0usize;
            for _ in 0..state_count {
                let line_no = reader.peek_line_number();
                let line = reader.next_line()?;
                let rest = line.strip_prefix("system ").ok_or_else(|| {
                    invalid(format!(
                        "line {line_no}: expected `system \"<name>\" <state_len>`, found {line:?}"
                    ))
                })?;
                let (name, rest) = parse_canonical_quoted_token(rest)
                    .map_err(|message| invalid(format!("line {line_no}: {message}")))?;
                validate_system_name(&name).map_err(|_| {
                    invalid(format!("line {line_no}: invalid system name {name:?}"))
                })?;
                if previous_state
                    .as_deref()
                    .is_some_and(|previous| previous >= name.as_str())
                {
                    return Err(invalid(format!(
                        "line {line_no}: system states must be unique and in ascending name order"
                    )));
                }
                let length_token = rest.strip_prefix(' ').ok_or_else(|| {
                    invalid(format!(
                        "line {line_no}: system line needs a quoted name and a state length"
                    ))
                })?;
                let state_len = parse_usize(length_token, "system state length", line_no)?;
                if state_len > MAX_SYSTEM_STATE_BYTES {
                    return Err(invalid(format!(
                        "line {line_no}: system state of {state_len} bytes exceeds the {MAX_SYSTEM_STATE_BYTES}-byte limit"
                    )));
                }
                total_state_bytes = total_state_bytes.checked_add(state_len).ok_or_else(|| {
                    invalid(format!("line {line_no}: total system state size overflow"))
                })?;
                if total_state_bytes > MAX_SYSTEM_STATES_BYTES {
                    return Err(invalid(format!(
                        "line {line_no}: total system state exceeds the {MAX_SYSTEM_STATES_BYTES}-byte limit"
                    )));
                }
                let state = reader.read_block(state_len, "system state", line_no)?;
                system_states.insert(name.clone(), state.to_owned());
                previous_state = Some(name);
            }
        }

        let (line_no, scene_tokens, _) = reader.tokens_exact("scene_bytes", 1)?;
        let scene_len = parse_usize(scene_tokens[0], "scene_bytes", line_no)?;
        let scene_bytes = reader.remaining();
        if scene_bytes.len() != scene_len {
            if scene_bytes.len() < scene_len {
                return Err(invalid(format!(
                    "line {line_no}: scene text is truncated (expected {scene_len} bytes, found {})",
                    scene_bytes.len()
                )));
            }
            return Err(invalid(format!(
                "line {line_no}: {} trailing byte(s) after the scene text block",
                scene_bytes.len() - scene_len
            )));
        }
        let scene = Scene::from_text(scene_bytes)
            .map_err(|error| invalid(format!("scene text: {error}")))?;
        let scene_text = scene
            .try_to_text()
            .map_err(|error| invalid(format!("scene text: {error}")))?;

        let events = Events::from_snapshot_parts(EventsSnapshot {
            capacity: events_capacity,
            queue,
            dropped: events_dropped,
            emitted_total: events_emitted_total,
            next_seq: events_next_seq,
            next_subscription_id: events_next_subscription_id,
            subscriptions,
        })
        .map_err(|message| invalid(format!("events: {message}")))?;

        Ok(Self {
            scene_text,
            resources,
            events,
            timers,
            time,
            accumulator_ns,
            dropped_steps,
            system_states,
            emit_v2: version == 2,
        })
    }
}
