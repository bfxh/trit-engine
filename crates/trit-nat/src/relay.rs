//! Application-level UDP relay: fixed packet format, relay server and client socket.
//!
//! The relay is a minimal datagram reflector for peers that cannot reach each
//! other directly. It is not TURN and not ICE: there is no allocation protocol,
//! no authentication handshake, no federation between relays and no failover.
//! Every relay packet is plaintext UDP; sensitive payloads need protection
//! (for example TLS) in the layer above.
//!
//! Wire format (every field is a single byte or a fixed byte string):
//!
//! ```text
//! offset 0  .. 8   magic   "TRITRLY1"
//! offset 8         version 1
//! offset 9         kind    1 = Bind, 2 = Data
//! offset 10 .. 26  token   128-bit session token
//! offset 26 ..     payload (empty for Bind, 0..=max_datagram-26 bytes for Data)
//! ```
//!
//! Datagrams shorter than [`RELAY_HEADER_LEN`] or longer than the configured
//! `max_datagram`, packets with another magic/version/kind, and `Bind` packets
//! with a non-empty payload are invalid. Invalid packets are dropped silently:
//! no reply, no forwarding and no session state change. The server never sends
//! anything larger than what it received (no reflection, no amplification).

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use crate::punch::constant_time_eq;
use crate::{is_oversized_datagram_io, is_unreachable_io, NatError};

/// Wire magic of every relay packet.
pub const RELAY_MAGIC: [u8; 8] = *b"TRITRLY1";
/// Wire version of relay packets.
pub const RELAY_VERSION: u8 = 1;
/// Fixed header size in bytes: magic (8), version (1), kind (1) and token (16).
pub const RELAY_HEADER_LEN: usize = 26;
/// Default and recommended maximum relay datagram size, header included.
pub const MAX_RELAY_DATAGRAM: usize = 1200;
/// Largest `max_datagram` accepted by [`RelayConfig::validate`] and
/// [`RelaySocket::bind_with_limit`] (the largest possible IPv4 UDP payload).
pub const RELAY_DATAGRAM_CEILING: usize = 65_507;
/// Largest `max_sessions` accepted by [`RelayConfig::validate`].
pub const RELAY_SESSIONS_CEILING: usize = 1_048_576;
/// Longest `idle_timeout` accepted by [`RelayConfig::validate`].
pub const RELAY_IDLE_CEILING: Duration = Duration::from_secs(24 * 60 * 60);

/// Which relay packet is on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RelayKind {
    /// Registers the sender's source address for a session; payload must be empty.
    Bind = 1,
    /// Carries an opaque payload from one registered endpoint to the other.
    Data = 2,
}

/// Shared 128-bit relay session token exchanged out of band.
///
/// The token is a session capability, not a password. It is never printed in
/// clear text by `Debug`.
#[derive(Clone)]
pub struct RelayToken([u8; 16]);

impl fmt::Debug for RelayToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RelayToken(<redacted>)")
    }
}

impl RelayToken {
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

/// Limits and timeouts for a [`RelayServer`] or [`RelaySocket`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayConfig {
    /// Maximum number of concurrent sessions kept by a server.
    pub max_sessions: usize,
    /// Maximum total datagram size in bytes, relay header included.
    pub max_datagram: usize,
    /// Sessions without accepted traffic for this long are dropped.
    pub idle_timeout: Duration,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            max_sessions: 1024,
            max_datagram: MAX_RELAY_DATAGRAM,
            idle_timeout: Duration::from_secs(60),
        }
    }
}

impl RelayConfig {
    /// Checks that every limit is non-zero and within its hard ceiling.
    ///
    /// `max_sessions` must be in `1..=RELAY_SESSIONS_CEILING`, `max_datagram`
    /// in `RELAY_HEADER_LEN..=RELAY_DATAGRAM_CEILING` and `idle_timeout`
    /// non-zero and at most `RELAY_IDLE_CEILING`.
    pub fn validate(&self) -> Result<(), NatError> {
        if self.max_sessions == 0 || self.max_sessions > RELAY_SESSIONS_CEILING {
            return Err(NatError::InvalidConfig(
                "max_sessions must be in 1..=1048576",
            ));
        }
        if self.max_datagram < RELAY_HEADER_LEN || self.max_datagram > RELAY_DATAGRAM_CEILING {
            return Err(NatError::InvalidConfig(
                "max_datagram must be in 26..=65507",
            ));
        }
        if self.idle_timeout.is_zero() || self.idle_timeout > RELAY_IDLE_CEILING {
            return Err(NatError::InvalidConfig(
                "idle_timeout must be non-zero and at most 24h",
            ));
        }
        Ok(())
    }

