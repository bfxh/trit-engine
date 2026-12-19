//! NAT/UDP data-channel helper built on `trit-nat`.
//!
//! This module packages `trit_nat::PunchFallback` into a small bidirectional
//! datagram channel that can run next to the TCP/TLS service loops:
//!
//! 1. [`NatUdpConfig`] carries this peer's bind address, the relay server, the
//!    direct peer candidate, the shared 128-bit token and the direct-attempt
//!    budget. The token and the candidate addresses must be exchanged over an
//!    already authenticated channel (for example the TLS service loop of this
//!    crate).
//! 2. [`NatUdpSession::bind`] binds the punch and relay sockets without sending
//!    anything, and [`NatUdpSession::local_punch_addr`] reports the punch
//!    socket address so it can be signalled to the peer (the peer can then be
//!    installed with [`NatUdpSession::set_peer_addr`]).
//! 3. [`NatUdpSession::establish`] runs direct punch attempts; on the first
//!    valid punch exchange the channel is [`UdpMode::Direct`]. When the direct
//!    budget is exhausted `trit-nat` automatically registers with the relay
//!    server and the channel becomes [`UdpMode::Relay`]. An already-configured
//!    peer can be used directly through [`establish_udp_channel`].
//! 4. The returned [`UdpChannel`] offers `send`, `recv`, `local_addr`,
//!    `peer_addr`, `mode` and `max_payload`.
//!
//! # Security boundary
//!
//! The UDP channel is a **plaintext, best-effort datagram transport**:
//! `trit-nat` punches and relay packets carry no encryption, no authentication
//! beyond the 128-bit capability token, no ordering, no retransmission and no
//! replay protection. Sensitive data must still be protected by an upper layer
//! (for example TLS sessions carried inside the datagrams). The channel helper
//! does not replace the TCP/TLS service loop; it is an optional companion data
//! path. The token is redacted from `Debug` output of [`NatUdpConfig`].
//!
//! Direct mode shares the punch socket with `trit-nat` punch packets, exactly
//! like [`trit_nat::PunchFallback::direct_socket`]: stray fixed-size punch
//! datagrams (26 bytes starting with the punch magic and version) are skipped
//! on receive, so a 26-byte business payload that starts with that magic is
//! indistinguishable from a punch packet and should be avoided (relay mode has
//! no such ambiguity). Datagrams larger than [`UDP_CHANNEL_MAX_DATAGRAM`] bytes
//! are refused in direct mode and may be truncated or ignored by the OS;
//! relay mode enforces the `trit-nat` relay limit.

use std::fmt;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use trit_nat::{
    FallbackOutcome, NatError, PunchFallback, RelayToken, MAX_DIRECT_ATTEMPTS, MAX_RELAY_DATAGRAM,
    PUNCH_PACKET_LEN, PUNCH_VERSION,
};

use crate::error::{is_timeout_io, NetServiceError};

/// Default wait for one direct punch attempt when none is configured.
pub const DEFAULT_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(500);
/// Largest direct-mode datagram payload accepted by [`UdpChannel`], in bytes.
///
/// Chosen to match `trit_nat::MAX_RELAY_DATAGRAM` (1200) so a payload that
/// fits one mode also fits the other.
pub const UDP_CHANNEL_MAX_DATAGRAM: usize = MAX_RELAY_DATAGRAM;
/// Punch packet magic used to recognise (and skip) stray punch datagrams on a
/// shared direct socket.
const PUNCH_MAGIC: &[u8; 8] = b"TRITPNCH";

/// Configuration of a NAT/UDP channel attempt.
///
/// The shared `token` and the peer's punch candidate must be delivered out of
/// band over an authenticated channel. `Debug` redacts the token.
#[derive(Clone, PartialEq, Eq)]
pub struct NatUdpConfig {
    /// Local UDP bind address for the punch socket (use port `0`).
    pub bind_addr: SocketAddr,
    /// Relay server address used when direct punching is exhausted.
    pub relay_server: SocketAddr,
    /// Direct peer punch candidate address.
    pub peer_addr: SocketAddr,
    /// Shared 128-bit punch/relay token.
    pub token: [u8; 16],
    /// Number of direct punch attempts before the relay is used
    /// (`1..=MAX_DIRECT_ATTEMPTS`).
    pub max_direct_attempts: u32,
    /// Wait budget of one direct punch attempt.
    pub attempt_timeout: Duration,
}

