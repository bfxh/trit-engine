//! Integration tests for the reliable-UDP transport.
//!
//! Every test is a deterministic in-memory simulation: there are no sockets
//! and no threads, and time is supplied explicitly in nanoseconds.

use trit_netcode::reliable::{
    decode_packet, encode_packet, PacketKind, ReliablePacket, MAGIC, PACKET_HEADER_LEN,
    PACKET_VERSION,
};
use trit_netcode::{MessageId, ReliableConfig, ReliableConnection, ReliableError, ReliableStats};

const CONN_ID: u64 = 7;

struct Harness {
    a: ReliableConnection,
    b: ReliableConnection,
    delivered_at_a: Vec<Vec<u8>>,
    delivered_at_b: Vec<Vec<u8>>,
}

impl Harness {
    fn new(config: ReliableConfig) -> Self {
        Self {
            a: ReliableConnection::new(config, CONN_ID, 0).expect("create a"),
            b: ReliableConnection::new(config, CONN_ID, 0).expect("create b"),
            delivered_at_a: Vec::new(),
            delivered_at_b: Vec::new(),
        }
    }

    fn send_a(&mut self, message: &[u8]) -> Result<MessageId, ReliableError> {
        self.a.send(message)
    }

    fn send_b(&mut self, message: &[u8]) -> Result<MessageId, ReliableError> {
        self.b.send(message)
    }

    fn poll_a(&mut self, now_ns: u64) -> Vec<Vec<u8>> {
        self.a.poll_transmit(now_ns).expect("poll a")
    }

    fn poll_b(&mut self, now_ns: u64) -> Vec<Vec<u8>> {
        self.b.poll_transmit(now_ns).expect("poll b")
    }

    fn feed_b(&mut self, datagram: &[u8], now_ns: u64) -> Result<Vec<Vec<u8>>, ReliableError> {
        let delivered = self.b.on_datagram(datagram, now_ns)?;
        self.delivered_at_b.extend(delivered.clone());
        Ok(delivered)
    }

    fn feed_a(&mut self, datagram: &[u8], now_ns: u64) -> Result<Vec<Vec<u8>>, ReliableError> {
        let delivered = self.a.on_datagram(datagram, now_ns)?;
        self.delivered_at_a.extend(delivered.clone());
        Ok(delivered)
    }

    /// Polls both ends and delivers every emitted datagram to the peer at
    /// the same timestamp until a full iteration emits nothing.
    fn settle(&mut self, now_ns: u64) {
        for _ in 0..10_000 {
            let mut progressed = false;
            let datagrams = self.poll_a(now_ns);
            progressed |= !datagrams.is_empty();
            for datagram in &datagrams {
                let _ = self.feed_b(datagram, now_ns).expect("b receives");
            }
            let datagrams = self.poll_b(now_ns);
            progressed |= !datagrams.is_empty();
            for datagram in &datagrams {
                let _ = self.feed_a(datagram, now_ns).expect("a receives");
            }
            if !progressed {
                return;
            }
        }
        panic!("connection pair did not settle");
    }
}

fn harness(config: ReliableConfig) -> Harness {
    Harness::new(config)
}

#[test]
fn config_defaults_bounds_and_relationships_are_validated() {
    let defaults = ReliableConfig::default();
    assert_eq!(defaults.validate(), Ok(()));
    assert_eq!(defaults.max_datagram_bytes, 1200);
    assert_eq!(defaults.max_message_bytes, 1024 * 1024);
    assert_eq!(defaults.initial_cwnd_packets, 8);
    assert_eq!(defaults.min_cwnd_packets, 2);
    assert_eq!(defaults.max_cwnd_packets, 64);
    assert_eq!(defaults.send_window_packets, 64);
    assert_eq!(defaults.rto_initial_ns, 200_000_000);
    assert_eq!(defaults.rto_min_ns, 50_000_000);
    assert_eq!(defaults.rto_max_ns, 2_000_000_000);
    assert_eq!(defaults.max_retransmits, 8);
    assert_eq!(defaults.receive_window_packets, 128);
    assert_eq!(defaults.max_send_queue_bytes, 4 * 1024 * 1024);
    assert_eq!(PACKET_HEADER_LEN, 62);
    assert_eq!(defaults.max_fragment_payload(), 1200 - 62);

    // Smallest and largest accepted configurations.
    let smallest = ReliableConfig {
        max_datagram_bytes: 128,
        max_message_bytes: 1,
        initial_cwnd_packets: 1,
        min_cwnd_packets: 1,
        max_cwnd_packets: 1,
        send_window_packets: 1,
        rto_initial_ns: 1,
        rto_min_ns: 1,
        rto_max_ns: 1,
        max_retransmits: 0,
        receive_window_packets: 1,
        max_send_queue_bytes: 1,
    };
    assert_eq!(smallest.validate(), Ok(()));
    let largest = ReliableConfig {
        max_datagram_bytes: 65_507,
        max_message_bytes: 16 * 1024 * 1024,
        initial_cwnd_packets: 4,
        min_cwnd_packets: 4,
        max_cwnd_packets: 4,
        send_window_packets: 1000,
        rto_initial_ns: 500,
        rto_min_ns: 500,
        rto_max_ns: 500,
        max_retransmits: u32::MAX,
        receive_window_packets: 1000,
        max_send_queue_bytes: 16 * 1024 * 1024,
    };
    assert_eq!(largest.validate(), Ok(()));

    let invalid_cases: Vec<(ReliableConfig, &str)> = vec![
        (
            ReliableConfig {
                max_datagram_bytes: 127,
                ..defaults
            },
            "max_datagram_bytes",
        ),
        (
            ReliableConfig {
                max_datagram_bytes: 65_508,
                ..defaults
            },
            "max_datagram_bytes",
        ),
        (
            ReliableConfig {
                max_message_bytes: 0,
                ..defaults
            },
            "max_message_bytes",
        ),
        (
            ReliableConfig {
                max_message_bytes: 16 * 1024 * 1024 + 1,
                ..defaults
            },
            "max_message_bytes",
        ),
        (
            ReliableConfig {
                min_cwnd_packets: 0,
                ..defaults
            },
            "min_cwnd_packets",
        ),
        (
            ReliableConfig {
                min_cwnd_packets: 4,
                initial_cwnd_packets: 3,
                ..defaults
            },
            "initial_cwnd_packets",
        ),
        (
            ReliableConfig {
                initial_cwnd_packets: 9,
                max_cwnd_packets: 8,
                ..defaults
            },
            "initial_cwnd_packets",
        ),
        (
            ReliableConfig {
                send_window_packets: 0,
                ..defaults
            },
            "send_window_packets",
        ),
        (
            ReliableConfig {
                receive_window_packets: 0,
                ..defaults
            },
            "receive_window_packets",
        ),
        (
            ReliableConfig {
                rto_min_ns: 0,
                ..defaults
            },
            "rto_min_ns",
        ),
        (
            ReliableConfig {
                rto_min_ns: 100,
                rto_initial_ns: 50,
                rto_max_ns: 1000,
                ..defaults
            },
            "rto_initial_ns",
        ),
        (
            ReliableConfig {
                rto_initial_ns: 200,
                rto_max_ns: 100,
                rto_min_ns: 50,
                ..defaults
            },
            "rto_initial_ns",
        ),
        (
            ReliableConfig {
                max_send_queue_bytes: 0,
                ..defaults
            },
            "max_send_queue_bytes",
        ),
    ];
    for (bad, needle) in invalid_cases {
        match bad.validate() {
            Err(ReliableError::InvalidConfig(message)) => {
                assert!(
                    message.contains(needle),
                    "{message:?} should mention {needle:?}"
                );
            }
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
        let err = ReliableConnection::new(bad, CONN_ID, 0).expect_err("new must reject config");
        assert!(matches!(err, ReliableError::InvalidConfig(_)));
        assert!(!err.to_string().is_empty());
    }
    assert_eq!(
        ReliableConnection::new(defaults, CONN_ID, 0)
            .expect("valid config")
            .connection_id(),
        CONN_ID
    );
}

#[test]
fn single_message_roundtrip_and_ack_clears_in_flight() {
    let mut h = harness(ReliableConfig::default());
    let id = h.send_a(b"hello reliable world").expect("send");
    assert_eq!(id, MessageId(1));
    assert_eq!(id.get(), 1);
    assert_eq!(id.to_string(), "1");

    let initial = h.a.stats();
    assert_eq!(initial.cwnd_packets, 8);
    assert_eq!(initial.ssthresh_packets, 64);
    assert_eq!(initial.in_flight_packets, 0);
    assert_eq!(initial.rto_ns, 200_000_000);
    assert_eq!(initial.srtt_ns, 0);
    assert_eq!(initial.rttvar_ns, 0);

    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 1);
    let raw = &datagrams[0];
    assert!(raw.len() <= 1200);
    assert_eq!(&raw[0..8], &MAGIC);
    assert_eq!(raw[8], PACKET_VERSION);
    assert_eq!(raw[9], 0x01);
    let packet = decode_packet(raw).expect("decode data");
    assert_eq!(packet.kind, PacketKind::Data);
    assert_eq!(packet.connection_id, CONN_ID);
    assert_eq!(packet.seq, 1);
    assert_eq!(packet.ack, 0);
    assert_eq!(packet.ack_bits, 0);
    assert_eq!(packet.message_id, 1);
    assert_eq!(packet.frag_index, 0);
    assert_eq!(packet.frag_count, 1);
    assert_eq!(packet.payload, b"hello reliable world");
    assert_eq!(raw.len(), PACKET_HEADER_LEN + packet.payload.len());
    assert_eq!(h.a.stats().in_flight_packets, 1);
    assert_eq!(h.a.stats().packets_sent, 1);
    // Repeated calls without new events send nothing.
    assert!(h.poll_a(1).is_empty());

    let delivered = h.feed_b(raw, 10).expect("b receives");
    assert_eq!(delivered, vec![b"hello reliable world".to_vec()]);
    let b_stats = h.b.stats();
    assert_eq!(b_stats.packets_received, 1);
    assert_eq!(b_stats.messages_delivered, 1);
    assert_eq!(b_stats.in_flight_packets, 0);

    // The receiver emits exactly one ack packet and clears the dirty flag.
    let acks = h.poll_b(20);
    assert_eq!(acks.len(), 1);
    let ack_raw = &acks[0];
    assert_eq!(ack_raw[9], 0x02);
    let ack = decode_packet(ack_raw).expect("decode ack");
    assert_eq!(ack.kind, PacketKind::Ack);
    assert_eq!(ack.seq, 0);
    assert_eq!(ack.ack, 1);
    assert_eq!(ack.ack_bits, 0);
    assert_eq!(ack.message_id, 0);
    assert_eq!(ack.frag_index, 0);
    assert_eq!(ack.frag_count, 0);
    assert!(ack.payload.is_empty());
    assert!(h.poll_b(21).is_empty());

    let delivered = h.feed_a(ack_raw, 30).expect("a receives ack");
    assert!(delivered.is_empty());
    let stats = h.a.stats();
    assert_eq!(stats.in_flight_packets, 0);
    assert_eq!(stats.packets_acked, 1);
    assert_eq!(stats.packets_received, 1);
    assert_eq!(stats.srtt_ns, 30);
    assert_eq!(stats.rttvar_ns, 15);
    assert_eq!(stats.rto_ns, 50_000_000); // 90 ns clamped to rto_min
    assert_eq!(stats.cwnd_packets, 9); // slow start: 8 + 1
    assert!(h.poll_a(40).is_empty());
}

