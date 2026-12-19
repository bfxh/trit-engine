use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::thread;
use std::time::Duration;

use trit_nat::{
    decode_binding_response, discover_mapped, encode_binding_request, NatError, BINDING_ERROR,
    BINDING_REQUEST, BINDING_SUCCESS, HEADER_LEN, MAGIC_COOKIE,
};

fn xor_mapped_attr(txid: [u8; 12], addr: SocketAddr) -> Vec<u8> {
    let mut value = Vec::new();
    value.push(0);
    match addr {
        SocketAddr::V4(v4) => {
            value.push(1);
            value.extend_from_slice(&(v4.port() ^ 0x2112).to_be_bytes());
            let masked = u32::from(*v4.ip()) ^ MAGIC_COOKIE;
            value.extend_from_slice(&masked.to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            value.push(2);
            value.extend_from_slice(&(v6.port() ^ 0x2112).to_be_bytes());
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(&txid);
            for (index, byte) in v6.ip().octets().iter().enumerate() {
                value.push(byte ^ mask[index]);
            }
        }
    }
    let mut attr = Vec::new();
    attr.extend_from_slice(&0x0020u16.to_be_bytes());
    attr.extend_from_slice(&(value.len() as u16).to_be_bytes());
    attr.extend_from_slice(&value);
    attr
}

fn error_attr(code: u16) -> Vec<u8> {
    let class = (code / 100) as u8;
    let number = (code % 100) as u8;
    let mut attr = Vec::new();
    attr.extend_from_slice(&0x0009u16.to_be_bytes());
    attr.extend_from_slice(&4u16.to_be_bytes());
    attr.extend_from_slice(&[0, 0, class & 0x07, number]);
    attr
}

fn response(message_type: u16, txid: [u8; 12], attrs: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; HEADER_LEN];
    out[0..2].copy_from_slice(&message_type.to_be_bytes());
    out[2..4].copy_from_slice(&(attrs.len() as u16).to_be_bytes());
    out[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out[8..20].copy_from_slice(&txid);
    out.extend_from_slice(attrs);
    out
}

fn parse_request(bytes: &[u8]) -> [u8; 12] {
    assert_eq!(bytes.len(), 20);
    assert_eq!(&bytes[0..2], &BINDING_REQUEST.to_be_bytes());
    assert_eq!(&bytes[2..4], &[0, 0]);
    assert_eq!(&bytes[4..8], &MAGIC_COOKIE.to_be_bytes());
    let mut txid = [0u8; 12];
    txid.copy_from_slice(&bytes[8..20]);
    txid
}

fn fake_server(mapped: SocketAddr, ignore_first: usize) -> (SocketAddr, thread::JoinHandle<()>) {
    let server = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let addr = server.local_addr().unwrap();
    let handle = thread::spawn(move || {
        for _ in 0..=ignore_first {
            let mut buf = [0u8; 512];
            let (len, from) = server.recv_from(&mut buf).unwrap();
            let txid = parse_request(&buf[..len]);
            if ignore_first > 0 {
                let _ = txid;
                break;
            }
            let mapped = mapped;
            let attr = xor_mapped_attr(txid, mapped);
            let msg = response(BINDING_SUCCESS, txid, &attr);
            server.send_to(&msg, from).unwrap();
        }
        if ignore_first > 0 {
            let mut buf = [0u8; 512];
            let (len, from) = server.recv_from(&mut buf).unwrap();
            let txid = parse_request(&buf[..len]);
            let attr = xor_mapped_attr(txid, mapped);
            let msg = response(BINDING_SUCCESS, txid, &attr);
            server.send_to(&msg, from).unwrap();
        }
    });
    (addr, handle)
}

#[test]
fn decodes_ipv4_ipv6_and_ignores_unknown_attributes() {
    let txid = [0x11; 12];
    let v4: SocketAddr = "192.0.2.10:32853".parse().unwrap();
    let mut attrs = vec![0x80, 0x22, 0, 4, 1, 2, 3, 4];
    attrs.extend_from_slice(&xor_mapped_attr(txid, v4));
    let msg = response(BINDING_SUCCESS, txid, &attrs);
    assert_eq!(decode_binding_response(&msg, txid).unwrap(), v4);

    let v6: SocketAddr = "[2001:db8::1234]:45678".parse().unwrap();
    let msg = response(BINDING_SUCCESS, txid, &xor_mapped_attr(txid, v6));
    assert_eq!(decode_binding_response(&msg, txid).unwrap(), v6);
}

#[test]
fn rejects_malformed_and_wrong_transaction_responses() {
    let txid = [0x22; 12];
    let addr: SocketAddr = "198.51.100.2:9999".parse().unwrap();
    let good = response(BINDING_SUCCESS, txid, &xor_mapped_attr(txid, addr));
    assert_eq!(decode_binding_response(&good, txid).unwrap(), addr);

    assert!(matches!(
        decode_binding_response(&good, [0x23; 12]),
        Err(NatError::InvalidPacket(_))
    ));
    assert!(matches!(
        decode_binding_response(&good[..good.len() - 1], txid),
        Err(NatError::InvalidPacket(_))
    ));
    let mut bad_magic = good.clone();
    bad_magic[4] ^= 1;
    assert!(decode_binding_response(&bad_magic, txid).is_err());
    let mut trailing = good.clone();
    trailing.extend_from_slice(&[0, 0, 0, 0]);
    assert!(decode_binding_response(&trailing, txid).is_err());
    let mut bad_len = good.clone();
    bad_len[3] = 1;
    assert!(decode_binding_response(&bad_len, txid).is_err());
    assert!(matches!(
        decode_binding_response(&[0u8; 4], txid),
        Err(NatError::InvalidPacket(_))
    ));
    assert!(matches!(
        decode_binding_response(&[0u8; 2000], txid),
        Err(NatError::InvalidPacket(_))
    ));
    assert!(matches!(
        decode_binding_response(&response(BINDING_REQUEST, txid, &[]), txid),
        Err(NatError::InvalidPacket(_))
    ));

    let no_mapped = response(BINDING_SUCCESS, txid, &[]);
    assert!(matches!(
        decode_binding_response(&no_mapped, txid),
        Err(NatError::InvalidPacket(_))
    ));
    let mut duplicate = xor_mapped_attr(txid, addr);
    duplicate.extend_from_slice(&xor_mapped_attr(txid, addr));
    assert!(matches!(
        decode_binding_response(&response(BINDING_SUCCESS, txid, &duplicate), txid),
        Err(NatError::InvalidPacket(_))
    ));
    let mut bad_family = xor_mapped_attr(txid, addr);
    bad_family[4 + 1] = 3;
    assert!(matches!(
        decode_binding_response(&response(BINDING_SUCCESS, txid, &bad_family), txid),
        Err(NatError::InvalidPacket(_))
    ));
    let mut bad_v6_len = xor_mapped_attr(txid, v6());
    bad_v6_len.truncate(4 + 4 + 8);
    bad_v6_len[2..4].copy_from_slice(&12u16.to_be_bytes());
    assert!(matches!(
        decode_binding_response(&response(BINDING_SUCCESS, txid, &bad_v6_len), txid),
        Err(NatError::InvalidPacket(_))
    ));
    assert!(matches!(
        decode_binding_response(&response(BINDING_ERROR, txid, &error_attr(400)), txid),
        Err(NatError::StunError { code: 400 })
    ));
    assert!(matches!(
        decode_binding_response(&response(BINDING_ERROR, txid, &[]), txid),
        Err(NatError::InvalidPacket(_))
    ));
}

fn v6() -> SocketAddr {
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 1234)
}

