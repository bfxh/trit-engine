//! Wire format for the reliable-UDP transport.
//!
//! Every datagram carries exactly one packet: a fixed 62-byte big-endian
//! header followed by `payload_len` payload bytes. The encoded length is
//! exactly `PACKET_HEADER_LEN + payload_len`; decoders reject truncated
//! headers, truncated payloads and trailing bytes.
//!
//! Layout (offsets in bytes):
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 8    | magic `TRITRUD1` |
//! | 8      | 1    | version ([`PACKET_VERSION`]) |
//! | 9      | 1    | flags: `0x01` data, `0x02` ack |
//! | 10     | 8    | `connection_id` |
//! | 18     | 8    | `seq` |
//! | 26     | 8    | `ack` |
//! | 34     | 8    | `ack_bits` |
//! | 42     | 8    | `message_id` |
//! | 50     | 4    | `frag_index` |
//! | 54     | 4    | `frag_count` |
//! | 58     | 4    | `payload_len` |
//! | 62     | N    | payload |
//!
//! # Packet kinds
//!
//! * **Data** (`flags = 0x01`): carries one fragment of one message. `seq`
//!   must be non-zero, `message_id` must be non-zero, `frag_count` must be
//!   non-zero and `frag_index` must be smaller than `frag_count`.
//! * **Ack** (`flags = 0x02`): pure control packet. `seq`, `message_id`,
//!   `frag_index` and `frag_count` must be zero and the payload must be
//!   empty. An ack packet may acknowledge nothing representable (`ack = 0`,
//!   `ack_bits = 0`); receivers treat it as a duplicate acknowledgement.
//!
//! Both kinds may carry `ack` and `ack_bits`. This implementation's sender
//! leaves both zero on data packets and emits standalone ack packets.
//!
//! # Acknowledgement bitmap
//!
//! `ack` is the highest data-packet sequence number received contiguously
//! from sequence `1` (zero when nothing contiguous has arrived). Bit `j`
//! (zero-based from the least significant bit) of `ack_bits` is set when
//! data packet `ack + 1 + j` has been received. With `ack = 0`, bit `0`
//! therefore refers to sequence `1`.

use crate::reliable::ReliableError;

/// Magic bytes at the start of every reliable-UDP packet.
pub const MAGIC: [u8; 8] = *b"TRITRUD1";

/// Version byte written at offset 8 of every packet.
pub const PACKET_VERSION: u8 = 1;

/// Size in bytes of the fixed packet header (62 bytes).
pub const PACKET_HEADER_LEN: usize = 62;

/// Flag byte value of a data packet.
pub const FLAG_DATA: u8 = 0x01;

/// Flag byte value of an acknowledgement-only packet.
pub const FLAG_ACK: u8 = 0x02;

/// Kind of a reliable-UDP packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketKind {
    /// Carries one fragment of one message.
    Data,
    /// Pure acknowledgement control packet.
    Ack,
}

/// A decoded or to-be-encoded reliable-UDP packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReliablePacket {
    /// Identifier of the connection this packet belongs to.
    pub connection_id: u64,
    /// Whether this is a data or an ack packet.
    pub kind: PacketKind,
    /// Data packet sequence number (zero for ack packets).
    pub seq: u64,
    /// Highest contiguously received peer data sequence number (zero: none).
    pub ack: u64,
    /// Bitmap of out-of-order peer sequences above `ack`: bit `j` covers
    /// sequence `ack + 1 + j`.
    pub ack_bits: u64,
    /// Message identifier the fragment belongs to (zero for ack packets).
    pub message_id: u64,
    /// Zero-based fragment index inside the message (zero for ack packets).
    pub frag_index: u32,
    /// Total number of fragments of the message (zero for ack packets).
    pub frag_count: u32,
    /// Fragment bytes (empty for ack packets).
    pub payload: Vec<u8>,
}

/// Encodes a packet into its canonical big-endian wire representation.
///
/// Field combinations that violate the packet-kind rules documented at the
/// module level are rejected with [`ReliableError::InvalidPacket`].
pub fn encode_packet(packet: &ReliablePacket) -> Result<Vec<u8>, ReliableError> {
    validate_packet_fields(packet)?;
    let payload_len = u32::try_from(packet.payload.len()).map_err(|_| {
        ReliableError::InvalidPacket(format!(
            "payload of {} bytes does not fit into the u32 length field",
            packet.payload.len()
        ))
    })?;
    let mut out = Vec::with_capacity(PACKET_HEADER_LEN + packet.payload.len());
    out.extend_from_slice(&MAGIC);
    out.push(PACKET_VERSION);
    out.push(match packet.kind {
        PacketKind::Data => FLAG_DATA,
        PacketKind::Ack => FLAG_ACK,
    });
    out.extend_from_slice(&packet.connection_id.to_be_bytes());
    out.extend_from_slice(&packet.seq.to_be_bytes());
    out.extend_from_slice(&packet.ack.to_be_bytes());
    out.extend_from_slice(&packet.ack_bits.to_be_bytes());
    out.extend_from_slice(&packet.message_id.to_be_bytes());
    out.extend_from_slice(&packet.frag_index.to_be_bytes());
    out.extend_from_slice(&packet.frag_count.to_be_bytes());
    out.extend_from_slice(&payload_len.to_be_bytes());
    out.extend_from_slice(&packet.payload);
    Ok(out)
}

