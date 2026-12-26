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

mod api;
mod codec;
mod decode;
mod serialize;
mod types;

pub(crate) use self::codec::validate_system_state_map;
use self::codec::*;
use self::types::*;
pub use self::types::{
    SceneRuntimeCheckpoint, CHECKPOINT_HEADER, CHECKPOINT_HEADER_V2, MAX_CHECKPOINT_BYTES,
    MAX_SYSTEM_STATES_BYTES, MAX_SYSTEM_STATE_BYTES,
};
