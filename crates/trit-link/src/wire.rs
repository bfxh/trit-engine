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

mod codec;
mod decode;
mod error;
mod frame;
mod messages;
mod types;

use self::codec::*;
use self::decode::*;
pub use self::error::WireError;
#[cfg(test)]
use self::frame::fnv1a32;
pub use self::frame::{decode, encode, read_frame, write_frame};
pub use self::messages::{
    Ack, Action, CommandAck, Hello, Input, Join, Leave, Message, PlayerSnapshot, Reject,
    RejectCode, Snapshot, Welcome,
};
pub use self::types::{
    snapshot_frame_len, Limits, DEFAULT_MAX_FRAME_BYTES, DEFAULT_MAX_PLAYERS, HEADER_LEN,
    INPUT_FRAME_LEN, MAGIC, MAX_DETAIL_BYTES, MAX_NAME_BYTES, MIN_SNAPSHOT_FRAME_LEN,
    PLAYER_SNAPSHOT_BYTES, PROTOCOL_VERSION, TYPE_ACK, TYPE_COMMAND_ACK, TYPE_HELLO, TYPE_INPUT,
    TYPE_JOIN, TYPE_LEAVE, TYPE_REJECT, TYPE_SNAPSHOT, TYPE_WELCOME,
};

#[cfg(test)]
mod tests;
