//! `SceneClientService`: connect and read-only accessors.
//!
//! Split out of `scene_client.rs` in round 107; same code, own module.

use super::*;

impl SceneClientService {
    /// Connects to `server_addr`, authenticates with `credentials` through
    /// `connector`, joins as `join_name` and waits for `Welcome` plus the
    /// first full snapshot.
    ///
    /// The connector must trust the server certificate for
    /// `config.server_name` and its `SecureConfig::limits` must satisfy
    /// [`validate_scene_secure_limits`] (the `trit_link::Limits` defaults
    /// do); its `SecureConfig::io_timeout` bounds the granularity of later
    /// [`SceneClientService::poll`] calls.
    ///
    /// Errors: [`SceneNetError::Config`] for an invalid configuration, join
    /// name or secure limits, [`SceneNetError::Auth`] when the server rejects
    /// the credentials, [`SceneNetError::Rejected`] when the server refuses
    /// the `Join` (for example `ServerFull`), [`SceneNetError::Timeout`] when
    /// the budget elapses, and wrapped secure/wire/netcode errors otherwise.
    /// On error the transport is closed and no service is returned.
    pub fn connect(
        connector: SecureConnector,
        server_addr: SocketAddr,
        join_name: &str,
        credentials: ClientAuth,
        config: SceneClientConfig,
    ) -> Result<Self, SceneNetError> {
        config.validate()?;
        if join_name.len() > MAX_SCENE_NAME_BYTES {
            return Err(SceneNetError::Config(format!(
                "join_name is {} bytes, limit is {MAX_SCENE_NAME_BYTES}",
                join_name.len()
            )));
        }
        validate_scene_secure_limits(&connector.config().limits)?;
        let udp = match &config.udp {
            Some(udp_config) => Some(ClientUdp::new(udp_config.clone())?),
            None => None,
        };
        let mut service = Self {
            connector,
            credentials,
            server_addr,
            join_name: join_name.to_owned(),
            config,
            state: ClientState::Connecting,
            connection: None,
            reader: SceneCarrierReader::new(),
            core: ClientCore::new(),
            udp,
            disconnect_info: None,
            reconnect_count: 0,
        };
        let mut connection = service.open_connection()?;
        service.send_join(&mut connection)?;
        let deadline = join_deadline(service.config.connect_timeout)?;
        let mut core = ClientCore::new();
        let mut reader = SceneCarrierReader::new();
        let mut welcome: Option<SceneWelcome> = None;
        let mut snapshot_applied = false;
        let mut report = SceneClientReport::default();
        loop {
            if welcome.is_some() && snapshot_applied {
                break;
            }
            if Instant::now() >= deadline {
                return Err(SceneNetError::Timeout);
            }
            match read_server_message(&mut reader, &mut connection) {
                Ok(Some(ServerMessage::Welcome(issued))) => {
                    if welcome.is_some() {
                        return Err(SceneNetError::Protocol(
                            "duplicate welcome during join".to_owned(),
                        ));
                    }
                    core.welcome = Some(issued.clone());
                    welcome = Some(issued);
                }
                Ok(Some(ServerMessage::Snapshot(snapshot))) => {
                    if welcome.is_none() {
                        return Err(SceneNetError::Protocol(
                            "snapshot before welcome during join".to_owned(),
                        ));
                    }
                    match core.apply_snapshot(
                        &mut connection,
                        &mut service.udp,
                        snapshot,
                        service.config.prediction.as_ref(),
                        service.config.command_prediction.as_ref(),
                        true,
                        &mut report,
                    )? {
                        Handled::Ok => {}
                        Handled::TransportLost(reason) => {
                            return Err(SceneNetError::Protocol(format!(
                                "join exchange lost the transport: {reason}"
                            )));
                        }
                    }
                    snapshot_applied = true;
                }
                Ok(Some(ServerMessage::Reject(rejection))) => {
                    return Err(SceneNetError::Rejected(rejection));
                }
                Ok(Some(ServerMessage::CommandAck(_))) => {
                    return Err(SceneNetError::Protocol(
                        "unexpected command ack during join".to_owned(),
                    ));
                }
                Ok(Some(ServerMessage::UdpAccept { .. })) => {
                    return Err(SceneNetError::Protocol(
                        "unexpected udp accept during join".to_owned(),
                    ));
                }
                Ok(Some(ServerMessage::UdpDisable)) => {
                    return Err(SceneNetError::Protocol(
                        "unexpected udp disable during join".to_owned(),
                    ));
                }
                Ok(None) => {
                    return Err(SceneNetError::Protocol(
                        "server closed the connection during join".to_owned(),
                    ));
                }
                Err(SceneNetError::Timeout) => {
                    if Instant::now() >= deadline {
                        return Err(SceneNetError::Timeout);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        service.connection = Some(connection);
        service.reader = reader;
        service.core = core;
        service.state = ClientState::Joined;
        service.disconnect_info = None;
        service.start_udp_offer()?;
        Ok(service)
    }

    /// Current lifecycle state.
    pub fn state(&self) -> ClientState {
        self.state
    }

    /// Server-assigned client id of the bound session, if a welcome was
    /// applied.
    pub fn client_id(&self) -> Option<SceneClientId> {
        self.core.welcome.as_ref().map(|welcome| welcome.client_id)
    }

    /// Session token of the bound session, if a welcome was applied.
    pub fn session(&self) -> Option<SceneSessionToken> {
        self.core.welcome.as_ref().map(|welcome| welcome.session)
    }

    /// Tick of the replicated snapshot (`0` before the first snapshot).
    pub fn tick(&self) -> u64 {
        self.core.replicated.tick
    }

    /// The `Welcome` of the currently bound session, if any.
    pub fn welcome(&self) -> Option<&SceneWelcome> {
        self.core.welcome.as_ref()
    }

    /// The latest replicated snapshot (initially an empty snapshot at tick
    /// `0`).
    pub fn replicated(&self) -> &ReplicationSnapshot {
        &self.core.replicated
    }

    /// Components of one entity in the latest replicated snapshot.
    pub fn entity_components(&self, entity: EntityId) -> Option<&BTreeMap<String, ComponentValue>> {
        self.core.replicated.get(entity)
    }

    /// One component of one entity in the latest replicated snapshot.
    pub fn entity_component(&self, entity: EntityId, name: &str) -> Option<&ComponentValue> {
        self.core
            .replicated
            .get(entity)
            .and_then(|components| components.get(name))
    }

    /// Highest input sequence announced as applied by the server in an
    /// applied snapshot (`0` before any).
    pub fn acked_input_seq(&self) -> u64 {
        self.core.acked_input_seq
    }

    /// Tick of the last `Ack` sent to the server, if any.
    pub fn last_ack_sent_tick(&self) -> Option<u64> {
        self.core.last_ack_sent_tick
    }

    /// Whether a `RequestFull` was sent for a missing delta baseline and no
    /// snapshot has been applied since.
    pub fn awaiting_full(&self) -> bool {
        self.core.awaiting_full
    }

    /// Predicted local entity centre in millimetres, or `None` when
    /// prediction is not configured or no snapshot with the prediction
    /// entity has initialized the predictor yet.
    pub fn predicted_center_mm(&self) -> Option<[i64; 3]> {
        self.core
            .predictor
            .as_ref()
            .map(|predictor| predictor.state().position_mm)
    }

    /// Visual (smoothed) local entity centre in millimetres:
    /// `predicted_center_mm() + correction_mm()`. `None` when there is no
    /// predicted state or the sum is not representable.
    pub fn visual_center_mm(&self) -> Option<[i64; 3]> {
        let predicted = self.predicted_center_mm()?;
        try_add3(predicted, self.core.correction_mm)
    }

    /// Current visual correction offset in millimetres (`[0, 0, 0]` before
    /// any correction).
    pub fn correction_mm(&self) -> [i64; 3] {
        self.core.correction_mm
    }

    /// The predictor's reconciliation report of the most recently applied
    /// snapshot, if any.
    pub fn last_reconcile(&self) -> Option<&RollbackReport> {
        self.core.last_reconcile.as_ref()
    }

    /// Number of unacknowledged predicted inputs held by the predictor
    /// (`0` when no predictor is active).
    pub fn pending_len(&self) -> usize {
        self.core
            .predictor
            .as_ref()
            .map_or(0, |predictor| predictor.pending_len())
    }

    /// Read-only view of the active rollback predictor, if any.
    pub fn predictor(&self) -> Option<&RollbackPredictor<EntityKinematicState>> {
        self.core.predictor.as_ref()
    }

    /// Most recent `CommandAck` received from the server, if any.
    pub fn last_command_ack(&self) -> Option<&SceneCommandAck> {
        self.core.last_command_ack.as_ref()
    }

    /// Most recent `Reject` received from the server, if any.
    pub fn last_reject(&self) -> Option<&SceneRejection> {
        self.core.last_reject.as_ref()
    }

    /// Why the transport was last lost (or why the client was closed), if
    /// any.
    pub fn disconnect_info(&self) -> Option<&DisconnectInfo> {
        self.disconnect_info.as_ref()
    }

    /// The display name this client joins with.
    pub fn join_name(&self) -> &str {
        &self.join_name
    }

    /// The server address this client connects (and reconnects) to.
    pub fn server_addr(&self) -> SocketAddr {
        self.server_addr
    }

    /// The prediction configuration in force, if any.
    pub fn prediction_config(&self) -> Option<&ScenePredictionConfig> {
        self.config.prediction.as_ref()
    }

    /// The component-command prediction configuration in force, if any.
    pub fn command_prediction_config(&self) -> Option<&SceneComponentPredictionConfig> {
        self.config.command_prediction.as_ref()
    }

    /// Read-only view of the component-command rollback predictor, if any.
    pub fn command_predictor(&self) -> Option<&RollbackPredictor<SceneComponentState>> {
        self.core.command_predictor.as_ref()
    }

    /// Reconciliation report of the most recently applied snapshot for the
    /// component-command predictor, if any.
    pub fn last_command_reconcile(&self) -> Option<&RollbackReport> {
        self.core.last_command_reconcile.as_ref()
    }

    /// Cumulative UDP data-plane statistics of this client.
    pub fn udp_stats(&self) -> SceneUdpStats {
        self.udp
            .as_ref()
            .map_or_else(SceneUdpStats::default, ClientUdp::stats)
    }

    /// Whether the reliable UDP data plane is active (handshake completed).
    pub fn udp_active(&self) -> bool {
        self.udp.as_ref().is_some_and(ClientUdp::is_active)
    }

    /// Whether a UDP offer is currently outstanding.
    pub fn udp_offered(&self) -> bool {
        self.udp.as_ref().is_some_and(ClientUdp::is_offered)
    }
}
