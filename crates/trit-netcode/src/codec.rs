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

/// Codec magic bytes at the start of every encoded snapshot or delta.
pub const MAGIC: &[u8; 8] = b"TRITNCD1";
/// Codec format version byte following the kind tag.
pub const FORMAT_VERSION: u8 = 1;
/// Default number of snapshots kept by a [`SnapshotHistory`].
pub const DEFAULT_HISTORY_CAPACITY: usize = 64;
/// Maximum number of snapshots a [`SnapshotHistory`] may keep.
pub const MAX_HISTORY_CAPACITY: usize = 256;

const KIND_FULL: u8 = 0;
const KIND_DELTA: u8 = 1;
const TAG_NULL: u8 = 0;
const TAG_BOOL: u8 = 1;
const TAG_INT: u8 = 2;
const TAG_FLOAT: u8 = 3;
const TAG_TEXT: u8 = 4;
const TAG_VEC3I: u8 = 5;
const TAG_LIST: u8 = 6;
const TAG_MAP: u8 = 7;

/// Whether an encoded message carries a full snapshot or a delta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotKind {
    /// A complete [`ReplicationSnapshot`].
    Full,
    /// An incremental [`SnapshotDelta`] against a base tick.
    Delta,
}

impl SnapshotKind {
    fn tag(self) -> u8 {
        match self {
            Self::Full => KIND_FULL,
            Self::Delta => KIND_DELTA,
        }
    }

    fn from_tag(tag: u8) -> Result<Self, NetcodeError> {
        match tag {
            KIND_FULL => Ok(Self::Full),
            KIND_DELTA => Ok(Self::Delta),
            other => Err(NetcodeError::UnknownKind(other)),
        }
    }
}

/// A self-describing encoded snapshot or delta together with its metadata.
///
/// Built by [`encode_full`], [`encode_delta`] or [`SnapshotHistory::encode_for`].
/// The metadata mirrors the header and payload; [`EncodedSnapshot::decode`]
/// verifies that the metadata still agrees with the bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedSnapshot {
    /// Complete wire bytes (header followed by payload).
    pub bytes: Vec<u8>,
    /// Whether the payload is a full snapshot or a delta.
    pub kind: SnapshotKind,
    /// Base tick of a delta; `None` for a full snapshot.
    pub base_tick: Option<u64>,
    /// Tick of the snapshot or of the snapshot the delta produces.
    pub tick: u64,
}

impl EncodedSnapshot {
    /// Decodes the bytes and checks that the metadata matches the payload.
    ///
    /// Returns [`NetcodeError::MetadataMismatch`] if `kind`, `base_tick` or
    /// `tick` disagrees with the encoded content; the payload itself must
    /// still be a valid message.
    pub fn decode(&self) -> Result<DecodedSnapshot, NetcodeError> {
        let decoded = decode_encoded(&self.bytes)?;
        match &decoded {
            DecodedSnapshot::Full(snapshot) => {
                if self.kind != SnapshotKind::Full {
                    return Err(NetcodeError::MetadataMismatch("kind"));
                }
                if self.base_tick.is_some() {
                    return Err(NetcodeError::MetadataMismatch("base_tick"));
                }
                if self.tick != snapshot.tick {
                    return Err(NetcodeError::MetadataMismatch("tick"));
                }
            }
            DecodedSnapshot::Delta(delta) => {
                if self.kind != SnapshotKind::Delta {
                    return Err(NetcodeError::MetadataMismatch("kind"));
                }
                if self.base_tick != Some(delta.base_tick) {
                    return Err(NetcodeError::MetadataMismatch("base_tick"));
                }
                if self.tick != delta.tick {
                    return Err(NetcodeError::MetadataMismatch("tick"));
                }
            }
        }
        Ok(decoded)
    }
}

/// Result of decoding an arbitrary encoded message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodedSnapshot {
    /// A decoded full snapshot.
    Full(ReplicationSnapshot),
    /// A decoded delta.
    Delta(SnapshotDelta),
}

impl DecodedSnapshot {
    /// Kind of the decoded message.
    #[must_use]
    pub fn kind(&self) -> SnapshotKind {
        match self {
            Self::Full(_) => SnapshotKind::Full,
            Self::Delta(_) => SnapshotKind::Delta,
        }
    }

    /// Tick of the snapshot, or the tick a delta produces.
    #[must_use]
    pub fn tick(&self) -> u64 {
        match self {
            Self::Full(snapshot) => snapshot.tick,
            Self::Delta(delta) => delta.tick,
        }
    }

    /// Base tick of a delta, or `None` for a full snapshot.
    #[must_use]
    pub fn base_tick(&self) -> Option<u64> {
        match self {
            Self::Full(_) => None,
            Self::Delta(delta) => Some(delta.base_tick),
        }
    }
}

/// Encodes a full snapshot into canonical wire bytes.
///
/// The snapshot is validated first; invalid names or values are rejected. The
/// output is deterministic (same snapshot, same bytes) and must fit in
/// [`MAX_SNAPSHOT_BYTES`], otherwise [`NetcodeError::SnapshotTooLarge`] is
/// returned.
pub fn encode_full(snapshot: &ReplicationSnapshot) -> Result<Vec<u8>, NetcodeError> {
    snapshot.validate()?;
    let mut writer = Writer::new(SnapshotKind::Full);
    writer.put_varint(snapshot.tick);
    writer.put_len(snapshot.entities.len());
    for (entity, components) in &snapshot.entities {
        writer.put_varint(entity.get());
        writer.put_len(components.len());
        for (name, value) in components {
            write_name(&mut writer, name);
            encode_value(&mut writer, value)?;
        }
        writer.check_limit()?;
    }
    writer.finish()
}

/// Encodes a delta into canonical wire bytes.
///
/// The delta structure, component names and component values are validated
/// first (see [`SnapshotDelta::apply`] for the structural rules). The output is
/// deterministic and must fit in [`MAX_SNAPSHOT_BYTES`].
pub fn encode_delta(delta: &SnapshotDelta) -> Result<Vec<u8>, NetcodeError> {
    delta.validate_structure()?;
    let mut writer = Writer::new(SnapshotKind::Delta);
    writer.put_varint(delta.base_tick);
    writer.put_varint(delta.tick);
    writer.put_len(delta.removed_entities.len());
    for entity in &delta.removed_entities {
        writer.put_varint(entity.get());
    }
    writer.put_len(delta.entities.len());
    for (entity, entity_delta) in &delta.entities {
        writer.put_varint(entity.get());
        writer.put_len(entity_delta.added.len());
        for (name, value) in &entity_delta.added {
            write_name(&mut writer, name);
            encode_value(&mut writer, value)?;
        }
        writer.put_len(entity_delta.modified.len());
        for (name, value) in &entity_delta.modified {
            write_name(&mut writer, name);
            encode_value(&mut writer, value)?;
        }
        writer.put_len(entity_delta.removed_components.len());
        for name in &entity_delta.removed_components {
            write_name(&mut writer, name);
        }
        writer.check_limit()?;
    }
    writer.finish()
}

/// Decodes an arbitrary full or delta message.
///
/// Rejects input larger than [`MAX_SNAPSHOT_BYTES`] before parsing, checks the
/// header, strictly decodes the payload and finally rejects trailing bytes.
pub fn decode_encoded(bytes: &[u8]) -> Result<DecodedSnapshot, NetcodeError> {
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(NetcodeError::SnapshotTooLarge {
            bytes: bytes.len(),
            limit: MAX_SNAPSHOT_BYTES,
        });
    }
    let mut reader = Reader::new(bytes);
    let kind = parse_header(&mut reader)?;
    let decoded = match kind {
        SnapshotKind::Full => DecodedSnapshot::Full(decode_full_payload(&mut reader)?),
        SnapshotKind::Delta => DecodedSnapshot::Delta(decode_delta_payload(&mut reader)?),
    };
    if reader.remaining() != 0 {
        return Err(NetcodeError::TrailingBytes(reader.remaining()));
    }
    Ok(decoded)
}

