//! Reliable UDP transport with congestion control.
//!
//! This module is a pure, deterministic, in-memory reliable transport layer
//! for a single connection over an unreliable datagram network. It performs
//! no I/O, owns no sockets and spawns no threads: the caller obtains
//! datagrams from [`ReliableConnection::poll_transmit`], delivers them
//! through its own network, feeds received datagrams back through
//! [`ReliableConnection::on_datagram`] and supplies the current time in
//! nanoseconds on every call. Running the same script of calls twice yields
//! byte-identical datagrams, delivered messages and statistics.
//!
//! Both peers of one connection are constructed with the same
//! `connection_id`; packets carrying any other identifier are rejected with
//! [`ReliableError::WrongConnection`].
//!
//! # Packets and fragmentation
//!
//! The wire format is documented on [`ReliablePacket`] and
//! [`encode_packet`]/[`decode_packet`]: a fixed 62-byte header (`MAGIC`, `PACKET_VERSION`, flags,
//! `connection_id`, sequence and acknowledgement fields, message and
//! fragment fields, payload length) followed by the payload. The maximum
//! fragment payload is `max_datagram_bytes - PACKET_HEADER_LEN`, so every
//! emitted datagram is at most `max_datagram_bytes` long.
//!
//! [`ReliableConnection::send`] splits a message into fragments of exactly
//! that payload size (the last fragment may be shorter; an empty message is
//! one zero-length fragment). Message identifiers start at `1` and increase
//! by one per accepted message; every fragment receives the next packet
//! sequence number starting at `1`, in message order. The sequence number is
//! assigned when the message is queued and reused by every retransmission.
//!
//! # Acknowledgement and reassembly
//!
//! The receiver tracks the next expected data sequence number. `ack` is the
//! highest sequence received contiguously from `1`; bit `j` of `ack_bits`
//! reports receipt of sequence `ack + 1 + j` (bit `0` is the least
//! significant bit). Whenever a data packet is accepted or recognised as a
//! duplicate/old sequence, the acknowledgement state is marked dirty and the
//! next [`ReliableConnection::poll_transmit`] emits exactly one standalone
//! ack packet and clears the dirty flag.
//!
//! Fragments are buffered by `(message_id, frag_index)` and validated
//! against the receiver's maximum fragment payload: non-final fragments must
//! be full-size, the final fragment of a multi-fragment message must be
//! non-empty, and a message may not mix different `frag_count` values.
//! Messages are delivered in `message_id` order only once every fragment of
//! every preceding message has arrived; [`ReliableConnection::on_datagram`]
//! returns the messages delivered by that call. `receive_window_packets`
//! bounds the number of buffered fragments: a new out-of-order packet that
//! would exceed the bound is dropped (not buffered, not acknowledged, no
//! state change), while the next in-order sequence is always accepted so the
//! window cannot deadlock. Dropped packets are recovered by retransmission.
//!
//! # RTT, RTO and retransmission
//!
//! When an acknowledgement confirms a sent packet for the first time and
//! that packet was never retransmitted (Karn's rule), its round-trip time
//! `now - sent_time` feeds the estimator. The first sample sets
//! `srtt = rtt` and `rttvar = rtt / 2`; later samples set
//! `srtt = (7 * srtt + rtt) / 8` and
//! `rttvar = (3 * rttvar + |srtt_old - rtt|) / 4`, and the base timeout is
//! `rto = clamp(srtt + 4 * rttvar, rto_min_ns, rto_max_ns)`. The base
//! timeout starts at `rto_initial_ns`.
//!
//! The retransmission timer of the oldest unacknowledged packet expires at
//! `sent_time + effective_rto`, where `effective_rto` is the base timeout
//! doubled once per consecutive timeout and capped at `rto_max_ns`. On
//! expiry the oldest unacknowledged packet is retransmitted, its
//! retransmit count increases and the backoff doubles. A packet may be
//! retransmitted at most `max_retransmits` times; when the timer expires for
//! a packet that already reached that limit, the connection becomes failed
//! and the call returns [`ReliableError::TooManyRetransmits`]. Any newly
//! acknowledged packet resets the backoff to zero.
//!
//! # Congestion control
//!
//! `cwnd_packets` starts at `initial_cwnd_packets` and `ssthresh_packets`
//! starts at `max_cwnd_packets`. New data is sent only while the number of
//! unacknowledged sent packets is below `min(cwnd_packets,
//! send_window_packets)`.
//!
//! * **Slow start** (`cwnd < ssthresh`): each acknowledgement that newly
//!   confirms `n` packets adds `n` to `cwnd`, capped at `max_cwnd_packets`.
//! * **Congestion avoidance** (`cwnd >= ssthresh`): newly confirmed packets
//!   accumulate in an acknowledgement credit; every time the credit reaches
//!   the current `cwnd`, `cwnd` grows by one (capped at `max_cwnd_packets`)
//!   and the credit is reduced by that `cwnd`.
//! * **Timeout**: `ssthresh = max(cwnd / 2, min_cwnd)` and
//!   `cwnd = min_cwnd`; the credit and duplicate-ack counter are cleared.
//! * **Fast retransmit**: an acknowledgement that newly confirms nothing and
//!   whose `ack` does not advance beyond the highest cumulative
//!   acknowledgement seen so far (`ack` clamped to the highest sent
//!   sequence) is a duplicate acknowledgement, provided at least one sent
//!   packet is still unacknowledged. On the third consecutive duplicate
//!   acknowledgement the sender sets `ssthresh = max(cwnd / 2, min_cwnd)`
//!   and `cwnd = ssthresh`, clears the credit and requests one fast
//!   retransmission of the oldest unacknowledged packet (emitted by the next
//!   `poll_transmit`, unless that packet was acknowledged in the meantime).
//!   The duplicate counter resets on any newly confirmed packet, on any
//!   advancing cumulative acknowledgement, and after triggering.
//!
//! # Transmission order
//!
//! [`ReliableConnection::poll_transmit`] (and [`ReliableConnection::tick`],
//! which delegates to it) returns datagrams in a fixed order:
//!
//! 1. the standalone ack packet, when the acknowledgement state is dirty;
//! 2. the pending fast retransmission, when one was requested;
//! 3. the timeout retransmission of the oldest unacknowledged packet, when
//!    its retransmission timer has expired;
//! 4. new data fragments while the congestion window and send window allow.
//!
//! With no pending event the returned vector is empty; repeated calls do not
//! retransmit anything until the retransmission timer expires again.
//!
//! # Failure, closing and atomicity
//!
//! Every fallible call is atomic: rejected input leaves the connection state
//! untouched. `send` refuses oversized messages
//! ([`ReliableError::MessageTooLarge`]) and messages that would exceed
//! `max_send_queue_bytes` ([`ReliableError::QueueFull`]); queued messages
//! are charged `max(message.len(), 1)` bytes until every fragment has been
//! acknowledged, so empty messages are bounded too. After
//! [`ReliableConnection::close`], `send` and `on_datagram` return
//! [`ReliableError::Closed`] while `poll_transmit`/`tick` return an empty
//! vector. Once the connection has failed, `send`, `poll_transmit`, `tick`
//! and `on_datagram` return [`ReliableError::TooManyRetransmits`] carrying
//! the sequence number that exhausted its retransmissions. An explicit
//! `close` takes precedence over the failed state.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