    /// Largest application payload that fits in one `Data` packet under this
    /// configuration (saturates to 0 if `max_datagram` is below the header size).
    pub fn max_payload(&self) -> usize {
        self.max_datagram.saturating_sub(RELAY_HEADER_LEN)
    }
}

/// Result of one [`RelayServer::poll_once`] step. Never exposes a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayEvent {
    /// The timeout elapsed without a well-formed packet.
    Timeout,
    /// A well-formed `Bind` registered or refreshed the sender's endpoint.
    Registered,
    /// A well-formed `Data` packet was forwarded to the other registered endpoint.
    Forwarded,
    /// A well-formed packet was refused by server policy: a `Bind` for a new
    /// session at capacity, a `Bind` from a third distinct source address, or
    /// a `Data` packet from an unknown token, an unregistered source or a
    /// session without a second endpoint. Nothing was sent.
    Ignored,
}

struct ParsedPacket<'a> {
    kind: RelayKind,
    token: [u8; 16],
    payload: &'a [u8],
}

fn encode_packet(token: &RelayToken, kind: RelayKind, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(RELAY_HEADER_LEN + payload.len());
    out.extend_from_slice(&RELAY_MAGIC);
    out.push(RELAY_VERSION);
    out.push(kind as u8);
    out.extend_from_slice(&token.0);
    out.extend_from_slice(payload);
    out
}

fn parse_packet(bytes: &[u8], max_datagram: usize) -> Option<ParsedPacket<'_>> {
    if bytes.len() < RELAY_HEADER_LEN || bytes.len() > max_datagram {
        return None;
    }
    if bytes[..8] != RELAY_MAGIC || bytes[8] != RELAY_VERSION {
        return None;
    }
    let kind = match bytes[9] {
        1 => RelayKind::Bind,
        2 => RelayKind::Data,
        _ => return None,
    };
    let payload = &bytes[RELAY_HEADER_LEN..];
    if kind == RelayKind::Bind && !payload.is_empty() {
        return None;
    }
    let mut token = [0u8; 16];
    token.copy_from_slice(&bytes[10..RELAY_HEADER_LEN]);
    Some(ParsedPacket {
        kind,
        token,
        payload,
    })
}

#[derive(Debug)]
struct Session {
    endpoints: [Option<SocketAddr>; 2],
    last_seen: Instant,
}

/// A UDP relay server pairing at most two source addresses per token.
///
/// Each session is addressed by its 128-bit token and holds at most two
/// distinct registered source addresses. A `Bind` from an already registered
/// source refreshes that slot; a `Bind` from a new source fills an empty slot;
/// once both slots are full any further distinct source is refused, so a
/// third party that learned the token cannot evict a registered endpoint.
/// Sessions with no accepted `Bind` or forwarded `Data` for `idle_timeout`
/// are dropped (lazily on polling and through [`RelayServer::expire_idle`]).
///
/// The server never sends replies. `Data` packets are forwarded verbatim to
/// the other registered endpoint, so the forwarded size equals the received
/// size; payloads for a session without a second endpoint are dropped and
/// never cached.
pub struct RelayServer {
    socket: UdpSocket,
    config: RelayConfig,
    sessions: HashMap<[u8; 16], Session>,
    buffer: Vec<u8>,
}

