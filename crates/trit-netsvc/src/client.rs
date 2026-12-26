//! Client service: a runnable TCP/TLS client loop over `trit-secure` and
//! `trit-link` with `trit-predict` movement prediction and reconnect.
//!
//! # Blocking model
//!
//! `ClientService` owns one blocking [`SecureConnection`] on the caller's
//! thread; no background thread is started. Every read is bounded by the
//! connection's steady-state `SecureConfig::io_timeout` of the
//! [`SecureConnector`] used to connect:
//!
//! * [`ClientService::connect`] performs the TCP connect, the verified TLS
//!   handshake, PSK or password authentication, sends `Hello` + `Join` and
//!   waits (bounded by [`ClientServiceConfig::connect_timeout`]) for the
//!   server's `Welcome` and the first full `Snapshot`. When it returns the
//!   client is [`ClientState::Joined`], the [`Replica`] holds that snapshot and
//!   the [`Predictor`] is ready to predict.
//! * [`ClientService::poll`] blocks for at least one `recv_message` attempt and
//!   keeps processing frames until the `timeout` budget is spent or 64 frames
//!   were handled. Because the underlying socket timeout is fixed at connect
//!   time, the response granularity of `poll` is the connector's
//!   `SecureConfig::io_timeout`: use a small value (for example 10–50 ms) for
//!   an interactive loop and make `timeout` at least that large. `timeout ==
//!   Duration::ZERO` is a non-blocking no-op that returns an empty report.
//! * [`ClientService::send_input`] predicts one local tick with
//!   [`Predictor::predict`] and sends the resulting [`Input`] unchanged.
//! * [`ClientService::reconnect`] opens a new TCP/TLS connection with the same
//!   saved connector, credentials, join name and server address, re-sends
//!   `Hello` + `Join` and waits for `Welcome` + first snapshot again.
//!
//! # State machine
//!
//! `Connecting` (inside [`ClientService::connect`]) → `Joined` →
//! `Disconnected` (transport lost, or [`ClientService::drop_transport`]) →
//! `Joined` again through [`ClientService::reconnect`]. [`ClientService::disconnect`]
//! sends `Leave` when joined and moves to the terminal `Closed` state.
//! A transport failure detected inside `poll` does not return `Err`: the
//! client moves to `Disconnected`, the report sets `disconnected = true`, and
//! [`ClientService::disconnect_info`] explains why and whether a reconnect is
//! possible (`can_reconnect`). If [`ClientServiceConfig::auto_reconnect`] is
//! configured, `poll` immediately tries to reconnect within the configured
//! attempt / backoff / total-time budget and sets `reconnected = true` on
//! success. Protocol violations (replica or predictor refusing a snapshot, a
//! frame addressed to another session, an unexpected message type) are
//! returned as `Err` after the transport is closed and the state moved to
//! `Disconnected`.
//!
//! # Snapshots, ack and prediction
//!
//! Each `Snapshot` is applied to the [`Replica`] and then reconciled by the
//! [`Predictor`] (`Predictor::on_snapshot`); the returned
//! [`ReconcileReport`] is stored in the report and in
//! [`ClientService::last_reconcile`], and `Replica::ack_latest` is sent back as
//! an `Ack`. Visual correction is **not** decayed automatically: call
//! [`ClientService::decay_correction`] once per fixed step or render frame to
//! converge the visual centre on the predicted centre. `CommandAck` frames are
//! recorded in [`ClientService::last_command_ack`]; `Reject` frames are
//! recorded in [`ClientService::last_reject`] and counted (`rejects`).
//!
//! # Reconnect semantics
//!
//! The server resumes a session only for a new connection that authenticated
//! as the same identity (see [`crate::server`]). [`ClientService::reconnect`]
//! therefore re-authenticates with the saved credentials and sends
//! `Hello` + `Join { client: NONE, name }`:
//!
//! * **Resumed session** (server returned the same `Welcome`: same client id,
//!   session token and body): `Replica::apply_welcome` treats the identical
//!   welcome as an idempotent no-op, so the replica keeps its latest snapshot
//!   and history; the existing [`Predictor`] is kept, so unacknowledged
//!   pending inputs, the next input sequence and the visual correction carry
//!   over and are reconciled by the next snapshot (the server kept the
//!   session's sequence state). `ReconnectReport::resumed` is `true`.
//! * **New session** (the lease expired, the old session left, or a different
//!   identity): `Replica::apply_welcome` rebinds and clears old snapshots, and
//!   a fresh `Predictor` is created from the new welcome (sequence restarts at
//!   1, pending inputs are discarded). `resumed` is `false`.
//!
//! In both cases the first full snapshot sent by the server after the resumed
//! `Join` is applied inside `reconnect` before it returns, so the replica,
//! predictor and tick getters are current.

use std::fmt;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use trit_link::{
    ClientId, CommandAck, Hello, Input, Join, Leave, Message, Reject, Replica, ServerConfig,
    SessionToken, Snapshot, Welcome, MAX_NAME_BYTES,
};
use trit_predict::{PredictionConfig, Predictor, ReconcileReport};
use trit_secure::{
    AuthCredentials, ClientCredentials, PasswordCredentials, SecureConnection, SecureConnector,
    SecureError,
};

use crate::error::{is_timeout_io, is_timeout_secure, NetServiceError};

mod config;
mod helpers;
mod service_api;
mod service_io;
mod service_session;