/// Decodes wire bytes that must contain a full snapshot.
///
/// Returns [`NetcodeError::UnexpectedKind`] when the bytes are a well-formed
/// delta.
pub fn decode_full(bytes: &[u8]) -> Result<ReplicationSnapshot, NetcodeError> {
    match decode_encoded(bytes)? {
        DecodedSnapshot::Full(snapshot) => Ok(snapshot),
        DecodedSnapshot::Delta(_) => Err(NetcodeError::UnexpectedKind {
            expected: SnapshotKind::Full,
            got: SnapshotKind::Delta,
        }),
    }
}

/// Decodes wire bytes that must contain a delta.
///
/// Returns [`NetcodeError::UnexpectedKind`] when the bytes are a well-formed
/// full snapshot.
pub fn decode_delta(bytes: &[u8]) -> Result<SnapshotDelta, NetcodeError> {
    match decode_encoded(bytes)? {
        DecodedSnapshot::Delta(delta) => Ok(delta),
        DecodedSnapshot::Full(_) => Err(NetcodeError::UnexpectedKind {
            expected: SnapshotKind::Delta,
            got: SnapshotKind::Full,
        }),
    }
}

// ---------------------------------------------------------------------------
// Writer and primitive encodings
// ---------------------------------------------------------------------------

fn zigzag_encode(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn zigzag_decode(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    fn new(kind: SnapshotKind) -> Self {
        let mut bytes = Vec::with_capacity(32);
        bytes.extend_from_slice(MAGIC);
        bytes.push(kind.tag());
        bytes.push(FORMAT_VERSION);
        Self { bytes }
    }

    fn put_u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn put_bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn put_varint(&mut self, mut value: u64) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                self.bytes.push(byte);
                return;
            }
            self.bytes.push(byte | 0x80);
        }
    }

    fn put_zigzag(&mut self, value: i64) {
        self.put_varint(zigzag_encode(value));
    }

    fn put_len(&mut self, len: usize) {
        self.put_varint(len as u64);
    }

    fn check_limit(&self) -> Result<(), NetcodeError> {
        if self.bytes.len() > MAX_SNAPSHOT_BYTES {
            Err(NetcodeError::SnapshotTooLarge {
                bytes: self.bytes.len(),
                limit: MAX_SNAPSHOT_BYTES,
            })
        } else {
            Ok(())
        }
    }

    fn finish(self) -> Result<Vec<u8>, NetcodeError> {
        self.check_limit()?;
        Ok(self.bytes)
    }
}

fn write_name(writer: &mut Writer, name: &str) {
    writer.put_len(name.len());
    writer.put_bytes(name.as_bytes());
}

fn encode_value(writer: &mut Writer, value: &ComponentValue) -> Result<(), NetcodeError> {
    match value {
        ComponentValue::Null => writer.put_u8(TAG_NULL),
        ComponentValue::Bool(flag) => {
            writer.put_u8(TAG_BOOL);
            writer.put_u8(u8::from(*flag));
        }
        ComponentValue::Int(number) => {
            writer.put_u8(TAG_INT);
            writer.put_zigzag(*number);
        }
        ComponentValue::Float(number) => {
            if !number.is_finite() {
                return Err(NetcodeError::NonFiniteFloat);
            }
            // Canonicalise -0.0 to +0.0 so equal values encode identically.
            let canonical = if *number == 0.0 { 0.0 } else { *number };
            writer.put_u8(TAG_FLOAT);
            writer.put_bytes(&canonical.to_bits().to_le_bytes());
        }
        ComponentValue::Text(text) => {
            writer.put_u8(TAG_TEXT);
            writer.put_len(text.len());
            writer.put_bytes(text.as_bytes());
        }
        ComponentValue::Vec3i(axes) => {
            writer.put_u8(TAG_VEC3I);
            for axis in axes {
                writer.put_zigzag(*axis);
            }
        }
        ComponentValue::List(items) => {
            writer.put_u8(TAG_LIST);
            writer.put_len(items.len());
            for item in items {
                encode_value(writer, item)?;
            }
        }
        ComponentValue::Map(entries) => {
            writer.put_u8(TAG_MAP);
            writer.put_len(entries.len());
            for (key, item) in entries {
                // `BTreeMap<String, _>` yields keys in ascending byte order.
                writer.put_len(key.len());
                writer.put_bytes(key.as_bytes());
                encode_value(writer, item)?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reader and primitive decodings
// ---------------------------------------------------------------------------

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn read_u8(&mut self) -> Result<u8, NetcodeError> {
        let byte = *self.bytes.get(self.pos).ok_or(NetcodeError::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], NetcodeError> {
        let end = self.pos.checked_add(len).ok_or(NetcodeError::Truncated)?;
        if end > self.bytes.len() {
            return Err(NetcodeError::Truncated);
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_varint(&mut self) -> Result<u64, NetcodeError> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.read_u8()?;
            if shift == 63 {
                // Tenth byte: only bit 63 may be set, and it cannot be zero
                // (that would be an overlong encoding).
                if byte != 1 {
                    return Err(NetcodeError::InvalidVarint);
                }
                value |= 1u64 << 63;
                return Ok(value);
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                if byte == 0 && shift > 0 {
                    return Err(NetcodeError::InvalidVarint);
                }
                return Ok(value);
            }
            shift += 7;
        }
    }

    fn read_zigzag(&mut self) -> Result<i64, NetcodeError> {
        Ok(zigzag_decode(self.read_varint()?))
    }

    fn read_len(&mut self, what: &'static str, hard_limit: usize) -> Result<usize, NetcodeError> {
        let raw = self.read_varint()?;
        if raw > hard_limit as u64 {
            return Err(NetcodeError::LengthLimit {
                what,
                limit: hard_limit,
            });
        }
        Ok(raw as usize)
    }

    /// Reads a count and rejects it when the remaining input cannot possibly
    /// hold that many entries (every entry takes at least one byte).
    fn read_count(&mut self, what: &'static str, hard_limit: usize) -> Result<usize, NetcodeError> {
        let count = self.read_len(what, hard_limit)?;
        if count > self.remaining() {
            return Err(NetcodeError::Truncated);
        }
        Ok(count)
    }
}

fn check_ascending(
    previous: Option<&str>,
    current: &str,
    what: &'static str,
) -> Result<(), NetcodeError> {
    if let Some(prev) = previous {
        match current.as_bytes().cmp(prev.as_bytes()) {
            Ordering::Equal => return Err(NetcodeError::DuplicateEntry(what)),
            Ordering::Less => return Err(NetcodeError::UnsortedEntries(what)),
            Ordering::Greater => {}
        }
    }
    Ok(())
}

fn read_text_bytes<'a>(
    reader: &mut Reader<'a>,
    budget: &mut ValueBudget,
    what: &'static str,
) -> Result<&'a [u8], NetcodeError> {
    let len = reader.read_len(what, MAX_STRING_BYTES)?;
    budget.consume_text(len)?;
    reader.read_bytes(len)
}

struct ValueBudget {
    nodes: usize,
    text_bytes: usize,
}

impl ValueBudget {
    fn new() -> Self {
        Self {
            nodes: 0,
            text_bytes: 0,
        }
    }

    fn consume_node(&mut self) -> Result<(), NetcodeError> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_VALUE_NODES {
            return Err(NetcodeError::LengthLimit {
                what: "value nodes",
                limit: MAX_VALUE_NODES,
            });
        }
        Ok(())
    }

    fn consume_text(&mut self, bytes: usize) -> Result<(), NetcodeError> {
        self.text_bytes = self.text_bytes.saturating_add(bytes);
        if self.text_bytes > MAX_VALUE_TEXT_BYTES {
            return Err(NetcodeError::LengthLimit {
                what: "value text bytes",
                limit: MAX_VALUE_TEXT_BYTES,
            });
        }
        Ok(())
    }
}

fn decode_value(
    reader: &mut Reader<'_>,
    depth: usize,
    budget: &mut ValueBudget,
) -> Result<ComponentValue, NetcodeError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(NetcodeError::LengthLimit {
            what: "value depth",
            limit: MAX_VALUE_DEPTH,
        });
    }
    budget.consume_node()?;
    let tag = reader.read_u8()?;
    match tag {
        TAG_NULL => Ok(ComponentValue::Null),
        TAG_BOOL => match reader.read_u8()? {
            0 => Ok(ComponentValue::Bool(false)),
            1 => Ok(ComponentValue::Bool(true)),
            other => Err(NetcodeError::InvalidBool(other)),
        },
        TAG_INT => Ok(ComponentValue::Int(reader.read_zigzag()?)),
        TAG_FLOAT => {
            let mut raw = [0u8; 8];
            raw.copy_from_slice(reader.read_bytes(8)?);
            let number = f64::from_bits(u64::from_le_bytes(raw));
            if !number.is_finite() {
                return Err(NetcodeError::NonFiniteFloat);
            }
            Ok(ComponentValue::Float(number))
        }
        TAG_TEXT => {
            let bytes = read_text_bytes(reader, budget, "string bytes")?;
            let text = std::str::from_utf8(bytes).map_err(|_| NetcodeError::InvalidUtf8)?;
            Ok(ComponentValue::Text(text.to_owned()))
        }
        TAG_VEC3I => Ok(ComponentValue::Vec3i([
            reader.read_zigzag()?,
            reader.read_zigzag()?,
            reader.read_zigzag()?,
        ])),
        TAG_LIST => {
            let count = reader.read_count("list items", MAX_COLLECTION_LEN)?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(decode_value(reader, depth + 1, budget)?);
            }
            Ok(ComponentValue::List(items))
        }
        TAG_MAP => {
            let count = reader.read_count("map entries", MAX_COLLECTION_LEN)?;
            let mut entries = BTreeMap::new();
            let mut previous: Option<String> = None;
            for _ in 0..count {
                let key_bytes = read_text_bytes(reader, budget, "map key bytes")?;
                let key = std::str::from_utf8(key_bytes)
                    .map_err(|_| NetcodeError::InvalidUtf8)?
                    .to_owned();
                check_ascending(previous.as_deref(), &key, "map key")?;
                let value = decode_value(reader, depth + 1, budget)?;
                entries.insert(key.clone(), value);
                previous = Some(key);
            }
            Ok(ComponentValue::Map(entries))
        }
        other => Err(NetcodeError::UnknownValueTag(other)),
    }
}