impl fmt::Debug for NatUdpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NatUdpConfig")
            .field("bind_addr", &self.bind_addr)
            .field("relay_server", &self.relay_server)
            .field("peer_addr", &self.peer_addr)
            .field("token", &"<redacted>")
            .field("max_direct_attempts", &self.max_direct_attempts)
            .field("attempt_timeout", &self.attempt_timeout)
            .finish()
    }
}

impl NatUdpConfig {
    /// Build a configuration with [`DEFAULT_ATTEMPT_TIMEOUT`].
    pub fn new(
        bind_addr: SocketAddr,
        relay_server: SocketAddr,
        peer_addr: SocketAddr,
        token: [u8; 16],
        max_direct_attempts: u32,
    ) -> Self {
        Self {
            bind_addr,
            relay_server,
            peer_addr,
            token,
            max_direct_attempts,
            attempt_timeout: DEFAULT_ATTEMPT_TIMEOUT,
        }
    }

    /// Replace the per-attempt wait budget.
    pub fn with_attempt_timeout(mut self, attempt_timeout: Duration) -> Self {
        self.attempt_timeout = attempt_timeout;
        self
    }

    /// Check the configuration before any socket is bound.
    ///
    /// Rejects an attempt budget outside `1..=MAX_DIRECT_ATTEMPTS`, addresses
    /// of mixed IPv4/IPv6 families, and an `attempt_timeout` too large to be
    /// represented by `Instant`.
    pub fn validate(&self) -> Result<(), NetServiceError> {
        if self.max_direct_attempts == 0 || self.max_direct_attempts > MAX_DIRECT_ATTEMPTS {
            return Err(NetServiceError::Config(format!(
                "max_direct_attempts must be in 1..={MAX_DIRECT_ATTEMPTS}"
            )));
        }
        if self.bind_addr.is_ipv4() != self.relay_server.is_ipv4() {
            return Err(NetServiceError::Config(
                "bind_addr and relay_server must use the same address family".to_owned(),
            ));
        }
        if self.bind_addr.is_ipv4() != self.peer_addr.is_ipv4() {
            return Err(NetServiceError::Config(
                "bind_addr and peer_addr must use the same address family".to_owned(),
            ));
        }
        if Instant::now().checked_add(self.attempt_timeout).is_none() {
            return Err(NetServiceError::Config(
                "attempt_timeout is too large".to_owned(),
            ));
        }
        Ok(())
    }
}

/// How a [`UdpChannel`] reaches its peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UdpMode {
    /// Direct UDP after a successful punch exchange; the peer address is the
    /// source address observed on the valid punch packet.
    Direct,
    /// The relay server forwards datagrams between the two registered
    /// endpoints; the peer address is the relay server address.
    Relay,
}

/// A bound NAT session that has not punched or registered yet.
///
/// Created by [`NatUdpSession::bind`]; nothing is sent until
/// [`NatUdpSession::establish`] runs. This two-phase form exists so callers
/// can signal their [`NatUdpSession::local_punch_addr`] to the peer and
/// install the peer's candidate with [`NatUdpSession::set_peer_addr`] before
/// punching.
#[derive(Debug)]
pub struct NatUdpSession {
    fallback: PunchFallback,
    attempt_timeout: Duration,
}

impl NatUdpSession {
    /// Validate `config` and bind the punch and relay sockets without sending
    /// any datagram.
    pub fn bind(config: &NatUdpConfig) -> Result<Self, NetServiceError> {
        config.validate()?;
        let fallback = PunchFallback::new(
            config.bind_addr,
            config.relay_server,
            config.peer_addr,
            RelayToken::from_bytes(config.token),
            config.max_direct_attempts,
        )?;
        Ok(Self {
            fallback,
            attempt_timeout: config.attempt_timeout,
        })
    }

