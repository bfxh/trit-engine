//! `ReliableConnection`: construction, config and lifecycle accessors.
//!
//! Split out of `reliable.rs` in round 107; same code, own module.

use super::*;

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
}
