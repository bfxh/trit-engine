//! Self-contained binary codec for full snapshots and deltas, plus a snapshot
//! history that chooses between the two.
//!
//! # Wire format (`TRITNCD1`)
//!
//! All integers are unsigned LEB128 varints unless noted; signed values are
//! zigzag-encoded (`(v << 1) ^ (v >> 63)`) before the varint. Varints must be
//! canonical: no overlong encodings, no value above `u64::MAX`.
//!
//! ```text
//! header  := b"TRITNCD1"          magic, 8 bytes
//!            kind  (u8)           0 = full, 1 = delta
//!            version (u8)         1
//! full    := tick (varint)
//!            entity_count (varint, <= 4096)
//!            entity_count * entity
//! entity  := id (varint, != 0, ascending)
//!            component_count (varint, <= 64)
//!            component_count * (name, value)   (name ascending)
//! name    := byte_len (varint, 1..=64), UTF-8 bytes ([a-z0-9_.-])
//! delta   := base_tick (varint)
//!            tick (varint)
//!            removed_entity_count (varint, <= 4096)
//!            removed_entity_count * id (varint, != 0, ascending)
//!            entity_count (varint, <= 4096)
//!            entity_count * (
//!                id (varint, != 0, ascending)
//!                added_count (varint, <= 64), component_count * (name, value)
//!                modified_count (varint, <= 64), component_count * (name, value)
//!                removed_component_count (varint, <= 64), removed_component_count * name
//!            )
//! value   := tag (u8) payload
//!    0 null
//!    1 bool: 1 payload byte (0 = false, 1 = true)
//!    2 int:  zigzag varint
//!    3 float: 8 bytes, little-endian IEEE-754 bits, must be finite
//!    4 text: byte_len (varint, <= 4096), UTF-8 bytes
//!    5 vec3i: three zigzag varints (x, y, z)
//!    6 list: count (varint, <= 1024), count * value
//!    7 map:  count (varint, <= 1024), count * (byte_len + key bytes, value);
//!            keys strictly ascending by byte order
//! ```
//!
//! The encoder writes entities, components, removed entities, removed
//! components and map keys in ascending order and canonicalises `-0.0` to
//! `+0.0`, so equal inputs always produce identical bytes. The decoder is
//! strict: it rejects wrong magic, unknown kind or version tags, unknown value
//! tags, invalid booleans, non-finite floats, invalid UTF-8, zero entity ids,
//! duplicate or unsorted entries, oversized length prefixes (checked against
//! both the hard limits and the remaining input before allocating), varint
//! overflows, trailing bytes and truncated input. Messages larger than
//! [`MAX_SNAPSHOT_BYTES`] are refused before decoding or after encoding.

use std::cmp::Ordering;
use std::collections::{BTreeMap, VecDeque};

use trit_scene::{
    is_valid_component_name, ComponentValue, EntityId, MAX_COLLECTION_LEN,
    MAX_COMPONENT_NAME_BYTES, MAX_STRING_BYTES, MAX_VALUE_DEPTH, MAX_VALUE_NODES,
    MAX_VALUE_TEXT_BYTES,
};

use crate::error::NetcodeError;
use crate::snapshot::{
    compute_delta, EntityDelta, ReplicationSnapshot, SnapshotDelta, MAX_COMPONENTS_PER_ENTITY,
    MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_ENTITIES,
};

mod decode;
mod history;
mod payload;
mod reader;
mod types;
mod writer;

use self::decode::*;
pub use self::history::SnapshotHistory;
pub use self::payload::{decode_delta, decode_encoded, decode_full, encode_delta, encode_full};
use self::reader::*;
use self::types::*;
pub use self::types::{
    DecodedSnapshot, EncodedSnapshot, SnapshotKind, DEFAULT_HISTORY_CAPACITY, FORMAT_VERSION,
    MAGIC, MAX_HISTORY_CAPACITY,
};
use self::writer::*;

#[cfg(test)]
mod tests;
