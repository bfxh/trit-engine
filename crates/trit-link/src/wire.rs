//! Versioned, bounded binary wire format for the link protocol.
//!
//! Every frame is a fixed 14-byte header followed by a payload:
//!
//! | offset | size | field |
//! |--------|------|-------|
//! | 0      | 4    | magic, ASCII `TRLK` |
//! | 4      | 1    | protocol version (`1`) |
//! | 5      | 1    | message type (`1..=9`) |
//! | 6      | 4    | payload length, little-endian `u32` |
//! | 10     | 4    | checksum, little-endian `u32` |
//! | 14     | n    | payload |
//!
//! All integers inside payloads are little-endian as well. Strings are a
//! little-endian `u32` byte length followed by UTF-8 bytes; `Snapshot` player
//! records are fixed 73-byte fields, so the encoded size of a snapshot is
//! exactly [`snapshot_frame_len`]`(players)`.
//!
//! The checksum is **FNV-1a 32-bit** over the six header bytes *version, type,
//! payload length* followed by the payload bytes. It detects accidental
//! corruption only: it is **not a MAC**, provides no authentication and must
//! not be used to trust an untrusted peer.
//!
//! Decoding is strict: bad magic, unknown version, unknown type, a declared
//! length over [`Limits::max_frame_bytes`], truncation, trailing frame or
//! payload bytes, a bad checksum, invalid UTF-8, unknown enum values and
//! oversized strings or player lists are all rejected with a [`WireError`], and
//! no buffer is ever sized from an unchecked length.

use std::fmt;
use std::io::{self, Read, Write};

use crate::ids::{ClientId, SessionToken};

/// Frame magic, ASCII `TRLK`.
pub const MAGIC: [u8; 4] = *b"TRLK";
/// Protocol version carried in byte 4 of every header.
pub const PROTOCOL_VERSION: u8 = 1;
/// Fixed header size in bytes.
pub const HEADER_LEN: usize = 14;

/// Message type of [`Message::Hello`].
pub const TYPE_HELLO: u8 = 1;
/// Message type of [`Message::Join`].
pub const TYPE_JOIN: u8 = 2;
/// Message type of [`Message::Welcome`].
pub const TYPE_WELCOME: u8 = 3;
/// Message type of [`Message::Input`].
pub const TYPE_INPUT: u8 = 4;
/// Message type of [`Message::Snapshot`].
pub const TYPE_SNAPSHOT: u8 = 5;
/// Message type of [`Message::Ack`].
pub const TYPE_ACK: u8 = 6;
/// Message type of [`Message::CommandAck`].
pub const TYPE_COMMAND_ACK: u8 = 7;
/// Message type of [`Message::Reject`].
pub const TYPE_REJECT: u8 = 8;
/// Message type of [`Message::Leave`].
pub const TYPE_LEAVE: u8 = 9;

/// Encoded size of one [`PlayerSnapshot`] record inside a snapshot payload.
pub const PLAYER_SNAPSHOT_BYTES: usize = 73;
/// Encoded size of an [`Input`] frame: header plus 49 payload bytes.
pub const INPUT_FRAME_LEN: usize = HEADER_LEN + 49;
/// Encoded size of a snapshot frame carrying zero players.
pub const MIN_SNAPSHOT_FRAME_LEN: usize = HEADER_LEN + 36;

/// Encoded size in bytes of a `Snapshot` frame with `players` player records.
///
/// Saturates instead of overflowing for absurd player counts.
pub const fn snapshot_frame_len(players: usize) -> usize {
    MIN_SNAPSHOT_FRAME_LEN.saturating_add(players.saturating_mul(PLAYER_SNAPSHOT_BYTES))
}

/// Default cap on a whole frame (header plus payload), in bytes.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 16 * 1024;
/// Name bound enforced by the authority for `Hello` and `Join`.
pub const MAX_NAME_BYTES: usize = 32;
/// Bound for the free-form `Reject::detail` text.
pub const MAX_DETAIL_BYTES: usize = 64;
/// Default bound on player records in one `Snapshot`.
pub const DEFAULT_MAX_PLAYERS: usize = 64;

