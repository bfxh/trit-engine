//! Runnable scene client service: a blocking TCP/TLS client loop over
//! `trit-secure`, the scene protocol and `trit-netcode` snapshots with
//! optional generic entity prediction and rollback.
//!
//! # Blocking model and state machine
//!
//! `SceneClientService` owns one blocking [`SecureConnection`] on the caller's
//! thread and starts no background thread. Every read is bounded by the
//! connector's `SecureConfig::io_timeout`:
//!
//! * [`SceneClientService::connect`] performs the TCP connect, verified TLS
//!   handshake, PSK or password authentication, sends `Join { name }` and
//!   waits (bounded by [`SceneClientConfig::connect_timeout`]) for `Welcome`
//!   followed by the first **full** snapshot. The client sends `Ack` for that
//!   snapshot immediately; when `connect` returns the state is
//!   [`ClientState::Joined`], `replicated` holds the snapshot and, if
//!   prediction is configured and the snapshot contains the prediction
//!   entity, the rollback predictor is initialized.
//! * [`SceneClientService::poll`] reads and processes server messages until
//!   the `timeout` budget is spent or [`MAX_FRAMES_PER_POLL`] (64) frames were
//!   handled. `timeout == Duration::ZERO` is a non-blocking no-op returning an
//!   empty report. A transport loss returns `Ok(report)` with
//!   `report.disconnected == true`, moves to [`ClientState::Disconnected`] and
//!   optionally runs [`SceneClientConfig::auto_reconnect`]. Protocol
//!   violations (malformed wire or envelope frame, snapshot decode or delta
//!   apply failure, snapshot tick mismatch, unexpected welcome) close the
//!   transport and return `Err`.
//! * [`SceneClientService::reconnect`] opens a new TCP/TLS connection with the
//!   saved connector, credentials, join name, server address and
//!   configuration, sends `Join` and waits for `Welcome` plus the first full
//!   snapshot again.
//! * [`SceneClientService::drop_transport`] drops the transport without
//!   sending `Leave` (the server keeps the session under its lease policy);
//!   [`SceneClientService::disconnect`] sends `Leave` when joined and moves to
//!   the terminal [`ClientState::Closed`].
//!
//! # Snapshots, acks and `RequestFull`
//!
//! Each `Snapshot { tick, acked_input_seq, encoded }` is decoded strictly via
//! `trit_netcode::decode_encoded`:
//!
//! * A **full** snapshot replaces `replicated` after checking that its
//!   internal tick matches `tick`.
//! * A **delta** requires `replicated.tick == delta.base_tick` and is applied
//!   with `SnapshotDelta::apply`; its resulting tick must match `tick`.
//! * When a delta's base tick does not match the client's replicated tick
//!   (missing baseline), the client does **not** apply it and does not send
//!   `Ack`; it sends `RequestFull` and counts `base_mismatches` and
//!   `full_requests_sent` in the report. While a full request is outstanding
//!   (`awaiting_full()`), further base-mismatching deltas are still counted in
//!   `base_mismatches` but do not send another `RequestFull`, so a burst of
//!   stale queued deltas cannot flood the server with full snapshots. The
//!   server answers a full request with a full snapshot immediately and keeps
//!   sending full snapshots until the next valid ack.
//! * After a snapshot is applied the client updates `acked_input_seq` to the
//!   highest value announced by the server, queues `Ack { tick }` and records
//!   `last_ack_sent_tick`.
//! * `CommandAck` updates `last_command_ack`; a rejected command
//!   (`accepted == false`) leaves the predictor's pending queue untouched (the
//!   server did not advance `last_input_seq`; a later accepted input with a
//!   higher sequence moves `acked_input_seq` past it). `Reject` updates
//!   `last_reject`.
//!
//! # Generic entity prediction and rollback
//!
//! With [`SceneClientConfig::prediction`] = [`ScenePredictionConfig`] the
//! client keeps a `RollbackPredictor<EntityKinematicState>` for one entity:
//!
//! * The predictor is **initialized from the first snapshot that contains the
//!   prediction entity**: position from the entity's `transform` translation
//!   (identity when the component is absent), velocity from the configured
//!   `velocity_component` when it is a `Vec3i` (otherwise `[0; 3]`), starting
//!   tick = snapshot tick and input sequences at `1`. Before that,
//!   [`SceneClientService::predict_velocity`] returns
//!   [`SceneNetError::PredictionNotReady`].
//! * [`SceneClientService::predict_velocity`] validates the velocity against
//!   the same bounds as [`crate::scene_kinematic`], advances the predictor by
//!   one fixed step (`EntityKinematicState::advance` with
//!   [`trit_netcode::EntityMoveInput`]), sends
//!   `Input { seq, payload: Map { "velocity_mm_s": Vec3i(velocity) } }` and
//!   returns the sequence. `predicted_center_mm()` reflects the new predicted
//!   position immediately. On a transport write failure the input stays in
//!   the predictor's pending queue (it is reconciled by the next snapshot
//!   after reconnect; it is not retransmitted) and the state becomes
//!   `Disconnected`.
//! * On every applied snapshot containing the entity the client calls
//!   `RollbackPredictor::on_authoritative(acked_input_seq, snapshot.tick,
//!   baseline)` where `baseline` is the authoritative `EntityKinematicState`
//!   built from the snapshot (translation and velocity component, falling
//!   back to the current predicted velocity when the component is absent).
//!   Pending inputs with `seq <= acked_input_seq` are dropped and the rest
//!   are replayed from the baseline; the returned [`RollbackReport`] is stored
//!   in `last_reconcile()` and in [`SceneClientReport::reconcile`]. If the
//!   server acknowledged inputs the predictor never issued (for example a
//!   client mixing `send_input` and `predict_velocity`, or a resumed session
//!   with an advanced server sequence), the predictor is reset from the
//!   authoritative baseline and the report is `mispredicted = true` with
//!   `replayed_inputs = 0` (`report.prediction_resets`).
//! * When an applied snapshot no longer contains the prediction entity the
//!   predictor is discarded (pending inputs dropped, correction cleared,
//!   `report.prediction_resets`); `predict_velocity` returns
//!   `PredictionNotReady` until a later snapshot contains the entity again,
//!   at which point a fresh predictor is initialized with sequences starting
//!   at `1` (note: on a session whose server-side sequence already advanced,
//!   those restarted sequences would be refused as stale — start a new
//!   session in that case).
//! * Visual smoothing: `correction_mm()` is `old_visual - new_predicted`
//!   where `old_visual = old_predicted + old_correction`; `visual_center_mm()`
//!   is `predicted + correction`, so a reconciliation does not jump the visual
//!   position. [`SceneClientService::decay_correction`] halves each component
//!   toward zero (integer truncation) and [`SceneClientService::clear_correction`]
//!   snaps the visual position onto the predicted one.
//!
//! # Reconnect semantics
//!
//! A resumed session (`Welcome { resumed: true }` with the same `client_id`
//! and `session` as the bound session) keeps `replicated`, the predictor,
//! pending inputs, `next_input_seq`, correction, `acked_input_seq` and
//! `last_ack_sent_tick`. The server's first snapshot after the reconnect is
//! always full; it replaces `replicated` and reconciles the preserved
//! predictor (the snapshot's `acked_input_seq` tells the client which pending
//! inputs the server already applied). A new session (`resumed == false`, for
//! example after lease expiry) resets the replicated snapshot, predictor,
//! pending inputs, correction, input sequence and command/reject records, and
//! the first full snapshot re-initializes the predictor from scratch
//! (`SceneReconnectReport::prediction_reset`).
//!
//! # Note on transport framing
//!
//! Scene frames are carried over `trit-secure` inside neutral envelope
//! messages, exactly as described in [`crate::scene_protocol`]; the connector
//! limits must satisfy `validate_scene_secure_limits` (defaults do).

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use trit_netcode::{
    decode_encoded, DecodedSnapshot, EntityKinematicState, EntityMoveInput, ReplicationSnapshot,
    RollbackConfig, RollbackError, RollbackPredictor, RollbackReport, DEFAULT_FIXED_DT_NS,
    DEFAULT_MAX_PENDING,
};
use trit_scene::{
    is_valid_component_name, ComponentValue, EntityId, Transform, COMPONENT_TRANSFORM,
};
use trit_secure::{ClientCredentials, SecureConnection, SecureConnector, SecureError};