    /// Local address of the punch socket, to be signalled to the peer.
    pub fn local_punch_addr(&self) -> Result<SocketAddr, NetServiceError> {
        Ok(self.fallback.punch().local_addr()?)
    }

    /// Replace the direct peer candidate address.
    pub fn set_peer_addr(&mut self, peer_addr: SocketAddr) {
        self.fallback.set_peer_addr(peer_addr);
    }

    /// Current direct peer candidate address.
    pub fn peer_addr(&self) -> SocketAddr {
        self.fallback.peer_addr()
    }

    /// Relay server address.
    pub fn relay_addr(&self) -> SocketAddr {
        self.fallback.relay().relay_addr()
    }

    /// Direct punch attempts not yet consumed.
    pub fn attempts_left(&self) -> u32 {
        self.fallback.attempts_left()
    }

    /// Run direct punch attempts until the peer is reached directly or the
    /// budget is exhausted and the relay `Bind` was sent.
    ///
    /// Each attempt is bounded by the configured `attempt_timeout`; a peer that
    /// never answers consumes the budget and yields a [`UdpMode::Relay`]
    /// channel. Errors from the OS or from relay registration are returned as
    /// [`NetServiceError::Nat`].
    pub fn establish(self) -> Result<UdpChannel, NetServiceError> {
        let Self {
            mut fallback,
            attempt_timeout,
        } = self;
        loop {
            match fallback.attempt_direct(attempt_timeout)? {
                FallbackOutcome::Pending => {}
                FallbackOutcome::Direct { addr } => {
                    return Ok(UdpChannel {
                        fallback,
                        mode: UdpMode::Direct,
                        peer: addr,
                    });
                }
                FallbackOutcome::RelayReady => {
                    let relay = fallback.relay().relay_addr();
                    return Ok(UdpChannel {
                        fallback,
                        mode: UdpMode::Relay,
                        peer: relay,
                    });
                }
            }
        }
    }
}

/// Bind and establish a NAT/UDP channel from a fixed configuration.
///
/// Equivalent to [`NatUdpSession::bind`] followed by
/// [`NatUdpSession::establish`].
pub fn establish_udp_channel(config: &NatUdpConfig) -> Result<UdpChannel, NetServiceError> {
    NatUdpSession::bind(config)?.establish()
}

/// An established UDP channel to one peer, either direct or through the relay.
///
/// See the [module documentation](self) for the plaintext/security boundary and
/// the direct-mode punch datagram caveat.
#[derive(Debug)]
pub struct UdpChannel {
    fallback: PunchFallback,
    mode: UdpMode,
    peer: SocketAddr,
}

impl UdpChannel {
    /// Whether datagrams travel directly or through the relay server.
    pub fn mode(&self) -> UdpMode {
        self.mode
    }

    /// Local UDP address that sends and receives this channel's datagrams.
    pub fn local_addr(&self) -> Result<SocketAddr, NetServiceError> {
        let addr = match self.mode {
            UdpMode::Direct => self.fallback.punch().local_addr()?,
            UdpMode::Relay => self.fallback.relay().local_addr()?,
        };
        Ok(addr)
    }