#[test]
fn multiple_messages_bidirectional_in_order() {
    let mut h = harness(ReliableConfig::default());
    let a_messages: Vec<Vec<u8>> = (0..5).map(|i| format!("alpha-{i}").into_bytes()).collect();
    let b_messages: Vec<Vec<u8>> = (0..3).map(|i| vec![i as u8; 10]).collect();
    for (index, message) in a_messages.iter().enumerate() {
        assert_eq!(h.send_a(message), Ok(MessageId(index as u64 + 1)));
    }
    for (index, message) in b_messages.iter().enumerate() {
        assert_eq!(h.send_b(message), Ok(MessageId(index as u64 + 1)));
    }

    let from_a = h.poll_a(0);
    let from_b = h.poll_b(0);
    assert_eq!(from_a.len(), 5);
    assert_eq!(from_b.len(), 3);

    let mut delivered_at_b = Vec::new();
    for datagram in &from_a {
        delivered_at_b.extend(h.feed_b(datagram, 100).expect("b receives"));
    }
    assert_eq!(delivered_at_b, a_messages);
    let mut delivered_at_a = Vec::new();
    for datagram in &from_b {
        delivered_at_a.extend(h.feed_a(datagram, 100).expect("a receives"));
    }
    assert_eq!(delivered_at_a, b_messages);

    h.settle(200);
    let stats_a = h.a.stats();
    let stats_b = h.b.stats();
    assert_eq!(stats_a.in_flight_packets, 0);
    assert_eq!(stats_b.in_flight_packets, 0);
    assert_eq!(stats_a.packets_acked, 5);
    assert_eq!(stats_b.packets_acked, 3);
    assert_eq!(stats_a.messages_queued, 5);
    assert_eq!(stats_a.messages_delivered, 3);
    assert_eq!(stats_b.messages_queued, 3);
    assert_eq!(stats_b.messages_delivered, 5);
    assert_eq!(h.delivered_at_b, a_messages);
    assert_eq!(h.delivered_at_a, b_messages);
}

#[test]
fn empty_message_is_one_zero_length_fragment() {
    let mut h = harness(ReliableConfig::default());
    let id = h.send_a(&[]).expect("send empty");
    assert_eq!(id, MessageId(1));
    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 1);
    let packet = decode_packet(&datagrams[0]).expect("decode");
    assert_eq!(packet.kind, PacketKind::Data);
    assert_eq!(packet.seq, 1);
    assert_eq!(packet.message_id, 1);
    assert_eq!(packet.frag_count, 1);
    assert_eq!(packet.frag_index, 0);
    assert!(packet.payload.is_empty());
    assert_eq!(datagrams[0].len(), PACKET_HEADER_LEN);

    let delivered = h.feed_b(&datagrams[0], 0).expect("deliver");
    assert_eq!(delivered, vec![Vec::<u8>::new()]);
    assert_eq!(h.b.stats().messages_delivered, 1);
    let acks = h.poll_b(0);
    assert_eq!(acks.len(), 1);
    let ack = decode_packet(&acks[0]).expect("decode ack");
    assert_eq!(ack.kind, PacketKind::Ack);
    assert_eq!(ack.ack, 1);
    h.feed_a(&acks[0], 0).expect("a receives ack");
    assert_eq!(h.a.stats().in_flight_packets, 0);
    assert_eq!(h.a.stats().packets_acked, 1);
}

#[test]
fn fragmentation_boundaries_and_datagram_limit() {
    let config = ReliableConfig {
        max_datagram_bytes: 256,
        ..ReliableConfig::default()
    };
    let max_fragment = config.max_fragment_payload();
    assert_eq!(max_fragment, 256 - PACKET_HEADER_LEN);
    assert_eq!(max_fragment, 194);

    let cases: [(usize, u32); 8] = [
        (0, 1),
        (1, 1),
        (max_fragment - 1, 1),
        (max_fragment, 1),
        (max_fragment + 1, 2),
        (2 * max_fragment, 2),
        (2 * max_fragment + 1, 3),
        (5 * max_fragment, 5),
    ];
    for (case_index, (len, expected_fragments)) in cases.into_iter().enumerate() {
        let mut h = harness(config);
        let message: Vec<u8> = (0..len)
            .map(|i| ((i * 31 + case_index * 7) % 256) as u8)
            .collect();
        h.send_a(&message).expect("send");
        let datagrams = h.poll_a(0);
        assert_eq!(
            datagrams.len(),
            expected_fragments as usize,
            "message of {len} bytes"
        );
        let mut delivered = Vec::new();
        for (fragment_index, datagram) in datagrams.iter().enumerate() {
            assert!(datagram.len() <= config.max_datagram_bytes);
            let packet = decode_packet(datagram).expect("decode fragment");
            assert_eq!(packet.kind, PacketKind::Data);
            assert_eq!(packet.message_id, 1);
            assert_eq!(packet.frag_count, expected_fragments);
            assert_eq!(packet.frag_index, fragment_index as u32);
            assert_eq!(packet.seq, fragment_index as u64 + 1);
            assert_eq!(packet.payload.len(), datagram.len() - PACKET_HEADER_LEN);
            if fragment_index + 1 < expected_fragments as usize {
                assert_eq!(packet.payload.len(), max_fragment);
            }
            delivered.extend(h.feed_b(datagram, 0).expect("deliver fragment"));
        }
        assert_eq!(delivered, vec![message], "roundtrip for {len} bytes");
        h.settle(1);
        assert_eq!(h.a.stats().in_flight_packets, 0);
    }
}

#[test]
fn large_message_fragments_reassemble_out_of_order_and_duplicates_ignored() {
    let config = ReliableConfig {
        max_datagram_bytes: 200,
        ..ReliableConfig::default()
    };
    let max_fragment = config.max_fragment_payload();
    assert_eq!(max_fragment, 138);
    let mut h = harness(config);
    let message: Vec<u8> = (0..(max_fragment * 5 + 17))
        .map(|i| (i % 251) as u8)
        .collect();
    h.send_a(&message).expect("send");
    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 6);

    // Deliver in the order 3, 0, 5, 1, 4, 2: fragment 2 arrives last.
    let order = [3usize, 0, 5, 1, 4, 2];
    let mut delivered = Vec::new();
    for &index in &order {
        let out = h.feed_b(&datagrams[index], 10).expect("deliver");
        if index != 2 {
            assert!(out.is_empty());
        }
        delivered.extend(out);
    }
    assert_eq!(delivered, vec![message]);
    assert_eq!(h.b.stats().messages_delivered, 1);

    // Re-delivering the final fragment (old sequence) is ignored.
    let again = h.feed_b(&datagrams[2], 11).expect("duplicate");
    assert!(again.is_empty());
    assert_eq!(h.b.stats().duplicate_packets, 1);
    assert_eq!(h.b.stats().messages_delivered, 1);

    // The receiver acknowledged all six sequences cumulatively.
    let acks = h.poll_b(20);
    assert_eq!(acks.len(), 1);
    let ack = decode_packet(&acks[0]).expect("decode ack");
    assert_eq!(ack.kind, PacketKind::Ack);
    assert_eq!(ack.ack, 6);
    assert_eq!(ack.ack_bits, 0);
    h.feed_a(&acks[0], 30).expect("ack received");
    let stats = h.a.stats();
    assert_eq!(stats.in_flight_packets, 0);
    assert_eq!(stats.packets_acked, 6);
    assert_eq!(stats.messages_queued, 1);
    assert!(h.poll_a(40).is_empty());
}