use self::config::*;
pub use self::config::{
    AutoReconnectConfig, ClientAuth, ClientReport, ClientServiceConfig, ClientState,
    DisconnectInfo, ReconnectReport, DEFAULT_CONNECT_TIMEOUT, MAX_FRAMES_PER_POLL,
};
use self::helpers::*;

/// Runnable TCP/TLS client service with prediction and reconnect.
///
/// See the [module documentation](self) for the state machine, blocking model,
/// snapshot/prediction pipeline and reconnect semantics.
pub struct ClientService {
    connector: SecureConnector,
    credentials: ClientAuth,
    server_addr: SocketAddr,
    join_name: String,
    config: ClientServiceConfig,
    prediction: PredictionConfig,
    state: ClientState,
    connection: Option<SecureConnection>,
    replica: Replica,
    predictor: Option<Predictor>,
    welcome: Option<Welcome>,
    last_reconcile: Option<ReconcileReport>,
    last_command_ack: Option<CommandAck>,
    last_reject: Option<Reject>,
    disconnect_info: Option<DisconnectInfo>,
    reconnect_count: u64,
}

impl fmt::Debug for ClientService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientService")
            .field("server_addr", &self.server_addr)
            .field("join_name", &self.join_name)
            .field("identity", &self.credentials.username())
            .field("state", &self.state)
            .field("client", &self.replica.client())
            .field("session", &self.replica.session())
            .field("tick", &self.replica.tick())
            .field("reconnect_count", &self.reconnect_count)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_secure::AUTH_SECRET_LEN;

    #[test]
    fn client_config_validation_and_defaults() {
        let config = ClientServiceConfig::default();
        assert_eq!(config.server_name, "localhost");
        assert_eq!(config.connect_timeout, DEFAULT_CONNECT_TIMEOUT);
        assert!(config.prediction.is_none());
        assert!(config.auto_reconnect.is_none());
        assert!(config.validate().is_ok());

        let derived = resolve_prediction(&config).unwrap();
        assert_eq!(
            derived,
            PredictionConfig::from_server_config(&ServerConfig::default()).unwrap()
        );

        let explicit = PredictionConfig::new(1_000_000_000 / 30, 5_000, 8).unwrap();
        let with_prediction = ClientServiceConfig {
            prediction: Some(explicit),
            ..config.clone()
        };
        assert_eq!(resolve_prediction(&with_prediction).unwrap(), explicit);

        let bad_prediction = ClientServiceConfig {
            prediction: Some(PredictionConfig {
                dt_ns: 0,
                ..explicit
            }),
            ..config.clone()
        };
        assert!(matches!(
            bad_prediction.validate(),
            Err(NetServiceError::Predict(_))
        ));

        for invalid in [
            ClientServiceConfig {
                server_name: String::new(),
                ..config.clone()
            },
            ClientServiceConfig {
                connect_timeout: Duration::ZERO,
                ..config.clone()
            },
            ClientServiceConfig {
                connect_timeout: Duration::MAX,
                ..config.clone()
            },
        ] {
            assert!(matches!(
                invalid.validate(),
                Err(NetServiceError::Config(_))
            ));
        }
    }

    #[test]
    fn auto_reconnect_config_validation() {
        let ok = AutoReconnectConfig {
            max_attempts: 3,
            backoff: Duration::from_millis(10),
            max_total: Duration::from_secs(1),
        };
        assert!(ok.validate().is_ok());

        for invalid in [
            AutoReconnectConfig {
                max_attempts: 0,
                ..ok.clone()
            },
            AutoReconnectConfig {
                max_total: Duration::ZERO,
                ..ok.clone()
            },
            AutoReconnectConfig {
                backoff: Duration::MAX,
                ..ok.clone()
            },
            AutoReconnectConfig {
                max_total: Duration::MAX,
                ..ok
            },
        ] {
            assert!(matches!(
                invalid.validate(),
                Err(NetServiceError::Config(_))
            ));
        }
    }

    #[test]
    fn join_name_bound_and_client_auth_debug_redaction() {
        assert!(validate_join_name("alice").is_ok());
        assert!(validate_join_name(&"a".repeat(MAX_NAME_BYTES)).is_ok());
        assert!(matches!(
            validate_join_name(&"a".repeat(MAX_NAME_BYTES + 1)),
            Err(NetServiceError::Config(_))
        ));

        let secret = [0x5a; AUTH_SECRET_LEN];
        let psk = AuthCredentials::new("alice", secret).unwrap();
        let auth = ClientAuth::Psk(psk);
        assert_eq!(auth.username(), "alice");
        let text = format!("{auth:?}");
        assert!(text.contains("alice"));
        assert!(text.contains("redacted"));
        assert!(!text.contains("9090"));

        let password = PasswordCredentials::new("bob", "correct horse battery").unwrap();
        let auth = ClientAuth::Password(password);
        assert_eq!(auth.username(), "bob");
        let text = format!("{auth:?}");
        assert!(text.contains("bob"));
        assert!(text.contains("redacted"));
        assert!(!text.contains("correct horse"));
    }

    #[test]
    fn secure_error_mapping_distinguishes_auth_and_timeout() {
        assert!(matches!(
            secure_to_error(SecureError::AuthFailed),
            NetServiceError::Auth(_)
        ));
        assert!(matches!(
            secure_to_error(SecureError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "x"
            ))),
            NetServiceError::Timeout
        ));
        assert!(matches!(
            secure_to_error(SecureError::Tls("bad".to_owned())),
            NetServiceError::Secure(_)
        ));
    }
}
