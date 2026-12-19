//! Versioned binary persistence for [`SceneReplay`].
//!
//! # Format (version 1)
//!
//! The scene replay format is independent from the world replay format. All
//! integer fields are little-endian. The file starts with a 27-byte header:
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 15   | magic `TRITSCENEREPLAY` (ASCII) |
//! | 15     | 4    | format version (`u32`, currently `1`) |
//! | 19     | 8    | checksum: FNV-1a 64 of every byte after this field |
//! | 27     | ...  | payload |
//!
//! Payload, in order:
//!
//! - `dt_ns` (`u64`, validated to be in `1..=MAX_DT_NS`);
//! - initial scene text: `u32` byte length followed by UTF-8 bytes;
//! - initial digest: 16 bytes ([`WorldDigest::as_bytes`]);
//! - frame count (`u32`, at most [`crate::MAX_FRAMES`]);
//! - frames, each: frame index (`u64`, consecutive from `0`), 16-byte digest,
//!   command count (`u32`, at most [`crate::MAX_COMMANDS_PER_FRAME`]), then
//!   commands tagged as described below.
//!
//! Command encoding (tag byte first, then payload):
//!
//! - `1` `Spawn`: optional parent entity (`u8` present + `u64`), optional name
//!   (`u8` present + `u32` length + UTF-8 bytes), optional transform (`u8`
//!   present + 52 bytes);
//! - `2` `Despawn`: entity (`u64`);
//! - `3` `SetParent`: entity (`u64`), optional parent entity;
//! - `4` `SetTransform`: entity (`u64`), transform (52 bytes);
//! - `5` `SetName`: entity (`u64`), name (`u32` length + UTF-8 bytes);
//! - `6` `SetVisible`: entity (`u64`), boolean (`u8`, `0` or `1`);
//! - `7` `SetComponent`: entity (`u64`), component name (`u32` length +
//!   UTF-8 bytes), component value (recursive value encoding);
//! - `8` `RemoveComponent`: entity (`u64`), component name;
//! - `9` `InstantiatePrefab`: optional parent entity, optional root transform
//!   override, prefab text (`u32` length + [`Prefab::to_text`] UTF-8 bytes);
//! - `10` `Signal`: text (`u32` length + UTF-8 bytes, at most
//!   [`crate::MAX_SIGNAL_BYTES`]).
//!
//! An optional entity is `0u8` for `None` or `1u8` followed by `u64` for
//! `Some`. A transform is `translation_mm` (`[i64; 3]`, 24 bytes),
//! `rotation_q30` (`[i32; 4]`, 16 bytes) and `scale_q16` (`[i32; 3]`, 12 bytes),
//! all little-endian.
//!
//! Component values are tagged recursively:
//!
//! - `0` `Null`;
//! - `1` `Bool(false)`, `2` `Bool(true)`;
//! - `3` `Int`: `i64` little-endian;
//! - `4` `Float`: `f64` bits little-endian (decoding rejects non-finite values);
//! - `5` `Text`: `u32` length + UTF-8 bytes;
//! - `6` `Vec3i`: three `i64` little-endian;
//! - `7` `List`: `u32` entry count followed by values;
//! - `8` `Map`: `u32` entry count followed by (`u32` key length + UTF-8 key
//!   bytes, value) pairs in key order.
//!
//! The checksum is a non-cryptographic change detector, not a signature.
//! Decoding is strict: every declared length and count is checked against its
//! hard limit and the remaining bytes before memory is allocated or bytes are
//! copied, component values are bounded by `trit-scene`'s depth, node, string and
//! text limits, truncated or trailing data is rejected, unknown tags, invalid
//! UTF-8, non-finite floats, duplicate or skipped frame indices, zero or
//! too-large `dt_ns`, oversized frames and bad prefab text are refused, and the
//! decoded initial scene text must parse and digest to the stored initial digest.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_scene::{
    ComponentValue, EntityId, Prefab, Scene, SceneError, Transform, MAX_COLLECTION_LEN,
    MAX_STRING_BYTES, MAX_TEXT_BYTES, MAX_VALUE_DEPTH, MAX_VALUE_NODES, MAX_VALUE_TEXT_BYTES,
};

use crate::digest::{digest_text, fnv1a_64, WorldDigest};
use crate::scene_command::SceneReplayCommand;
use crate::scene_replay::{validate_scene_dt, SceneReplay, SceneReplayError, SceneReplayFrame};
use crate::{
    MAX_COMMANDS_PER_FRAME, MAX_FRAMES, MAX_FRAME_COMMAND_BYTES, MAX_INITIAL_WORLD_BYTES,
    MAX_SCENE_REPLAY_BYTES, MAX_SIGNAL_BYTES,
};

