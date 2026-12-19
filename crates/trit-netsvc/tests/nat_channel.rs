//! Loopback tests of the NAT/UDP channel helper built on `trit-nat`: relay
//! fallback through a real `RelayServer` socket, direct punching between two
//! `NatUdpSession`s, token isolation, timeouts and configuration errors.

use std::net::{SocketAddr, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

use trit_nat::{
    NatError, RelayConfig, RelayEvent, RelayServer, MAX_RELAY_DATAGRAM, RELAY_HEADER_LEN,
};
use trit_netsvc::{
    establish_udp_channel, NatUdpConfig, NatUdpSession, NetServiceError, UdpChannel, UdpMode,
    UDP_CHANNEL_MAX_DATAGRAM,
};

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// A loopback address with nothing bound to it: direct attempts time out (or
/// report unreachable) and the fallback upgrades to the relay.
fn dead_addr() -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind probe socket");
    let addr = socket.local_addr().expect("probe addr");
    drop(socket);
    addr
}

fn relay_config(token: [u8; 16], attempts: u32, attempt_timeout: Duration) -> NatUdpConfig {
    NatUdpConfig::new(
        loopback(0),
        // relay address is filled in by the caller through `with_relay`
        loopback(9),
        dead_addr(),
        token,
        attempts,
    )
    .with_attempt_timeout(attempt_timeout)
}

trait WithRelay {
    fn with_relay(self, relay: SocketAddr) -> Self;
}

impl WithRelay for NatUdpConfig {
    fn with_relay(mut self, relay: SocketAddr) -> Self {
        self.relay_server = relay;
        self
    }
}

/// Send `payload` from `sender` and pump the relay server socket until
/// `receiver` gets it. Returns whether the payload arrived intact in time.
fn relay_round_trip(
    relay: &mut RelayServer,
    sender: &UdpChannel,
    receiver: &UdpChannel,
    payload: &[u8],
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        // Pump the relay a few steps so queued Binds and Data packets are
        // processed, then try to receive on the peer.
        for _ in 0..4 {
            match relay
                .poll_once(Duration::from_millis(5))
                .expect("relay poll")
            {
                RelayEvent::Timeout
                | RelayEvent::Registered
                | RelayEvent::Forwarded
                | RelayEvent::Ignored => {}
            }
        }
        if let Some(received) = receiver.recv(Duration::from_millis(5)).expect("recv") {
            return received == payload;
        }
        sender.send(payload).expect("send");
        if Instant::now() >= deadline {
            return false;
        }
    }
}

#[test]
fn relay_fallback_channel_round_trips_datagrams() {
    let mut relay = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).expect("relay");
    let relay_addr = relay.local_addr().expect("relay addr");
    let shared = [0x42u8; 16];

    let config_a = relay_config(shared, 1, Duration::from_millis(20)).with_relay(relay_addr);
    let config_b = relay_config(shared, 1, Duration::from_millis(20)).with_relay(relay_addr);
    // Debug output redacts the token.
    let debug = format!("{config_a:?}");
    assert!(debug.contains("redacted"));
    assert!(!debug.contains("4242"));

    // Direct candidate is dead: after the single allowed attempt the fallback
    // registers with the relay and yields a Relay channel.
    let a = establish_udp_channel(&config_a).expect("channel a");
    let b = establish_udp_channel(&config_b).expect("channel b");
    assert_eq!(a.mode(), UdpMode::Relay);
    assert_eq!(b.mode(), UdpMode::Relay);
    assert_eq!(a.peer_addr(), relay_addr);
    assert_eq!(b.peer_addr(), relay_addr);
    assert_eq!(a.relay_addr(), relay_addr);
    assert_eq!(b.relay_addr(), relay_addr);
    assert_eq!(a.max_payload(), MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN);
    assert_eq!(b.max_payload(), MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN);
    let local_a = a.local_addr().expect("local addr a");
    let local_b = b.local_addr().expect("local addr b");
    assert_ne!(local_a, local_b);

    // Nothing has reached the relay yet: no data is delivered to the peer.
    assert_eq!(b.recv(Duration::from_millis(5)).expect("recv"), None);

    // Real UDP datagrams round-trip through the relay server socket.
    assert!(relay_round_trip(&mut relay, &a, &b, b"hello over relay"));
    assert!(relay_round_trip(&mut relay, &b, &a, b"relay reply"));
    // Empty and maximum-size payloads round-trip too.
    assert!(relay_round_trip(&mut relay, &a, &b, b""));
    let max_payload = vec![0x5au8; a.max_payload()];
    assert!(relay_round_trip(&mut relay, &a, &b, &max_payload));
    assert_eq!(
        relay.session_count(),
        1,
        "both channels share one relay session (same token)"
    );

    // One byte over the payload budget is refused before sending.
    match a.send(&vec![0u8; a.max_payload() + 1]) {
        Err(NetServiceError::Nat(NatError::TooLarge)) => {}
        other => panic!("expected NatError::TooLarge, got {other:?}"),
    }

    // Receiving with nothing queued times out cleanly and honours the budget.
    let start = Instant::now();
    assert_eq!(
        a.recv(Duration::from_millis(30)).expect("recv timeout"),
        None
    );
    let waited = start.elapsed();
    assert!(
        waited >= Duration::from_millis(20),
        "recv returned too early: {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(2),
        "recv waited too long: {waited:?}"
    );
    assert_eq!(a.recv(Duration::ZERO).expect("zero recv"), None);
}

