//! Deterministic, versioned runtime checkpoints.
//!
//! A [`SceneRuntimeCheckpoint`] captures the complete persistent state of a
//! [`crate::SceneRuntime`]: the canonical scene text, named resources, the
//! runtime event queue with its counters and subscriptions, the named timer
//! collection, the simulation clock, the accumulator remainder, the dropped
//! step counter and — in version 2 — the private state reported by registered
//! systems (`save_state`). The schedule and the systems themselves are never
//! replaced by a checkpoint; system state travels as text keyed by the
//! system's registered name.
//!
//! # Version 1 text format
//!
//! ```text
//! trit-scene-runtime-checkpoint 1
//! time <tick> <elapsed_ns> <delta_ns> <fixed_dt_ns>
//! accumulator_ns <u64>
//! dropped_steps <u64>
//! resources <count>
//! resource <name> <value>              (one per resource, ascending name)
//! timers <count>
//! timer <name> <duration_ns> <repeat> <elapsed_ns> <total_elapsed_ns> <times_finished> <paused> <finished>
//! events_capacity <usize>
//! events_dropped <u64>
//! events_emitted_total <u64>
//! events_next_seq <u64>
//! events_next_subscription_id <u64>
//! events <count>
//! event <seq> <tick> <name> <value>    (one per queued record, seq ascending)
//! subscriptions <count>
//! subscription <id> <cursor_seq> <missed_events> all
//! subscription <id> <cursor_seq> <missed_events> name <name>
//! scene_bytes <len>
//! <exactly len UTF-8 bytes of canonical scene text>
//! ```
//!
//! # Version 2 text format
//!
//! Version 2 keeps every version 1 field in the same order and adds one
//! section between the subscriptions and the final `scene_bytes` block:
//!
//! ```text
//! trit-scene-runtime-checkpoint 2
//! ... (identical version 1 fields through `subscriptions`) ...
//! system_states <count>
//! system "<escaped name>" <state_byte_len>   (one per stateful system, ascending name)
//! <exactly state_byte_len UTF-8 bytes of state text>
//! <one LF terminator byte>
//! scene_bytes <len>
//! <exactly len UTF-8 bytes of canonical scene text>
//! ```
//!
//! Rules for the `system_states` section:
//!
//! - The system name is written as a canonical escaped string in double quotes
//!   using the same escape rules as component value strings (`\\`, `\"`,
//!   `\n`, `\r`, `\t` and `\u{hex}` for control characters; other Unicode is
//!   raw). The decoded name must follow the schedule's system-name rule
//!   (1..=64 bytes, no control characters): non-canonical or bad escapes, raw
//!   control characters, unclosed quotes and names with spaces outside the
//!   quotes are rejected; names containing spaces, quotes, backslashes or
//!   non-ASCII characters are representable. Names are unique and strictly
//!   ascending in byte order; duplicate, out-of-order, unknown or invalid
//!   names are rejected.
//! - `<count>` is at most [`crate::MAX_SYSTEMS`].
//! - State bytes are arbitrary UTF-8 (they may contain newlines, tabs or NUL),
//!   length-prefixed by their exact byte length, and must be followed by
//!   exactly one `\n` terminator. A length that splits a UTF-8 code point, a
//!   missing terminator, truncation or trailing bytes after the final scene
//!   block are rejected.
//! - Each state is at most [`MAX_SYSTEM_STATE_BYTES`] (256 KiB) and the sum of
//!   all states is at most [`MAX_SYSTEM_STATES_BYTES`] (32 MiB).
//! - The empty state `""` is legal: it is written as `system "<name>" 0`
//!   followed by an empty line (the terminator) and is distinct from having no
//!   entry.
//!
//! [`SceneRuntimeCheckpoint::from_text`] accepts both version 1 and version 2
//! text and rejects any other version with
//! [`SceneRuntimeError::InvalidCheckpoint`]. A parsed version 2 document keeps
//! emitting version 2 from [`SceneRuntimeCheckpoint::to_text`] even when its
//! system-state map is empty, so canonical text round-trips byte for byte. A
//! version 1 document has no system states, and [`SceneRuntimeCheckpoint::to_text`]
//! keeps emitting version 1 bytes for a checkpoint that has no system states
//! and was not produced from version 2 text; [`SceneRuntimeCheckpoint::to_text_v2`]
//! always emits version 2 (even with zero states) for migration.
//! [`PartialEq`] compares the captured state (including system states) and
//! ignores which text version a checkpoint emits.
//!
//! Values use the same compact canonical grammar as scene text: `null`,
//! `true`, `false`, `int:<dec>`, `float:<finite>`, `text:"<escaped>"`,
//! `vec3i(x,y,z)`, `list[...]`, `map{"key":value,...}`. Strings escape `\\`,
//! `\"`, `\n`, `\r`, `\t` and other control characters as lowercase
//! `\u{hex}`; all other Unicode is written raw. Integers, floats and booleans
//! must be written canonically (for example `float:1.0` or `int:+1` are
//! rejected). Map keys must be strictly ascending.
//!
//! Parsing is strict: the header, field order, canonical numbers, string
//! escapes, value limits, sorted and duplicate-free names, timer invariants,
//! event counters and subscription state, the system-state section, the exact
//! length-prefixed scene block and the absence of trailing data are all
//! validated. Documents larger than [`MAX_CHECKPOINT_BYTES`] are rejected
//! before parsing.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use trit_scene::{
    validate_component_name, ComponentValue, Scene, MAX_COLLECTION_LEN, MAX_STRING_BYTES,
    MAX_VALUE_DEPTH, MAX_VALUE_NODES, MAX_VALUE_TEXT_BYTES,
};

