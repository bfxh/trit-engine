//! `ReliableConnection`: data fragment sending, validation, intake and delivery.
//!
//! Split out of `reliable.rs` in round 107; same code, own module.

use super::*;

impl ReliableConnection {
    /// Returns the lowest-sequence unacknowledged packet, if any.
    pub(super) fn oldest_unacked(&self) -> Option<(u64, InFlightPacket)> {
        self.packets
            .iter()
            .next()
            .map(|(&seq, record)| (seq, *record))
    }

    /// Advances a message past its next never-transmitted fragment and
    /// returns `(seq, message_id, frag_index, frag_count)`.
    pub(super) fn next_unsent_fragment(&mut self) -> Option<(u64, u64, u32, u32)> {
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
    pub(super) fn data_datagram(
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
    pub(super) fn data_datagram_for_seq(&self, seq: u64) -> Result<Vec<u8>, ReliableError> {
        let record = self.packets.get(&seq).ok_or_else(|| {
            ReliableError::InvalidPacket(format!(
                "internal error: in-flight packet {seq} is missing"
            ))
        })?;
        self.data_datagram(seq, record.message_id, record.frag_index)
    }

    /// Validates a decoded data packet against the local configuration and
    /// receive state and classifies it, without mutating any state.
    pub(super) fn validate_data_packet(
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
    pub(super) fn accept_data_packet(
        &mut self,
        packet: &ReliablePacket,
        delivered: &mut Vec<Vec<u8>>,
    ) {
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
    pub(super) fn mark_seq_received(&mut self, seq: u64) {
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
    pub(super) fn deliver_ready(&mut self, delivered: &mut Vec<Vec<u8>>) {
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
}