impl fmt::Debug for RelayServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayServer")
            .field("local_addr", &self.socket.local_addr().ok())
            .field("sessions", &self.sessions.len())
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl RelayServer {
    /// Validates `config` and binds a relay server UDP socket on `addr`.
    pub fn bind(addr: impl ToSocketAddrs, config: RelayConfig) -> Result<Self, NatError> {
        config.validate()?;
        let socket = UdpSocket::bind(addr)?;
        let buffer = vec![0u8; config.max_datagram + 1];
        Ok(Self {
            socket,
            config,
            sessions: HashMap::new(),
            buffer,
        })
    }

    /// Local UDP address of the relay server.
    pub fn local_addr(&self) -> Result<SocketAddr, NatError> {
        Ok(self.socket.local_addr()?)
    }

    /// Configuration in use.
    pub fn config(&self) -> RelayConfig {
        self.config
    }

    /// Number of live sessions; tokens are not exposed.
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    /// Drops every session idle for at least `idle_timeout` as of `now` and
    /// returns how many were removed.
    ///
    /// This is the same cleanup that [`RelayServer::poll_once`] performs
    /// lazily; it is public so expiry can be driven deterministically.
    pub fn expire_idle(&mut self, now: Instant) -> usize {
        let idle_timeout = self.config.idle_timeout;
        let before = self.sessions.len();
        self.sessions
            .retain(|_, session| now.saturating_duration_since(session.last_seen) < idle_timeout);
        before - self.sessions.len()
    }

    /// Receives and handles one well-formed packet within `timeout`.
    ///
    /// Invalid packets (short, oversized, wrong magic/version/kind, or `Bind`
    /// with a payload) are skipped silently and the wait continues within the
    /// same overall deadline; if nothing well-formed arrives, `Timeout` is
    /// returned. A well-formed packet that policy refuses returns `Ignored`
    /// immediately. Elapsed idle sessions are dropped before packets are
    /// examined. `timeout == 0` only performs the idle cleanup and returns
    /// `Timeout` without reading the socket.
    pub fn poll_once(&mut self, timeout: Duration) -> Result<RelayEvent, NatError> {
        let start = Instant::now();
        self.expire_idle(start);
        if timeout.is_zero() {
            return Ok(RelayEvent::Timeout);
        }
        loop {
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return Ok(RelayEvent::Timeout);
            }
            let wait = timeout
                .saturating_sub(elapsed)
                .max(Duration::from_millis(1));
            self.socket.set_read_timeout(Some(wait))?;
            let received = {
                let Self { socket, buffer, .. } = self;
                socket.recv_from(buffer)
            };
            let (len, from) = match received {
                Ok(received) => received,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(RelayEvent::Timeout);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if is_oversized_datagram_io(&error) => continue,
                Err(error) if is_unreachable_io(&error) => continue,
                Err(error) => return Err(error.into()),
            };
            let now = Instant::now();
            self.expire_idle(now);
            let (kind, token) = match parse_packet(&self.buffer[..len], self.config.max_datagram) {
                Some(packet) => (packet.kind, packet.token),
                None => continue,
            };
            return match kind {
                RelayKind::Bind => Ok(self.handle_bind(token, from, now)),
                RelayKind::Data => self.handle_data(token, from, now, len),
            };
        }
    }

    fn handle_bind(&mut self, token: [u8; 16], from: SocketAddr, now: Instant) -> RelayEvent {
        let max_sessions = self.config.max_sessions;
        let Some(session) = self.sessions.get_mut(&token) else {
            if self.sessions.len() >= max_sessions {
                return RelayEvent::Ignored;
            }
            self.sessions.insert(
                token,
                Session {
                    endpoints: [Some(from), None],
                    last_seen: now,
                },
            );
            return RelayEvent::Registered;
        };
        if session.endpoints[0] == Some(from) || session.endpoints[1] == Some(from) {
            session.last_seen = now;
            return RelayEvent::Registered;
        }
        if session.endpoints[0].is_none() {
            session.endpoints[0] = Some(from);
        } else if session.endpoints[1].is_none() {
            session.endpoints[1] = Some(from);
        } else {
            // Both slots belong to other sources: refuse instead of evicting.
            return RelayEvent::Ignored;
        }
        session.last_seen = now;
        RelayEvent::Registered
    }

    fn handle_data(
        &mut self,
        token: [u8; 16],
        from: SocketAddr,
        now: Instant,
        len: usize,
    ) -> Result<RelayEvent, NatError> {
        let Some(session) = self.sessions.get_mut(&token) else {
            return Ok(RelayEvent::Ignored);
        };
        let peer = if session.endpoints[0] == Some(from) {
            session.endpoints[1]
        } else if session.endpoints[1] == Some(from) {
            session.endpoints[0]
        } else {
            None
        };
        let Some(peer) = peer else {
            return Ok(RelayEvent::Ignored);
        };
        let sent = match self.socket.send_to(&self.buffer[..len], peer) {
            Ok(sent) => sent,
            Err(error) if is_unreachable_io(&error) => return Ok(RelayEvent::Ignored),
            Err(error) => return Err(error.into()),
        };
        if sent != len {
            return Err(NatError::Io(io::Error::new(
                io::ErrorKind::WriteZero,
                "short UDP relay forward",
            )));
        }
        session.last_seen = now;
        Ok(RelayEvent::Forwarded)
    }
}