/// Decode limits applied to untrusted input.
///
/// The server uses [`crate::ServerConfig::inbound_limits`] while reading client
/// frames and clients use [`crate::ServerConfig::outbound_limits`] while reading
/// server frames; [`Limits::default`] matches the default server configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum total frame size (header plus payload) in bytes.
    ///
    /// Checked against the declared length in the header *before* any payload
    /// buffer is allocated.
    pub max_frame_bytes: usize,
    /// Maximum UTF-8 byte length of `Hello::name` and `Join::name`.
    pub max_name_bytes: usize,
    /// Maximum UTF-8 byte length of `Reject::detail`.
    pub max_detail_bytes: usize,
    /// Maximum number of player records accepted in a `Snapshot`.
    pub max_players: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            max_name_bytes: MAX_NAME_BYTES,
            max_detail_bytes: MAX_DETAIL_BYTES,
            max_players: DEFAULT_MAX_PLAYERS,
        }
    }
}

/// A client's optional non-movement action attached to an [`Input`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    /// No action; the input is purely a movement intent.
    #[default]
    None,
    /// Request a voluntary disconnect.
    ///
    /// The authority validates client, session and sequence, then removes the
    /// session and despawns the body exactly like `Leave`; the input's velocity
    /// is not queued. The action never moves, teleports or otherwise edits a
    /// body.
    Disconnect,
}

impl Action {
    /// Wire value of this action.
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Disconnect => 1,
        }
    }

    /// Parse a wire action byte; `None` for an unknown value.
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::None),
            1 => Some(Self::Disconnect),
            _ => None,
        }
    }
}

/// Machine-readable reason carried by a [`Reject`] message.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectCode {
    /// The server already holds `max_clients` connected players.
    ServerFull = 1,
    /// The requested client id was already issued (active or retired).
    DuplicateClientId = 2,
    /// The requested client id has never been issued; only the server assigns ids.
    ClientIdNotServerAssigned = 3,
    /// A `Hello` or `Join` name exceeds the configured bound.
    NameTooLong = 4,
    /// The client id is not currently connected (never joined or already left).
    UnknownClient = 5,
    /// The session token does not match the active session for that client.
    BadSession = 6,
    /// The input sequence is zero, a duplicate or older than the last accepted one.
    StaleSequence = 7,
    /// The input sequence is further ahead than the configured window allows.
    SequenceTooFarAhead = 8,
    /// The client's bounded pending queue is full; retry with the same sequence.
    QueueFull = 9,
    /// An `Ack` tick is lower than the highest tick already acknowledged.
    AckRegressed = 10,
    /// An `Ack` tick exceeds the newest snapshot the server has built for the client.
    AckFuture = 11,
    /// The message type is not valid in the direction it was received.
    UnexpectedMessage = 12,
    /// The authority cannot serve the request right now (id/sequence exhaustion or
    /// an internal world/body mismatch).
    Unavailable = 13,
}

impl RejectCode {
    /// Wire value of this code.
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Parse a wire code byte; `None` for an unknown value.
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::ServerFull),
            2 => Some(Self::DuplicateClientId),
            3 => Some(Self::ClientIdNotServerAssigned),
            4 => Some(Self::NameTooLong),
            5 => Some(Self::UnknownClient),
            6 => Some(Self::BadSession),
            7 => Some(Self::StaleSequence),
            8 => Some(Self::SequenceTooFarAhead),
            9 => Some(Self::QueueFull),
            10 => Some(Self::AckRegressed),
            11 => Some(Self::AckFuture),
            12 => Some(Self::UnexpectedMessage),
            13 => Some(Self::Unavailable),
            _ => None,
        }
    }

    /// A short, static, human-readable description (at most [`MAX_DETAIL_BYTES`]).
    pub const fn message(self) -> &'static str {
        match self {
            Self::ServerFull => "server full",
            Self::DuplicateClientId => "client id already issued",
            Self::ClientIdNotServerAssigned => "client id is server assigned",
            Self::NameTooLong => "name too long",
            Self::UnknownClient => "unknown client",
            Self::BadSession => "bad session token",
            Self::StaleSequence => "stale or duplicate sequence",
            Self::SequenceTooFarAhead => "sequence outside window",
            Self::QueueFull => "pending queue full",
            Self::AckRegressed => "ack tick regressed",
            Self::AckFuture => "ack tick is in the future",
            Self::UnexpectedMessage => "unexpected message",
            Self::Unavailable => "authority unavailable",
        }
    }
}

impl fmt::Display for RejectCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

