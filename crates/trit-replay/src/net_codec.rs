//! Versioned binary persistence for [`SceneNetReplay`].
//!
//! # Format (version 1)
//!
//! All integers are little-endian. The file starts with a 30-byte header:
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 18   | magic `TRITSCENENETREPLAY` (ASCII) |
//! | 18     | 4    | format version (`u32`, currently `1`) |
//! | 22     | 8    | checksum: FNV-1a 64 of every byte after this field |
//! | 30     | ...  | payload |
//!
//! Payload, in order:
//!
//! - `fixed_dt_ns` (`u64`, `1..=MAX_DT_NS`);
//! - initial checkpoint text: `u32` byte length followed by UTF-8 bytes (at
//!   most [`crate::MAX_INITIAL_RUNTIME_BYTES`]);
//! - initial digest: 16 bytes ([`WorldDigest::as_bytes`]);
//! - frame count (`u32`, at most [`crate::MAX_FRAMES`]);
//! - frames: frame index (`u64`, consecutive from `0`), input count (`u32`, at
//!   most [`crate::MAX_NET_INPUTS_PER_FRAME`]), every input as client id
//!   (`u64`) plus one tagged component value, then the 16-byte frame digest.
//!
//! Component values use the same tagged layout as the scene wire protocol:
//! tag bytes `0 Null`, `1 Bool(u8)`, `2 Int(i64 LE)`, `3 Float(f64 LE bits,
//! finite)`, `4 Text(u32 len + UTF-8)`, `5 Vec3i(3 x i64 LE)`, `6 List(u32 count
//! + values)` and `7 Map(u32 count + (key string, value) pairs)`.
//!
//! The checksum is a non-cryptographic change detector, not a signature.
//! Decoding is strict and bounded: the size limit is enforced before any parse;
//! magic, version, header length and checksum are checked first; every declared
//! length and count is compared with its hard limit and the remaining bytes
//! before memory is allocated; truncated or trailing data, invalid UTF-8,
//! duplicate or skipped frame indices, zero/oversized `fixed_dt_ns`, unknown
//! value tags, invalid booleans, non-finite floats, duplicate map keys,
//! invalid component values and bad checkpoints are rejected. The decoded
//! initial checkpoint must canonicalize, its fixed step must equal the stored
//! `fixed_dt_ns` and its digest must equal the stored initial digest.
//!
//! [`SceneNetReplay::save`] writes a uniquely named sibling `create_new` temp
//! file, fsyncs it and renames it over the destination; a failed write or
//! rename removes the temp file and keeps the old destination.
//! [`SceneNetReplay::load`] checks the file size before reading it.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use trit_scene::{
    ComponentValue, MAX_COLLECTION_LEN, MAX_STRING_BYTES, MAX_VALUE_DEPTH, MAX_VALUE_NODES,
    MAX_VALUE_TEXT_BYTES,
};
use trit_scene_runtime::SceneRuntimeCheckpoint;

use crate::digest::{digest_text, fnv1a_64, WorldDigest};
use crate::net_replay::{
    validate_net_dt, NetInput, NetReplayError, NetReplayFrame, SceneNetReplay,
};
use crate::runtime_codec::replace_file_atomically;
use crate::{
    MAX_FRAMES, MAX_INITIAL_RUNTIME_BYTES, MAX_NET_FRAME_INPUT_BYTES, MAX_NET_INPUTS_PER_FRAME,
    MAX_NET_REPLAY_BYTES,
};

/// File magic: `TRITSCENENETREPLAY` (18 bytes).
pub(crate) const NET_REPLAY_MAGIC: &[u8; 18] = b"TRITSCENENETREPLAY";
/// The only network replay format version this crate writes and reads.
pub(crate) const NET_FORMAT_VERSION: u32 = 1;
/// Magic (18) + version (4) + checksum (8).
pub(crate) const NET_HEADER_LEN: usize = 18 + 4 + 8;
/// Frame index (8) + input count (4) + digest (16).
pub(crate) const NET_FRAME_OVERHEAD: usize = 8 + 4 + 16;
const DIGEST_LEN: usize = 16;

/// Encoded byte length of payload fields preceding the frames.
pub(crate) fn net_initial_payload_len(text_len: usize) -> usize {
    8 + 4 + text_len + DIGEST_LEN + 4
}

/// Encoded byte length of one component value, validating it first.
pub(crate) fn encoded_value_len(value: &ComponentValue) -> Result<usize, NetReplayError> {
    value
        .validate()
        .map_err(|error| NetReplayError::InvalidValue(error.to_string()))?;
    Ok(encoded_value_len_unchecked(value))
}