pub use crate::reliable_packet::{
    decode_packet, encode_packet, PacketKind, ReliablePacket, MAGIC, PACKET_HEADER_LEN,
    PACKET_VERSION,
};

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
const FAST_RETRANSMIT_DUP_ACKS: u32 = 3;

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

/// Snapshot of a connection's estimator, congestion and counter state.
///
/// `rto_ns` is the currently effective retransmission timeout, including the
/// exponential backoff; `srtt_ns` and `rttvar_ns` are zero until the first
/// valid round-trip sample. Counters start at zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReliableStats {
    /// Smoothed round-trip time in nanoseconds.
    pub srtt_ns: u64,
    /// Round-trip time variation in nanoseconds.
    pub rttvar_ns: u64,
    /// Effective retransmission timeout in nanoseconds.
    pub rto_ns: u64,
    /// Current congestion window in packets.
    pub cwnd_packets: u32,
    /// Current slow-start threshold in packets.
    pub ssthresh_packets: u32,
    /// Sent data packets not yet acknowledged.
    pub in_flight_packets: u32,
    /// Datagrams returned by `poll_transmit`/`tick` (acks, data,
    /// retransmissions).
    pub packets_sent: u64,
    /// Valid datagrams accepted by `on_datagram` (data and ack packets,
    /// including duplicates and packets dropped by the receive window).
    pub packets_received: u64,
    /// Data packets confirmed for the first time by a peer acknowledgement.
    pub packets_acked: u64,
    /// Data packet retransmissions (timeout and fast retransmit).
    pub retransmits: u64,
    /// Data packets ignored because their sequence was already received.
    pub duplicate_packets: u64,
    /// Messages accepted by `send`.
    pub messages_queued: u64,
    /// Messages delivered in order by `on_datagram`.
    pub messages_delivered: u64,
}

/// One queued outgoing message that still has unacknowledged fragments.
#[derive(Debug)]
struct OutgoingMessage {
    /// Message identifier assigned by `send`.
    id: u64,
    /// Complete message bytes.
    data: Vec<u8>,
    /// Number of fragments the message was split into.
    frag_count: u32,
    /// Sequence number of fragment `0`.
    base_seq: u64,
    /// Index of the next fragment that has never been transmitted.
    next_frag_to_send: u32,
    /// Number of fragments acknowledged by the peer so far.
    acked_frags: u32,
    /// Charged queue bytes (`max(data.len(), 1)`).
    charge: usize,
}