use crate::error::SceneRuntimeError;
use crate::events::{
    EventFilter, EventRecord, Events, EventsSnapshot, SubscriptionSnapshot, MAX_EVENT_CAPACITY,
    MAX_SUBSCRIPTIONS,
};
use crate::resources::{Resources, MAX_RESOURCES};
use crate::schedule::{validate_system_name, MAX_SYSTEMS};
use crate::time::{SimTime, MAX_FIXED_DT_NS};
use crate::timer::Timer;
use crate::timers::{Timers, MAX_TIMERS};

/// Largest accepted checkpoint text document (32 MiB).
pub const MAX_CHECKPOINT_BYTES: usize = 32 * 1024 * 1024;

/// Exact first line of a version 1 checkpoint text document.
pub const CHECKPOINT_HEADER: &str = "trit-scene-runtime-checkpoint 1";

/// Exact first line of a version 2 checkpoint text document.
pub const CHECKPOINT_HEADER_V2: &str = "trit-scene-runtime-checkpoint 2";

/// Largest accepted state text of a single system in a checkpoint (256 KiB).
pub const MAX_SYSTEM_STATE_BYTES: usize = 256 * 1024;

/// Largest accepted sum of all system state texts in one checkpoint (32 MiB).
pub const MAX_SYSTEM_STATES_BYTES: usize = 32 * 1024 * 1024;

fn invalid(message: impl Into<String>) -> SceneRuntimeError {
    SceneRuntimeError::InvalidCheckpoint(message.into())
}

/// A complete, validated snapshot of a runtime's persistent state.
///
/// # Captured state
///
/// - The scene as canonical text ([`Scene::to_text`], bounded by
///   [`Scene::try_to_text`]).
/// - Named [`Resources`].
/// - The runtime [`Events`] queue: capacity, queued records, dropped and
///   emitted counters, the event sequence number, the next subscription id and
///   every subscription (filter, cursor and missed counter).
/// - Named [`Timers`] (each timer's full state).
/// - The [`SimTime`] clock, the accumulator remainder and the cumulative
///   dropped-step counter.
/// - The private state reported by registered systems ([`crate::System::save_state`]
///   / [`crate::ParallelSystem::save_state`]), keyed by registered system name
///   in a [`BTreeMap`] (ascending byte order).
///
/// # Not captured
///
/// The [`crate::Schedule`] itself (which systems exist, their stage, order
/// constraints, enabled flag and code) is never part of a checkpoint and is
/// never replaced by [`crate::SceneRuntime::restore_checkpoint`]. Systems are
/// only restored through their own `load_state` method when the checkpoint
/// carries system states; see [`crate::System`] for the ordering, limits and
/// failure-atomicity contract. In particular, only the runtime-owned
/// [`Timers`] collection is captured: a [`Timer`] kept inside a system's own
/// state is system state and must be serialized by that system itself.
/// `last_report` is not stored and becomes `None` after restore. The last
/// change report is not stored and is reset to an empty report at the restored
/// tick. The scene's own lifecycle event queue (`SceneEvent`s) and its
/// `dropped_events` counter are not part of the canonical scene text:
/// restoring parses the scene with [`Scene::from_text`], so the restored scene
/// starts with default limits, an empty lifecycle event queue and zero dropped
/// scene events.
#[derive(Clone, Debug)]
pub struct SceneRuntimeCheckpoint {
    pub(crate) scene_text: String,
    pub(crate) resources: Resources,
    pub(crate) events: Events,
    pub(crate) timers: Timers,
    pub(crate) time: SimTime,
    pub(crate) accumulator_ns: u64,
    pub(crate) dropped_steps: u64,
    pub(crate) system_states: BTreeMap<String, String>,
    /// `true` when this checkpoint was parsed from version 2 text: `to_text`
    /// then keeps emitting version 2 even if the state map is empty.
    pub(crate) emit_v2: bool,
}

