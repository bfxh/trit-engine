//! `ClientService`: connect and read-only accessors.
//!
//! Split out of `client.rs` in round 107; same code, own module.

use super::*;

impl ClientService {
    /// Connect to `server_addr`, authenticate with `credentials` through
    /// `connector`, join as `join_name` and wait for `Welcome` + the first
    /// full snapshot.
    ///
    /// The connector must trust the server certificate for
    /// `config.server_name` and its `SecureConfig::limits` must be large
    /// enough for server snapshots (at least `ServerConfig::outbound_limits()`
    /// of the server); its `SecureConfig::io_timeout` bounds the granularity
    /// of later [`ClientService::poll`] calls.
    ///
    /// Errors: [`NetServiceError::Config`] for an invalid configuration or
    /// join name, [`NetServiceError::Auth`] when the server rejects the
    /// credentials, [`NetServiceError::Rejected`] when the server refuses the
    /// `Join` (for example `ServerFull`), [`NetServiceError::Timeout`] when
    /// the budget elapses, and wrapped secure/replica/predict errors
    /// otherwise. On error the transport is closed and no service is
    /// returned.
    pub fn connect(
        connector: SecureConnector,
        server_addr: SocketAddr,
        join_name: &str,
        credentials: ClientAuth,
        config: ClientServiceConfig,
    ) -> Result<Self, NetServiceError> {
        config.validate()?;
        validate_join_name(join_name)?;
        let prediction = resolve_prediction(&config)?;
        let mut service = Self {
            connector,
            credentials,
            server_addr,
            join_name: join_name.to_owned(),
            config,
            prediction,
            state: ClientState::Connecting,
            connection: None,
            replica: Replica::new(),
            predictor: None,
            welcome: None,
            last_reconcile: None,
            last_command_ack: None,
            last_reject: None,
            disconnect_info: None,
            reconnect_count: 0,
        };
        service.join_fresh()?;
        Ok(service)
    }

    /// Current lifecycle state.
    pub fn state(&self) -> ClientState {
        self.state
    }

    /// Server-assigned client id of the bound session, if a welcome was
    /// applied.
    pub fn client_id(&self) -> Option<ClientId> {
        self.replica.client()
    }

    /// Session token of the bound session, if a welcome was applied.
    pub fn session(&self) -> Option<SessionToken> {
        self.replica.session()
    }

    /// Tick of the latest applied snapshot, if any.
    pub fn tick(&self) -> Option<u64> {
        self.replica.tick()
    }

    /// The `Welcome` of the currently bound session, if any.
    pub fn welcome(&self) -> Option<&Welcome> {
        self.welcome.as_ref()
    }

    /// Predicted local-player centre in millimetres, or `None` before the
    /// predictor has authoritative state.
    pub fn predicted_center_mm(&self) -> Option<[i64; 3]> {
        self.predictor
            .as_ref()
            .and_then(Predictor::predicted_center_mm)
    }

    /// Visual (smoothed) local-player centre in millimetres: predicted centre
    /// plus the current correction, or `None` before the first snapshot.
    pub fn visual_center_mm(&self) -> Option<[i64; 3]> {
        self.predictor
            .as_ref()
            .and_then(Predictor::visual_center_mm)
    }

    /// Current visual correction offset in millimetres (`[0, 0, 0]` before the
    /// first snapshot).
    pub fn correction_mm(&self) -> [i64; 3] {
        self.predictor
            .as_ref()
            .map_or([0; 3], Predictor::correction_mm)
    }

    /// Read-only view of the bound [`Replica`].
    pub fn replica(&self) -> &Replica {
        &self.replica
    }

    /// Read-only view of the bound [`Predictor`], if a welcome was applied.
    pub fn predictor(&self) -> Option<&Predictor> {
        self.predictor.as_ref()
    }

    /// Reconciliation report of the most recently applied snapshot, if any.
    pub fn last_reconcile(&self) -> Option<&ReconcileReport> {
        self.last_reconcile.as_ref()
    }

    /// Most recent `CommandAck` received from the server, if any.
    pub fn last_command_ack(&self) -> Option<&CommandAck> {
        self.last_command_ack.as_ref()
    }

    /// Most recent `Reject` received from the server, if any.
    pub fn last_reject(&self) -> Option<&Reject> {
        self.last_reject.as_ref()
    }

    /// Why the transport was last lost (or why the client was closed), if any.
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

    /// The resolved prediction configuration in force.
    pub fn prediction_config(&self) -> PredictionConfig {
        self.prediction
    }

    /// Number of successful reconnects (explicit or automatic).
    pub fn reconnect_count(&self) -> u64 {
        self.reconnect_count
    }
}