fn encoded_value_len_unchecked(value: &ComponentValue) -> usize {
    match value {
        ComponentValue::Null => 1,
        ComponentValue::Bool(_) => 2,
        ComponentValue::Int(_) | ComponentValue::Float(_) => 9,
        ComponentValue::Text(text) => 5 + text.len(),
        ComponentValue::Vec3i(_) => 25,
        ComponentValue::List(items) => {
            5 + items.iter().map(encoded_value_len_unchecked).sum::<usize>()
        }
        ComponentValue::Map(entries) => {
            let mut total = 5usize;
            for (key, item) in entries {
                total = total
                    .saturating_add(4)
                    .saturating_add(key.len())
                    .saturating_add(encoded_value_len_unchecked(item));
            }
            total
        }
    }
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_value(out: &mut Vec<u8>, value: &ComponentValue) -> Result<(), NetReplayError> {
    value
        .validate()
        .map_err(|error| NetReplayError::InvalidValue(error.to_string()))?;
    write_value_unchecked(out, value);
    Ok(())
}

fn write_string(out: &mut Vec<u8>, text: &str) {
    push_u32(out, text.len() as u32);
    out.extend_from_slice(text.as_bytes());
}

fn write_value_unchecked(out: &mut Vec<u8>, value: &ComponentValue) {
    match value {
        ComponentValue::Null => out.push(0),
        ComponentValue::Bool(flag) => {
            out.push(1);
            out.push(u8::from(*flag));
        }
        ComponentValue::Int(number) => {
            out.push(2);
            out.extend_from_slice(&number.to_le_bytes());
        }
        ComponentValue::Float(number) => {
            out.push(3);
            out.extend_from_slice(&number.to_bits().to_le_bytes());
        }
        ComponentValue::Text(text) => {
            out.push(4);
            write_string(out, text);
        }
        ComponentValue::Vec3i(vector) => {
            out.push(5);
            for axis in vector {
                out.extend_from_slice(&axis.to_le_bytes());
            }
        }
        ComponentValue::List(items) => {
            out.push(6);
            push_u32(out, items.len() as u32);
            for item in items {
                write_value_unchecked(out, item);
            }
        }
        ComponentValue::Map(entries) => {
            out.push(7);
            push_u32(out, entries.len() as u32);
            for (key, item) in entries {
                write_string(out, key);
                write_value_unchecked(out, item);
            }
        }
    }
}

/// A bounds-checked reader over the payload.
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

    fn take(&mut self, len: usize) -> Result<&'a [u8], NetReplayError> {
        if self.remaining() < len {
            return Err(NetReplayError::Truncated);
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.bytes[start..self.pos])
    }

    fn u8(&mut self) -> Result<u8, NetReplayError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, NetReplayError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, NetReplayError> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(raw))
    }

    fn i64(&mut self) -> Result<i64, NetReplayError> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        Ok(i64::from_le_bytes(raw))
    }
}

struct ValueReader {
    nodes: usize,
    text_bytes: usize,
}

impl ValueReader {
    fn new() -> Self {
        Self {
            nodes: 0,
            text_bytes: 0,
        }
    }