/// Checkpoints compare by captured state: scene, resources, events, timers,
/// clock, accumulator, dropped steps and system states. The text version a
/// checkpoint emits (`to_text` vs `to_text_v2`) is not part of its state, so a
/// version 1 checkpoint and a version 2 checkpoint with the same data and no
/// system states compare equal.
impl PartialEq for SceneRuntimeCheckpoint {
    fn eq(&self, other: &Self) -> bool {
        self.scene_text == other.scene_text
            && self.resources == other.resources
            && self.events == other.events
            && self.timers == other.timers
            && self.time == other.time
            && self.accumulator_ns == other.accumulator_ns
            && self.dropped_steps == other.dropped_steps
            && self.system_states == other.system_states
    }
}

impl Eq for SceneRuntimeCheckpoint {}

impl SceneRuntimeCheckpoint {
    /// The captured canonical scene text.
    #[must_use]
    pub fn scene_text(&self) -> &str {
        &self.scene_text
    }

    /// The captured named resources.
    #[must_use]
    pub fn resources(&self) -> &Resources {
        &self.resources
    }

    /// The captured runtime event queue including counters, sequence number
    /// and subscriptions.
    #[must_use]
    pub fn events(&self) -> &Events {
        &self.events
    }

    /// The captured named timers.
    #[must_use]
    pub fn timers(&self) -> &Timers {
        &self.timers
    }

    /// The captured simulation clock.
    #[must_use]
    pub fn time(&self) -> SimTime {
        self.time
    }

    /// The configured fixed step stored in the captured clock, in nanoseconds.
    #[must_use]
    pub fn fixed_dt_ns(&self) -> u64 {
        self.time.fixed_dt_ns
    }

    /// The captured accumulator remainder in nanoseconds.
    #[must_use]
    pub fn accumulator_ns(&self) -> u64 {
        self.accumulator_ns
    }

    /// The captured cumulative dropped-step counter.
    #[must_use]
    pub fn dropped_steps(&self) -> u64 {
        self.dropped_steps
    }

    /// The captured private state of registered systems, keyed by registered
    /// system name in ascending byte order.
    ///
    /// A map entry with an empty string value is a real state (`Some("")` from
    /// `save_state`) and is distinct from a missing entry (`None`).
    #[must_use]
    pub fn system_states(&self) -> &BTreeMap<String, String> {
        &self.system_states
    }

    /// Text format version emitted by [`SceneRuntimeCheckpoint::to_text`]:
    /// `2` when this checkpoint carries any system state or was parsed from /
    /// converted to version 2 text, `1` otherwise.
    #[must_use]
    pub fn format_version(&self) -> u32 {
        if self.emit_v2 || !self.system_states.is_empty() {
            2
        } else {
            1
        }
    }

    /// Returns a copy of this checkpoint with `system_states` attached.
    ///
    /// Every name must satisfy the schedule's system-name rule (1..=64 bytes,
    /// no control characters), each state must be at most
    /// [`MAX_SYSTEM_STATE_BYTES`] and the sum of all states must be at most
    /// [`MAX_SYSTEM_STATES_BYTES`]; violations return
    /// [`SceneRuntimeError::InvalidSystemState`]. Attaching a non-empty map
    /// makes [`SceneRuntimeCheckpoint::to_text`] emit version 2 text; attaching
    /// an empty map leaves the emitted version unchanged. This builder does
    /// not check the names against any schedule.
    pub fn with_system_states(
        mut self,
        system_states: BTreeMap<String, String>,
    ) -> Result<Self, SceneRuntimeError> {
        validate_system_state_map(&system_states)?;
        if !system_states.is_empty() {
            self.emit_v2 = true;
        }
        self.system_states = system_states;
        Ok(self)
    }