#[test]
fn relay_sessions_are_isolated_by_token() {
    let mut relay = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).expect("relay");
    let relay_addr = relay.local_addr().expect("relay addr");
    let a = establish_udp_channel(
        &relay_config([0x11u8; 16], 1, Duration::from_millis(10)).with_relay(relay_addr),
    )
    .expect("channel a");
    let b = establish_udp_channel(
        &relay_config([0x22u8; 16], 1, Duration::from_millis(10)).with_relay(relay_addr),
    )
    .expect("channel b");
    assert_eq!(a.mode(), UdpMode::Relay);
    assert_eq!(b.mode(), UdpMode::Relay);

    // Both peers bind their own relay sessions; data sent by `a` has no
    // second registered endpoint in its session and must never reach `b`.
    for _ in 0..6 {
        a.send(b"secret for token a").expect("send");
        for _ in 0..3 {
            let _ = relay
                .poll_once(Duration::from_millis(5))
                .expect("relay poll");
        }
        assert_eq!(
            b.recv(Duration::from_millis(5)).expect("recv b"),
            None,
            "token b must not receive token a traffic"
        );
    }
    assert_eq!(relay.session_count(), 2);
}

#[test]
fn direct_punch_channel_round_trips_without_relay() {
    let relay = RelayServer::bind("127.0.0.1:0", RelayConfig::default()).expect("relay");
    let relay_addr = relay.local_addr().expect("relay addr");
    let shared = [0x77u8; 16];
    let placeholder = loopback(9);

    let config_a = NatUdpConfig::new(loopback(0), relay_addr, placeholder, shared, 3)
        .with_attempt_timeout(Duration::from_millis(300));
    let config_b = NatUdpConfig::new(loopback(0), relay_addr, placeholder, shared, 3)
        .with_attempt_timeout(Duration::from_millis(300));
    let mut session_a = NatUdpSession::bind(&config_a).expect("bind a");
    let mut session_b = NatUdpSession::bind(&config_b).expect("bind b");
    let addr_a = session_a.local_punch_addr().expect("punch addr a");
    let addr_b = session_b.local_punch_addr().expect("punch addr b");
    assert_ne!(addr_a, addr_b);
    assert_eq!(session_a.attempts_left(), 3);
    assert_eq!(session_b.attempts_left(), 3);
    assert_eq!(session_a.peer_addr(), placeholder);

    // Exchange candidates (as signalling over the TLS loop would) and punch
    // both sides concurrently so each answers the other's request.
    session_a.set_peer_addr(addr_b);
    session_b.set_peer_addr(addr_a);
    assert_eq!(session_a.peer_addr(), addr_b);
    assert_eq!(session_b.peer_addr(), addr_a);
    let handle_b = thread::spawn(move || session_b.establish());
    let channel_a = session_a.establish().expect("channel a");
    let channel_b = handle_b.join().expect("punch thread").expect("channel b");

    assert_eq!(channel_a.mode(), UdpMode::Direct);
    assert_eq!(channel_b.mode(), UdpMode::Direct);
    assert_eq!(channel_a.peer_addr(), addr_b);
    assert_eq!(channel_b.peer_addr(), addr_a);
    assert_eq!(channel_a.local_addr().expect("local a"), addr_a);
    assert_eq!(channel_b.local_addr().expect("local b"), addr_b);
    assert_eq!(channel_a.relay_addr(), relay_addr);
    assert_eq!(channel_a.max_payload(), UDP_CHANNEL_MAX_DATAGRAM);

    // Business datagrams flow directly in both directions. Stray punch
    // packets left on the shared socket are skipped transparently.
    channel_a.send(b"direct ping").expect("send ping");
    assert_eq!(
        channel_b.recv(Duration::from_secs(1)).expect("recv ping"),
        Some(b"direct ping".to_vec())
    );
    channel_b.send(b"direct pong").expect("send pong");
    assert_eq!(
        channel_a.recv(Duration::from_secs(1)).expect("recv pong"),
        Some(b"direct pong".to_vec())
    );

    // Timeouts, zero timeout and size limits behave explicitly.
    assert_eq!(
        channel_a.recv(Duration::from_millis(25)).expect("timeout"),
        None
    );
    assert_eq!(channel_b.recv(Duration::ZERO).expect("zero"), None);
    match channel_a.send(&vec![0u8; UDP_CHANNEL_MAX_DATAGRAM + 1]) {
        Err(NetServiceError::Nat(NatError::TooLarge)) => {}
        other => panic!("expected NatError::TooLarge, got {other:?}"),
    }
    let max_payload = vec![0x3cu8; UDP_CHANNEL_MAX_DATAGRAM];
    channel_a.send(&max_payload).expect("send max payload");
    assert_eq!(
        channel_b.recv(Duration::from_secs(1)).expect("recv max"),
        Some(max_payload)
    );
    // Foreign datagrams (from a socket that is not the observed peer) are
    // ignored while waiting within the same deadline.
    let stranger = UdpSocket::bind("127.0.0.1:0").expect("stranger socket");
    stranger
        .send_to(b"not the peer", channel_a.local_addr().expect("local a"))
        .expect("stranger send");
    assert_eq!(
        channel_a.recv(Duration::from_millis(40)).expect("recv"),
        None
    );

    // The relay server was never registered or contacted.
    assert_eq!(relay.session_count(), 0);
}

