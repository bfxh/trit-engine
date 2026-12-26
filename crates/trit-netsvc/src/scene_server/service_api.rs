//! `SceneServerService`: construction and read-only accessors.
//!
//! Split out of `scene_server.rs` in round 107; same code, own module.

use super::*;

impl SceneServerService {
    /// Builds a scene service around an already bound and configured
    /// [`SecureServer`], a caller-built [`SceneRuntime`] and an input handler.
    ///
    /// The runtime keeps its own schedule/systems and fixed step; the caller's
    /// thread drives it through [`SceneServerService::poll`],
    /// [`SceneServerService::step_once`] or [`SceneServerService::run`]. The
    /// secure server's authentication stores (PSK, password, mTLS client
    /// roots), TLS identity, rate limiter and `SecureConfig` are the caller's
    /// responsibility. `SecureConfig::limits` must satisfy
    /// [`validate_scene_secure_limits`] (at least 24 `max_players` and 1802
    /// `max_frame_bytes`); the `trit_link::Limits` defaults satisfy this. A
    /// small `io_timeout` (for example 10–50 ms) keeps the loop responsive.
    /// The accept thread is started immediately; drop or
    /// [`SceneServerService::shutdown`] the service to stop it.
    ///
    /// Errors: invalid [`SceneServerConfig`],
    /// insufficient `SecureConfig::limits`, invalid history capacity or a
    /// failure to spawn the accept thread.
    pub fn new(
        secure_server: SecureServer,
        runtime: SceneRuntime,
        config: SceneServerConfig,
        handler: Box<dyn SceneInputHandler>,
    ) -> Result<Self, SceneNetError> {
        config.validate()?;
        validate_scene_secure_limits(&secure_server.config().limits)?;
        let history = SnapshotHistory::new(config.history_capacity)
            .map_err(|error| SceneNetError::Config(format!("invalid history_capacity: {error}")))?;
        let recorder = if config.recording {
            Some(SceneNetReplayRecorder::new(&runtime).map_err(SceneNetError::Replay)?)
        } else {
            None
        };
        let udp = match &config.udp {
            Some(udp_config) => Some(ServerUdp::new(udp_config)?),
            None => None,
        };
        let next_tick = Instant::now()
            .checked_add(Duration::from_nanos(config.tick_interval_ns))
            .ok_or_else(|| SceneNetError::Config("tick_interval_ns is too large".to_owned()))?;
        let secure = Arc::new(secure_server);
        let (events_tx, events_rx) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
        let (handles_tx, handles_rx) = mpsc::channel();
        let accept_stop = Arc::new(AtomicBool::new(false));
        let accept_secure = Arc::clone(&secure);
        let accept_events = events_tx.clone();
        let accept_stop_thread = Arc::clone(&accept_stop);
        let outbox_capacity = config.outbox_capacity;
        let accept_thread = thread::Builder::new()
            .name("trit-netsvc-scene-accept".to_owned())
            .spawn(move || {
                scene_accept_loop(
                    accept_secure,
                    accept_events,
                    handles_tx,
                    accept_stop_thread,
                    outbox_capacity,
                )
            })?;
        Ok(Self {
            secure,
            runtime,
            config,
            handler,
            history,
            history_ticks: VecDeque::new(),
            last_snapshot: None,
            validator: None,
            aoi_state: AoiState::default(),
            client_histories: BTreeMap::new(),
            latest_client_snapshots: BTreeMap::new(),
            bandwidth_state: BandwidthState::default(),
            recorder,
            pending_inputs: VecDeque::new(),
            udp,
            udp_reported: SceneUdpStats::default(),
            events_rx,
            accept_stop,
            accept_thread: Some(accept_thread),
            worker_handles_rx: handles_rx,
            pending_handles: BTreeMap::new(),
            connections: BTreeMap::new(),
            sessions: BTreeMap::new(),
            identity_index: BTreeMap::new(),
            leases: BTreeMap::new(),
            next_client_id: 1,
            next_session_token: 1,
            next_tick,
            stats: SceneServiceStats::default(),
            last_error: None,
            closed: false,
        })
    }

