//! Wire constants and frame `Limits`.
//!
//! Split out of `wire.rs` in round 107; same code, own module.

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
