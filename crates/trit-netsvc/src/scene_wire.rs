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

mod codec;
mod error;
mod frame;
mod message_codec;
mod messages;
mod types;

use self::codec::*;
pub use self::error::SceneWireError;
pub use self::frame::encode_raw_frame;
use self::frame::*;
pub use self::message_codec::{
    decode_client_message, decode_server_message, encode_client_message, encode_server_message,
};
pub use self::messages::{
    ClientMessage, SceneCommandAck, SceneRejection, SceneSnapshot, SceneWelcome, ServerMessage,
};
pub use self::types::{SceneClientId, SceneRejectCode, SceneSessionToken};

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

#[cfg(test)]
mod tests;
