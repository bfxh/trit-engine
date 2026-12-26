//! Wire identifiers and reject codes of the scene protocol.
//!
//! Split out of `scene_wire.rs` in round 107; same code, own module.

use super::*;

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