/// File magic: `TRITSCENEREPLAY` (15 bytes).
pub(crate) const SCENE_MAGIC: &[u8; 15] = b"TRITSCENEREPLAY";
/// The only scene replay format version this crate writes and reads.
pub(crate) const SCENE_FORMAT_VERSION: u32 = 1;
/// Magic (15) + version (4) + checksum (8).
pub(crate) const SCENE_HEADER_LEN: usize = 15 + 4 + 8;
/// Frame index (8) + digest (16) + command count (4).
pub(crate) const SCENE_FRAME_OVERHEAD: usize = 8 + 16 + 4;
const DIGEST_LEN: usize = 16;
const TRANSFORM_LEN: usize = 24 + 16 + 12;

const TAG_SPAWN: u8 = 1;
const TAG_DESPAWN: u8 = 2;
const TAG_SET_PARENT: u8 = 3;
const TAG_SET_TRANSFORM: u8 = 4;
const TAG_SET_NAME: u8 = 5;
const TAG_SET_VISIBLE: u8 = 6;
const TAG_SET_COMPONENT: u8 = 7;
const TAG_REMOVE_COMPONENT: u8 = 8;
const TAG_INSTANTIATE_PREFAB: u8 = 9;
const TAG_SIGNAL: u8 = 10;

const VALUE_NULL: u8 = 0;
const VALUE_BOOL_FALSE: u8 = 1;
const VALUE_BOOL_TRUE: u8 = 2;
const VALUE_INT: u8 = 3;
const VALUE_FLOAT: u8 = 4;
const VALUE_TEXT: u8 = 5;
const VALUE_VEC3I: u8 = 6;
const VALUE_LIST: u8 = 7;
const VALUE_MAP: u8 = 8;

/// Encoded byte length of the payload fields that precede the frames.
pub(crate) fn scene_initial_payload_len(text_len: usize) -> usize {
    8 + 4 + text_len + DIGEST_LEN + 4
}

fn opt_entity_encoded_len(parent: Option<EntityId>) -> usize {
    1 + if parent.is_some() { 8 } else { 0 }
}

fn opt_transform_encoded_len(transform: Option<Transform>) -> usize {
    1 + if transform.is_some() {
        TRANSFORM_LEN
    } else {
        0
    }
}

fn opt_string_encoded_len(name: Option<&String>) -> usize {
    1 + match name {
        Some(text) => 4 + text.len(),
        None => 0,
    }
}

fn component_value_encoded_len(value: &ComponentValue) -> usize {
    match value {
        ComponentValue::Null | ComponentValue::Bool(_) => 1,
        ComponentValue::Int(_) | ComponentValue::Float(_) => 1 + 8,
        ComponentValue::Text(text) => 1 + 4 + text.len(),
        ComponentValue::Vec3i(_) => 1 + 24,
        ComponentValue::List(items) => {
            let mut len: usize = 1 + 4;
            for item in items {
                len = len.saturating_add(component_value_encoded_len(item));
            }
            len
        }
        ComponentValue::Map(entries) => {
            let mut len: usize = 1 + 4;
            for (key, item) in entries {
                len = len
                    .saturating_add(4)
                    .saturating_add(key.len())
                    .saturating_add(component_value_encoded_len(item));
            }
            len
        }
    }
}

