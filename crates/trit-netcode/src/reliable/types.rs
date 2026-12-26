//! Reliable-transport stats and packet/message bookkeeping records.
//!
//! Split out of `reliable.rs` in round 107; same code, own module.

use super::*;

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
pub(super) struct OutgoingMessage {
    /// Message identifier assigned by `send`.
    pub(super) id: u64,
    /// Complete message bytes.
    pub(super) data: Vec<u8>,
    /// Number of fragments the message was split into.
    pub(super) frag_count: u32,
    /// Sequence number of fragment `0`.
    pub(super) base_seq: u64,
    /// Index of the next fragment that has never been transmitted.
    pub(super) next_frag_to_send: u32,
    /// Number of fragments acknowledged by the peer so far.
    pub(super) acked_frags: u32,
    /// Charged queue bytes (`max(data.len(), 1)`).
    pub(super) charge: usize,
}

/// Record of one transmitted data packet that is not yet acknowledged.
#[derive(Clone, Copy, Debug)]
pub(super) struct InFlightPacket {
    /// Message the packet's fragment belongs to.
    pub(super) message_id: u64,
    /// Fragment index inside that message.
    pub(super) frag_index: u32,
    /// Time of the most recent transmission in nanoseconds.
    pub(super) sent_time_ns: u64,
    /// Number of retransmissions performed so far.
    pub(super) retransmit_count: u32,
}

/// Fragments buffered for one incoming message that is not yet delivered.
#[derive(Debug)]
pub(super) struct IncomingMessage {
    /// Fragment count announced by every fragment of this message.
    pub(super) frag_count: u32,
    /// Buffered fragments keyed by fragment index.
    pub(super) fragments: BTreeMap<u32, Vec<u8>>,
}

/// What to do with a validated incoming data packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DataDisposition {
    /// Store the fragment, acknowledge it and advance the receive state.
    Accept,
    /// Sequence already received: ignore the payload, acknowledge again.
    Duplicate,
    /// Out-of-order fragment beyond the receive window: drop without acking.
    DropWindow,
}