#[test]
fn messages_are_delivered_in_message_id_order() {
    let mut h = harness(ReliableConfig::default());
    h.send_a(b"first message").expect("send 1");
    h.send_a(b"second").expect("send 2");
    h.send_a(b"third").expect("send 3");
    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 3);

    // Messages 2 and 3 arrive before message 1; nothing may be delivered.
    assert!(h.feed_b(&datagrams[1], 5).expect("msg 2").is_empty());
    assert!(h.feed_b(&datagrams[2], 5).expect("msg 3").is_empty());
    assert_eq!(h.b.stats().messages_delivered, 0);

    // The ack reports the gap: ack = 0, bits for sequences 2 and 3.
    let partial = h.poll_b(5);
    assert_eq!(partial.len(), 1);
    let partial_ack = decode_packet(&partial[0]).expect("decode partial ack");
    assert_eq!(partial_ack.kind, PacketKind::Ack);
    assert_eq!(partial_ack.ack, 0);
    assert_eq!(partial_ack.ack_bits, 0b110);

    // Message 1 completes the gap: all three are delivered in order.
    let delivered = h.feed_b(&datagrams[0], 6).expect("msg 1");
    assert_eq!(
        delivered,
        vec![
            b"first message".to_vec(),
            b"second".to_vec(),
            b"third".to_vec()
        ]
    );
    assert_eq!(h.b.stats().messages_delivered, 3);
    let acks = h.poll_b(7);
    assert_eq!(acks.len(), 1);
    let final_ack = decode_packet(&acks[0]).expect("decode ack");
    assert_eq!(final_ack.ack, 3);
    assert_eq!(final_ack.ack_bits, 0);
}

#[test]
fn single_lost_packet_is_retransmitted_by_rto() {
    let mut h = harness(ReliableConfig::default());
    h.send_a(b"one").expect("send 1");
    h.send_a(b"two").expect("send 2");
    h.send_a(b"three").expect("send 3");
    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 3);

    // Drop packet 1; packets 2 and 3 arrive with a 10 ms delay.
    assert!(h
        .feed_b(&datagrams[1], 10_000_000)
        .expect("pkt 2")
        .is_empty());
    assert!(h
        .feed_b(&datagrams[2], 10_000_000)
        .expect("pkt 3")
        .is_empty());
    let acks = h.poll_b(10_000_000);
    assert_eq!(acks.len(), 1);
    let ack = decode_packet(&acks[0]).expect("decode ack");
    assert_eq!(ack.kind, PacketKind::Ack);
    assert_eq!(ack.ack, 0);
    assert_eq!(ack.ack_bits, 0b110);
    h.feed_a(&acks[0], 10_000_000).expect("ack received");

    let mid = h.a.stats();
    assert_eq!(mid.in_flight_packets, 1);
    assert_eq!(mid.packets_acked, 2);
    assert_eq!(mid.cwnd_packets, 10); // 8 + 2 slow start
    assert_eq!(mid.srtt_ns, 10_000_000);
    assert_eq!(mid.rto_ns, 50_000_000); // 30 ms clamped to rto_min
                                        // Oldest unacknowledged packet (seq 1, sent at 0) expires at 50 ms.
    assert!(h.poll_a(49_999_999).is_empty());
    let retransmissions = h.poll_a(50_000_000);
    assert_eq!(retransmissions.len(), 1);
    assert_eq!(retransmissions[0], datagrams[0]);
    let retransmitted = decode_packet(&retransmissions[0]).expect("decode retransmit");
    assert_eq!(retransmitted.kind, PacketKind::Data);
    assert_eq!(retransmitted.seq, 1);
    assert_eq!(retransmitted.message_id, 1);
    assert_eq!(retransmitted.payload, b"one");
    let after_timeout = h.a.stats();
    assert_eq!(after_timeout.retransmits, 1);
    assert_eq!(after_timeout.in_flight_packets, 1);
    assert_eq!(after_timeout.cwnd_packets, 2); // reduced to min_cwnd
    assert_eq!(after_timeout.ssthresh_packets, 5); // max(10 / 2, 2)
    assert_eq!(after_timeout.rto_ns, 100_000_000); // backed off from 50 ms
                                                   // Backoff does not fire again immediately.
    assert!(h.poll_a(50_000_001).is_empty());

    // Delivering the retransmission releases all three messages in order.
    let delivered = h.feed_b(&retransmissions[0], 60_000_000).expect("deliver");
    assert_eq!(
        delivered,
        vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
    );
    let acks = h.poll_b(60_000_000);
    assert_eq!(acks.len(), 1);
    h.feed_a(&acks[0], 60_000_000).expect("ack received");
    let end = h.a.stats();
    assert_eq!(end.in_flight_packets, 0);
    assert_eq!(end.packets_acked, 3);
    assert_eq!(end.srtt_ns, 10_000_000); // Karn: retransmitted packet not sampled
    assert_eq!(end.rto_ns, 50_000_000); // backoff reset to base timeout
    assert_eq!(end.cwnd_packets, 3); // 2 + 1 slow start
}

#[test]
fn repeated_loss_fails_with_too_many_retransmits() {
    let config = ReliableConfig {
        max_retransmits: 2,
        rto_initial_ns: 100_000_000,
        rto_min_ns: 100_000_000,
        rto_max_ns: 200_000_000,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);
    h.send_a(b"lost").expect("send");
    let first = h.poll_a(0);
    assert_eq!(first.len(), 1);
    assert_eq!(h.a.stats().rto_ns, 100_000_000);

    // Every datagram is dropped. First timeout at 100 ms -> retransmit #1.
    assert!(h.poll_a(99_999_999).is_empty());
    let t1 = 100_000_000;
    let r1 = h.poll_a(t1);
    assert_eq!(r1, first);
    assert_eq!(h.a.stats().retransmits, 1);
    assert_eq!(h.a.stats().rto_ns, 200_000_000);

    // Backoff reached rto_max = 200 ms: next expiry at t1 + 200 ms.
    assert!(h.poll_a(t1 + 199_999_999).is_empty());
    let t2 = t1 + 200_000_000;
    let r2 = h.poll_a(t2);
    assert_eq!(r2, first);
    assert_eq!(h.a.stats().retransmits, 2);
    assert_eq!(h.a.stats().rto_ns, 200_000_000);
    assert!(!h.a.is_failed());

    // Third expiry would exceed max_retransmits = 2.
    let t3 = t2 + 200_000_000;
    assert!(h.poll_a(t3 - 1).is_empty());
    assert_eq!(
        h.a.poll_transmit(t3).unwrap_err(),
        ReliableError::TooManyRetransmits { seq: 1 }
    );
    assert!(h.a.is_failed());
    assert_eq!(h.a.stats().retransmits, 2);
    assert_eq!(h.a.stats().packets_sent, 3);

    // After failure every entry point reports the failure.
    assert_eq!(
        h.a.send(b"more").unwrap_err(),
        ReliableError::TooManyRetransmits { seq: 1 }
    );
    assert_eq!(
        h.a.poll_transmit(t3 + 1).unwrap_err(),
        ReliableError::TooManyRetransmits { seq: 1 }
    );
    assert_eq!(
        h.a.tick(t3 + 2).unwrap_err(),
        ReliableError::TooManyRetransmits { seq: 1 }
    );
    assert_eq!(
        h.a.on_datagram(&first[0], t3 + 3).unwrap_err(),
        ReliableError::TooManyRetransmits { seq: 1 }
    );
    assert!(!h.a.is_closed());

    // An explicit close takes precedence over the failed state.
    h.a.close();
    assert!(h.a.is_closed());
    assert!(h.a.is_failed());
    assert_eq!(h.a.send(b"closed").unwrap_err(), ReliableError::Closed);
    assert!(h.a.poll_transmit(t3 + 4).expect("closed poll").is_empty());
}

#[test]
fn lost_ack_causes_duplicate_data_but_no_duplicate_delivery() {
    let mut h = harness(ReliableConfig::default());
    h.send_a(b"deliver once").expect("send");
    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 1);
    let delivered = h.feed_b(&datagrams[0], 1_000_000).expect("deliver");
    assert_eq!(delivered, vec![b"deliver once".to_vec()]);

    // The receiver generates an ack, but the network drops it.
    let acks = h.poll_b(1_000_000);
    assert_eq!(acks.len(), 1);

    // No RTT sample was taken, so the initial 200 ms timeout applies.
    assert!(h.poll_a(199_999_999).is_empty());
    let retransmitted = h.poll_a(200_000_000);
    assert_eq!(retransmitted.len(), 1);
    assert_eq!(retransmitted[0], datagrams[0]);
    assert_eq!(h.a.stats().retransmits, 1);
    assert_eq!(h.a.stats().rto_ns, 400_000_000); // backoff doubled

    // The duplicate data packet is ignored: no second delivery, ack re-dirtied.
    let again = h.feed_b(&retransmitted[0], 200_000_000).expect("dup");
    assert!(again.is_empty());
    assert_eq!(h.b.stats().duplicate_packets, 1);
    assert_eq!(h.b.stats().packets_received, 2);
    assert_eq!(h.b.stats().messages_delivered, 1);
    let re_acks = h.poll_b(200_000_000);
    assert_eq!(re_acks.len(), 1);
    let ack = decode_packet(&re_acks[0]).expect("decode ack");
    assert_eq!(ack.kind, PacketKind::Ack);
    assert_eq!(ack.ack, 1);

    // The re-ack clears the retransmitted packet; Karn skipped its RTT sample.
    let out = h.feed_a(&re_acks[0], 200_000_000).expect("ack");
    assert!(out.is_empty());
    let stats = h.a.stats();
    assert_eq!(stats.in_flight_packets, 0);
    assert_eq!(stats.packets_acked, 1);
    assert_eq!(stats.srtt_ns, 0);
    assert_eq!(stats.rttvar_ns, 0);
    assert_eq!(stats.rto_ns, 200_000_000); // base timeout, backoff reset
    assert_eq!(h.b.stats().messages_delivered, 1);
    assert!(h.poll_a(200_000_001).is_empty());

    // A fresh, never-retransmitted packet produces an RTT sample again.
    h.send_a(b"fresh").expect("send fresh");
    let fresh = h.poll_a(300_000_000);
    assert_eq!(fresh.len(), 1);
    assert_eq!(decode_packet(&fresh[0]).expect("decode").seq, 2);
    assert_eq!(
        h.feed_b(&fresh[0], 310_000_000).expect("deliver"),
        vec![b"fresh".to_vec()]
    );
    let fresh_acks = h.poll_b(310_000_000);
    assert_eq!(fresh_acks.len(), 1);
    h.feed_a(&fresh_acks[0], 320_000_000).expect("ack");
    let resumed = h.a.stats();
    assert_eq!(resumed.srtt_ns, 20_000_000);
    assert_eq!(resumed.rttvar_ns, 10_000_000);
    assert_eq!(resumed.rto_ns, 60_000_000); // 20 ms + 4 * 10 ms
    assert_eq!(resumed.in_flight_packets, 0);
}