fn decode_component_name(reader: &mut Reader<'_>) -> Result<String, NetcodeError> {
    let len = reader.read_len("component name bytes", MAX_COMPONENT_NAME_BYTES)?;
    let bytes = reader.read_bytes(len)?;
    let name = std::str::from_utf8(bytes)
        .map_err(|_| NetcodeError::InvalidUtf8)?
        .to_owned();
    if !is_valid_component_name(&name) {
        return Err(NetcodeError::InvalidComponentName(name));
    }
    Ok(name)
}

fn decode_component_map(
    reader: &mut Reader<'_>,
    count: usize,
) -> Result<BTreeMap<String, ComponentValue>, NetcodeError> {
    let mut map = BTreeMap::new();
    let mut previous: Option<String> = None;
    for _ in 0..count {
        let name = decode_component_name(reader)?;
        check_ascending(previous.as_deref(), &name, "component")?;
        let mut budget = ValueBudget::new();
        let value = decode_value(reader, 0, &mut budget)?;
        map.insert(name.clone(), value);
        previous = Some(name);
    }
    Ok(map)
}

fn decode_entity_id(reader: &mut Reader<'_>, previous: Option<u64>) -> Result<u64, NetcodeError> {
    let raw = reader.read_varint()?;
    if raw == 0 {
        return Err(NetcodeError::ZeroEntityId);
    }
    if let Some(prev) = previous {
        if raw == prev {
            return Err(NetcodeError::DuplicateEntry("entity"));
        }
        if raw < prev {
            return Err(NetcodeError::UnsortedEntries("entity"));
        }
    }
    Ok(raw)
}

fn parse_header(reader: &mut Reader<'_>) -> Result<SnapshotKind, NetcodeError> {
    let magic = reader.read_bytes(MAGIC.len())?;
    if magic != MAGIC.as_slice() {
        return Err(NetcodeError::InvalidMagic);
    }
    let kind = SnapshotKind::from_tag(reader.read_u8()?)?;
    let version = reader.read_u8()?;
    if version != FORMAT_VERSION {
        return Err(NetcodeError::UnsupportedVersion(version));
    }
    Ok(kind)
}

fn decode_full_payload(reader: &mut Reader<'_>) -> Result<ReplicationSnapshot, NetcodeError> {
    let tick = reader.read_varint()?;
    let entity_count = reader.read_count("entities", MAX_SNAPSHOT_ENTITIES)?;
    let mut entities = BTreeMap::new();
    let mut previous: Option<u64> = None;
    for _ in 0..entity_count {
        let raw = decode_entity_id(reader, previous)?;
        previous = Some(raw);
        let entity = EntityId::new(raw).ok_or(NetcodeError::ZeroEntityId)?;
        let component_count = reader.read_count("components", MAX_COMPONENTS_PER_ENTITY)?;
        let components = decode_component_map(reader, component_count)?;
        entities.insert(entity, components);
    }
    let snapshot = ReplicationSnapshot { tick, entities };
    snapshot.validate()?;
    Ok(snapshot)
}

