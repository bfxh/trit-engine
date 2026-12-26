//! `ReliableConnection`: ack processing and message-fragment acknowledgement.
//!
//! Split out of `reliable.rs` in round 107; same code, own module.

use super::*;

impl ReliableConnection {
    /// Applies peer acknowledgement information to sent packets, the RTT
    /// estimator, the congestion window and duplicate-ack tracking.
    pub(super) fn process_ack(&mut self, ack: u64, ack_bits: u64, now_ns: u64) {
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
    pub(super) fn acknowledge_message_fragment(&mut self, message_id: u64) {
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
