use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use trit_nat::{
    NatError, RelayConfig, RelayEvent, RelayServer, RelaySocket, RelayToken, MAX_RELAY_DATAGRAM,
    RELAY_DATAGRAM_CEILING, RELAY_HEADER_LEN, RELAY_IDLE_CEILING, RELAY_SESSIONS_CEILING,
    RELAY_VERSION,
};

fn token(byte: u8) -> RelayToken {
    RelayToken::from_bytes([byte; 16])
}

fn raw_packet(kind: u8, token_bytes: [u8; 16], payload: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(RELAY_HEADER_LEN + payload.len());
    packet.extend_from_slice(b"TRITRLY1");
    packet.push(RELAY_VERSION);
    packet.push(kind);
    packet.extend_from_slice(&token_bytes);
    packet.extend_from_slice(payload);
    packet
}

fn raw_socket() -> (UdpSocket, SocketAddr) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    (socket, addr)
}

fn assert_no_datagram(socket: &UdpSocket, wait: Duration) {
    socket.set_read_timeout(Some(wait)).unwrap();
    let mut buf = [0u8; 2048];
    match socket.recv_from(&mut buf) {
        Ok((len, from)) => panic!("unexpected datagram of {len} bytes from {from}"),
        Err(error) => assert!(
            matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
            "unexpected receive error: {error}"
        ),
    }
}

/// Relay server running on its own thread, reporting its address over a
/// channel and stopping on an atomic flag.
struct RelayHarness {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RelayHarness {
    fn start(config: RelayConfig) -> Self {
        let server = RelayServer::bind("127.0.0.1:0", config).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let (addr_tx, addr_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut server = server;
            let addr = match server.local_addr() {
                Ok(addr) => addr,
                Err(error) => {
                    let _ = addr_tx.send(Err(error.to_string()));
                    return;
                }
            };
            if addr_tx.send(Ok(addr)).is_err() {
                return;
            }
            while !thread_stop.load(Ordering::Relaxed) {
                if server.poll_once(Duration::from_millis(40)).is_err() {
                    break;
                }
            }
        });
        let addr = addr_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("relay thread reports its address")
            .unwrap();
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RelayHarness {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Sends `payload` until the receiver reports it. Registration is an
/// unacknowledged datagram, so the first sends may legitimately race a Bind.
fn relay_round_trip(sender: &RelaySocket, receiver: &RelaySocket, payload: &[u8]) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        sender.send(payload).unwrap();
        if let Some(received) = receiver.recv_timeout(Duration::from_millis(50)).unwrap() {
            assert_eq!(received, payload);
            return;
        }
        assert!(Instant::now() < deadline, "relay round trip timed out");
    }
}

#[test]
fn server_thread_relays_bidirectionally_with_empty_and_large_payloads() {
    let harness = RelayHarness::start(RelayConfig::default());
    let shared = token(7);
    let a = RelaySocket::bind(harness.addr, "127.0.0.1:0", shared.clone()).unwrap();
    let b = RelaySocket::bind(harness.addr, "127.0.0.1:0", shared).unwrap();
    a.register().unwrap();
    b.register().unwrap();

    relay_round_trip(&a, &b, b"hello relay");
    relay_round_trip(&b, &a, b"reply relay");
    // Empty Data payloads are allowed and distinct from a timeout.
    relay_round_trip(&a, &b, b"");

    let max_payload = MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN;
    assert_eq!(a.max_payload(), max_payload);
    assert_eq!(a.max_payload(), 1174);
    let large: Vec<u8> = (0..max_payload).map(|index| (index % 251) as u8).collect();
    relay_round_trip(&a, &b, &large);
    relay_round_trip(&b, &a, &large);

    assert!(matches!(
        a.send(&vec![0u8; max_payload + 1]),
        Err(NatError::TooLarge)
    ));
    assert_eq!(a.recv_timeout(Duration::ZERO).unwrap(), None);

    let start = Instant::now();
    drop(harness);
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn direct_server_forwards_only_within_a_token_session() {
    let mut server = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).unwrap();
    let server_addr = server.local_addr().unwrap();
    assert_eq!(server.session_count(), 0);
    assert_eq!(
        server.poll_once(Duration::from_millis(40)).unwrap(),
        RelayEvent::Timeout
    );
    assert_eq!(
        server.poll_once(Duration::ZERO).unwrap(),
        RelayEvent::Timeout
    );

    let a = RelaySocket::bind(server_addr, "127.0.0.1:0", token(1)).unwrap();
    let b = RelaySocket::bind(server_addr, "127.0.0.1:0", token(1)).unwrap();
    let c = RelaySocket::bind(server_addr, "127.0.0.1:0", token(2)).unwrap();
    assert_eq!(a.relay_addr(), server_addr);

    a.register().unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    b.register().unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    c.register().unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(server.session_count(), 2);

    a.send(b"a to b").unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Forwarded
    );
    assert_eq!(
        b.recv_timeout(Duration::from_secs(1)).unwrap(),
        Some(b"a to b".to_vec())
    );
    assert_eq!(a.recv_timeout(Duration::from_millis(30)).unwrap(), None);
    assert_eq!(c.recv_timeout(Duration::from_millis(30)).unwrap(), None);