    /// Builds a scene service with the built-in [`ResourceInputHandler`].
    pub fn new_with_default_handler(
        secure_server: SecureServer,
        runtime: SceneRuntime,
        config: SceneServerConfig,
    ) -> Result<Self, SceneNetError> {
        Self::new(
            secure_server,
            runtime,
            config,
            Box::new(ResourceInputHandler::new()),
        )
    }

    /// Local address of the underlying [`SecureServer`] listener.
    pub fn local_addr(&self) -> Result<SocketAddr, SceneNetError> {
        Ok(self.secure.local_addr()?)
    }

    /// The underlying [`SecureServer`].
    pub fn secure_server(&self) -> &SecureServer {
        &self.secure
    }

    /// The service configuration in force.
    pub fn config(&self) -> &SceneServerConfig {
        &self.config
    }

    /// Read-only view of the authoritative runtime (scene, resources, timers,
    /// clock, schedule, changes).
    pub fn runtime(&self) -> &SceneRuntime {
        &self.runtime
    }

    /// Mutable view of the authoritative runtime, intended for tests and
    /// administrative orchestration only.
    ///
    /// Direct edits made between ticks (scene entities/components, resources,
    /// schedule, timers) are picked up by the next tick's replication
    /// snapshot; they do not rewrite already stored history baselines or
    /// already queued snapshots, so existing clients reconcile them through
    /// the next snapshot delta. Mutating the runtime while the service loop is
    /// running is the caller's responsibility.
    pub fn runtime_mut(&mut self) -> &mut SceneRuntime {
        &mut self.runtime
    }

    /// Installs an input validator / anti-cheat hook (replaces any previous
    /// one).
    pub fn set_input_validator(&mut self, validator: Box<dyn SceneInputValidator>) {
        self.validator = Some(validator);
    }

    /// Removes the installed input validator, if any.
    pub fn clear_input_validator(&mut self) {
        self.validator = None;
    }

    /// Builder-style variant of [`SceneServerService::set_input_validator`].
    #[must_use]
    pub fn with_validator(mut self, validator: Box<dyn SceneInputValidator>) -> Self {
        self.set_input_validator(validator);
        self
    }

    /// Binds `client` to a focus entity for area-of-interest filtering
    /// (`None` removes the focus and makes the client unfiltered again).
    ///
    /// Focus mappings belong to a session; they survive leases until the
    /// session is removed. They only take effect when
    /// [`SceneServerConfig::aoi`] is configured.
    pub fn set_client_focus(
        &mut self,
        client: SceneClientId,
        entity: Option<trit_scene::EntityId>,
    ) {
        let was_focused = self.aoi_state.focus(client).is_some();
        self.aoi_state.set_focus(client, entity);
        // Clearing the focus switches the client from per-client AOI history
        // back to the global unfiltered baseline; the client's actual replica
        // is still filtered, so force a full snapshot next tick.
        if was_focused && entity.is_none() {
            let next_tick = self.runtime.time().tick.saturating_add(1);
            if let Some(entry) = self.sessions.get_mut(&client) {
                entry.force_full = true;
                entry.force_full_after = Some(next_tick);
            }
        }
    }

    /// Current focus entity of `client`, if configured.
    pub fn client_focus(&self, client: SceneClientId) -> Option<trit_scene::EntityId> {
        self.aoi_state.focus(client)
    }

    /// Number of snapshots currently retained as delta baselines.
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Oldest snapshot tick still retained as a delta baseline.
    pub fn history_oldest_tick(&self) -> Option<u64> {
        self.history_ticks.front().copied()
    }

    /// Capacity of the snapshot baseline history.
    pub fn history_capacity(&self) -> usize {
        self.history.capacity()
    }

