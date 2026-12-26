//! `ServerService`: construction and read-only accessors.
//!
//! Split out of `server.rs` in round 107; same code, own module.

use super::*;

impl ServerService {
    /// Build a service around an already bound and configured [`SecureServer`]
    /// and a fresh default world.
    ///
    /// The secure server's authentication stores (PSK, password, mTLS client
    /// roots), TLS identity, rate limiter and `SecureConfig` are the caller's
    /// responsibility; configure `SecureConfig::limits` at least as large as
    /// `ServerConfig::outbound_limits()` so snapshots fit, and prefer a small
    /// `SecureConfig::io_timeout` (see the module documentation). The accept
    /// thread is started immediately; drop or [`ServerService::shutdown`] the
    /// service to stop it.
    ///
    /// Errors: invalid [`ServerServiceConfig`] or [`ServerConfig`]
    /// ([`NetServiceError::Config`] / [`NetServiceError::LinkConfig`]) or a
    /// failure to spawn the accept thread ([`NetServiceError::Io`]).
    pub fn new(
        secure_server: SecureServer,
        server_config: ServerConfig,
        config: ServerServiceConfig,
    ) -> Result<Self, NetServiceError> {
        let authority = AuthoritativeServer::new(server_config)?;
        Self::with_authority(secure_server, authority, config)
    }

    /// Like [`ServerService::new`], but around a caller-provided
    /// [`trit_world::World`] (for example a scene with statics). The starting
    /// authority tick is the world's tick count.
    pub fn new_with_world(
        secure_server: SecureServer,
        server_config: ServerConfig,
        config: ServerServiceConfig,
        world: World,
    ) -> Result<Self, NetServiceError> {
        let authority = AuthoritativeServer::with_world(server_config, world)?;
        Self::with_authority(secure_server, authority, config)
    }

    pub(super) fn with_authority(
        secure_server: SecureServer,
        authority: AuthoritativeServer,
        config: ServerServiceConfig,
    ) -> Result<Self, NetServiceError> {
        config.validate()?;
        let next_tick = Instant::now()
            .checked_add(config.tick_interval)
            .ok_or_else(|| NetServiceError::Config("tick_interval is too large".to_owned()))?;
        let secure = Arc::new(secure_server);
        let (events_tx, events_rx) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
        let (handles_tx, handles_rx) = mpsc::channel();
        let accept_stop = Arc::new(AtomicBool::new(false));
        let accept_secure = Arc::clone(&secure);
        let accept_events = events_tx.clone();
        let accept_stop_thread = Arc::clone(&accept_stop);
        let outbox_capacity = config.outbox_capacity;
        let accept_thread = thread::Builder::new()
            .name("trit-netsvc-accept".to_owned())
            .spawn(move || {
                accept_loop(
                    accept_secure,
                    accept_events,
                    handles_tx,
                    accept_stop_thread,
                    outbox_capacity,
                )
            })?;
        Ok(Self {
            secure,
            authority,
            config,
            events_rx,
            accept_stop,
            accept_thread: Some(accept_thread),
            worker_handles_rx: handles_rx,
            pending_handles: BTreeMap::new(),
            connections: BTreeMap::new(),
            sessions: BTreeMap::new(),
            identity_index: BTreeMap::new(),
            leases: BTreeMap::new(),
            next_tick,
            stats: ServiceStats::default(),
            closed: false,
        })
    }

    /// Local address of the underlying [`SecureServer`] listener.
    pub fn local_addr(&self) -> Result<SocketAddr, NetServiceError> {
        Ok(self.secure.local_addr()?)
    }

    /// The underlying [`SecureServer`], for example to hot-rotate credentials
    /// or TLS material while the service runs.
    pub fn secure_server(&self) -> &SecureServer {
        &self.secure
    }

    /// The service configuration in force.
    pub fn config(&self) -> &ServerServiceConfig {
        &self.config
    }

    /// Read-only view of the authoritative server (sessions, world, tick).
    pub fn server(&self) -> &AuthoritativeServer {
        &self.authority
    }

    /// Mutable view of the authoritative server, for tests and shutdown
    /// orchestration. Mutating sessions behind the service's back is the
    /// caller's responsibility; prefer the service loop for normal operation.
    pub fn server_mut(&mut self) -> &mut AuthoritativeServer {
        &mut self.authority
    }

    /// Current authority tick.
    pub fn current_tick(&self) -> u64 {
        self.authority.current_tick()
    }

    /// Cumulative service statistics.
    pub fn stats(&self) -> ServiceStats {
        self.stats
    }

    /// Every tracked session, online or leased, in ascending client id order.
    pub fn clients(&self) -> Vec<ClientInfo> {
        self.sessions
            .iter()
            .map(|(client, entry)| ClientInfo {
                client: *client,
                session: entry.welcome.session,
                body: entry.welcome.body,
                identity: entry.identity.clone(),
                name: entry.name.clone(),
                connected: entry.online.is_some(),
                lease: self.leases.get(client).cloned(),
            })
            .collect()
    }

    /// Client ids of the sessions that currently have a live connection, in
    /// ascending order.
    pub fn online_clients(&self) -> Vec<ClientId> {
        self.sessions
            .iter()
            .filter(|(_, entry)| entry.online.is_some())
            .map(|(client, _)| *client)
            .collect()
    }

    /// The lease of `client`, if its session is currently waiting for a
    /// reconnect.
    pub fn lease(&self, client: ClientId) -> Option<&LeaseRecord> {
        self.leases.get(&client)
    }

    /// All live leases in ascending client id order.
    pub fn leases(&self) -> Vec<LeaseRecord> {
        self.leases.values().cloned().collect()
    }

    /// Number of live leases.
    pub fn lease_count(&self) -> usize {
        self.leases.len()
    }

    /// Number of tracked authenticated connections (joined or not).
    pub fn connection_count(&self) -> usize {
        self.connections.len()
    }

    /// Whether [`ServerService::shutdown`] already ran.
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}