    /// Remote endpoint of this channel: the observed peer address in
    /// [`UdpMode::Direct`], or the relay server address in [`UdpMode::Relay`].
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer
    }

    /// Relay server address configured for this channel (also used when the
    /// channel ended up direct, in which case the relay was never contacted).
    pub fn relay_addr(&self) -> SocketAddr {
        self.fallback.relay().relay_addr()
    }

    /// Largest payload one [`UdpChannel::send`] call may carry.
    pub fn max_payload(&self) -> usize {
        match self.mode {
            UdpMode::Direct => UDP_CHANNEL_MAX_DATAGRAM,
            UdpMode::Relay => self.fallback.relay().max_payload(),
        }
    }

    /// Send one datagram to the peer (direct) or through the relay server.
    ///
    /// Payloads larger than [`UdpChannel::max_payload`] are refused with
    /// [`NetServiceError::Nat`]`(`[`NatError::TooLarge`]`)` before anything is
    /// sent. UDP is best effort: success only means the OS accepted the
    /// datagram.
    pub fn send(&self, payload: &[u8]) -> Result<(), NetServiceError> {
        match self.mode {
            UdpMode::Relay => {
                self.fallback.relay().send(payload)?;
                Ok(())
            }
            UdpMode::Direct => {
                if payload.len() > UDP_CHANNEL_MAX_DATAGRAM {
                    return Err(NetServiceError::Nat(NatError::TooLarge));
                }
                let socket = self.fallback.direct_socket();
                let sent = socket.send_to(payload, self.peer)?;
                if sent != payload.len() {
                    return Err(NetServiceError::Nat(NatError::Io(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "short UDP channel send",
                    ))));
                }
                Ok(())
            }
        }
    }

    /// Wait up to `timeout` for one datagram from the peer.
    ///
    /// Returns `Ok(None)` when the timeout elapses (or `timeout` is zero). In
    /// direct mode only datagrams from the observed peer address are accepted
    /// and stray 26-byte punch packets are skipped; in relay mode only
    /// validated `Data` packets from the configured relay carrying this
    /// channel's token are accepted.
    pub fn recv(&self, timeout: Duration) -> Result<Option<Vec<u8>>, NetServiceError> {
        match self.mode {
            UdpMode::Relay => Ok(self.fallback.relay().recv_timeout(timeout)?),
            UdpMode::Direct => direct_recv(self.fallback.direct_socket(), self.peer, timeout),
        }
    }

    /// Non-blocking receive: returns one queued datagram from the peer, or
    /// `Ok(None)` immediately when none is available.
    ///
    /// Uses the same validation as [`UdpChannel::recv`] (peer address and
    /// punch-packet filtering in direct mode, relay token/format validation in
    /// relay mode). The underlying socket is switched to non-blocking mode for
    /// the duration of the call and restored afterwards.
    pub fn try_recv(&self) -> Result<Option<Vec<u8>>, NetServiceError> {
        match self.mode {
            UdpMode::Relay => Ok(self.fallback.relay().try_recv()?),
            UdpMode::Direct => direct_try_recv(self.fallback.direct_socket(), self.peer),
        }
    }
}

fn direct_try_recv(
    socket: &UdpSocket,
    peer: SocketAddr,
) -> Result<Option<Vec<u8>>, NetServiceError> {
    socket.set_nonblocking(true)?;
    let mut buffer = [0u8; UDP_CHANNEL_MAX_DATAGRAM + 1];
    let result = loop {
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => {
                if from != peer {
                    continue;
                }
                let bytes = &buffer[..len];
                if is_punch_datagram(bytes) {
                    continue;
                }
                if len > UDP_CHANNEL_MAX_DATAGRAM {
                    break Err(NetServiceError::Nat(NatError::TooLarge));
                }
                break Ok(Some(bytes.to_vec()));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break Ok(None),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if is_ignorable_udp_error(&error) => continue,
            Err(error) => break Err(NetServiceError::Io(error)),
        }
    };
    let restore = socket.set_nonblocking(false);
    let received = result?;
    restore?;
    Ok(received)
}

fn direct_recv(
    socket: &UdpSocket,
    peer: SocketAddr,
    timeout: Duration,
) -> Result<Option<Vec<u8>>, NetServiceError> {
    if timeout.is_zero() {
        return Ok(None);
    }
    let start = Instant::now();
    let mut buffer = [0u8; UDP_CHANNEL_MAX_DATAGRAM + 1];
    loop {
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Ok(None);
        }
        // Keep the wait non-zero: a zero socket timeout can block forever on
        // some platforms.
        let wait = timeout
            .saturating_sub(elapsed)
            .max(Duration::from_millis(1));
        socket.set_read_timeout(Some(wait))?;
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => {
                if from != peer {
                    continue;
                }
                let bytes = &buffer[..len];
                if is_punch_datagram(bytes) {
                    continue;
                }
                if len > UDP_CHANNEL_MAX_DATAGRAM {
                    return Err(NetServiceError::Nat(NatError::TooLarge));
                }
                return Ok(Some(bytes.to_vec()));
            }
            Err(error) if is_timeout_io(&error) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            // ICMP unreachable notifications (notably on Windows) and
            // oversized datagrams concern one previous/foreign datagram, not
            // the socket: keep waiting within the same deadline.
            Err(error) if is_ignorable_udp_error(&error) => continue,
            Err(error) => return Err(NetServiceError::Io(error)),
        }
    }
}

