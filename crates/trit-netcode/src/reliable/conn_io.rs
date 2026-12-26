//! `ReliableConnection`: send queue, transmit polling, tick and datagram intake.
//!
//! Split out of `reliable.rs` in round 107; same code, own module.

use super::*;

impl ReliableConnection {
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
}