/// A framed protocol message.
///
/// Client-to-server: `Hello`, `Join`, `Input`, `Ack`, `Leave`. Server-to-client:
/// `Welcome`, `Snapshot`, `CommandAck`, `Reject`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// Optional, state-free greeting sent before joining.
    Hello(Hello),
    /// Request to join. `client` must be [`ClientId::NONE`]; the server assigns one.
    Join(Join),
    /// Server response to an accepted `Join`: identity, body, session and tick.
    Welcome(Welcome),
    /// A movement intent (plus optional action) from a joined client.
    Input(Input),
    /// A full snapshot of every connected player, read from the authority's world.
    Snapshot(Snapshot),
    /// Client acknowledgement of the newest snapshot tick it applied.
    Ack(Ack),
    /// Server record of the input sequence applied for one client in one tick.
    CommandAck(CommandAck),
    /// A request was refused; carries a [`RejectCode`] and no state change.
    Reject(Reject),
    /// Voluntary disconnect; removes the session and despawns the body.
    Leave(Leave),
}

impl Message {
    /// Wire type byte of this message.
    pub fn type_id(&self) -> u8 {
        match self {
            Self::Hello(_) => TYPE_HELLO,
            Self::Join(_) => TYPE_JOIN,
            Self::Welcome(_) => TYPE_WELCOME,
            Self::Input(_) => TYPE_INPUT,
            Self::Snapshot(_) => TYPE_SNAPSHOT,
            Self::Ack(_) => TYPE_ACK,
            Self::CommandAck(_) => TYPE_COMMAND_ACK,
            Self::Reject(_) => TYPE_REJECT,
            Self::Leave(_) => TYPE_LEAVE,
        }
    }
}

/// Optional greeting sent before `Join`; carries no authority state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    /// Display name; bounded by [`Limits::max_name_bytes`] and [`MAX_NAME_BYTES`].
    pub name: String,
}

/// Request to create a session and spawn a player body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Join {
    /// Claimed client id. Must be [`ClientId::NONE`]: the server owns the id space.
    /// Any non-zero value is rejected (`DuplicateClientId` if already issued,
    /// `ClientIdNotServerAssigned` otherwise).
    pub client: ClientId,
    /// Optional display name, validated against [`MAX_NAME_BYTES`].
    pub name: String,
}

/// Server response to an accepted `Join`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
    /// Server-assigned client id for this session.
    pub client: ClientId,
    /// World body id spawned for the player.
    pub body: u64,
    /// Server-assigned session token (deterministic, not a security credential).
    pub session: SessionToken,
    /// Authority tick at the moment the session was created.
    pub tick: u64,
}

/// Client movement intent. Carries no position, body id or authoritative tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    /// Client id the session belongs to.
    pub client: ClientId,
    /// Session token that must match the active session for `client`.
    pub session: SessionToken,
    /// Strictly increasing input sequence; the first accepted value is `1`.
    pub seq: u64,
    /// Requested velocity, millimetres per second. Clamped per axis by the server.
    pub velocity_mm_s: [i64; 3],
    /// Optional non-movement action.
    pub action: Action,
}

/// Authoritative state of one connected player's body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerSnapshot {
    /// Client id of the player.
    pub client: ClientId,
    /// World body id of the player.
    pub body: u64,
    /// Body centre after the latest tick, millimetres.
    pub center_mm: [i64; 3],
    /// Body velocity after the latest tick, millimetres per second.
    pub velocity_mm_s: [i64; 3],
    /// Highest input sequence the server has applied for this player (`0` if none).
    pub last_seq: u64,
    /// Whether the player is connected. Full snapshots from this authority list
    /// connected players only, so this is `true` for every record it emits.
    pub connected: bool,
}

/// A complete snapshot of the authoritative world for one recipient session.
///
/// Snapshots are full, never deltas: `players` is the whole connected roster in
/// ascending client id order. [`Snapshot::snapshot_seq`] is a globally
/// increasing server counter; [`Snapshot::tick`] is the authority tick whose
/// end state the bodies reflect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Recipient client id.
    pub client: ClientId,
    /// Recipient session token.
    pub session: SessionToken,
    /// Authority tick at which the snapshot was built.
    pub tick: u64,
    /// Strictly increasing snapshot sequence number (starts at `1`).
    pub snapshot_seq: u64,
    /// Every connected player, in ascending client id order.
    pub players: Vec<PlayerSnapshot>,
}

/// Client acknowledgement of the newest snapshot tick it applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ack {
    /// Client id the session belongs to.
    pub client: ClientId,
    /// Session token that must match the active session for `client`.
    pub session: SessionToken,
    /// Snapshot tick being acknowledged. Must not regress and must not exceed the
    /// newest tick for which a snapshot was built for this client.
    pub tick: u64,
}

