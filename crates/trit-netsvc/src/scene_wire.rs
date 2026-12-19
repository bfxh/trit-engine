//! Scene service wire protocol: versioned, bounded binary frames for the
//! generic `SceneRuntime` network service.
//!
//! This protocol is **independent of the old `trit-link` wire format**: it has
//! its own magic (`TRSC`), version, message tags, payload layouts, checksum
//! and error type, and it never reuses the link `Message` semantics or the
//! link `TRLK` frames. The two protocols only share the blocking TLS transport
//! of `trit-secure` ([`crate::scene_protocol`] explains how scene frames are
//! carried over an established [`trit_secure::SecureConnection`] as opaque
//! byte payloads).
//!
//! # Frame format
//!
//! Every frame is a fixed 14-byte header followed by a payload:
//!
//! | offset | size | field |
//! |--------|------|-------|
//! | 0 | 4 | magic, ASCII `TRSC` |
//! | 4 | 1 | protocol version (`1`) |
//! | 5 | 1 | message kind (`1..=9`) |
//! | 6 | 4 | payload length, little-endian `u32` |
//! | 10 | 4 | checksum, little-endian `u32` |
//! | 14 | n | payload |
//!
//! All integers are little-endian. Strings are a little-endian `u32` byte
//! length followed by UTF-8 bytes. `ComponentValue` payloads use the tagged
//! encoding documented on [`encode_client_message`]. The checksum is FNV-1a
//! 32-bit over the header bytes `version`, `kind`, `payload length` and the
//! payload; like the link checksum it detects accidental corruption only and
//! is **not** a MAC (TLS provides confidentiality and integrity).
//!
//! Decoding is strict: bad magic, unsupported version, unknown kind, a
//! direction mismatch, a declared or actual size above
//! [`MAX_SCENE_FRAME_BYTES`], truncation, trailing frame or payload bytes, a
//! bad checksum, invalid UTF-8, oversized strings, invalid booleans, unknown
//! reject codes, non-finite floats and component values that violate the
//! `trit-scene` value rules are all rejected with a [`SceneWireError`] and no
//! input can cause a panic or an unbounded allocation.
//!
//! # Messages
//!
//! Client to server ([`ClientMessage`]):
//!
//! * `Join { name }` — display name only (1..=[`MAX_SCENE_NAME_BYTES`] bytes).
//!   Authorization and reconnect binding use the authenticated secure identity
//!   ([`trit_secure::SecureConnection::peer_identity`]).
//! * `Input { seq, payload }` — input sequence (starting at `1`, strictly
//!   increasing) and a validated [`ComponentValue`].
//! * `Ack { tick }` — snapshot tick the client applied.
//! * `RequestFull` — ask the server to send a full snapshot because a delta
//!   baseline is missing.
//! * `Leave` — voluntary disconnect; the session is removed immediately.
//!
//! Server to client ([`ServerMessage`]):
//!
//! * [`SceneWelcome`] — `client_id`, `session`, `resumed` and current `tick`.
//! * [`SceneSnapshot`] — `tick`, `acked_input_seq` and `encoded` bytes
//!   (`trit_netcode::MAGIC` `TRITNCD1` full or delta payload).
//! * [`SceneCommandAck`] — `seq`, `accepted` and optional `error`.
//! * [`SceneRejection`] — optional `seq`, [`SceneRejectCode`] and `message`.
//!
//! Every post-join client message carries the connection's session token on
//! the wire (`Join` does not; it is sent before a session exists). The token
//! is **not** a credential — it only catches stale or crossed sessions on an
//! authenticated connection; a mismatching token is refused with
//! [`SceneRejectCode::BadSession`] without reaching the authoritative layer.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use trit_netcode::MAX_SNAPSHOT_BYTES;
use trit_scene::{
    ComponentValue, MAX_COLLECTION_LEN, MAX_STRING_BYTES, MAX_VALUE_DEPTH, MAX_VALUE_NODES,
    MAX_VALUE_TEXT_BYTES,
};

/// Frame magic, ASCII `TRSC`.
pub const SCENE_MAGIC: [u8; 4] = *b"TRSC";
/// Protocol version carried in byte 4 of every header.
pub const SCENE_PROTOCOL_VERSION: u8 = 1;
/// Fixed header size in bytes.
pub const SCENE_HEADER_LEN: usize = 14;
/// Maximum encoded size of one scene frame (header plus payload): 4 MiB plus
/// 64 KiB of room for the snapshot envelope fields.
pub const MAX_SCENE_FRAME_BYTES: usize = MAX_SNAPSHOT_BYTES + 64 * 1024;
/// Maximum UTF-8 byte length of `Join::name`.
pub const MAX_SCENE_NAME_BYTES: usize = 32;
/// Maximum UTF-8 byte length of `Reject::message` and `CommandAck::error`.
pub const MAX_SCENE_TEXT_BYTES: usize = 256;

/// Message kind of `Join` (client to server).
pub const KIND_JOIN: u8 = 1;
/// Message kind of `Input` (client to server).
pub const KIND_INPUT: u8 = 2;
/// Message kind of `Ack` (client to server).
pub const KIND_ACK: u8 = 3;
/// Message kind of `RequestFull` (client to server).
pub const KIND_REQUEST_FULL: u8 = 4;
/// Message kind of `Leave` (client to server).
pub const KIND_LEAVE: u8 = 5;
/// Message kind of `Welcome` (server to client).
pub const KIND_WELCOME: u8 = 6;
/// Message kind of `Snapshot` (server to client).
pub const KIND_SNAPSHOT: u8 = 7;
/// Message kind of `CommandAck` (server to client).
pub const KIND_COMMAND_ACK: u8 = 8;
/// Message kind of `Reject` (server to client).
pub const KIND_REJECT: u8 = 9;
/// Message kind of `JoinResume` (client to server).
pub const KIND_JOIN_RESUME: u8 = 10;
/// Message kind of `UdpOffer` (client to server).
pub const KIND_UDP_OFFER: u8 = 11;
/// Message kind of the client `UdpDisable` notice (client to server).
pub const KIND_UDP_DISABLE: u8 = 12;
/// Message kind of `UdpAccept` (server to client).
pub const KIND_UDP_ACCEPT: u8 = 13;
/// Message kind of the server `UdpDisable` notice (server to client).
pub const KIND_SERVER_UDP_DISABLE: u8 = 14;

const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// A server-assigned scene client identifier (non-zero).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SceneClientId(u64);

impl SceneClientId {
    /// Reserved "no client" value; never allocated by the scene server.
    pub const NONE: Self = Self(0);

    /// Wraps a raw value, rejecting zero.
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 {
            None
        } else {
            Some(Self(raw))
        }
    }

    /// The raw value as it appears on the wire.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Whether this is [`SceneClientId::NONE`].
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    /// Whether this is a valid non-zero identifier.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl fmt::Display for SceneClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "scene-client:{}", self.0)
    }
}