/// Exact encoded byte length of one scene command (tag included).
pub(crate) fn scene_command_encoded_len(command: &SceneReplayCommand) -> usize {
    match command {
        SceneReplayCommand::Spawn {
            parent,
            name,
            transform,
        } => {
            1 + opt_entity_encoded_len(*parent)
                + opt_string_encoded_len(name.as_ref())
                + opt_transform_encoded_len(*transform)
        }
        SceneReplayCommand::Despawn { .. } => 1 + 8,
        SceneReplayCommand::SetParent { parent, .. } => 1 + 8 + opt_entity_encoded_len(*parent),
        SceneReplayCommand::SetTransform { .. } => 1 + 8 + TRANSFORM_LEN,
        SceneReplayCommand::SetName { name, .. } => 1 + 8 + 4 + name.len(),
        SceneReplayCommand::SetVisible { .. } => 1 + 8 + 1,
        SceneReplayCommand::SetComponent { name, value, .. } => {
            1 + 8 + 4 + name.len() + component_value_encoded_len(value)
        }
        SceneReplayCommand::RemoveComponent { name, .. } => 1 + 8 + 4 + name.len(),
        SceneReplayCommand::InstantiatePrefab {
            prefab,
            parent,
            root_local_override,
        } => {
            1 + opt_entity_encoded_len(*parent)
                + opt_transform_encoded_len(*root_local_override)
                + 4
                + prefab.to_text().len()
        }
        SceneReplayCommand::Signal(text) => 1 + 4 + text.len(),
    }
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_str(out: &mut Vec<u8>, text: &str) {
    push_u32(out, text.len() as u32);
    out.extend_from_slice(text.as_bytes());
}

fn push_opt_entity(out: &mut Vec<u8>, entity: Option<EntityId>) {
    match entity {
        None => out.push(0),
        Some(id) => {
            out.push(1);
            push_u64(out, id.get());
        }
    }
}

fn push_transform(out: &mut Vec<u8>, transform: &Transform) {
    for value in transform.translation_mm {
        push_i64(out, value);
    }
    for value in transform.rotation_q30 {
        push_i32(out, value);
    }
    for value in transform.scale_q16 {
        push_i32(out, value);
    }
}

fn push_opt_transform(out: &mut Vec<u8>, transform: Option<Transform>) {
    match transform {
        None => out.push(0),
        Some(transform) => {
            out.push(1);
            push_transform(out, &transform);
        }
    }
}

fn push_opt_string(out: &mut Vec<u8>, text: Option<&String>) {
    match text {
        None => out.push(0),
        Some(text) => {
            out.push(1);
            push_str(out, text);
        }
    }
}

fn encode_value(out: &mut Vec<u8>, value: &ComponentValue) {
    match value {
        ComponentValue::Null => out.push(VALUE_NULL),
        ComponentValue::Bool(false) => out.push(VALUE_BOOL_FALSE),
        ComponentValue::Bool(true) => out.push(VALUE_BOOL_TRUE),
        ComponentValue::Int(number) => {
            out.push(VALUE_INT);
            push_i64(out, *number);
        }
        ComponentValue::Float(number) => {
            out.push(VALUE_FLOAT);
            out.extend_from_slice(&number.to_bits().to_le_bytes());
        }
        ComponentValue::Text(text) => {
            out.push(VALUE_TEXT);
            push_str(out, text);
        }
        ComponentValue::Vec3i(values) => {
            out.push(VALUE_VEC3I);
            for value in *values {
                push_i64(out, value);
            }
        }
        ComponentValue::List(items) => {
            out.push(VALUE_LIST);
            push_u32(out, items.len() as u32);
            for item in items {
                encode_value(out, item);
            }
        }
        ComponentValue::Map(entries) => {
            out.push(VALUE_MAP);
            push_u32(out, entries.len() as u32);
            for (key, item) in entries {
                push_str(out, key);
                encode_value(out, item);
            }
        }
    }
}

fn encode_command(out: &mut Vec<u8>, command: &SceneReplayCommand) {
    match command {
        SceneReplayCommand::Spawn {
            parent,
            name,
            transform,
        } => {
            out.push(TAG_SPAWN);
            push_opt_entity(out, *parent);
            push_opt_string(out, name.as_ref());
            push_opt_transform(out, *transform);
        }
        SceneReplayCommand::Despawn { entity } => {
            out.push(TAG_DESPAWN);
            push_u64(out, entity.get());
        }
        SceneReplayCommand::SetParent { entity, parent } => {
            out.push(TAG_SET_PARENT);
            push_u64(out, entity.get());
            push_opt_entity(out, *parent);
        }
        SceneReplayCommand::SetTransform { entity, transform } => {
            out.push(TAG_SET_TRANSFORM);
            push_u64(out, entity.get());
            push_transform(out, transform);
        }
        SceneReplayCommand::SetName { entity, name } => {
            out.push(TAG_SET_NAME);
            push_u64(out, entity.get());
            push_str(out, name);
        }
        SceneReplayCommand::SetVisible { entity, visible } => {
            out.push(TAG_SET_VISIBLE);
            push_u64(out, entity.get());
            out.push(u8::from(*visible));
        }
        SceneReplayCommand::SetComponent {
            entity,
            name,
            value,
        } => {
            out.push(TAG_SET_COMPONENT);
            push_u64(out, entity.get());
            push_str(out, name);
            encode_value(out, value);
        }
        SceneReplayCommand::RemoveComponent { entity, name } => {
            out.push(TAG_REMOVE_COMPONENT);
            push_u64(out, entity.get());
            push_str(out, name);
        }
        SceneReplayCommand::InstantiatePrefab {
            prefab,
            parent,
            root_local_override,
        } => {
            out.push(TAG_INSTANTIATE_PREFAB);
            push_opt_entity(out, *parent);
            push_opt_transform(out, *root_local_override);
            push_str(out, &prefab.to_text());
        }
        SceneReplayCommand::Signal(text) => {
            out.push(TAG_SIGNAL);
            push_str(out, text);
        }
    }
}

/// A bounds-checked reader over the payload; every read fails with `Truncated`
/// instead of panicking or reading past the end.
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], SceneReplayError> {
        if self.remaining() < len {
            return Err(SceneReplayError::Truncated);
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.bytes[start..self.pos])
    }

    fn u8(&mut self) -> Result<u8, SceneReplayError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, SceneReplayError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, SceneReplayError> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(raw))
    }

    fn i64(&mut self) -> Result<i64, SceneReplayError> {
        Ok(self.u64()? as i64)
    }

    fn i32(&mut self) -> Result<i32, SceneReplayError> {
        Ok(self.u32()? as i32)
    }
}