#[test]
fn three_duplicate_acks_trigger_fast_retransmit_and_reduce_window() {
    let mut h = harness(ReliableConfig::default());
    for i in 0..4u8 {
        h.send_a(&[b'm', b'0' + i]).expect("send");
    }
    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 4);
    assert_eq!(h.a.stats().cwnd_packets, 8);

    // Packet 1 is lost; packets 2, 3 and 4 arrive.
    for datagram in &datagrams[1..] {
        assert!(h.feed_b(datagram, 1_000_000).expect("deliver").is_empty());
    }
    let acks = h.poll_b(1_000_000);
    assert_eq!(acks.len(), 1);
    let ack = decode_packet(&acks[0]).expect("decode ack");
    assert_eq!(ack.kind, PacketKind::Ack);
    assert_eq!(ack.ack, 0);
    assert_eq!(ack.ack_bits, 0b1110);

    // First arrival of the SACK acknowledges packets 2..=4 (slow start +3).
    h.feed_a(&acks[0], 1_000_000).expect("ack");
    let after_sack = h.a.stats();
    assert_eq!(after_sack.packets_acked, 3);
    assert_eq!(after_sack.in_flight_packets, 1);
    assert_eq!(after_sack.cwnd_packets, 11);
    assert_eq!(after_sack.ssthresh_packets, 64);

    // Network duplicates of the same ack: two are not enough.
    h.feed_a(&acks[0], 2_000_000).expect("dup 1");
    h.feed_a(&acks[0], 2_000_000).expect("dup 2");
    assert_eq!(h.a.stats().cwnd_packets, 11);
    assert_eq!(h.a.stats().retransmits, 0);
    assert!(h.poll_a(2_000_000).is_empty());

    // The third duplicate triggers fast retransmit:
    // ssthresh = max(11 / 2, 2) = 5 and cwnd = ssthresh.
    h.feed_a(&acks[0], 3_000_000).expect("dup 3");
    let reduced = h.a.stats();
    assert_eq!(reduced.cwnd_packets, 5);
    assert_eq!(reduced.ssthresh_packets, 5);
    assert_eq!(reduced.in_flight_packets, 1);
    assert_eq!(reduced.retransmits, 0); // emitted by the next poll

    let fast = h.poll_a(3_000_000);
    assert_eq!(fast.len(), 1);
    let packet = decode_packet(&fast[0]).expect("decode fast retransmit");
    assert_eq!(packet.kind, PacketKind::Data);
    assert_eq!(packet.seq, 1);
    assert_eq!(packet.message_id, 1);
    assert_eq!(packet.payload, b"m0");
    let stats = h.a.stats();
    assert_eq!(stats.retransmits, 1);
    assert_eq!(stats.packets_sent, 5); // 4 original + 1 fast retransmit
                                       // Only one fast retransmission per trigger.
    assert!(h.poll_a(3_000_001).is_empty());

    // Delivering the retransmission releases messages 1..4 in order.
    let delivered = h.feed_b(&fast[0], 4_000_000).expect("deliver");
    assert_eq!(
        delivered,
        vec![
            b"m0".to_vec(),
            b"m1".to_vec(),
            b"m2".to_vec(),
            b"m3".to_vec()
        ]
    );
    let final_acks = h.poll_b(4_000_000);
    assert_eq!(final_acks.len(), 1);
    let final_ack = decode_packet(&final_acks[0]).expect("decode ack");
    assert_eq!(final_ack.ack, 4);
    h.feed_a(&final_acks[0], 4_000_000).expect("ack");
    let end = h.a.stats();
    assert_eq!(end.in_flight_packets, 0);
    assert_eq!(end.packets_acked, 4);
    assert_eq!(end.messages_queued, 4);
}

#[test]
fn duplicate_ack_counter_resets_on_new_sack_progress() {
    let mut h = harness(ReliableConfig::default());
    for i in 0..6u8 {
        h.send_a(&[b'a' + i]).expect("send");
    }
    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 6);

    // Packet 1 is lost; packet 2 arrives -> ack(0, bit 1).
    h.feed_b(&datagrams[1], 1_000_000).expect("deliver 2");
    let ack1 = h.poll_b(1_000_000);
    assert_eq!(ack1.len(), 1);
    let decoded1 = decode_packet(&ack1[0]).expect("decode");
    assert_eq!(decoded1.ack, 0);
    assert_eq!(decoded1.ack_bits, 0b10);
    h.feed_a(&ack1[0], 1_000_000).expect("ack 1");
    assert_eq!(h.a.stats().packets_acked, 1);
    assert_eq!(h.a.stats().cwnd_packets, 9);

    // Two duplicate acks: counter is at two, no fast retransmit yet.
    h.feed_a(&ack1[0], 1_100_000).expect("dup 1");
    h.feed_a(&ack1[0], 1_100_000).expect("dup 2");

    // Packet 3 arrives -> ack(0, bits 1 and 2) newly acknowledges seq 3,
    // which resets the duplicate counter.
    h.feed_b(&datagrams[2], 2_000_000).expect("deliver 3");
    let ack2 = h.poll_b(2_000_000);
    assert_eq!(ack2.len(), 1);
    let decoded2 = decode_packet(&ack2[0]).expect("decode");
    assert_eq!(decoded2.ack, 0);
    assert_eq!(decoded2.ack_bits, 0b110);
    h.feed_a(&ack2[0], 2_000_000).expect("ack 2");
    let progressed = h.a.stats();
    assert_eq!(progressed.packets_acked, 2);
    assert_eq!(progressed.cwnd_packets, 10);
    assert_eq!(progressed.ssthresh_packets, 64);

    // Two more duplicates still do not trigger.
    h.feed_a(&ack2[0], 2_100_000).expect("dup 1");
    h.feed_a(&ack2[0], 2_100_000).expect("dup 2");
    assert_eq!(h.a.stats().cwnd_packets, 10);
    assert_eq!(h.a.stats().ssthresh_packets, 64);
    assert!(h.poll_a(2_100_000).is_empty());

    // The third consecutive duplicate triggers fast retransmit of seq 1.
    h.feed_a(&ack2[0], 2_200_000).expect("dup 3");
    let reduced = h.a.stats();
    assert_eq!(reduced.ssthresh_packets, 5);
    assert_eq!(reduced.cwnd_packets, 5);
    let fast = h.poll_a(2_200_000);
    assert_eq!(fast.len(), 1);
    let packet = decode_packet(&fast[0]).expect("decode fast retransmit");
    assert_eq!(packet.kind, PacketKind::Data);
    assert_eq!(packet.seq, 1);
    assert_eq!(packet.payload, b"a");
    assert_eq!(h.a.stats().retransmits, 1);
}

#[test]
fn rtt_samples_update_estimator_and_clamp_rto() {
    let mut h = harness(ReliableConfig::default());

    // First sample: 100 ms -> srtt = 100 ms, rttvar = 50 ms, rto = 300 ms.
    h.send_a(b"first").expect("send 1");
    let d1 = h.poll_a(0);
    assert_eq!(d1.len(), 1);
    assert_eq!(
        h.feed_b(&d1[0], 100_000_000).expect("deliver 1"),
        vec![b"first".to_vec()]
    );
    let ack1 = h.poll_b(100_000_000);
    assert_eq!(ack1.len(), 1);
    h.feed_a(&ack1[0], 100_000_000).expect("ack 1");
    let s1 = h.a.stats();
    assert_eq!(s1.srtt_ns, 100_000_000);
    assert_eq!(s1.rttvar_ns, 50_000_000);
    assert_eq!(s1.rto_ns, 300_000_000);

    // Second sample: 200 ms -> srtt = 112.5 ms, rttvar = 62.5 ms,
    // rto = 362.5 ms.
    h.send_a(b"second").expect("send 2");
    let d2 = h.poll_a(1_000_000_000);
    assert_eq!(d2.len(), 1);
    assert_eq!(
        h.feed_b(&d2[0], 1_200_000_000).expect("deliver 2"),
        vec![b"second".to_vec()]
    );
    let ack2 = h.poll_b(1_200_000_000);
    assert_eq!(ack2.len(), 1);
    h.feed_a(&ack2[0], 1_200_000_000).expect("ack 2");
    let s2 = h.a.stats();
    assert_eq!(s2.srtt_ns, 112_500_000);
    assert_eq!(s2.rttvar_ns, 62_500_000);
    assert_eq!(s2.rto_ns, 362_500_000);

    // Huge sample: the computed timeout clamps to rto_max.
    h.send_a(b"third").expect("send 3");
    let d3 = h.poll_a(2_000_000_000);
    assert_eq!(d3.len(), 1);
    assert_eq!(
        h.feed_b(&d3[0], 2_000_000_000).expect("deliver 3"),
        vec![b"third".to_vec()]
    );
    let ack3 = h.poll_b(2_000_000_000);
    assert_eq!(ack3.len(), 1);
    h.feed_a(&ack3[0], 12_000_000_000).expect("ack 3");
    let s3 = h.a.stats();
    assert_eq!(s3.srtt_ns, 1_348_437_500);
    assert_eq!(s3.rttvar_ns, 2_518_750_000);
    assert_eq!(s3.rto_ns, 2_000_000_000);

    // Tiny sample on a fresh connection clamps rto to rto_min.
    let mut h2 = harness(ReliableConfig::default());
    h2.send_a(b"small").expect("send small");
    let d = h2.poll_a(0);
    assert_eq!(d.len(), 1);
    h2.feed_b(&d[0], 1_000_000).expect("deliver small");
    let ack = h2.poll_b(1_000_000);
    assert_eq!(ack.len(), 1);
    h2.feed_a(&ack[0], 1_000_000).expect("ack small");
    let small = h2.a.stats();
    assert_eq!(small.srtt_ns, 1_000_000);
    assert_eq!(small.rttvar_ns, 500_000);
    assert_eq!(small.rto_ns, 50_000_000);
}