/// A server-assigned scene session token (non-zero, deterministic).
///
/// Like the link session token this is **not** a security credential; it is a
/// predictable counter sent on the wire so a connection can prove which
/// session its post-join frames belong to. Authentication of the peer is done
/// by `trit-secure` (PSK, password or mutual TLS).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SceneSessionToken(u64);

impl SceneSessionToken {
    /// Reserved "no session" value; never issued by the scene server.
    pub const NONE: Self = Self(0);

    /// Wraps a raw value, rejecting zero.
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 {
            None
        } else {
            Some(Self(raw))
        }
    }

    /// Wraps any raw value, including zero (used for wire decoding so a
    /// mismatching token can be refused with `BadSession` instead of closing
    /// the connection).
    pub(crate) const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// The raw value as it appears on the wire.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Whether this is [`SceneSessionToken::NONE`].
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    /// Whether this is a valid non-zero token.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl fmt::Display for SceneSessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "scene-session:{}", self.0)
    }
}

/// Machine-readable reason carried by a scene [`SceneRejection`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneRejectCode {
    /// The server already holds `max_clients` sessions.
    ServerFull = 1,
    /// A `Join` display name exceeds [`MAX_SCENE_NAME_BYTES`].
    NameTooLong = 2,
    /// The message is not valid in the current connection state (for example
    /// `Input` before `Join` or a second `Join`).
    UnexpectedMessage = 3,
    /// The session token does not match the connection's bound session, or
    /// the bound session no longer exists or is owned by another connection.
    BadSession = 4,
    /// The input sequence is zero, a duplicate or not greater than the last
    /// accepted sequence for this session.
    StaleSequence = 5,
    /// The input handler returned an error. The command was not accepted and
    /// the session's `last_input_seq` did not advance.
    HandlerFailed = 6,
    /// The input payload failed `ComponentValue::validate`.
    InvalidPayload = 7,
    /// The server cannot serve the request right now (id space exhausted or
    /// replication snapshot build failure).
    Unavailable = 8,
    /// An input validator refused the input (anti-cheat / policy hook). The
    /// input did not reach the handler, `last_input_seq` did not advance and
    /// the runtime was not modified.
    PolicyRejected = 9,
}

impl SceneRejectCode {
    /// Wire value of this code.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Parses a wire code byte; `None` for an unknown value.
    #[must_use]
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::ServerFull),
            2 => Some(Self::NameTooLong),
            3 => Some(Self::UnexpectedMessage),
            4 => Some(Self::BadSession),
            5 => Some(Self::StaleSequence),
            6 => Some(Self::HandlerFailed),
            7 => Some(Self::InvalidPayload),
            8 => Some(Self::Unavailable),
            9 => Some(Self::PolicyRejected),
            _ => None,
        }
    }

    /// A short, static, human-readable description.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::ServerFull => "server full",
            Self::NameTooLong => "name too long",
            Self::UnexpectedMessage => "unexpected message",
            Self::BadSession => "bad session token",
            Self::StaleSequence => "stale or duplicate sequence",
            Self::HandlerFailed => "input handler failed",
            Self::InvalidPayload => "invalid input payload",
            Self::Unavailable => "service unavailable",
            Self::PolicyRejected => "input rejected by policy",
        }
    }
}

impl fmt::Display for SceneRejectCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

/// Client-to-server scene protocol message.
///
/// `Input`, `Ack`, `RequestFull` and `Leave` are sent with the session token
/// of the connection's joined session; [`encode_client_message`] embeds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientMessage {
    /// Request to create or resume a session; `name` is a display name only.
    Join {
        /// Display name, at most [`MAX_SCENE_NAME_BYTES`] bytes.
        name: String,
    },
    /// One input with a strictly increasing sequence and a validated payload.
    Input {
        /// Input sequence; the first accepted value is `1`.
        seq: u64,
        /// Validated component value forwarded to the input handler.
        payload: ComponentValue,
    },
    /// Acknowledgement of the newest snapshot tick the client applied.
    Ack {
        /// Snapshot tick being acknowledged.
        tick: u64,
    },
    /// Request a full snapshot because the client is missing a delta baseline.
    RequestFull,
    /// Voluntary disconnect; the session is removed immediately.
    Leave,
    /// Join request that also announces the client's last replicated tick so
    /// the server can resume the leased session incrementally with a delta
    /// against that tick when its snapshot history still retains it.
    JoinResume {
        /// Display name, at most [`MAX_SCENE_NAME_BYTES`] bytes.
        name: String,
        /// Tick of the snapshot the client still holds (`replicated.tick`).
        resume_tick: u64,
    },
    /// Announces the client's local UDP data-plane endpoint after `Join`.
    UdpOffer {
        /// Local UDP socket address datagrams will be sent from.
        addr: SocketAddr,
    },
    /// Tells the server to stop using UDP for this session and fall back to
    /// TLS (sent over TLS).
    UdpDisable,
}

/// Server response to an accepted `Join`, fresh or resumed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneWelcome {
    /// Server-assigned client id of the session.
    pub client_id: SceneClientId,
    /// Server-assigned session token of the session.
    pub session: SceneSessionToken,
    /// `true` when an existing session was resumed (same client id and
    /// session token), `false` for a fresh session.
    pub resumed: bool,
    /// Server tick at the moment the `Welcome` was issued.
    pub tick: u64,
}

/// Encoded replication snapshot or delta for one client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneSnapshot {
    /// Tick the snapshot describes.
    pub tick: u64,
    /// Highest input sequence the server accepted for this client when the
    /// snapshot was built.
    pub acked_input_seq: u64,
    /// Complete `TRITNCD1` full or delta bytes
    /// (`trit_netcode::EncodedSnapshot::bytes`).
    pub encoded: Vec<u8>,
}

/// Server acknowledgement of one input command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneCommandAck {
    /// Input sequence the acknowledgement refers to.
    pub seq: u64,
    /// Whether the handler accepted and applied the input.
    pub accepted: bool,
    /// Human-readable handler error when `accepted` is `false`, truncated to
    /// [`MAX_SCENE_TEXT_BYTES`].
    pub error: Option<String>,
}

/// Server refusal of a request; no state is changed by a refused request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneRejection {
    /// Input sequence the refusal refers to, when the request was an `Input`.
    pub seq: Option<u64>,
    /// Machine-readable reason.
    pub code: SceneRejectCode,
    /// Human-readable description, at most [`MAX_SCENE_TEXT_BYTES`] bytes.
    pub message: String,
}

impl fmt::Display for SceneRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.seq {
            Some(seq) => write!(f, "{} ({}) [seq {seq}]", self.message, self.code),
            None => write!(f, "{} ({})", self.message, self.code),
        }
    }
}