/// Record of one transmitted data packet that is not yet acknowledged.
#[derive(Clone, Copy, Debug)]
struct InFlightPacket {
    /// Message the packet's fragment belongs to.
    message_id: u64,
    /// Fragment index inside that message.
    frag_index: u32,
    /// Time of the most recent transmission in nanoseconds.
    sent_time_ns: u64,
    /// Number of retransmissions performed so far.
    retransmit_count: u32,
}

/// Fragments buffered for one incoming message that is not yet delivered.
#[derive(Debug)]
struct IncomingMessage {
    /// Fragment count announced by every fragment of this message.
    frag_count: u32,
    /// Buffered fragments keyed by fragment index.
    fragments: BTreeMap<u32, Vec<u8>>,
}

/// What to do with a validated incoming data packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DataDisposition {
    /// Store the fragment, acknowledge it and advance the receive state.
    Accept,
    /// Sequence already received: ignore the payload, acknowledge again.
    Duplicate,
    /// Out-of-order fragment beyond the receive window: drop without acking.
    DropWindow,
}

/// One endpoint of a reliable-UDP connection.
///
/// Construction requires a validated [`ReliableConfig`]; see the module
/// documentation for the complete protocol semantics, packet layout,
/// congestion control, retransmission and failure behaviour. All methods are
/// deterministic functions of the configuration, the call arguments and the
/// previous accepted calls.
#[derive(Debug)]
pub struct ReliableConnection {
    /// Validated configuration.
    config: ReliableConfig,
    /// Connection identifier both peers share.
    connection_id: u64,
    /// Set by `close`; takes precedence over the failed state.
    closed: bool,
    /// Sequence number whose retransmissions were exhausted.
    failed: Option<u64>,
    // Sender state.
    /// Queued messages ordered by identifier.
    messages: VecDeque<OutgoingMessage>,
    /// Sent data packets awaiting acknowledgement, keyed by sequence number.
    packets: BTreeMap<u64, InFlightPacket>,
    /// Next message identifier to assign.
    next_message_id: u64,
    /// Next data sequence number to assign.
    next_seq: u64,
    /// Highest data sequence number transmitted so far (zero: none).
    sent_max: u64,
    /// Charged bytes of queued, not fully acknowledged messages.
    queued_bytes: usize,
    // Estimator state.
    /// Smoothed round-trip time in nanoseconds.
    srtt_ns: u64,
    /// Round-trip time variation in nanoseconds.
    rttvar_ns: u64,
    /// Base retransmission timeout derived from RTT samples, in nanoseconds.
    base_rto_ns: u64,
    /// Number of consecutive timeout doublings applied to the base timeout.
    rto_backoff: u32,
    /// Whether at least one RTT sample has been taken.
    has_rtt_sample: bool,
    // Congestion-control state.
    /// Congestion window in packets.
    cwnd_packets: u32,
    /// Slow-start threshold in packets.
    ssthresh_packets: u32,
    /// Acknowledgements accumulated in congestion avoidance.
    ack_credit: u32,
    /// Consecutive duplicate acknowledgements observed.
    dup_ack_count: u32,
    /// Highest cumulative acknowledgement observed from the peer.
    last_ack: u64,
    /// Oldest unacknowledged sequence waiting for a fast retransmission.
    fast_retransmit_seq: Option<u64>,
    // Receiver state.
    /// Next data sequence number expected to arrive in order.
    recv_next_seq: u64,
    /// Received data sequences above the cumulative acknowledgement.
    out_of_order: BTreeSet<u64>,
    /// Partially or fully received messages awaiting in-order delivery.
    recv_messages: BTreeMap<u64, IncomingMessage>,
    /// Next message identifier to deliver.
    recv_expected_message_id: u64,
    /// Total fragments currently stored in `recv_messages`.
    buffered_fragments: usize,
    /// Whether an acknowledgement packet must be emitted.
    ack_dirty: bool,
    // Counters.
    /// Datagrams emitted by `poll_transmit`/`tick`.
    packets_sent: u64,
    /// Valid datagrams accepted by `on_datagram`.
    packets_received: u64,
    /// Data packets newly acknowledged.
    packets_acked: u64,
    /// Data packet retransmissions.
    retransmits: u64,
    /// Duplicate data packets ignored.
    duplicate_packets: u64,
    /// Messages accepted by `send`.
    messages_queued: u64,
    /// Messages delivered by `on_datagram`.
    messages_delivered: u64,
}