fn digest_from_slice(bytes: &[u8]) -> WorldDigest {
    let mut raw = [0u8; DIGEST_LEN];
    raw.copy_from_slice(bytes);
    WorldDigest::from_bytes(raw)
}

fn read_opt_entity(cursor: &mut Cursor<'_>) -> Result<Option<EntityId>, SceneReplayError> {
    match cursor.u8()? {
        0 => Ok(None),
        1 => Ok(Some(EntityId(cursor.u64()?))),
        other => Err(SceneReplayError::InvalidOptionTag(other)),
    }
}

fn read_transform(cursor: &mut Cursor<'_>) -> Result<Transform, SceneReplayError> {
    let translation_mm = [cursor.i64()?, cursor.i64()?, cursor.i64()?];
    let rotation_q30 = [cursor.i32()?, cursor.i32()?, cursor.i32()?, cursor.i32()?];
    let scale_q16 = [cursor.i32()?, cursor.i32()?, cursor.i32()?];
    Ok(Transform {
        translation_mm,
        rotation_q30,
        scale_q16,
    })
}

fn read_opt_transform(cursor: &mut Cursor<'_>) -> Result<Option<Transform>, SceneReplayError> {
    match cursor.u8()? {
        0 => Ok(None),
        1 => Ok(Some(read_transform(cursor)?)),
        other => Err(SceneReplayError::InvalidOptionTag(other)),
    }
}

fn read_string_limited(
    cursor: &mut Cursor<'_>,
    max: usize,
    what: &'static str,
) -> Result<String, SceneReplayError> {
    let len = cursor.u32()? as usize;
    if len > max {
        return Err(SceneReplayError::LimitExceeded {
            what,
            value: len as u64,
            max: max as u64,
        });
    }
    let bytes = cursor.take(len)?;
    let text = std::str::from_utf8(bytes).map_err(|_| SceneReplayError::InvalidUtf8)?;
    Ok(text.to_owned())
}

fn read_opt_string(
    cursor: &mut Cursor<'_>,
    max: usize,
    what: &'static str,
) -> Result<Option<String>, SceneReplayError> {
    match cursor.u8()? {
        0 => Ok(None),
        1 => Ok(Some(read_string_limited(cursor, max, what)?)),
        other => Err(SceneReplayError::InvalidOptionTag(other)),
    }
}

struct ValueBudget {
    nodes: usize,
    text_bytes: usize,
}

fn read_value_string(
    cursor: &mut Cursor<'_>,
    budget: &mut ValueBudget,
) -> Result<String, SceneReplayError> {
    let len = cursor.u32()? as usize;
    if len > MAX_STRING_BYTES {
        return Err(SceneReplayError::LimitExceeded {
            what: "string bytes",
            value: len as u64,
            max: MAX_STRING_BYTES as u64,
        });
    }
    let total = budget.text_bytes.saturating_add(len);
    if total > MAX_VALUE_TEXT_BYTES {
        return Err(SceneReplayError::LimitExceeded {
            what: "value text bytes",
            value: total as u64,
            max: MAX_VALUE_TEXT_BYTES as u64,
        });
    }
    let bytes = cursor.take(len)?;
    let text = std::str::from_utf8(bytes).map_err(|_| SceneReplayError::InvalidUtf8)?;
    budget.text_bytes = total;
    Ok(text.to_owned())
}