/// Server acknowledgement of the input applied for one client in one tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandAck {
    /// Client whose input was applied.
    pub client: ClientId,
    /// Session token of that client.
    pub session: SessionToken,
    /// Tick at which the input took effect.
    pub tick: u64,
    /// Input sequence that was applied at `tick`.
    pub processed_seq: u64,
    /// Velocity actually written to the body (after clamping).
    pub velocity_mm_s: [i64; 3],
    /// Whether the submitted velocity was clamped to the configured speed cap.
    pub clamped: bool,
}

/// Refusal of a request. No state is changed by the refused request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reject {
    /// Machine-readable reason.
    pub code: RejectCode,
    /// Client id the refusal refers to, when known.
    pub client: ClientId,
    /// Session token the refusal refers to, when known.
    pub session: SessionToken,
    /// Short static description of `code`, bounded by [`Limits::max_detail_bytes`].
    pub detail: String,
}

/// Voluntary disconnect request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leave {
    /// Client id the session belongs to.
    pub client: ClientId,
    /// Session token that must match the active session for `client`.
    pub session: SessionToken,
}

/// Error produced while encoding, decoding or framing a message.
#[derive(Debug)]
pub enum WireError {
    /// Input ended before a full header or payload was available.
    Truncated,
    /// The first four bytes were not [`MAGIC`].
    BadMagic {
        /// The bytes that were found instead.
        found: [u8; 4],
    },
    /// The header version is not [`PROTOCOL_VERSION`].
    UnsupportedVersion {
        /// The version byte that was found.
        found: u8,
    },
    /// The header type byte is not a known message type.
    UnknownType(u8),
    /// The frame (or its declared size) exceeds [`Limits::max_frame_bytes`].
    FrameTooLarge {
        /// Total frame size in bytes (saturated if it cannot be represented).
        len: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// Bytes remain after the declared frame length.
    TrailingBytes {
        /// Number of unexpected bytes.
        extra: usize,
    },
    /// The stored checksum does not match the FNV-1a checksum of the frame.
    BadChecksum {
        /// Checksum computed from the header fields and payload.
        expected: u32,
        /// Checksum stored in the header.
        found: u32,
    },
    /// A string field was not valid UTF-8.
    InvalidUtf8 {
        /// Name of the offending field.
        field: &'static str,
    },
    /// An enum or boolean field carried an unknown value.
    InvalidEnum {
        /// Name of the offending field.
        field: &'static str,
        /// The raw value that was found.
        value: u64,
    },
    /// A string field is longer than its configured bound.
    StringTooLong {
        /// Name of the offending field.
        field: &'static str,
        /// Declared byte length.
        len: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// A snapshot declared more player records than [`Limits::max_players`].
    TooManyPlayers {
        /// Declared player count.
        count: usize,
        /// Configured limit.
        limit: usize,
    },
    /// Bytes remain inside the payload after every field was decoded.
    TrailingPayload {
        /// Number of unexpected payload bytes.
        extra: usize,
    },
    /// The underlying reader or writer failed.
    Io(io::Error),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated frame"),
            Self::BadMagic { found } => write!(f, "bad magic {found:02x?}"),
            Self::UnsupportedVersion { found } => {
                write!(f, "unsupported protocol version {found}")
            }
            Self::UnknownType(kind) => write!(f, "unknown message type {kind}"),
            Self::FrameTooLarge { len, limit } => {
                write!(f, "frame of {len} bytes exceeds limit {limit}")
            }
            Self::TrailingBytes { extra } => write!(f, "{extra} trailing frame bytes"),
            Self::BadChecksum { expected, found } => {
                write!(
                    f,
                    "checksum mismatch: expected {expected:#010x}, found {found:#010x}"
                )
            }
            Self::InvalidUtf8 { field } => write!(f, "field {field} is not valid UTF-8"),
            Self::InvalidEnum { field, value } => {
                write!(f, "field {field} has unknown value {value}")
            }
            Self::StringTooLong { field, len, limit } => {
                write!(f, "field {field} is {len} bytes, limit is {limit}")
            }
            Self::TooManyPlayers { count, limit } => {
                write!(f, "snapshot has {count} players, limit is {limit}")
            }
            Self::TrailingPayload { extra } => write!(f, "{extra} trailing payload bytes"),
            Self::Io(error) => write!(f, "io error: {error}"),
        }
    }
}

impl std::error::Error for WireError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