impl ReliableConnection {
    /// Creates a connection with the given validated configuration and
    /// connection identifier.
    ///
    /// The congestion window starts at `initial_cwnd_packets`, the slow-start
    /// threshold at `max_cwnd_packets` and the retransmission timeout at
    /// `rto_initial_ns`. `now_ns` fixes the time origin supplied by the
    /// caller; no timer is armed until data is actually transmitted, so the
    /// timestamps passed to later calls are taken as given (only differences
    /// between them are used).
    pub fn new(
        config: ReliableConfig,
        connection_id: u64,
        now_ns: u64,
    ) -> Result<Self, ReliableError> {
        config.validate()?;
        let _ = now_ns;
        Ok(Self {
            base_rto_ns: config.rto_initial_ns,
            cwnd_packets: config.initial_cwnd_packets,
            ssthresh_packets: config.max_cwnd_packets,
            connection_id,
            config,
            closed: false,
            failed: None,
            messages: VecDeque::new(),
            packets: BTreeMap::new(),
            next_message_id: 1,
            next_seq: 1,
            sent_max: 0,
            queued_bytes: 0,
            srtt_ns: 0,
            rttvar_ns: 0,
            rto_backoff: 0,
            has_rtt_sample: false,
            ack_credit: 0,
            dup_ack_count: 0,
            last_ack: 0,
            fast_retransmit_seq: None,
            recv_next_seq: 1,
            out_of_order: BTreeSet::new(),
            recv_messages: BTreeMap::new(),
            recv_expected_message_id: 1,
            buffered_fragments: 0,
            ack_dirty: false,
            packets_sent: 0,
            packets_received: 0,
            packets_acked: 0,
            retransmits: 0,
            duplicate_packets: 0,
            messages_queued: 0,
            messages_delivered: 0,
        })
    }

    /// Returns the connection identifier shared by both peers.
    pub fn connection_id(&self) -> u64 {
        self.connection_id
    }

    /// Returns the validated configuration.
    pub fn config(&self) -> &ReliableConfig {
        &self.config
    }

    /// Returns whether the connection failed because a packet exhausted
    /// `max_retransmits`.
    pub fn is_failed(&self) -> bool {
        self.failed.is_some()
    }

    /// Returns whether `close` was called on this connection.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Closes the connection.
    ///
    /// Afterwards `send` and `on_datagram` return [`ReliableError::Closed`],
    /// while `poll_transmit` and `tick` return an empty vector. Statistics
    /// remain readable.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Returns a snapshot of estimator, congestion and counter state.
    pub fn stats(&self) -> ReliableStats {
        ReliableStats {
            srtt_ns: self.srtt_ns,
            rttvar_ns: self.rttvar_ns,
            rto_ns: self.effective_rto_ns(),
            cwnd_packets: self.cwnd_packets,
            ssthresh_packets: self.ssthresh_packets,
            in_flight_packets: self.packets.len() as u32,
            packets_sent: self.packets_sent,
            packets_received: self.packets_received,
            packets_acked: self.packets_acked,
            retransmits: self.retransmits,
            duplicate_packets: self.duplicate_packets,
            messages_queued: self.messages_queued,
            messages_delivered: self.messages_delivered,
        }
    }

    /// Queues a message for reliable, in-order delivery to the peer.
    ///
    /// Empty messages are allowed and become one zero-length fragment. A
    /// message longer than `max_fragment_payload` is split into fragments of
    /// exactly that size (the last one may be shorter); each fragment gets
    /// the next packet sequence number starting at `1`. Message identifiers
    /// start at `1` and increase by one per accepted message.
    ///
    /// # Errors
    ///
    /// * [`ReliableError::Closed`] after `close`;
    /// * [`ReliableError::TooManyRetransmits`] after the connection failed;
    /// * [`ReliableError::MessageTooLarge`] when `message.len()` exceeds
    ///   `max_message_bytes`;
    /// * [`ReliableError::QueueFull`] when adding `max(message.len(), 1)`
    ///   charged bytes would exceed `max_send_queue_bytes`.
    ///
    /// Every error is returned without changing any connection state.
    pub fn send(&mut self, message: &[u8]) -> Result<MessageId, ReliableError> {
        if self.closed {
            return Err(ReliableError::Closed);
        }
        if let Some(seq) = self.failed {
            return Err(ReliableError::TooManyRetransmits { seq });
        }
        if message.len() > self.config.max_message_bytes {
            return Err(ReliableError::MessageTooLarge {
                bytes: message.len(),
                max: self.config.max_message_bytes,
            });
        }
        let charge = message.len().max(1);
        if self.queued_bytes.saturating_add(charge) > self.config.max_send_queue_bytes {
            return Err(ReliableError::QueueFull {
                requested: charge,
                queued: self.queued_bytes,
                limit: self.config.max_send_queue_bytes,
            });
        }
        let max_fragment = self.config.max_fragment_payload();
        let frag_count = if message.is_empty() {
            1
        } else {
            let count = message.len().div_ceil(max_fragment);
            u32::try_from(count).map_err(|_| ReliableError::MessageTooLarge {
                bytes: message.len(),
                max: self.config.max_message_bytes,
            })?
        };
        let id = self.next_message_id;
        let base_seq = self.next_seq;
        self.next_message_id += 1;
        self.next_seq += u64::from(frag_count);
        self.messages.push_back(OutgoingMessage {
            id,
            data: message.to_vec(),
            frag_count,
            base_seq,
            next_frag_to_send: 0,
            acked_frags: 0,
            charge,
        });
        self.queued_bytes += charge;
        self.messages_queued += 1;
        Ok(MessageId(id))
    }