    /// Serializes the checkpoint deterministically as canonical text.
    ///
    /// The emitted version depends on the captured state:
    ///
    /// - Version 2 text when the checkpoint carries at least one system state
    ///   or was parsed from version 2 text (see
    ///   [`SceneRuntimeCheckpoint::format_version`]).
    /// - Version 1 text otherwise, byte-identical to the historical format
    ///   (no `system_states` section). A stateless runtime checkpoint therefore
    ///   keeps producing the exact version 1 bytes.
    ///
    /// The output is canonical and byte-stable: parsing it with
    /// [`SceneRuntimeCheckpoint::from_text`] and serializing the result again
    /// produces identical bytes. This method cannot fail; use
    /// [`SceneRuntimeCheckpoint::try_to_text`] to enforce
    /// [`MAX_CHECKPOINT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        self.render_text(self.format_version() == 2)
    }

    /// Like [`SceneRuntimeCheckpoint::to_text`], but rejects a document above
    /// [`MAX_CHECKPOINT_BYTES`] with
    /// [`SceneRuntimeError::CheckpointTooLarge`].
    pub fn try_to_text(&self) -> Result<String, SceneRuntimeError> {
        self.check_serialized_size(self.to_text())
    }

    /// Serializes the checkpoint deterministically as canonical version 2
    /// text, even when it has no system states (the v2 text then contains
    /// `system_states 0`).
    ///
    /// Used for migration: a version 1 checkpoint upgraded with `to_text_v2`
    /// parses back as version 2 and keeps emitting version 2 from
    /// [`SceneRuntimeCheckpoint::to_text`].
    #[must_use]
    pub fn to_text_v2(&self) -> String {
        self.render_text(true)
    }

    /// Like [`SceneRuntimeCheckpoint::to_text_v2`], but rejects a document
    /// above [`MAX_CHECKPOINT_BYTES`] with
    /// [`SceneRuntimeError::CheckpointTooLarge`].
    pub fn try_to_text_v2(&self) -> Result<String, SceneRuntimeError> {
        self.check_serialized_size(self.to_text_v2())
    }

    fn check_serialized_size(&self, text: String) -> Result<String, SceneRuntimeError> {
        if text.len() > MAX_CHECKPOINT_BYTES {
            return Err(SceneRuntimeError::CheckpointTooLarge {
                bytes: text.len(),
                limit: MAX_CHECKPOINT_BYTES,
            });
        }
        Ok(text)
    }

    fn render_text(&self, v2: bool) -> String {
        let mut out = String::new();
        out.push_str(if v2 {
            CHECKPOINT_HEADER_V2
        } else {
            CHECKPOINT_HEADER
        });
        out.push('\n');
        let _ = writeln!(
            out,
            "time {} {} {} {}",
            self.time.tick, self.time.elapsed_ns, self.time.delta_ns, self.time.fixed_dt_ns
        );
        let _ = writeln!(out, "accumulator_ns {}", self.accumulator_ns);
        let _ = writeln!(out, "dropped_steps {}", self.dropped_steps);

        let _ = writeln!(out, "resources {}", self.resources.len());
        for (name, value) in self.resources.iter() {
            out.push_str("resource ");
            out.push_str(name);
            out.push(' ');
            encode_value(value, &mut out);
            out.push('\n');
        }

        let _ = writeln!(out, "timers {}", self.timers.len());
        for (name, timer) in self.timers.iter() {
            let _ = writeln!(
                out,
                "timer {name} {} {} {} {} {} {} {}",
                timer.duration_ns(),
                bool_text(timer.is_repeating()),
                timer.elapsed_ns(),
                timer.total_elapsed_ns(),
                timer.times_finished(),
                bool_text(timer.is_paused()),
                bool_text(timer.is_finished()),
            );
        }

        let events = self.events.snapshot_parts();
        let _ = writeln!(out, "events_capacity {}", events.capacity);
        let _ = writeln!(out, "events_dropped {}", events.dropped);
        let _ = writeln!(out, "events_emitted_total {}", events.emitted_total);
        let _ = writeln!(out, "events_next_seq {}", events.next_seq);
        let _ = writeln!(
            out,
            "events_next_subscription_id {}",
            events.next_subscription_id
        );
        let _ = writeln!(out, "events {}", events.queue.len());
        let first_seq = events.next_seq.saturating_sub(events.queue.len() as u64);
        for (index, record) in events.queue.iter().enumerate() {
            let seq = first_seq.saturating_add(index as u64);
            let _ = write!(out, "event {seq} {} {} ", record.tick, record.name);
            encode_value(&record.payload, &mut out);
            out.push('\n');
        }
        let _ = writeln!(out, "subscriptions {}", events.subscriptions.len());
        for subscription in &events.subscriptions {
            let _ = write!(
                out,
                "subscription {} {} {} ",
                subscription.id, subscription.next_seq, subscription.missed
            );
            match &subscription.filter {
                EventFilter::All => out.push_str("all"),
                EventFilter::Name(name) => {
                    out.push_str("name ");
                    out.push_str(name);
                }
            }
            out.push('\n');
        }

        if v2 {
            let _ = writeln!(out, "system_states {}", self.system_states.len());
            for (name, state) in &self.system_states {
                out.push_str("system ");
                encode_escaped_string(name, &mut out);
                let _ = writeln!(out, " {}", state.len());
                out.push_str(state);
                out.push('\n');
            }
        }

        let _ = writeln!(out, "scene_bytes {}", self.scene_text.len());
        out.push_str(&self.scene_text);
        out
    }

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

