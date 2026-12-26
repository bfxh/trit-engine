//! Client-side UDP transport: `ClientTransport` and `ClientUdp`.
//!
//! Split out of `scene_udp.rs` in round 107; same code, own module.

use super::*;

pub(super) enum ClientTransport {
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
    pub(super) fn offer_addr(&self) -> SocketAddr {
        match self {
            Self::Direct { offer_addr, .. } | Self::Nat { offer_addr, .. } => *offer_addr,
        }
    }

    pub(super) fn send(&self, peer: SocketAddr, datagram: &[u8]) -> Result<(), SceneNetError> {
        match self {
            Self::Direct { socket, .. } => socket
                .send_to(datagram, peer)
                .map(|_| ())
                .map_err(|error| SceneNetError::Udp(format!("udp send failed: {error}"))),
            Self::Nat { channel, .. } => nat_send(channel, datagram),
        }
    }

    pub(super) fn recv_available(&self, peer: Option<SocketAddr>) -> Vec<Vec<u8>> {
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
    pub(super) config: SceneUdpClientConfig,
    pub(super) transport: Option<ClientTransport>,
    pub(super) reliable: Option<ReliableConnection>,
    pub(super) conn_id: Option<u64>,
    pub(super) server_peer: Option<SocketAddr>,
    pub(super) offered: bool,
    pub(super) offer_addr: Option<SocketAddr>,
    pub(super) offered_at: Option<Instant>,
    pub(super) active: bool,
    pub(super) stats: SceneUdpStats,
    pub(super) epoch: Instant,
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

    pub(super) fn record_fallback(&mut self) {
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
    pub(super) fn flush(&mut self) -> Result<(), SceneNetError> {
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