    // Token c has a single registered endpoint: its Data is ignored, not cached.
    c.send(b"lonely c").unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Ignored
    );
    assert_eq!(a.recv_timeout(Duration::from_millis(40)).unwrap(), None);
    assert_eq!(b.recv_timeout(Duration::from_millis(40)).unwrap(), None);
    assert_eq!(c.recv_timeout(Duration::from_millis(40)).unwrap(), None);

    b.send(b"b to a").unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Forwarded
    );
    assert_eq!(
        a.recv_timeout(Duration::from_secs(1)).unwrap(),
        Some(b"b to a".to_vec())
    );
    assert_eq!(c.recv_timeout(Duration::from_millis(30)).unwrap(), None);

    assert_eq!(
        server.poll_once(Duration::from_millis(50)).unwrap(),
        RelayEvent::Timeout
    );
}

#[test]
fn third_endpoint_cannot_hijack_or_evict_a_session() {
    let mut server = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).unwrap();
    let server_addr = server.local_addr().unwrap();
    let shared = [0x5a; 16];
    let (e0, _) = raw_socket();
    let (e1, _) = raw_socket();
    let (e2, _) = raw_socket();

    e0.send_to(&raw_packet(1, shared, &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    // Same source rebinding refreshes the existing slot.
    e0.send_to(&raw_packet(1, shared, &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(server.session_count(), 1);

    e1.send_to(&raw_packet(1, shared, &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    e1.send_to(&raw_packet(1, shared, &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(server.session_count(), 1);

    // Third distinct source: both Bind and Data are refused, nothing is evicted.
    e2.send_to(&raw_packet(1, shared, &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Ignored
    );
    e2.send_to(&raw_packet(2, shared, b"hijack"), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Ignored
    );
    assert_no_datagram(&e0, Duration::from_millis(80));
    assert_no_datagram(&e1, Duration::from_millis(80));
    assert_no_datagram(&e2, Duration::from_millis(80));

    // Registered endpoints still reach each other; forwarding is byte-identical.
    let mut buf = [0u8; 256];
    let from_e1 = raw_packet(2, shared, b"from e1");
    e1.send_to(&from_e1, server_addr).unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Forwarded
    );
    e0.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let (len, from) = e0.recv_from(&mut buf).unwrap();
    assert_eq!(from, server_addr);
    assert_eq!(&buf[..len], from_e1.as_slice());
    assert_no_datagram(&e0, Duration::from_millis(50));

    let from_e0 = raw_packet(2, shared, b"from e0");
    e0.send_to(&from_e0, server_addr).unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Forwarded
    );
    e1.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let (len, from) = e1.recv_from(&mut buf).unwrap();
    assert_eq!(from, server_addr);
    assert_eq!(&buf[..len], from_e0.as_slice());
    assert_no_datagram(&e1, Duration::from_millis(50));

    // The refused third source never replaced either registered endpoint.
    e0.send_to(&raw_packet(1, shared, &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    let after_rebind = raw_packet(2, shared, b"after rebind");
    e1.send_to(&after_rebind, server_addr).unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Forwarded
    );
    e0.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let (len, from) = e0.recv_from(&mut buf).unwrap();
    assert_eq!(from, server_addr);
    assert_eq!(&buf[..len], after_rebind.as_slice());
    assert_no_datagram(&e2, Duration::from_millis(60));
}

#[test]
fn unregistered_sources_unknown_tokens_and_early_payloads_are_dropped() {
    let mut server = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).unwrap();
    let server_addr = server.local_addr().unwrap();
    let a = RelaySocket::bind(server_addr, "127.0.0.1:0", token(9)).unwrap();
    let (b, _) = raw_socket();
    let (outsider, _) = raw_socket();

    a.register().unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );

    // One-sided Data is ignored and not cached for a future peer.
    a.send(b"too early").unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Ignored
    );
    assert_eq!(a.recv_timeout(Duration::from_millis(50)).unwrap(), None);

    // Unregistered source with the right token, and unknown tokens, are ignored.
    outsider
        .send_to(&raw_packet(2, [9; 16], b"spoof"), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Ignored
    );
    outsider
        .send_to(&raw_packet(2, [8; 16], b"other token"), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Ignored
    );
    outsider
        .send_to(&raw_packet(1, [8; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(server.session_count(), 2);
    assert_eq!(a.recv_timeout(Duration::from_millis(50)).unwrap(), None);
    assert_no_datagram(&outsider, Duration::from_millis(50));

    // A second endpoint registers; the earlier payload is still not delivered.
    b.send_to(&raw_packet(1, [9; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(a.recv_timeout(Duration::from_millis(80)).unwrap(), None);
    assert_no_datagram(&b, Duration::from_millis(80));

    // Fresh traffic after both endpoints exist is forwarded and unchanged.
    let fresh = raw_packet(2, [9; 16], b"too late");
    a.send(b"too late").unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Forwarded
    );
    b.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut buf = [0u8; 256];
    let (len, from) = b.recv_from(&mut buf).unwrap();
    assert_eq!(from, server_addr);
    assert_eq!(&buf[..len], fresh.as_slice());
}

#[test]
fn malformed_oversized_and_non_bind_payloads_are_dropped_silently() {
    let mut server = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).unwrap();
    let server_addr = server.local_addr().unwrap();
    let shared = [0x33; 16];
    let (e0, _) = raw_socket();
    let (e1, _) = raw_socket();
    let (attacker, _) = raw_socket();

    e0.send_to(&raw_packet(1, shared, &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    e1.send_to(&raw_packet(1, shared, &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );

    let mut bad_magic = raw_packet(2, shared, b"bad magic");
    bad_magic[0] = b'X';
    let mut bad_version = raw_packet(2, shared, b"bad version");
    bad_version[8] = 2;
    let bad_kind = raw_packet(3, shared, b"bad kind");
    let zero_kind = raw_packet(0, shared, b"zero kind");
    let bind_with_payload = raw_packet(1, shared, b"x");
    let too_short = raw_packet(2, shared, b"cut")[..RELAY_HEADER_LEN - 1].to_vec();
    let oversized = raw_packet(
        2,
        shared,
        &vec![0u8; MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN + 1],
    );
    assert_eq!(oversized.len(), MAX_RELAY_DATAGRAM + 1);
    let huge = raw_packet(2, shared, &vec![0u8; 4000]);
    let new_token_bad_bind = raw_packet(1, [0x44; 16], b"x");
    let invalid = [
        &bad_magic,
        &bad_version,
        &bad_kind,
        &zero_kind,
        &bind_with_payload,
        &too_short,
        &oversized,
        &huge,
        &new_token_bad_bind,
    ];
    for packet in invalid {
        attacker.send_to(packet, server_addr).unwrap();
    }

    // Invalid packets are skipped silently until the deadline: no event, no reply.
    let start = Instant::now();
    assert_eq!(
        server.poll_once(Duration::from_millis(100)).unwrap(),
        RelayEvent::Timeout
    );
    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(50),
        "poll returned before the deadline: {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(2));
    assert_no_datagram(&attacker, Duration::from_millis(80));
    assert_no_datagram(&e0, Duration::from_millis(60));
    assert_no_datagram(&e1, Duration::from_millis(60));
    assert_eq!(server.session_count(), 1);

    // Valid traffic still flows; the forwarded size equals the received size.
    let big = raw_packet(2, shared, &vec![7u8; MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN]);
    assert_eq!(big.len(), MAX_RELAY_DATAGRAM);
    e0.send_to(&big, server_addr).unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Forwarded
    );
    e1.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut buf = [0u8; MAX_RELAY_DATAGRAM + 1];
    let (len, from) = e1.recv_from(&mut buf).unwrap();
    assert_eq!(from, server_addr);
    assert_eq!(len, MAX_RELAY_DATAGRAM);
    assert_eq!(&buf[..len], big.as_slice());
    assert_no_datagram(&attacker, Duration::from_millis(60));
}

#[test]
fn capacity_full_rejects_new_sessions_and_keeps_existing_ones() {
    let config = RelayConfig {
        max_sessions: 2,
        ..RelayConfig::default()
    };
    let mut server = RelayServer::bind("127.0.0.1:0", config).unwrap();
    assert_eq!(server.config().max_sessions, 2);
    let server_addr = server.local_addr().unwrap();
    let (t1a, _) = raw_socket();
    let (t1b, _) = raw_socket();
    let (t2, _) = raw_socket();
    let (t3, _) = raw_socket();

    t1a.send_to(&raw_packet(1, [1; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    t2.send_to(&raw_packet(1, [2; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(server.session_count(), 2);

    // A third session is refused while existing sessions stay intact.
    for _ in 0..2 {
        t3.send_to(&raw_packet(1, [3; 16], &[]), server_addr)
            .unwrap();
        assert_eq!(
            server.poll_once(Duration::from_secs(1)).unwrap(),
            RelayEvent::Ignored
        );
    }
    t3.send_to(&raw_packet(2, [3; 16], b"unknown session"), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Ignored
    );
    assert_eq!(server.session_count(), 2);

    // Existing sessions can still rebind and add their second endpoint.
    t1a.send_to(&raw_packet(1, [1; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    t1b.send_to(&raw_packet(1, [1; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(server.session_count(), 2);

    let payload = raw_packet(2, [1; 16], b"still works");
    t1a.send_to(&payload, server_addr).unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Forwarded
    );
    t1b.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut buf = [0u8; 128];
    let (len, from) = t1b.recv_from(&mut buf).unwrap();
    assert_eq!(from, server_addr);
    assert_eq!(&buf[..len], payload.as_slice());
    assert_no_datagram(&t1a, Duration::from_millis(40));
    assert_no_datagram(&t3, Duration::from_millis(40));
}

#[test]
fn idle_sessions_expire_and_can_register_again() {
    let config = RelayConfig {
        idle_timeout: Duration::from_millis(80),
        ..RelayConfig::default()
    };
    let mut server = RelayServer::bind("127.0.0.1:0", config).unwrap();
    let server_addr = server.local_addr().unwrap();
    let (e0, _) = raw_socket();
    let (e1, _) = raw_socket();

    e0.send_to(&raw_packet(1, [6; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    e1.send_to(&raw_packet(1, [6; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(server.expire_idle(Instant::now()), 0);
    assert_eq!(server.session_count(), 1);
    // Deterministic expiry through the public hook.
    assert_eq!(
        server.expire_idle(Instant::now() + Duration::from_millis(200)),
        1
    );
    // (200 ms exceeds the 80 ms idle timeout.)
    assert_eq!(server.session_count(), 0);

    // Expired endpoints must Bind again; Data alone is ignored.
    e0.send_to(&raw_packet(2, [6; 16], b"stale"), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Ignored
    );
    assert_no_datagram(&e1, Duration::from_millis(50));
    e0.send_to(&raw_packet(1, [6; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    e1.send_to(&raw_packet(1, [6; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(server.session_count(), 1);

    // Real-time expiry on the next poll: the idle session is dropped before Data is handled.
    thread::sleep(Duration::from_millis(160));
    e0.send_to(&raw_packet(2, [6; 16], b"late"), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Ignored
    );
    assert_no_datagram(&e1, Duration::from_millis(50));
    assert_eq!(server.session_count(), 0);
}

#[test]
fn client_filters_source_token_kind_and_size_and_keeps_the_deadline() {
    let (relay, relay_addr) = raw_socket();
    let (attacker, _) = raw_socket();
    let shared = [0x77; 16];
    let client =
        RelaySocket::bind(relay_addr, "127.0.0.1:0", RelayToken::from_bytes(shared)).unwrap();
    let client_addr = client.local_addr().unwrap();
    assert_eq!(client.relay_addr(), relay_addr);

    // register() puts one canonical Bind packet on the wire.
    client.register().unwrap();
    relay
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut buf = [0u8; 2048];
    let (len, from) = relay.recv_from(&mut buf).unwrap();
    assert_eq!(from, client_addr);
    assert_eq!(&buf[..len], raw_packet(1, shared, &[]).as_slice());

    // Everything below must be ignored by recv_timeout.
    attacker
        .send_to(&raw_packet(2, shared, b"wrong source"), client_addr)
        .unwrap();
    let bind_like = raw_packet(1, shared, &[]);
    relay.send_to(&bind_like, client_addr).unwrap();
    relay.send_to(b"junk", client_addr).unwrap();
    relay
        .send_to(&raw_packet(2, [0x78; 16], b"wrong token"), client_addr)
        .unwrap();
    let mut wrong_version = raw_packet(2, shared, b"wrong version");
    wrong_version[8] = 9;
    relay.send_to(&wrong_version, client_addr).unwrap();
    let truncated = raw_packet(2, shared, b"truncated");
    relay
        .send_to(&truncated[..RELAY_HEADER_LEN - 1], client_addr)
        .unwrap();
    let oversized = raw_packet(
        2,
        shared,
        &vec![1u8; MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN + 1],
    );
    assert_eq!(oversized.len(), MAX_RELAY_DATAGRAM + 1);
    relay.send_to(&oversized, client_addr).unwrap();
    let mut bad_magic = raw_packet(2, shared, b"bad magic");
    bad_magic[0] = b'!';
    relay.send_to(&bad_magic, client_addr).unwrap();

    let start = Instant::now();
    assert_eq!(
        client.recv_timeout(Duration::from_millis(120)).unwrap(),
        None
    );
    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(60),
        "recv returned before the deadline: {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(2));
    assert_eq!(client.recv_timeout(Duration::ZERO).unwrap(), None);

    // A genuine Data packet from the relay is accepted, including an empty payload.
    relay
        .send_to(&raw_packet(2, shared, b"genuine"), client_addr)
        .unwrap();
    assert_eq!(
        client.recv_timeout(Duration::from_secs(1)).unwrap(),
        Some(b"genuine".to_vec())
    );
    relay
        .send_to(&raw_packet(2, shared, &[]), client_addr)
        .unwrap();
    assert_eq!(
        client.recv_timeout(Duration::from_secs(1)).unwrap(),
        Some(Vec::new())
    );

    // Client send enforces the payload budget and emits canonical Data packets.
    let max_payload = MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN;
    assert!(matches!(
        client.send(&vec![0u8; max_payload + 1]),
        Err(NatError::TooLarge)
    ));
    let payload = vec![0x5au8; max_payload];
    client.send(&payload).unwrap();
    relay
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let (len, from) = relay.recv_from(&mut buf).unwrap();
    assert_eq!(from, client_addr);
    assert_eq!(len, MAX_RELAY_DATAGRAM);
    assert_eq!(&buf[..len], raw_packet(2, shared, &payload).as_slice());
}

#[test]
fn tokens_and_server_debug_output_are_redacted() {
    let first = RelayToken::generate().unwrap();
    let second = RelayToken::generate().unwrap();
    assert_eq!(first.as_bytes().len(), 16);
    assert_ne!(first.as_bytes(), second.as_bytes());
    assert_eq!(
        RelayToken::from_bytes(*first.as_bytes()).as_bytes(),
        first.as_bytes()
    );
    let printed = format!("{first:?}");
    assert!(printed.contains("redacted"));
    assert!(!printed.contains(&format!("{:?}", first.as_bytes())));
    let sample = format!("{:?}", RelayToken::from_bytes([0xab; 16]));
    assert!(!sample.contains("171"));
    assert!(!sample.contains("abab"));

    let mut server = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).unwrap();
    let server_addr = server.local_addr().unwrap();
    let (raw, _) = raw_socket();
    raw.send_to(&raw_packet(1, [0xcd; 16], &[]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    let debug = format!("{server:?}");
    assert!(debug.contains("sessions: 1"));
    assert!(!debug.contains("205"));
    assert!(!debug.contains("cdcd"));
    assert!(!debug.contains("171"));

    let socket = RelaySocket::bind(
        server_addr,
        "127.0.0.1:0",
        RelayToken::from_bytes([0xcd; 16]),
    )
    .unwrap();
    let debug = format!("{socket:?}");
    assert!(debug.contains("redacted"));
    assert!(!debug.contains("205"));
    assert!(!debug.contains("cdcd"));
}

#[test]
fn config_validation_and_custom_datagram_limit() {
    let base = RelayConfig::default();
    assert_eq!(base.max_sessions, 1024);
    assert_eq!(base.max_datagram, MAX_RELAY_DATAGRAM);
    assert_eq!(base.max_datagram, 1200);
    assert_eq!(base.idle_timeout, Duration::from_secs(60));
    assert!(base.validate().is_ok());
    assert_eq!(base.max_payload(), MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN);

    let invalid = [
        RelayConfig {
            max_sessions: 0,
            ..base
        },
        RelayConfig {
            max_sessions: RELAY_SESSIONS_CEILING + 1,
            ..base
        },
        RelayConfig {
            max_datagram: RELAY_HEADER_LEN - 1,
            ..base
        },
        RelayConfig {
            max_datagram: RELAY_DATAGRAM_CEILING + 1,
            ..base
        },
        RelayConfig {
            idle_timeout: Duration::ZERO,
            ..base
        },
        RelayConfig {
            idle_timeout: RELAY_IDLE_CEILING + Duration::from_secs(1),
            ..base
        },
    ];
    for config in invalid {
        assert!(matches!(config.validate(), Err(NatError::InvalidConfig(_))));
        assert!(matches!(
            RelayServer::bind("127.0.0.1:0", config),
            Err(NatError::InvalidConfig(_))
        ));
    }
    assert!(RelayConfig {
        max_sessions: RELAY_SESSIONS_CEILING,
        ..base
    }
    .validate()
    .is_ok());
    assert!(RelayConfig {
        max_datagram: RELAY_HEADER_LEN,
        ..base
    }
    .validate()
    .is_ok());
    assert!(RelayConfig {
        max_datagram: RELAY_DATAGRAM_CEILING,
        ..base
    }
    .validate()
    .is_ok());

    let relay_addr: SocketAddr = "127.0.0.1:9".parse().unwrap();
    assert!(matches!(
        RelaySocket::bind_with_limit(relay_addr, "127.0.0.1:0", token(1), RELAY_HEADER_LEN - 1),
        Err(NatError::InvalidConfig(_))
    ));
    assert!(matches!(
        RelaySocket::bind_with_limit(
            relay_addr,
            "127.0.0.1:0",
            token(1),
            RELAY_DATAGRAM_CEILING + 1
        ),
        Err(NatError::InvalidConfig(_))
    ));

    // Matching custom limits on server and both clients.
    let config = RelayConfig {
        max_datagram: 64,
        idle_timeout: Duration::from_secs(30),
        ..base
    };
    let mut server = RelayServer::bind("127.0.0.1:0", config).unwrap();
    let server_addr = server.local_addr().unwrap();
    let a = RelaySocket::bind_with_limit(server_addr, "127.0.0.1:0", token(3), 64).unwrap();
    let b = RelaySocket::bind_with_limit(server_addr, "127.0.0.1:0", token(3), 64).unwrap();
    assert_eq!(a.max_payload(), 38);
    a.register().unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    b.register().unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    let max = vec![0x11u8; 38];
    a.send(&max).unwrap();
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Forwarded
    );
    assert_eq!(
        b.recv_timeout(Duration::from_secs(1)).unwrap(),
        Some(max.clone())
    );
    assert!(matches!(a.send(&[0u8; 39]), Err(NatError::TooLarge)));
    assert_eq!(b.recv_timeout(Duration::from_millis(30)).unwrap(), None);

    // Over the custom limit, even well-formed packets are silently dropped.
    let (raw, _) = raw_socket();
    raw.send_to(&raw_packet(2, [3; 16], &[0u8; 39]), server_addr)
        .unwrap();
    assert_eq!(
        server.poll_once(Duration::from_millis(60)).unwrap(),
        RelayEvent::Timeout
    );
    assert_eq!(b.recv_timeout(Duration::from_millis(40)).unwrap(), None);
}