fn decode_value(
    cursor: &mut Cursor<'_>,
    depth: usize,
    budget: &mut ValueBudget,
) -> Result<ComponentValue, SceneReplayError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(SceneReplayError::LimitExceeded {
            what: "value depth",
            value: depth as u64,
            max: MAX_VALUE_DEPTH as u64,
        });
    }
    budget.nodes = budget.nodes.saturating_add(1);
    if budget.nodes > MAX_VALUE_NODES {
        return Err(SceneReplayError::LimitExceeded {
            what: "value nodes",
            value: budget.nodes as u64,
            max: MAX_VALUE_NODES as u64,
        });
    }
    let tag = cursor.u8()?;
    match tag {
        VALUE_NULL => Ok(ComponentValue::Null),
        VALUE_BOOL_FALSE => Ok(ComponentValue::Bool(false)),
        VALUE_BOOL_TRUE => Ok(ComponentValue::Bool(true)),
        VALUE_INT => Ok(ComponentValue::Int(cursor.i64()?)),
        VALUE_FLOAT => {
            let value = f64::from_bits(cursor.u64()?);
            if value.is_finite() {
                Ok(ComponentValue::Float(value))
            } else {
                Err(SceneReplayError::Scene(SceneError::InvalidComponentValue(
                    "float must be finite".to_owned(),
                )))
            }
        }
        VALUE_TEXT => {
            let text = read_value_string(cursor, budget)?;
            Ok(ComponentValue::Text(text))
        }
        VALUE_VEC3I => Ok(ComponentValue::Vec3i([
            cursor.i64()?,
            cursor.i64()?,
            cursor.i64()?,
        ])),
        VALUE_LIST => {
            let count = cursor.u32()? as usize;
            if count > MAX_COLLECTION_LEN {
                return Err(SceneReplayError::LimitExceeded {
                    what: "collection entries",
                    value: count as u64,
                    max: MAX_COLLECTION_LEN as u64,
                });
            }
            // Every item needs at least its one-byte tag.
            if count > cursor.remaining() {
                return Err(SceneReplayError::Truncated);
            }
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(decode_value(cursor, depth + 1, budget)?);
            }
            Ok(ComponentValue::List(items))
        }
        VALUE_MAP => {
            let count = cursor.u32()? as usize;
            if count > MAX_COLLECTION_LEN {
                return Err(SceneReplayError::LimitExceeded {
                    what: "collection entries",
                    value: count as u64,
                    max: MAX_COLLECTION_LEN as u64,
                });
            }
            if count > cursor.remaining() {
                return Err(SceneReplayError::Truncated);
            }
            let mut entries = BTreeMap::new();
            for _ in 0..count {
                let key = read_value_string(cursor, budget)?;
                let value = decode_value(cursor, depth + 1, budget)?;
                if entries.insert(key.clone(), value).is_some() {
                    return Err(SceneReplayError::Scene(SceneError::InvalidComponentValue(
                        format!("duplicate map key {key:?}"),
                    )));
                }
            }
            Ok(ComponentValue::Map(entries))
        }
        other => Err(SceneReplayError::UnknownValueTag(other)),
    }
}

fn decode_command(cursor: &mut Cursor<'_>) -> Result<SceneReplayCommand, SceneReplayError> {
    let tag = cursor.u8()?;
    match tag {
        TAG_SPAWN => {
            let parent = read_opt_entity(cursor)?;
            let name = read_opt_string(cursor, MAX_STRING_BYTES, "name bytes")?;
            let transform = read_opt_transform(cursor)?;
            Ok(SceneReplayCommand::Spawn {
                parent,
                name,
                transform,
            })
        }
        TAG_DESPAWN => Ok(SceneReplayCommand::Despawn {
            entity: EntityId(cursor.u64()?),
        }),
        TAG_SET_PARENT => {
            let entity = EntityId(cursor.u64()?);
            let parent = read_opt_entity(cursor)?;
            Ok(SceneReplayCommand::SetParent { entity, parent })
        }
        TAG_SET_TRANSFORM => {
            let entity = EntityId(cursor.u64()?);
            let transform = read_transform(cursor)?;
            Ok(SceneReplayCommand::SetTransform { entity, transform })
        }
        TAG_SET_NAME => {
            let entity = EntityId(cursor.u64()?);
            let name = read_string_limited(cursor, MAX_STRING_BYTES, "name bytes")?;
            Ok(SceneReplayCommand::SetName { entity, name })
        }
        TAG_SET_VISIBLE => {
            let entity = EntityId(cursor.u64()?);
            let visible = match cursor.u8()? {
                0 => false,
                1 => true,
                other => return Err(SceneReplayError::InvalidBool(other)),
            };
            Ok(SceneReplayCommand::SetVisible { entity, visible })
        }
        TAG_SET_COMPONENT => {
            let entity = EntityId(cursor.u64()?);
            let name = read_string_limited(cursor, MAX_STRING_BYTES, "component name bytes")?;
            let mut budget = ValueBudget {
                nodes: 0,
                text_bytes: 0,
            };
            let value = decode_value(cursor, 0, &mut budget)?;
            Ok(SceneReplayCommand::SetComponent {
                entity,
                name,
                value,
            })
        }
        TAG_REMOVE_COMPONENT => {
            let entity = EntityId(cursor.u64()?);
            let name = read_string_limited(cursor, MAX_STRING_BYTES, "component name bytes")?;
            Ok(SceneReplayCommand::RemoveComponent { entity, name })
        }
        TAG_INSTANTIATE_PREFAB => {
            let parent = read_opt_entity(cursor)?;
            let root_local_override = read_opt_transform(cursor)?;
            let text = read_string_limited(cursor, MAX_TEXT_BYTES, "prefab text bytes")?;
            let prefab = Prefab::from_text(&text)?;
            Ok(SceneReplayCommand::InstantiatePrefab {
                prefab,
                parent,
                root_local_override,
            })
        }
        TAG_SIGNAL => {
            let text = read_string_limited(cursor, MAX_SIGNAL_BYTES, "signal bytes")?;
            Ok(SceneReplayCommand::Signal(text))
        }
        other => Err(SceneReplayError::UnknownCommandTag(other)),
    }
}