#[test]
fn slow_start_grows_cwnd_to_max_and_respects_window() {
    let config = ReliableConfig {
        initial_cwnd_packets: 4,
        min_cwnd_packets: 2,
        max_cwnd_packets: 16,
        send_window_packets: 64,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);
    let total = 40usize;
    for i in 0..total {
        h.send_a(&[i as u8]).expect("send");
    }

    let mut delivered: Vec<Vec<u8>> = Vec::new();
    let mut now = 0u64;
    let mut rounds = 0usize;
    loop {
        now += 1_000_000;
        let datagrams = h.poll_a(now);
        let stats = h.a.stats();
        assert!(stats.cwnd_packets >= config.min_cwnd_packets);
        assert!(stats.cwnd_packets <= config.max_cwnd_packets);
        assert!(stats.in_flight_packets <= stats.cwnd_packets.min(config.send_window_packets));
        if datagrams.is_empty() && stats.in_flight_packets == 0 {
            break;
        }
        for datagram in &datagrams {
            delivered.extend(h.feed_b(datagram, now).expect("deliver"));
        }
        let acks = h.poll_b(now);
        for ack in &acks {
            h.feed_a(ack, now).expect("ack");
        }
        rounds += 1;
        assert!(rounds < 100, "slow-start loop did not finish");
    }

    let expected: Vec<Vec<u8>> = (0..total).map(|i| vec![i as u8]).collect();
    assert_eq!(delivered, expected);
    let stats_a = h.a.stats();
    assert_eq!(stats_a.cwnd_packets, 16);
    assert_eq!(stats_a.ssthresh_packets, 16);
    assert_eq!(stats_a.in_flight_packets, 0);
    assert_eq!(stats_a.packets_acked, total as u64);
    assert_eq!(h.b.stats().messages_delivered, total as u64);
}

#[test]
fn send_window_limits_in_flight_packets() {
    let config = ReliableConfig {
        send_window_packets: 3,
        initial_cwnd_packets: 8,
        min_cwnd_packets: 2,
        max_cwnd_packets: 64,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);
    for i in 0..10u8 {
        h.send_a(&[i]).expect("send");
    }
    let first = h.poll_a(0);
    assert_eq!(first.len(), 3);
    assert_eq!(h.a.stats().in_flight_packets, 3);

    // Acknowledge two packets: cwnd grows, but the window still caps
    // in-flight packets at three.
    assert_eq!(
        h.feed_b(&first[0], 1_000_000).expect("msg 0"),
        vec![vec![0u8]]
    );
    assert_eq!(
        h.feed_b(&first[1], 1_000_000).expect("msg 1"),
        vec![vec![1u8]]
    );
    let acks = h.poll_b(1_000_000);
    assert_eq!(acks.len(), 1);
    h.feed_a(&acks[0], 1_000_000).expect("ack");
    let mid = h.a.stats();
    assert_eq!(mid.in_flight_packets, 1);
    assert_eq!(mid.cwnd_packets, 10); // 8 + 2 slow start

    let next = h.poll_a(2_000_000);
    assert_eq!(next.len(), 2); // window 3 minus 1 still in flight
    assert_eq!(h.a.stats().in_flight_packets, 3);
    assert_eq!(decode_packet(&next[0]).expect("decode").seq, 4);
    assert_eq!(decode_packet(&next[1]).expect("decode").seq, 5);

    // Remaining fragments flow once earlier ones are acknowledged.
    assert_eq!(
        h.feed_b(&first[2], 2_000_000).expect("msg 2"),
        vec![vec![2u8]]
    );
    for datagram in &next {
        assert_eq!(h.feed_b(datagram, 2_000_000).expect("msg").len(), 1);
    }
    h.settle(2_000_000);
    let expected: Vec<Vec<u8>> = (0..10u8).map(|i| vec![i]).collect();
    assert_eq!(h.delivered_at_b, expected);
    let end = h.a.stats();
    assert_eq!(end.in_flight_packets, 0);
    assert_eq!(end.messages_queued, 10);
    assert_eq!(h.b.stats().messages_delivered, 10);
}

#[test]
fn congestion_avoidance_adds_one_packet_per_window_after_loss() {
    let config = ReliableConfig {
        initial_cwnd_packets: 8,
        min_cwnd_packets: 2,
        max_cwnd_packets: 32,
        send_window_packets: 64,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);
    for i in 0..40u8 {
        h.send_a(&[i]).expect("send");
    }
    let first = h.poll_a(0);
    assert_eq!(first.len(), 8);

    // Packet 1 is lost; packets 2..=8 arrive and are SACKed.
    for datagram in &first[1..] {
        assert!(h.feed_b(datagram, 1_000_000).expect("deliver").is_empty());
    }
    let ack = h.poll_b(1_000_000);
    assert_eq!(ack.len(), 1);
    let decoded = decode_packet(&ack[0]).expect("decode ack");
    assert_eq!(decoded.kind, PacketKind::Ack);
    assert_eq!(decoded.ack, 0);
    assert_eq!(decoded.ack_bits, 0b1111_1110);
    h.feed_a(&ack[0], 1_000_000).expect("ack");
    let sacked = h.a.stats();
    assert_eq!(sacked.packets_acked, 7);
    assert_eq!(sacked.cwnd_packets, 15); // 8 + 7 slow start
    assert_eq!(sacked.ssthresh_packets, 32);

    // Three duplicate acks trigger fast retransmit and halve the window.
    h.feed_a(&ack[0], 1_100_000).expect("dup 1");
    h.feed_a(&ack[0], 1_100_000).expect("dup 2");
    h.feed_a(&ack[0], 1_200_000).expect("dup 3");
    let loss = h.a.stats();
    assert_eq!(loss.ssthresh_packets, 7); // max(15 / 2, 2)
    assert_eq!(loss.cwnd_packets, 7);
    assert_eq!(loss.in_flight_packets, 1);

    // Poll emits the fast retransmission first, then new data up to cwnd.
    let fast = h.poll_a(1_200_000);
    assert_eq!(fast.len(), 7);
    let first_packet = decode_packet(&fast[0]).expect("decode");
    assert_eq!(first_packet.kind, PacketKind::Data);
    assert_eq!(first_packet.seq, 1);
    for (offset, datagram) in fast[1..].iter().enumerate() {
        let packet = decode_packet(datagram).expect("decode");
        assert_eq!(packet.kind, PacketKind::Data);
        assert_eq!(packet.seq, 9 + offset as u64);
    }
    let in_flight = h.a.stats();
    assert_eq!(in_flight.retransmits, 1);
    assert_eq!(in_flight.in_flight_packets, 7);
    assert_eq!(in_flight.packets_sent, 15); // 8 + 1 fast retransmit + 6 new

    // Deliver the retransmission and the new fragments: messages 1..=14.
    let mut delivered = Vec::new();
    for datagram in &fast {
        delivered.extend(h.feed_b(datagram, 2_000_000).expect("deliver"));
    }
    let expected: Vec<Vec<u8>> = (0..14u8).map(|i| vec![i]).collect();
    assert_eq!(delivered, expected);

    // Seven newly acknowledged packets in congestion avoidance:
    // credit 7 >= cwnd 7 -> cwnd grows by exactly one (7 -> 8).
    let ack = h.poll_b(2_000_000);
    assert_eq!(ack.len(), 1);
    let decoded = decode_packet(&ack[0]).expect("decode ack");
    assert_eq!(decoded.ack, 14);
    h.feed_a(&ack[0], 2_000_000).expect("ack");
    let after_ca = h.a.stats();
    assert_eq!(after_ca.packets_acked, 14);
    assert_eq!(after_ca.cwnd_packets, 8);
    assert_eq!(after_ca.ssthresh_packets, 7);
    assert_eq!(after_ca.in_flight_packets, 0);

    // Next window: eight acknowledgements grow cwnd by one again (to 9).
    let batch = h.poll_a(2_100_000);
    assert_eq!(batch.len(), 8);
    for datagram in &batch {
        assert_eq!(h.feed_b(datagram, 2_200_000).expect("deliver").len(), 1);
    }
    let ack = h.poll_b(2_200_000);
    assert_eq!(ack.len(), 1);
    h.feed_a(&ack[0], 2_300_000).expect("ack");
    let stats = h.a.stats();
    assert_eq!(stats.packets_acked, 22);
    assert_eq!(stats.cwnd_packets, 9);
    assert_eq!(stats.ssthresh_packets, 7);
}

