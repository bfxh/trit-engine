//! `ReliableConnection`: RTT / RTO, congestion window and ack packet building.
//!
//! Split out of `reliable.rs` in round 107; same code, own module.

use super::*;

impl ReliableConnection {
    /// Effective retransmission timeout including the exponential backoff.
    pub(super) fn effective_rto_ns(&self) -> u64 {
        let shifted = if self.rto_backoff >= 63 {
            u64::MAX
        } else {
            self.base_rto_ns.saturating_mul(1u64 << self.rto_backoff)
        };
        shifted.clamp(self.config.rto_min_ns, self.config.rto_max_ns)
    }

    /// Feeds one round-trip sample into the estimator and recomputes the
    /// base timeout.
    pub(super) fn update_rtt(&mut self, sample_ns: u64) {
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
    pub(super) fn grow_cwnd(&mut self, newly_acked: u32) {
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
    pub(super) fn build_ack_packet(&self) -> ReliablePacket {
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
}