impl SceneReplay {
    /// Exact encoded payload length of this replay (everything after the 27-byte
    /// header).
    fn encoded_payload_len(&self) -> usize {
        let mut len = scene_initial_payload_len(self.initial_text.len());
        for frame in &self.frames {
            len = len.saturating_add(SCENE_FRAME_OVERHEAD);
            for command in &frame.commands {
                len = len.saturating_add(scene_command_encoded_len(command));
            }
        }
        len
    }

    /// Encode this replay into the version-1 binary format described in the
    /// module docs.
    ///
    /// Encoding cannot fail and is deterministic: every replay produced by
    /// [`crate::SceneReplayRecorder`] or decoded by [`SceneReplay::from_bytes`]
    /// already satisfies the format limits (initial text, frame count, per-frame
    /// command count/bytes and total size).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out =
            Vec::with_capacity(SCENE_HEADER_LEN.saturating_add(self.encoded_payload_len()));
        out.extend_from_slice(SCENE_MAGIC);
        out.extend_from_slice(&SCENE_FORMAT_VERSION.to_le_bytes());
        let checksum_at = out.len();
        out.extend_from_slice(&[0u8; 8]);
        push_u64(&mut out, self.dt_ns);
        push_str(&mut out, &self.initial_text);
        out.extend_from_slice(&self.initial_digest.as_bytes());
        push_u32(&mut out, self.frames.len() as u32);
        for frame in &self.frames {
            push_u64(&mut out, frame.index);
            out.extend_from_slice(&frame.digest.as_bytes());
            push_u32(&mut out, frame.commands.len() as u32);
            for command in &frame.commands {
                encode_command(&mut out, command);
            }
        }
        let checksum = fnv1a_64(&out[SCENE_HEADER_LEN..]);
        out[checksum_at..checksum_at + 8].copy_from_slice(&checksum.to_le_bytes());
        out
    }

    /// Decode a scene replay from the version-1 binary format described in the
    /// module docs.
    ///
    /// Decoding is strict and bounded:
    ///
    /// - an input slice larger than [`MAX_SCENE_REPLAY_BYTES`] is refused before
    ///   any parse;
    /// - magic, version, header completeness and the FNV-1a 64 checksum are
    ///   checked first ([`SceneReplayError::BadMagic`],
    ///   [`SceneReplayError::UnsupportedVersion`], [`SceneReplayError::Truncated`],
    ///   [`SceneReplayError::ChecksumMismatch`]);
    /// - every declared length and count is compared with its hard limit and the
    ///   remaining bytes **before** memory is allocated or bytes are copied
    ///   ([`SceneReplayError::LimitExceeded`], [`SceneReplayError::Truncated`]);
    /// - truncated data, trailing bytes, unknown command/value tags, invalid
    ///   UTF-8, non-finite floats, zero or too-large `dt_ns`, and duplicate,
    ///   out-of-order or skipped frame indices are rejected;
    /// - prefab text is parsed and validated with [`Prefab::from_text`], and the
    ///   initial scene text is parsed with [`Scene::from_text`]; its canonical
    ///   digest must equal the stored initial digest
    ///   ([`SceneReplayError::InitialDigestMismatch`]).
    pub fn from_bytes(bytes: &[u8]) -> Result<SceneReplay, SceneReplayError> {
        if bytes.len() > MAX_SCENE_REPLAY_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "scene replay bytes",
                value: bytes.len() as u64,
                max: MAX_SCENE_REPLAY_BYTES as u64,
            });
        }
        if bytes.len() < SCENE_MAGIC.len() {
            return Err(SceneReplayError::Truncated);
        }
        if &bytes[..SCENE_MAGIC.len()] != SCENE_MAGIC {
            return Err(SceneReplayError::BadMagic);
        }
        if bytes.len() < SCENE_HEADER_LEN {
            return Err(SceneReplayError::Truncated);
        }
        let version = u32::from_le_bytes([bytes[15], bytes[16], bytes[17], bytes[18]]);
        if version != SCENE_FORMAT_VERSION {
            return Err(SceneReplayError::UnsupportedVersion(version));
        }
        let mut checksum_raw = [0u8; 8];
        checksum_raw.copy_from_slice(&bytes[19..27]);
        let expected_checksum = u64::from_le_bytes(checksum_raw);
        let payload = &bytes[SCENE_HEADER_LEN..];
        let actual_checksum = fnv1a_64(payload);
        if actual_checksum != expected_checksum {
            return Err(SceneReplayError::ChecksumMismatch {
                expected: expected_checksum,
                actual: actual_checksum,
            });
        }

        let mut cursor = Cursor::new(payload);
        let dt_ns = cursor.u64()?;
        validate_scene_dt(dt_ns)?;

        let text_len = cursor.u32()? as usize;
        if text_len > MAX_INITIAL_WORLD_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "initial scene text bytes",
                value: text_len as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let text_bytes = cursor.take(text_len)?;
        let raw_text =
            std::str::from_utf8(text_bytes).map_err(|_| SceneReplayError::InvalidUtf8)?;
        let stored_digest = digest_from_slice(cursor.take(DIGEST_LEN)?);

        let frame_count = cursor.u32()? as usize;
        if frame_count > MAX_FRAMES {
            return Err(SceneReplayError::LimitExceeded {
                what: "frames",
                value: frame_count as u64,
                max: MAX_FRAMES as u64,
            });
        }
        // Every frame needs at least its fixed header; reject an impossible count
        // before reserving a frame vector.
        if (frame_count as u64).saturating_mul(SCENE_FRAME_OVERHEAD as u64)
            > cursor.remaining() as u64
        {
            return Err(SceneReplayError::Truncated);
        }
        let mut frames = Vec::with_capacity(frame_count);
        for expected_index in 0..frame_count {
            let frame_index = cursor.u64()?;
            let expected = expected_index as u64;
            if frame_index < expected {
                return Err(SceneReplayError::DuplicateFrame(frame_index));
            }
            if frame_index > expected {
                return Err(SceneReplayError::FrameGap {
                    expected,
                    found: frame_index,
                });
            }
            let digest = digest_from_slice(cursor.take(DIGEST_LEN)?);
            let command_count = cursor.u32()? as usize;
            if command_count > MAX_COMMANDS_PER_FRAME {
                return Err(SceneReplayError::LimitExceeded {
                    what: "commands per frame",
                    value: command_count as u64,
                    max: MAX_COMMANDS_PER_FRAME as u64,
                });
            }
            // Each command is at least one tag byte; check against remaining bytes
            // before reserving the command vector.
            if command_count > cursor.remaining() {
                return Err(SceneReplayError::Truncated);
            }
            let mut commands = Vec::with_capacity(command_count);
            let mut command_bytes = 0usize;
            for _ in 0..command_count {
                let before = cursor.remaining();
                let command = decode_command(&mut cursor)?;
                let consumed = before - cursor.remaining();
                command_bytes = command_bytes.saturating_add(consumed);
                if command_bytes > MAX_FRAME_COMMAND_BYTES {
                    return Err(SceneReplayError::LimitExceeded {
                        what: "frame bytes",
                        value: command_bytes as u64,
                        max: MAX_FRAME_COMMAND_BYTES as u64,
                    });
                }
                commands.push(command);
            }
            frames.push(SceneReplayFrame {
                index: frame_index,
                commands,
                digest,
            });
        }
        if cursor.remaining() != 0 {
            return Err(SceneReplayError::TrailingBytes {
                extra: cursor.remaining(),
            });
        }

        let scene = Scene::from_text(raw_text)?;
        let canonical = scene.try_to_text()?;
        if canonical.len() > MAX_INITIAL_WORLD_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "initial scene text bytes",
                value: canonical.len() as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let actual_digest = digest_text(&canonical);
        if actual_digest != stored_digest {
            return Err(SceneReplayError::InitialDigestMismatch {
                expected: stored_digest,
                actual: actual_digest,
            });
        }
        Ok(SceneReplay {
            initial_text: canonical,
            initial_digest: stored_digest,
            dt_ns,
            frames,
        })
    }

    /// Atomically save this scene replay to `path` in the version-1 binary format.
    ///
    /// The encoded replay is checked against [`MAX_SCENE_REPLAY_BYTES`] **before**
    /// anything is written; an oversized replay is refused with
    /// [`SceneReplayError::LimitExceeded`] and leaves `path` and the directory
    /// untouched.
    ///
    /// The bytes are written to a uniquely named temporary file in the
    /// destination's directory (`.` + destination name +
    /// `.scene-replay-<pid>-<n>.tmp`), created with `create_new`, fsynced with
    /// `sync_all`, and then renamed over `path` (on Unix the parent directory is
    /// fsynced too, best effort). If writing or the rename fails the staged
    /// temporary file is removed, an existing file at `path` is left as it was
    /// and [`SceneReplayError::Io`] is returned.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), SceneReplayError> {
        let bytes = self.to_bytes();
        if bytes.len() > MAX_SCENE_REPLAY_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "scene replay bytes",
                value: bytes.len() as u64,
                max: MAX_SCENE_REPLAY_BYTES as u64,
            });
        }
        replace_file_atomically(path.as_ref(), &bytes).map_err(SceneReplayError::Io)
    }

    /// Load a scene replay from `path`.
    ///
    /// The file size is checked against [`MAX_SCENE_REPLAY_BYTES`] with
    /// `fs::metadata` before the file is read, then [`SceneReplay::from_bytes`]
    /// applies the full strict validation. A missing or unreadable file is
    /// [`SceneReplayError::Io`].
    pub fn load(path: impl AsRef<Path>) -> Result<SceneReplay, SceneReplayError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(SceneReplayError::Io)?;
        if metadata.len() > MAX_SCENE_REPLAY_BYTES as u64 {
            return Err(SceneReplayError::LimitExceeded {
                what: "scene replay bytes",
                value: metadata.len(),
                max: MAX_SCENE_REPLAY_BYTES as u64,
            });
        }
        let bytes = fs::read(path).map_err(SceneReplayError::Io)?;
        Self::from_bytes(&bytes)
    }
}

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// Removes a staged temp file unless the rename consumed it.
struct StageFile(Option<PathBuf>);