/// Server-to-client scene protocol message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerMessage {
    /// Session accepted: client id, session token, whether a previous session
    /// was resumed and the current server tick.
    Welcome(SceneWelcome),
    /// One replication snapshot or delta.
    Snapshot(SceneSnapshot),
    /// Result of one `Input`.
    CommandAck(SceneCommandAck),
    /// Refusal of a request.
    Reject(SceneRejection),
    /// Server accepts the client's UDP endpoint: `conn_id` identifies the
    /// shared reliable connection and `addr` is the server's UDP endpoint.
    UdpAccept {
        /// Non-zero connection identifier shared by both reliable endpoints.
        conn_id: u64,
        /// Server UDP endpoint address.
        addr: SocketAddr,
    },
    /// Server tells the client that UDP was disabled and TLS is in use again.
    UdpDisable,
}

/// Error produced while encoding or decoding a scene protocol frame.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SceneWireError {
    /// Input ended before a full header or payload was available.
    Truncated,
    /// The first four bytes were not [`SCENE_MAGIC`].
    BadMagic {
        /// The bytes that were found instead.
        found: [u8; 4],
    },
    /// The header version is not [`SCENE_PROTOCOL_VERSION`].
    UnsupportedVersion {
        /// The version byte that was found.
        found: u8,
    },
    /// The header kind byte is not a defined scene message kind.
    UnknownKind(u8),
    /// A well-formed frame of the other direction was decoded (for example a
    /// `Welcome` passed to a client-to-server decoder).
    WrongDirection {
        /// The kind byte that was found.
        kind: u8,
    },
    /// The frame (or its declared size) exceeds [`MAX_SCENE_FRAME_BYTES`].
    FrameTooLarge {
        /// Total frame size in bytes (saturated when unrepresentable).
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
    /// A string field is longer than its configured bound.
    StringTooLong {
        /// Name of the offending field.
        field: &'static str,
        /// Declared byte length.
        len: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// A byte field is longer than its configured bound.
    FieldTooLarge {
        /// Name of the offending field.
        field: &'static str,
        /// Declared byte length.
        len: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// A boolean field carried a value other than `0` or `1`.
    InvalidBool {
        /// Name of the offending field.
        field: &'static str,
        /// The raw byte that was found.
        value: u8,
    },
    /// The reject code byte is not a defined [`SceneRejectCode`].
    UnknownRejectCode(u8),
    /// A tagged component value carried an unknown type tag.
    UnknownValueTag(u8),
    /// A component value failed decoding or `ComponentValue::validate`.
    InvalidValue(String),
    /// Bytes remain inside the payload after every field was decoded.
    TrailingPayload {
        /// Number of unexpected payload bytes.
        extra: usize,
    },
    /// A fixed or semantic field carried an invalid value.
    InvalidField {
        /// Name of the offending field.
        field: &'static str,
        /// Human-readable detail.
        detail: String,
    },
}

impl fmt::Display for SceneWireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated scene frame"),
            Self::BadMagic { found } => write!(f, "bad scene frame magic {found:02x?}"),
            Self::UnsupportedVersion { found } => {
                write!(f, "unsupported scene protocol version {found}")
            }
            Self::UnknownKind(kind) => write!(f, "unknown scene message kind {kind}"),
            Self::WrongDirection { kind } => {
                write!(
                    f,
                    "scene message kind {kind} is not valid in this direction"
                )
            }
            Self::FrameTooLarge { len, limit } => {
                write!(f, "scene frame of {len} bytes exceeds limit {limit}")
            }
            Self::TrailingBytes { extra } => {
                write!(f, "{extra} trailing bytes after the scene frame")
            }
            Self::BadChecksum { expected, found } => write!(
                f,
                "scene frame checksum mismatch: expected {expected:#010x}, found {found:#010x}"
            ),
            Self::InvalidUtf8 { field } => {
                write!(f, "scene field {field} is not valid UTF-8")
            }
            Self::StringTooLong { field, len, limit } => {
                write!(f, "scene field {field} is {len} bytes, limit is {limit}")
            }
            Self::FieldTooLarge { field, len, limit } => {
                write!(f, "scene field {field} is {len} bytes, limit is {limit}")
            }
            Self::InvalidBool { field, value } => {
                write!(f, "scene field {field} has invalid boolean byte {value}")
            }
            Self::UnknownRejectCode(code) => write!(f, "unknown scene reject code {code}"),
            Self::UnknownValueTag(tag) => write!(f, "unknown component value tag {tag}"),
            Self::InvalidValue(detail) => write!(f, "invalid component value: {detail}"),
            Self::TrailingPayload { extra } => {
                write!(f, "{extra} trailing bytes inside the scene payload")
            }
            Self::InvalidField { field, detail } => {
                write!(f, "scene field {field} is invalid: {detail}")
            }
        }
    }
}

impl std::error::Error for SceneWireError {}

