//! Reliable UDP data plane for the scene service (direct and NAT modes).
//!
//! # Handshake and routing
//!
//! Control traffic (TLS handshake, authentication, `Join`/`JoinResume`,
//! `Welcome`, leases, `RequestFull`, `Leave`, UDP offers) always stays on the
//! TCP/TLS transport. When both sides configure UDP:
//!
//! 1. The client binds its UDP endpoint (direct mode) or establishes a
//!    `trit_netsvc::nat::UdpChannel` through [`establish_udp_channel`] (NAT
//!    mode), then sends `UdpOffer { addr }` on TLS after `Welcome`.
//! 2. The server allocates a unique non-zero connection id, creates a
//!    [`ReliableConnection`], registers the peer and answers with
//!    `UdpAccept { conn_id, addr }` on TLS.
//! 3. Both endpoints send a 24-byte application handshake (`TRITUDP1` magic,
//!    session token, client id) through the reliable layer. Once the client
//!    receives the server's handshake the data plane switches: `Input`, `Ack`,
//!    `Snapshot`, `CommandAck` and `Reject` messages travel as complete `TRSC`
//!    frames inside reliable messages; `RequestFull`, `Leave`, `JoinResume`,
//!    `UdpDisable` and all join/lease traffic stay on TLS.
//!
//! # Direct mode
//!
//! The server owns one non-blocking UDP socket; client datagrams are routed by
//! source address. Many clients share the socket, each with its own
//! `ReliableConnection`.
//!
//! # NAT mode
//!
//! `SceneUdpClientConfig { use_nat_channel: true, nat: Some(config) }` makes
//! the client call [`establish_udp_channel`] on connect (direct punching first,
//! relay fallback inside `trit-nat`). The server side is configured with
//! `SceneUdpServerConfig::nat`, and the server also establishes its channel
//! with [`establish_udp_channel`] when the service is created. One NAT channel
//! serves one client; the reliable `max_datagram_bytes` must fit the channel's
//! `max_payload()` (for the default relay limit of 1200 bytes including the
//! 26-byte relay header the safe value is `<= 1024`).
//!
//! # Fallback
//!
//! With `fallback_to_tls` (default `true`) a client whose UDP setup, offer or
//! handshake fails silently keeps using TLS and counts a fallback. A client can
//! also suspend UDP explicitly (`suspend_udp`), which sends `UdpDisable` over
//! TLS; the server removes the peer, counts a fallback and continues on TLS.
//! Symmetrically, when a server peer fails (send error, retransmission
//! exhaustion, explicit suspend) the server queues `UdpDisable` on TLS and
//! continues over TLS. `resume_udp` starts a fresh offer/handshake.

use std::fmt;
use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use trit_netcode::{ReliableConfig, ReliableConnection, ReliableError};

use crate::error::NetServiceError;
use crate::nat::{establish_udp_channel, NatUdpConfig, UdpChannel};
use crate::scene_error::SceneNetError;
use crate::scene_wire::{
    encode_client_message, ClientMessage, SceneClientId, SceneRejectCode, SceneSessionToken,
};

/// Magic prefix of the reliable data-plane handshake message.
pub const SCENE_UDP_HELLO_MAGIC: &[u8; 8] = b"TRITUDP1";
/// Length of the handshake message in bytes (`magic + session + client`).
pub const SCENE_UDP_HELLO_BYTES: usize = 24;
/// Default UDP handshake budget used by [`SceneUdpClientConfig::direct`].
pub const DEFAULT_UDP_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(2_000);
/// Maximum datagram payload of the default relay (`1200 - 26` bytes).
pub const UDP_RELAY_MAX_PAYLOAD: usize = 1024;

/// Encodes the application-level UDP handshake message.
pub(crate) fn encode_udp_hello(
    session: SceneSessionToken,
    client: SceneClientId,
) -> [u8; SCENE_UDP_HELLO_BYTES] {
    let mut out = [0u8; SCENE_UDP_HELLO_BYTES];
    out[..8].copy_from_slice(SCENE_UDP_HELLO_MAGIC);
    out[8..16].copy_from_slice(&session.get().to_le_bytes());
    out[16..24].copy_from_slice(&client.get().to_le_bytes());
    out
}

/// Decodes the UDP handshake message; `None` for anything else.
pub(crate) fn decode_udp_hello(bytes: &[u8]) -> Option<(SceneSessionToken, SceneClientId)> {
    if bytes.len() != SCENE_UDP_HELLO_BYTES || &bytes[..8] != SCENE_UDP_HELLO_MAGIC {
        return None;
    }
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[8..16]);
    let session = SceneSessionToken::new(u64::from_le_bytes(raw))?;
    raw.copy_from_slice(&bytes[16..24]);
    let client = SceneClientId::new(u64::from_le_bytes(raw))?;
    Some((session, client))
}

