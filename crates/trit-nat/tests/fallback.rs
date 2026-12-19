use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use trit_nat::{
    FallbackOutcome, NatError, PunchFallback, RelayConfig, RelayEvent, RelayServer, RelaySocket,
    RelayToken, MAX_DIRECT_ATTEMPTS, MAX_RELAY_DATAGRAM, RELAY_HEADER_LEN, RELAY_VERSION,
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

fn silent_socket() -> (UdpSocket, SocketAddr) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    (socket, addr)
}

/// A loopback address with nothing bound to it: sends to it trigger ICMP port
/// unreachable (reported as an error on Windows, silently dropped on Linux).
fn dead_addr() -> SocketAddr {
    let (socket, addr) = silent_socket();
    drop(socket);
    addr
}

fn read_packet(socket: &UdpSocket) -> (Vec<u8>, SocketAddr) {
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut buf = [0u8; 2048];
    let (len, from) = socket.recv_from(&mut buf).unwrap();
    (buf[..len].to_vec(), from)
}

fn assert_no_packet(socket: &UdpSocket, wait: Duration) {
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

/// Relay server on its own thread: address over a channel, stop over an atomic flag.
struct RelayThread {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RelayThread {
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
}

impl Drop for RelayThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Sends `payload` until the relayed copy arrives. Bind is unacknowledged UDP,
/// so the first data packets may race the server processing the Binds.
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
fn direct_attempt_reaches_peer_and_never_registers_with_relay() {
    let mut relay = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).unwrap();
    let relay_addr = relay.local_addr().unwrap();
    let shared = token(0xab);
    let placeholder: SocketAddr = "127.0.0.1:9".parse().unwrap();

    let mut a =
        PunchFallback::new("127.0.0.1:0", relay_addr, placeholder, shared.clone(), 3).unwrap();
    let mut b = PunchFallback::new("127.0.0.1:0", relay_addr, placeholder, shared, 3).unwrap();
    let a_punch_addr = a.punch().local_addr().unwrap();
    let b_punch_addr = b.punch().local_addr().unwrap();
    assert_ne!(
        a.direct_socket().local_addr().unwrap(),
        a.relay().local_addr().unwrap()
    );
    assert_eq!(a.peer_addr(), placeholder);
    a.set_peer_addr(b_punch_addr);
    b.set_peer_addr(a_punch_addr);
    assert_eq!(a.peer_addr(), b_punch_addr);

    // Steps are run one at a time on one thread: a's first request is already
    // queued when b first polls, and b's request is queued when a polls again.
    let mut direct_a = None;
    let mut direct_b = None;
    for _ in 0..8 {
        if direct_a.is_none() {
            match a.attempt_direct(Duration::from_millis(80)).unwrap() {
                FallbackOutcome::Direct { addr } => direct_a = Some(addr),
                FallbackOutcome::Pending => {}
                FallbackOutcome::RelayReady => {
                    panic!("a upgraded to relay despite a reachable peer")
                }
            }
        }
        if direct_b.is_none() {
            match b.attempt_direct(Duration::from_millis(80)).unwrap() {
                FallbackOutcome::Direct { addr } => direct_b = Some(addr),
                FallbackOutcome::Pending => {}
                FallbackOutcome::RelayReady => {
                    panic!("b upgraded to relay despite a reachable peer")
                }
            }
        }
        if direct_a.is_some() && direct_b.is_some() {
            break;
        }
    }
    let direct_a = direct_a.expect("a reaches b directly");
    let direct_b = direct_b.expect("b reaches a directly");
    assert_eq!(direct_a, b_punch_addr);
    assert_eq!(direct_b, a_punch_addr);
    assert_eq!(a.attempts_left(), 1);
    assert_eq!(b.attempts_left(), 2);
    assert_eq!(a.direct_addr(), Some(direct_a));
    assert_eq!(b.direct_addr(), Some(direct_b));
    assert!(!a.using_relay());
    assert!(!b.using_relay());

    // Repeated steps keep reporting the direct path and do not consume attempts.
    assert_eq!(
        a.attempt_direct(Duration::from_millis(200)).unwrap(),
        FallbackOutcome::Direct { addr: direct_a }
    );
    assert_eq!(
        b.attempt_direct(Duration::from_millis(200)).unwrap(),
        FallbackOutcome::Direct { addr: direct_b }
    );
    assert_eq!(a.attempts_left(), 1);
    assert_eq!(b.attempts_left(), 2);

    // The relay server never saw a Bind, a session or any datagram.
    assert_eq!(relay.session_count(), 0);
    assert_eq!(
        relay.poll_once(Duration::from_millis(80)).unwrap(),
        RelayEvent::Timeout
    );
    assert_eq!(relay.session_count(), 0);

    // Business data flows on the punched socket, not through the relay.
    a.direct_socket()
        .send_to(b"direct business", direct_a)
        .unwrap();
    b.direct_socket()
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut buf = [0u8; 256];
    let from = loop {
        let (len, from) = b.direct_socket().recv_from(&mut buf).unwrap();
        if &buf[..len] == b"direct business" {
            break from;
        }
    };
    assert_eq!(from, a_punch_addr);
    assert_eq!(relay.session_count(), 0);

    let debug = format!("{a:?}");
    assert!(debug.contains("redacted"));
    assert!(!debug.contains("171"));
    assert!(!debug.contains("abab"));
}

#[test]
fn exhausted_direct_attempts_upgrade_to_relay_and_data_round_trips() {
    let harness = RelayThread::start(RelayConfig::default());
    let shared = token(0x42);
    let blackhole = dead_addr();

    let mut a =
        PunchFallback::new("127.0.0.1:0", harness.addr, blackhole, shared.clone(), 2).unwrap();
    let mut b = PunchFallback::new("127.0.0.1:0", harness.addr, blackhole, shared, 2).unwrap();
    assert_eq!(a.attempts_left(), 2);
    assert_eq!(a.peer_addr(), blackhole);
    assert_eq!(a.relay().relay_addr(), harness.addr);

    // First failed attempt: still direct, one attempt left, relay not registered.
    assert_eq!(
        a.attempt_direct(Duration::from_millis(60)).unwrap(),
        FallbackOutcome::Pending
    );
    assert_eq!(a.attempts_left(), 1);
    assert!(!a.using_relay());
    assert_eq!(a.direct_addr(), None);

    // Last allowed attempt fails: automatic upgrade sends the relay Bind.
    assert_eq!(
        a.attempt_direct(Duration::from_millis(60)).unwrap(),
        FallbackOutcome::RelayReady
    );
    assert_eq!(a.attempts_left(), 0);
    assert!(a.using_relay());
    assert_eq!(a.direct_addr(), None);

    // Further steps stay in RelayReady immediately: no punch wait, no re-register.
    let start = Instant::now();
    assert_eq!(
        a.attempt_direct(Duration::from_secs(5)).unwrap(),
        FallbackOutcome::RelayReady
    );
    assert!(start.elapsed() < Duration::from_millis(200));
    assert_eq!(a.attempts_left(), 0);

    let mut b_upgraded = false;
    for _ in 0..2 {
        match b.attempt_direct(Duration::from_millis(60)).unwrap() {
            FallbackOutcome::Pending => {}
            FallbackOutcome::RelayReady => {
                b_upgraded = true;
                break;
            }
            FallbackOutcome::Direct { addr } => {
                panic!("unreachable peer reported direct at {addr}")
            }
        }
    }
    assert!(b_upgraded);
    assert!(b.using_relay());
    assert_eq!(b.attempts_left(), 0);
    assert_eq!(b.relay().relay_addr(), harness.addr);

    // Business data now round-trips through the relay server thread.
    relay_round_trip(a.relay(), b.relay(), b"upgraded to relay");
    relay_round_trip(b.relay(), a.relay(), b"relay reply");
    let max = vec![0x5au8; MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN];
    relay_round_trip(a.relay(), b.relay(), &max);
    relay_round_trip(a.relay(), b.relay(), b"");

    let start = Instant::now();
    drop(harness);
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn attempt_bounds_reject_zero_and_overflow_and_zero_timeout_consumes_attempt() {
    let (relay_sink, relay_addr) = silent_socket();
    let shared = token(1);
    let (blackhole, blackhole_addr) = silent_socket();

    // 0 and values above the ceiling are rejected; 1 and the ceiling are accepted.
    for bad in [0, MAX_DIRECT_ATTEMPTS + 1, u32::MAX] {
        let result = PunchFallback::new(
            "127.0.0.1:0",
            relay_addr,
            blackhole_addr,
            shared.clone(),
            bad,
        );
        assert!(
            matches!(result, Err(NatError::InvalidConfig(_))),
            "max_direct_attempts={bad} was accepted"
        );
    }
    for good in [1, MAX_DIRECT_ATTEMPTS] {
        let fallback = PunchFallback::new(
            "127.0.0.1:0",
            relay_addr,
            blackhole_addr,
            shared.clone(),
            good,
        )
        .unwrap();
        assert_eq!(fallback.attempts_left(), good);
        assert!(!fallback.using_relay());
        assert_eq!(fallback.direct_addr(), None);
    }

    // timeout == 0 consumes one attempt per call without waiting.
    let mut fallback =
        PunchFallback::new("127.0.0.1:0", relay_addr, blackhole_addr, shared.clone(), 3).unwrap();
    let start = Instant::now();
    assert_eq!(
        fallback.attempt_direct(Duration::ZERO).unwrap(),
        FallbackOutcome::Pending
    );
    assert_eq!(fallback.attempts_left(), 2);
    assert!(!fallback.using_relay());
    assert_eq!(
        fallback.attempt_direct(Duration::ZERO).unwrap(),
        FallbackOutcome::Pending
    );
    assert_eq!(fallback.attempts_left(), 1);
    assert!(start.elapsed() < Duration::from_millis(500));

    // The final attempt really waits out its timeout on a silent (bound) peer,
    // then upgrades to the relay.
    let start = Instant::now();
    assert_eq!(
        fallback.attempt_direct(Duration::from_millis(70)).unwrap(),
        FallbackOutcome::RelayReady
    );
    let waited = start.elapsed();
    assert_eq!(fallback.attempts_left(), 0);
    assert!(fallback.using_relay());
    assert!(
        waited >= Duration::from_millis(40),
        "last attempt did not wait for its timeout: {waited:?}"
    );
    assert!(waited < Duration::from_secs(2));

    // RelayReady sent one real Bind packet to the relay address.
    let (bind, from) = read_packet(&relay_sink);
    assert_eq!(from, fallback.relay().local_addr().unwrap());
    assert_eq!(bind, raw_packet(1, [1; 16], &[]));

    // Repeated calls in RelayReady do not send a second Bind.
    assert_eq!(
        fallback.attempt_direct(Duration::from_millis(100)).unwrap(),
        FallbackOutcome::RelayReady
    );
    assert_no_packet(&relay_sink, Duration::from_millis(80));

    // Boundary: with one allowed attempt the first failure upgrades immediately.
    let mut single =
        PunchFallback::new("127.0.0.1:0", relay_addr, blackhole_addr, shared, 1).unwrap();
    let start = Instant::now();
    assert_eq!(
        single.attempt_direct(Duration::from_millis(60)).unwrap(),
        FallbackOutcome::RelayReady
    );
    let waited = start.elapsed();
    assert_eq!(single.attempts_left(), 0);
    assert!(single.using_relay());
    assert!(
        waited >= Duration::from_millis(30),
        "single attempt did not wait for its timeout: {waited:?}"
    );
    assert!(waited < Duration::from_secs(2));
    let (bind, from) = read_packet(&relay_sink);
    assert_eq!(from, single.relay().local_addr().unwrap());
    assert_eq!(bind, raw_packet(1, [1; 16], &[]));
    let _ = blackhole;
}

#[test]
fn relay_ready_is_not_registered_twice_and_registration_failure_stays_retryable() {
    let mut server = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).unwrap();
    let server_addr = server.local_addr().unwrap();
    let (_blackhole, blackhole_addr) = silent_socket();
    let mut fallback =
        PunchFallback::new("127.0.0.1:0", server_addr, blackhole_addr, token(5), 1).unwrap();
    assert_eq!(
        fallback.attempt_direct(Duration::from_millis(50)).unwrap(),
        FallbackOutcome::RelayReady
    );
    assert!(fallback.using_relay());
    assert_eq!(
        server.poll_once(Duration::from_secs(1)).unwrap(),
        RelayEvent::Registered
    );
    assert_eq!(server.session_count(), 1);

    // A second step in RelayReady sends nothing: no second Bind reaches the server.
    assert_eq!(
        fallback.attempt_direct(Duration::from_millis(50)).unwrap(),
        FallbackOutcome::RelayReady
    );
    assert_eq!(
        server.poll_once(Duration::from_millis(60)).unwrap(),
        RelayEvent::Timeout
    );
    assert_eq!(server.session_count(), 1);
    assert_eq!(
        server.expire_idle(Instant::now() + Duration::from_secs(3600)),
        1
    );

    // A relay address of the wrong family makes registration fail
    // deterministically: the error is reported, the relay phase is not entered
    // and the next call retries only the registration.
    let v6_relay: SocketAddr = "[::1]:9".parse().unwrap();
    let (_peer, peer_addr) = silent_socket();
    let mut broken = PunchFallback::new("127.0.0.1:0", v6_relay, peer_addr, token(6), 1).unwrap();
    assert!(!broken.using_relay());
    let first = broken.attempt_direct(Duration::from_millis(1));
    assert!(
        matches!(first, Err(NatError::Io(_))),
        "unexpected first outcome: {first:?}"
    );
    assert!(!broken.using_relay());
    assert_eq!(broken.attempts_left(), 0);
    let second = broken.attempt_direct(Duration::from_millis(50));
    assert!(
        matches!(second, Err(NatError::Io(_))),
        "unexpected second outcome: {second:?}"
    );
    assert!(!broken.using_relay());
    assert_eq!(broken.attempts_left(), 0);
}
