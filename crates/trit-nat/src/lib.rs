//! **L3 · NAT** — STUN mapped-address discovery, UDP hole punching and an
//! application-level UDP relay fallback.
//!
//! This crate is an independent transport helper: it does not know game state,
//! sessions, or the frame loop. Signalling (exchanging mapped addresses and the
//! shared tokens) must happen over an already authenticated channel.
//!
//! # What is implemented
//!
//! - Minimal RFC 5389-style Binding request encoding and Binding success/error
//!   decoding, including XOR-MAPPED-ADDRESS for IPv4 and IPv6.
//! - [`discover_mapped`]: binds a wildcard UDP socket and asks a STUN server for
//!   the address the server observed, within one overall timeout and bounded
//!   retries. Responses from other sources or with another transaction id are
//!   ignored, and malformed packets never panic.
//! - [`PunchSocket`]: sends fixed-size authenticated punch packets and waits for
//!   a peer. A valid request gets one same-size response; a valid response marks
//!   the peer as reached. Packets with another token, version, length or magic
//!   are ignored without a reply.
//! - [`RelayServer`] and [`RelaySocket`]: a minimal application-level UDP relay.
//!   Packets are magic `TRITRLY1`, version, kind, a 128-bit token and a
//!   payload. A token names one session holding at most two registered source
//!   addresses; the server forwards a `Data` packet only from a registered
//!   source to the other registered endpoint, byte for byte, never replies and
//!   never caches payloads.
//! - [`PunchFallback`]: tries direct punching first and automatically upgrades
//!   to the relay once the configured number of direct attempts is exhausted.
//!
//! # Explicit limits
//!
//! The relay is not TURN and not ICE: there is no allocation/channel protocol,
//! no authentication handshake, no federation between relays and no failover
//! between relay servers. Relay traffic is plaintext UDP; anything sensitive
//! must be encrypted above this crate (for example with TLS). Registration
//! ([`RelaySocket::register`]) is an unacknowledged datagram, so a caller may
//! need to send it again after loss or expiry. There is no UPnP/NAT-PMP/PCP,
//! no ICE candidate-pair state machine, and no retransmission backoff or
//! keepalive scheduler. Symmetric NATs or unpredictable mappings may still
//! require a relay. Tokens are 128-bit session capabilities delivered out of
//! band; they are not passwords and are hidden from `Debug` output. STUN
//! messages are unauthenticated UDP and carry no secrets.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod fallback;
mod punch;
mod relay;
mod stun;

use std::error::Error;
use std::fmt;
use std::io;

pub use fallback::{FallbackOutcome, PunchFallback, MAX_DIRECT_ATTEMPTS};
pub use punch::{
    PunchEvent, PunchKind, PunchRole, PunchSocket, PunchToken, PUNCH_PACKET_LEN, PUNCH_VERSION,
};
pub use relay::{
    RelayConfig, RelayEvent, RelayKind, RelayServer, RelaySocket, RelayToken, MAX_RELAY_DATAGRAM,
    RELAY_DATAGRAM_CEILING, RELAY_HEADER_LEN, RELAY_IDLE_CEILING, RELAY_MAGIC,
    RELAY_SESSIONS_CEILING, RELAY_VERSION,
};
pub use stun::{
    decode_binding_response, discover_mapped, encode_binding_request, StunBinding, ATTR_ERROR_CODE,
    ATTR_XOR_MAPPED_ADDRESS, BINDING_ERROR, BINDING_REQUEST, BINDING_SUCCESS, HEADER_LEN,
    MAGIC_COOKIE, MAX_STUN_BYTES,
};

/// Why a NAT operation failed.
#[derive(Debug)]
pub enum NatError {
    /// The operating system reported a socket or timeout error.
    Io(io::Error),
    /// The OS random source failed while generating a nonce or token.
    Random,
    /// The overall probe deadline elapsed without a usable response.
    Timeout,
    /// A packet was malformed, truncated, oversized or used an unknown form.
    InvalidPacket(&'static str),
    /// A response arrived from a source other than the queried STUN server.
    UnexpectedSource,
    /// A STUN error response carried this error code.
    StunError {
        /// STUN error code (`class * 100 + number`).
        code: u16,
    },
    /// A payload exceeded the configured relay datagram budget.
    TooLarge,
    /// A configuration value was invalid.
    InvalidConfig(&'static str),
}

impl fmt::Display for NatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "nat io: {error}"),
            Self::Random => f.write_str("nat random source failed"),
            Self::Timeout => f.write_str("nat operation timed out"),
            Self::InvalidPacket(why) => write!(f, "invalid nat packet: {why}"),
            Self::UnexpectedSource => f.write_str("unexpected source address"),
            Self::StunError { code } => write!(f, "stun error response {code}"),
            Self::TooLarge => f.write_str("nat payload exceeds configured limit"),
            Self::InvalidConfig(why) => write!(f, "invalid nat configuration: {why}"),
        }
    }
}

impl Error for NatError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for NatError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Whether `error` is an ICMP "unreachable" notification that unconnected UDP
/// sockets (notably on Windows) report for a previous datagram. Such errors
/// concern one peer or relay, not the local socket, so callers treat them as
/// "nothing arrived" rather than a fatal I/O failure.
pub(crate) fn is_unreachable_io(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
    ) {
        return true;
    }
    matches!(
        error.raw_os_error(),
        Some(10051 | 10054 | 10061 | 10064 | 10065)
    )
}

/// Whether `error` reports that an incoming datagram did not fit the receive
/// buffer. Unix truncates such datagrams silently, Windows fails the receive
/// with `WSAEMSGSIZE` (10040); both mean "oversized, ignore and keep going".
pub(crate) fn is_oversized_datagram_io(error: &io::Error) -> bool {
    error.raw_os_error() == Some(10040)
}