/// Validates a system-state map outside of text parsing: names must satisfy
/// the schedule's system-name rule, each state must fit
/// [`MAX_SYSTEM_STATE_BYTES`], the sum must fit [`MAX_SYSTEM_STATES_BYTES`]
/// and the number of entries must fit [`MAX_SYSTEMS`].
pub(crate) fn validate_system_state_map(
    system_states: &BTreeMap<String, String>,
) -> Result<(), SceneRuntimeError> {
    if system_states.len() > MAX_SYSTEMS {
        let system = system_states
            .keys()
            .nth(MAX_SYSTEMS)
            .cloned()
            .unwrap_or_default();
        return Err(SceneRuntimeError::InvalidSystemState {
            system,
            message: format!(
                "system state count {} exceeds the limit of {MAX_SYSTEMS}",
                system_states.len()
            ),
        });
    }
    let mut total = 0usize;
    for (name, state) in system_states {
        validate_system_name(name).map_err(|_| SceneRuntimeError::InvalidSystemState {
            system: name.clone(),
            message: format!("invalid system name {name:?}"),
        })?;
        if state.len() > MAX_SYSTEM_STATE_BYTES {
            return Err(SceneRuntimeError::InvalidSystemState {
                system: name.clone(),
                message: format!(
                    "state of {} bytes exceeds the {MAX_SYSTEM_STATE_BYTES}-byte limit",
                    state.len()
                ),
            });
        }
        total = total.checked_add(state.len()).ok_or_else(|| {
            SceneRuntimeError::InvalidSystemState {
                system: name.clone(),
                message: "total system state size overflow".to_owned(),
            }
        })?;
        if total > MAX_SYSTEM_STATES_BYTES {
            return Err(SceneRuntimeError::InvalidSystemState {
                system: name.clone(),
                message: format!(
                    "total system state exceeds the {MAX_SYSTEM_STATES_BYTES}-byte limit"
                ),
            });
        }
    }
    Ok(())
}

fn bool_text(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn push_escaped_char(ch: char, out: &mut String) {
    match ch {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        ch if ch.is_control() => {
            let _ = write!(out, "\\u{{{:x}}}", ch as u32);
        }
        ch => out.push(ch),
    }
}

fn encode_escaped_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        push_escaped_char(ch, out);
    }
    out.push('"');
}

fn encode_value(value: &ComponentValue, out: &mut String) {
    match value {
        ComponentValue::Null => out.push_str("null"),
        ComponentValue::Bool(true) => out.push_str("true"),
        ComponentValue::Bool(false) => out.push_str("false"),
        ComponentValue::Int(number) => {
            let _ = write!(out, "int:{number}");
        }
        ComponentValue::Float(number) => {
            let _ = write!(out, "float:{number}");
        }
        ComponentValue::Text(text) => {
            out.push_str("text:");
            encode_escaped_string(text, out);
        }
        ComponentValue::Vec3i([x, y, z]) => {
            let _ = write!(out, "vec3i({x},{y},{z})");
        }
        ComponentValue::List(items) => {
            out.push_str("list[");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                encode_value(item, out);
            }
            out.push(']');
        }
        ComponentValue::Map(entries) => {
            out.push_str("map{");
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                encode_escaped_string(key, out);
                out.push(':');
                encode_value(item, out);
            }
            out.push('}');
        }
    }
}

fn parse_canonical_i64(token: &str, what: &str) -> Result<i64, String> {
    if token.is_empty() {
        return Err(format!("{what} is missing"));
    }
    let value: i64 = token
        .parse()
        .map_err(|_| format!("{what} {token:?} is not an i64"))?;
    if value.to_string() != token {
        return Err(format!("{what} {token:?} is not written canonically"));
    }
    Ok(value)
}