fn fnv1a32(bytes: &[u8], seed: u32) -> u32 {
    let mut hash = seed;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn frame_checksum(kind: u8, payload_len: u32, payload: &[u8]) -> u32 {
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

fn is_known_kind(kind: u8) -> bool {
    (KIND_JOIN..=KIND_SERVER_UDP_DISABLE).contains(&kind)
}

fn is_client_kind(kind: u8) -> bool {
    (KIND_JOIN..=KIND_LEAVE).contains(&kind)
        || (KIND_JOIN_RESUME..=KIND_UDP_DISABLE).contains(&kind)
}

fn is_server_kind(kind: u8) -> bool {
    (KIND_WELCOME..=KIND_REJECT).contains(&kind)
        || (KIND_UDP_ACCEPT..=KIND_SERVER_UDP_DISABLE).contains(&kind)
}

fn finish_frame(kind: u8, payload: &[u8]) -> Result<Vec<u8>, SceneWireError> {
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

fn parse_frame(bytes: &[u8]) -> Result<(u8, &[u8]), SceneWireError> {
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

struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    fn put_u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn put_bool(&mut self, value: bool) {
        self.bytes.push(u8::from(value));
    }

    fn put_u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_i64(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_bytes(&mut self, bytes: &[u8]) -> Result<(), SceneWireError> {
        let len = u32::try_from(bytes.len()).map_err(|_| SceneWireError::FieldTooLarge {
            field: "bytes",
            len: bytes.len(),
            limit: u32::MAX as usize,
        })?;
        self.put_u32(len);
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn put_str(
        &mut self,
        field: &'static str,
        value: &str,
        max: usize,
    ) -> Result<(), SceneWireError> {
        if value.len() > max {
            return Err(SceneWireError::StringTooLong {
                field,
                len: value.len(),
                limit: max,
            });
        }
        self.put_bytes(value.as_bytes())
    }

    fn put_u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_socket_addr(&mut self, addr: &SocketAddr) {
        match addr.ip() {
            IpAddr::V4(ip) => {
                self.put_u8(4);
                self.bytes.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                self.put_u8(6);
                self.bytes.extend_from_slice(&ip.octets());
            }
        }
        self.put_u16(addr.port());
    }

    fn put_opt_u64(&mut self, value: Option<u64>) {
        match value {
            None => self.put_u8(0),
            Some(value) => {
                self.put_u8(1);
                self.put_u64(value);
            }
        }
    }

    fn put_opt_str(
        &mut self,
        field: &'static str,
        value: Option<&str>,
        max: usize,
    ) -> Result<(), SceneWireError> {
        match value {
            None => {
                self.put_u8(0);
                Ok(())
            }
            Some(text) => {
                if text.len() > max {
                    return Err(SceneWireError::StringTooLong {
                        field,
                        len: text.len(),
                        limit: max,
                    });
                }
                self.put_u8(1);
                self.put_str(field, text, max)
            }
        }
    }

    fn write_value(&mut self, value: &ComponentValue) -> Result<(), SceneWireError> {
        match value {
            ComponentValue::Null => self.put_u8(0),
            ComponentValue::Bool(flag) => {
                self.put_u8(1);
                self.put_bool(*flag);
            }
            ComponentValue::Int(number) => {
                self.put_u8(2);
                self.put_i64(*number);
            }
            ComponentValue::Float(number) => {
                if !number.is_finite() {
                    return Err(SceneWireError::InvalidValue(
                        "float must be finite".to_owned(),
                    ));
                }
                self.put_u8(3);
                self.put_u64(number.to_bits());
            }
            ComponentValue::Text(text) => {
                self.put_u8(4);
                self.put_str("value.text", text, MAX_STRING_BYTES)?;
            }
            ComponentValue::Vec3i(vector) => {
                self.put_u8(5);
                for axis in vector {
                    self.put_i64(*axis);
                }
            }
            ComponentValue::List(items) => {
                if items.len() > MAX_COLLECTION_LEN {
                    return Err(SceneWireError::InvalidValue(format!(
                        "list has {} items, limit is {MAX_COLLECTION_LEN}",
                        items.len()
                    )));
                }
                self.put_u8(6);
                self.put_u32(items.len() as u32);
                for item in items {
                    self.write_value(item)?;
                }
            }
            ComponentValue::Map(entries) => {
                if entries.len() > MAX_COLLECTION_LEN {
                    return Err(SceneWireError::InvalidValue(format!(
                        "map has {} entries, limit is {MAX_COLLECTION_LEN}",
                        entries.len()
                    )));
                }
                self.put_u8(7);
                self.put_u32(entries.len() as u32);
                for (key, item) in entries {
                    self.put_str("value.key", key, MAX_STRING_BYTES)?;
                    self.write_value(item)?;
                }
            }
        }
        Ok(())
    }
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

    fn take(&mut self, len: usize) -> Result<&'a [u8], SceneWireError> {
        let end = self.pos.checked_add(len).ok_or(SceneWireError::Truncated)?;
        if end > self.bytes.len() {
            return Err(SceneWireError::Truncated);
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], SceneWireError> {
        let raw = self.take(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(raw);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, SceneWireError> {
        Ok(self.take(1)?[0])
    }

    fn bool(&mut self, field: &'static str) -> Result<bool, SceneWireError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(SceneWireError::InvalidBool {
                field,
                value: other,
            }),
        }
    }

    fn u32(&mut self) -> Result<u32, SceneWireError> {
        Ok(u32::from_le_bytes(self.array::<4>()?))
    }

    fn u64(&mut self) -> Result<u64, SceneWireError> {
        Ok(u64::from_le_bytes(self.array::<8>()?))
    }

    fn i64(&mut self) -> Result<i64, SceneWireError> {
        Ok(i64::from_le_bytes(self.array::<8>()?))
    }

    fn string(&mut self, field: &'static str, max: usize) -> Result<String, SceneWireError> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(SceneWireError::StringTooLong {
                field,
                len,
                limit: max,
            });
        }
        let raw = self.take(len)?;
        let text = std::str::from_utf8(raw).map_err(|_| SceneWireError::InvalidUtf8 { field })?;
        Ok(text.to_owned())
    }

    fn opt_u64(&mut self) -> Result<Option<u64>, SceneWireError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.u64()?)),
            other => Err(SceneWireError::InvalidBool {
                field: "optional.seq",
                value: other,
            }),
        }
    }

    fn opt_string(
        &mut self,
        field: &'static str,
        max: usize,
    ) -> Result<Option<String>, SceneWireError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.string(field, max)?)),
            other => Err(SceneWireError::InvalidBool {
                field,
                value: other,
            }),
        }
    }

    fn u16(&mut self) -> Result<u16, SceneWireError> {
        Ok(u16::from_le_bytes(self.array::<2>()?))
    }

    fn socket_addr(&mut self, field: &'static str) -> Result<SocketAddr, SceneWireError> {
        let family = self.u8()?;
        let ip = match family {
            4 => {
                let raw = self.array::<4>()?;
                IpAddr::V4(Ipv4Addr::from(raw))
            }
            6 => {
                let raw = self.array::<16>()?;
                IpAddr::V6(Ipv6Addr::from(raw))
            }
            other => {
                return Err(SceneWireError::InvalidField {
                    field,
                    detail: format!("unknown address family {other}"),
                });
            }
        };
        let port = self.u16()?;
        Ok(SocketAddr::new(ip, port))
    }

    fn finish(&self) -> Result<(), SceneWireError> {
        let extra = self.remaining();
        if extra == 0 {
            Ok(())
        } else {
            Err(SceneWireError::TrailingPayload { extra })
        }
    }
}

struct ValueDecoder {
    nodes: usize,
    text_bytes: usize,
}

impl ValueDecoder {
    fn new() -> Self {
        Self {
            nodes: 0,
            text_bytes: 0,
        }
    }