use crate::client::{
    AutoReconnectConfig, ClientAuth, ClientState, DisconnectInfo, DEFAULT_CONNECT_TIMEOUT,
    MAX_FRAMES_PER_POLL,
};
use crate::error::is_timeout_io;
use crate::scene_command::{
    encode_component_command, SceneComponentCommand, SceneComponentPredictionConfig,
    SceneComponentState,
};
use crate::scene_error::SceneNetError;
use crate::scene_kinematic::{build_kinematic_payload, KINEMATIC_VELOCITY_KEY};
use crate::scene_protocol::{
    read_server_message, send_client_message, send_scene_bytes, validate_scene_secure_limits,
    SceneCarrierReader,
};
use crate::scene_udp::{ClientUdp, SceneUdpClientConfig, SceneUdpStats};
use crate::scene_wire::{
    decode_server_message, encode_client_message, ClientMessage, SceneClientId, SceneCommandAck,
    SceneRejection, SceneSessionToken, SceneSnapshot, SceneWelcome, ServerMessage,
    MAX_SCENE_NAME_BYTES,
};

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
enum Handled {
    /// Message processed; keep polling within the budget.
    Ok,
    /// Sending an acknowledgement or full request failed; the transport is
    /// gone.
    TransportLost(String),
}

/// Client-side state preserved across reconnects.
#[derive(Clone)]
struct ClientCore {
    replicated: ReplicationSnapshot,
    welcome: Option<SceneWelcome>,
    predictor: Option<RollbackPredictor<EntityKinematicState>>,
    command_predictor: Option<RollbackPredictor<SceneComponentState>>,
    correction_mm: [i64; 3],
    next_input_seq: u64,
    acked_input_seq: u64,
    last_ack_sent_tick: Option<u64>,
    last_reconcile: Option<RollbackReport>,
    last_command_reconcile: Option<RollbackReport>,
    last_command_ack: Option<SceneCommandAck>,
    last_reject: Option<SceneRejection>,
    awaiting_full: bool,
}

impl ClientCore {
    fn new() -> Self {
        Self {
            replicated: ReplicationSnapshot::new(0),
            welcome: None,
            predictor: None,
            command_predictor: None,
            correction_mm: [0; 3],
            next_input_seq: 1,
            acked_input_seq: 0,
            last_ack_sent_tick: None,
            last_reconcile: None,
            last_command_reconcile: None,
            last_command_ack: None,
            last_reject: None,
            awaiting_full: false,
        }
    }

    fn session(&self) -> Option<SceneSessionToken> {
        self.welcome.as_ref().map(|welcome| welcome.session)
    }

    /// Highest sequence the predictor has issued, if a predictor exists.
    fn predictor_sent_seq(&self) -> Option<u64> {
        let predictor = self.predictor.as_ref()?;
        Some(
            predictor
                .pending_seqs()
                .last()
                .copied()
                .unwrap_or_else(|| predictor.last_acked_seq()),
        )
    }

    /// Applies one snapshot message, sends `Ack` (or `RequestFull` on a delta
    /// base mismatch) and reconciles the optional predictor.
    #[allow(clippy::too_many_arguments)]
    fn apply_snapshot(
        &mut self,
        connection: &mut SecureConnection,
        udp: &mut Option<ClientUdp>,
        message: SceneSnapshot,
        prediction: Option<&ScenePredictionConfig>,
        command_prediction: Option<&SceneComponentPredictionConfig>,
        require_full: bool,
        report: &mut SceneClientReport,
    ) -> Result<Handled, SceneNetError> {
        let session = self.session().ok_or_else(|| {
            SceneNetError::Protocol("snapshot received before a welcome was bound".to_owned())
        })?;
        let decoded = decode_encoded(&message.encoded).map_err(SceneNetError::Netcode)?;
        match decoded {
            DecodedSnapshot::Full(snapshot) => {
                if snapshot.tick != message.tick {
                    return Err(SceneNetError::Protocol(format!(
                        "snapshot tick {} does not match encoded full tick {}",
                        message.tick, snapshot.tick
                    )));
                }
                self.replicated = snapshot;
                self.awaiting_full = false;
                report.snapshots += 1;
                report.snapshots_full += 1;
            }
            DecodedSnapshot::Delta(delta) => {
                if require_full {
                    return Err(SceneNetError::Protocol(
                        "the first snapshot of a join or reconnect must be full".to_owned(),
                    ));
                }
                if self.replicated.tick != delta.base_tick {
                    report.base_mismatches += 1;
                    if self.awaiting_full {
                        return Ok(Handled::Ok);
                    }
                    match send_client_message(connection, &ClientMessage::RequestFull, session) {
                        Ok(()) => {
                            self.awaiting_full = true;
                            report.full_requests_sent += 1;
                            return Ok(Handled::Ok);
                        }
                        Err(error) => {
                            return Ok(Handled::TransportLost(format!(
                                "sending request full failed: {error}"
                            )));
                        }
                    }
                }
                if delta.tick != message.tick {
                    return Err(SceneNetError::Protocol(format!(
                        "snapshot tick {} does not match encoded delta tick {}",
                        message.tick, delta.tick
                    )));
                }
                let applied = delta
                    .apply(&self.replicated)
                    .map_err(SceneNetError::Netcode)?;
                if applied.tick != message.tick {
                    return Err(SceneNetError::Protocol(format!(
                        "applied delta tick {} does not match snapshot tick {}",
                        applied.tick, message.tick
                    )));
                }
                self.replicated = applied;
                self.awaiting_full = false;
                report.snapshots += 1;
                report.snapshots_delta += 1;
            }
        }
        if message.acked_input_seq > self.acked_input_seq {
            self.acked_input_seq = message.acked_input_seq;
        }
        match send_client_data(
            connection,
            udp,
            session,
            &ClientMessage::Ack { tick: message.tick },
        ) {
            Ok(()) => {
                report.acks_sent += 1;
                self.last_ack_sent_tick = Some(message.tick);
            }
            Err(error) => {
                return Ok(Handled::TransportLost(format!(
                    "sending ack failed: {error}"
                )));
            }
        }
        if let Some(prediction) = prediction {
            self.reconcile_prediction(prediction, message.acked_input_seq, message.tick, report)?;
        }
        if let Some(command_prediction) = command_prediction {
            self.reconcile_command_prediction(
                command_prediction,
                message.acked_input_seq,
                message.tick,
                report,
            )?;
        }
        Ok(Handled::Ok)
    }

