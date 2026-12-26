//! Deterministic, versioned text encoding for animation clips.
//!
//! Clip format (`trit-anim-clip 1`):
//!
//! ```text
//! trit-anim-clip 1
//! name "<escaped>"
//! duration_ns <u64>
//! track <entity> <property>
//! key <time_ns> <interpolation> <value>
//! ...                                  (one or more keys, strictly ascending)
//! end
//! marker <time_ns> "<escaped>"         (zero or more)
//! ```
//!
//! `<property>` is `translation`, `rotation`, `scale` or `component:<name>`.
//! Track blocks are written in ascending `(entity, property)` order
//! (`translation` < `rotation` < `scale` < `component:<name>`), markers in
//! strictly ascending `(time_ns, name)` order, and both may be absent.
//!
//! `<interpolation>` is one of `step`, `linear`, `easein`, `easeout`,
//! `easeinout`, `smoothstep`.
//!
//! `<value>` uses a compact single-token grammar:
//!
//! - `vec3i(<i64>,<i64>,<i64>)`
//! - `quat(<i32>,<i32>,<i32>,<i32>)`
//! - `scale(<i32>,<i32>,<i32>)`
//! - `float:<canonical>`
//! - `int:<i64>`
//! - `bool:true` / `bool:false`
//! - `text:"<escaped>"`
//!
//! Strings escape `\\`, `\"`, `\n`, `\r`, `\t` and other control characters as
//! `\u{hex}`; all other Unicode is written raw. Integers are written in plain
//! canonical decimal (no `+`, no leading zeros, no `-0`). Floats are written in
//! Rust's shortest round-trip decimal form (never exponent notation, `-0.0`
//! canonicalized to `0`); a float token is accepted only when it parses to a
//! finite value whose canonical rendering equals the token byte for byte.
//!
//! Parsing is strict: header, names, canonical numbers, canonical track and
//! marker order, escapes, value grammar, property/value type agreement,
//! quaternion unit norms, positive scales, finite floats, limits, the `end`
//! terminator and the absence of trailing data are all checked before a clip is
//! built. Failures never yield a partial clip. A single trailing newline is
//! accepted and always written.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_scene::{validate_component_name, EntityId, COMPONENT_TRANSFORM};

use crate::clip::{
    check_keyframe_value, validate_name, AnimationClip, Interpolation, Keyframe, KeyframeValue,
    Marker, Track, TrackProperty, TrackTarget, MAX_CLIP_TEXT_BYTES, MAX_DURATION_NS,
    MAX_KEYFRAMES_PER_TRACK, MAX_KEYFRAME_TEXT_BYTES, MAX_MARKERS, MAX_NAME_BYTES,
    MAX_TOTAL_KEYFRAMES, MAX_TRACKS,
};
use crate::error::AnimError;

mod clip_codec;
mod encode;
mod tokens;
mod values;

use self::encode::*;
pub(crate) use self::encode::{document_lines_with_limit, parse_error, push_escaped_string};
pub use self::encode::{CLIP_FORMAT_VERSION, CLIP_HEADER};
pub(crate) use self::tokens::{
    canonical_f32, canonical_f64, parse_canonical_bool, parse_canonical_bounded_u64,
    parse_canonical_f32, parse_entity_token, parse_name_token, parse_quoted_full, split_tokens,
};
use self::values::*;
pub(crate) use self::values::{parse_canonical_f64, parse_canonical_i32, parse_canonical_u64};