fn is_ignorable_udp_error(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
    ) {
        return true;
    }
    matches!(
        error.raw_os_error(),
        Some(10040 | 10051 | 10054 | 10061 | 10064 | 10065)
    )
}

/// Whether `bytes` is a stray `trit-nat` punch datagram (fixed-size packet
/// carrying the punch magic and version).
fn is_punch_datagram(bytes: &[u8]) -> bool {
    bytes.len() == PUNCH_PACKET_LEN
        && bytes.len() >= 9
        && &bytes[..8] == PUNCH_MAGIC
        && bytes[8] == PUNCH_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[test]
    fn config_debug_redacts_token_and_validation_rejects_bad_budgets() {
        let config = NatUdpConfig::new(v4(0), v4(4000), v4(5000), [0xab; 16], 3);
        let text = format!("{config:?}");
        assert!(text.contains("redacted"));
        assert!(!text.contains("abab"));
        assert!(!text.contains("171"));
        assert!(config.validate().is_ok());

        for bad in [0, MAX_DIRECT_ATTEMPTS + 1, u32::MAX] {
            let invalid = NatUdpConfig {
                max_direct_attempts: bad,
                ..config.clone()
            };
            assert!(matches!(
                invalid.validate(),
                Err(NetServiceError::Config(_))
            ));
            assert!(matches!(
                NatUdpSession::bind(&invalid),
                Err(NetServiceError::Config(_))
            ));
        }
        for good in [1, MAX_DIRECT_ATTEMPTS] {
            let valid = NatUdpConfig {
                max_direct_attempts: good,
                ..config.clone()
            };
            assert!(valid.validate().is_ok());
        }

        let v6_relay = NatUdpConfig {
            relay_server: "[::1]:4000".parse().unwrap(),
            ..config.clone()
        };
        assert!(matches!(
            v6_relay.validate(),
            Err(NetServiceError::Config(_))
        ));
        let v6_peer = NatUdpConfig {
            peer_addr: "[::1]:5000".parse().unwrap(),
            ..config.clone()
        };
        assert!(matches!(
            v6_peer.validate(),
            Err(NetServiceError::Config(_))
        ));
        let huge = NatUdpConfig {
            attempt_timeout: Duration::MAX,
            ..config
        };
        assert!(matches!(huge.validate(), Err(NetServiceError::Config(_))));
    }

    #[test]
    fn punch_datagram_detection_matches_fixed_layout() {
        let mut packet = [0u8; PUNCH_PACKET_LEN];
        packet[..8].copy_from_slice(PUNCH_MAGIC);
        packet[8] = PUNCH_VERSION;
        assert!(is_punch_datagram(&packet));

        let mut wrong_version = packet;
        wrong_version[8] = PUNCH_VERSION.wrapping_add(1);
        assert!(!is_punch_datagram(&wrong_version));

        let mut wrong_magic = packet;
        wrong_magic[0] = b'X';
        assert!(!is_punch_datagram(&wrong_magic));

        assert!(!is_punch_datagram(&packet[..PUNCH_PACKET_LEN - 1]));
        assert!(!is_punch_datagram(b"short"));
        let mut longer = vec![0u8; PUNCH_PACKET_LEN + 1];
        longer[..8].copy_from_slice(PUNCH_MAGIC);
        longer[8] = PUNCH_VERSION;
        assert!(!is_punch_datagram(&longer));
        assert!(!is_punch_datagram(&[]));
    }
}
