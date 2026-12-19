use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, UdpSocket};
use std::time::{Duration, Instant};

use crate::NatError;

/// Fixed STUN header length in bytes.
pub const HEADER_LEN: usize = 20;
/// RFC 5389 magic cookie.
pub const MAGIC_COOKIE: u32 = 0x2112_a442;
/// Binding request message type.
pub const BINDING_REQUEST: u16 = 0x0001;
/// Binding success response message type.
pub const BINDING_SUCCESS: u16 = 0x0101;
/// Binding error response message type.
pub const BINDING_ERROR: u16 = 0x0111;
/// XOR-MAPPED-ADDRESS attribute type.
pub const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
/// ERROR-CODE attribute type.
pub const ATTR_ERROR_CODE: u16 = 0x0009;
/// Largest accepted STUN datagram.
pub const MAX_STUN_BYTES: usize = 1500;
const ATTEMPTS: u32 = 3;

/// Result of a successful mapped-address probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StunBinding {
    /// Public address the STUN server observed.
    pub mapped: SocketAddr,
    /// STUN server that answered.
    pub server: SocketAddr,
}

/// Encodes a minimal Binding request with no attributes.
pub fn encode_binding_request(transaction_id: [u8; 12]) -> [u8; HEADER_LEN] {
    let mut out = [0u8; HEADER_LEN];
    out[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    out[2..4].copy_from_slice(&0u16.to_be_bytes());
    out[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out[8..20].copy_from_slice(&transaction_id);
    out
}

/// Decodes a strict Binding success or error response for `expected_transaction`.
///
/// The message type, cookie, declared length, attribute padding, source tuple
/// and transaction id are all validated before any address is returned.
pub fn decode_binding_response(
    bytes: &[u8],
    expected_transaction: [u8; 12],
) -> Result<SocketAddr, NatError> {
    if bytes.len() > MAX_STUN_BYTES {
        return Err(NatError::InvalidPacket("datagram exceeds limit"));
    }
    if bytes.len() < HEADER_LEN {
        return Err(NatError::InvalidPacket("short header"));
    }
    let message_type = u16::from_be_bytes([bytes[0], bytes[1]]);
    if message_type & 0xc000 != 0 {
        return Err(NatError::InvalidPacket("non-zero leading type bits"));
    }
    let declared = usize::from(u16::from_be_bytes([bytes[2], bytes[3]]));
    if declared % 4 != 0 {
        return Err(NatError::InvalidPacket("length not 4-byte aligned"));
    }
    if declared != bytes.len() - HEADER_LEN {
        return Err(NatError::InvalidPacket("length does not match datagram"));
    }
    let cookie = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if cookie != MAGIC_COOKIE {
        return Err(NatError::InvalidPacket("wrong magic cookie"));
    }
    if bytes[8..20] != expected_transaction {
        return Err(NatError::InvalidPacket("transaction id mismatch"));
    }
    if message_type != BINDING_SUCCESS && message_type != BINDING_ERROR {
        return Err(NatError::InvalidPacket("not a binding response"));
    }

    let mut mapped: Option<SocketAddr> = None;
    let mut error_code: Option<u16> = None;
    let mut pos = HEADER_LEN;
    while pos < bytes.len() {
        if pos + 4 > bytes.len() {
            return Err(NatError::InvalidPacket("truncated attribute header"));
        }
        let attr_type = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]);
        let attr_len = usize::from(u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]));
        let value_start = pos + 4;
        let value_end = value_start
            .checked_add(attr_len)
            .ok_or(NatError::InvalidPacket("attribute length overflow"))?;
        if value_end > bytes.len() {
            return Err(NatError::InvalidPacket("truncated attribute value"));
        }
        let padded = attr_len
            .checked_add(3)
            .map(|len| len & !3)
            .ok_or(NatError::InvalidPacket("attribute padding overflow"))?;
        let next = value_start
            .checked_add(padded)
            .ok_or(NatError::InvalidPacket("attribute padding overflow"))?;
        if next > bytes.len() {
            return Err(NatError::InvalidPacket("missing attribute padding"));
        }
        let value = &bytes[value_start..value_end];
        match attr_type {
            ATTR_XOR_MAPPED_ADDRESS => {
                if message_type != BINDING_SUCCESS {
                    return Err(NatError::InvalidPacket("mapped address on error response"));
                }
                if mapped.is_some() {
                    return Err(NatError::InvalidPacket("duplicate mapped address"));
                }
                mapped = Some(decode_xor_mapped(value, expected_transaction)?);
            }
            ATTR_ERROR_CODE => {
                if value.len() < 4 || value[1] > 9 {
                    return Err(NatError::InvalidPacket("malformed error code"));
                }
                let class = u16::from(value[2] & 0x07);
                let number = u16::from(value[3]);
                if !(3..=6).contains(&class) || number > 99 {
                    return Err(NatError::InvalidPacket("malformed error code"));
                }
                error_code = Some(class * 100 + number);
            }
            _ => {}
        }
        pos = next;
    }

    if message_type == BINDING_ERROR {
        return Err(NatError::StunError {
            code: error_code.ok_or(NatError::InvalidPacket("missing error code"))?,
        });
    }
    mapped.ok_or(NatError::InvalidPacket("missing mapped address"))
}