    /// Emits the datagrams that should be sent at `now_ns`.
    ///
    /// Datagrams are returned in the fixed order documented at the module
    /// level: standalone ack packet, pending fast retransmission, timeout
    /// retransmission of the oldest unacknowledged packet, then new data
    /// fragments while the effective window allows. Each returned datagram
    /// is at most `max_datagram_bytes` long. An empty vector means no event
    /// is pending; repeating the call without new input or an expired timer
    /// sends nothing.
    ///
    /// # Errors
    ///
    /// * [`ReliableError::TooManyRetransmits`] when a retransmission would
    ///   exceed `max_retransmits`; the connection becomes failed. After
    ///   `close`, an empty vector is returned instead.
    pub fn poll_transmit(&mut self, now_ns: u64) -> Result<Vec<Vec<u8>>, ReliableError> {
        if self.closed {
            return Ok(Vec::new());
        }
        if let Some(seq) = self.failed {
            return Err(ReliableError::TooManyRetransmits { seq });
        }
        let mut out = Vec::new();

        // 1. Standalone acknowledgement packet.
        if self.ack_dirty {
            let packet = self.build_ack_packet();
            let bytes = encode_packet(&packet)?;
            out.push(bytes);
            self.ack_dirty = false;
            self.packets_sent += 1;
        }

        // 2. Fast retransmit requested by duplicate acknowledgements.
        if let Some(seq) = self.fast_retransmit_seq.take() {
            if let Some(record) = self.packets.get(&seq).copied() {
                if record.retransmit_count >= self.config.max_retransmits {
                    self.failed = Some(seq);
                    return Err(ReliableError::TooManyRetransmits { seq });
                }
                let datagram = self.data_datagram_for_seq(seq)?;
                if let Some(live) = self.packets.get_mut(&seq) {
                    live.retransmit_count += 1;
                    live.sent_time_ns = now_ns;
                }
                out.push(datagram);
                self.packets_sent += 1;
                self.retransmits += 1;
            }
        }

        // 3. Retransmission timeout of the oldest unacknowledged packet.
        if let Some((oldest_seq, oldest)) = self.oldest_unacked() {
            let deadline = oldest.sent_time_ns.saturating_add(self.effective_rto_ns());
            if now_ns >= deadline {
                if oldest.retransmit_count >= self.config.max_retransmits {
                    self.failed = Some(oldest_seq);
                    return Err(ReliableError::TooManyRetransmits { seq: oldest_seq });
                }
                let min_cwnd = self.config.min_cwnd_packets;
                self.ssthresh_packets = (self.cwnd_packets / 2).max(min_cwnd);
                self.cwnd_packets = min_cwnd;
                self.ack_credit = 0;
                self.dup_ack_count = 0;
                let datagram = self.data_datagram_for_seq(oldest_seq)?;
                if let Some(live) = self.packets.get_mut(&oldest_seq) {
                    live.retransmit_count += 1;
                    live.sent_time_ns = now_ns;
                }
                self.rto_backoff = self.rto_backoff.saturating_add(1);
                out.push(datagram);
                self.packets_sent += 1;
                self.retransmits += 1;
            }
        }

        // 4. New data fragments while the effective window allows.
        let effective_window = self.cwnd_packets.min(self.config.send_window_packets);
        while (self.packets.len() as u32) < effective_window {
            let Some((seq, message_id, frag_index, _frag_count)) = self.next_unsent_fragment()
            else {
                break;
            };
            let datagram = self.data_datagram(seq, message_id, frag_index)?;
            self.packets.insert(
                seq,
                InFlightPacket {
                    message_id,
                    frag_index,
                    sent_time_ns: now_ns,
                    retransmit_count: 0,
                },
            );
            self.sent_max = self.sent_max.max(seq);
            out.push(datagram);
            self.packets_sent += 1;
        }

        Ok(out)
    }

    /// Alias for [`ReliableConnection::poll_transmit`], intended for driving
    /// the connection from a periodic tick with the current time.
    pub fn tick(&mut self, now_ns: u64) -> Result<Vec<Vec<u8>>, ReliableError> {
        self.poll_transmit(now_ns)
    }