#[test]
fn rto_backoff_doubles_and_caps_at_rto_max() {
    let config = ReliableConfig {
        rto_initial_ns: 100_000_000,
        rto_min_ns: 50_000_000,
        rto_max_ns: 250_000_000,
        max_retransmits: 8,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);
    h.send_a(b"x").expect("send");
    let original = h.poll_a(0);
    assert_eq!(original.len(), 1);
    assert_eq!(h.a.stats().rto_ns, 100_000_000);

    // First expiry at 100 ms; backoff doubles to 200 ms.
    assert!(h.poll_a(99_999_999).is_empty());
    assert_eq!(h.poll_a(100_000_000), original);
    assert_eq!(h.a.stats().retransmits, 1);
    assert_eq!(h.a.stats().rto_ns, 200_000_000);
    assert_eq!(h.a.stats().cwnd_packets, 2);
    assert_eq!(h.a.stats().ssthresh_packets, 4);

    // Second expiry at 100 + 200 = 300 ms; backoff caps at 250 ms.
    assert!(h.poll_a(299_999_999).is_empty());
    assert_eq!(h.poll_a(300_000_000), original);
    assert_eq!(h.a.stats().retransmits, 2);
    assert_eq!(h.a.stats().rto_ns, 250_000_000);
    assert_eq!(h.a.stats().ssthresh_packets, 2);

    // Third expiry at 300 + 250 = 550 ms; backoff stays capped.
    assert!(h.poll_a(549_999_999).is_empty());
    assert_eq!(h.poll_a(550_000_000), original);
    assert_eq!(h.a.stats().retransmits, 3);
    assert_eq!(h.a.stats().rto_ns, 250_000_000);

    // Fourth expiry at 550 + 250 = 800 ms.
    assert!(h.poll_a(799_999_999).is_empty());
    assert_eq!(h.poll_a(800_000_000), original);
    assert_eq!(h.a.stats().retransmits, 4);
    assert_eq!(h.a.stats().rto_ns, 250_000_000);
}

#[test]
fn malformed_and_foreign_packets_are_rejected_without_state_change() {
    let config = ReliableConfig {
        max_datagram_bytes: 256,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);
    h.send_a(b"payload").expect("send");
    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 1);
    let valid = &datagrams[0];
    let before = h.b.stats();

    // Wrong connection id (structurally valid packet).
    let mut foreign = decode_packet(valid).expect("decode");
    foreign.connection_id = CONN_ID + 1;
    let foreign_bytes = encode_packet(&foreign).expect("encode foreign");
    assert_eq!(
        h.feed_b(&foreign_bytes, 1).unwrap_err(),
        ReliableError::WrongConnection {
            expected: CONN_ID,
            found: CONN_ID + 1
        }
    );
    assert_eq!(h.b.stats(), before);

    // Bad magic.
    let mut bad = valid.clone();
    bad[0] ^= 0xFF;
    assert!(matches!(
        h.feed_b(&bad, 2),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), before);

    // Bad version.
    let mut bad = valid.clone();
    bad[8] = PACKET_VERSION + 1;
    assert!(matches!(
        h.feed_b(&bad, 2),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), before);

    // Truncated header and truncated payload.
    for cut in [
        0usize,
        1,
        PACKET_HEADER_LEN - 1,
        PACKET_HEADER_LEN,
        valid.len() - 1,
    ] {
        assert!(
            matches!(
                h.feed_b(&valid[..cut], 3),
                Err(ReliableError::InvalidPacket(_))
            ),
            "cut at {cut}"
        );
        assert_eq!(h.b.stats(), before, "cut at {cut}");
    }

    // Trailing byte.
    let mut trailing = valid.clone();
    trailing.push(0);
    assert!(matches!(
        h.feed_b(&trailing, 4),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), before);

    // Oversized datagrams are rejected before decoding.
    let oversized = vec![0u8; config.max_datagram_bytes + 1];
    assert!(matches!(
        h.feed_b(&oversized, 5),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), before);
    let mut padded = valid.clone();
    padded.resize(config.max_datagram_bytes + 1, 0);
    assert!(matches!(
        h.feed_b(&padded, 5),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), before);

    // Invalid flag combinations.
    for flags in [0x00u8, 0x03, 0x04, 0xFF] {
        let mut bad = valid.clone();
        bad[9] = flags;
        assert!(
            matches!(h.feed_b(&bad, 6), Err(ReliableError::InvalidPacket(_))),
            "flags {flags:#x}"
        );
        assert_eq!(h.b.stats(), before, "flags {flags:#x}");
    }

    // Structurally invalid data packets are rejected by the encoder.
    let data_packet = decode_packet(valid).expect("decode");
    assert_eq!(data_packet.kind, PacketKind::Data);
    let invalid_structs = [
        ReliablePacket {
            seq: 0,
            ..data_packet.clone()
        },
        ReliablePacket {
            message_id: 0,
            ..data_packet.clone()
        },
        ReliablePacket {
            frag_count: 0,
            ..data_packet.clone()
        },
        ReliablePacket {
            frag_index: 1,
            frag_count: 1,
            ..data_packet.clone()
        },
    ];
    for packet in &invalid_structs {
        assert!(matches!(
            encode_packet(packet),
            Err(ReliableError::InvalidPacket(_))
        ));
    }
    // A patched zero frag_count is rejected by the decoder.
    let mut bad = valid.clone();
    bad[54..58].copy_from_slice(&0u32.to_be_bytes());
    assert!(matches!(
        h.feed_b(&bad, 7),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), before);

    // Structurally invalid ack packets are rejected by the encoder, and a
    // data packet relabelled as an ack is rejected by the receiver.
    let ack_base = ReliablePacket {
        connection_id: CONN_ID,
        kind: PacketKind::Ack,
        seq: 0,
        ack: 1,
        ack_bits: 0,
        message_id: 0,
        frag_index: 0,
        frag_count: 0,
        payload: Vec::new(),
    };
    assert!(encode_packet(&ack_base).is_ok());
    let invalid_acks = [
        ReliablePacket {
            seq: 1,
            ..ack_base.clone()
        },
        ReliablePacket {
            message_id: 1,
            ..ack_base.clone()
        },
        ReliablePacket {
            frag_index: 1,
            ..ack_base.clone()
        },
        ReliablePacket {
            frag_count: 1,
            ..ack_base.clone()
        },
        ReliablePacket {
            payload: vec![0],
            ..ack_base.clone()
        },
    ];
    for packet in &invalid_acks {
        assert!(matches!(
            encode_packet(packet),
            Err(ReliableError::InvalidPacket(_))
        ));
    }
    let mut relabelled = valid.clone();
    relabelled[9] = 0x02;
    assert!(matches!(
        h.feed_b(&relabelled, 8),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), before);

    // The connection still works after every rejected packet.
    assert_eq!(
        h.feed_b(valid, 10).expect("valid packet"),
        vec![b"payload".to_vec()]
    );
    let after = h.b.stats();
    assert_eq!(after.packets_received, 1);
    assert_eq!(after.messages_delivered, 1);
    assert_eq!(after.duplicate_packets, 0);
}

#[test]
fn invalid_fragment_boundaries_and_fragment_count_mismatch_are_rejected() {
    let config = ReliableConfig {
        max_datagram_bytes: 200,
        max_message_bytes: 4096,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);
    let max_fragment = h.b.config().max_fragment_payload();
    assert_eq!(max_fragment, 138);
    let full = vec![0xABu8; max_fragment];
    let data = |seq: u64, message_id: u64, frag_index: u32, frag_count: u32, payload: Vec<u8>| {
        ReliablePacket {
            connection_id: CONN_ID,
            kind: PacketKind::Data,
            seq,
            ack: 0,
            ack_bits: 0,
            message_id,
            frag_index,
            frag_count,
            payload,
        }
    };

    // A full first fragment is accepted and buffered.
    let first = encode_packet(&data(1, 1, 0, 2, full.clone())).expect("encode first");
    assert_eq!(first.len(), 200);
    assert!(h.feed_b(&first, 0).expect("first fragment").is_empty());
    let after_first = h.b.stats();
    assert_eq!(after_first.packets_received, 1);
    assert_eq!(after_first.messages_delivered, 0);

    // Short non-final fragment.
    let short = encode_packet(&data(2, 2, 0, 2, vec![1u8; max_fragment - 1])).expect("encode");
    assert!(matches!(
        h.feed_b(&short, 1),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), after_first);

    // Empty final fragment of a multi-fragment message.
    let empty_final = encode_packet(&data(2, 2, 1, 2, Vec::new())).expect("encode");
    assert!(matches!(
        h.feed_b(&empty_final, 1),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), after_first);

    // Frag_count disagreeing with buffered fragments of message 1.
    let mismatch = encode_packet(&data(2, 1, 1, 3, full.clone())).expect("encode");
    assert!(matches!(
        h.feed_b(&mismatch, 1),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), after_first);

    // The valid second fragment still completes message 1.
    let second = encode_packet(&data(2, 1, 1, 2, b"tail".to_vec())).expect("encode");
    let delivered = h.feed_b(&second, 2).expect("second fragment");
    let mut expected = full.clone();
    expected.extend_from_slice(b"tail");
    assert_eq!(delivered, vec![expected]);
    let after_delivery = h.b.stats();
    assert_eq!(after_delivery.packets_received, 2);
    assert_eq!(after_delivery.messages_delivered, 1);

    // A fresh sequence number for an already delivered message is rejected.
    let stale_message = encode_packet(&data(3, 1, 1, 2, b"x".to_vec())).expect("encode");
    assert!(matches!(
        h.feed_b(&stale_message, 3),
        Err(ReliableError::InvalidPacket(_))
    ));
    assert_eq!(h.b.stats(), after_delivery);

    // A duplicate old sequence with consistent fragment fields is ignored
    // and triggers a refresh of the acknowledgement state.
    let duplicate = h.feed_b(&first, 4).expect("duplicate old fragment");
    assert!(duplicate.is_empty());
    let after_dup = h.b.stats();
    assert_eq!(after_dup.duplicate_packets, 1);
    assert_eq!(after_dup.packets_received, 3);
    assert_eq!(after_dup.messages_delivered, 1);
}

