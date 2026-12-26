//! Frame checksum, kind checks, frame finishing/parsing and raw frame encoding.
//!
//! Split out of `scene_wire.rs` in round 107; same code, own module.

use super::*;

pub(super) fn frame_checksum(kind: u8, payload_len: u32, payload: &[u8]) -> u32 {
    let len_bytes = payload_len.to_le_bytes();
    let meta = [
        SCENE_PROTOCOL_VERSION,
        kind,
        len_bytes[0],
        len_bytes[1],
        len_bytes[2],
        len_bytes[3],
    ];
    let hash = fnv1a32(&meta, FNV_OFFSET_BASIS);
    fnv1a32(payload, hash)
}

pub(super) fn is_known_kind(kind: u8) -> bool {
    (KIND_JOIN..=KIND_SERVER_UDP_DISABLE).contains(&kind)
}

pub(super) fn is_client_kind(kind: u8) -> bool {
    (KIND_JOIN..=KIND_LEAVE).contains(&kind)
        || (KIND_JOIN_RESUME..=KIND_UDP_DISABLE).contains(&kind)
}

pub(super) fn is_server_kind(kind: u8) -> bool {
    (KIND_WELCOME..=KIND_REJECT).contains(&kind)
        || (KIND_UDP_ACCEPT..=KIND_SERVER_UDP_DISABLE).contains(&kind)
}

pub(super) fn finish_frame(kind: u8, payload: &[u8]) -> Result<Vec<u8>, SceneWireError> {
    let total = SCENE_HEADER_LEN.saturating_add(payload.len());
    if total > MAX_SCENE_FRAME_BYTES {
        return Err(SceneWireError::FrameTooLarge {
            len: total,
            limit: MAX_SCENE_FRAME_BYTES,
        });
    }
    let payload_len = u32::try_from(payload.len()).map_err(|_| SceneWireError::FrameTooLarge {
        len: usize::MAX,
        limit: MAX_SCENE_FRAME_BYTES,
    })?;
    let checksum = frame_checksum(kind, payload_len, payload);
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&SCENE_MAGIC);
    frame.push(SCENE_PROTOCOL_VERSION);
    frame.push(kind);
    frame.extend_from_slice(&payload_len.to_le_bytes());
    frame.extend_from_slice(&checksum.to_le_bytes());
    frame.extend_from_slice(payload);
    Ok(frame)
}

pub(super) fn parse_frame(bytes: &[u8]) -> Result<(u8, &[u8]), SceneWireError> {
    if bytes.len() < SCENE_HEADER_LEN {
        return Err(SceneWireError::Truncated);
    }
    if bytes[..4] != SCENE_MAGIC[..] {
        return Err(SceneWireError::BadMagic {
            found: [bytes[0], bytes[1], bytes[2], bytes[3]],
        });
    }
    let version = bytes[4];
    if version != SCENE_PROTOCOL_VERSION {
        return Err(SceneWireError::UnsupportedVersion { found: version });
    }
    let kind = bytes[5];
    if !is_known_kind(kind) {
        return Err(SceneWireError::UnknownKind(kind));
    }
    let payload_len = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
    let total = SCENE_HEADER_LEN
        .checked_add(payload_len)
        .ok_or(SceneWireError::FrameTooLarge {
            len: usize::MAX,
            limit: MAX_SCENE_FRAME_BYTES,
        })?;
    if total > MAX_SCENE_FRAME_BYTES {
        return Err(SceneWireError::FrameTooLarge {
            len: total,
            limit: MAX_SCENE_FRAME_BYTES,
        });
    }
    if bytes.len() < total {
        return Err(SceneWireError::Truncated);
    }
    if bytes.len() > total {
        return Err(SceneWireError::TrailingBytes {
            extra: bytes.len() - total,
        });
    }
    let stored = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
    let payload = &bytes[SCENE_HEADER_LEN..total];
    let expected = frame_checksum(
        kind,
        u32::try_from(payload_len).unwrap_or(u32::MAX),
        payload,
    );
    if expected != stored {
        return Err(SceneWireError::BadChecksum {
            expected,
            found: stored,
        });
    }
    Ok((kind, payload))
}

/// Builds a raw scene frame with an arbitrary `kind` and payload.
///
/// The header (magic, version, length, checksum) is always well-formed and
/// the size limit is enforced. This helper exists for tools and tests that
/// need to craft frames with an unknown kind, trailing payload bytes or an
/// invalid field value; normal clients and servers use
/// [`encode_client_message`] / [`encode_server_message`].
pub fn encode_raw_frame(kind: u8, payload: &[u8]) -> Result<Vec<u8>, SceneWireError> {
    finish_frame(kind, payload)
}

/// FNV-1a 32-bit hash used by the scene frame checksum.
fn fnv1a32(bytes: &[u8], seed: u32) -> u32 {
    let mut hash = seed;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}