/// Cumulative UDP data-plane statistics of a scene server or client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneUdpStats {
    /// Whether a UDP data plane is configured.
    pub enabled: bool,
    /// Whether a reliable UDP data plane is currently active (handshake done).
    pub active: bool,
    /// Datagrams sent through the UDP transport.
    pub packets_sent: u64,
    /// Valid datagrams received from the UDP transport.
    pub packets_received: u64,
    /// Reliable messages (handshake + frames) sent through the data plane.
    pub messages_sent: u64,
    /// Reliable messages (frames, excluding the handshake) received through
    /// the data plane.
    pub messages_received: u64,
    /// Fallbacks to TLS (failed setup, send errors, explicit disable, peer
    /// disable, retransmission exhaustion).
    pub fallbacks: u64,
    /// Completed UDP handshakes.
    pub handshakes: u64,
}

/// Server-side NAT channel configuration (relay fallback or direct punch).
///
/// Mirrors the fields of [`NatUdpConfig`]; the shared token is redacted from
/// `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct SceneUdpServerNatConfig {
    /// Local UDP bind address for the NAT channel (punch/relay socket).
    pub bind_addr: SocketAddr,
    /// Relay server address used when direct punching is exhausted.
    pub relay_server: SocketAddr,
    /// Direct peer candidate address (may be an unreachable placeholder to
    /// force relay fallback).
    pub peer_addr: SocketAddr,
    /// Shared 128-bit punch/relay token (must match the client's NAT config).
    pub token: [u8; 16],
    /// Number of direct punch attempts (`1..=MAX_DIRECT_ATTEMPTS`).
    pub max_direct_attempts: u32,
    /// Wait budget of one direct punch attempt.
    pub attempt_timeout: Duration,
}

impl fmt::Debug for SceneUdpServerNatConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneUdpServerNatConfig")
            .field("bind_addr", &self.bind_addr)
            .field("relay_server", &self.relay_server)
            .field("peer_addr", &self.peer_addr)
            .field("token", &"<redacted>")
            .field("max_direct_attempts", &self.max_direct_attempts)
            .field("attempt_timeout", &self.attempt_timeout)
            .finish()
    }
}

impl SceneUdpServerNatConfig {
    /// Converts to the `trit-netsvc` NAT config used for
    /// [`establish_udp_channel`].
    #[must_use]
    pub fn to_nat_config(&self) -> NatUdpConfig {
        NatUdpConfig::new(
            self.bind_addr,
            self.relay_server,
            self.peer_addr,
            self.token,
            self.max_direct_attempts,
        )
        .with_attempt_timeout(self.attempt_timeout)
    }

    fn validate(&self) -> Result<(), SceneNetError> {
        let config = self.to_nat_config();
        config
            .validate()
            .map_err(|error| SceneNetError::Config(format!("udp nat config: {error}")))
    }
}

/// Server-side UDP data-plane configuration (`SceneServerConfig::udp`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneUdpServerConfig {
    /// Direct-mode UDP socket bind address (ignored when `nat` is set).
    pub bind_addr: SocketAddr,
    /// Reliable connection configuration shared with clients.
    pub reliable: ReliableConfig,
    /// Optional NAT channel configuration; when set the server establishes one
    /// `UdpChannel` at service creation and serves one NAT client.
    pub nat: Option<SceneUdpServerNatConfig>,
}

impl SceneUdpServerConfig {
    /// Direct-mode configuration with the default reliable settings.
    #[must_use]
    pub fn direct(bind_addr: SocketAddr) -> Self {
        Self {
            bind_addr,
            reliable: ReliableConfig::default(),
            nat: None,
        }
    }

    /// Checks the reliable config, the NAT config (when present) and that the
    /// reliable datagram size can travel through a NAT channel.
    pub fn validate(&self) -> Result<(), SceneNetError> {
        self.reliable
            .validate()
            .map_err(|error| SceneNetError::Config(format!("udp reliable config: {error}")))?;
        if let Some(nat) = &self.nat {
            nat.validate()?;
            if self.reliable.max_datagram_bytes > UDP_RELAY_MAX_PAYLOAD {
                return Err(SceneNetError::Config(format!(
                    "udp reliable max_datagram_bytes {} exceeds the NAT relay payload budget {UDP_RELAY_MAX_PAYLOAD}",
                    self.reliable.max_datagram_bytes
                )));
            }
        }
        Ok(())
    }
}

/// Client-side UDP data-plane configuration (`SceneClientConfig::udp`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneUdpClientConfig {
    /// Local UDP bind address for direct mode (use port `0`).
    pub local_bind: SocketAddr,
    /// Reliable connection configuration; must match the server's config.
    pub reliable: ReliableConfig,
    /// When `true`, the client establishes its data channel through
    /// [`establish_udp_channel`] using `nat` instead of a direct socket.
    pub use_nat_channel: bool,
    /// NAT channel configuration used when `use_nat_channel` is `true`.
    pub nat: Option<NatUdpConfig>,
    /// Fall back to TLS silently when UDP setup/handshake/send fails
    /// (default `true`).
    pub fallback_to_tls: bool,
    /// Budget for the offer + handshake before falling back (when
    /// `fallback_to_tls` is `true`).
    pub handshake_timeout: Duration,
}