impl StageFile {
    fn keep(&mut self) {
        self.0 = None;
    }
}

impl Drop for StageFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Stage in the destination's directory, fsync, then rename over `path`.
///
/// A failed write or rename removes the stage and never truncates `path`; on
/// Windows a destination that is locked fails the rename while the old file
/// stays.
fn replace_file_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let Some(name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "save destination needs a file name",
        ));
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for _ in 0..64 {
        let mut stage_name = OsString::from(".");
        stage_name.push(name);
        stage_name.push(format!(
            ".scene-replay-{}-{}.tmp",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
        ));
        let stage_path = parent.join(stage_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let mut stage = StageFile(Some(stage_path.clone()));
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        written.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "write of staged scene replay file {} failed (destination untouched): {error}",
                    stage_path.display()
                ),
            )
        })?;
        if let Err(error) = fs::rename(&stage_path, path) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "atomic replace of {} failed (old destination kept): {error}",
                    path.display()
                ),
            ));
        }
        stage.keep();
        sync_parent_dir(parent);
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "temporary save names are exhausted",
    ))
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) {
    // Best effort: the file contents are already fsynced and renamed.
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_rejects_oversized_replay_before_writing_anything() {
        let replay = SceneReplay {
            initial_text: "x".repeat(MAX_SCENE_REPLAY_BYTES),
            initial_digest: WorldDigest::from_bytes([0; 16]),
            dt_ns: 1,
            frames: Vec::new(),
        };
        let dir = std::env::temp_dir().join(format!(
            "trit-replay-scene-save-limit-{}-{}",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let target = dir.join("oversized.tritscene");
        fs::write(&target, b"old bytes").unwrap();

        match replay.save(&target) {
            Err(SceneReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "scene replay bytes");
                assert!(value > max);
                assert_eq!(max, MAX_SCENE_REPLAY_BYTES as u64);
            }
            other => panic!("expected scene replay bytes limit, got {other:?}"),
        }
        assert_eq!(
            fs::read(&target).unwrap(),
            b"old bytes",
            "the old destination must survive a rejected save"
        );
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "no staging file may be created for an oversized replay"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
