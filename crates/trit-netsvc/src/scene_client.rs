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

mod client_core;
mod config;
mod helpers;
mod service_api;
mod service_input;
mod service_io;
mod service_predict;
mod service_reconnect;

use self::client_core::*;
use self::config::*;
pub use self::config::{
    SceneClientConfig, SceneClientReport, ScenePredictionConfig, SceneReconnectReport,
};
use self::helpers::*;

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
