use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use trit_nat::{PunchKind, PunchRole, PunchSocket, PunchToken, PUNCH_PACKET_LEN, PUNCH_VERSION};

fn token(byte: u8) -> PunchToken {
    PunchToken::from_bytes([byte; 16])
}

fn raw_packet(kind: u8, token_bytes: [u8; 16]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(PUNCH_PACKET_LEN);
    packet.extend_from_slice(b"TRITPNCH");
    packet.push(PUNCH_VERSION);
    packet.push(kind);
    packet.extend_from_slice(&token_bytes);
    packet
}

#[test]
fn request_is_answered_and_both_sides_observe_reachability() {
    let shared = token(7);
    let a = PunchSocket::bind("127.0.0.1:0", shared.clone()).unwrap();
    let b = PunchSocket::bind("127.0.0.1:0", shared).unwrap();
    let a_addr = a.local_addr().unwrap();
    let b_addr = b.local_addr().unwrap();

    a.send_punch(b_addr, PunchKind::Request).unwrap();
    let at_b = b
        .poll_once(Duration::from_secs(1))
        .unwrap()
        .expect("request reaches b");
    assert_eq!(
        at_b,
        trit_nat::PunchEvent {
            addr: a_addr,
            role: PunchRole::Responder
        }
    );
    let at_a = a
        .poll_once(Duration::from_secs(1))
        .unwrap()
        .expect("response reaches a");
    assert_eq!(
        at_a,
        trit_nat::PunchEvent {
            addr: b_addr,
            role: PunchRole::Initiator
        }
    );
    assert!(a.poll_once(Duration::from_millis(10)).unwrap().is_none());
    assert!(a.poll_once(Duration::ZERO).unwrap().is_none());
}

#[test]
fn wrong_token_and_malformed_packets_are_ignored_without_a_reply() {
    let b = PunchSocket::bind("127.0.0.1:0", token(1)).unwrap();
    let b_addr = b.local_addr().unwrap();
    let raw = UdpSocket::bind("127.0.0.1:0").unwrap();
    raw.set_read_timeout(Some(Duration::from_millis(80)))
        .unwrap();

    raw.send_to(&raw_packet(1, [2; 16]), b_addr).unwrap();
    raw.send_to(&raw_packet(1, [2; 16])[..25], b_addr).unwrap();
    let mut oversize = raw_packet(1, [1; 16]);
    oversize.push(0);
    raw.send_to(&oversize, b_addr).unwrap();
    let mut bad_version = raw_packet(1, [1; 16]);
    bad_version[8] = 2;
    raw.send_to(&bad_version, b_addr).unwrap();
    let mut bad_kind = raw_packet(9, [1; 16]);
    bad_kind[9] = 9;
    raw.send_to(&bad_kind, b_addr).unwrap();

    assert!(b.poll_once(Duration::from_millis(120)).unwrap().is_none());
    let mut buf = [0u8; 64];
    assert!(raw.recv_from(&mut buf).is_err());
}

#[test]
fn invalid_packets_followed_by_a_valid_request_are_skipped() {
    let b = PunchSocket::bind("127.0.0.1:0", token(3)).unwrap();
    let b_addr = b.local_addr().unwrap();
    let raw = UdpSocket::bind("127.0.0.1:0").unwrap();
    let raw_addr = raw.local_addr().unwrap();
    raw.send_to(b"junk", b_addr).unwrap();
    raw.send_to(&raw_packet(1, [4; 16]), b_addr).unwrap();
    raw.send_to(&raw_packet(1, [3; 16]), b_addr).unwrap();
    let event = b
        .poll_once(Duration::from_secs(1))
        .unwrap()
        .expect("valid packet after junk");
    assert_eq!(event.addr, raw_addr);
    assert_eq!(event.role, PunchRole::Responder);
    raw.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut reply = [0u8; PUNCH_PACKET_LEN + 1];
    let (len, from) = raw.recv_from(&mut reply).unwrap();
    assert_eq!(len, PUNCH_PACKET_LEN);
    assert_eq!(from, b_addr);
    assert_eq!(reply[9], 2);
    let mut expected = raw_packet(2, [3; 16]);
    expected.truncate(PUNCH_PACKET_LEN);
    assert_eq!(&reply[..len], expected.as_slice());
}

#[test]
fn tokens_are_random_redacted_and_bounded_by_source() {
    let first = PunchToken::generate().unwrap();
    let second = PunchToken::generate().unwrap();
    assert_ne!(first.as_bytes(), second.as_bytes());
    assert_eq!(first.as_bytes().len(), 16);
    assert_eq!(
        PunchToken::from_bytes(*first.as_bytes()).as_bytes(),
        first.as_bytes()
    );
    assert!(format!("{first:?}").contains("redacted"));
    assert!(!format!("{first:?}").contains(&format!("{:02x}", first.as_bytes()[0])));

    let a = PunchSocket::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        token(5),
    )
    .unwrap();
    assert!(a.local_addr().unwrap().ip().is_loopback());
}