    /// Reconciles (or initializes / discards) the predictor from the just
    /// applied snapshot.
    fn reconcile_prediction(
        &mut self,
        prediction: &ScenePredictionConfig,
        acked_input_seq: u64,
        snapshot_tick: u64,
        report: &mut SceneClientReport,
    ) -> Result<(), SceneNetError> {
        let Some(components) = self.replicated.get(prediction.entity) else {
            if self.predictor.is_some() {
                self.predictor = None;
                self.correction_mm = [0; 3];
                report.prediction_resets += 1;
            }
            return Ok(());
        };
        let position_mm = match components.get(COMPONENT_TRANSFORM) {
            Some(value) => Transform::from_component_value(value)?.translation_mm,
            None => [0; 3],
        };
        let velocity_mm_s = components
            .get(&prediction.velocity_component)
            .and_then(ComponentValue::as_vec3i)
            .unwrap_or_else(|| {
                self.predictor
                    .as_ref()
                    .map_or([0; 3], |predictor| predictor.state().velocity_mm_s)
            });
        let baseline = EntityKinematicState::new(position_mm, velocity_mm_s);
        let config = RollbackConfig::new(prediction.fixed_dt_ns, prediction.max_pending)
            .map_err(SceneNetError::Rollback)?;
        let Some(predictor) = self.predictor.as_mut() else {
            let predictor = RollbackPredictor::new(baseline, snapshot_tick, config)
                .map_err(SceneNetError::Rollback)?;
            self.predictor = Some(predictor);
            self.correction_mm = [0; 3];
            return Ok(());
        };
        let old_state = predictor.state().clone();
        let old_visual = add3_saturating(old_state.position_mm, self.correction_mm);
        let outcome = predictor.on_authoritative(acked_input_seq, snapshot_tick, baseline.clone());
        match outcome {
            Ok(rollback) => {
                let new_predicted = predictor.state().position_mm;
                self.correction_mm = sub3_saturating(old_visual, new_predicted);
                self.last_reconcile = Some(rollback);
                report.reconcile = Some(rollback);
            }
            Err(RollbackError::AckBeyondSent { .. }) => {
                let previous_tick = predictor.predicted_tick();
                predictor.reset(baseline.clone(), snapshot_tick);
                let mispredicted = old_state != baseline;
                self.correction_mm = sub3_saturating(old_visual, baseline.position_mm);
                let rollback = RollbackReport {
                    acked_seq: acked_input_seq,
                    replayed_inputs: 0,
                    mispredicted,
                    previous_tick,
                    corrected_tick: snapshot_tick,
                };
                self.last_reconcile = Some(rollback);
                report.reconcile = Some(rollback);
                report.prediction_resets += 1;
            }
            Err(other) => return Err(SceneNetError::Rollback(other)),
        }
        Ok(())
    }

    /// Reconciles (or initializes) the component-command predictor from the
    /// just applied snapshot.
    fn reconcile_command_prediction(
        &mut self,
        prediction: &SceneComponentPredictionConfig,
        acked_input_seq: u64,
        snapshot_tick: u64,
        report: &mut SceneClientReport,
    ) -> Result<(), SceneNetError> {
        let baseline = SceneComponentState::from_snapshot(&self.replicated);
        let config = RollbackConfig::new(DEFAULT_FIXED_DT_NS, prediction.max_pending)
            .map_err(SceneNetError::Rollback)?;
        let Some(predictor) = self.command_predictor.as_mut() else {
            let predictor = RollbackPredictor::new(baseline, snapshot_tick, config)
                .map_err(SceneNetError::Rollback)?;
            self.command_predictor = Some(predictor);
            return Ok(());
        };
        let old_state = predictor.state().clone();
        let outcome = predictor.on_authoritative(acked_input_seq, snapshot_tick, baseline.clone());
        match outcome {
            Ok(rollback) => {
                self.last_command_reconcile = Some(rollback);
                report.reconcile = Some(rollback);
            }
            Err(RollbackError::AckBeyondSent { .. }) => {
                let previous_tick = predictor.predicted_tick();
                predictor.reset(baseline.clone(), snapshot_tick);
                let mispredicted = old_state != baseline;
                let rollback = RollbackReport {
                    acked_seq: acked_input_seq,
                    replayed_inputs: 0,
                    mispredicted,
                    previous_tick,
                    corrected_tick: snapshot_tick,
                };
                self.last_command_reconcile = Some(rollback);
                report.reconcile = Some(rollback);
                report.prediction_resets += 1;
            }
            Err(other) => return Err(SceneNetError::Rollback(other)),
        }
        Ok(())
    }
}

fn add3_saturating(a: [i64; 3], b: [i64; 3]) -> [i64; 3] {
    [
        a[0].saturating_add(b[0]),
        a[1].saturating_add(b[1]),
        a[2].saturating_add(b[2]),
    ]
}

fn sub3_saturating(a: [i64; 3], b: [i64; 3]) -> [i64; 3] {
    [
        a[0].saturating_sub(b[0]),
        a[1].saturating_sub(b[1]),
        a[2].saturating_sub(b[2]),
    ]
}

fn try_add3(a: [i64; 3], b: [i64; 3]) -> Option<[i64; 3]> {
    Some([
        a[0].checked_add(b[0])?,
        a[1].checked_add(b[1])?,
        a[2].checked_add(b[2])?,
    ])
}