    /// Processes one received datagram and returns the messages delivered by
    /// this call, in order.
    ///
    /// The datagram is decoded and validated before any state changes:
    /// malformed packets ([`ReliableError::InvalidPacket`]), datagrams longer
    /// than `max_datagram_bytes` and packets for another connection
    /// ([`ReliableError::WrongConnection`]) leave the connection untouched.
    /// Fragment boundaries are checked against the local maximum fragment
    /// payload, and a fragment whose `frag_count` disagrees with previously
    /// buffered fragments of the same message is rejected.
    ///
    /// Accepted acknowledgements mark every sent packet they cover as
    /// acknowledged, feed RTT samples for newly acknowledged packets that
    /// were never retransmitted, update the congestion window and count
    /// duplicate acknowledgements for fast retransmit. Accepted data packets
    /// are acknowledged by the next `poll_transmit` call; duplicate or old
    /// sequences are ignored (but marked dirty for a repeated ack), and new
    /// out-of-order fragments beyond `receive_window_packets` are dropped
    /// without acknowledgement. Complete messages are delivered only in
    /// consecutive `message_id` order once every fragment is present.
    ///
    /// # Errors
    ///
    /// * [`ReliableError::Closed`] after `close`;
    /// * [`ReliableError::TooManyRetransmits`] after the connection failed;
    /// * [`ReliableError::InvalidPacket`] for malformed or inconsistent
    ///   input;
    /// * [`ReliableError::WrongConnection`] when `connection_id` differs.
    pub fn on_datagram(
        &mut self,
        bytes: &[u8],
        now_ns: u64,
    ) -> Result<Vec<Vec<u8>>, ReliableError> {
        if self.closed {
            return Err(ReliableError::Closed);
        }
        if let Some(seq) = self.failed {
            return Err(ReliableError::TooManyRetransmits { seq });
        }
        if bytes.len() > self.config.max_datagram_bytes {
            return Err(ReliableError::InvalidPacket(format!(
                "datagram of {} bytes exceeds max_datagram_bytes {}",
                bytes.len(),
                self.config.max_datagram_bytes
            )));
        }
        let packet = decode_packet(bytes)?;
        if packet.connection_id != self.connection_id {
            return Err(ReliableError::WrongConnection {
                expected: self.connection_id,
                found: packet.connection_id,
            });
        }
        let disposition = match packet.kind {
            PacketKind::Data => Some(self.validate_data_packet(&packet)?),
            PacketKind::Ack => None,
        };

        // Validation succeeded; from here on the packet may change state.
        self.packets_received += 1;
        let carries_ack = match packet.kind {
            PacketKind::Ack => true,
            PacketKind::Data => packet.ack != 0 || packet.ack_bits != 0,
        };
        if carries_ack {
            self.process_ack(packet.ack, packet.ack_bits, now_ns);
        }
        let mut delivered = Vec::new();
        if let Some(disposition) = disposition {
            match disposition {
                DataDisposition::Duplicate => {
                    self.duplicate_packets += 1;
                    self.ack_dirty = true;
                }
                DataDisposition::DropWindow => {}
                DataDisposition::Accept => {
                    self.accept_data_packet(&packet, &mut delivered);
                }
            }
        }
        Ok(delivered)
    }

    /// Effective retransmission timeout including the exponential backoff.
    fn effective_rto_ns(&self) -> u64 {
        let shifted = if self.rto_backoff >= 63 {
            u64::MAX
        } else {
            self.base_rto_ns.saturating_mul(1u64 << self.rto_backoff)
        };
        shifted.clamp(self.config.rto_min_ns, self.config.rto_max_ns)
    }

    /// Feeds one round-trip sample into the estimator and recomputes the
    /// base timeout.
    fn update_rtt(&mut self, sample_ns: u64) {
        if self.has_rtt_sample {
            let old_srtt = self.srtt_ns;
            let new_srtt = ((7 * u128::from(old_srtt) + u128::from(sample_ns)) / 8) as u64;
            let delta = u128::from(old_srtt.abs_diff(sample_ns));
            let new_rttvar = ((3 * u128::from(self.rttvar_ns) + delta) / 4) as u64;
            self.srtt_ns = new_srtt;
            self.rttvar_ns = new_rttvar;
        } else {
            self.srtt_ns = sample_ns;
            self.rttvar_ns = sample_ns / 2;
            self.has_rtt_sample = true;
        }
        let raw = u128::from(self.srtt_ns) + 4 * u128::from(self.rttvar_ns);
        let raw = u64::try_from(raw).unwrap_or(u64::MAX);
        self.base_rto_ns = raw.clamp(self.config.rto_min_ns, self.config.rto_max_ns);
    }

    /// Applies slow-start or congestion-avoidance growth for `newly_acked`
    /// newly confirmed packets.
    fn grow_cwnd(&mut self, newly_acked: u32) {
        let max_cwnd = self.config.max_cwnd_packets;
        if self.cwnd_packets < self.ssthresh_packets {
            self.cwnd_packets = self.cwnd_packets.saturating_add(newly_acked).min(max_cwnd);
        } else if self.cwnd_packets < max_cwnd {
            self.ack_credit = self.ack_credit.saturating_add(newly_acked);
            while self.ack_credit >= self.cwnd_packets && self.cwnd_packets < max_cwnd {
                self.ack_credit -= self.cwnd_packets;
                self.cwnd_packets += 1;
            }
            if self.cwnd_packets >= max_cwnd {
                self.ack_credit = 0;
            }
        }
    }

