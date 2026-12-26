//! Client configuration, prediction config and report records.
//!
//! Split out of `scene_client.rs` in round 107; same code, own module.

use super::*;

/// Configuration of generic kinematic entity prediction on the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenePredictionConfig {
    /// Entity whose position is predicted and reconciled (non-zero).
    pub entity: EntityId,
    /// Fixed step used by the local predictor; must equal the server's
    /// simulation step (`1..=MAX_FIXED_DT_NS`, normally the server runtime's
    /// `fixed_dt_ns`) for exact agreement.
    pub fixed_dt_ns: u64,
    /// Component name holding the authoritative velocity vector (`Vec3i`),
    /// `"velocity_mm_s"` by default; must satisfy the component-name rule.
    pub velocity_component: String,
    /// Maximum number of unacknowledged inputs kept for replay
    /// (`1..=MAX_PENDING_INPUTS`); defaults to `DEFAULT_MAX_PENDING` (256).
    pub max_pending: usize,
}

impl ScenePredictionConfig {
    /// Builds a prediction configuration for `entity` with the default
    /// velocity component (`"velocity_mm_s"`) and pending capacity
    /// (`DEFAULT_MAX_PENDING`).
    ///
    /// Errors with [`SceneNetError::Config`] for an invalid entity id or
    /// fixed step.
    pub fn new(entity: EntityId, fixed_dt_ns: u64) -> Result<Self, SceneNetError> {
        let config = Self {
            entity,
            fixed_dt_ns,
            velocity_component: KINEMATIC_VELOCITY_KEY.to_owned(),
            max_pending: DEFAULT_MAX_PENDING,
        };
        config.validate()?;
        Ok(config)
    }

    /// Checks every field: non-zero entity id, fixed step in
    /// `1..=MAX_FIXED_DT_NS`, valid component name and `max_pending` in
    /// `1..=MAX_PENDING_INPUTS`.
    pub fn validate(&self) -> Result<(), SceneNetError> {
        if !self.entity.is_valid() {
            return Err(SceneNetError::Config(
                "prediction entity id must be non-zero".to_owned(),
            ));
        }
        RollbackConfig::new(self.fixed_dt_ns, self.max_pending).map_err(|error| {
            SceneNetError::Config(format!("invalid prediction config: {error}"))
        })?;
        if !is_valid_component_name(&self.velocity_component) {
            return Err(SceneNetError::Config(format!(
                "prediction velocity_component {:?} is not a valid component name",
                self.velocity_component
            )));
        }
        Ok(())
    }
}

/// Static configuration of [`SceneClientService`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneClientConfig {
    /// Server name verified against the server certificate (DNS name or IP
    /// literal, for example `"localhost"`). Defaults to `"localhost"`.
    pub server_name: String,
    /// Budget for the TCP connect, TLS handshake, authentication and the
    /// `Welcome` + first full snapshot join exchange. Defaults to
    /// [`DEFAULT_CONNECT_TIMEOUT`].
    pub connect_timeout: Duration,
    /// Optional automatic reconnect policy applied inside
    /// [`SceneClientService::poll`] when the transport is lost. `None`
    /// (default) leaves reconnection to an explicit
    /// [`SceneClientService::reconnect`] call.
    pub auto_reconnect: Option<AutoReconnectConfig>,
    /// Optional generic kinematic entity prediction configuration.
    pub prediction: Option<ScenePredictionConfig>,
    /// Optional generic component-command prediction configuration.
    ///
    /// Mutually exclusive with [`SceneClientConfig::prediction`] (kinematic
    /// prediction): both modes share the session input sequence space, so
    /// enabling both is rejected by [`SceneClientConfig::validate`].
    pub command_prediction: Option<SceneComponentPredictionConfig>,
    /// Optional reliable UDP data-plane configuration. When `None` (default)
    /// every message travels over the TLS carrier.
    pub udp: Option<SceneUdpClientConfig>,
}

