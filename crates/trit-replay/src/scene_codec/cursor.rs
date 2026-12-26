//! `Cursor`, limited readers, digest conversion and value budget.
//!
//! Split out of `scene_codec.rs` in round 107; same code, own module.

use super::*;

/// A bounds-checked reader over the payload; every read fails with `Truncated`
/// instead of panicking or reading past the end.
pub(super) struct Cursor<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) pos: usize,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub(super) fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    pub(super) fn take(&mut self, len: usize) -> Result<&'a [u8], SceneReplayError> {
        if self.remaining() < len {
            return Err(SceneReplayError::Truncated);
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.bytes[start..self.pos])
    }

    pub(super) fn u8(&mut self) -> Result<u8, SceneReplayError> {
        Ok(self.take(1)?[0])
    }

    pub(super) fn u32(&mut self) -> Result<u32, SceneReplayError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub(super) fn u64(&mut self) -> Result<u64, SceneReplayError> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(raw))
    }

    pub(super) fn i64(&mut self) -> Result<i64, SceneReplayError> {
        Ok(self.u64()? as i64)
    }

    pub(super) fn i32(&mut self) -> Result<i32, SceneReplayError> {
        Ok(self.u32()? as i32)
    }
}

pub(super) fn digest_from_slice(bytes: &[u8]) -> WorldDigest {
    let mut raw = [0u8; DIGEST_LEN];
    raw.copy_from_slice(bytes);
    WorldDigest::from_bytes(raw)
}

pub(super) fn read_opt_entity(
    cursor: &mut Cursor<'_>,
) -> Result<Option<EntityId>, SceneReplayError> {
    match cursor.u8()? {
        0 => Ok(None),
        1 => Ok(Some(EntityId(cursor.u64()?))),
        other => Err(SceneReplayError::InvalidOptionTag(other)),
    }
}

pub(super) fn read_transform(cursor: &mut Cursor<'_>) -> Result<Transform, SceneReplayError> {
    let translation_mm = [cursor.i64()?, cursor.i64()?, cursor.i64()?];
    let rotation_q30 = [cursor.i32()?, cursor.i32()?, cursor.i32()?, cursor.i32()?];
    let scale_q16 = [cursor.i32()?, cursor.i32()?, cursor.i32()?];
    Ok(Transform {
        translation_mm,
        rotation_q30,
        scale_q16,
    })
}

pub(super) fn read_opt_transform(
    cursor: &mut Cursor<'_>,
) -> Result<Option<Transform>, SceneReplayError> {
    match cursor.u8()? {
        0 => Ok(None),
        1 => Ok(Some(read_transform(cursor)?)),
        other => Err(SceneReplayError::InvalidOptionTag(other)),
    }
}

pub(super) fn read_string_limited(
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

pub(super) fn read_opt_string(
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

pub(super) struct ValueBudget {
    pub(super) nodes: usize,
    pub(super) text_bytes: usize,
}

pub(super) fn read_value_string(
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
