//! Server-side UDP peer: peer/event structs, `ServerUdp` and its debug impl.
//!
//! Split out of `scene_udp.rs` in round 107; same code, own module.

use super::*;

pub(super) struct ServerUdpPeer {
    pub(super) client: SceneClientId,
    pub(super) session: SceneSessionToken,
    pub(super) reliable: ReliableConnection,
    pub(super) active: bool,
    pub(super) direct_addr: Option<SocketAddr>,
    pub(super) nat: bool,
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
    pub(super) direct: Option<UdpSocket>,
    pub(super) nat: Option<UdpChannel>,
    pub(super) local_addr: SocketAddr,
    pub(super) reliable_config: ReliableConfig,
    pub(super) peers: std::collections::BTreeMap<u64, ServerUdpPeer>,
    pub(super) addr_index: std::collections::BTreeMap<SocketAddr, u64>,
    pub(super) client_index: std::collections::BTreeMap<SceneClientId, u64>,
    pub(super) nat_peer: Option<u64>,
    pub(super) next_conn_id: u64,
    pub(super) stats: SceneUdpStats,
    pub(super) epoch: Instant,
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
    pub(super) fn drop_peer(&mut self, conn_id: u64) -> Option<ServerUdpPeer> {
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
    pub(super) fn flush_peer(&mut self, conn_id: u64, now_ns: u64) -> Result<(), ()> {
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

impl fmt::Debug for ServerUdp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerUdp")
            .field("local_addr", &self.local_addr)
            .field("peers", &self.peers.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}