impl SceneUdpClientConfig {
    /// Direct-mode configuration with the default reliable settings, fallback
    /// enabled and [`DEFAULT_UDP_HANDSHAKE_TIMEOUT`].
    #[must_use]
    pub fn direct(local_bind: SocketAddr) -> Self {
        Self {
            local_bind,
            reliable: ReliableConfig::default(),
            use_nat_channel: false,
            nat: None,
            fallback_to_tls: true,
            handshake_timeout: DEFAULT_UDP_HANDSHAKE_TIMEOUT,
        }
    }

    /// Enables NAT mode with `nat` as the channel configuration.
    #[must_use]
    pub fn with_nat(mut self, nat: NatUdpConfig) -> Self {
        self.use_nat_channel = true;
        self.nat = Some(nat);
        self
    }

    /// Checks the reliable config, handshake timeout and NAT configuration.
    pub fn validate(&self) -> Result<(), SceneNetError> {
        self.reliable
            .validate()
            .map_err(|error| SceneNetError::Config(format!("udp reliable config: {error}")))?;
        if self.handshake_timeout.is_zero()
            || Instant::now().checked_add(self.handshake_timeout).is_none()
        {
            return Err(SceneNetError::Config(
                "udp handshake_timeout is out of range".to_owned(),
            ));
        }
        if self.use_nat_channel {
            let nat = self.nat.as_ref().ok_or_else(|| {
                SceneNetError::Config(
                    "udp use_nat_channel requires SceneUdpClientConfig::nat".to_owned(),
                )
            })?;
            nat.validate()
                .map_err(|error| SceneNetError::Config(format!("udp nat config: {error}")))?;
            if self.reliable.max_datagram_bytes > UDP_RELAY_MAX_PAYLOAD {
                return Err(SceneNetError::Config(format!(
                    "udp reliable max_datagram_bytes {} exceeds the NAT relay payload budget {UDP_RELAY_MAX_PAYLOAD}",
                    self.reliable.max_datagram_bytes
                )));
            }
        }
        Ok(())
    }
}

/// Sends one datagram through an established UDP channel, mapping errors.
fn nat_send(channel: &UdpChannel, datagram: &[u8]) -> Result<(), SceneNetError> {
    channel
        .send(datagram)
        .map_err(|error| SceneNetError::Udp(format!("nat channel send failed: {error}")))
}

fn transport_error(error: NetServiceError) -> SceneNetError {
    match error {
        NetServiceError::Config(detail) => SceneNetError::Config(format!("udp nat: {detail}")),
        other => SceneNetError::Udp(format!("udp nat: {other}")),
    }
}

fn map_nat_error(error: &SceneNetError) -> bool {
    // Any UDP transport failure is a fallback candidate; configuration errors
    // are not.
    !matches!(error, SceneNetError::Config(_))
}

enum ClientTransport {
    Direct {
        socket: UdpSocket,
        offer_addr: SocketAddr,
    },
    Nat {
        channel: UdpChannel,
        offer_addr: SocketAddr,
    },
}

impl ClientTransport {
    fn offer_addr(&self) -> SocketAddr {
        match self {
            Self::Direct { offer_addr, .. } | Self::Nat { offer_addr, .. } => *offer_addr,
        }
    }

    fn send(&self, peer: SocketAddr, datagram: &[u8]) -> Result<(), SceneNetError> {
        match self {
            Self::Direct { socket, .. } => socket
                .send_to(datagram, peer)
                .map(|_| ())
                .map_err(|error| SceneNetError::Udp(format!("udp send failed: {error}"))),
            Self::Nat { channel, .. } => nat_send(channel, datagram),
        }
    }