    fn count_node(&mut self) -> Result<(), SceneWireError> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_VALUE_NODES {
            return Err(SceneWireError::InvalidValue(format!(
                "component value exceeds {MAX_VALUE_NODES} nodes"
            )));
        }
        Ok(())
    }

    fn text(
        &mut self,
        reader: &mut Reader<'_>,
        field: &'static str,
    ) -> Result<String, SceneWireError> {
        let len = reader.u32()? as usize;
        if len > MAX_STRING_BYTES {
            return Err(SceneWireError::StringTooLong {
                field,
                len,
                limit: MAX_STRING_BYTES,
            });
        }
        self.text_bytes = self.text_bytes.saturating_add(len);
        if self.text_bytes > MAX_VALUE_TEXT_BYTES {
            return Err(SceneWireError::InvalidValue(format!(
                "component value exceeds {MAX_VALUE_TEXT_BYTES} text bytes"
            )));
        }
        let raw = reader.take(len)?;
        let text = std::str::from_utf8(raw).map_err(|_| SceneWireError::InvalidUtf8 { field })?;
        Ok(text.to_owned())
    }

    fn value(
        &mut self,
        reader: &mut Reader<'_>,
        depth: usize,
    ) -> Result<ComponentValue, SceneWireError> {
        if depth > MAX_VALUE_DEPTH {
            return Err(SceneWireError::InvalidValue(format!(
                "component value nesting exceeds {MAX_VALUE_DEPTH}"
            )));
        }
        self.count_node()?;
        let tag = reader.u8()?;
        match tag {
            0 => Ok(ComponentValue::Null),
            1 => Ok(ComponentValue::Bool(reader.bool("value.bool")?)),
            2 => Ok(ComponentValue::Int(reader.i64()?)),
            3 => {
                let bits = reader.u64()?;
                let number = f64::from_bits(bits);
                if number.is_finite() {
                    Ok(ComponentValue::Float(number))
                } else {
                    Err(SceneWireError::InvalidValue(
                        "float must be finite".to_owned(),
                    ))
                }
            }
            4 => Ok(ComponentValue::Text(self.text(reader, "value.text")?)),
            5 => Ok(ComponentValue::Vec3i([
                reader.i64()?,
                reader.i64()?,
                reader.i64()?,
            ])),
            6 => {
                let count = reader.u32()? as usize;
                if count > MAX_COLLECTION_LEN {
                    return Err(SceneWireError::InvalidValue(format!(
                        "list has {count} items, limit is {MAX_COLLECTION_LEN}"
                    )));
                }
                let mut items = Vec::with_capacity(count.min(MAX_COLLECTION_LEN));
                for _ in 0..count {
                    items.push(self.value(reader, depth + 1)?);
                }
                Ok(ComponentValue::List(items))
            }
            7 => {
                let count = reader.u32()? as usize;
                if count > MAX_COLLECTION_LEN {
                    return Err(SceneWireError::InvalidValue(format!(
                        "map has {count} entries, limit is {MAX_COLLECTION_LEN}"
                    )));
                }
                let mut entries = BTreeMap::new();
                for _ in 0..count {
                    let key = self.text(reader, "value.key")?;
                    let value = self.value(reader, depth + 1)?;
                    if entries.insert(key, value).is_some() {
                        return Err(SceneWireError::InvalidValue(
                            "duplicate map key in component value".to_owned(),
                        ));
                    }
                }
                Ok(ComponentValue::Map(entries))
            }
            other => Err(SceneWireError::UnknownValueTag(other)),
        }
    }
}

/// Encodes one client-to-server message into a complete scene frame.
///
/// `session` is written into the wire frame for `Input`, `Ack`, `RequestFull`
/// and `Leave`; it is ignored for `Join`, which is sent before a session
/// exists (the returned session token from [`decode_client_message`] is
/// [`SceneSessionToken::NONE`]). The token is not validated here: the server
/// compares it against the connection's bound session and answers a mismatch
/// with [`SceneRejectCode::BadSession`].
///
/// `Input::payload` must pass [`ComponentValue::validate`]; its encoding is
/// the tagged format used by this protocol: tag bytes `0 Null`, `1 Bool`,
/// `2 Int(i64 LE)`, `3 Float(f64 LE bits, finite)`, `4 Text(u32 len + UTF-8)`,
/// `5 Vec3i(3 x i64 LE)`, `6 List(u32 count + values)` and `7 Map(u32 count +
/// (key string, value) pairs)`.
///
/// Errors: [`SceneWireError::StringTooLong`] for an oversized name,
/// [`SceneWireError::InvalidValue`] for an invalid payload and
/// [`SceneWireError::FrameTooLarge`] when the frame exceeds
/// [`MAX_SCENE_FRAME_BYTES`].
pub fn encode_client_message(
    message: &ClientMessage,
    session: SceneSessionToken,
) -> Result<Vec<u8>, SceneWireError> {
    let mut writer = Writer::new();
    let kind = match message {
        ClientMessage::Join { name } => {
            writer.put_str("join.name", name, MAX_SCENE_NAME_BYTES)?;
            KIND_JOIN
        }
        ClientMessage::Input { seq, payload } => {
            payload
                .validate()
                .map_err(|error| SceneWireError::InvalidValue(error.to_string()))?;
            writer.put_u64(session.get());
            writer.put_u64(*seq);
            writer.write_value(payload)?;
            KIND_INPUT
        }
        ClientMessage::Ack { tick } => {
            writer.put_u64(session.get());
            writer.put_u64(*tick);
            KIND_ACK
        }
        ClientMessage::RequestFull => {
            writer.put_u64(session.get());
            KIND_REQUEST_FULL
        }
        ClientMessage::Leave => {
            writer.put_u64(session.get());
            KIND_LEAVE
        }
        ClientMessage::JoinResume { name, resume_tick } => {
            writer.put_str("join.name", name, MAX_SCENE_NAME_BYTES)?;
            writer.put_u64(*resume_tick);
            KIND_JOIN_RESUME
        }
        ClientMessage::UdpOffer { addr } => {
            writer.put_u64(session.get());
            writer.put_socket_addr(addr);
            KIND_UDP_OFFER
        }
        ClientMessage::UdpDisable => {
            writer.put_u64(session.get());
            KIND_UDP_DISABLE
        }
    };
    finish_frame(kind, &writer.bytes)
}

/// Decodes one complete client-to-server scene frame.
///
/// Returns the session token carried by the frame (for `Join` the value is
/// always [`SceneSessionToken::NONE`]) and the decoded message. Rejects
/// trailing frame bytes, trailing payload bytes, invalid UTF-8, invalid
/// component values and every other violation with a [`SceneWireError`].
pub fn decode_client_message(
    bytes: &[u8],
) -> Result<(SceneSessionToken, ClientMessage), SceneWireError> {
    let (kind, payload) = parse_frame(bytes)?;
    if !is_client_kind(kind) {
        return Err(SceneWireError::WrongDirection { kind });
    }
    let mut reader = Reader::new(payload);
    let decoded = match kind {
        KIND_JOIN => {
            let name = reader.string("join.name", MAX_SCENE_NAME_BYTES)?;
            (SceneSessionToken::NONE, ClientMessage::Join { name })
        }
        KIND_INPUT => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            let seq = reader.u64()?;
            let mut decoder = ValueDecoder::new();
            let payload = decoder.value(&mut reader, 0)?;
            payload
                .validate()
                .map_err(|error| SceneWireError::InvalidValue(error.to_string()))?;
            (session, ClientMessage::Input { seq, payload })
        }
        KIND_ACK => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            let tick = reader.u64()?;
            (session, ClientMessage::Ack { tick })
        }
        KIND_REQUEST_FULL => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            (session, ClientMessage::RequestFull)
        }
        KIND_LEAVE => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            (session, ClientMessage::Leave)
        }
        KIND_JOIN_RESUME => {
            let name = reader.string("join.name", MAX_SCENE_NAME_BYTES)?;
            let resume_tick = reader.u64()?;
            (
                SceneSessionToken::NONE,
                ClientMessage::JoinResume { name, resume_tick },
            )
        }
        KIND_UDP_OFFER => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            let addr = reader.socket_addr("udp_offer.addr")?;
            (session, ClientMessage::UdpOffer { addr })
        }
        KIND_UDP_DISABLE => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            (session, ClientMessage::UdpDisable)
        }
        other => return Err(SceneWireError::WrongDirection { kind: other }),
    };
    reader.finish()?;
    Ok(decoded)
}