/// Sends one client data message (`Input` / `Ack`) over the reliable UDP data
/// plane when it is active, falling back to TLS on a UDP transport failure and
/// telling the server to disable UDP (`UdpDisable`) over TLS.
fn send_client_data(
    connection: &mut SecureConnection,
    udp: &mut Option<ClientUdp>,
    session: SceneSessionToken,
    message: &ClientMessage,
) -> Result<(), SceneNetError> {
    if let Some(state) = udp.as_mut() {
        if state.is_active() {
            match state.send_message(session, message) {
                Ok(()) => return Ok(()),
                Err(error @ (SceneNetError::Wire(_) | SceneNetError::Config(_))) => {
                    return Err(error);
                }
                Err(_) => {
                    let _ = state.suspend();
                    if let Ok(frame) = encode_client_message(&ClientMessage::UdpDisable, session) {
                        let _ = send_scene_bytes(connection, &frame);
                    }
                }
            }
        }
    }
    send_client_message(connection, message, session)
}

/// Binds/establishes the UDP transport when needed and sends `UdpOffer` on TLS.
fn start_udp_offer_inner(
    udp: &mut Option<ClientUdp>,
    connection: &mut SecureConnection,
    session: SceneSessionToken,
) -> Result<(), SceneNetError> {
    let Some(state) = udp.as_mut() else {
        return Ok(());
    };
    if state.is_offered() || state.is_active() {
        return Ok(());
    }
    let Some(addr) = state.prepare_offer()? else {
        return Ok(());
    };
    let frame = encode_client_message(&ClientMessage::UdpOffer { addr }, session)?;
    send_scene_bytes(connection, &frame)
}

/// Runnable TCP/TLS scene client service with snapshot replication and
/// optional generic entity prediction/rollback.
///
/// See the [module documentation](self) for the blocking model, state machine,
/// snapshot/ack rules, prediction/rollback semantics and reconnect behavior.
pub struct SceneClientService {
    connector: SecureConnector,
    credentials: ClientAuth,
    server_addr: SocketAddr,
    join_name: String,
    config: SceneClientConfig,
    state: ClientState,
    connection: Option<SecureConnection>,
    reader: SceneCarrierReader,
    core: ClientCore,
    udp: Option<ClientUdp>,
    disconnect_info: Option<DisconnectInfo>,
    reconnect_count: u64,
}

