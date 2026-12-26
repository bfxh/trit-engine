//! Reliable-transport constants, config, error and message id.
//!
//! Split out of `reliable.rs` in round 107; same code, own module.

use super::*;

/// Smallest accepted `max_datagram_bytes`.
pub const MIN_DATAGRAM_BYTES: usize = 128;

/// Largest accepted `max_datagram_bytes`.
pub const MAX_DATAGRAM_BYTES: usize = 65_507;

/// Largest accepted `max_message_bytes` (16 MiB).
pub const MAX_MESSAGE_BYTES_LIMIT: usize = 16 * 1024 * 1024;

/// Default `max_datagram_bytes`.
pub const DEFAULT_MAX_DATAGRAM_BYTES: usize = 1200;

/// Default `max_message_bytes` (1 MiB).
pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// Default `initial_cwnd_packets`.
pub const DEFAULT_INITIAL_CWND_PACKETS: u32 = 8;

/// Default `min_cwnd_packets`.
pub const DEFAULT_MIN_CWND_PACKETS: u32 = 2;

/// Default `max_cwnd_packets`.
pub const DEFAULT_MAX_CWND_PACKETS: u32 = 64;

/// Default `send_window_packets`.
pub const DEFAULT_SEND_WINDOW_PACKETS: u32 = 64;

/// Default `rto_initial_ns` (200 ms).
pub const DEFAULT_RTO_INITIAL_NS: u64 = 200_000_000;

/// Default `rto_min_ns` (50 ms).
pub const DEFAULT_RTO_MIN_NS: u64 = 50_000_000;

/// Default `rto_max_ns` (2 s).
pub const DEFAULT_RTO_MAX_NS: u64 = 2_000_000_000;

/// Default `max_retransmits`.
pub const DEFAULT_MAX_RETRANSMITS: u32 = 8;

/// Default `receive_window_packets`.
pub const DEFAULT_RECEIVE_WINDOW_PACKETS: u32 = 128;

/// Default `max_send_queue_bytes` (4 MiB).
pub const DEFAULT_MAX_SEND_QUEUE_BYTES: usize = 4 * 1024 * 1024;

/// Duplicate acknowledgements needed to trigger a fast retransmission.
pub(super) const FAST_RETRANSMIT_DUP_ACKS: u32 = 3;

/// Configuration of a [`ReliableConnection`].
///
/// Use [`ReliableConfig::default`] for the documented defaults and
/// [`ReliableConfig::validate`] for the complete set of constraints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReliableConfig {
    /// Maximum size in bytes of one encoded datagram, `128..=65507`.
    /// Default `1200`. The maximum fragment payload is this value minus
    /// [`PACKET_HEADER_LEN`].
    pub max_datagram_bytes: usize,
    /// Maximum message size in bytes, `1..=16 MiB`. Default `1 MiB`.
    pub max_message_bytes: usize,
    /// Congestion window at connection start, in packets. Default `8`.
    pub initial_cwnd_packets: u32,
    /// Lower bound of the congestion window, in packets. Default `2`.
    pub min_cwnd_packets: u32,
    /// Upper bound of the congestion window and initial slow-start
    /// threshold, in packets. Default `64`.
    pub max_cwnd_packets: u32,
    /// Maximum number of unacknowledged sent packets, in packets.
    /// Default `64`.
    pub send_window_packets: u32,
    /// Initial retransmission timeout in nanoseconds. Default `200 ms`.
    pub rto_initial_ns: u64,
    /// Minimum retransmission timeout in nanoseconds. Default `50 ms`.
    pub rto_min_ns: u64,
    /// Maximum retransmission timeout in nanoseconds, also the cap of the
    /// exponential backoff. Default `2 s`.
    pub rto_max_ns: u64,
    /// Maximum retransmissions of one packet before the connection fails.
    /// Default `8`; zero means a packet is never retransmitted.
    pub max_retransmits: u32,
    /// Maximum number of fragments buffered for out-of-order reassembly.
    /// Default `128`.
    pub receive_window_packets: u32,
    /// Maximum charged bytes of messages queued by `send` and not yet fully
    /// acknowledged. Default `4 MiB`.
    pub max_send_queue_bytes: usize,
}

impl Default for ReliableConfig {
    fn default() -> Self {
        Self {
            max_datagram_bytes: DEFAULT_MAX_DATAGRAM_BYTES,
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
            initial_cwnd_packets: DEFAULT_INITIAL_CWND_PACKETS,
            min_cwnd_packets: DEFAULT_MIN_CWND_PACKETS,
            max_cwnd_packets: DEFAULT_MAX_CWND_PACKETS,
            send_window_packets: DEFAULT_SEND_WINDOW_PACKETS,
            rto_initial_ns: DEFAULT_RTO_INITIAL_NS,
            rto_min_ns: DEFAULT_RTO_MIN_NS,
            rto_max_ns: DEFAULT_RTO_MAX_NS,
            max_retransmits: DEFAULT_MAX_RETRANSMITS,
            receive_window_packets: DEFAULT_RECEIVE_WINDOW_PACKETS,
            max_send_queue_bytes: DEFAULT_MAX_SEND_QUEUE_BYTES,
        }
    }
}