/// Encodes one server-to-client message into a complete scene frame.
///
/// Errors: [`SceneWireError::InvalidField`] for a zero client id or session
/// token on `Welcome` or an empty snapshot payload,
/// [`SceneWireError::FieldTooLarge`] when the encoded snapshot exceeds
/// `trit_netcode::MAX_SNAPSHOT_BYTES`, [`SceneWireError::StringTooLong`] for
/// an oversized error or reject text and [`SceneWireError::FrameTooLarge`]
/// when the whole frame exceeds [`MAX_SCENE_FRAME_BYTES`].
pub fn encode_server_message(message: &ServerMessage) -> Result<Vec<u8>, SceneWireError> {
    let mut writer = Writer::new();
    let kind = match message {
        ServerMessage::Welcome(welcome) => {
            if !welcome.client_id.is_valid() {
                return Err(SceneWireError::InvalidField {
                    field: "welcome.client_id",
                    detail: "client id must be non-zero".to_owned(),
                });
            }
            if !welcome.session.is_valid() {
                return Err(SceneWireError::InvalidField {
                    field: "welcome.session",
                    detail: "session token must be non-zero".to_owned(),
                });
            }
            writer.put_u64(welcome.client_id.get());
            writer.put_u64(welcome.session.get());
            writer.put_bool(welcome.resumed);
            writer.put_u64(welcome.tick);
            KIND_WELCOME
        }
        ServerMessage::Snapshot(snapshot) => {
            if snapshot.encoded.is_empty() {
                return Err(SceneWireError::InvalidField {
                    field: "snapshot.encoded",
                    detail: "encoded snapshot must not be empty".to_owned(),
                });
            }
            if snapshot.encoded.len() > MAX_SNAPSHOT_BYTES {
                return Err(SceneWireError::FieldTooLarge {
                    field: "snapshot.encoded",
                    len: snapshot.encoded.len(),
                    limit: MAX_SNAPSHOT_BYTES,
                });
            }
            writer.put_u64(snapshot.tick);
            writer.put_u64(snapshot.acked_input_seq);
            writer.put_bytes(&snapshot.encoded)?;
            KIND_SNAPSHOT
        }
        ServerMessage::CommandAck(ack) => {
            writer.put_u64(ack.seq);
            writer.put_bool(ack.accepted);
            writer.put_opt_str(
                "command_ack.error",
                ack.error.as_deref(),
                MAX_SCENE_TEXT_BYTES,
            )?;
            KIND_COMMAND_ACK
        }
        ServerMessage::Reject(rejection) => {
            writer.put_opt_u64(rejection.seq);
            writer.put_u8(rejection.code.to_u8());
            writer.put_str("reject.message", &rejection.message, MAX_SCENE_TEXT_BYTES)?;
            KIND_REJECT
        }
        ServerMessage::UdpAccept { conn_id, addr } => {
            if *conn_id == 0 {
                return Err(SceneWireError::InvalidField {
                    field: "udp_accept.conn_id",
                    detail: "connection id must be non-zero".to_owned(),
                });
            }
            writer.put_u64(*conn_id);
            writer.put_socket_addr(addr);
            KIND_UDP_ACCEPT
        }
        ServerMessage::UdpDisable => KIND_SERVER_UDP_DISABLE,
    };
    finish_frame(kind, &writer.bytes)
}