fn decode_delta_payload(reader: &mut Reader<'_>) -> Result<SnapshotDelta, NetcodeError> {
    let base_tick = reader.read_varint()?;
    let tick = reader.read_varint()?;

    let removed_count = reader.read_count("removed entities", MAX_SNAPSHOT_ENTITIES)?;
    let mut removed_entities = Vec::with_capacity(removed_count);
    let mut previous: Option<u64> = None;
    for _ in 0..removed_count {
        let raw = reader.read_varint()?;
        if raw == 0 {
            return Err(NetcodeError::ZeroEntityId);
        }
        if let Some(prev) = previous {
            if raw == prev {
                return Err(NetcodeError::DuplicateEntry("removed entity"));
            }
            if raw < prev {
                return Err(NetcodeError::UnsortedEntries("removed entity"));
            }
        }
        previous = Some(raw);
        removed_entities.push(EntityId::new(raw).ok_or(NetcodeError::ZeroEntityId)?);
    }

    let entity_count = reader.read_count("delta entities", MAX_SNAPSHOT_ENTITIES)?;
    let mut entities = BTreeMap::new();
    let mut previous_entity: Option<u64> = None;
    for _ in 0..entity_count {
        let raw = decode_entity_id(reader, previous_entity)?;
        previous_entity = Some(raw);
        let entity = EntityId::new(raw).ok_or(NetcodeError::ZeroEntityId)?;

        let added_count = reader.read_count("added components", MAX_COMPONENTS_PER_ENTITY)?;
        let added = decode_component_map(reader, added_count)?;
        let modified_count = reader.read_count("modified components", MAX_COMPONENTS_PER_ENTITY)?;
        let modified = decode_component_map(reader, modified_count)?;
        let removed_component_count =
            reader.read_count("removed components", MAX_COMPONENTS_PER_ENTITY)?;
        let mut removed_components = Vec::with_capacity(removed_component_count);
        let mut previous_name: Option<String> = None;
        for _ in 0..removed_component_count {
            let name = decode_component_name(reader)?;
            check_ascending(previous_name.as_deref(), &name, "removed component")?;
            previous_name = Some(name.clone());
            removed_components.push(name);
        }
        entities.insert(
            entity,
            EntityDelta {
                added,
                modified,
                removed_components,
            },
        );
    }

    let delta = SnapshotDelta {
        base_tick,
        tick,
        removed_entities,
        entities,
    };
    delta.validate_structure()?;
    Ok(delta)
}

// ---------------------------------------------------------------------------
// Snapshot history
// ---------------------------------------------------------------------------

/// A bounded history of recent snapshots used to choose a delta baseline.
///
/// The authority pushes every snapshot it publishes; when it encodes a newer
/// snapshot for a client it passes the tick the client acknowledged. If that
/// exact snapshot is still in the history, [`SnapshotHistory::encode_for`]
/// emits a delta against it; otherwise (no acknowledgement, or the baseline
/// was evicted) it falls back to a full snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotHistory {
    capacity: usize,
    snapshots: VecDeque<ReplicationSnapshot>,
    last_acked_tick: Option<u64>,
}

impl Default for SnapshotHistory {
    fn default() -> Self {
        Self {
            capacity: DEFAULT_HISTORY_CAPACITY,
            snapshots: VecDeque::new(),
            last_acked_tick: None,
        }
    }
}

impl SnapshotHistory {
    /// Creates an empty history holding at most `capacity` snapshots.
    ///
    /// `capacity` must be in `1..=MAX_HISTORY_CAPACITY`; otherwise
    /// [`NetcodeError::InvalidHistoryCapacity`] is returned.
    pub fn new(capacity: usize) -> Result<Self, NetcodeError> {
        if capacity == 0 || capacity > MAX_HISTORY_CAPACITY {
            return Err(NetcodeError::InvalidHistoryCapacity {
                capacity,
                limit: MAX_HISTORY_CAPACITY,
            });
        }
        Ok(Self {
            capacity,
            snapshots: VecDeque::new(),
            last_acked_tick: None,
        })
    }

    /// Stores a snapshot, replacing any snapshot with the same tick.
    ///
    /// The snapshot is validated first; on error the history is unchanged.
    /// When the history is full the least recently pushed snapshot is evicted.
    pub fn push(&mut self, snapshot: ReplicationSnapshot) -> Result<(), NetcodeError> {
        snapshot.validate()?;
        let tick = snapshot.tick;
        self.snapshots.retain(|existing| existing.tick != tick);
        self.snapshots.push_back(snapshot);
        while self.snapshots.len() > self.capacity {
            self.snapshots.pop_front();
        }
        Ok(())
    }

    /// Returns the stored snapshot for `tick`, if it is still in the history.
    #[must_use]
    pub fn get(&self, tick: u64) -> Option<&ReplicationSnapshot> {
        self.snapshots.iter().rev().find(|entry| entry.tick == tick)
    }

    /// Number of snapshots currently stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    /// Whether the history holds no snapshots.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }

    /// Maximum number of snapshots the history keeps.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Records the highest tick acknowledged by the peer.
    ///
    /// Acknowledgements are monotonic: a lower tick never moves the recorded
    /// value backwards. `encode_for` does not read this field automatically;
    /// callers pass the acknowledgement explicitly.
    pub fn ack(&mut self, tick: u64) {
        self.last_acked_tick = Some(match self.last_acked_tick {
            Some(previous) => previous.max(tick),
            None => tick,
        });
    }

    /// Highest acknowledged tick recorded with [`SnapshotHistory::ack`].
    #[must_use]
    pub fn last_acked_tick(&self) -> Option<u64> {
        self.last_acked_tick
    }