    fn recv_available(&self, peer: Option<SocketAddr>) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        match self {
            Self::Direct { socket, .. } => {
                let mut buffer = [0u8; 65_535];
                for _ in 0..64 {
                    match socket.recv_from(&mut buffer) {
                        Ok((len, from)) => {
                            if peer.is_some_and(|expected| expected != from) {
                                continue;
                            }
                            out.push(buffer[..len].to_vec());
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }
            Self::Nat { channel, .. } => {
                for _ in 0..64 {
                    match channel.try_recv() {
                        Ok(Some(bytes)) => out.push(bytes),
                        Ok(None) | Err(_) => break,
                    }
                }
            }
        }
        out
    }
}

/// Client-side UDP data-plane state.
pub(crate) struct ClientUdp {
    config: SceneUdpClientConfig,
    transport: Option<ClientTransport>,
    reliable: Option<ReliableConnection>,
    conn_id: Option<u64>,
    server_peer: Option<SocketAddr>,
    offered: bool,
    offer_addr: Option<SocketAddr>,
    offered_at: Option<Instant>,
    active: bool,
    stats: SceneUdpStats,
    epoch: Instant,
}

impl ClientUdp {
    pub(crate) fn new(config: SceneUdpClientConfig) -> Result<Self, SceneNetError> {
        config.validate()?;
        Ok(Self {
            config,
            transport: None,
            reliable: None,
            conn_id: None,
            server_peer: None,
            offered: false,
            offer_addr: None,
            offered_at: None,
            active: false,
            stats: SceneUdpStats {
                enabled: true,
                ..SceneUdpStats::default()
            },
            epoch: Instant::now(),
        })
    }

    pub(crate) fn now_ns(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    pub(crate) fn stats(&self) -> SceneUdpStats {
        SceneUdpStats {
            active: self.active,
            ..self.stats
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn is_offered(&self) -> bool {
        self.offered
    }

    fn record_fallback(&mut self) {
        self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
        self.reliable = None;
        self.conn_id = None;
        self.server_peer = None;
        self.offered = false;
        self.offer_addr = None;
        self.offered_at = None;
        self.active = false;
    }

    /// Binds/establishes the local transport when needed and returns the
    /// address to announce in `UdpOffer`.
    ///
    /// Setup failures trigger a counted fallback when `fallback_to_tls` is set
    /// (`Ok(None)`), otherwise a [`SceneNetError`] is returned.
    pub(crate) fn prepare_offer(&mut self) -> Result<Option<SocketAddr>, SceneNetError> {
        if self.offered {
            return Ok(self.offer_addr);
        }
        if self.transport.is_none() {
            let setup = if self.config.use_nat_channel {
                let nat = self
                    .config
                    .nat
                    .as_ref()
                    .expect("validated use_nat_channel requires nat");
                match establish_udp_channel(nat) {
                    Ok(channel) => {
                        let offer_addr = channel.local_addr().map_err(transport_error)?;
                        if self.config.reliable.max_datagram_bytes > channel.max_payload() {
                            Err(SceneNetError::Config(format!(
                                "udp reliable max_datagram_bytes {} exceeds NAT channel payload {}",
                                self.config.reliable.max_datagram_bytes,
                                channel.max_payload()
                            )))
                        } else {
                            Ok(ClientTransport::Nat {
                                channel,
                                offer_addr,
                            })
                        }
                    }
                    Err(error) => Err(transport_error(error)),
                }
            } else {
                UdpSocket::bind(self.config.local_bind)
                    .map_err(SceneNetError::Io)
                    .and_then(|socket| {
                        socket
                            .set_nonblocking(true)
                            .map_err(SceneNetError::Io)
                            .and_then(|()| {
                                socket.local_addr().map_err(SceneNetError::Io).map(|addr| {
                                    ClientTransport::Direct {
                                        socket,
                                        offer_addr: addr,
                                    }
                                })
                            })
                    })
            };
            match setup {
                Ok(transport) => self.transport = Some(transport),
                Err(error) => {
                    if self.config.fallback_to_tls && map_nat_error(&error) {
                        self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
                        return Ok(None);
                    }
                    return Err(error);
                }
            }
        }
        let addr = self
            .transport
            .as_ref()
            .map(ClientTransport::offer_addr)
            .expect("transport set above");
        self.offered = true;
        self.offer_addr = Some(addr);
        self.offered_at = Some(Instant::now());
        Ok(Some(addr))
    }

    /// Handles `UdpAccept`: builds the reliable connection and queues the
    /// client handshake.
    pub(crate) fn on_accept(
        &mut self,
        conn_id: u64,
        server_addr: SocketAddr,
        session: SceneSessionToken,
        client: SceneClientId,
    ) -> Result<(), SceneNetError> {
        let now_ns = self.now_ns();
        let mut reliable = ReliableConnection::new(self.config.reliable, conn_id, now_ns)
            .map_err(|error| SceneNetError::Udp(format!("reliable connection failed: {error}")))?;
        let hello = encode_udp_hello(session, client);
        reliable
            .send(&hello)
            .map_err(|error| SceneNetError::Udp(format!("udp handshake send failed: {error}")))?;
        self.reliable = Some(reliable);
        self.conn_id = Some(conn_id);
        self.server_peer = Some(server_addr);
        self.offered = false;
        self.stats.messages_sent = self.stats.messages_sent.saturating_add(1);
        if let Err(error) = self.flush() {
            if self.config.fallback_to_tls {
                self.record_fallback();
                return Ok(());
            }
            self.record_fallback();
            return Err(error);
        }
        Ok(())
    }

    /// Flushes reliable transmissions to the UDP transport.
    fn flush(&mut self) -> Result<(), SceneNetError> {
        let now_ns = self.now_ns();
        let Some(reliable) = self.reliable.as_mut() else {
            return Ok(());
        };
        let datagrams = match reliable.poll_transmit(now_ns) {
            Ok(datagrams) => datagrams,
            Err(error) => return Err(SceneNetError::Udp(format!("reliable transmit: {error}"))),
        };
        let Some(transport) = self.transport.as_ref() else {
            return Ok(());
        };
        let peer = self.server_peer.unwrap_or_else(|| {
            self.config
                .nat
                .as_ref()
                .map_or(self.config.local_bind, |nat| nat.relay_server)
        });
        for datagram in datagrams {
            transport.send(peer, &datagram)?;
            self.stats.packets_sent = self.stats.packets_sent.saturating_add(1);
        }
        Ok(())
    }

    /// Sends one data-plane client message (`Input` / `Ack`) through the
    /// reliable connection.
    pub(crate) fn send_message(
        &mut self,
        session: SceneSessionToken,
        message: &ClientMessage,
    ) -> Result<(), SceneNetError> {
        if !self.active {
            return Err(SceneNetError::Udp(
                "udp data plane is not active".to_owned(),
            ));
        }
        let frame = encode_client_message(message, session).map_err(SceneNetError::Wire)?;
        {
            let Some(reliable) = self.reliable.as_mut() else {
                return Err(SceneNetError::Udp(
                    "udp reliable connection missing".to_owned(),
                ));
            };
            reliable
                .send(&frame)
                .map_err(|error| SceneNetError::Udp(format!("udp frame send failed: {error}")))?;
        }
        self.stats.messages_sent = self.stats.messages_sent.saturating_add(1);
        self.flush()
    }

    /// Receives available datagrams, feeds the reliable connection and pushes
    /// complete server frames into `out_frames` (in delivery order).
    ///
    /// Returns `Ok(true)` when the client should fall back to TLS (state was
    /// already reset and the fallback counted), `Ok(false)` otherwise.
    pub(crate) fn drain(
        &mut self,
        session: SceneSessionToken,
        client: SceneClientId,
        out_frames: &mut Vec<Vec<u8>>,
    ) -> bool {
        // Handshake timeout before the data plane became active.
        if !self.active && self.reliable.is_some() {
            if let Some(offered_at) = self.offered_at {
                if offered_at.elapsed() >= self.config.handshake_timeout {
                    self.record_fallback();
                    return self.config.fallback_to_tls;
                }
            }
        }
        let peer = self.server_peer;
        let Some(transport) = self.transport.as_ref() else {
            return false;
        };
        let datagrams = transport.recv_available(peer);
        let now_ns = self.now_ns();
        let mut fallback = false;
        for datagram in datagrams {
            let Some(reliable) = self.reliable.as_mut() else {
                break;
            };
            match reliable.on_datagram(&datagram, now_ns) {
                Ok(messages) => {
                    self.stats.packets_received = self.stats.packets_received.saturating_add(1);
                    for message in messages {
                        if let Some((hello_session, hello_client)) = decode_udp_hello(&message) {
                            if hello_session == session && hello_client == client && !self.active {
                                self.active = true;
                                self.offered_at = None;
                                self.stats.handshakes = self.stats.handshakes.saturating_add(1);
                            }
                            continue;
                        }
                        if self.active {
                            self.stats.messages_received =
                                self.stats.messages_received.saturating_add(1);
                            out_frames.push(message);
                        }
                    }
                }
                Err(ReliableError::TooManyRetransmits { .. }) | Err(ReliableError::Closed) => {
                    fallback = true;
                    break;
                }
                Err(_) => {}
            }
        }
        if fallback {
            self.record_fallback();
            return self.config.fallback_to_tls;
        }
        if self.reliable.is_some() && self.flush().is_err() {
            self.record_fallback();
            return self.config.fallback_to_tls;
        }
        false
    }

    /// Explicitly suspends UDP (sends `UdpDisable` from the caller). Returns
    /// whether UDP was offered or active (and the fallback was counted).
    pub(crate) fn suspend(&mut self) -> bool {
        let was = self.active || self.reliable.is_some() || self.offered;
        if was {
            self.record_fallback();
        }
        was
    }

    /// Server-side `UdpDisable` notice: falls back without sending anything.
    pub(crate) fn on_server_disable(&mut self) -> bool {
        let was = self.active || self.reliable.is_some() || self.offered;
        if was {
            self.record_fallback();
        }
        was
    }

    /// Prepares for a new connection: drops the reliable state but keeps the
    /// bound/established transport so the same local endpoint can be offered.
    pub(crate) fn reset_for_reconnect(&mut self) {
        self.reliable = None;
        self.conn_id = None;
        self.server_peer = None;
        self.offered = false;
        self.offer_addr = None;
        self.offered_at = None;
        self.active = false;
    }

    /// Resumes UDP after a fallback: starts a fresh offer on the same (or a
    /// newly bound) transport.
    pub(crate) fn resume(&mut self) -> Result<Option<SocketAddr>, SceneNetError> {
        self.reset_for_reconnect();
        self.prepare_offer()
    }
}

struct ServerUdpPeer {
    client: SceneClientId,
    session: SceneSessionToken,
    reliable: ReliableConnection,
    active: bool,
    direct_addr: Option<SocketAddr>,
    nat: bool,
}

/// Events produced by draining the server UDP socket.
#[derive(Default)]
pub(crate) struct ServerUdpEvents {
    /// Decoded reliable messages per client (still encoded `TRSC` frames).
    pub messages: Vec<(SceneClientId, Vec<u8>)>,
    /// Clients whose UDP connection failed and that need a TLS fallback.
    pub failed: Vec<SceneClientId>,
}

/// Server-side UDP data-plane state.
pub(crate) struct ServerUdp {
    direct: Option<UdpSocket>,
    nat: Option<UdpChannel>,
    local_addr: SocketAddr,
    reliable_config: ReliableConfig,
    peers: std::collections::BTreeMap<u64, ServerUdpPeer>,
    addr_index: std::collections::BTreeMap<SocketAddr, u64>,
    client_index: std::collections::BTreeMap<SceneClientId, u64>,
    nat_peer: Option<u64>,
    next_conn_id: u64,
    stats: SceneUdpStats,
    epoch: Instant,
}

impl ServerUdp {
    pub(crate) fn new(config: &SceneUdpServerConfig) -> Result<Self, SceneNetError> {
        config.validate()?;
        let stats = SceneUdpStats {
            enabled: true,
            ..SceneUdpStats::default()
        };
        if let Some(nat_config) = &config.nat {
            let channel =
                establish_udp_channel(&nat_config.to_nat_config()).map_err(transport_error)?;
            if config.reliable.max_datagram_bytes > channel.max_payload() {
                return Err(SceneNetError::Config(format!(
                    "udp reliable max_datagram_bytes {} exceeds NAT channel payload {}",
                    config.reliable.max_datagram_bytes,
                    channel.max_payload()
                )));
            }
            let local_addr = channel.local_addr().map_err(transport_error)?;
            Ok(Self {
                direct: None,
                nat: Some(channel),
                local_addr,
                reliable_config: config.reliable,
                peers: std::collections::BTreeMap::new(),
                addr_index: std::collections::BTreeMap::new(),
                client_index: std::collections::BTreeMap::new(),
                nat_peer: None,
                next_conn_id: 1,
                stats,
                epoch: Instant::now(),
            })
        } else {
            let socket = UdpSocket::bind(config.bind_addr)?;
            socket.set_nonblocking(true)?;
            let local_addr = socket.local_addr()?;
            Ok(Self {
                direct: Some(socket),
                nat: None,
                local_addr,
                reliable_config: config.reliable,
                peers: std::collections::BTreeMap::new(),
                addr_index: std::collections::BTreeMap::new(),
                client_index: std::collections::BTreeMap::new(),
                nat_peer: None,
                next_conn_id: 1,
                stats,
                epoch: Instant::now(),
            })
        }
    }

    pub(crate) fn now_ns(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    pub(crate) fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub(crate) fn stats(&self) -> SceneUdpStats {
        self.stats
    }

    pub(crate) fn active_clients(&self) -> Vec<SceneClientId> {
        self.peers
            .values()
            .filter(|peer| peer.active)
            .map(|peer| peer.client)
            .collect()
    }

    pub(crate) fn is_active(&self, client: SceneClientId) -> bool {
        self.client_index
            .get(&client)
            .and_then(|conn_id| self.peers.get(conn_id))
            .is_some_and(|peer| peer.active)
    }

    /// Removes a peer and its indexes, returning whether one existed.
    fn drop_peer(&mut self, conn_id: u64) -> Option<ServerUdpPeer> {
        let peer = self.peers.remove(&conn_id)?;
        if let Some(addr) = peer.direct_addr {
            if self.addr_index.get(&addr) == Some(&conn_id) {
                self.addr_index.remove(&addr);
            }
        }
        if self.client_index.get(&peer.client) == Some(&conn_id) {
            self.client_index.remove(&peer.client);
        }
        if self.nat_peer == Some(conn_id) {
            self.nat_peer = None;
        }
        Some(peer)
    }

    pub(crate) fn remove_client(&mut self, client: SceneClientId) -> bool {
        if let Some(conn_id) = self.client_index.get(&client).copied() {
            self.drop_peer(conn_id).is_some()
        } else {
            false
        }
    }

    /// Registers one `UdpOffer`; returns the accepted `(conn_id, local_addr)`
    /// or a reject code.
    pub(crate) fn on_offer(
        &mut self,
        client: SceneClientId,
        session: SceneSessionToken,
        addr: SocketAddr,
    ) -> Result<(u64, SocketAddr), SceneRejectCode> {
        let now_ns = self.now_ns();
        let nat_mode = self.nat.is_some();
        if nat_mode {
            if let Some(existing) = self.nat_peer {
                let same_client = self
                    .peers
                    .get(&existing)
                    .is_some_and(|peer| peer.client == client);
                if !same_client {
                    return Err(SceneRejectCode::Unavailable);
                }
            }
        }
        // Replace any previous UDP peer of this client (fresh offer / reconnect).
        self.remove_client(client);
        let conn_id = self.next_conn_id;
        self.next_conn_id = self.next_conn_id.wrapping_add(1).max(1);
        let mut reliable = ReliableConnection::new(self.reliable_config, conn_id, now_ns)
            .map_err(|_| SceneRejectCode::Unavailable)?;
        let hello = encode_udp_hello(session, client);
        if reliable.send(&hello).is_err() {
            return Err(SceneRejectCode::Unavailable);
        }
        let peer = ServerUdpPeer {
            client,
            session,
            reliable,
            active: false,
            direct_addr: if nat_mode { None } else { Some(addr) },
            nat: nat_mode,
        };
        self.peers.insert(conn_id, peer);
        self.client_index.insert(client, conn_id);
        if nat_mode {
            self.nat_peer = Some(conn_id);
        } else {
            self.addr_index.insert(addr, conn_id);
        }
        self.stats.messages_sent = self.stats.messages_sent.saturating_add(1);
        if self.flush_peer(conn_id, now_ns).is_err() {
            self.drop_peer(conn_id);
            return Err(SceneRejectCode::Unavailable);
        }
        Ok((conn_id, self.local_addr))
    }

    /// Sends and flushes one reliable datagram batch for a peer.
    fn flush_peer(&mut self, conn_id: u64, now_ns: u64) -> Result<(), ()> {
        let Self {
            direct,
            nat,
            peers,
            stats,
            ..
        } = self;
        let peer = peers.get_mut(&conn_id).ok_or(())?;
        let datagrams = peer.reliable.poll_transmit(now_ns).map_err(|_| ())?;
        for datagram in datagrams {
            if peer.nat {
                let channel = nat.as_ref().ok_or(())?;
                nat_send(channel, &datagram).map_err(|_| ())?;
            } else {
                let socket = direct.as_ref().ok_or(())?;
                let addr = peer.direct_addr.ok_or(())?;
                socket.send_to(&datagram, addr).map_err(|_| ())?;
            }
            stats.packets_sent = stats.packets_sent.saturating_add(1);
        }
        Ok(())
    }

    /// Sends one server data-plane frame through the reliable connection.
    /// On failure the peer is removed and `Err` is returned so the caller can
    /// fall back to TLS.
    pub(crate) fn send_frame(&mut self, client: SceneClientId, frame: &[u8]) -> Result<(), ()> {
        let Some(conn_id) = self.client_index.get(&client).copied() else {
            return Err(());
        };
        let now_ns = self.now_ns();
        {
            let peer = self.peers.get_mut(&conn_id).ok_or(())?;
            if !peer.active {
                return Err(());
            }
            if peer.reliable.send(frame).is_err() {
                self.drop_peer(conn_id);
                return Err(());
            }
        }
        self.stats.messages_sent = self.stats.messages_sent.saturating_add(1);
        if self.flush_peer(conn_id, now_ns).is_err() {
            self.drop_peer(conn_id);
            return Err(());
        }
        Ok(())
    }

    /// Receives datagrams, feeds reliable connections and flushes pending
    /// transmissions and acknowledgements.
    pub(crate) fn drain(&mut self) -> ServerUdpEvents {
        let now_ns = self.now_ns();
        let mut datagrams: Vec<(u64, Vec<u8>)> = Vec::new();
        if let Some(socket) = self.direct.as_ref() {
            let mut buffer = [0u8; 65_535];
            for _ in 0..128 {
                match socket.recv_from(&mut buffer) {
                    Ok((len, from)) => {
                        if let Some(conn_id) = self.addr_index.get(&from).copied() {
                            datagrams.push((conn_id, buffer[..len].to_vec()));
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        } else if let Some(channel) = self.nat.as_ref() {
            if let Some(conn_id) = self.nat_peer {
                for _ in 0..128 {
                    match channel.try_recv() {
                        Ok(Some(bytes)) => datagrams.push((conn_id, bytes)),
                        Ok(None) | Err(_) => break,
                    }
                }
            }
        }
        let mut events = ServerUdpEvents::default();
        let mut failed_conns: Vec<u64> = Vec::new();
        for (conn_id, datagram) in datagrams {
            let Some(peer) = self.peers.get_mut(&conn_id) else {
                continue;
            };
            match peer.reliable.on_datagram(&datagram, now_ns) {
                Ok(messages) => {
                    self.stats.packets_received = self.stats.packets_received.saturating_add(1);
                    for message in messages {
                        if let Some((hello_session, hello_client)) = decode_udp_hello(&message) {
                            if hello_session == peer.session
                                && hello_client == peer.client
                                && !peer.active
                            {
                                peer.active = true;
                                self.stats.handshakes = self.stats.handshakes.saturating_add(1);
                            }
                            continue;
                        }
                        if peer.active {
                            self.stats.messages_received =
                                self.stats.messages_received.saturating_add(1);
                            events.messages.push((peer.client, message));
                        }
                    }
                }
                Err(ReliableError::TooManyRetransmits { .. }) | Err(ReliableError::Closed) => {
                    failed_conns.push(conn_id);
                }
                Err(_) => {}
            }
        }
        let conns: Vec<u64> = self.peers.keys().copied().collect();
        for conn_id in conns {
            if failed_conns.contains(&conn_id) {
                continue;
            }
            if self.flush_peer(conn_id, now_ns).is_err() {
                failed_conns.push(conn_id);
            }
        }
        for conn_id in failed_conns {
            if let Some(peer) = self.drop_peer(conn_id) {
                events.failed.push(peer.client);
            }
        }
        events
    }

    /// Marks a peer failed programmatically (for example a TLS-side disable).
    pub(crate) fn note_fallback(&mut self) {
        self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
    }
}

impl fmt::Debug for ClientUdp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientUdp")
            .field("offered", &self.offered)
            .field("active", &self.active)
            .field("conn_id", &self.conn_id)
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ServerUdp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerUdp")
            .field("local_addr", &self.local_addr)
            .field("peers", &self.peers.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_nat::{RelayConfig, RelayServer};

    fn loopback(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[test]
    fn hello_roundtrip_and_rejection() {
        let session = SceneSessionToken::new(7).unwrap();
        let client = SceneClientId::new(3).unwrap();
        let hello = encode_udp_hello(session, client);
        assert_eq!(hello.len(), SCENE_UDP_HELLO_BYTES);
        assert_eq!(decode_udp_hello(&hello), Some((session, client)));
        assert_eq!(decode_udp_hello(&hello[..23]), None);
        let mut bad_magic = hello;
        bad_magic[0] = b'X';
        assert_eq!(decode_udp_hello(&bad_magic), None);
        let mut zero_session = hello;
        zero_session[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(decode_udp_hello(&zero_session), None);
        let session = SceneSessionToken::new(1).unwrap();
        let client = SceneClientId::new(1).unwrap();
        let _ = (session, client);
    }

    #[test]
    fn configs_validate_and_nat_debug_redacts_token() {
        let server = SceneUdpServerConfig::direct(loopback(0));
        assert!(server.validate().is_ok());
        let client = SceneUdpClientConfig::direct(loopback(0));
        assert!(client.fallback_to_tls);
        assert!(client.validate().is_ok());

        let nat_server = SceneUdpServerConfig {
            bind_addr: loopback(0),
            reliable: ReliableConfig {
                max_datagram_bytes: 1024,
                ..ReliableConfig::default()
            },
            nat: Some(SceneUdpServerNatConfig {
                bind_addr: loopback(0),
                relay_server: loopback(9),
                peer_addr: loopback(10),
                token: [0xab; 16],
                max_direct_attempts: 1,
                attempt_timeout: Duration::from_millis(10),
            }),
        };
        assert!(nat_server.validate().is_ok());
        let debug = format!("{:?}", nat_server.nat.as_ref().unwrap());
        assert!(debug.contains("redacted"));
        assert!(!debug.contains("abab"));
        let nat_client = SceneUdpClientConfig {
            reliable: ReliableConfig {
                max_datagram_bytes: 1024,
                ..ReliableConfig::default()
            },
            ..SceneUdpClientConfig::direct(loopback(0)).with_nat(NatUdpConfig::new(
                loopback(0),
                loopback(9),
                loopback(10),
                [0xab; 16],
                1,
            ))
        };
        assert!(nat_client.validate().is_ok());
        // Default reliable datagram size does not fit the relay budget.
        let too_big_client = SceneUdpClientConfig::direct(loopback(0)).with_nat(NatUdpConfig::new(
            loopback(0),
            loopback(9),
            loopback(10),
            [0xab; 16],
            1,
        ));
        assert!(matches!(
            too_big_client.validate(),
            Err(SceneNetError::Config(_))
        ));
        let too_big = SceneUdpServerConfig {
            reliable: ReliableConfig::default(),
            ..nat_server
        };
        assert!(matches!(too_big.validate(), Err(SceneNetError::Config(_))));
        let missing_nat = SceneUdpClientConfig {
            use_nat_channel: true,
            nat: None,
            ..SceneUdpClientConfig::direct(loopback(0))
        };
        assert!(matches!(
            missing_nat.validate(),
            Err(SceneNetError::Config(_))
        ));
    }

    #[test]
    fn server_and_client_configs_cover_bad_budgets() {
        let bad_reliable = ReliableConfig {
            max_datagram_bytes: 10,
            ..ReliableConfig::default()
        };
        assert!(matches!(
            SceneUdpServerConfig {
                bind_addr: loopback(0),
                reliable: bad_reliable,
                nat: None,
            }
            .validate(),
            Err(SceneNetError::Config(_))
        ));
        let zero_timeout = SceneUdpClientConfig {
            handshake_timeout: Duration::ZERO,
            ..SceneUdpClientConfig::direct(loopback(0))
        };
        assert!(matches!(
            zero_timeout.validate(),
            Err(SceneNetError::Config(_))
        ));
        let _ = RelayServer::bind(loopback(0), RelayConfig::default()).unwrap();
        let _ = trit_nat::NatError::TooLarge;
    }
}