#[test]
fn nat_channel_configuration_errors_are_explicit() {
    let relay = loopback(4000);
    let peer = loopback(5000);
    let bind = loopback(0);

    for bad in [0u32, 17, u32::MAX] {
        let config = NatUdpConfig::new(bind, relay, peer, [1; 16], bad);
        assert!(matches!(config.validate(), Err(NetServiceError::Config(_))));
        assert!(matches!(
            establish_udp_channel(&config),
            Err(NetServiceError::Config(_))
        ));
        assert!(matches!(
            NatUdpSession::bind(&config),
            Err(NetServiceError::Config(_))
        ));
    }
    // Mixed address families are refused before any socket is bound.
    let mixed_relay = NatUdpConfig::new(bind, "[::1]:4000".parse().unwrap(), peer, [1; 16], 2);
    assert!(matches!(
        establish_udp_channel(&mixed_relay),
        Err(NetServiceError::Config(_))
    ));
    let mixed_peer = NatUdpConfig::new(bind, relay, "[::1]:5000".parse().unwrap(), [1; 16], 2);
    assert!(matches!(
        establish_udp_channel(&mixed_peer),
        Err(NetServiceError::Config(_))
    ));
    // An absurd timeout is refused too.
    let huge = NatUdpConfig::new(bind, relay, peer, [1; 16], 2).with_attempt_timeout(Duration::MAX);
    assert!(matches!(
        establish_udp_channel(&huge),
        Err(NetServiceError::Config(_))
    ));
    // Boundaries are accepted by validation.
    for good in [1, 16] {
        let config = NatUdpConfig::new(bind, relay, peer, [1; 16], good);
        assert!(config.validate().is_ok());
    }
}