#[test]
fn send_rejections_queue_accounting_and_close() {
    let config = ReliableConfig {
        max_message_bytes: 1000,
        max_send_queue_bytes: 1000,
        max_datagram_bytes: 128,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);

    // Oversized message is refused without consuming an id or queue bytes.
    assert_eq!(
        h.send_a(&vec![0u8; 1001]).unwrap_err(),
        ReliableError::MessageTooLarge {
            bytes: 1001,
            max: 1000
        }
    );
    assert_eq!(h.a.stats().messages_queued, 0);
    assert_eq!(h.send_a(&vec![1u8; 600]), Ok(MessageId(1)));
    assert_eq!(
        h.send_a(&vec![2u8; 600]).unwrap_err(),
        ReliableError::QueueFull {
            requested: 600,
            queued: 600,
            limit: 1000
        }
    );
    assert_eq!(h.a.stats().messages_queued, 1);

    // 600 + 399 charged bytes fit; the rejected send did not consume id 2.
    assert_eq!(h.send_a(&vec![2u8; 399]), Ok(MessageId(2)));
    // Empty messages are charged one byte each; only one more fits.
    assert_eq!(h.send_a(&[]), Ok(MessageId(3)));
    assert_eq!(
        h.send_a(&[]).unwrap_err(),
        ReliableError::QueueFull {
            requested: 1,
            queued: 1000,
            limit: 1000
        }
    );

    // Settling frees the queue once everything is acknowledged.
    h.settle(0);
    assert_eq!(
        h.delivered_at_b,
        vec![vec![1u8; 600], vec![2u8; 399], Vec::new()]
    );
    assert_eq!(h.a.stats().in_flight_packets, 0);
    assert_eq!(h.a.stats().messages_queued, 3);
    assert_eq!(h.send_a(&vec![3u8; 1000]), Ok(MessageId(4)));

    // Close semantics.
    h.a.close();
    assert!(h.a.is_closed());
    assert_eq!(h.send_a(b"after close").unwrap_err(), ReliableError::Closed);
    assert!(h.poll_a(1).is_empty());
    assert!(h.a.tick(1).expect("tick closed").is_empty());
    assert_eq!(h.a.stats().in_flight_packets, 0);

    h.send_b(b"hi").expect("b send");
    let from_b = h.poll_b(1);
    assert_eq!(from_b.len(), 1);
    assert_eq!(h.feed_a(&from_b[0], 2).unwrap_err(), ReliableError::Closed);
}

#[test]
fn receive_window_drops_new_out_of_order_fragments() {
    let config = ReliableConfig {
        receive_window_packets: 2,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);
    for message in [
        b"m1".as_slice(),
        b"m2".as_slice(),
        b"m3".as_slice(),
        b"m4".as_slice(),
    ] {
        h.send_a(message).expect("send");
    }
    let datagrams = h.poll_a(0);
    assert_eq!(datagrams.len(), 4);

    // Packet 1 is missing. Packets 2 and 3 fill the receive window.
    assert!(h
        .feed_b(&datagrams[1], 1_000_000)
        .expect("seq 2")
        .is_empty());
    assert!(h
        .feed_b(&datagrams[2], 1_000_000)
        .expect("seq 3")
        .is_empty());
    let partial = h.poll_b(1_000_000);
    assert_eq!(partial.len(), 1);
    let partial_ack = decode_packet(&partial[0]).expect("decode");
    assert_eq!(partial_ack.kind, PacketKind::Ack);
    assert_eq!(partial_ack.ack, 0);
    assert_eq!(partial_ack.ack_bits, 0b110);
    h.feed_a(&partial[0], 1_000_000).expect("ack");
    let mid = h.a.stats();
    assert_eq!(mid.packets_acked, 2);
    assert_eq!(mid.in_flight_packets, 2); // seq 1 and seq 4

    // Packet 4 is an out-of-order fragment beyond the window: dropped
    // without acknowledgement and without changing receive state.
    let before_drop = h.b.stats();
    assert!(h
        .feed_b(&datagrams[3], 2_000_000)
        .expect("seq 4 dropped")
        .is_empty());
    let after_drop = h.b.stats();
    assert_eq!(
        after_drop.packets_received,
        before_drop.packets_received + 1
    );
    assert_eq!(after_drop.duplicate_packets, 0);
    assert_eq!(after_drop.messages_delivered, 0);
    assert!(h.poll_b(2_000_000).is_empty());

    // Packet 1 is in order and always accepted; it closes the gap, frees
    // the buffer and delivers messages 1..=3.
    let delivered = h.feed_b(&datagrams[0], 3_000_000).expect("seq 1");
    assert_eq!(
        delivered,
        vec![b"m1".to_vec(), b"m2".to_vec(), b"m3".to_vec()]
    );
    assert_eq!(h.b.stats().messages_delivered, 3);
    let acks = h.poll_b(3_000_000);
    assert_eq!(acks.len(), 1);
    let ack = decode_packet(&acks[0]).expect("decode");
    assert_eq!(ack.ack, 3);
    assert_eq!(ack.ack_bits, 0);
    h.feed_a(&acks[0], 3_000_000).expect("ack");
    let after_fill = h.a.stats();
    assert_eq!(after_fill.packets_acked, 3);
    assert_eq!(after_fill.in_flight_packets, 1);

    // Packet 4 is recovered by the retransmission timer (50 ms minimum).
    assert!(h.poll_a(49_999_999).is_empty());
    let retransmitted = h.poll_a(50_000_000);
    assert_eq!(retransmitted.len(), 1);
    let packet = decode_packet(&retransmitted[0]).expect("decode retransmit");
    assert_eq!(packet.kind, PacketKind::Data);
    assert_eq!(packet.seq, 4);
    assert_eq!(packet.message_id, 4);
    assert_eq!(packet.payload, b"m4");
    assert_eq!(h.a.stats().retransmits, 1);

    // The retransmission is now the expected in-order sequence and delivers.
    let delivered = h.feed_b(&retransmitted[0], 50_000_000).expect("seq 4");
    assert_eq!(delivered, vec![b"m4".to_vec()]);
    let acks = h.poll_b(50_000_000);
    assert_eq!(acks.len(), 1);
    let ack = decode_packet(&acks[0]).expect("decode");
    assert_eq!(ack.ack, 4);
    assert_eq!(ack.ack_bits, 0);
    h.feed_a(&acks[0], 50_000_000).expect("ack");
    let end = h.a.stats();
    assert_eq!(end.in_flight_packets, 0);
    assert_eq!(end.packets_acked, 4);
    assert_eq!(h.b.stats().messages_delivered, 4);
    assert_eq!(h.b.stats().duplicate_packets, 0);
    assert_eq!(
        h.delivered_at_b,
        vec![
            b"m1".to_vec(),
            b"m2".to_vec(),
            b"m3".to_vec(),
            b"m4".to_vec()
        ]
    );
}

#[test]
fn stats_account_for_sent_received_acked_and_retransmitted_packets() {
    let mut h = harness(ReliableConfig::default());
    h.send_a(b"a").expect("send a");
    h.send_a(b"bb").expect("send bb");
    let first = h.poll_a(0);
    assert_eq!(first.len(), 2);
    assert_eq!(h.a.stats().packets_sent, 2);
    assert_eq!(h.a.stats().messages_queued, 2);
    assert_eq!(h.a.stats().in_flight_packets, 2);

    // Packet 1 arrives twice; the duplicate is ignored.
    assert_eq!(
        h.feed_b(&first[0], 1_000_000).expect("seq 1"),
        vec![b"a".to_vec()]
    );
    assert!(h
        .feed_b(&first[0], 1_000_000)
        .expect("duplicate")
        .is_empty());
    let b_mid = h.b.stats();
    assert_eq!(b_mid.packets_received, 2);
    assert_eq!(b_mid.duplicate_packets, 1);
    assert_eq!(b_mid.messages_delivered, 1);
    assert_eq!(b_mid.packets_sent, 0);

    // The ack confirms only seq 1; seq 2 remains in flight.
    let acks = h.poll_b(1_000_000);
    assert_eq!(acks.len(), 1);
    assert_eq!(h.b.stats().packets_sent, 1);
    h.feed_a(&acks[0], 2_000_000).expect("ack 1");
    let a_mid = h.a.stats();
    assert_eq!(a_mid.packets_received, 1);
    assert_eq!(a_mid.packets_acked, 1);
    assert_eq!(a_mid.in_flight_packets, 1);
    assert_eq!(a_mid.srtt_ns, 2_000_000);
    assert_eq!(a_mid.rttvar_ns, 1_000_000);
    assert_eq!(a_mid.cwnd_packets, 9);

    // Seq 2 times out at 50 ms (sample 2 ms clamps to rto_min).
    assert!(h.poll_a(49_999_999).is_empty());
    let retransmitted = h.poll_a(50_000_000);
    assert_eq!(retransmitted.len(), 1);
    let a_timeout = h.a.stats();
    assert_eq!(a_timeout.retransmits, 1);
    assert_eq!(a_timeout.packets_sent, 3);
    assert_eq!(a_timeout.cwnd_packets, 2);
    assert_eq!(a_timeout.ssthresh_packets, 4);
    assert_eq!(a_timeout.rto_ns, 100_000_000);
    assert_eq!(a_timeout.in_flight_packets, 1);

    // The retransmission delivers "bb" and its ack clears the queue.
    assert_eq!(
        h.feed_b(&retransmitted[0], 60_000_000).expect("seq 2"),
        vec![b"bb".to_vec()]
    );
    let acks = h.poll_b(60_000_000);
    assert_eq!(acks.len(), 1);
    h.feed_a(&acks[0], 60_000_000).expect("ack 2");

    let a_end = h.a.stats();
    assert_eq!(a_end.packets_sent, 3);
    assert_eq!(a_end.packets_received, 2);
    assert_eq!(a_end.packets_acked, 2);
    assert_eq!(a_end.retransmits, 1);
    assert_eq!(a_end.duplicate_packets, 0);
    assert_eq!(a_end.messages_queued, 2);
    assert_eq!(a_end.messages_delivered, 0);
    assert_eq!(a_end.in_flight_packets, 0);
    assert_eq!(a_end.srtt_ns, 2_000_000); // Karn: retransmission not sampled
    assert_eq!(a_end.rttvar_ns, 1_000_000);
    assert_eq!(a_end.rto_ns, 50_000_000);
    assert_eq!(a_end.cwnd_packets, 3);
    assert_eq!(a_end.ssthresh_packets, 4);

    let b_end = h.b.stats();
    assert_eq!(b_end.packets_sent, 2);
    assert_eq!(b_end.packets_received, 3);
    assert_eq!(b_end.packets_acked, 0);
    assert_eq!(b_end.retransmits, 0);
    assert_eq!(b_end.duplicate_packets, 1);
    assert_eq!(b_end.messages_queued, 0);
    assert_eq!(b_end.messages_delivered, 2);
    assert_eq!(b_end.in_flight_packets, 0);
    assert_eq!(b_end.srtt_ns, 0);
    assert_eq!(b_end.rto_ns, 200_000_000);
}