/// Decodes one packet from a complete datagram.
///
/// The decoder strictly validates magic, version, flags, exact length
/// (neither truncated nor trailing bytes) and the per-kind field rules. Any
/// violation yields [`ReliableError::InvalidPacket`] with a description.
pub fn decode_packet(bytes: &[u8]) -> Result<ReliablePacket, ReliableError> {
    if bytes.len() < PACKET_HEADER_LEN {
        return Err(ReliableError::InvalidPacket(format!(
            "truncated packet header: {} bytes (need {PACKET_HEADER_LEN})",
            bytes.len()
        )));
    }
    if bytes[0..8] != MAGIC {
        return Err(ReliableError::InvalidPacket(
            "invalid packet magic".to_string(),
        ));
    }
    let version = bytes[8];
    if version != PACKET_VERSION {
        return Err(ReliableError::InvalidPacket(format!(
            "unsupported packet version {version} (expected {PACKET_VERSION})"
        )));
    }
    let kind = match bytes[9] {
        FLAG_DATA => PacketKind::Data,
        FLAG_ACK => PacketKind::Ack,
        other => {
            return Err(ReliableError::InvalidPacket(format!(
                "invalid packet flags 0x{other:02x}"
            )))
        }
    };
    let connection_id = read_u64(bytes, 10);
    let seq = read_u64(bytes, 18);
    let ack = read_u64(bytes, 26);
    let ack_bits = read_u64(bytes, 34);
    let message_id = read_u64(bytes, 42);
    let frag_index = read_u32(bytes, 50);
    let frag_count = read_u32(bytes, 54);
    let payload_len = read_u32(bytes, 58) as usize;
    let expected = PACKET_HEADER_LEN
        .checked_add(payload_len)
        .ok_or_else(|| ReliableError::InvalidPacket("payload length overflow".to_string()))?;
    if bytes.len() < expected {
        return Err(ReliableError::InvalidPacket(format!(
            "truncated packet payload: {} bytes (need {expected})",
            bytes.len()
        )));
    }
    if bytes.len() > expected {
        return Err(ReliableError::InvalidPacket(format!(
            "{} trailing bytes after packet payload",
            bytes.len() - expected
        )));
    }
    let packet = ReliablePacket {
        connection_id,
        kind,
        seq,
        ack,
        ack_bits,
        message_id,
        frag_index,
        frag_count,
        payload: bytes[PACKET_HEADER_LEN..].to_vec(),
    };
    validate_packet_fields(&packet)?;
    Ok(packet)
}

/// Checks the structural field rules for a packet's kind.
fn validate_packet_fields(packet: &ReliablePacket) -> Result<(), ReliableError> {
    match packet.kind {
        PacketKind::Data => {
            if packet.seq == 0 {
                return Err(ReliableError::InvalidPacket(
                    "data packet seq must be non-zero".to_string(),
                ));
            }
            if packet.message_id == 0 {
                return Err(ReliableError::InvalidPacket(
                    "data packet message_id must be non-zero".to_string(),
                ));
            }
            if packet.frag_count == 0 {
                return Err(ReliableError::InvalidPacket(
                    "data packet frag_count must be non-zero".to_string(),
                ));
            }
            if packet.frag_index >= packet.frag_count {
                return Err(ReliableError::InvalidPacket(format!(
                    "data packet frag_index {} is not below frag_count {}",
                    packet.frag_index, packet.frag_count
                )));
            }
        }
        PacketKind::Ack => {
            if packet.seq != 0 {
                return Err(ReliableError::InvalidPacket(format!(
                    "ack packet seq must be zero, got {}",
                    packet.seq
                )));
            }
            if packet.message_id != 0 || packet.frag_index != 0 || packet.frag_count != 0 {
                return Err(ReliableError::InvalidPacket(
                    "ack packet message_id, frag_index and frag_count must be zero".to_string(),
                ));
            }
            if !packet.payload.is_empty() {
                return Err(ReliableError::InvalidPacket(format!(
                    "ack packet must not carry payload (got {} bytes)",
                    packet.payload.len()
                )));
            }
        }
    }
    Ok(())
}

/// Reads a big-endian `u64` at `offset`; the caller guarantees bounds.
fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_be_bytes(raw)
}

/// Reads a big-endian `u32` at `offset`; the caller guarantees bounds.
fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    let mut raw = [0u8; 4];
    raw.copy_from_slice(&bytes[offset..offset + 4]);
    u32::from_be_bytes(raw)
}