impl fmt::Debug for SceneClientService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneClientService")
            .field("server_addr", &self.server_addr)
            .field("join_name", &self.join_name)
            .field("identity", &self.credentials.username())
            .field("state", &self.state)
            .field("client", &self.client_id())
            .field("session", &self.session())
            .field("tick", &self.core.replicated.tick)
            .field("reconnect_count", &self.reconnect_count)
            .finish_non_exhaustive()
    }
}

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

    /// Explicitly suspends the UDP data plane: sends `UdpDisable` over TLS
    /// (when an offer was pending or UDP was active) and continues on TLS.
    /// No-op when UDP is not configured or already inactive.
    pub fn suspend_udp(&mut self) -> Result<(), SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        let Some(udp) = self.udp.as_mut() else {
            return Ok(());
        };
        if !udp.suspend() {
            return Ok(());
        }
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let connection = self
            .connection
            .as_mut()
            .ok_or_else(|| SceneNetError::Protocol("connection missing".to_owned()))?;
        let frame = encode_client_message(&ClientMessage::UdpDisable, session)?;
        send_scene_bytes(connection, &frame)
    }

    /// Starts a fresh UDP offer on the existing (or newly bound) transport
    /// after a fallback or suspension and sends `UdpOffer` over TLS.
    pub fn resume_udp(&mut self) -> Result<(), SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        let Some(udp) = self.udp.as_mut() else {
            return Ok(());
        };
        let Some(addr) = udp.resume()? else {
            return Ok(());
        };
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let connection = self
            .connection
            .as_mut()
            .ok_or_else(|| SceneNetError::Protocol("connection missing".to_owned()))?;
        let frame = encode_client_message(&ClientMessage::UdpOffer { addr }, session)?;
        send_scene_bytes(connection, &frame)
    }

    /// Number of successful reconnects (explicit or automatic).
    pub fn reconnect_count(&self) -> u64 {
        self.reconnect_count
    }

    /// Sends one generic input with a validated payload and returns its
    /// sequence number.
    ///
    /// Requires [`ClientState::Joined`] (`Closed` returns
    /// [`SceneNetError::Closed`]; `Disconnected`/`Connecting` return
    /// [`SceneNetError::Protocol`]). The payload is validated with
    /// [`ComponentValue::validate`] (invalid values fail with
    /// [`SceneNetError::Wire`]); the sequence starts at `1` and increases by
    /// one per successfully sent input. The server answers with a
    /// `CommandAck` processed by [`SceneClientService::poll`].
    ///
    /// When prediction is configured, prefer
    /// [`SceneClientService::predict_velocity`]; mixing the two advances the
    /// server sequence outside the predictor's timeline (the next
    /// reconciliation resets the predictor from the authoritative state).
    pub fn send_input(&mut self, payload: ComponentValue) -> Result<u64, SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let seq = self.core.next_input_seq;
        let following = seq
            .checked_add(1)
            .ok_or_else(|| SceneNetError::Protocol("input sequence exhausted".to_owned()))?;
        let message = ClientMessage::Input { seq, payload };
        encode_client_message(&message, session)?;
        match self.connection.as_mut() {
            Some(connection) => {
                match send_client_data(connection, &mut self.udp, session, &message) {
                    Ok(()) => {
                        self.core.next_input_seq = following;
                        Ok(seq)
                    }
                    Err(error) => {
                        self.lose_transport(format!("sending input failed: {error}"));
                        Err(error)
                    }
                }
            }
            None => {
                self.lose_transport("connection missing".to_owned());
                Err(SceneNetError::Protocol("connection missing".to_owned()))
            }
        }
    }

    /// Predicts one local fixed step for `velocity_mm_s`, sends the matching
    /// kinematic input and returns its sequence number.
    ///
    /// Requires [`ScenePredictionConfig`] in the client configuration and an
    /// initialized predictor (at least one applied snapshot contained the
    /// prediction entity); otherwise [`SceneNetError::PredictionNotReady`]
    /// explains which condition is missing. The velocity is validated against
    /// the kinematic bounds ([`SceneNetError::InvalidInput`]); the payload is
    /// `Map { "velocity_mm_s": Vec3i(velocity_mm_s) }`. The predictor is
    /// advanced **before** the transport write: if writing fails, the input
    /// stays pending in the predictor (reconciled by the next snapshot after
    /// reconnect, never retransmitted), the state moves to `Disconnected` and
    /// the transport error is returned.
    pub fn predict_velocity(&mut self, velocity_mm_s: [i64; 3]) -> Result<u64, SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        if self.config.prediction.is_none() {
            return Err(SceneNetError::PredictionNotReady(
                "prediction is not configured".to_owned(),
            ));
        }
        let payload =
            build_kinematic_payload(velocity_mm_s).map_err(SceneNetError::InvalidInput)?;
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let sent = self.core.predictor_sent_seq().ok_or_else(|| {
            SceneNetError::PredictionNotReady(
                "prediction entity is not present in the latest snapshot".to_owned(),
            )
        })?;
        let expected_seq = sent
            .checked_add(1)
            .ok_or_else(|| SceneNetError::Protocol("input sequence exhausted".to_owned()))?;
        // Encode before touching the predictor so an encoding failure cannot
        // leave a predicted input that was never sent.
        let message = ClientMessage::Input {
            seq: expected_seq,
            payload,
        };
        encode_client_message(&message, session)?;
        let seq = {
            let Some(predictor) = self.core.predictor.as_mut() else {
                return Err(SceneNetError::PredictionNotReady(
                    "prediction entity is not present in the latest snapshot".to_owned(),
                ));
            };
            predictor
                .predict(EntityMoveInput::new(velocity_mm_s))
                .map_err(SceneNetError::Rollback)?
        };
        if seq != expected_seq {
            return Err(SceneNetError::Protocol(format!(
                "prediction sequence mismatch: expected {expected_seq}, got {seq}"
            )));
        }
        match self.connection.as_mut() {
            Some(connection) => {
                match send_client_data(connection, &mut self.udp, session, &message) {
                    Ok(()) => {
                        if seq >= self.core.next_input_seq {
                            self.core.next_input_seq = seq.checked_add(1).unwrap_or(seq);
                        }
                        Ok(seq)
                    }
                    Err(error) => {
                        self.lose_transport(format!("sending predicted input failed: {error}"));
                        Err(error)
                    }
                }
            }
            None => {
                self.lose_transport("connection missing".to_owned());
                Err(SceneNetError::Protocol("connection missing".to_owned()))
            }
        }
    }

    /// Predicts one generic component command locally, sends the matching
    /// input and returns its sequence number.
    ///
    /// Requires [`SceneClientConfig::command_prediction`] and an initialized
    /// command predictor (at least one applied snapshot has been received);
    /// otherwise [`SceneNetError::PredictionNotReady`] explains what is
    /// missing. Invalid commands fail with [`SceneNetError::InvalidInput`]
    /// before the predictor is touched.
    pub fn predict_command(
        &mut self,
        command: SceneComponentCommand,
    ) -> Result<u64, SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        if self.config.command_prediction.is_none() {
            return Err(SceneNetError::PredictionNotReady(
                "component command prediction is not configured".to_owned(),
            ));
        }
        let payload = encode_component_command(&command)?;
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let sent = match self.core.command_predictor.as_ref() {
            Some(predictor) => predictor
                .pending_seqs()
                .last()
                .copied()
                .unwrap_or_else(|| predictor.last_acked_seq()),
            None => {
                return Err(SceneNetError::PredictionNotReady(
                    "the component command predictor has not been initialized by a snapshot"
                        .to_owned(),
                ));
            }
        };
        let expected_seq = sent
            .checked_add(1)
            .ok_or_else(|| SceneNetError::Protocol("input sequence exhausted".to_owned()))?;
        let message = ClientMessage::Input {
            seq: expected_seq,
            payload,
        };
        encode_client_message(&message, session)?;
        let seq = {
            let predictor = self.core.command_predictor.as_mut().ok_or_else(|| {
                SceneNetError::PredictionNotReady(
                    "the component command predictor has not been initialized by a snapshot"
                        .to_owned(),
                )
            })?;
            predictor
                .predict(command)
                .map_err(SceneNetError::Rollback)?
        };
        if seq != expected_seq {
            return Err(SceneNetError::Protocol(format!(
                "prediction sequence mismatch: expected {expected_seq}, got {seq}"
            )));
        }
        match self.connection.as_mut() {
            Some(connection) => {
                match send_client_data(connection, &mut self.udp, session, &message) {
                    Ok(()) => {
                        if seq >= self.core.next_input_seq {
                            self.core.next_input_seq = seq.checked_add(1).unwrap_or(seq);
                        }
                        Ok(seq)
                    }
                    Err(error) => {
                        self.lose_transport(format!("sending predicted command failed: {error}"));
                        Err(error)
                    }
                }
            }
            None => {
                self.lose_transport("connection missing".to_owned());
                Err(SceneNetError::Protocol("connection missing".to_owned()))
            }
        }
    }

    /// Reads and processes server messages until the `timeout` budget is spent,
    /// 64 frames were handled, or the transport is lost.
    ///
    /// A transport loss (EOF, TLS/IO error, failed ack write) is reported as
    /// `Ok(report)` with `report.disconnected == true` and the state becomes
    /// [`ClientState::Disconnected`]; when
    /// [`SceneClientConfig::auto_reconnect`] is configured the reconnect
    /// budget is tried immediately and `report.reconnected` reports success.
    /// Protocol violations (malformed envelope/wire frame, snapshot decode or
    /// delta failure, tick mismatch, unexpected welcome) close the transport,
    /// move to `Disconnected` and return `Err`. A delta whose base tick does
    /// not match is not a protocol violation: the client sends `RequestFull`
    /// and keeps going.
    ///
    /// `timeout == Duration::ZERO` returns an empty report without reading.
    /// Otherwise at least one blocking read attempt is made, bounded by the
    /// connector's `SecureConfig::io_timeout`.
    pub fn poll(&mut self, timeout: Duration) -> Result<SceneClientReport, SceneNetError> {
        let mut report = SceneClientReport::default();
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Connecting | ClientState::Disconnected => return Ok(report),
            ClientState::Joined => {}
        }
        if timeout.is_zero() {
            return Ok(report);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| SceneNetError::Config("poll timeout is too large".to_owned()))?;
        let Some(mut connection) = self.connection.take() else {
            self.lose_transport("connection missing".to_owned());
            report.disconnected = true;
            self.try_auto_reconnect(&mut report);
            return Ok(report);
        };
        let mut transport_lost: Option<String> = None;
        let mut fatal: Option<SceneNetError> = None;
        loop {
            // Drain the reliable UDP data plane first: when it is active the
            // server delivers snapshots/command acks/rejects there while TLS
            // only carries control traffic.
            let mut udp_frames: Vec<Vec<u8>> = Vec::new();
            if let Some(udp) = self.udp.as_mut() {
                if let Some(welcome) = self.core.welcome.as_ref() {
                    let _ = udp.drain(welcome.session, welcome.client_id, &mut udp_frames);
                }
            }
            for raw in udp_frames {
                report.frames += 1;
                let message = match decode_server_message(&raw) {
                    Ok(message) => message,
                    Err(error) => {
                        let error = SceneNetError::Wire(error);
                        transport_lost = Some(format!("protocol error: {error}"));
                        fatal = Some(error);
                        break;
                    }
                };
                match self.handle_server_message(&mut connection, message, &mut report) {
                    Ok(Handled::Ok) => {}
                    Ok(Handled::TransportLost(reason)) => {
                        transport_lost = Some(reason);
                        break;
                    }
                    Err(error) => {
                        transport_lost = Some(format!("protocol error: {error}"));
                        fatal = Some(error);
                        break;
                    }
                }
                if report.frames >= MAX_FRAMES_PER_POLL as u64 || Instant::now() >= deadline {
                    break;
                }
            }
            if transport_lost.is_some()
                || report.frames >= MAX_FRAMES_PER_POLL as u64
                || Instant::now() >= deadline
            {
                break;
            }
            match read_server_message(&mut self.reader, &mut connection) {
                Ok(Some(message)) => {
                    report.frames += 1;
                    match self.handle_server_message(&mut connection, message, &mut report) {
                        Ok(Handled::Ok) => {}
                        Ok(Handled::TransportLost(reason)) => {
                            transport_lost = Some(reason);
                            break;
                        }
                        Err(error) => {
                            transport_lost = Some(format!("protocol error: {error}"));
                            fatal = Some(error);
                            break;
                        }
                    }
                }
                Ok(None) => {
                    transport_lost = Some("server closed the connection".to_owned());
                    break;
                }
                Err(SceneNetError::Timeout) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                Err(error) => {
                    let is_protocol =
                        matches!(error, SceneNetError::Wire(_) | SceneNetError::Protocol(_));
                    transport_lost = Some(format!("transport error: {error}"));
                    if is_protocol {
                        fatal = Some(error);
                    }
                    break;
                }
            }
            if report.frames >= MAX_FRAMES_PER_POLL as u64 || Instant::now() >= deadline {
                break;
            }
        }
        if let Some(reason) = transport_lost {
            // Dropping `connection` closes the TLS session best-effort.
            self.lose_transport(reason);
            report.disconnected = true;
            if let Some(error) = fatal {
                return Err(error);
            }
        } else {
            self.connection = Some(connection);
        }
        if report.disconnected {
            self.try_auto_reconnect(&mut report);
        }
        Ok(report)
    }

    /// Explicitly reconnects with the saved connector, credentials, join name,
    /// server address and configuration.
    ///
    /// Only valid in [`ClientState::Disconnected`]; returns
    /// [`SceneNetError::Closed`] on a closed client and
    /// [`SceneNetError::Protocol`] while still joined. On success the client
    /// is `Joined` again and the `Welcome` plus the first full snapshot of the
    /// new connection have been applied (see the module documentation for the
    /// resumed/new-session rules). On failure the state stays `Disconnected`
    /// and the previous replica/predictor/welcome remain in place, so the call
    /// can be retried.
    pub fn reconnect(&mut self) -> Result<SceneReconnectReport, SceneNetError> {
        match self.state {
            ClientState::Closed => Err(SceneNetError::Closed),
            ClientState::Connecting | ClientState::Joined => {
                Err(SceneNetError::Protocol("already connected".to_owned()))
            }
            ClientState::Disconnected => self.reconnect_inner(),
        }
    }

    /// Voluntarily disconnects: sends `Leave` when joined (best effort), drops
    /// the transport and moves to the terminal [`ClientState::Closed`].
    ///
    /// The server removes the session and lease immediately. If sending
    /// `Leave` fails the transport error is returned, but the client is closed
    /// regardless; the server then keeps the session under the lease policy
    /// until expiry. Calling `disconnect` on a closed client is a no-op.
    pub fn disconnect(&mut self) -> Result<(), SceneNetError> {
        if self.state == ClientState::Closed {
            return Ok(());
        }
        let mut outcome = Ok(());
        if self.state == ClientState::Joined {
            if let (Some(connection), Some(session)) =
                (self.connection.as_mut(), self.core.session())
            {
                if let Err(error) = send_client_message(connection, &ClientMessage::Leave, session)
                {
                    outcome = Err(error);
                }
            }
        }
        self.connection = None;
        self.reader = SceneCarrierReader::new();
        if let Some(udp) = self.udp.as_mut() {
            udp.reset_for_reconnect();
        }
        self.state = ClientState::Closed;
        self.disconnect_info = Some(DisconnectInfo {
            can_reconnect: false,
            reason: "disconnected by client".to_owned(),
        });
        outcome
    }

    /// Drops the transport without sending `Leave`, simulating a network drop.
    ///
    /// From `Joined` the state becomes `Disconnected` with `can_reconnect =
    /// true`; the server keeps the session under its lease policy so
    /// [`SceneClientService::reconnect`] can resume it (the replicated
    /// snapshot, predictor, pending inputs and input sequence are kept). No-op
    /// when already `Disconnected` or `Closed`.
    pub fn drop_transport(&mut self) {
        if self.state == ClientState::Closed {
            return;
        }
        self.connection = None;
        self.reader = SceneCarrierReader::new();
        if self.state == ClientState::Joined {
            self.state = ClientState::Disconnected;
            self.disconnect_info = Some(DisconnectInfo {
                can_reconnect: true,
                reason: "transport dropped by client".to_owned(),
            });
        }
    }

    /// Halves each correction component once toward zero (integer truncation:
    /// `-1` becomes `0`, `-3` becomes `-1`) and returns the remaining
    /// correction.
    pub fn decay_correction(&mut self) -> [i64; 3] {
        decay_correction_value(&mut self.core.correction_mm)
    }

    /// Drops the visual correction immediately, snapping the visual centre
    /// onto the predicted centre.
    pub fn clear_correction(&mut self) {
        self.core.correction_mm = [0; 3];
    }

    /// Encodes and sends `Join { name }` on a fresh transport.
    fn send_join(&self, connection: &mut SecureConnection) -> Result<(), SceneNetError> {
        let message = ClientMessage::Join {
            name: self.join_name.clone(),
        };
        let frame = encode_client_message(&message, SceneSessionToken::NONE)?;
        send_scene_bytes(connection, &frame)
    }

    /// Starts a UDP offer on the joined TLS connection when UDP is configured
    /// and not already offered/active.
    fn start_udp_offer(&mut self) -> Result<(), SceneNetError> {
        let Some(session) = self.core.session() else {
            return Ok(());
        };
        let Some(connection) = self.connection.as_mut() else {
            return Ok(());
        };
        start_udp_offer_inner(&mut self.udp, connection, session)
    }

    /// Opens the TCP/TLS connection and authenticates with the saved
    /// credentials.
    fn open_connection(&self) -> Result<SecureConnection, SceneNetError> {
        let credentials = match &self.credentials {
            ClientAuth::Psk(inner) => ClientCredentials::Psk(inner),
            ClientAuth::Password(inner) => ClientCredentials::Password(inner),
        };
        self.connector
            .connect_with(
                self.server_addr,
                &self.config.server_name,
                credentials,
                self.config.connect_timeout,
            )
            .map_err(secure_to_scene_error)
    }

    /// Marks the transport as lost and records why. The [`SecureConnection`]
    /// is dropped (best-effort TLS close).
    fn lose_transport(&mut self, reason: String) {
        if self.state == ClientState::Closed {
            return;
        }
        self.connection = None;
        self.reader = SceneCarrierReader::new();
        self.state = ClientState::Disconnected;
        self.disconnect_info = Some(DisconnectInfo {
            can_reconnect: true,
            reason,
        });
    }

    /// Runs the configured automatic reconnect budget after a disconnect.
    fn try_auto_reconnect(&mut self, report: &mut SceneClientReport) {
        let Some(auto) = self.config.auto_reconnect.clone() else {
            return;
        };
        let start = Instant::now();
        let mut attempts = 0u32;
        while attempts < auto.max_attempts {
            if start.elapsed() >= auto.max_total {
                break;
            }
            attempts += 1;
            report.reconnect_attempts = report.reconnect_attempts.saturating_add(1);
            match self.reconnect_inner() {
                Ok(result) => {
                    report.reconnected = true;
                    report.reconcile = result.reconcile;
                    return;
                }
                Err(_) => {
                    let elapsed = start.elapsed();
                    if elapsed >= auto.max_total {
                        break;
                    }
                    let remaining = auto.max_total.saturating_sub(elapsed);
                    let nap = auto.backoff.min(remaining);
                    if !nap.is_zero() {
                        std::thread::sleep(nap);
                    }
                }
            }
        }
    }

    /// Opens, authenticates and joins a new transport, preserving (or
    /// rebinding) replica, predictor and pending inputs according to the
    /// `Welcome` the server issues.
    fn reconnect_inner(&mut self) -> Result<SceneReconnectReport, SceneNetError> {
        if let Some(udp) = self.udp.as_mut() {
            udp.reset_for_reconnect();
        }
        let mut connection = self.open_connection()?;
        self.send_join(&mut connection)?;
        let deadline = join_deadline(self.config.connect_timeout)?;
        let old_welcome = self.core.welcome.clone();
        let mut core = self.core.clone();
        let mut reader = SceneCarrierReader::new();
        let mut welcome: Option<SceneWelcome> = None;
        let mut resumed = false;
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
                            "duplicate welcome during reconnect".to_owned(),
                        ));
                    }
                    let same_session = old_welcome.as_ref().is_some_and(|old| {
                        old.client_id == issued.client_id && old.session == issued.session
                    });
                    resumed = issued.resumed && same_session;
                    if !resumed {
                        core.welcome = Some(issued.clone());
                        core.replicated = ReplicationSnapshot::new(0);
                        core.predictor = None;
                        core.command_predictor = None;
                        core.correction_mm = [0; 3];
                        core.next_input_seq = 1;
                        core.acked_input_seq = 0;
                        core.last_ack_sent_tick = None;
                        core.last_reconcile = None;
                        core.last_command_reconcile = None;
                        core.last_command_ack = None;
                        core.last_reject = None;
                        core.awaiting_full = false;
                        report.prediction_resets += 1;
                    } else {
                        core.welcome = Some(issued.clone());
                    }
                    welcome = Some(issued);
                }
                Ok(Some(ServerMessage::Snapshot(snapshot))) => {
                    if welcome.is_none() {
                        return Err(SceneNetError::Protocol(
                            "snapshot before welcome during reconnect".to_owned(),
                        ));
                    }
                    match core.apply_snapshot(
                        &mut connection,
                        &mut self.udp,
                        snapshot,
                        self.config.prediction.as_ref(),
                        self.config.command_prediction.as_ref(),
                        true,
                        &mut report,
                    )? {
                        Handled::Ok => {}
                        Handled::TransportLost(reason) => {
                            return Err(SceneNetError::Protocol(format!(
                                "reconnect exchange lost the transport: {reason}"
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
                        "unexpected command ack during reconnect".to_owned(),
                    ));
                }
                Ok(Some(ServerMessage::UdpAccept { .. })) => {
                    return Err(SceneNetError::Protocol(
                        "unexpected udp accept during reconnect".to_owned(),
                    ));
                }
                Ok(Some(ServerMessage::UdpDisable)) => {
                    return Err(SceneNetError::Protocol(
                        "unexpected udp disable during reconnect".to_owned(),
                    ));
                }
                Ok(None) => {
                    return Err(SceneNetError::Protocol(
                        "server closed the connection during reconnect".to_owned(),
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
        let Some(welcome) = welcome else {
            return Err(SceneNetError::Protocol(
                "reconnect finished without a welcome".to_owned(),
            ));
        };
        let snapshot_tick = Some(core.replicated.tick);
        let reconcile = report.reconcile;
        let prediction_reset = !resumed || report.prediction_resets > 0;
        self.connection = Some(connection);
        self.reader = reader;
        self.core = core;
        self.state = ClientState::Joined;
        self.disconnect_info = None;
        self.reconnect_count += 1;
        if let Err(error) = self.start_udp_offer() {
            self.lose_transport(format!(
                "starting udp offer after reconnect failed: {error}"
            ));
            return Err(error);
        }
        Ok(SceneReconnectReport {
            welcome,
            resumed,
            snapshot_tick,
            reconcile,
            prediction_reset,
        })
    }

    /// Handles one message received on the live connection.
    fn handle_server_message(
        &mut self,
        connection: &mut SecureConnection,
        message: ServerMessage,
        report: &mut SceneClientReport,
    ) -> Result<Handled, SceneNetError> {
        match message {
            ServerMessage::Snapshot(snapshot) => self.core.apply_snapshot(
                connection,
                &mut self.udp,
                snapshot,
                self.config.prediction.as_ref(),
                self.config.command_prediction.as_ref(),
                false,
                report,
            ),
            ServerMessage::UdpAccept { conn_id, addr } => {
                let Some(udp) = self.udp.as_mut() else {
                    return Err(SceneNetError::Protocol(
                        "unexpected udp accept: UDP is not configured".to_owned(),
                    ));
                };
                let Some(welcome) = self.core.welcome.as_ref() else {
                    return Err(SceneNetError::Protocol(
                        "udp accept received without a bound session".to_owned(),
                    ));
                };
                udp.on_accept(conn_id, addr, welcome.session, welcome.client_id)?;
                Ok(Handled::Ok)
            }
            ServerMessage::UdpDisable => {
                if let Some(udp) = self.udp.as_mut() {
                    udp.on_server_disable();
                }
                Ok(Handled::Ok)
            }
            ServerMessage::CommandAck(ack) => {
                report.command_acks += 1;
                self.core.last_command_ack = Some(ack);
                Ok(Handled::Ok)
            }
            ServerMessage::Reject(rejection) => {
                report.rejects += 1;
                self.core.last_reject = Some(rejection);
                Ok(Handled::Ok)
            }
            ServerMessage::Welcome(welcome) => {
                let same = self.core.welcome.as_ref().is_some_and(|current| {
                    current.client_id == welcome.client_id && current.session == welcome.session
                });
                if same {
                    Ok(Handled::Ok)
                } else {
                    Err(SceneNetError::Protocol(
                        "unexpected welcome on an established connection".to_owned(),
                    ))
                }
            }
        }
    }
}

/// Halves each correction component once toward zero.
fn decay_correction_value(correction: &mut [i64; 3]) -> [i64; 3] {
    for value in correction.iter_mut() {
        *value /= 2;
    }
    *correction
}

/// Deadline for one join or reconnect exchange.
fn join_deadline(budget: Duration) -> Result<Instant, SceneNetError> {
    Instant::now()
        .checked_add(budget)
        .ok_or_else(|| SceneNetError::Config("connect_timeout is too large".to_owned()))
}

/// Maps a secure-layer error of a connect/reconnect exchange into the scene
/// error type: rejected credentials become [`SceneNetError::Auth`], socket
/// timeouts become [`SceneNetError::Timeout`], everything else stays wrapped.
fn secure_to_scene_error(error: SecureError) -> SceneNetError {
    match error {
        SecureError::AuthFailed => {
            SceneNetError::Auth("server rejected the credentials".to_owned())
        }
        SecureError::Io(inner) if is_timeout_io(&inner) => SceneNetError::Timeout,
        other => SceneNetError::Secure(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_netcode::{MAX_FIXED_DT_NS, MAX_PENDING_INPUTS};

    fn entity(raw: u64) -> EntityId {
        EntityId::new(raw).unwrap()
    }

    #[test]
    fn client_config_validation_and_defaults() {
        let config = SceneClientConfig::default();
        assert_eq!(config.server_name, "localhost");
        assert_eq!(config.connect_timeout, DEFAULT_CONNECT_TIMEOUT);
        assert!(config.auto_reconnect.is_none());
        assert!(config.prediction.is_none());
        assert!(config.validate().is_ok());

        let prediction = ScenePredictionConfig::new(entity(1), 16_666_666).unwrap();
        assert_eq!(prediction.velocity_component, "velocity_mm_s");
        assert_eq!(prediction.max_pending, DEFAULT_MAX_PENDING);
        let with_prediction = SceneClientConfig {
            prediction: Some(prediction.clone()),
            ..config.clone()
        };
        assert!(with_prediction.validate().is_ok());

        let auto = AutoReconnectConfig {
            max_attempts: 3,
            backoff: Duration::from_millis(10),
            max_total: Duration::from_secs(1),
        };
        let with_auto = SceneClientConfig {
            auto_reconnect: Some(auto.clone()),
            ..config.clone()
        };
        assert!(with_auto.validate().is_ok());

        let invalid_prediction = SceneClientConfig {
            prediction: Some(ScenePredictionConfig {
                fixed_dt_ns: 0,
                ..prediction.clone()
            }),
            ..config.clone()
        };
        assert!(matches!(
            invalid_prediction.validate(),
            Err(SceneNetError::Config(_))
        ));

        for invalid in [
            SceneClientConfig {
                server_name: String::new(),
                ..config.clone()
            },
            SceneClientConfig {
                connect_timeout: Duration::ZERO,
                ..config.clone()
            },
            SceneClientConfig {
                connect_timeout: Duration::MAX,
                ..config.clone()
            },
            SceneClientConfig {
                auto_reconnect: Some(AutoReconnectConfig {
                    max_attempts: 0,
                    ..auto
                }),
                ..config.clone()
            },
        ] {
            assert!(matches!(invalid.validate(), Err(SceneNetError::Config(_))));
        }
    }

    #[test]
    fn prediction_config_validation_covers_every_field() {
        assert!(matches!(
            ScenePredictionConfig::new(EntityId(0), 16_666_666),
            Err(SceneNetError::Config(_))
        ));
        assert!(matches!(
            ScenePredictionConfig::new(entity(1), 0),
            Err(SceneNetError::Config(_))
        ));
        assert!(matches!(
            ScenePredictionConfig::new(entity(1), MAX_FIXED_DT_NS + 1),
            Err(SceneNetError::Config(_))
        ));
        let ok = ScenePredictionConfig::new(entity(2), MAX_FIXED_DT_NS).unwrap();
        assert!(ok.validate().is_ok());
        for bad in [
            ScenePredictionConfig {
                velocity_component: "Bad Name".to_owned(),
                ..ok.clone()
            },
            ScenePredictionConfig {
                max_pending: 0,
                ..ok.clone()
            },
            ScenePredictionConfig {
                max_pending: MAX_PENDING_INPUTS + 1,
                ..ok
            },
        ] {
            assert!(matches!(bad.validate(), Err(SceneNetError::Config(_))));
        }
    }

    #[test]
    fn correction_decay_truncates_toward_zero() {
        let mut correction = [5, -3, -1];
        assert_eq!(decay_correction_value(&mut correction), [2, -1, 0]);
        assert_eq!(decay_correction_value(&mut correction), [1, 0, 0]);
        assert_eq!(decay_correction_value(&mut correction), [0, 0, 0]);
        assert_eq!(
            decay_correction_value(&mut [i64::MIN, 0, -2]),
            [i64::MIN / 2, 0, -1]
        );
    }

    #[test]
    fn secure_error_mapping_distinguishes_auth_and_timeout() {
        assert!(matches!(
            secure_to_scene_error(SecureError::AuthFailed),
            SceneNetError::Auth(_)
        ));
        assert!(matches!(
            secure_to_scene_error(SecureError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "x"
            ))),
            SceneNetError::Timeout
        ));
        assert!(matches!(
            secure_to_scene_error(SecureError::Tls("bad".to_owned())),
            SceneNetError::Secure(_)
        ));
    }
}