fn parse_canonical_u64(token: &str, what: &str, line: usize) -> Result<u64, SceneRuntimeError> {
    if token.is_empty() {
        return Err(invalid(format!("line {line}: {what} is missing")));
    }
    let value: u64 = token
        .parse()
        .map_err(|_| invalid(format!("line {line}: {what} {token:?} is not a u64")))?;
    if value.to_string() != token {
        return Err(invalid(format!(
            "line {line}: {what} {token:?} is not written canonically"
        )));
    }
    Ok(value)
}

/// Parses one canonical double-quoted string token at the start of `input`
/// using the same strict grammar as component value strings, returning the
/// decoded text and the unconsumed remainder.
fn parse_canonical_quoted_token(input: &str) -> Result<(String, &str), String> {
    let mut parser = ValueParser::new(input);
    let value = parser.parse_string()?;
    Ok((value, parser.remaining()))
}

fn parse_usize(token: &str, what: &str, line: usize) -> Result<usize, SceneRuntimeError> {
    let value = parse_canonical_u64(token, what, line)?;
    usize::try_from(value)
        .map_err(|_| invalid(format!("line {line}: {what} {token:?} is out of range")))
}

fn parse_bool(token: &str, what: &str, line: usize) -> Result<bool, SceneRuntimeError> {
    match token {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(invalid(format!(
            "line {line}: {what} must be `true` or `false`, found {token:?}"
        ))),
    }
}

struct ValueParser<'a> {
    input: &'a str,
    position: usize,
    nodes: usize,
    text_bytes: usize,
}