    /// Builds the standalone acknowledgement packet for the current receive
    /// state.
    fn build_ack_packet(&self) -> ReliablePacket {
        let ack = self.recv_next_seq.saturating_sub(1);
        let mut ack_bits = 0u64;
        for bit in 0..64u32 {
            let Some(seq) = ack
                .checked_add(1)
                .and_then(|value| value.checked_add(u64::from(bit)))
            else {
                continue;
            };
            if self.out_of_order.contains(&seq) {
                ack_bits |= 1u64 << bit;
            }
        }
        ReliablePacket {
            connection_id: self.connection_id,
            kind: PacketKind::Ack,
            seq: 0,
            ack,
            ack_bits,
            message_id: 0,
            frag_index: 0,
            frag_count: 0,
            payload: Vec::new(),
        }
    }

    /// Returns the lowest-sequence unacknowledged packet, if any.
    fn oldest_unacked(&self) -> Option<(u64, InFlightPacket)> {
        self.packets
            .iter()
            .next()
            .map(|(&seq, record)| (seq, *record))
    }

    /// Advances a message past its next never-transmitted fragment and
    /// returns `(seq, message_id, frag_index, frag_count)`.
    fn next_unsent_fragment(&mut self) -> Option<(u64, u64, u32, u32)> {
        let message = self
            .messages
            .iter_mut()
            .find(|message| message.next_frag_to_send < message.frag_count)?;
        let frag_index = message.next_frag_to_send;
        message.next_frag_to_send += 1;
        let seq = message.base_seq + u64::from(frag_index);
        Some((seq, message.id, frag_index, message.frag_count))
    }

    /// Encodes one data fragment of a queued message.
    fn data_datagram(
        &self,
        seq: u64,
        message_id: u64,
        frag_index: u32,
    ) -> Result<Vec<u8>, ReliableError> {
        let message = self
            .messages
            .iter()
            .find(|message| message.id == message_id)
            .ok_or_else(|| {
                ReliableError::InvalidPacket(format!(
                    "internal error: queued message {message_id} is missing"
                ))
            })?;
        let max_fragment = self.config.max_fragment_payload();
        let offset = (frag_index as usize).saturating_mul(max_fragment);
        let start = offset.min(message.data.len());
        let end = start.saturating_add(max_fragment).min(message.data.len());
        let payload = message.data[start..end].to_vec();
        let packet = ReliablePacket {
            connection_id: self.connection_id,
            kind: PacketKind::Data,
            seq,
            ack: 0,
            ack_bits: 0,
            message_id,
            frag_index,
            frag_count: message.frag_count,
            payload,
        };
        encode_packet(&packet)
    }

    /// Encodes a retransmission for an unacknowledged in-flight packet.
    fn data_datagram_for_seq(&self, seq: u64) -> Result<Vec<u8>, ReliableError> {
        let record = self.packets.get(&seq).ok_or_else(|| {
            ReliableError::InvalidPacket(format!(
                "internal error: in-flight packet {seq} is missing"
            ))
        })?;
        self.data_datagram(seq, record.message_id, record.frag_index)
    }

    /// Validates a decoded data packet against the local configuration and
    /// receive state and classifies it, without mutating any state.
    fn validate_data_packet(
        &self,
        packet: &ReliablePacket,
    ) -> Result<DataDisposition, ReliableError> {
        let max_fragment = self.config.max_fragment_payload();
        let len = packet.payload.len();
        if len > max_fragment {
            return Err(ReliableError::InvalidPacket(format!(
                "fragment payload of {len} bytes exceeds maximum {max_fragment}"
            )));
        }
        if packet.frag_index + 1 < packet.frag_count {
            if len != max_fragment {
                return Err(ReliableError::InvalidPacket(format!(
                    "non-final fragment {} of message {} carries {len} bytes (must be {max_fragment})",
                    packet.frag_index, packet.message_id
                )));
            }
        } else if packet.frag_count > 1 && len == 0 {
            return Err(ReliableError::InvalidPacket(format!(
                "final fragment {} of multi-fragment message {} is empty",
                packet.frag_index, packet.message_id
            )));
        }
        if let Some(existing) = self.recv_messages.get(&packet.message_id) {
            if existing.frag_count != packet.frag_count {
                return Err(ReliableError::InvalidPacket(format!(
                    "message {} mixes frag_count {} and {}",
                    packet.message_id, existing.frag_count, packet.frag_count
                )));
            }
        }
        let duplicate = packet.seq < self.recv_next_seq || self.out_of_order.contains(&packet.seq);
        if duplicate {
            return Ok(DataDisposition::Duplicate);
        }
        if packet.message_id < self.recv_expected_message_id {
            return Err(ReliableError::InvalidPacket(format!(
                "message {} was already delivered",
                packet.message_id
            )));
        }
        if packet.seq > self.recv_next_seq
            && self.buffered_fragments >= self.config.receive_window_packets as usize
        {
            return Ok(DataDisposition::DropWindow);
        }
        Ok(DataDisposition::Accept)
    }