    fn count_node(&mut self) -> Result<(), NetReplayError> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_VALUE_NODES {
            return Err(NetReplayError::InvalidValue(format!(
                "component value exceeds {MAX_VALUE_NODES} nodes"
            )));
        }
        Ok(())
    }

    fn text(&mut self, cursor: &mut Cursor<'_>) -> Result<String, NetReplayError> {
        let len = cursor.u32()? as usize;
        if len > MAX_STRING_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "string bytes",
                value: len as u64,
                max: MAX_STRING_BYTES as u64,
            });
        }
        self.text_bytes = self.text_bytes.saturating_add(len);
        if self.text_bytes > MAX_VALUE_TEXT_BYTES {
            return Err(NetReplayError::InvalidValue(format!(
                "component value exceeds {MAX_VALUE_TEXT_BYTES} text bytes"
            )));
        }
        let raw = cursor.take(len)?;
        let text = std::str::from_utf8(raw).map_err(|_| NetReplayError::InvalidUtf8)?;
        Ok(text.to_owned())
    }

    fn value(
        &mut self,
        cursor: &mut Cursor<'_>,
        depth: usize,
    ) -> Result<ComponentValue, NetReplayError> {
        if depth > MAX_VALUE_DEPTH {
            return Err(NetReplayError::InvalidValue(format!(
                "component value nesting exceeds {MAX_VALUE_DEPTH}"
            )));
        }
        self.count_node()?;
        let tag = cursor.u8()?;
        match tag {
            0 => Ok(ComponentValue::Null),
            1 => match cursor.u8()? {
                0 => Ok(ComponentValue::Bool(false)),
                1 => Ok(ComponentValue::Bool(true)),
                other => Err(NetReplayError::InvalidBool(other)),
            },
            2 => Ok(ComponentValue::Int(cursor.i64()?)),
            3 => {
                let bits = cursor.u64()?;
                let number = f64::from_bits(bits);
                if number.is_finite() {
                    Ok(ComponentValue::Float(number))
                } else {
                    Err(NetReplayError::InvalidValue(
                        "float must be finite".to_owned(),
                    ))
                }
            }
            4 => Ok(ComponentValue::Text(self.text(cursor)?)),
            5 => Ok(ComponentValue::Vec3i([
                cursor.i64()?,
                cursor.i64()?,
                cursor.i64()?,
            ])),
            6 => {
                let count = cursor.u32()? as usize;
                if count > MAX_COLLECTION_LEN {
                    return Err(NetReplayError::InvalidValue(format!(
                        "list has {count} items, limit is {MAX_COLLECTION_LEN}"
                    )));
                }
                let mut items = Vec::with_capacity(count.min(MAX_COLLECTION_LEN));
                for _ in 0..count {
                    items.push(self.value(cursor, depth + 1)?);
                }
                Ok(ComponentValue::List(items))
            }
            7 => {
                let count = cursor.u32()? as usize;
                if count > MAX_COLLECTION_LEN {
                    return Err(NetReplayError::InvalidValue(format!(
                        "map has {count} entries, limit is {MAX_COLLECTION_LEN}"
                    )));
                }
                let mut entries = BTreeMap::new();
                for _ in 0..count {
                    let key = self.text(cursor)?;
                    let item = self.value(cursor, depth + 1)?;
                    if entries.insert(key, item).is_some() {
                        return Err(NetReplayError::InvalidValue(
                            "duplicate map key in component value".to_owned(),
                        ));
                    }
                }
                Ok(ComponentValue::Map(entries))
            }
            other => Err(NetReplayError::UnknownValueTag(other)),
        }
    }
}

fn digest_from_slice(bytes: &[u8]) -> WorldDigest {
    let mut raw = [0u8; DIGEST_LEN];
    raw.copy_from_slice(bytes);
    WorldDigest::from_bytes(raw)
}