#[derive(Debug, PartialEq, Eq)]
struct Trace {
    a_datagrams: Vec<Vec<u8>>,
    b_datagrams: Vec<Vec<u8>>,
    a_delivered: Vec<Vec<u8>>,
    b_delivered: Vec<Vec<u8>>,
    a_stats: ReliableStats,
    b_stats: ReliableStats,
}

fn replay_script_once() -> Vec<Trace> {
    let config = ReliableConfig {
        max_datagram_bytes: 220,
        receive_window_packets: 8,
        initial_cwnd_packets: 4,
        max_cwnd_packets: 12,
        send_window_packets: 8,
        rto_min_ns: 50_000_000,
        rto_initial_ns: 100_000_000,
        rto_max_ns: 400_000_000,
        max_retransmits: 5,
        ..ReliableConfig::default()
    };
    let mut h = harness(config);
    let mut traces = Vec::new();
    h.send_a(&[b'A'; 500]).expect("send big");
    h.send_a(b"second").expect("send second");
    h.send_a(b"third").expect("send third");
    h.send_b(b"reply-one").expect("send reply");
    h.send_b(&[7u8; 300]).expect("send binary");

    // Phase 1: initial windows at t = 0; drop A's second datagram and
    // deliver B's datagrams in reverse order.
    let a_sent = h.poll_a(0);
    let b_sent = h.poll_b(0);
    assert_eq!(a_sent.len(), 4);
    assert_eq!(b_sent.len(), 3);
    let mut a_delivered = Vec::new();
    for datagram in [&a_sent[0], &a_sent[2], &a_sent[3]] {
        a_delivered.extend(h.feed_b(datagram, 1_000_000).expect("b receives"));
    }
    let mut b_delivered = Vec::new();
    for datagram in [&b_sent[2], &b_sent[0], &b_sent[1]] {
        b_delivered.extend(h.feed_a(datagram, 1_000_000).expect("a receives"));
    }
    assert!(a_delivered.is_empty());
    assert_eq!(b_delivered.len(), 2);
    traces.push(Trace {
        a_datagrams: a_sent,
        b_datagrams: b_sent,
        a_delivered,
        b_delivered,
        a_stats: h.a.stats(),
        b_stats: h.b.stats(),
    });

    // Phase 2: partial SACK, new data and the follow-up ack at 5-6 ms.
    let b_ack_1 = h.poll_b(5_000_000);
    assert_eq!(b_ack_1.len(), 1);
    let mut phase2_b_sent = b_ack_1;
    let mut a_delivered = Vec::new();
    for datagram in &phase2_b_sent {
        a_delivered.extend(h.feed_a(datagram, 5_000_000).expect("a receives"));
    }
    let a_sent = h.poll_a(6_000_000);
    assert_eq!(a_sent.len(), 3); // ack + two new single-fragment messages
    let phase2_a_sent = a_sent.clone();
    let mut b_delivered = Vec::new();
    for datagram in &a_sent {
        b_delivered.extend(h.feed_b(datagram, 6_000_000).expect("b receives"));
    }
    let b_ack_2 = h.poll_b(6_000_000);
    assert_eq!(b_ack_2.len(), 1);
    for datagram in &b_ack_2 {
        a_delivered.extend(h.feed_a(datagram, 6_000_000).expect("a receives"));
    }
    phase2_b_sent.extend(b_ack_2);
    assert!(a_delivered.is_empty());
    assert!(b_delivered.is_empty());
    traces.push(Trace {
        a_datagrams: phase2_a_sent,
        b_datagrams: phase2_b_sent,
        a_delivered,
        b_delivered,
        a_stats: h.a.stats(),
        b_stats: h.b.stats(),
    });

    // Phase 3: the 50 ms minimum RTO expires at 110 ms; seq 2 is
    // retransmitted and releases the three messages at B.
    let a_sent = h.poll_a(110_000_000);
    assert_eq!(a_sent.len(), 1);
    assert_eq!(decode_packet(&a_sent[0]).expect("decode").seq, 2);
    let mut b_delivered = Vec::new();
    for datagram in &a_sent {
        b_delivered.extend(h.feed_b(datagram, 110_000_000).expect("b receives"));
    }
    assert_eq!(b_delivered.len(), 3);
    assert_eq!(b_delivered[0].len(), 500);
    let b_sent = h.poll_b(110_000_000);
    assert_eq!(b_sent.len(), 1);
    let mut a_delivered = Vec::new();
    for datagram in &b_sent {
        a_delivered.extend(h.feed_a(datagram, 111_000_000).expect("a receives"));
    }
    assert!(a_delivered.is_empty());
    traces.push(Trace {
        a_datagrams: a_sent,
        b_datagrams: b_sent,
        a_delivered,
        b_delivered,
        a_stats: h.a.stats(),
        b_stats: h.b.stats(),
    });

    // Phase 4: a final message at 200-220 ms.
    h.send_a(b"tail").expect("send tail");
    let a_sent = h.poll_a(200_000_000);
    assert_eq!(a_sent.len(), 1);
    let mut b_delivered = Vec::new();
    for datagram in &a_sent {
        b_delivered.extend(h.feed_b(datagram, 210_000_000).expect("b receives"));
    }
    let b_sent = h.poll_b(210_000_000);
    assert_eq!(b_sent.len(), 1);
    let mut a_delivered = Vec::new();
    for datagram in &b_sent {
        a_delivered.extend(h.feed_a(datagram, 220_000_000).expect("a receives"));
    }
    assert!(a_delivered.is_empty());
    assert_eq!(b_delivered, vec![b"tail".to_vec()]);
    traces.push(Trace {
        a_datagrams: a_sent,
        b_datagrams: b_sent,
        a_delivered,
        b_delivered,
        a_stats: h.a.stats(),
        b_stats: h.b.stats(),
    });

    traces
}

#[test]
fn deterministic_script_produces_identical_traces() {
    let first = replay_script_once();
    let second = replay_script_once();
    assert_eq!(first, second);
    assert_eq!(first.len(), 4);
    assert!(first.iter().any(|trace| !trace.a_datagrams.is_empty()));
    assert!(first.iter().any(|trace| !trace.b_datagrams.is_empty()));
    assert!(first
        .iter()
        .flat_map(|trace| trace.b_delivered.iter())
        .any(|message| message.len() == 500));
}

#[test]
fn text_and_binary_payloads_roundtrip_with_multi_fragment_messages() {
    let config = ReliableConfig {
        max_datagram_bytes: 160,
        ..ReliableConfig::default()
    };
    let max_fragment = config.max_fragment_payload();
    assert_eq!(max_fragment, 98);
    let mut h = harness(config);

    let text = "可靠 UDP — reliable transport: ✓ 多字节 UTF-8 text that deliberately spans several fragments — 文本/二进制边界测试。"
        .repeat(2)
        .into_bytes();
    assert!(text.len() > max_fragment);
    let binary: Vec<u8> = (0..=255u8).cycle().take(max_fragment * 3 + 5).collect();
    let zeros = vec![0u8; max_fragment * 2];

    h.send_a(&text).expect("send text");
    h.send_a(&binary).expect("send binary");
    h.send_a(&zeros).expect("send zeros");
    h.settle(0);
    assert_eq!(h.delivered_at_b, vec![text, binary, zeros]);
    assert_eq!(h.b.stats().messages_delivered, 3);
    assert_eq!(h.a.stats().messages_queued, 3);
    assert_eq!(h.a.stats().in_flight_packets, 0);

    // Reverse direction with a binary message.
    let back: Vec<u8> = (0..150u8).map(|i| 255 - i).collect();
    h.send_b(&back).expect("send back");
    h.settle(1_000_000);
    assert_eq!(h.delivered_at_a, vec![back]);
    assert_eq!(h.a.stats().messages_delivered, 1);
    assert_eq!(h.b.stats().in_flight_packets, 0);
}
