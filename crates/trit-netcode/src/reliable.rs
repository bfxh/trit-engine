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

mod config;
mod conn_ack;
mod conn_api;
mod conn_cc;
mod conn_data;
mod conn_io;
mod types;

use self::config::*;
pub use self::config::{
    MessageId, ReliableConfig, ReliableError, DEFAULT_INITIAL_CWND_PACKETS,
    DEFAULT_MAX_CWND_PACKETS, DEFAULT_MAX_DATAGRAM_BYTES, DEFAULT_MAX_MESSAGE_BYTES,
    DEFAULT_MAX_RETRANSMITS, DEFAULT_MAX_SEND_QUEUE_BYTES, DEFAULT_MIN_CWND_PACKETS,
    DEFAULT_RECEIVE_WINDOW_PACKETS, DEFAULT_RTO_INITIAL_NS, DEFAULT_RTO_MAX_NS, DEFAULT_RTO_MIN_NS,
    DEFAULT_SEND_WINDOW_PACKETS, MAX_DATAGRAM_BYTES, MAX_MESSAGE_BYTES_LIMIT, MIN_DATAGRAM_BYTES,
};
pub use self::types::ReliableStats;
use self::types::*;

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