impl ReliableConfig {
    /// Checks every field and relationship, returning
    /// [`ReliableError::InvalidConfig`] for the first violation.
    ///
    /// Rules:
    ///
    /// * `max_datagram_bytes` is in `128..=65507`;
    /// * `max_message_bytes` is in `1..=16 MiB`;
    /// * `min_cwnd_packets >= 1`;
    /// * `min_cwnd_packets <= initial_cwnd_packets <= max_cwnd_packets`;
    /// * `send_window_packets >= 1` and `receive_window_packets >= 1`
    ///   (both are independent of the congestion window bounds);
    /// * `rto_min_ns >= 1` and
    ///   `rto_min_ns <= rto_initial_ns <= rto_max_ns`;
    /// * `max_send_queue_bytes >= 1`;
    /// * `max_retransmits` is unconstrained (zero disables retransmission).
    pub fn validate(&self) -> Result<(), ReliableError> {
        let bad = |message: String| Err(ReliableError::InvalidConfig(message));
        if !(MIN_DATAGRAM_BYTES..=MAX_DATAGRAM_BYTES).contains(&self.max_datagram_bytes) {
            return bad(format!(
                "max_datagram_bytes {} is outside {MIN_DATAGRAM_BYTES}..={MAX_DATAGRAM_BYTES}",
                self.max_datagram_bytes
            ));
        }
        if self.max_message_bytes == 0 || self.max_message_bytes > MAX_MESSAGE_BYTES_LIMIT {
            return bad(format!(
                "max_message_bytes {} is outside 1..={MAX_MESSAGE_BYTES_LIMIT}",
                self.max_message_bytes
            ));
        }
        if self.min_cwnd_packets == 0 {
            return bad("min_cwnd_packets must be at least 1".to_string());
        }
        if self.initial_cwnd_packets < self.min_cwnd_packets {
            return bad(format!(
                "initial_cwnd_packets {} is below min_cwnd_packets {}",
                self.initial_cwnd_packets, self.min_cwnd_packets
            ));
        }
        if self.initial_cwnd_packets > self.max_cwnd_packets {
            return bad(format!(
                "initial_cwnd_packets {} is above max_cwnd_packets {}",
                self.initial_cwnd_packets, self.max_cwnd_packets
            ));
        }
        if self.send_window_packets == 0 {
            return bad("send_window_packets must be at least 1".to_string());
        }
        if self.receive_window_packets == 0 {
            return bad("receive_window_packets must be at least 1".to_string());
        }
        if self.rto_min_ns == 0 {
            return bad("rto_min_ns must be at least 1".to_string());
        }
        if self.rto_initial_ns < self.rto_min_ns {
            return bad(format!(
                "rto_initial_ns {} is below rto_min_ns {}",
                self.rto_initial_ns, self.rto_min_ns
            ));
        }
        if self.rto_initial_ns > self.rto_max_ns {
            return bad(format!(
                "rto_initial_ns {} is above rto_max_ns {}",
                self.rto_initial_ns, self.rto_max_ns
            ));
        }
        if self.max_send_queue_bytes == 0 {
            return bad("max_send_queue_bytes must be at least 1".to_string());
        }
        Ok(())
    }

    /// Maximum fragment payload in bytes: `max_datagram_bytes -
    /// PACKET_HEADER_LEN`.
    ///
    /// Only meaningful for a validated configuration, where
    /// `max_datagram_bytes >= 128` guarantees a value of at least 66.
    pub fn max_fragment_payload(&self) -> usize {
        self.max_datagram_bytes.saturating_sub(PACKET_HEADER_LEN)
    }
}

/// Why a reliable-UDP operation was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReliableError {
    /// The configuration violates a bound or relationship.
    InvalidConfig(String),
    /// A message passed to `send` exceeds `max_message_bytes`.
    MessageTooLarge {
        /// Requested message length in bytes.
        bytes: usize,
        /// Configured maximum message length.
        max: usize,
    },
    /// A message passed to `send` would exceed `max_send_queue_bytes`.
    QueueFull {
        /// Charged bytes requested by the rejected message
        /// (`max(len, 1)`).
        requested: usize,
        /// Charged bytes already queued.
        queued: usize,
        /// Configured queue limit.
        limit: usize,
    },
    /// A packet was structurally malformed or invalid in context.
    InvalidPacket(String),
    /// A packet belongs to a different connection identifier.
    WrongConnection {
        /// Identifier of the receiving connection.
        expected: u64,
        /// Identifier found in the packet.
        found: u64,
    },
    /// A packet exhausted `max_retransmits`; the connection has failed.
    TooManyRetransmits {
        /// Sequence number of the packet that could not be delivered.
        seq: u64,
    },
    /// The connection was closed with `close`.
    Closed,
}

impl fmt::Display for ReliableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(message) => write!(f, "invalid reliable config: {message}"),
            Self::MessageTooLarge { bytes, max } => {
                write!(f, "message of {bytes} bytes exceeds limit {max}")
            }
            Self::QueueFull {
                requested,
                queued,
                limit,
            } => write!(
                f,
                "send queue cannot accept {requested} more bytes ({queued} queued, limit {limit})"
            ),
            Self::InvalidPacket(message) => write!(f, "invalid reliable packet: {message}"),
            Self::WrongConnection { expected, found } => {
                write!(f, "packet for connection {found}, expected {expected}")
            }
            Self::TooManyRetransmits { seq } => {
                write!(f, "packet {seq} exceeded the retransmission limit")
            }
            Self::Closed => f.write_str("reliable connection is closed"),
        }
    }
}

impl std::error::Error for ReliableError {}

/// Identifier of a message accepted by [`ReliableConnection::send`].
///
/// Identifiers start at `1` and increase by one per accepted message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MessageId(pub u64);

impl MessageId {
    /// Returns the raw identifier.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