/// A UDP socket that speaks the relay protocol to one relay server.
///
/// The socket sends every packet unencrypted to the configured relay address
/// and accepts `Data` packets only from that address, with the right magic,
/// version, kind and token. Other datagrams (including `Bind` packets, junk
/// and packets from other sources) are ignored while waiting.
#[derive(Debug)]
pub struct RelaySocket {
    socket: UdpSocket,
    relay: SocketAddr,
    token: RelayToken,
    max_datagram: usize,
}

impl RelaySocket {
    /// Binds a UDP socket for talking to `relay_server` with the shared
    /// `token`, using the default [`MAX_RELAY_DATAGRAM`] limit.
    ///
    /// `max_datagram` must match the server's configuration; use
    /// [`RelaySocket::bind_with_limit`] when the server uses a non-default
    /// limit. `bind_addr` is passed to `UdpSocket::bind`, so `"0.0.0.0:0"` or
    /// `"127.0.0.1:0"` picks a local port.
    pub fn bind(
        relay_server: SocketAddr,
        bind_addr: impl ToSocketAddrs,
        token: RelayToken,
    ) -> Result<Self, NatError> {
        Self::bind_with_limit(relay_server, bind_addr, token, MAX_RELAY_DATAGRAM)
    }

    /// Like [`RelaySocket::bind`], with an explicit `max_datagram` (header
    /// included) that must be in `RELAY_HEADER_LEN..=RELAY_DATAGRAM_CEILING`
    /// and match the relay server's configured `max_datagram`.
    pub fn bind_with_limit(
        relay_server: SocketAddr,
        bind_addr: impl ToSocketAddrs,
        token: RelayToken,
        max_datagram: usize,
    ) -> Result<Self, NatError> {
        if !(RELAY_HEADER_LEN..=RELAY_DATAGRAM_CEILING).contains(&max_datagram) {
            return Err(NatError::InvalidConfig(
                "max_datagram must be in 26..=65507",
            ));
        }
        let socket = UdpSocket::bind(bind_addr)?;
        Ok(Self {
            socket,
            relay: relay_server,
            token,
            max_datagram,
        })
    }

    /// Relay server this socket sends to and accepts packets from.
    pub fn relay_addr(&self) -> SocketAddr {
        self.relay
    }

    /// Local UDP address of this socket.
    pub fn local_addr(&self) -> Result<SocketAddr, NatError> {
        Ok(self.socket.local_addr()?)
    }

    /// Largest application payload one [`RelaySocket::send`] call may carry.
    pub fn max_payload(&self) -> usize {
        self.max_datagram - RELAY_HEADER_LEN
    }

    /// Sends one `Bind` packet (empty payload) to the relay server.
    ///
    /// The datagram is unacknowledged: success only means the OS accepted the
    /// send. Send it again if the server may have expired the session or if
    /// the first datagram could have been lost.
    pub fn register(&self) -> Result<(), NatError> {
        let packet = encode_packet(&self.token, RelayKind::Bind, &[]);
        self.send_packet(&packet)
    }

    /// Sends `payload` as one `Data` packet to the relay server.
    ///
    /// Empty payloads are allowed (they produce a 26-byte `Data` packet).
    /// Payloads larger than [`RelaySocket::max_payload`] are rejected with
    /// [`NatError::TooLarge`] before anything is sent.
    pub fn send(&self, payload: &[u8]) -> Result<(), NatError> {
        if payload.len() > self.max_payload() {
            return Err(NatError::TooLarge);
        }
        let packet = encode_packet(&self.token, RelayKind::Data, payload);
        self.send_packet(&packet)
    }