    /// Stores a validated new fragment, advances acknowledgement state and
    /// delivers every message that became ready in order.
    fn accept_data_packet(&mut self, packet: &ReliablePacket, delivered: &mut Vec<Vec<u8>>) {
        self.mark_seq_received(packet.seq);
        let entry = self
            .recv_messages
            .entry(packet.message_id)
            .or_insert_with(|| IncomingMessage {
                frag_count: packet.frag_count,
                fragments: BTreeMap::new(),
            });
        if let std::collections::btree_map::Entry::Vacant(slot) =
            entry.fragments.entry(packet.frag_index)
        {
            slot.insert(packet.payload.clone());
            self.buffered_fragments += 1;
        }
        self.ack_dirty = true;
        self.deliver_ready(delivered);
    }

    /// Records a new data sequence number as received and advances the
    /// contiguous expectation across any buffered out-of-order sequences.
    fn mark_seq_received(&mut self, seq: u64) {
        if seq == self.recv_next_seq {
            self.recv_next_seq = self.recv_next_seq.saturating_add(1);
            while self.out_of_order.remove(&self.recv_next_seq) {
                self.recv_next_seq = self.recv_next_seq.saturating_add(1);
            }
        } else if seq > self.recv_next_seq {
            self.out_of_order.insert(seq);
        }
    }

    /// Removes and returns every complete message at the head of the
    /// expected `message_id` order.
    fn deliver_ready(&mut self, delivered: &mut Vec<Vec<u8>>) {
        loop {
            let ready = match self.recv_messages.get(&self.recv_expected_message_id) {
                Some(message) => message.fragments.len() == message.frag_count as usize,
                None => false,
            };
            if !ready {
                break;
            }
            let Some(message) = self.recv_messages.remove(&self.recv_expected_message_id) else {
                break;
            };
            self.buffered_fragments -= message.fragments.len();
            let mut data = Vec::new();
            for index in 0..message.frag_count {
                if let Some(fragment) = message.fragments.get(&index) {
                    data.extend_from_slice(fragment);
                }
            }
            self.recv_expected_message_id += 1;
            self.messages_delivered += 1;
            delivered.push(data);
        }
    }

    /// Applies peer acknowledgement information to sent packets, the RTT
    /// estimator, the congestion window and duplicate-ack tracking.
    fn process_ack(&mut self, ack: u64, ack_bits: u64, now_ns: u64) {
        if self.sent_max == 0 {
            return;
        }
        let ack_effective = ack.min(self.sent_max);
        let mut newly_acked: Vec<u64> = Vec::new();
        for &seq in self.packets.range(..=ack_effective).map(|(seq, _)| seq) {
            newly_acked.push(seq);
        }
        for bit in 0..64u32 {
            if (ack_bits >> bit) & 1 == 0 {
                continue;
            }
            let Some(seq) = ack
                .checked_add(1)
                .and_then(|value| value.checked_add(u64::from(bit)))
            else {
                continue;
            };
            if seq <= self.sent_max && self.packets.contains_key(&seq) {
                newly_acked.push(seq);
            }
        }

        if newly_acked.is_empty() {
            if ack_effective == self.last_ack && !self.packets.is_empty() {
                self.dup_ack_count = self.dup_ack_count.saturating_add(1);
                if self.dup_ack_count >= FAST_RETRANSMIT_DUP_ACKS {
                    self.dup_ack_count = 0;
                    if self.fast_retransmit_seq.is_none() {
                        if let Some(&oldest_seq) = self.packets.keys().next() {
                            let min_cwnd = self.config.min_cwnd_packets;
                            self.ssthresh_packets = (self.cwnd_packets / 2).max(min_cwnd);
                            self.cwnd_packets = self.ssthresh_packets;
                            self.ack_credit = 0;
                            self.fast_retransmit_seq = Some(oldest_seq);
                        }
                    }
                }
            } else if ack_effective > self.last_ack {
                self.last_ack = ack_effective;
                self.dup_ack_count = 0;
            }
            return;
        }

        // Newly acknowledged packets, processed in ascending sequence order.
        self.dup_ack_count = 0;
        self.rto_backoff = 0;
        let mut confirmed: u32 = 0;
        for seq in newly_acked {
            let Some(record) = self.packets.remove(&seq) else {
                continue;
            };
            self.packets_acked += 1;
            confirmed += 1;
            if record.retransmit_count == 0 {
                let sample = now_ns.saturating_sub(record.sent_time_ns);
                self.update_rtt(sample);
            }
            self.acknowledge_message_fragment(record.message_id);
        }
        self.last_ack = self.last_ack.max(ack_effective);
        if confirmed > 0 {
            self.grow_cwnd(confirmed);
        }
    }

    /// Marks one fragment of an outgoing message acknowledged and releases
    /// the message's queue charge once every fragment is acknowledged.
    fn acknowledge_message_fragment(&mut self, message_id: u64) {
        let Some(index) = self.messages.iter().position(|m| m.id == message_id) else {
            return;
        };
        let Some(message) = self.messages.get_mut(index) else {
            return;
        };
        message.acked_frags += 1;
        let complete = message.acked_frags == message.frag_count;
        if complete {
            if let Some(removed) = self.messages.remove(index) {
                self.queued_bytes = self.queued_bytes.saturating_sub(removed.charge);
            }
        }
    }
}