impl<'a> ValueParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            position: 0,
            nodes: 0,
            text_bytes: 0,
        }
    }

    fn remaining(&self) -> &'a str {
        &self.input[self.position..]
    }

    fn eat(&mut self, literal: &str) -> bool {
        if self.remaining().starts_with(literal) {
            self.position += literal.len();
            true
        } else {
            false
        }
    }

    fn expect_char(&mut self, expected: char) -> Result<(), String> {
        if self.remaining().starts_with(expected) {
            self.position += expected.len_utf8();
            Ok(())
        } else {
            Err(format!("expected {expected:?}"))
        }
    }

    fn take_atom(&mut self) -> &'a str {
        let bytes = self.remaining().as_bytes();
        let mut end = 0usize;
        while end < bytes.len() && !matches!(bytes[end], b',' | b']' | b'}' | b')') {
            end += 1;
        }
        let atom = &self.remaining()[..end];
        self.position += end;
        atom
    }

    fn push_char(&mut self, out: &mut String, ch: char) -> Result<(), String> {
        if out.len() + ch.len_utf8() > MAX_STRING_BYTES {
            return Err(format!("string exceeds the {MAX_STRING_BYTES}-byte limit"));
        }
        self.text_bytes = self.text_bytes.saturating_add(ch.len_utf8());
        if self.text_bytes > MAX_VALUE_TEXT_BYTES {
            return Err(format!(
                "value text exceeds the {MAX_VALUE_TEXT_BYTES}-byte limit"
            ));
        }
        out.push(ch);
        Ok(())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect_char('"')?;
        let mut out = String::new();
        loop {
            let Some(ch) = self.remaining().chars().next() else {
                return Err("unterminated string".to_owned());
            };
            match ch {
                '"' => {
                    self.position += 1;
                    return Ok(out);
                }
                '\\' => {
                    let start = self.position;
                    self.position += 1;
                    let Some(escape) = self.remaining().chars().next() else {
                        return Err("unterminated escape sequence".to_owned());
                    };
                    self.position += escape.len_utf8();
                    let decoded = match escape {
                        '\\' => '\\',
                        '"' => '"',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'u' => {
                            self.expect_char('{')?;
                            let mut digits = String::new();
                            loop {
                                let Some(next) = self.remaining().chars().next() else {
                                    return Err("unterminated \\u{...} escape".to_owned());
                                };
                                if next == '}' {
                                    self.position += 1;
                                    break;
                                }
                                let valid = next.is_ascii_digit() || ('a'..='f').contains(&next);
                                if !valid {
                                    return Err(format!(
                                        "invalid or non-canonical hex digit {next:?} in \\u{{...}} escape"
                                    ));
                                }
                                digits.push(next);
                                if digits.len() > 6 {
                                    return Err("\\u{...} escape has more than 6 digits".to_owned());
                                }
                                self.position += 1;
                            }
                            if digits.is_empty() {
                                return Err("\\u{} escape has no digits".to_owned());
                            }
                            if digits.len() > 1 && digits.starts_with('0') {
                                return Err("\\u{...} escape has leading zeros".to_owned());
                            }
                            let value = u32::from_str_radix(&digits, 16)
                                .map_err(|_| format!("invalid \\u{{{digits}}} escape"))?;
                            let Some(decoded) = char::from_u32(value) else {
                                return Err(format!(
                                    "\\u{{{value:x}}} is not a Unicode scalar value"
                                ));
                            };
                            decoded
                        }
                        other => return Err(format!("illegal escape \\{other}")),
                    };
                    let mut canonical = String::new();
                    push_escaped_char(decoded, &mut canonical);
                    if canonical != self.input[start..self.position] {
                        return Err(format!(
                            "non-canonical string escape {:?}",
                            &self.input[start..self.position]
                        ));
                    }
                    self.push_char(&mut out, decoded)?;
                }
                ch if ch.is_control() => {
                    return Err(format!(
                        "raw control character U+{:04X} in string",
                        ch as u32
                    ));
                }
                ch => {
                    self.position += ch.len_utf8();
                    self.push_char(&mut out, ch)?;
                }
            }
        }
    }

    fn parse_i64_atom(&mut self, what: &str) -> Result<i64, String> {
        let token = self.take_atom();
        parse_canonical_i64(token, what)
    }

    fn parse_value(&mut self, depth: usize) -> Result<ComponentValue, String> {
        if depth > MAX_VALUE_DEPTH {
            return Err(format!(
                "value nesting exceeds the depth limit of {MAX_VALUE_DEPTH}"
            ));
        }
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_VALUE_NODES {
            return Err(format!("value exceeds the {MAX_VALUE_NODES}-node limit"));
        }
        if self.eat("null") {
            Ok(ComponentValue::Null)
        } else if self.eat("true") {
            Ok(ComponentValue::Bool(true))
        } else if self.eat("false") {
            Ok(ComponentValue::Bool(false))
        } else if self.eat("int:") {
            let token = self.take_atom();
            Ok(ComponentValue::Int(parse_canonical_i64(token, "int")?))
        } else if self.eat("float:") {
            let token = self.take_atom();
            if token.is_empty()
                || token
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control())
            {
                return Err(format!("invalid float {token:?}"));
            }
            let value: f64 = token
                .parse()
                .map_err(|_| format!("invalid float {token:?}"))?;
            if !value.is_finite() {
                return Err(format!("float {token:?} is not finite"));
            }
            if value.to_string() != token {
                return Err(format!("float {token:?} is not written canonically"));
            }
            Ok(ComponentValue::Float(value))
        } else if self.eat("text:") {
            Ok(ComponentValue::Text(self.parse_string()?))
        } else if self.eat("vec3i(") {
            let x = self.parse_i64_atom("vec3i x")?;
            self.expect_char(',')?;
            let y = self.parse_i64_atom("vec3i y")?;
            self.expect_char(',')?;
            let z = self.parse_i64_atom("vec3i z")?;
            self.expect_char(')')?;
            Ok(ComponentValue::Vec3i([x, y, z]))
        } else if self.eat("list[") {
            let mut items = Vec::new();
            if self.eat("]") {
                return Ok(ComponentValue::List(items));
            }
            loop {
                if items.len() >= MAX_COLLECTION_LEN {
                    return Err(format!("list exceeds the {MAX_COLLECTION_LEN}-entry limit"));
                }
                items.push(self.parse_value(depth + 1)?);
                if self.eat(",") {
                    continue;
                }
                if self.eat("]") {
                    break;
                }
                return Err("expected ',' or ']' in list".to_owned());
            }
            Ok(ComponentValue::List(items))
        } else if self.eat("map{") {
            let mut entries: BTreeMap<String, ComponentValue> = BTreeMap::new();
            if self.eat("}") {
                return Ok(ComponentValue::Map(entries));
            }
            loop {
                if entries.len() >= MAX_COLLECTION_LEN {
                    return Err(format!("map exceeds the {MAX_COLLECTION_LEN}-entry limit"));
                }
                let key = self.parse_string()?;
                self.expect_char(':')?;
                let value = self.parse_value(depth + 1)?;
                if entries
                    .keys()
                    .next_back()
                    .is_some_and(|previous| previous >= &key)
                {
                    return Err(format!(
                        "map key {key:?} is duplicated or out of ascending order"
                    ));
                }
                entries.insert(key, value);
                if self.eat(",") {
                    continue;
                }
                if self.eat("}") {
                    break;
                }
                return Err("expected ',' or '}' in map".to_owned());
            }
            Ok(ComponentValue::Map(entries))
        } else {
            Err("expected a component value".to_owned())
        }
    }

    fn finish(self) -> Result<(), String> {
        if self.position == self.input.len() {
            Ok(())
        } else {
            Err(format!(
                "trailing characters after value: {:?}",
                self.remaining()
            ))
        }
    }
}