impl SceneNetReplay {
    /// Validate every format limit and return the encoded payload length.
    fn validate_for_encoding(&self) -> Result<usize, NetReplayError> {
        if self.initial_checkpoint_text.len() > MAX_INITIAL_RUNTIME_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "initial checkpoint bytes",
                value: self.initial_checkpoint_text.len() as u64,
                max: MAX_INITIAL_RUNTIME_BYTES as u64,
            });
        }
        if self.frames.len() > MAX_FRAMES {
            return Err(NetReplayError::LimitExceeded {
                what: "frames",
                value: self.frames.len() as u64,
                max: MAX_FRAMES as u64,
            });
        }
        validate_net_dt(self.fixed_dt_ns)?;
        let mut payload_len = net_initial_payload_len(self.initial_checkpoint_text.len());
        for (expected_index, frame) in self.frames.iter().enumerate() {
            let expected = expected_index as u64;
            if frame.index < expected {
                return Err(NetReplayError::DuplicateFrame(frame.index));
            }
            if frame.index > expected {
                return Err(NetReplayError::FrameGap {
                    expected,
                    found: frame.index,
                });
            }
            if frame.inputs.len() > MAX_NET_INPUTS_PER_FRAME {
                return Err(NetReplayError::LimitExceeded {
                    what: "inputs per frame",
                    value: frame.inputs.len() as u64,
                    max: MAX_NET_INPUTS_PER_FRAME as u64,
                });
            }
            let mut input_bytes = 0usize;
            for input in &frame.inputs {
                input
                    .payload
                    .validate()
                    .map_err(|error| NetReplayError::InvalidPayload {
                        client: input.client,
                        error: error.to_string(),
                    })?;
                input_bytes =
                    input_bytes.saturating_add(encoded_value_len_unchecked(&input.payload));
            }
            if input_bytes > MAX_NET_FRAME_INPUT_BYTES {
                return Err(NetReplayError::LimitExceeded {
                    what: "frame input bytes",
                    value: input_bytes as u64,
                    max: MAX_NET_FRAME_INPUT_BYTES as u64,
                });
            }
            payload_len = payload_len
                .saturating_add(NET_FRAME_OVERHEAD)
                .saturating_add(frame.inputs.len().saturating_mul(8))
                .saturating_add(input_bytes);
        }
        let total = NET_HEADER_LEN.saturating_add(payload_len);
        if total > MAX_NET_REPLAY_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "net replay bytes",
                value: total as u64,
                max: MAX_NET_REPLAY_BYTES as u64,
            });
        }
        Ok(payload_len)
    }

    /// Encode this replay into the version-1 binary format.
    ///
    /// Every limit is checked before output is allocated; encoding is
    /// deterministic.
    pub fn to_bytes(&self) -> Result<Vec<u8>, NetReplayError> {
        let payload_len = self.validate_for_encoding()?;
        let total = NET_HEADER_LEN.saturating_add(payload_len);
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(NET_REPLAY_MAGIC);
        out.extend_from_slice(&NET_FORMAT_VERSION.to_le_bytes());
        let checksum_at = out.len();
        out.extend_from_slice(&[0u8; 8]);
        push_u64(&mut out, self.fixed_dt_ns);
        push_u32(&mut out, self.initial_checkpoint_text.len() as u32);
        out.extend_from_slice(self.initial_checkpoint_text.as_bytes());
        out.extend_from_slice(&self.initial_digest.as_bytes());
        push_u32(&mut out, self.frames.len() as u32);
        for frame in &self.frames {
            push_u64(&mut out, frame.index);
            push_u32(&mut out, frame.inputs.len() as u32);
            for input in &frame.inputs {
                push_u64(&mut out, input.client);
                write_value(&mut out, &input.payload)?;
            }
            out.extend_from_slice(&frame.digest.as_bytes());
        }
        let checksum = fnv1a_64(&out[NET_HEADER_LEN..]);
        out[checksum_at..checksum_at + 8].copy_from_slice(&checksum.to_le_bytes());
        Ok(out)
    }

    /// Strictly decode a network replay from the version-1 binary format.
    pub fn from_bytes(bytes: &[u8]) -> Result<SceneNetReplay, NetReplayError> {
        if bytes.len() > MAX_NET_REPLAY_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "net replay bytes",
                value: bytes.len() as u64,
                max: MAX_NET_REPLAY_BYTES as u64,
            });
        }
        if bytes.len() < NET_REPLAY_MAGIC.len() {
            return Err(NetReplayError::Truncated);
        }
        if &bytes[..NET_REPLAY_MAGIC.len()] != NET_REPLAY_MAGIC {
            return Err(NetReplayError::BadMagic);
        }
        if bytes.len() < NET_HEADER_LEN {
            return Err(NetReplayError::Truncated);
        }
        let version = u32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
        if version != NET_FORMAT_VERSION {
            return Err(NetReplayError::UnsupportedVersion(version));
        }
        let mut checksum_raw = [0u8; 8];
        checksum_raw.copy_from_slice(&bytes[22..30]);
        let expected_checksum = u64::from_le_bytes(checksum_raw);
        let payload = &bytes[NET_HEADER_LEN..];
        let actual_checksum = fnv1a_64(payload);
        if actual_checksum != expected_checksum {
            return Err(NetReplayError::ChecksumMismatch {
                expected: expected_checksum,
                actual: actual_checksum,
            });
        }

        let mut cursor = Cursor::new(payload);
        let fixed_dt_ns = cursor.u64()?;
        validate_net_dt(fixed_dt_ns)?;

        let text_len = cursor.u32()? as usize;
        if text_len > MAX_INITIAL_RUNTIME_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "initial checkpoint bytes",
                value: text_len as u64,
                max: MAX_INITIAL_RUNTIME_BYTES as u64,
            });
        }
        let text_bytes = cursor.take(text_len)?;
        let raw_text = std::str::from_utf8(text_bytes).map_err(|_| NetReplayError::InvalidUtf8)?;
        let stored_digest = digest_from_slice(cursor.take(DIGEST_LEN)?);

        let frame_count = cursor.u32()? as usize;
        if frame_count > MAX_FRAMES {
            return Err(NetReplayError::LimitExceeded {
                what: "frames",
                value: frame_count as u64,
                max: MAX_FRAMES as u64,
            });
        }
        if (frame_count as u64).saturating_mul(NET_FRAME_OVERHEAD as u64)
            > cursor.remaining() as u64
        {
            return Err(NetReplayError::Truncated);
        }
        let mut frames = Vec::with_capacity(frame_count);
        for expected_index in 0..frame_count {
            let frame_index = cursor.u64()?;
            let expected = expected_index as u64;
            if frame_index < expected {
                return Err(NetReplayError::DuplicateFrame(frame_index));
            }
            if frame_index > expected {
                return Err(NetReplayError::FrameGap {
                    expected,
                    found: frame_index,
                });
            }
            let input_count = cursor.u32()? as usize;
            if input_count > MAX_NET_INPUTS_PER_FRAME {
                return Err(NetReplayError::LimitExceeded {
                    what: "inputs per frame",
                    value: input_count as u64,
                    max: MAX_NET_INPUTS_PER_FRAME as u64,
                });
            }
            if (input_count as u64).saturating_mul(8) > cursor.remaining() as u64 {
                return Err(NetReplayError::Truncated);
            }
            let mut inputs = Vec::with_capacity(input_count);
            let mut input_bytes = 0usize;
            for _ in 0..input_count {
                let client = cursor.u64()?;
                let mut reader = ValueReader::new();
                let payload = reader.value(&mut cursor, 0)?;
                payload
                    .validate()
                    .map_err(|error| NetReplayError::InvalidValue(error.to_string()))?;
                input_bytes = input_bytes.saturating_add(encoded_value_len_unchecked(&payload));
                inputs.push(NetInput { client, payload });
            }
            if input_bytes > MAX_NET_FRAME_INPUT_BYTES {
                return Err(NetReplayError::LimitExceeded {
                    what: "frame input bytes",
                    value: input_bytes as u64,
                    max: MAX_NET_FRAME_INPUT_BYTES as u64,
                });
            }
            let digest = digest_from_slice(cursor.take(DIGEST_LEN)?);
            frames.push(NetReplayFrame {
                index: frame_index,
                inputs,
                digest,
            });
        }
        if cursor.remaining() != 0 {
            return Err(NetReplayError::TrailingBytes {
                extra: cursor.remaining(),
            });
        }

        let checkpoint = SceneRuntimeCheckpoint::from_text(raw_text)
            .map_err(|error| NetReplayError::InvalidInitialCheckpoint(error.to_string()))?;
        let canonical = checkpoint
            .try_to_text()
            .map_err(|error| NetReplayError::InvalidInitialCheckpoint(error.to_string()))?;
        if canonical.len() > MAX_INITIAL_RUNTIME_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "initial checkpoint bytes",
                value: canonical.len() as u64,
                max: MAX_INITIAL_RUNTIME_BYTES as u64,
            });
        }
        if checkpoint.fixed_dt_ns() != fixed_dt_ns {
            return Err(NetReplayError::FixedStepMismatch {
                expected: fixed_dt_ns,
                found: checkpoint.fixed_dt_ns(),
            });
        }
        let actual_digest = digest_text(&canonical);
        if actual_digest != stored_digest {
            return Err(NetReplayError::InitialDigestMismatch {
                expected: stored_digest,
                actual: actual_digest,
            });
        }
        Ok(SceneNetReplay {
            initial_checkpoint_text: canonical,
            initial_digest: stored_digest,
            fixed_dt_ns,
            frames,
        })
    }

    /// Atomically save this replay to `path` in the version-1 binary format.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), NetReplayError> {
        let bytes = self.to_bytes()?;
        if bytes.len() > MAX_NET_REPLAY_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "net replay bytes",
                value: bytes.len() as u64,
                max: MAX_NET_REPLAY_BYTES as u64,
            });
        }
        replace_file_atomically(path.as_ref(), &bytes).map_err(NetReplayError::Io)
    }

    /// Load a network replay from `path`, bounding the file size first.
    pub fn load(path: impl AsRef<Path>) -> Result<SceneNetReplay, NetReplayError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(NetReplayError::Io)?;
        if metadata.len() > MAX_NET_REPLAY_BYTES as u64 {
            return Err(NetReplayError::LimitExceeded {
                what: "net replay bytes",
                value: metadata.len(),
                max: MAX_NET_REPLAY_BYTES as u64,
            });
        }
        let bytes = fs::read(path).map_err(NetReplayError::Io)?;
        Self::from_bytes(&bytes)
    }
}