    /// Encodes `current` against the snapshot at `acked_tick`, if available.
    ///
    /// If `acked_tick` names a snapshot still held in the history, the result
    /// is a delta from that snapshot to `current` (`kind == Delta`,
    /// `base_tick == Some(base.tick)`); otherwise it is a full snapshot
    /// (`kind == Full`, `base_tick == None`). `current` is validated first and
    /// is not added to the history automatically — push it separately once it
    /// has been sent so later calls can use it as a baseline.
    pub fn encode_for(
        &self,
        acked_tick: Option<u64>,
        current: &ReplicationSnapshot,
    ) -> Result<EncodedSnapshot, NetcodeError> {
        current.validate()?;
        if let Some(base) = acked_tick.and_then(|tick| self.get(tick)) {
            let delta = compute_delta(base, current)?;
            let bytes = encode_delta(&delta)?;
            let base_tick = delta.base_tick;
            let tick = delta.tick;
            return Ok(EncodedSnapshot {
                bytes,
                kind: SnapshotKind::Delta,
                base_tick: Some(base_tick),
                tick,
            });
        }
        let bytes = encode_full(current)?;
        Ok(EncodedSnapshot {
            bytes,
            kind: SnapshotKind::Full,
            base_tick: None,
            tick: current.tick,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::MAX_SNAPSHOT_BYTES as SNAPSHOT_BYTE_LIMIT;

    fn entity(raw: u64) -> EntityId {
        EntityId::new(raw).expect("valid entity id")
    }

    fn put(snapshot: &mut ReplicationSnapshot, id: EntityId, pairs: &[(&str, ComponentValue)]) {
        let components = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect();
        assert!(snapshot.insert(id, components).unwrap().is_none());
    }

    fn simple_snapshot(tick: u64, value: i64) -> ReplicationSnapshot {
        let mut snapshot = ReplicationSnapshot::new(tick);
        put(
            &mut snapshot,
            entity(1),
            &[("v", ComponentValue::Int(value))],
        );
        snapshot
    }

    /// Builds header + payload with a `Writer`, bypassing validation on purpose
    /// so individual decoders can be tested with hand-crafted bytes.
    fn writer(kind: SnapshotKind) -> Writer {
        Writer::new(kind)
    }

    /// Wraps one entity with one component into a full message, without
    /// validating the component name or value.
    fn raw_full_component(entity_id: u64, name: &str, value: &ComponentValue) -> Vec<u8> {
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(entity_id);
        w.put_varint(1);
        write_name(&mut w, name);
        encode_value(&mut w, value).unwrap();
        w.bytes
    }

    #[test]
    fn full_roundtrip_covers_all_value_variants() {
        let mut snapshot = ReplicationSnapshot::new(u64::MAX);
        let mut map = BTreeMap::new();
        map.insert("zebra".to_owned(), ComponentValue::Null);
        map.insert(
            "ä".to_owned(),
            ComponentValue::Text("héllo 🌍 \u{0}\n\t\"quoted\"".to_owned()),
        );
        map.insert(
            "a".to_owned(),
            ComponentValue::List(vec![
                ComponentValue::Bool(true),
                ComponentValue::Bool(false),
                ComponentValue::Int(i64::MIN),
                ComponentValue::Int(i64::MAX),
                ComponentValue::Int(0),
                ComponentValue::Float(-1.5),
                ComponentValue::Float(0.25),
                ComponentValue::Float(f64::MAX),
                ComponentValue::Float(f64::MIN_POSITIVE),
                ComponentValue::Vec3i([i64::MIN, 0, i64::MAX]),
                ComponentValue::List(vec![
                    ComponentValue::Null,
                    ComponentValue::Map(BTreeMap::from([(
                        "k".to_owned(),
                        ComponentValue::Int(-7),
                    )])),
                ]),
            ]),
        );
        put(
            &mut snapshot,
            entity(1),
            &[
                ("everything", ComponentValue::Map(map)),
                ("nothing", ComponentValue::Null),
                ("neg_zero", ComponentValue::Float(-0.0)),
                ("empty_list", ComponentValue::List(Vec::new())),
                ("empty_map", ComponentValue::Map(BTreeMap::new())),
                ("empty_text", ComponentValue::Text(String::new())),
            ],
        );
        // Entity with zero components.
        put(&mut snapshot, entity(2), &[]);
        // Extreme entity id.
        put(
            &mut snapshot,
            EntityId(u64::MAX),
            &[("id", ComponentValue::Int(1))],
        );

        let bytes = encode_full(&snapshot).unwrap();
        let decoded = decode_full(&bytes).unwrap();
        assert_eq!(decoded, snapshot);
        assert_eq!(decoded.tick, u64::MAX);
        let order: Vec<u64> = decoded.entities.keys().map(|id| id.get()).collect();
        assert_eq!(order, vec![1, 2, u64::MAX]);
        assert!(decoded.get(entity(2)).unwrap().is_empty());
        assert_eq!(
            decoded.get(entity(1)).unwrap()["everything"]
                .as_map()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["a", "zebra", "ä"],
            "map keys are stored and decoded in byte order"
        );
        // Re-encoding the decoded snapshot is byte-identical.
        assert_eq!(encode_full(&decoded).unwrap(), bytes);

        // Empty scene and empty snapshot round-trip as well.
        let empty = ReplicationSnapshot::new(0);
        let empty_bytes = encode_full(&empty).unwrap();
        assert_eq!(decode_full(&empty_bytes).unwrap(), empty);
        assert_eq!(encode_full(&empty).unwrap(), empty_bytes);
    }

    #[test]
    fn encoding_is_deterministic_and_order_independent() {
        let mut first = ReplicationSnapshot::new(5);
        put(
            &mut first,
            entity(1),
            &[
                ("x", ComponentValue::Int(1)),
                ("y", ComponentValue::Float(-0.0)),
            ],
        );
        put(&mut first, entity(2), &[("m", ComponentValue::Bool(true))]);
        put(
            &mut first,
            entity(3),
            &[("t", ComponentValue::Text("t".into()))],
        );

        let mut rebuilt = ReplicationSnapshot::new(5);
        put(
            &mut rebuilt,
            entity(3),
            &[("t", ComponentValue::Text("t".into()))],
        );
        put(
            &mut rebuilt,
            entity(2),
            &[("m", ComponentValue::Bool(true))],
        );
        put(
            &mut rebuilt,
            entity(1),
            &[
                ("y", ComponentValue::Float(0.0)),
                ("x", ComponentValue::Int(1)),
            ],
        );

        let first_once = encode_full(&first).unwrap();
        let first_twice = encode_full(&first).unwrap();
        let rebuilt_once = encode_full(&rebuilt).unwrap();
        assert_eq!(first_once, first_twice);
        assert_eq!(first_once, rebuilt_once);

        // -0.0 is canonicalised to +0.0, so the bytes match a snapshot that
        // stores +0.0 from the start.
        assert!(first_once
            .windows(8)
            .any(|window| window == 0.0f64.to_bits().to_le_bytes()));
        assert!(!first_once
            .windows(8)
            .any(|window| window == (-0.0f64).to_bits().to_le_bytes()));

        // The header is the documented magic, kind and version.
        assert_eq!(&first_once[..8], MAGIC.as_slice());
        assert_eq!(first_once[8], KIND_FULL);
        assert_eq!(first_once[9], FORMAT_VERSION);
    }

    #[test]
    fn delta_roundtrip_and_typed_decoders() {
        let base = simple_snapshot(10, 1);
        let mut current = simple_snapshot(11, 2);
        put(&mut current, entity(2), &[("new", ComponentValue::Null)]);
        let delta = compute_delta(&base, &current).unwrap();
        let delta_bytes = encode_delta(&delta).unwrap();
        let full_bytes = encode_full(&current).unwrap();

        assert_eq!(decode_delta(&delta_bytes).unwrap(), delta);
        assert_eq!(
            decode_encoded(&delta_bytes).unwrap(),
            DecodedSnapshot::Delta(delta.clone())
        );
        assert_eq!(
            decode_encoded(&full_bytes).unwrap(),
            DecodedSnapshot::Full(current.clone())
        );
        let decoded = decode_encoded(&delta_bytes).unwrap();
        assert_eq!(decoded.kind(), SnapshotKind::Delta);
        assert_eq!(decoded.tick(), 11);
        assert_eq!(decoded.base_tick(), Some(10));
        let decoded_full = decode_encoded(&full_bytes).unwrap();
        assert_eq!(decoded_full.kind(), SnapshotKind::Full);
        assert_eq!(decoded_full.tick(), 11);
        assert_eq!(decoded_full.base_tick(), None);

        // Typed decoders reject the other kind.
        assert_eq!(
            decode_full(&delta_bytes),
            Err(NetcodeError::UnexpectedKind {
                expected: SnapshotKind::Full,
                got: SnapshotKind::Delta,
            })
        );
        assert_eq!(
            decode_delta(&full_bytes),
            Err(NetcodeError::UnexpectedKind {
                expected: SnapshotKind::Delta,
                got: SnapshotKind::Full,
            })
        );

        // Applying the decoded delta reproduces the current snapshot exactly,
        // including entity order and component text.
        let decoded_delta = decode_delta(&delta_bytes).unwrap();
        let applied = decoded_delta.apply(&base).unwrap();
        assert_eq!(applied, current);
        assert_eq!(encode_full(&applied).unwrap(), full_bytes);
        assert_eq!(applied.get(entity(1)).unwrap()["v"], ComponentValue::Int(2));
    }

    #[test]
    fn delta_is_much_smaller_than_full_for_a_small_change() {
        let build = |tick: u64, special: i64| {
            let mut snapshot = ReplicationSnapshot::new(tick);
            for index in 1..=100u64 {
                let x = if index == 42 { special } else { index as i64 };
                put(
                    &mut snapshot,
                    entity(index),
                    &[
                        (
                            "position",
                            ComponentValue::Vec3i([x, (index * 2) as i64, -(index as i64)]),
                        ),
                        ("label", ComponentValue::Text(format!("entity-{index:03}"))),
                    ],
                );
            }
            snapshot
        };
        let base = build(100, 42);
        let current = build(101, 9_999);

        let full_bytes = encode_full(&current).unwrap();
        let delta = compute_delta(&base, &current).unwrap();
        let delta_bytes = encode_delta(&delta).unwrap();
        let encoded_delta = EncodedSnapshot {
            bytes: delta_bytes.clone(),
            kind: SnapshotKind::Delta,
            base_tick: Some(100),
            tick: 101,
        };
        let full = EncodedSnapshot {
            bytes: full_bytes.clone(),
            kind: SnapshotKind::Full,
            base_tick: None,
            tick: 101,
        };

        assert!(
            delta_bytes.len() * 2 < full_bytes.len(),
            "delta of {} bytes should be less than half of full {} bytes",
            delta_bytes.len(),
            full_bytes.len()
        );
        assert_eq!(delta.removed_entities.len(), 0);
        assert_eq!(delta.entities.len(), 1);

        let decoded = encoded_delta.decode().unwrap();
        match decoded {
            DecodedSnapshot::Delta(decoded_delta) => {
                assert_eq!(decoded_delta, delta);
                assert_eq!(decoded_delta.apply(&base).unwrap(), current);
            }
            DecodedSnapshot::Full(_) => panic!("expected delta"),
        }
        assert_eq!(
            full.decode().unwrap(),
            DecodedSnapshot::Full(current.clone())
        );
        assert_eq!(decode_full(&full_bytes).unwrap(), current);
    }

    #[test]
    fn headers_truncation_trailing_and_oversize_are_rejected() {
        let snapshot = simple_snapshot(1, 7);
        let valid = encode_full(&snapshot).unwrap();

        // Empty or partial header.
        assert_eq!(decode_encoded(&[]), Err(NetcodeError::Truncated));
        assert_eq!(decode_encoded(b"TRIT"), Err(NetcodeError::Truncated));
        let mut short_header = MAGIC.to_vec();
        short_header.push(KIND_FULL);
        assert_eq!(decode_encoded(&short_header), Err(NetcodeError::Truncated));

        // Wrong magic.
        let mut wrong_magic = valid.clone();
        wrong_magic[0] = b'X';
        assert_eq!(
            decode_encoded(&wrong_magic),
            Err(NetcodeError::InvalidMagic)
        );

        // Unknown kind and unsupported version.
        let mut unknown_kind = MAGIC.to_vec();
        unknown_kind.push(9);
        unknown_kind.push(FORMAT_VERSION);
        assert_eq!(
            decode_encoded(&unknown_kind),
            Err(NetcodeError::UnknownKind(9))
        );
        let mut bad_version = MAGIC.to_vec();
        bad_version.push(KIND_FULL);
        bad_version.push(2);
        assert_eq!(
            decode_encoded(&bad_version),
            Err(NetcodeError::UnsupportedVersion(2))
        );

        // Truncated payloads at every prefix length.
        for cut in [MAGIC.len() + 2, valid.len() - 1] {
            assert_eq!(
                decode_encoded(&valid[..cut]),
                Err(NetcodeError::Truncated),
                "cut at {cut}"
            );
        }
        let mut delta_header_only = MAGIC.to_vec();
        delta_header_only.push(KIND_DELTA);
        delta_header_only.push(FORMAT_VERSION);
        assert_eq!(
            decode_encoded(&delta_header_only),
            Err(NetcodeError::Truncated)
        );

        // Trailing bytes.
        let mut trailing = valid.clone();
        trailing.push(0);
        assert_eq!(
            decode_encoded(&trailing),
            Err(NetcodeError::TrailingBytes(1))
        );
        let mut trailing_two = valid.clone();
        trailing_two.extend_from_slice(&[1, 2]);
        assert_eq!(
            decode_encoded(&trailing_two),
            Err(NetcodeError::TrailingBytes(2))
        );

        // Oversized input is refused before parsing.
        let oversized = vec![0u8; SNAPSHOT_BYTE_LIMIT + 1];
        assert_eq!(
            decode_encoded(&oversized),
            Err(NetcodeError::SnapshotTooLarge {
                bytes: SNAPSHOT_BYTE_LIMIT + 1,
                limit: SNAPSHOT_BYTE_LIMIT,
            })
        );

        // Oversized encoder output is refused as well.
        let mut big = ReplicationSnapshot::new(0);
        let text = "a".repeat(MAX_STRING_BYTES);
        for index in 1..=600u64 {
            put(
                &mut big,
                entity(index),
                &[
                    ("a", ComponentValue::Text(text.clone())),
                    ("b", ComponentValue::Text(text.clone())),
                ],
            );
        }
        assert!(matches!(
            encode_full(&big),
            Err(NetcodeError::SnapshotTooLarge {
                limit: SNAPSHOT_BYTE_LIMIT,
                ..
            })
        ));
    }

    #[test]
    fn value_decoding_rejects_invalid_payloads() {
        // Non-finite floats: NaN, +inf, -inf.
        for bits in [
            f64::NAN.to_bits(),
            f64::INFINITY.to_bits(),
            f64::NEG_INFINITY.to_bits(),
        ] {
            let mut w = writer(SnapshotKind::Full);
            w.put_varint(0);
            w.put_varint(1);
            w.put_varint(1);
            w.put_varint(1);
            write_name(&mut w, "x");
            w.put_u8(TAG_FLOAT);
            w.put_bytes(&bits.to_le_bytes());
            assert_eq!(decode_full(&w.bytes), Err(NetcodeError::NonFiniteFloat));
        }

        // Unknown value tag.
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        write_name(&mut w, "x");
        w.put_u8(99);
        assert_eq!(
            decode_full(&w.bytes),
            Err(NetcodeError::UnknownValueTag(99))
        );

        // Invalid boolean payload byte.
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        write_name(&mut w, "x");
        w.put_u8(TAG_BOOL);
        w.put_u8(2);
        assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidBool(2)));

        // Invalid UTF-8 in text, map key and component name.
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        write_name(&mut w, "x");
        w.put_u8(TAG_TEXT);
        w.put_varint(2);
        w.put_bytes(&[0xff, 0xfe]);
        assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidUtf8));

        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        write_name(&mut w, "x");
        w.put_u8(TAG_MAP);
        w.put_varint(1);
        w.put_varint(1);
        w.put_bytes(&[0xff]);
        w.put_u8(TAG_NULL);
        assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidUtf8));

        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(2);
        w.put_bytes(&[0xff, 0xfe]);
        w.put_u8(TAG_NULL);
        assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidUtf8));

        // Invalid component names (uppercase, empty, too long).
        assert_eq!(
            decode_full(&raw_full_component(1, "Bad", &ComponentValue::Null)),
            Err(NetcodeError::InvalidComponentName("Bad".to_owned()))
        );
        let too_long = "a".repeat(MAX_COMPONENT_NAME_BYTES + 1);
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(2);
        write_name(&mut w, "a");
        w.put_u8(TAG_NULL);
        write_name(&mut w, &too_long);
        w.put_u8(TAG_NULL);
        assert_eq!(
            decode_full(&w.bytes),
            Err(NetcodeError::LengthLimit {
                what: "component name bytes",
                limit: MAX_COMPONENT_NAME_BYTES,
            })
        );
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(0);
        w.put_u8(TAG_NULL);
        assert_eq!(
            decode_full(&w.bytes),
            Err(NetcodeError::InvalidComponentName(String::new()))
        );
    }

    #[test]
    fn decoding_rejects_duplicates_unsorted_entries_zero_ids_and_bad_varints() {
        // Duplicate and unsorted components within one entity.
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(2);
        write_name(&mut w, "a");
        w.put_u8(TAG_NULL);
        write_name(&mut w, "a");
        w.put_u8(TAG_NULL);
        assert_eq!(
            decode_full(&w.bytes),
            Err(NetcodeError::DuplicateEntry("component"))
        );

        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(2);
        write_name(&mut w, "b");
        w.put_u8(TAG_NULL);
        write_name(&mut w, "a");
        w.put_u8(TAG_NULL);
        assert_eq!(
            decode_full(&w.bytes),
            Err(NetcodeError::UnsortedEntries("component"))
        );

        // Duplicate and unsorted map keys.
        let map_tags = |first: &str, second: &str| {
            let mut w = writer(SnapshotKind::Full);
            w.put_varint(0);
            w.put_varint(1);
            w.put_varint(1);
            w.put_varint(1);
            write_name(&mut w, "x");
            w.put_u8(TAG_MAP);
            w.put_varint(2);
            for key in [first, second] {
                w.put_len(key.len());
                w.put_bytes(key.as_bytes());
                w.put_u8(TAG_NULL);
            }
            w.bytes
        };
        assert_eq!(
            decode_full(&map_tags("k", "k")),
            Err(NetcodeError::DuplicateEntry("map key"))
        );
        assert_eq!(
            decode_full(&map_tags("z", "a")),
            Err(NetcodeError::UnsortedEntries("map key"))
        );
        assert!(decode_full(&map_tags("a", "z")).is_ok());

        // Zero entity id.
        assert_eq!(
            decode_full(&raw_full_component(0, "x", &ComponentValue::Null)),
            Err(NetcodeError::ZeroEntityId)
        );

        // Duplicate and unsorted entity ids.
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(2);
        for _ in 0..2 {
            w.put_varint(1);
            w.put_varint(0);
        }
        assert_eq!(
            decode_full(&w.bytes),
            Err(NetcodeError::DuplicateEntry("entity"))
        );

        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(2);
        for id in [2u64, 1] {
            w.put_varint(id);
            w.put_varint(0);
        }
        assert_eq!(
            decode_full(&w.bytes),
            Err(NetcodeError::UnsortedEntries("entity"))
        );

        // Non-canonical and overflowing varints.
        let mut w = writer(SnapshotKind::Full);
        w.put_bytes(&[0x80, 0x00]);
        w.put_varint(0);
        assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidVarint));

        let mut w = writer(SnapshotKind::Full);
        w.put_bytes(&[0xff; 10]);
        assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidVarint));

        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_bytes(&[0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02]);
        assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidVarint));

        // Varint boundary values decode correctly: u64::MAX as tick.
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(u64::MAX);
        w.put_varint(0);
        let snapshot = decode_full(&w.bytes).unwrap();
        assert_eq!(snapshot.tick, u64::MAX);
        assert!(snapshot.is_empty());

        // Delta structure errors: zero removed entity, unsorted/duplicate
        // removed components, and overlap between removed and added.
        let mut w = writer(SnapshotKind::Delta);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(0);
        w.put_varint(0);
        assert_eq!(decode_delta(&w.bytes), Err(NetcodeError::ZeroEntityId));

        let removed_components_delta = |names: &[&str]| {
            let mut w = writer(SnapshotKind::Delta);
            w.put_varint(0);
            w.put_varint(1);
            w.put_varint(0);
            w.put_varint(1);
            w.put_varint(1);
            w.put_varint(0);
            w.put_varint(0);
            w.put_len(names.len());
            for name in names {
                write_name(&mut w, name);
            }
            w.bytes
        };
        assert_eq!(
            decode_delta(&removed_components_delta(&["b", "a"])),
            Err(NetcodeError::UnsortedEntries("removed component"))
        );
        assert_eq!(
            decode_delta(&removed_components_delta(&["a", "a"])),
            Err(NetcodeError::DuplicateEntry("removed component"))
        );
        assert!(decode_delta(&removed_components_delta(&["a", "b"])).is_ok());

        let mut w = writer(SnapshotKind::Delta);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        write_name(&mut w, "a");
        w.put_u8(TAG_NULL);
        w.put_varint(0);
        w.put_varint(1);
        write_name(&mut w, "a");
        assert!(matches!(
            decode_delta(&w.bytes),
            Err(NetcodeError::InvalidDelta(_))
        ));

        // Delta entities must be sorted and unique.
        let mut w = writer(SnapshotKind::Delta);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(0);
        w.put_varint(2);
        for id in [2u64, 1] {
            w.put_varint(id);
            w.put_varint(0);
            w.put_varint(0);
            w.put_varint(0);
        }
        assert_eq!(
            decode_delta(&w.bytes),
            Err(NetcodeError::UnsortedEntries("entity"))
        );
    }

    #[test]
    fn length_prefixes_are_bounded_and_checked_against_remaining_input() {
        // Huge entity count exceeds the hard limit.
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1_000_000);
        assert_eq!(
            decode_encoded(&w.bytes),
            Err(NetcodeError::LengthLimit {
                what: "entities",
                limit: MAX_SNAPSHOT_ENTITIES,
            })
        );

        // Entity count larger than the remaining bytes is truncated, not an
        // allocation request.
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(5);
        assert_eq!(decode_encoded(&w.bytes), Err(NetcodeError::Truncated));

        // Huge string length exceeds the per-string limit; a plausible length
        // larger than the remaining bytes is truncated.
        let text_payload = |len: u64, body: &[u8]| {
            let mut w = writer(SnapshotKind::Full);
            w.put_varint(0);
            w.put_varint(1);
            w.put_varint(1);
            w.put_varint(1);
            write_name(&mut w, "x");
            w.put_u8(TAG_TEXT);
            w.put_varint(len);
            w.put_bytes(body);
            w.bytes
        };
        assert_eq!(
            decode_full(&text_payload(u64::MAX, &[])),
            Err(NetcodeError::LengthLimit {
                what: "string bytes",
                limit: MAX_STRING_BYTES,
            })
        );
        assert_eq!(
            decode_full(&text_payload(100, b"short")),
            Err(NetcodeError::Truncated)
        );

        // Huge list count exceeds MAX_COLLECTION_LEN.
        let list_payload = |count: u64| {
            let mut w = writer(SnapshotKind::Full);
            w.put_varint(0);
            w.put_varint(1);
            w.put_varint(1);
            w.put_varint(1);
            write_name(&mut w, "x");
            w.put_u8(TAG_LIST);
            w.put_varint(count);
            w.bytes
        };
        assert_eq!(
            decode_full(&list_payload(MAX_COLLECTION_LEN as u64 + 1)),
            Err(NetcodeError::LengthLimit {
                what: "list items",
                limit: MAX_COLLECTION_LEN,
            })
        );
        assert_eq!(
            decode_full(&list_payload(1000)),
            Err(NetcodeError::Truncated)
        );

        // Nesting deeper than MAX_VALUE_DEPTH is rejected.
        let mut nested = ComponentValue::Null;
        for _ in 0..=MAX_VALUE_DEPTH {
            nested = ComponentValue::List(vec![nested]);
        }
        assert_eq!(
            decode_full(&raw_full_component(1, "x", &nested)),
            Err(NetcodeError::LengthLimit {
                what: "value depth",
                limit: MAX_VALUE_DEPTH,
            })
        );

        // Too many value nodes.
        let wide = ComponentValue::List(
            (0..9)
                .map(|_| ComponentValue::List(vec![ComponentValue::Null; 1024]))
                .collect(),
        );
        assert_eq!(
            decode_full(&raw_full_component(1, "x", &wide)),
            Err(NetcodeError::LengthLimit {
                what: "value nodes",
                limit: MAX_VALUE_NODES,
            })
        );

        // Too many total text bytes inside one value.
        let long = "a".repeat(MAX_STRING_BYTES);
        let text_heavy = ComponentValue::List(
            (0..17)
                .map(|_| ComponentValue::Text(long.clone()))
                .collect(),
        );
        assert_eq!(
            decode_full(&raw_full_component(1, "x", &text_heavy)),
            Err(NetcodeError::LengthLimit {
                what: "value text bytes",
                limit: MAX_VALUE_TEXT_BYTES,
            })
        );

        // A delta component count above the per-entity limit is refused.
        let mut w = writer(SnapshotKind::Delta);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(MAX_COMPONENTS_PER_ENTITY as u64 + 1);
        assert_eq!(
            decode_delta(&w.bytes),
            Err(NetcodeError::LengthLimit {
                what: "added components",
                limit: MAX_COMPONENTS_PER_ENTITY,
            })
        );
    }

    #[test]
    fn history_selects_delta_or_full_and_records_ack() {
        assert_eq!(
            SnapshotHistory::new(0),
            Err(NetcodeError::InvalidHistoryCapacity {
                capacity: 0,
                limit: MAX_HISTORY_CAPACITY,
            })
        );
        assert_eq!(
            SnapshotHistory::new(MAX_HISTORY_CAPACITY + 1),
            Err(NetcodeError::InvalidHistoryCapacity {
                capacity: MAX_HISTORY_CAPACITY + 1,
                limit: MAX_HISTORY_CAPACITY,
            })
        );

        let default_history = SnapshotHistory::default();
        assert_eq!(default_history.capacity(), DEFAULT_HISTORY_CAPACITY);
        assert!(default_history.is_empty());
        assert_eq!(default_history.len(), 0);
        assert_eq!(default_history.last_acked_tick(), None);

        let s0 = simple_snapshot(0, 10);
        let s1 = simple_snapshot(1, 11);
        let s2 = simple_snapshot(2, 12);

        let mut history = SnapshotHistory::new(2).unwrap();
        history.push(s0.clone()).unwrap();
        history.push(s1.clone()).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history.get(0), Some(&s0));
        assert_eq!(history.get(1), Some(&s1));
        assert_eq!(history.get(2), None);

        // Invalid snapshots are rejected without changing the history.
        let mut invalid = ReplicationSnapshot::new(9);
        invalid.entities.insert(EntityId(0), BTreeMap::new());
        assert!(history.push(invalid).is_err());
        assert_eq!(history.len(), 2);

        // Pushing the same tick replaces the stored snapshot.
        let s1_updated = simple_snapshot(1, 111);
        history.push(s1_updated.clone()).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history.get(1), Some(&s1_updated));

        // Capacity evicts the oldest pushed snapshot.
        history.push(s2.clone()).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history.get(0), None);
        assert_eq!(history.get(1), Some(&s1_updated));
        assert_eq!(history.get(2), Some(&s2));

        // Without an acknowledgement (or with an unknown baseline tick) the
        // encoder emits a full snapshot.
        let full = history.encode_for(None, &s2).unwrap();
        assert_eq!(full.kind, SnapshotKind::Full);
        assert_eq!(full.base_tick, None);
        assert_eq!(full.tick, 2);
        assert_eq!(full.bytes, encode_full(&s2).unwrap());
        assert_eq!(full.decode().unwrap(), DecodedSnapshot::Full(s2.clone()));

        let missing_baseline = history.encode_for(Some(0), &s2).unwrap();
        assert_eq!(missing_baseline.kind, SnapshotKind::Full);
        assert_eq!(missing_baseline.base_tick, None);
        assert_eq!(missing_baseline.bytes, full.bytes);

        let invalid_current = {
            let mut snapshot = ReplicationSnapshot::new(3);
            snapshot.entities.insert(EntityId(0), BTreeMap::new());
            snapshot
        };
        assert!(history.encode_for(None, &invalid_current).is_err());

        // With a known acknowledged baseline the encoder emits a delta.
        let delta_encoded = history.encode_for(Some(1), &s2).unwrap();
        assert_eq!(delta_encoded.kind, SnapshotKind::Delta);
        assert_eq!(delta_encoded.base_tick, Some(1));
        assert_eq!(delta_encoded.tick, 2);
        let expected_delta = compute_delta(&s1_updated, &s2).unwrap();
        assert_eq!(delta_encoded.bytes, encode_delta(&expected_delta).unwrap());
        match delta_encoded.decode().unwrap() {
            DecodedSnapshot::Delta(delta) => {
                assert_eq!(delta, expected_delta);
                assert_eq!(delta.apply(history.get(1).unwrap()).unwrap(), s2);
            }
            DecodedSnapshot::Full(_) => panic!("expected delta"),
        }
        // For a client already at tick 2 the delta is empty but still valid.
        let empty_delta = history.encode_for(Some(2), &s2).unwrap();
        assert_eq!(empty_delta.kind, SnapshotKind::Delta);
        assert_eq!(empty_delta.base_tick, Some(2));
        match empty_delta.decode().unwrap() {
            DecodedSnapshot::Delta(delta) => {
                assert!(delta.is_empty());
                assert_eq!(delta.apply(&s2).unwrap(), s2);
            }
            DecodedSnapshot::Full(_) => panic!("expected delta"),
        }

        // Acknowledgements are monotonic.
        history.ack(3);
        assert_eq!(history.last_acked_tick(), Some(3));
        history.ack(2);
        assert_eq!(history.last_acked_tick(), Some(3));
        history.ack(7);
        assert_eq!(history.last_acked_tick(), Some(7));
    }

    #[test]
    fn encoded_snapshot_decode_verifies_metadata() {
        let base = simple_snapshot(4, 1);
        let current = simple_snapshot(5, 2);
        let full = EncodedSnapshot {
            bytes: encode_full(&current).unwrap(),
            kind: SnapshotKind::Full,
            base_tick: None,
            tick: 5,
        };
        let delta = EncodedSnapshot {
            bytes: encode_delta(&compute_delta(&base, &current).unwrap()).unwrap(),
            kind: SnapshotKind::Delta,
            base_tick: Some(4),
            tick: 5,
        };
        assert_eq!(full.decode().unwrap(), DecodedSnapshot::Full(current));
        assert_eq!(
            delta.decode().unwrap(),
            DecodedSnapshot::Delta(compute_delta(&base, &simple_snapshot(5, 2)).unwrap())
        );

        let mut wrong_tick = full.clone();
        wrong_tick.tick = 6;
        assert_eq!(
            wrong_tick.decode(),
            Err(NetcodeError::MetadataMismatch("tick"))
        );

        let mut wrong_kind = full.clone();
        wrong_kind.kind = SnapshotKind::Delta;
        wrong_kind.base_tick = Some(4);
        assert_eq!(
            wrong_kind.decode(),
            Err(NetcodeError::MetadataMismatch("kind"))
        );

        let mut full_with_base = full.clone();
        full_with_base.base_tick = Some(4);
        assert_eq!(
            full_with_base.decode(),
            Err(NetcodeError::MetadataMismatch("base_tick"))
        );

        let mut wrong_base = delta.clone();
        wrong_base.base_tick = Some(3);
        assert_eq!(
            wrong_base.decode(),
            Err(NetcodeError::MetadataMismatch("base_tick"))
        );

        let mut wrong_delta_tick = delta;
        wrong_delta_tick.tick = 99;
        assert_eq!(
            wrong_delta_tick.decode(),
            Err(NetcodeError::MetadataMismatch("tick"))
        );

        let mut wrong_delta_kind = full;
        wrong_delta_kind.kind = SnapshotKind::Delta;
        wrong_delta_kind.base_tick = Some(4);
        assert_eq!(
            wrong_delta_kind.decode(),
            Err(NetcodeError::MetadataMismatch("kind"))
        );
    }
}