fn parse_value_text(text: &str, line: usize) -> Result<ComponentValue, SceneRuntimeError> {
    let mut parser = ValueParser::new(text);
    let value = parser
        .parse_value(0)
        .map_err(|message| invalid(format!("line {line}: {message}")))?;
    parser
        .finish()
        .map_err(|message| invalid(format!("line {line}: {message}")))?;
    value
        .validate()
        .map_err(|error| invalid(format!("line {line}: invalid value: {error}")))?;
    Ok(value)
}

struct LineReader<'a> {
    text: &'a str,
    position: usize,
    line_number: usize,
}

impl<'a> LineReader<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            position: 0,
            line_number: 0,
        }
    }

    fn peek_line_number(&self) -> usize {
        self.line_number + 1
    }

    fn line_number(&self) -> usize {
        self.line_number
    }

    fn next_line(&mut self) -> Result<&'a str, SceneRuntimeError> {
        if self.position >= self.text.len() {
            return Err(invalid(format!(
                "line {}: unexpected end of checkpoint",
                self.line_number + 1
            )));
        }
        let rest = &self.text[self.position..];
        let Some(end) = rest.find('\n') else {
            return Err(invalid(format!(
                "line {}: line is not terminated by a newline",
                self.line_number + 1
            )));
        };
        let line = &rest[..end];
        if line.contains('\r') {
            return Err(invalid(format!(
                "line {}: raw carriage return is not allowed",
                self.line_number + 1
            )));
        }
        self.position += end + 1;
        self.line_number += 1;
        Ok(line)
    }

    fn remaining(&self) -> &'a str {
        &self.text[self.position..]
    }

    /// Reads a length-prefixed block of exactly `len` UTF-8 bytes starting at
    /// the current position, followed by exactly one `\n` terminator.
    ///
    /// `header_line` is the line number of the block header, used in errors.
    /// The block bytes are arbitrary UTF-8 (they may contain newlines and
    /// control characters); a length that splits a code point, truncation and
    /// a missing terminator are rejected.
    fn read_block(
        &mut self,
        len: usize,
        what: &str,
        header_line: usize,
    ) -> Result<&'a str, SceneRuntimeError> {
        let start = self.position;
        let end = start.checked_add(len).ok_or_else(|| {
            invalid(format!(
                "line {header_line}: {what} length {len} overflows the document position"
            ))
        })?;
        if end > self.text.len() {
            return Err(invalid(format!(
                "line {header_line}: {what} is truncated (expected {len} bytes, found {})",
                self.text.len() - start
            )));
        }
        let block = self.text.get(start..end).ok_or_else(|| {
            invalid(format!(
                "line {header_line}: {what} length {len} splits a UTF-8 code point"
            ))
        })?;
        if self.text.as_bytes().get(end) != Some(&b'\n') {
            return Err(invalid(format!(
                "line {header_line}: {what} must be followed by a single newline terminator"
            )));
        }
        self.position = end + 1;
        let embedded_newlines = block.bytes().filter(|&byte| byte == b'\n').count();
        self.line_number = self.line_number.saturating_add(1 + embedded_newlines);
        Ok(block)
    }

    fn tokens_exact(
        &mut self,
        keyword: &str,
        count: usize,
    ) -> Result<(usize, Vec<&'a str>, &'a str), SceneRuntimeError> {
        let line_no = self.peek_line_number();
        let line = self.next_line()?;
        let rest = line
            .strip_prefix(keyword)
            .and_then(|rest| rest.strip_prefix(' '))
            .ok_or_else(|| {
                invalid(format!(
                    "line {line_no}: expected `{keyword} ...`, found {line:?}"
                ))
            })?;
        let tokens: Vec<&str> = rest.split(' ').collect();
        if tokens.len() != count || tokens.iter().any(|token| token.is_empty()) {
            return Err(invalid(format!(
                "line {line_no}: `{keyword}` expects {count} field(s), found {line:?}"
            )));
        }
        Ok((line_no, tokens, line))
    }

    fn scalar_u64(&mut self, keyword: &str) -> Result<u64, SceneRuntimeError> {
        let (line_no, tokens, _) = self.tokens_exact(keyword, 1)?;
        parse_canonical_u64(tokens[0], keyword, line_no)
    }

    fn scalar_usize(&mut self, keyword: &str) -> Result<usize, SceneRuntimeError> {
        let (line_no, tokens, _) = self.tokens_exact(keyword, 1)?;
        parse_usize(tokens[0], keyword, line_no)
    }
}
