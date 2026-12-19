use std::fmt;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use crate::NatError;

const MAGIC: [u8; 8] = *b"TRITPNCH";
/// Wire version of punch packets.
pub const PUNCH_VERSION: u8 = 1;
/// Fixed encoded size: magic, version, kind and 128-bit token.
pub const PUNCH_PACKET_LEN: usize = 26;

/// Shared 128-bit session token exchanged out of band.
#[derive(Clone)]
pub struct PunchToken([u8; 16]);

impl fmt::Debug for PunchToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PunchToken(<redacted>)")
    }
}

impl PunchToken {
    /// Generates a token from the OS random source.
    pub fn generate() -> Result<Self, NatError> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| NatError::Random)?;
        Ok(Self(bytes))
    }

    /// Builds a token from caller-supplied bytes.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Raw token bytes for signalling over an authenticated channel.
    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// Which punch packet is being sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PunchKind {
    /// A peer asks the other side to open/confirm the path.
    Request = 1,
    /// A peer answers a received request.
    Response = 2,
}

/// How this side reached the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PunchRole {
    /// Our request was answered by the peer (we received a response).
    Initiator,
    /// The peer's request arrived and we answered it.
    Responder,
}

/// A validated packet proving the peer can reach this socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PunchEvent {
    /// Peer source address observed on the valid datagram.
    pub addr: SocketAddr,
    /// Which side initiated the exchange.
    pub role: PunchRole,
}

fn encode_punch(token: &PunchToken, kind: PunchKind) -> [u8; PUNCH_PACKET_LEN] {
    let mut out = [0u8; PUNCH_PACKET_LEN];
    out[..8].copy_from_slice(&MAGIC);
    out[8] = PUNCH_VERSION;
    out[9] = kind as u8;
    out[10..26].copy_from_slice(&token.0);
    out
}

pub(crate) fn constant_time_eq(left: &[u8; 16], right: &[u8; 16]) -> bool {
    let mut diff = 0u8;
    for index in 0..16 {
        diff |= left[index] ^ right[index];
    }
    diff == 0
}

fn decode_punch(bytes: &[u8], token: &PunchToken) -> Option<PunchKind> {
    if bytes.len() != PUNCH_PACKET_LEN || bytes[..8] != MAGIC || bytes[8] != PUNCH_VERSION {
        return None;
    }
    let mut candidate = [0u8; 16];
    candidate.copy_from_slice(&bytes[10..26]);
    if !constant_time_eq(&candidate, &token.0) {
        return None;
    }
    match bytes[9] {
        1 => Some(PunchKind::Request),
        2 => Some(PunchKind::Response),
        _ => None,
    }
}

/// A UDP socket that sends and validates fixed-size punch packets.
#[derive(Debug)]
pub struct PunchSocket {
    socket: UdpSocket,
    token: PunchToken,
}

impl PunchSocket {
    /// Binds a UDP socket for IPv4 or IPv6 with the shared session `token`.
    pub fn bind(addr: impl ToSocketAddrs, token: PunchToken) -> Result<Self, NatError> {
        let socket = UdpSocket::bind(addr)?;
        Ok(Self { socket, token })
    }

    /// Local socket address.
    pub fn local_addr(&self) -> Result<SocketAddr, NatError> {
        Ok(self.socket.local_addr()?)
    }

    /// Underlying UDP socket, for example to exchange business datagrams on a
    /// path that was confirmed by a previous [`PunchSocket::poll_once`] event.
    /// The socket is unconnected; punch packets and business datagrams share it.
    pub fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    /// Sends one fixed-size request or response to `peer`.
    pub fn send_punch(&self, peer: SocketAddr, kind: PunchKind) -> Result<(), NatError> {
        let packet = encode_punch(&self.token, kind);
        let sent = self.socket.send_to(&packet, peer)?;
        if sent != PUNCH_PACKET_LEN {
            return Err(NatError::Io(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "short UDP punch send",
            )));
        }
        Ok(())
    }

    /// Waits up to `timeout` for one valid punch packet.
    ///
    /// Invalid packets are ignored without a reply. A valid request receives
    /// one same-size response from this socket before `Responder` is returned.
    /// `timeout == 0` returns `Ok(None)` immediately.
    pub fn poll_once(&self, timeout: Duration) -> Result<Option<PunchEvent>, NatError> {
        if timeout.is_zero() {
            return Ok(None);
        }
        let start = Instant::now();
        loop {
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return Ok(None);
            }
            // Keep the wait non-zero: some platforms treat a zero socket
            // timeout as "block forever".
            let remaining = timeout
                .saturating_sub(elapsed)
                .max(Duration::from_millis(1));
            self.socket.set_read_timeout(Some(remaining))?;
            let mut buf = [0u8; PUNCH_PACKET_LEN + 1];
            match self.socket.recv_from(&mut buf) {
                Ok((len, addr)) => {
                    let Some(kind) = decode_punch(&buf[..len], &self.token) else {
                        continue;
                    };
                    match kind {
                        PunchKind::Request => {
                            let response = encode_punch(&self.token, PunchKind::Response);
                            let sent = self.socket.send_to(&response, addr)?;
                            if sent != PUNCH_PACKET_LEN {
                                return Err(NatError::Io(std::io::Error::new(
                                    std::io::ErrorKind::WriteZero,
                                    "short UDP punch response",
                                )));
                            }
                            return Ok(Some(PunchEvent {
                                addr,
                                role: PunchRole::Responder,
                            }));
                        }
                        PunchKind::Response => {
                            return Ok(Some(PunchEvent {
                                addr,
                                role: PunchRole::Initiator,
                            }));
                        }
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_layout_is_fixed_and_redacts_tokens() {
        let token = PunchToken::from_bytes([9; 16]);
        let packet = encode_punch(&token, PunchKind::Request);
        assert_eq!(packet.len(), PUNCH_PACKET_LEN);
        assert_eq!(&packet[..8], &MAGIC);
        assert_eq!(packet[8], PUNCH_VERSION);
        assert_eq!(packet[9], 1);
        assert_eq!(&packet[10..], &[9; 16]);
        assert_eq!(decode_punch(&packet, &token), Some(PunchKind::Request));
        let printed = format!("{token:?}");
        assert!(printed.contains("redacted"));
        assert!(!printed.contains("0909"));
    }

    #[test]
    fn decoder_rejects_wrong_token_length_version_kind_and_magic() {
        let token = PunchToken::from_bytes([1; 16]);
        let packet = encode_punch(&token, PunchKind::Response);
        assert_eq!(decode_punch(&packet, &token), Some(PunchKind::Response));
        assert_eq!(
            decode_punch(&packet, &PunchToken::from_bytes([2; 16])),
            None
        );
        assert_eq!(decode_punch(&packet[..25], &token), None);
        let mut wrong_magic = packet;
        wrong_magic[0] = b'X';
        assert_eq!(decode_punch(&wrong_magic, &token), None);
        let mut wrong_version = packet;
        wrong_version[8] = 2;
        assert_eq!(decode_punch(&wrong_version, &token), None);
        let mut wrong_kind = packet;
        wrong_kind[9] = 3;
        assert_eq!(decode_punch(&wrong_kind, &token), None);
    }
}