    /// Starts recording authoritative input frames with a
    /// [`SceneNetReplayRecorder`] initialized from the current runtime state.
    ///
    /// While a recording is active accepted inputs are queued and applied in
    /// order at each tick through the recorder (see the module docs); call
    /// [`SceneServerService::take_recording`] to finish and export the replay.
    pub fn start_recording(&mut self) -> Result<(), SceneNetError> {
        if self.recorder.is_none() {
            self.recorder =
                Some(SceneNetReplayRecorder::new(&self.runtime).map_err(SceneNetError::Replay)?);
        }
        Ok(())
    }

    /// Whether a recording is active.
    pub fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }

    /// Finishes and returns the current recording, if any (leaves the service
    /// not recording). Queued inputs not yet applied at a tick are not part of
    /// the returned replay.
    pub fn take_recording(&mut self) -> Option<SceneNetReplay> {
        self.recorder.take().map(SceneNetReplayRecorder::finish)
    }

    /// Local address of the server's UDP data plane (direct socket address or
    /// NAT channel local address), if configured.
    pub fn udp_local_addr(&self) -> Option<SocketAddr> {
        self.udp.as_ref().map(ServerUdp::local_addr)
    }

    /// Cumulative UDP data-plane statistics (disabled counters when UDP is not
    /// configured).
    pub fn udp_stats(&self) -> SceneUdpStats {
        self.udp
            .as_ref()
            .map_or_else(SceneUdpStats::default, ServerUdp::stats)
    }

    /// Online clients whose reliable UDP data plane completed its handshake.
    pub fn udp_ready_clients(&self) -> Vec<SceneClientId> {
        self.udp
            .as_ref()
            .map(ServerUdp::active_clients)
            .unwrap_or_default()
    }

    /// Current runtime tick (`runtime.time().tick()`).
    pub fn current_tick(&self) -> u64 {
        self.runtime.time().tick
    }

    /// Tick of the latest published replication snapshot, if any.
    pub fn last_snapshot_tick(&self) -> Option<u64> {
        self.last_snapshot.as_ref().map(|snapshot| snapshot.tick)
    }

    /// Cumulative service statistics.
    pub fn stats(&self) -> SceneServiceStats {
        self.stats
    }

    /// The most recent internal non-fatal service error (tick failure,
    /// replication failure, snapshot encode failure), if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Every tracked session, online or leased, in ascending client id order.
    pub fn clients(&self) -> Vec<SceneClientInfo> {
        self.sessions
            .iter()
            .map(|(client, entry)| SceneClientInfo {
                client: *client,
                session: entry.session,
                identity: entry.identity.clone(),
                name: entry.name.clone(),
                connected: entry.online.is_some(),
                last_input_seq: entry.last_input_seq,
                acked_tick: entry.acked_tick,
                last_sent_tick: entry.last_sent_tick,
                force_full: entry.force_full,
                lease: self.leases.get(client).cloned(),
            })
            .collect()
    }

    /// Snapshot of one session's bookkeeping, online or leased.
    pub fn client(&self, client: SceneClientId) -> Option<SceneClientInfo> {
        self.sessions.get(&client).map(|entry| SceneClientInfo {
            client,
            session: entry.session,
            identity: entry.identity.clone(),
            name: entry.name.clone(),
            connected: entry.online.is_some(),
            last_input_seq: entry.last_input_seq,
            acked_tick: entry.acked_tick,
            last_sent_tick: entry.last_sent_tick,
            force_full: entry.force_full,
            lease: self.leases.get(&client).cloned(),
        })
    }

    /// Client ids of the sessions that currently have a live connection, in
    /// ascending order.
    pub fn online_clients(&self) -> Vec<SceneClientId> {
        self.sessions
            .iter()
            .filter(|(_, entry)| entry.online.is_some())
            .map(|(client, _)| *client)
            .collect()
    }

    /// The lease of `client`, if its session is currently waiting for a
    /// reconnect.
    pub fn lease(&self, client: SceneClientId) -> Option<&SceneLeaseRecord> {
        self.leases.get(&client)
    }

    /// All live leases in ascending client id order.
    pub fn leases(&self) -> Vec<SceneLeaseRecord> {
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

    /// Whether [`SceneServerService::shutdown`] already ran.
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}