    fn send_packet(&self, packet: &[u8]) -> Result<(), NatError> {
        let sent = self.socket.send_to(packet, self.relay)?;
        if sent != packet.len() {
            return Err(NatError::Io(io::Error::new(
                io::ErrorKind::WriteZero,
                "short UDP relay send",
            )));
        }
        Ok(())
    }

    /// Non-blocking variant of [`RelaySocket::recv_timeout`]: returns one
    /// validated relayed `Data` payload if one is already queued, or `Ok(None)`
    /// immediately when none is available.
    ///
    /// The socket is switched to non-blocking mode for the duration of the
    /// call and restored to blocking mode afterwards; callers sharing one
    /// socket across threads must serialize access.
    pub fn try_recv(&self) -> Result<Option<Vec<u8>>, NatError> {
        self.socket.set_nonblocking(true)?;
        let result = self.try_recv_nonblocking();
        let restore = self.socket.set_nonblocking(false);
        let received = result?;
        restore?;
        Ok(received)
    }

    fn try_recv_nonblocking(&self) -> Result<Option<Vec<u8>>, NatError> {
        let mut buffer = vec![0u8; self.max_datagram + 1];
        loop {
            match self.socket.recv_from(&mut buffer) {
                Ok((len, from)) => {
                    if from != self.relay {
                        continue;
                    }
                    let Some(packet) = parse_packet(&buffer[..len], self.max_datagram) else {
                        continue;
                    };
                    if packet.kind != RelayKind::Data {
                        continue;
                    }
                    if !constant_time_eq(&packet.token, &self.token.0) {
                        continue;
                    }
                    return Ok(Some(packet.payload.to_vec()));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if is_oversized_datagram_io(&error) => continue,
                Err(error) if is_unreachable_io(&error) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Waits up to `timeout` for one relayed `Data` packet and returns its
    /// payload copy.
    ///
    /// Only datagrams from the configured relay server with magic
    /// `TRITRLY1`, version 1, kind `Data`, a token matching this socket and a
    /// total length of at most `max_datagram` are accepted. Everything else
    /// (`Bind`, wrong token, wrong source, junk, truncated or oversized
    /// datagrams) is ignored and the wait continues within the same overall
    /// deadline. Returns `Ok(None)` on timeout (`timeout == 0` returns
    /// immediately) and `Ok(Some(Vec::new()))` for an accepted empty payload.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<Vec<u8>>, NatError> {
        if timeout.is_zero() {
            return Ok(None);
        }
        let start = Instant::now();
        let mut buffer = vec![0u8; self.max_datagram + 1];
        loop {
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return Ok(None);
            }
            let wait = timeout
                .saturating_sub(elapsed)
                .max(Duration::from_millis(1));
            self.socket.set_read_timeout(Some(wait))?;
            match self.socket.recv_from(&mut buffer) {
                Ok((len, from)) => {
                    if from != self.relay {
                        continue;
                    }
                    let Some(packet) = parse_packet(&buffer[..len], self.max_datagram) else {
                        continue;
                    };
                    if packet.kind != RelayKind::Data {
                        continue;
                    }
                    if !constant_time_eq(&packet.token, &self.token.0) {
                        continue;
                    }
                    return Ok(Some(packet.payload.to_vec()));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if is_oversized_datagram_io(&error) => continue,
                Err(error) if is_unreachable_io(&error) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_layout_and_token_debug_redaction() {
        let token = RelayToken::from_bytes([9; 16]);
        let bind = encode_packet(&token, RelayKind::Bind, &[]);
        assert_eq!(bind.len(), RELAY_HEADER_LEN);
        assert_eq!(RELAY_HEADER_LEN, 26);
        assert_eq!(&bind[..8], b"TRITRLY1");
        assert_eq!(bind[8], RELAY_VERSION);
        assert_eq!(bind[9], 1);
        assert_eq!(&bind[10..26], &[9; 16]);

        let data = encode_packet(&token, RelayKind::Data, b"abc");
        assert_eq!(data.len(), RELAY_HEADER_LEN + 3);
        assert_eq!(data[9], 2);
        assert_eq!(&data[26..], b"abc");
        let parsed = parse_packet(&data, MAX_RELAY_DATAGRAM).unwrap();
        assert_eq!(parsed.kind, RelayKind::Data);
        assert_eq!(parsed.token, [9; 16]);
        assert_eq!(parsed.payload, b"abc");

        let printed = format!("{token:?}");
        assert!(printed.contains("redacted"));
        assert!(!printed.contains("0909"));
        let sample = format!("{:?}", RelayToken::from_bytes([0xab; 16]));
        assert!(!sample.contains("171"));
        assert!(!sample.contains("abab"));
    }

    #[test]
    fn parser_rejects_bad_magic_version_kind_length_and_bind_payload() {
        let token = RelayToken::from_bytes([1; 16]);
        let data = encode_packet(&token, RelayKind::Data, &[]);
        assert_eq!(
            parse_packet(&data, MAX_RELAY_DATAGRAM).unwrap().kind,
            RelayKind::Data
        );

        let mut wrong_magic = data.clone();
        wrong_magic[0] = b'X';
        assert!(parse_packet(&wrong_magic, MAX_RELAY_DATAGRAM).is_none());
        let mut wrong_version = data.clone();
        wrong_version[8] = 2;
        assert!(parse_packet(&wrong_version, MAX_RELAY_DATAGRAM).is_none());
        for kind in [0u8, 3, 255] {
            let mut wrong_kind = data.clone();
            wrong_kind[9] = kind;
            assert!(parse_packet(&wrong_kind, MAX_RELAY_DATAGRAM).is_none());
        }
        assert!(parse_packet(&data[..RELAY_HEADER_LEN - 1], MAX_RELAY_DATAGRAM).is_none());

        let bind = encode_packet(&token, RelayKind::Bind, &[]);
        assert_eq!(
            parse_packet(&bind, MAX_RELAY_DATAGRAM).unwrap().kind,
            RelayKind::Bind
        );
        let bind_payload = encode_packet(&token, RelayKind::Bind, &[0]);
        assert!(parse_packet(&bind_payload, MAX_RELAY_DATAGRAM).is_none());
        let empty_bind = encode_packet(&token, RelayKind::Bind, &[]);
        assert!(parse_packet(&empty_bind, RELAY_HEADER_LEN - 1).is_none());

        let max_payload = MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN;
        let full = encode_packet(&token, RelayKind::Data, &vec![0u8; max_payload]);
        assert!(parse_packet(&full, MAX_RELAY_DATAGRAM).is_some());
        let over = encode_packet(&token, RelayKind::Data, &vec![0u8; max_payload + 1]);
        assert!(parse_packet(&over, MAX_RELAY_DATAGRAM).is_none());
    }

    #[test]
    fn config_defaults_and_validate_bounds() {
        let default = RelayConfig::default();
        assert_eq!(default.max_sessions, 1024);
        assert_eq!(default.max_datagram, 1200);
        assert_eq!(default.max_datagram, MAX_RELAY_DATAGRAM);
        assert_eq!(default.idle_timeout, Duration::from_secs(60));
        assert!(default.validate().is_ok());
        assert_eq!(default.max_payload(), MAX_RELAY_DATAGRAM - RELAY_HEADER_LEN);

        let invalid = [
            RelayConfig {
                max_sessions: 0,
                ..default
            },
            RelayConfig {
                max_sessions: RELAY_SESSIONS_CEILING + 1,
                ..default
            },
            RelayConfig {
                max_datagram: RELAY_HEADER_LEN - 1,
                ..default
            },
            RelayConfig {
                max_datagram: RELAY_DATAGRAM_CEILING + 1,
                ..default
            },
            RelayConfig {
                idle_timeout: Duration::ZERO,
                ..default
            },
            RelayConfig {
                idle_timeout: RELAY_IDLE_CEILING + Duration::from_secs(1),
                ..default
            },
        ];
        for config in invalid {
            assert!(matches!(config.validate(), Err(NatError::InvalidConfig(_))));
        }

        let minimum = RelayConfig {
            max_sessions: 1,
            max_datagram: RELAY_HEADER_LEN,
            idle_timeout: Duration::from_nanos(1),
        };
        assert!(minimum.validate().is_ok());
        assert_eq!(minimum.max_payload(), 0);
        let maximum = RelayConfig {
            max_sessions: RELAY_SESSIONS_CEILING,
            max_datagram: RELAY_DATAGRAM_CEILING,
            idle_timeout: RELAY_IDLE_CEILING,
        };
        assert!(maximum.validate().is_ok());
    }
}
