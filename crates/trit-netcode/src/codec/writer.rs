//! Writer primitive, zigzag helpers and value encoding.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

// ---------------------------------------------------------------------------
// Writer and primitive encodings
// ---------------------------------------------------------------------------

pub(super) fn zigzag_encode(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

pub(super) fn zigzag_decode(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

pub(super) struct Writer {
    pub(super) bytes: Vec<u8>,
}

impl Writer {
    pub(super) fn new(kind: SnapshotKind) -> Self {
        let mut bytes = Vec::with_capacity(32);
        bytes.extend_from_slice(MAGIC);
        bytes.push(kind.tag());
        bytes.push(FORMAT_VERSION);
        Self { bytes }
    }

    pub(super) fn put_u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    pub(super) fn put_bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    pub(super) fn put_varint(&mut self, mut value: u64) {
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

    pub(super) fn put_zigzag(&mut self, value: i64) {
        self.put_varint(zigzag_encode(value));
    }

    pub(super) fn put_len(&mut self, len: usize) {
        self.put_varint(len as u64);
    }

    pub(super) fn check_limit(&self) -> Result<(), NetcodeError> {
        if self.bytes.len() > MAX_SNAPSHOT_BYTES {
            Err(NetcodeError::SnapshotTooLarge {
                bytes: self.bytes.len(),
                limit: MAX_SNAPSHOT_BYTES,
            })
        } else {
            Ok(())
        }
    }

    pub(super) fn finish(self) -> Result<Vec<u8>, NetcodeError> {
        self.check_limit()?;
        Ok(self.bytes)
    }
}

pub(super) fn write_name(writer: &mut Writer, name: &str) {
    writer.put_len(name.len());
    writer.put_bytes(name.as_bytes());
}

pub(super) fn encode_value(
    writer: &mut Writer,
    value: &ComponentValue,
) -> Result<(), NetcodeError> {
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