#[test]
fn discovers_mapped_ipv4_address_from_a_fake_stun_server() {
    let external: SocketAddr = "198.51.100.7:54321".parse().unwrap();
    let (server, handle) = fake_server(external, 0);
    let binding = discover_mapped(server, Duration::from_secs(1)).unwrap();
    assert_eq!(binding.mapped, external);
    assert_eq!(binding.server, server);
    handle.join().unwrap();
}

#[test]
fn retries_once_when_the_first_reply_is_ignored() {
    let external: SocketAddr = "203.0.113.8:40000".parse().unwrap();
    let (server, handle) = fake_server(external, 1);
    let binding = discover_mapped(server, Duration::from_millis(1200)).unwrap();
    assert_eq!(binding.mapped, external);
    handle.join().unwrap();
}

#[test]
fn timeout_error_response_and_ignored_garbage_are_explicit() {
    let sink = UdpSocket::bind("127.0.0.1:0").unwrap();
    let start = std::time::Instant::now();
    assert!(matches!(
        discover_mapped(sink.local_addr().unwrap(), Duration::from_millis(90)),
        Err(NatError::Timeout)
    ));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(matches!(
        discover_mapped(sink.local_addr().unwrap(), Duration::ZERO),
        Err(NatError::Timeout)
    ));

    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let addr = server.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut buf = [0u8; 256];
        let (len, from) = server.recv_from(&mut buf).unwrap();
        let txid = parse_request(&buf[..len]);
        server.send_to(b"garbage", from).unwrap();
        let msg = response(BINDING_ERROR, txid, &error_attr(400));
        server.send_to(&msg, from).unwrap();
    });
    assert!(matches!(
        discover_mapped(addr, Duration::from_secs(1)),
        Err(NatError::StunError { code: 400 })
    ));
    handle.join().unwrap();

    let txid = [0x33; 12];
    let request = encode_binding_request(txid);
    assert_eq!(&request[8..], &txid);
}
