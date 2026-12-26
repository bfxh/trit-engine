//! Checksums, frame encode/decode, header parsing and verification.
//!
//! Split out of `wire.rs` in round 107; same code, own module.

use super::*;

pub(super) const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;

pub(super) const FNV_PRIME: u32 = 0x0100_0193;

pub(super) fn fnv1a32(bytes: &[u8]) -> u32 {
    let mut hash = FNV_OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// FNV-1a over the header bytes `(version, type, payload_len)` and the payload.
pub(super) fn frame_checksum(kind: u8, payload_len: u32, payload: &[u8]) -> u32 {
    let len_bytes = payload_len.to_le_bytes();
    let meta = [
        PROTOCOL_VERSION,
        kind,
        len_bytes[0],
        len_bytes[1],
        len_bytes[2],
        len_bytes[3],
    ];
    let mut hash = fnv1a32(&meta);
    for &byte in payload {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Encode a message into a complete frame (header, checksum and payload).
///
/// This is infallible for every message the authority or replica can build.
/// Messages are limited in size by configuration; the only theoretical way to
/// overflow the 32-bit length field is a caller-built snapshot with billions of
/// players, which would already exceed addressable memory.
pub fn encode(message: &Message) -> Vec<u8> {
    let kind = message.type_id();
    let mut payload = Vec::new();
    encode_payload(message, &mut payload);
    debug_assert!(payload.len() <= u32::MAX as usize);
    let payload_len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    let len_bytes = payload_len.to_le_bytes();
    let checksum = frame_checksum(kind, payload_len, &payload);

    let mut frame = Vec::with_capacity(HEADER_LEN.saturating_add(payload.len()));
    frame.extend_from_slice(&MAGIC);
    frame.push(PROTOCOL_VERSION);
    frame.push(kind);
    frame.extend_from_slice(&len_bytes);
    frame.extend_from_slice(&checksum.to_le_bytes());
    frame.extend_from_slice(&payload);
    frame
}

/// Decode one complete frame from `bytes`.
///
/// The declared payload length is validated against `limits.max_frame_bytes`
/// before any payload is inspected or allocated. Trailing bytes after the
/// declared frame, trailing bytes inside the payload, a bad checksum, invalid
/// UTF-8 and unknown enum values are all errors.
pub fn decode(bytes: &[u8], limits: &Limits) -> Result<Message, WireError> {
    let header = parse_header(bytes, limits)?;
    let total = HEADER_LEN + header.payload_len;
    if bytes.len() < total {
        return Err(WireError::Truncated);
    }
    if bytes.len() > total {
        return Err(WireError::TrailingBytes {
            extra: bytes.len() - total,
        });
    }
    let payload = &bytes[HEADER_LEN..total];
    verify_and_decode(header.kind, payload, header.checksum, limits)
}

/// Write one encoded frame to `writer` without flushing.
///
/// Callers that need the bytes on the wire immediately (for example over a
/// `TcpStream`) must call `flush` themselves or use
/// [`crate::FrameChannel::send`].
pub fn write_frame<W: Write>(writer: &mut W, message: &Message) -> Result<(), WireError> {
    let frame = encode(message);
    writer.write_all(&frame).map_err(WireError::Io)
}

/// Read one frame from `reader`, returning `Ok(None)` on a clean EOF at a frame
/// boundary.
///
/// The header is validated (magic, version, type and declared length against
/// `limits.max_frame_bytes`) before the payload buffer is allocated, so an
/// untrusted length can never drive allocation. EOF in the middle of a header or
/// payload is [`WireError::Truncated`]. Any framing error leaves the stream
/// position undefined; close the stream after an error.
pub fn read_frame<R: Read>(reader: &mut R, limits: &Limits) -> Result<Option<Message>, WireError> {
    let mut header_bytes = [0u8; HEADER_LEN];
    let mut filled = 0;
    while filled < HEADER_LEN {
        match reader.read(&mut header_bytes[filled..]) {
            Ok(0) => {
                return if filled == 0 {
                    Ok(None)
                } else {
                    Err(WireError::Truncated)
                };
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(WireError::Io(error)),
        }
    }

    let header = parse_header(&header_bytes, limits)?;
    // `parse_header` has already proven `HEADER_LEN + payload_len` fits both
    // `limits.max_frame_bytes` and `usize`, so this allocation is bounded.
    let mut payload = vec![0u8; header.payload_len];
    let mut filled = 0;
    while filled < payload.len() {
        match reader.read(&mut payload[filled..]) {
            Ok(0) => return Err(WireError::Truncated),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(WireError::Io(error)),
        }
    }
    verify_and_decode(header.kind, &payload, header.checksum, limits).map(Some)
}

pub(super) struct Header {
    pub(super) kind: u8,
    pub(super) payload_len: usize,
    pub(super) checksum: u32,
}

pub(super) fn is_known_type(kind: u8) -> bool {
    matches!(
        kind,
        TYPE_HELLO
            | TYPE_JOIN
            | TYPE_WELCOME
            | TYPE_INPUT
            | TYPE_SNAPSHOT
            | TYPE_ACK
            | TYPE_COMMAND_ACK
            | TYPE_REJECT
            | TYPE_LEAVE
    )
}

pub(super) fn parse_header(bytes: &[u8], limits: &Limits) -> Result<Header, WireError> {
    if bytes.len() < HEADER_LEN {
        return Err(WireError::Truncated);
    }
    if bytes[..4] != MAGIC[..] {
        return Err(WireError::BadMagic {
            found: [bytes[0], bytes[1], bytes[2], bytes[3]],
        });
    }
    let version = bytes[4];
    if version != PROTOCOL_VERSION {
        return Err(WireError::UnsupportedVersion { found: version });
    }
    let kind = bytes[5];
    if !is_known_type(kind) {
        return Err(WireError::UnknownType(kind));
    }
    let payload_len = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
    let total = HEADER_LEN as u64 + payload_len as u64;
    if total > limits.max_frame_bytes as u64 {
        return Err(WireError::FrameTooLarge {
            len: usize::try_from(total).unwrap_or(usize::MAX),
            limit: limits.max_frame_bytes,
        });
    }
    let checksum = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
    Ok(Header {
        kind,
        payload_len,
        checksum,
    })
}

pub(super) fn verify_and_decode(
    kind: u8,
    payload: &[u8],
    stored_checksum: u32,
    limits: &Limits,
) -> Result<Message, WireError> {
    let payload_len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    let expected = frame_checksum(kind, payload_len, payload);
    if expected != stored_checksum {
        return Err(WireError::BadChecksum {
            expected,
            found: stored_checksum,
        });
    }
    decode_payload(kind, payload, limits)
}