fn decode_xor_mapped(value: &[u8], transaction_id: [u8; 12]) -> Result<SocketAddr, NatError> {
    if value.len() < 4 {
        return Err(NatError::InvalidPacket("short mapped address"));
    }
    if value[0] != 0 {
        return Err(NatError::InvalidPacket("non-zero mapped reserved byte"));
    }
    let xport = u16::from_be_bytes([value[2], value[3]]);
    let port = xport ^ ((MAGIC_COOKIE >> 16) as u16);
    match value[1] {
        0x01 => {
            if value.len() != 8 {
                return Err(NatError::InvalidPacket("bad ipv4 mapped length"));
            }
            let xaddr = u32::from_be_bytes([value[4], value[5], value[6], value[7]]);
            let addr = Ipv4Addr::from(xaddr ^ MAGIC_COOKIE);
            Ok(SocketAddr::V4(SocketAddrV4::new(addr, port)))
        }
        0x02 => {
            if value.len() != 20 {
                return Err(NatError::InvalidPacket("bad ipv6 mapped length"));
            }
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(&transaction_id);
            let mut addr = [0u8; 16];
            for (index, byte) in value[4..20].iter().enumerate() {
                addr[index] = byte ^ mask[index];
            }
            Ok(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(addr),
                port,
                0,
                0,
            )))
        }
        _ => Err(NatError::InvalidPacket("unsupported address family")),
    }
}

/// Asks `stun_server` for the address it observes for a fresh wildcard UDP socket.
///
/// The retry window is one overall `timeout`, split across at most three sends.
/// Replies from any other source are ignored. A zero timeout returns
/// [`NatError::Timeout`] without touching the network.
pub fn discover_mapped(
    stun_server: SocketAddr,
    timeout: Duration,
) -> Result<StunBinding, NatError> {
    if timeout.is_zero() {
        return Err(NatError::Timeout);
    }
    let mut transaction = [0u8; 12];
    getrandom::fill(&mut transaction).map_err(|_| NatError::Random)?;
    let bind_addr: SocketAddr = match stun_server {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let socket = UdpSocket::bind(bind_addr)?;
    let request = encode_binding_request(transaction);
    let start = Instant::now();

    for attempt in 0..ATTEMPTS {
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Err(NatError::Timeout);
        }
        socket.send_to(&request, stun_server)?;
        let attempts_left = ATTEMPTS - attempt;
        let slice = remaining / attempts_left;
        let attempt_end = Instant::now()
            .checked_add(slice.max(Duration::from_millis(1)))
            .unwrap_or_else(Instant::now);
        loop {
            let now = Instant::now();
            if now >= attempt_end || now.duration_since(start) >= timeout {
                break;
            }
            let wait = attempt_end
                .saturating_duration_since(now)
                .min(timeout.saturating_sub(now.duration_since(start)));
            if wait.is_zero() {
                break;
            }
            socket.set_read_timeout(Some(wait))?;
            let mut buf = [0u8; MAX_STUN_BYTES + 1];
            match socket.recv_from(&mut buf) {
                Ok((len, from)) => {
                    if from != stun_server {
                        continue;
                    }
                    match decode_binding_response(&buf[..len], transaction) {
                        Ok(mapped) => {
                            return Ok(StunBinding {
                                mapped,
                                server: stun_server,
                            });
                        }
                        Err(NatError::StunError { code }) => {
                            return Err(NatError::StunError { code });
                        }
                        Err(NatError::InvalidPacket(_)) => continue,
                        Err(error) => return Err(error),
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
    Err(NatError::Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_header_is_minimal_and_canonical() {
        let tx = [7u8; 12];
        let bytes = encode_binding_request(tx);
        assert_eq!(&bytes[0..2], &[0x00, 0x01]);
        assert_eq!(&bytes[2..4], &[0x00, 0x00]);
        assert_eq!(&bytes[4..8], &MAGIC_COOKIE.to_be_bytes());
        assert_eq!(&bytes[8..20], &tx);
    }

    #[test]
    fn mapped_ipv6_round_trip_uses_cookie_and_transaction_mask() {
        let tx = [0x5au8; 12];
        let addr = SocketAddr::new(IpAddr::V6("2001:db8:1234::abcd".parse().unwrap()), 45678);
        let mut mask = [0u8; 16];
        mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
        mask[4..].copy_from_slice(&tx);
        let SocketAddr::V6(v6) = addr else {
            unreachable!()
        };
        let mut value = vec![0, 0x02, 0, 0];
        let xport = addr.port() ^ ((MAGIC_COOKIE >> 16) as u16);
        value[2..4].copy_from_slice(&xport.to_be_bytes());
        for (index, byte) in v6.ip().octets().iter().enumerate() {
            value.push(byte ^ mask[index]);
        }
        let attr_len = value.len() as u16;
        let mut bytes = encode_binding_request(tx);
        bytes[0..2].copy_from_slice(&BINDING_SUCCESS.to_be_bytes());
        bytes[2..4].copy_from_slice(&(4 + attr_len).to_be_bytes());
        let mut message = bytes.to_vec();
        message.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
        message.extend_from_slice(&attr_len.to_be_bytes());
        message.extend_from_slice(&value);
        assert_eq!(decode_binding_response(&message, tx).unwrap(), addr);
    }
}