fn fnv1a32(bytes: &[u8]) -> u32 {
    let mut hash = FNV_OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// FNV-1a over the header bytes `(version, type, payload_len)` and the payload.
fn frame_checksum(kind: u8, payload_len: u32, payload: &[u8]) -> u32 {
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

struct Header {
    kind: u8,
    payload_len: usize,
    checksum: u32,
}

fn is_known_type(kind: u8) -> bool {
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

fn parse_header(bytes: &[u8], limits: &Limits) -> Result<Header, WireError> {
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

fn verify_and_decode(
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

fn encode_payload(message: &Message, out: &mut Vec<u8>) {
    match message {
        Message::Hello(hello) => put_str(out, &hello.name),
        Message::Join(join) => {
            put_u64(out, join.client.get());
            put_str(out, &join.name);
        }
        Message::Welcome(welcome) => {
            put_u64(out, welcome.client.get());
            put_u64(out, welcome.body);
            put_u64(out, welcome.session.get());
            put_u64(out, welcome.tick);
        }
        Message::Input(input) => {
            put_u64(out, input.client.get());
            put_u64(out, input.session.get());
            put_u64(out, input.seq);
            put_vec3(out, input.velocity_mm_s);
            out.push(input.action.to_u8());
        }
        Message::Snapshot(snapshot) => {
            put_u64(out, snapshot.client.get());
            put_u64(out, snapshot.session.get());
            put_u64(out, snapshot.tick);
            put_u64(out, snapshot.snapshot_seq);
            let count = u32::try_from(snapshot.players.len()).unwrap_or(u32::MAX);
            put_u32(out, count);
            for player in &snapshot.players {
                put_u64(out, player.client.get());
                put_u64(out, player.body);
                put_vec3(out, player.center_mm);
                put_vec3(out, player.velocity_mm_s);
                put_u64(out, player.last_seq);
                out.push(u8::from(player.connected));
            }
        }
        Message::Ack(ack) => {
            put_u64(out, ack.client.get());
            put_u64(out, ack.session.get());
            put_u64(out, ack.tick);
        }
        Message::CommandAck(ack) => {
            put_u64(out, ack.client.get());
            put_u64(out, ack.session.get());
            put_u64(out, ack.tick);
            put_u64(out, ack.processed_seq);
            put_vec3(out, ack.velocity_mm_s);
            out.push(u8::from(ack.clamped));
        }
        Message::Reject(reject) => {
            out.push(reject.code.to_u8());
            put_u64(out, reject.client.get());
            put_u64(out, reject.session.get());
            put_str(out, &reject.detail);
        }
        Message::Leave(leave) => {
            put_u64(out, leave.client.get());
            put_u64(out, leave.session.get());
        }
    }
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_vec3(out: &mut Vec<u8>, value: [i64; 3]) {
    for component in value {
        put_i64(out, component);
    }
}

fn put_str(out: &mut Vec<u8>, value: &str) {
    let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
    put_u32(out, len);
    out.extend_from_slice(value.as_bytes());
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos.checked_add(len).ok_or(WireError::Truncated)?;
        if end > self.bytes.len() {
            return Err(WireError::Truncated);
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], WireError> {
        let raw = self.take(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(raw);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    fn bool(&mut self, field: &'static str) -> Result<bool, WireError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(WireError::InvalidEnum {
                field,
                value: u64::from(other),
            }),
        }
    }

    fn u32(&mut self) -> Result<u32, WireError> {
        Ok(u32::from_le_bytes(self.array::<4>()?))
    }

    fn u64(&mut self) -> Result<u64, WireError> {
        Ok(u64::from_le_bytes(self.array::<8>()?))
    }

    fn i64(&mut self) -> Result<i64, WireError> {
        Ok(i64::from_le_bytes(self.array::<8>()?))
    }

    fn vec3(&mut self) -> Result<[i64; 3], WireError> {
        Ok([self.i64()?, self.i64()?, self.i64()?])
    }

    fn string(&mut self, field: &'static str, max: usize) -> Result<String, WireError> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(WireError::StringTooLong {
                field,
                len,
                limit: max,
            });
        }
        let raw = self.take(len)?;
        let text = std::str::from_utf8(raw).map_err(|_| WireError::InvalidUtf8 { field })?;
        Ok(text.to_owned())
    }

    fn finish(&self) -> Result<(), WireError> {
        let extra = self.remaining();
        if extra == 0 {
            Ok(())
        } else {
            Err(WireError::TrailingPayload { extra })
        }
    }
}

fn decode_payload(kind: u8, payload: &[u8], limits: &Limits) -> Result<Message, WireError> {
    let mut r = Reader::new(payload);
    let message = match kind {
        TYPE_HELLO => {
            let name = r.string("hello.name", limits.max_name_bytes)?;
            Message::Hello(Hello { name })
        }
        TYPE_JOIN => {
            let client = ClientId::new(r.u64()?);
            let name = r.string("join.name", limits.max_name_bytes)?;
            Message::Join(Join { client, name })
        }
        TYPE_WELCOME => {
            let client = ClientId::new(r.u64()?);
            let body = r.u64()?;
            let session = SessionToken::new(r.u64()?);
            let tick = r.u64()?;
            Message::Welcome(Welcome {
                client,
                body,
                session,
                tick,
            })
        }
        TYPE_INPUT => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let seq = r.u64()?;
            let velocity_mm_s = r.vec3()?;
            let raw_action = r.u8()?;
            let action = Action::from_u8(raw_action).ok_or(WireError::InvalidEnum {
                field: "action",
                value: u64::from(raw_action),
            })?;
            Message::Input(Input {
                client,
                session,
                seq,
                velocity_mm_s,
                action,
            })
        }
        TYPE_SNAPSHOT => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let tick = r.u64()?;
            let snapshot_seq = r.u64()?;
            let count = r.u32()? as usize;
            if count > limits.max_players {
                return Err(WireError::TooManyPlayers {
                    count,
                    limit: limits.max_players,
                });
            }
            let needed = count
                .checked_mul(PLAYER_SNAPSHOT_BYTES)
                .ok_or(WireError::Truncated)?;
            if needed > r.remaining() {
                return Err(WireError::Truncated);
            }
            let mut players = Vec::with_capacity(count);
            for _ in 0..count {
                let client = ClientId::new(r.u64()?);
                let body = r.u64()?;
                let center_mm = r.vec3()?;
                let velocity_mm_s = r.vec3()?;
                let last_seq = r.u64()?;
                let connected = r.bool("snapshot.connected")?;
                players.push(PlayerSnapshot {
                    client,
                    body,
                    center_mm,
                    velocity_mm_s,
                    last_seq,
                    connected,
                });
            }
            Message::Snapshot(Snapshot {
                client,
                session,
                tick,
                snapshot_seq,
                players,
            })
        }
        TYPE_ACK => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let tick = r.u64()?;
            Message::Ack(Ack {
                client,
                session,
                tick,
            })
        }
        TYPE_COMMAND_ACK => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let tick = r.u64()?;
            let processed_seq = r.u64()?;
            let velocity_mm_s = r.vec3()?;
            let clamped = r.bool("command_ack.clamped")?;
            Message::CommandAck(CommandAck {
                client,
                session,
                tick,
                processed_seq,
                velocity_mm_s,
                clamped,
            })
        }
        TYPE_REJECT => {
            let raw_code = r.u8()?;
            let code = RejectCode::from_u8(raw_code).ok_or(WireError::InvalidEnum {
                field: "reject.code",
                value: u64::from(raw_code),
            })?;
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let detail = r.string("reject.detail", limits.max_detail_bytes)?;
            Message::Reject(Reject {
                code,
                client,
                session,
                detail,
            })
        }
        TYPE_LEAVE => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            Message::Leave(Leave { client, session })
        }
        other => return Err(WireError::UnknownType(other)),
    };
    r.finish()?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_known_vectors() {
        assert_eq!(fnv1a32(b""), 0x811c_9dc5);
        assert_eq!(fnv1a32(b"a"), 0xe40c_292c);
        assert_eq!(fnv1a32(b"foobar"), 0xbf9c_f968);
    }

    #[test]
    fn snapshot_size_matches_the_encoder() {
        let snapshot = Snapshot {
            client: ClientId::new(1),
            session: SessionToken::new(1),
            tick: 7,
            snapshot_seq: 3,
            players: vec![
                PlayerSnapshot {
                    client: ClientId::new(1),
                    body: 1,
                    center_mm: [1, 2, 3],
                    velocity_mm_s: [4, 5, 6],
                    last_seq: 9,
                    connected: true,
                };
                5
            ],
        };
        assert_eq!(
            encode(&Message::Snapshot(snapshot)).len(),
            snapshot_frame_len(5)
        );
        assert_eq!(snapshot_frame_len(0), MIN_SNAPSHOT_FRAME_LEN);
    }
}
