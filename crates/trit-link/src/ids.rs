//! Server-owned identifiers used by the link protocol.
//!
//! Both types are plain `u64` newtypes on the wire. Zero is reserved for "no
//! client" / "no session" in protocol bookkeeping and is never allocated by
//! [`crate::AuthoritativeServer`].

use std::fmt;

/// A server-assigned client identifier.
///
/// The authority starts at `1` and hands out strictly increasing identifiers
/// that are never reused, even after the client leaves. A client cannot choose
/// its own id: a `Join` that claims one is rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientId(u64);

impl ClientId {
    /// Reserved "no client" value; never allocated by the authority.
    pub const NONE: Self = Self(0);

    /// Wrap a raw value, for example when building a malformed test frame.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The raw value as it appears on the wire.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Whether this is [`ClientId::NONE`].
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Display for ClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "client:{}", self.0)
    }
}

/// A server-assigned session token.
///
/// Tokens are deterministic, strictly increasing `u64` values (`1, 2, 3, ...`),
/// never reused, and sent in `Welcome`, `Input`, `Ack`, `Leave`, `Snapshot` and
/// `CommandAck` so a message can be matched to one session.
///
/// **This is not a security credential.** It is predictable, sent in the clear
/// and carries no authentication, encryption or replay protection. It exists to
/// catch stale or crossed sessions on a trusted transport; use an authenticated
/// tunnel if peers are untrusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionToken(u64);

impl SessionToken {
    /// Reserved "no session" value; never issued by the authority.
    pub const NONE: Self = Self(0);

    /// Wrap a raw value.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The raw value as it appears on the wire.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Whether this is [`SessionToken::NONE`].
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Display for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session:{}", self.0)
    }
}