/// Decodes one complete server-to-client scene frame.
///
/// Rejects every malformed frame, a zero client id or session token in
/// `Welcome`, an unknown reject code, an oversized snapshot or text, trailing
/// bytes and invalid UTF-8 with a [`SceneWireError`].
pub fn decode_server_message(bytes: &[u8]) -> Result<ServerMessage, SceneWireError> {
    let (kind, payload) = parse_frame(bytes)?;
    if !is_server_kind(kind) {
        return Err(SceneWireError::WrongDirection { kind });
    }
    let mut reader = Reader::new(payload);
    let decoded = match kind {
        KIND_WELCOME => {
            let raw_client = reader.u64()?;
            let client_id =
                SceneClientId::new(raw_client).ok_or_else(|| SceneWireError::InvalidField {
                    field: "welcome.client_id",
                    detail: "client id must be non-zero".to_owned(),
                })?;
            let raw_session = reader.u64()?;
            let session = SceneSessionToken::new(raw_session).ok_or_else(|| {
                SceneWireError::InvalidField {
                    field: "welcome.session",
                    detail: "session token must be non-zero".to_owned(),
                }
            })?;
            let resumed = reader.bool("welcome.resumed")?;
            let tick = reader.u64()?;
            ServerMessage::Welcome(SceneWelcome {
                client_id,
                session,
                resumed,
                tick,
            })
        }
        KIND_SNAPSHOT => {
            let tick = reader.u64()?;
            let acked_input_seq = reader.u64()?;
            let len = reader.u32()? as usize;
            if len > MAX_SNAPSHOT_BYTES {
                return Err(SceneWireError::FieldTooLarge {
                    field: "snapshot.encoded",
                    len,
                    limit: MAX_SNAPSHOT_BYTES,
                });
            }
            let encoded = reader.take(len)?.to_vec();
            ServerMessage::Snapshot(SceneSnapshot {
                tick,
                acked_input_seq,
                encoded,
            })
        }
        KIND_COMMAND_ACK => {
            let seq = reader.u64()?;
            let accepted = reader.bool("command_ack.accepted")?;
            let error = reader.opt_string("command_ack.error", MAX_SCENE_TEXT_BYTES)?;
            ServerMessage::CommandAck(SceneCommandAck {
                seq,
                accepted,
                error,
            })
        }
        KIND_REJECT => {
            let seq = reader.opt_u64()?;
            let raw_code = reader.u8()?;
            let code = SceneRejectCode::from_u8(raw_code)
                .ok_or(SceneWireError::UnknownRejectCode(raw_code))?;
            let message = reader.string("reject.message", MAX_SCENE_TEXT_BYTES)?;
            ServerMessage::Reject(SceneRejection { seq, code, message })
        }
        KIND_UDP_ACCEPT => {
            let conn_id = reader.u64()?;
            if conn_id == 0 {
                return Err(SceneWireError::InvalidField {
                    field: "udp_accept.conn_id",
                    detail: "connection id must be non-zero".to_owned(),
                });
            }
            let addr = reader.socket_addr("udp_accept.addr")?;
            ServerMessage::UdpAccept { conn_id, addr }
        }
        KIND_SERVER_UDP_DISABLE => ServerMessage::UdpDisable,
        other => return Err(SceneWireError::WrongDirection { kind: other }),
    };
    reader.finish()?;
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, ComponentValue)]) -> ComponentValue {
        ComponentValue::Map(
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect(),
        )
    }

    fn session(raw: u64) -> SceneSessionToken {
        SceneSessionToken::new(raw).expect("non-zero session")
    }

    #[test]
    fn client_messages_round_trip_and_validate() {
        let payload = map(&[
            ("a", ComponentValue::Null),
            ("b", ComponentValue::Bool(true)),
            ("c", ComponentValue::Int(-9)),
            ("d", ComponentValue::float(0.5).unwrap()),
            ("e", ComponentValue::Text("hé".to_owned())),
            ("f", ComponentValue::Vec3i([1, -2, 3])),
            (
                "g",
                ComponentValue::List(vec![
                    ComponentValue::Int(1),
                    map(&[("k", ComponentValue::Text("v".to_owned()))]),
                ]),
            ),
        ]);
        let cases = [
            (
                session(7),
                ClientMessage::Join {
                    name: "alice".to_owned(),
                },
            ),
            (session(7), ClientMessage::Input { seq: 42, payload }),
            (session(7), ClientMessage::Ack { tick: 99 }),
            (session(7), ClientMessage::RequestFull),
            (session(7), ClientMessage::Leave),
        ];
        for (token, message) in cases {
            let bytes = encode_client_message(&message, token).expect("encode");
            let (decoded_session, decoded) = decode_client_message(&bytes).expect("decode");
            assert_eq!(decoded, message);
            match message {
                ClientMessage::Join { .. } => assert_eq!(decoded_session, SceneSessionToken::NONE),
                _ => assert_eq!(decoded_session, token),
            }
        }
    }

    #[test]
    fn server_messages_round_trip() {
        let cases = [
            ServerMessage::Welcome(SceneWelcome {
                client_id: SceneClientId::new(1).unwrap(),
                session: session(2),
                resumed: true,
                tick: 17,
            }),
            ServerMessage::Snapshot(SceneSnapshot {
                tick: 5,
                acked_input_seq: 3,
                encoded: vec![0xde, 0xad, 0xbe, 0xef],
            }),
            ServerMessage::CommandAck(SceneCommandAck {
                seq: 9,
                accepted: false,
                error: Some("boom".to_owned()),
            }),
            ServerMessage::CommandAck(SceneCommandAck {
                seq: 10,
                accepted: true,
                error: None,
            }),
            ServerMessage::Reject(SceneRejection {
                seq: Some(4),
                code: SceneRejectCode::StaleSequence,
                message: "stale".to_owned(),
            }),
            ServerMessage::Reject(SceneRejection {
                seq: None,
                code: SceneRejectCode::ServerFull,
                message: "server full".to_owned(),
            }),
        ];
        for message in cases {
            let bytes = encode_server_message(&message).expect("encode");
            let decoded = decode_server_message(&bytes).expect("decode");
            assert_eq!(decoded, message);
        }
    }

    #[test]
    fn encode_rejects_invalid_fields() {
        assert_eq!(
            encode_client_message(
                &ClientMessage::Join {
                    name: "a".repeat(MAX_SCENE_NAME_BYTES + 1),
                },
                session(1),
            ),
            Err(SceneWireError::StringTooLong {
                field: "join.name",
                len: MAX_SCENE_NAME_BYTES + 1,
                limit: MAX_SCENE_NAME_BYTES,
            })
        );
        assert!(matches!(
            encode_client_message(
                &ClientMessage::Input {
                    seq: 1,
                    payload: ComponentValue::Float(f64::NAN),
                },
                session(1),
            ),
            Err(SceneWireError::InvalidValue(_))
        ));
        assert!(matches!(
            encode_server_message(&ServerMessage::Welcome(SceneWelcome {
                client_id: SceneClientId::NONE,
                session: session(1),
                resumed: false,
                tick: 0,
            })),
            Err(SceneWireError::InvalidField {
                field: "welcome.client_id",
                ..
            })
        ));
        assert!(matches!(
            encode_server_message(&ServerMessage::Welcome(SceneWelcome {
                client_id: SceneClientId::new(1).unwrap(),
                session: SceneSessionToken::NONE,
                resumed: false,
                tick: 0,
            })),
            Err(SceneWireError::InvalidField {
                field: "welcome.session",
                ..
            })
        ));
        assert!(matches!(
            encode_server_message(&ServerMessage::Snapshot(SceneSnapshot {
                tick: 0,
                acked_input_seq: 0,
                encoded: Vec::new(),
            })),
            Err(SceneWireError::InvalidField {
                field: "snapshot.encoded",
                ..
            })
        ));
        assert!(matches!(
            encode_server_message(&ServerMessage::Reject(SceneRejection {
                seq: None,
                code: SceneRejectCode::ServerFull,
                message: "x".repeat(MAX_SCENE_TEXT_BYTES + 1),
            })),
            Err(SceneWireError::StringTooLong {
                field: "reject.message",
                ..
            })
        ));
        assert!(matches!(
            encode_raw_frame(1, &vec![0u8; MAX_SCENE_FRAME_BYTES]),
            Err(SceneWireError::FrameTooLarge { .. })
        ));
    }

    #[test]
    fn header_violations_are_rejected_strictly() {
        let frame = encode_client_message(
            &ClientMessage::Join {
                name: "alice".to_owned(),
            },
            SceneSessionToken::NONE,
        )
        .unwrap();

        let mut bad_magic = frame.clone();
        bad_magic[0] = b'X';
        assert_eq!(
            decode_client_message(&bad_magic),
            Err(SceneWireError::BadMagic { found: *b"XRSC" })
        );

        let mut bad_version = frame.clone();
        bad_version[4] = 2;
        assert_eq!(
            decode_client_message(&bad_version),
            Err(SceneWireError::UnsupportedVersion { found: 2 })
        );

        let mut bad_kind = frame.clone();
        bad_kind[5] = 200;
        // Recompute nothing: unknown kind is rejected before the checksum.
        assert_eq!(
            decode_client_message(&bad_kind),
            Err(SceneWireError::UnknownKind(200))
        );

        let mut bad_checksum = frame.clone();
        bad_checksum[SCENE_HEADER_LEN] ^= 0xff;
        assert!(matches!(
            decode_client_message(&bad_checksum),
            Err(SceneWireError::BadChecksum { .. })
        ));

        assert_eq!(
            decode_client_message(&frame[..SCENE_HEADER_LEN - 1]),
            Err(SceneWireError::Truncated)
        );

        let mut trailing = frame.clone();
        trailing.push(0);
        assert_eq!(
            decode_client_message(&trailing),
            Err(SceneWireError::TrailingBytes { extra: 1 })
        );

        // Declared payload length beyond the frame limit is rejected before
        // any allocation or checksum work.
        let mut huge = frame.clone();
        huge[6..10].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            decode_client_message(&huge),
            Err(SceneWireError::FrameTooLarge { .. })
        ));

        // Payload shorter than declared.
        let mut truncated = frame.clone();
        truncated.pop();
        assert_eq!(
            decode_client_message(&truncated),
            Err(SceneWireError::Truncated)
        );
    }

    #[test]
    fn payload_violations_and_direction_are_rejected() {
        // Trailing payload bytes inside a Join frame.
        let mut payload = Vec::new();
        payload.extend_from_slice(&5u32.to_le_bytes());
        payload.extend_from_slice(b"alice");
        payload.push(0xee);
        let frame = encode_raw_frame(KIND_JOIN, &payload).unwrap();
        assert_eq!(
            decode_client_message(&frame),
            Err(SceneWireError::TrailingPayload { extra: 1 })
        );

        // Invalid UTF-8 in the name.
        let mut payload = Vec::new();
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.extend_from_slice(&[0xff, 0xfe]);
        let frame = encode_raw_frame(KIND_JOIN, &payload).unwrap();
        assert_eq!(
            decode_client_message(&frame),
            Err(SceneWireError::InvalidUtf8 { field: "join.name" })
        );

        // Declared name longer than the bound.
        let payload = 1000u32.to_le_bytes().to_vec();
        let frame = encode_raw_frame(KIND_JOIN, &payload).unwrap();
        assert_eq!(
            decode_client_message(&frame),
            Err(SceneWireError::StringTooLong {
                field: "join.name",
                len: 1000,
                limit: MAX_SCENE_NAME_BYTES,
            })
        );

        // Unknown component value tag.
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u64.to_le_bytes());
        payload.extend_from_slice(&1u64.to_le_bytes());
        payload.push(9);
        let frame = encode_raw_frame(KIND_INPUT, &payload).unwrap();
        assert_eq!(
            decode_client_message(&frame),
            Err(SceneWireError::UnknownValueTag(9))
        );

        // Non-finite float inside a component value.
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u64.to_le_bytes());
        payload.extend_from_slice(&1u64.to_le_bytes());
        payload.push(3);
        payload.extend_from_slice(&f64::INFINITY.to_bits().to_le_bytes());
        let frame = encode_raw_frame(KIND_INPUT, &payload).unwrap();
        assert!(matches!(
            decode_client_message(&frame),
            Err(SceneWireError::InvalidValue(_))
        ));

        // Invalid boolean in CommandAck.
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u64.to_le_bytes());
        payload.push(2);
        payload.push(0);
        let frame = encode_raw_frame(KIND_COMMAND_ACK, &payload).unwrap();
        assert_eq!(
            decode_server_message(&frame),
            Err(SceneWireError::InvalidBool {
                field: "command_ack.accepted",
                value: 2,
            })
        );

        // Unknown reject code.
        let mut payload = Vec::new();
        payload.push(0);
        payload.push(99);
        payload.extend_from_slice(&0u32.to_le_bytes());
        let frame = encode_raw_frame(KIND_REJECT, &payload).unwrap();
        assert_eq!(
            decode_server_message(&frame),
            Err(SceneWireError::UnknownRejectCode(99))
        );

        // Zero client id in Welcome.
        let mut payload = Vec::new();
        payload.extend_from_slice(&0u64.to_le_bytes());
        payload.extend_from_slice(&1u64.to_le_bytes());
        payload.push(0);
        payload.extend_from_slice(&0u64.to_le_bytes());
        let frame = encode_raw_frame(KIND_WELCOME, &payload).unwrap();
        assert!(matches!(
            decode_server_message(&frame),
            Err(SceneWireError::InvalidField {
                field: "welcome.client_id",
                ..
            })
        ));

        // Server kind sent to the client decoder and vice versa.
        let welcome = ServerMessage::Welcome(SceneWelcome {
            client_id: SceneClientId::new(1).unwrap(),
            session: session(1),
            resumed: false,
            tick: 0,
        });
        let frame = encode_server_message(&welcome).unwrap();
        assert_eq!(
            decode_client_message(&frame),
            Err(SceneWireError::WrongDirection { kind: KIND_WELCOME })
        );
        let join = ClientMessage::Join {
            name: "a".to_owned(),
        };
        let frame = encode_client_message(&join, SceneSessionToken::NONE).unwrap();
        assert_eq!(
            decode_server_message(&frame),
            Err(SceneWireError::WrongDirection { kind: KIND_JOIN })
        );
    }

    #[test]
    fn value_depth_and_node_limits_are_enforced_on_decode() {
        // A deeply nested list (depth MAX_VALUE_DEPTH + 2) built by hand.
        let depth = MAX_VALUE_DEPTH + 2;
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u64.to_le_bytes());
        payload.extend_from_slice(&1u64.to_le_bytes());
        for _ in 0..depth {
            payload.push(6);
            payload.extend_from_slice(&1u32.to_le_bytes());
        }
        payload.push(0);
        let frame = encode_raw_frame(KIND_INPUT, &payload).unwrap();
        assert!(matches!(
            decode_client_message(&frame),
            Err(SceneWireError::InvalidValue(_))
        ));

        // More value nodes than the limit allows.
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u64.to_le_bytes());
        payload.extend_from_slice(&1u64.to_le_bytes());
        payload.push(6);
        payload.extend_from_slice(&(MAX_COLLECTION_LEN as u32).to_le_bytes());
        for _ in 0..MAX_COLLECTION_LEN {
            payload.push(6);
            payload.extend_from_slice(&(MAX_COLLECTION_LEN as u32).to_le_bytes());
            payload.resize(payload.len() + MAX_COLLECTION_LEN, 0);
        }
        let frame = encode_raw_frame(KIND_INPUT, &payload).unwrap();
        assert!(matches!(
            decode_client_message(&frame),
            Err(SceneWireError::InvalidValue(_)) | Err(SceneWireError::FrameTooLarge { .. })
        ));
    }
}