impl Default for SceneClientConfig {
    fn default() -> Self {
        Self {
            server_name: "localhost".to_owned(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            auto_reconnect: None,
            prediction: None,
            command_prediction: None,
            udp: None,
        }
    }
}

impl SceneClientConfig {
    /// Checks the configuration: non-empty `server_name`, non-zero (and
    /// representable) `connect_timeout`, a valid automatic reconnect policy
    /// when present, a valid kinematic prediction configuration when present, a
    /// valid component-command prediction configuration when present, a valid
    /// UDP data-plane configuration when present, and that kinematic prediction
    /// and command prediction are not both enabled.
    pub fn validate(&self) -> Result<(), SceneNetError> {
        if self.server_name.is_empty() {
            return Err(SceneNetError::Config(
                "server_name must not be empty".to_owned(),
            ));
        }
        if self.connect_timeout.is_zero() {
            return Err(SceneNetError::Config(
                "connect_timeout must be non-zero".to_owned(),
            ));
        }
        if Instant::now().checked_add(self.connect_timeout).is_none() {
            return Err(SceneNetError::Config(
                "connect_timeout is too large".to_owned(),
            ));
        }
        if let Some(auto) = &self.auto_reconnect {
            auto.validate()
                .map_err(|error| SceneNetError::Config(format!("auto_reconnect: {error}")))?;
        }
        if let Some(prediction) = &self.prediction {
            prediction.validate()?;
        }
        if let Some(command) = &self.command_prediction {
            command.validate()?;
        }
        if self.prediction.is_some() && self.command_prediction.is_some() {
            return Err(SceneNetError::Config(
                "kinematic prediction and component command prediction are mutually exclusive"
                    .to_owned(),
            ));
        }
        if let Some(udp) = &self.udp {
            udp.validate()?;
        }
        Ok(())
    }
}

/// Activity report returned by one [`SceneClientService::poll`] call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneClientReport {
    /// Server messages (scene frames) read during this call.
    pub frames: u64,
    /// Snapshots applied to `replicated` (full or delta).
    pub snapshots: u64,
    /// Applied snapshots decoded from full payloads.
    pub snapshots_full: u64,
    /// Applied snapshots decoded from delta payloads.
    pub snapshots_delta: u64,
    /// Deltas whose base tick did not match `replicated.tick`; they were not
    /// applied and triggered `RequestFull`.
    pub base_mismatches: u64,
    /// `RequestFull` frames sent for missing delta baselines.
    pub full_requests_sent: u64,
    /// `Ack` frames sent for applied snapshots.
    pub acks_sent: u64,
    /// `CommandAck` messages received.
    pub command_acks: u64,
    /// `Reject` messages received.
    pub rejects: u64,
    /// Whether the transport was lost during this call.
    pub disconnected: bool,
    /// Automatic reconnect attempts made during this call.
    pub reconnect_attempts: u32,
    /// Whether an automatic reconnect succeeded during this call.
    pub reconnected: bool,
    /// Reconciliation report of the last snapshot applied in this call (when
    /// prediction is configured and the predictor was reconciled).
    pub reconcile: Option<RollbackReport>,
    /// Number of times the predictor was discarded or reset from the
    /// authoritative state during this call (entity removed from a snapshot,
    /// ack beyond the predictor's issued sequences, ...).
    pub prediction_resets: u64,
}

/// Result of a successful [`SceneClientService::reconnect`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneReconnectReport {
    /// `Welcome` issued by the server for the resumed or new session.
    pub welcome: SceneWelcome,
    /// `true` when the server resumed the previous session (same client id
    /// and session token): replica, predictor, pending inputs, input sequence
    /// and visual correction carried over.
    pub resumed: bool,
    /// Tick of the replicated snapshot after the reconnect's first full
    /// snapshot was applied.
    pub snapshot_tick: Option<u64>,
    /// Reconciliation report produced by applying the first full snapshot for
    /// a resumed session with prediction configured, if any.
    pub reconcile: Option<RollbackReport>,
    /// Whether the predictor was reset (new session, or the prediction entity
    /// disappeared from the reconnect snapshot).
    pub prediction_reset: bool,
}

/// Result of handling one server message inside `poll`.
pub(super) enum Handled {
    /// Message processed; keep polling within the budget.
    Ok,
    /// Sending an acknowledgement or full request failed; the transport is
    /// gone.
    TransportLost(String),
}
