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

/// Default connect timeout (TCP connect plus handshake, authentication and
/// join).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound of frames [`ClientService::poll`] processes in one call before
/// returning, so a chatty server cannot starve the caller's loop.
pub const MAX_FRAMES_PER_POLL: usize = 64;

/// Client authentication credentials kept for reconnects.
///
/// `Debug` output prints only the username; secrets are redacted by the
/// underlying `trit-secure` credential types and never formatted here.
pub enum ClientAuth {
    /// Pre-shared-key challenge-response credentials.
    Psk(AuthCredentials),
    /// Password credentials.
    Password(PasswordCredentials),
}

impl ClientAuth {
    /// The username these credentials authenticate as.
    pub fn username(&self) -> &str {
        match self {
            Self::Psk(credentials) => credentials.username(),
            Self::Password(credentials) => credentials.username(),
        }
    }

    fn credentials(&self) -> ClientCredentials<'_> {
        match self {
            Self::Psk(credentials) => ClientCredentials::Psk(credentials),
            Self::Password(credentials) => ClientCredentials::Password(credentials),
        }
    }
}

impl fmt::Debug for ClientAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let method = match self {
            Self::Psk(_) => "psk",
            Self::Password(_) => "password",
        };
        f.debug_struct("ClientAuth")
            .field("method", &method)
            .field("username", &self.username())
            .field("credentials", &"<redacted>")
            .finish()
    }
}

/// Bounded automatic reconnect policy used by [`ClientService::poll`] after a
/// transport loss.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoReconnectConfig {
    /// Maximum reconnect attempts per detected disconnect (at least 1).
    pub max_attempts: u32,
    /// Sleep between failed attempts.
    pub backoff: Duration,
    /// Overall time budget: no new attempt starts once this much time elapsed
    /// since the disconnect was detected, and the backoff sleep is clamped to
    /// the remaining budget. One attempt already in flight is still bounded by
    /// [`ClientServiceConfig::connect_timeout`], so the real total can exceed
    /// `max_total` by at most one connect timeout.
    pub max_total: Duration,
}

impl AutoReconnectConfig {
    /// Check that `max_attempts` and `max_total` are non-zero and the
    /// durations are representable by `Instant`.
    pub fn validate(&self) -> Result<(), NetServiceError> {
        if self.max_attempts == 0 {
            return Err(NetServiceError::Config(
                "auto_reconnect.max_attempts must be non-zero".to_owned(),
            ));
        }
        if self.max_total.is_zero() {
            return Err(NetServiceError::Config(
                "auto_reconnect.max_total must be non-zero".to_owned(),
            ));
        }
        let now = Instant::now();
        if now.checked_add(self.backoff).is_none() || now.checked_add(self.max_total).is_none() {
            return Err(NetServiceError::Config(
                "auto_reconnect duration is too large".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Static configuration of [`ClientService`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientServiceConfig {
    /// Server name verified against the server certificate (DNS name or IP
    /// literal, for example `"localhost"`). Defaults to `"localhost"`.
    pub server_name: String,
    /// Movement prediction configuration. `None` derives it from
    /// [`ServerConfig::default`] through
    /// [`PredictionConfig::from_server_config`] (the trit-link default 60 Hz
    /// step and 10 000 mm/s speed cap). Pass an explicit configuration built
    /// from the server's actual `ServerConfig` when the server uses a
    /// different `dt_ns` or `max_speed_mm_s`.
    pub prediction: Option<PredictionConfig>,
    /// Budget for the TCP connect, TLS handshake, authentication and the
    /// `Welcome` + first snapshot join exchange. Defaults to
    /// [`DEFAULT_CONNECT_TIMEOUT`].
    pub connect_timeout: Duration,
    /// Optional automatic reconnect policy applied inside
    /// [`ClientService::poll`] when the transport is lost. `None` (default)
    /// leaves reconnection to an explicit [`ClientService::reconnect`] call.
    pub auto_reconnect: Option<AutoReconnectConfig>,
}

impl Default for ClientServiceConfig {
    fn default() -> Self {
        Self {
            server_name: "localhost".to_owned(),
            prediction: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            auto_reconnect: None,
        }
    }
}

impl ClientServiceConfig {
    /// Check the configuration: non-empty `server_name`, non-zero (and
    /// representable) `connect_timeout`, a valid explicit prediction
    /// configuration and a valid automatic reconnect policy when present.
    pub fn validate(&self) -> Result<(), NetServiceError> {
        if self.server_name.is_empty() {
            return Err(NetServiceError::Config(
                "server_name must not be empty".to_owned(),
            ));
        }
        if self.connect_timeout.is_zero() {
            return Err(NetServiceError::Config(
                "connect_timeout must be non-zero".to_owned(),
            ));
        }
        if Instant::now().checked_add(self.connect_timeout).is_none() {
            return Err(NetServiceError::Config(
                "connect_timeout is too large".to_owned(),
            ));
        }
        if let Some(prediction) = self.prediction {
            prediction.validate()?;
        }
        if let Some(auto) = &self.auto_reconnect {
            auto.validate()?;
        }
        Ok(())
    }
}

/// Lifecycle state of a [`ClientService`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientState {
    /// Inside [`ClientService::connect`]; never observable on a returned
    /// service.
    Connecting,
    /// Connected, joined, and processing snapshots and inputs.
    Joined,
    /// Transport lost or dropped; [`ClientService::reconnect`] may be called.
    Disconnected,
    /// [`ClientService::disconnect`] ran (or reconnect was called on a closed
    /// client): terminal, no further I/O is possible.
    Closed,
}

/// Why the client last lost its transport, from [`ClientService::disconnect_info`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisconnectInfo {
    /// Whether a reconnect is still possible (`true` while the client is
    /// `Disconnected`, `false` once it is `Closed`).
    pub can_reconnect: bool,
    /// Human-readable reason (transport error or local action); never contains
    /// credentials.
    pub reason: String,
}

/// Activity report returned by one [`ClientService::poll`] call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientReport {
    /// Link frames read from the server during this call.
    pub frames: u64,
    /// Snapshots applied to the replica and reconciled by the predictor.
    pub snapshots: u64,
    /// `Ack` frames sent for applied snapshots.
    pub acks_sent: u64,
    /// `CommandAck` frames received.
    pub command_acks: u64,
    /// `Reject` frames received.
    pub rejects: u64,
    /// Whether the transport was lost during this call.
    pub disconnected: bool,
    /// Automatic reconnect attempts made during this call.
    pub reconnect_attempts: u32,
    /// Whether an automatic reconnect succeeded during this call.
    pub reconnected: bool,
    /// Reconciliation report of the last snapshot applied in this call.
    pub reconcile: Option<ReconcileReport>,
}

/// Result of a successful [`ClientService::reconnect`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconnectReport {
    /// `Welcome` issued by the server for the resumed or new session.
    pub welcome: Welcome,
    /// `true` when the server resumed the previous session (same client id,
    /// session token and body): replica, pending predictions, input sequence
    /// and visual correction carried over.
    pub resumed: bool,
    /// Tick of the latest applied snapshot after the reconnect's first
    /// snapshot was processed.
    pub snapshot_tick: Option<u64>,
    /// Reconciliation report produced by applying that first snapshot (if
    /// any).
    pub reconcile: Option<ReconcileReport>,
}

/// Result of handling one server message in [`ClientService::poll`].
enum Handled {
    /// Message processed; keep polling within the budget.
    Ok,
    /// Sending an acknowledgement failed; the transport is gone.
    TransportLost(String),
}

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

    /// Predict one local tick for `velocity_mm_s` (mm/s, clamped by the
    /// predictor to the configured speed cap), send the resulting `Input` to
    /// the server and return it (including its `seq`).
    ///
    /// Requires [`ClientState::Joined`] and authoritative state from at least
    /// one snapshot; otherwise [`NetServiceError::Predict`] (for example
    /// `NoAuthoritativeState`, `PendingFull`) or [`NetServiceError::Protocol`]
    /// is returned. If writing to the transport fails, the input stays pending
    /// in the predictor, the state moves to `Disconnected` and the transport
    /// error is returned; after a reconnect the pending input is reconciled by
    /// the next snapshot (it is not retransmitted).
    pub fn send_input(&mut self, velocity_mm_s: [i64; 3]) -> Result<Input, NetServiceError> {
        match self.state {
            ClientState::Closed => return Err(NetServiceError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(NetServiceError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        let Some(predictor) = self.predictor.as_mut() else {
            return Err(NetServiceError::Protocol(
                "client has no predictor bound".to_owned(),
            ));
        };
        let input = predictor.predict(velocity_mm_s)?;
        let Some(connection) = self.connection.as_mut() else {
            self.lose_transport("connection missing".to_owned());
            return Err(NetServiceError::Protocol("connection missing".to_owned()));
        };
        if let Err(error) = connection.send_message(&Message::Input(input.clone())) {
            self.lose_transport(format!("sending input failed: {error}"));
            return Err(secure_to_error(error));
        }
        Ok(input)
    }

    /// Read and process server frames until the `timeout` budget is spent,
    /// 64 frames were handled, or the transport is lost.
    ///
    /// A transport loss (EOF, TLS/IO error, failed acknowledgement write) is
    /// reported as `Ok(report)` with `report.disconnected == true` and the
    /// state becomes `Disconnected`; when [`ClientServiceConfig::auto_reconnect`]
    /// is configured the reconnect budget is tried immediately and
    /// `report.reconnected` reports success. Protocol violations (a snapshot
    /// refused by the replica or predictor, a frame for another session, an
    /// unexpected message type) close the transport, move to `Disconnected`
    /// and return `Err`.
    ///
    /// `timeout == Duration::ZERO` returns an empty report without reading.
    /// Otherwise at least one blocking read attempt is made, bounded by the
    /// connector's `SecureConfig::io_timeout`.
    pub fn poll(&mut self, timeout: Duration) -> Result<ClientReport, NetServiceError> {
        let mut report = ClientReport::default();
        match self.state {
            ClientState::Closed => return Err(NetServiceError::Closed),
            ClientState::Connecting | ClientState::Disconnected => return Ok(report),
            ClientState::Joined => {}
        }
        if timeout.is_zero() {
            return Ok(report);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| NetServiceError::Config("poll timeout is too large".to_owned()))?;
        while let Some(connection) = self.connection.as_mut() {
            let received = connection.recv_message();
            match received {
                Ok(Some(message)) => {
                    report.frames += 1;
                    match self.handle_server_message(message, &mut report)? {
                        Handled::Ok => {}
                        Handled::TransportLost(reason) => {
                            self.lose_transport(reason);
                            report.disconnected = true;
                            break;
                        }
                    }
                }
                Ok(None) => {
                    self.lose_transport("server closed the connection".to_owned());
                    report.disconnected = true;
                    break;
                }
                Err(error) if is_timeout_secure(&error) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                Err(error) => {
                    self.lose_transport(format!("transport error: {error}"));
                    report.disconnected = true;
                    break;
                }
            }
            if report.frames >= MAX_FRAMES_PER_POLL as u64 || Instant::now() >= deadline {
                break;
            }
        }
        if report.disconnected {
            self.try_auto_reconnect(&mut report);
        }
        Ok(report)
    }

    /// Explicitly reconnect with the saved connector, credentials, join name
    /// and server address.
    ///
    /// Only valid in [`ClientState::Disconnected`]; returns
    /// [`NetServiceError::Closed`] on a closed client and
    /// [`NetServiceError::Protocol`] while still joined. On success the client
    /// is `Joined` again and `Welcome` plus the first full snapshot of the new
    /// connection have been applied (see the module documentation for the
    /// resumed/new-session rules). On failure the state stays `Disconnected`
    /// and the previous replica/predictor/welcome remain in place, so the call
    /// can be retried.
    pub fn reconnect(&mut self) -> Result<ReconnectReport, NetServiceError> {
        match self.state {
            ClientState::Closed => Err(NetServiceError::Closed),
            ClientState::Connecting | ClientState::Joined => {
                Err(NetServiceError::Protocol("already connected".to_owned()))
            }
            ClientState::Disconnected => self.reconnect_inner(),
        }
    }

    /// Voluntarily disconnect: send `Leave` when joined (best effort), close
    /// the transport and move to [`ClientState::Closed`].
    ///
    /// The server removes the session immediately (no lease). If sending
    /// `Leave` fails the transport error is returned, but the client is closed
    /// regardless; the server then keeps the session under the lease policy
    /// until expiry. Calling `disconnect` on a closed client is a no-op.
    pub fn disconnect(&mut self) -> Result<(), NetServiceError> {
        if self.state == ClientState::Closed {
            return Ok(());
        }
        let mut outcome = Ok(());
        if self.state == ClientState::Joined {
            if let (Some(connection), Some(welcome)) =
                (self.connection.as_mut(), self.welcome.as_ref())
            {
                let leave = Message::Leave(Leave {
                    client: welcome.client,
                    session: welcome.session,
                });
                if let Err(error) = connection.send_message(&leave) {
                    outcome = Err(NetServiceError::Secure(error));
                }
            }
        }
        self.connection = None;
        self.state = ClientState::Closed;
        self.disconnect_info = Some(DisconnectInfo {
            can_reconnect: false,
            reason: "disconnected by client".to_owned(),
        });
        outcome
    }

    /// Drop the transport without sending `Leave`, simulating a network drop.
    ///
    /// From `Joined` the state becomes `Disconnected` with
    /// `can_reconnect = true`; the server keeps the session under its lease
    /// policy so [`ClientService::reconnect`] can resume it. No-op when
    /// already `Disconnected` or `Closed`.
    pub fn drop_transport(&mut self) {
        if self.state == ClientState::Closed {
            return;
        }
        self.connection = None;
        if self.state == ClientState::Joined {
            self.state = ClientState::Disconnected;
            self.disconnect_info = Some(DisconnectInfo {
                can_reconnect: true,
                reason: "transport dropped by client".to_owned(),
            });
        }
    }

    /// Halve the visual correction once toward zero and return the remaining
    /// correction (see [`Predictor::decay_correction`]).
    pub fn decay_correction(&mut self) -> [i64; 3] {
        self.predictor
            .as_mut()
            .map_or([0; 3], Predictor::decay_correction)
    }

    /// Drop the visual correction immediately, snapping the visual centre onto
    /// the predicted centre.
    pub fn clear_correction(&mut self) {
        if let Some(predictor) = self.predictor.as_mut() {
            predictor.clear_correction();
        }
    }

    /// Open the transport, authenticate, send `Hello` + `Join` and wait for
    /// `Welcome` + the first snapshot, installing all state on success.
    fn join_fresh(&mut self) -> Result<(), NetServiceError> {
        let mut connection = self.open_connection()?;
        send_join(&mut connection, &self.join_name)?;
        let deadline = join_deadline(self.config.connect_timeout)?;
        let mut replica = Replica::new();
        let mut predictor: Option<Predictor> = None;
        let mut welcome: Option<Welcome> = None;
        let mut reconcile: Option<ReconcileReport> = None;
        loop {
            if welcome.is_some() && reconcile.is_some() {
                break;
            }
            if Instant::now() >= deadline {
                return Err(NetServiceError::Timeout);
            }
            match connection.recv_message() {
                Ok(Some(message)) => match message {
                    Message::Welcome(issued) => {
                        if welcome.is_some() {
                            return Err(NetServiceError::Protocol(
                                "duplicate welcome during join".to_owned(),
                            ));
                        }
                        replica.apply_welcome(&issued)?;
                        predictor = Some(Predictor::new(&issued, self.prediction)?);
                        welcome = Some(issued);
                    }
                    Message::Snapshot(snapshot) => {
                        replica.apply_snapshot(&snapshot)?;
                        let Some(bound) = predictor.as_mut() else {
                            return Err(NetServiceError::Protocol(
                                "snapshot before welcome".to_owned(),
                            ));
                        };
                        let report = bound.on_snapshot(&snapshot)?;
                        let ack = replica.ack_latest()?;
                        connection
                            .send_message(&Message::Ack(ack))
                            .map_err(secure_to_error)?;
                        reconcile = Some(report);
                    }
                    Message::Reject(reject) => return Err(NetServiceError::Rejected(reject)),
                    other => {
                        return Err(NetServiceError::Protocol(format!(
                            "unexpected message during join: {}",
                            message_name(&other)
                        )));
                    }
                },
                Ok(None) => {
                    return Err(NetServiceError::Protocol(
                        "server closed the connection during join".to_owned(),
                    ));
                }
                Err(error) if is_timeout_secure(&error) => {}
                Err(error) => return Err(secure_to_error(error)),
            }
        }
        self.connection = Some(connection);
        self.replica = replica;
        self.predictor = predictor;
        self.welcome = welcome;
        self.last_reconcile = reconcile;
        self.state = ClientState::Joined;
        self.disconnect_info = None;
        Ok(())
    }

    /// Open, authenticate and join a new transport, preserving (or rebinding)
    /// replica and predictor according to the `Welcome` the server issues.
    fn reconnect_inner(&mut self) -> Result<ReconnectReport, NetServiceError> {
        if self.state == ClientState::Closed {
            return Err(NetServiceError::Closed);
        }
        let mut connection = self.open_connection()?;
        send_join(&mut connection, &self.join_name)?;
        let deadline = join_deadline(self.config.connect_timeout)?;
        let old_welcome = self.welcome.clone();
        let mut replica = self.replica.clone();
        let mut predictor = self.predictor.clone();
        let mut welcome: Option<Welcome> = None;
        let mut resumed = false;
        let mut reconcile: Option<ReconcileReport> = None;
        let mut snapshot_applied = false;
        loop {
            if welcome.is_some() && snapshot_applied {
                break;
            }
            if Instant::now() >= deadline {
                return Err(NetServiceError::Timeout);
            }
            match connection.recv_message() {
                Ok(Some(message)) => match message {
                    Message::Welcome(issued) => {
                        if welcome.is_some() {
                            return Err(NetServiceError::Protocol(
                                "duplicate welcome during reconnect".to_owned(),
                            ));
                        }
                        replica.apply_welcome(&issued)?;
                        let same_session = old_welcome.as_ref().is_some_and(|old| {
                            old.client == issued.client
                                && old.session == issued.session
                                && old.body == issued.body
                        });
                        if !same_session || predictor.is_none() {
                            predictor = Some(Predictor::new(&issued, self.prediction)?);
                        }
                        resumed = same_session;
                        welcome = Some(issued);
                    }
                    Message::Snapshot(snapshot) => {
                        replica.apply_snapshot(&snapshot)?;
                        let Some(bound) = predictor.as_mut() else {
                            return Err(NetServiceError::Protocol(
                                "snapshot before welcome".to_owned(),
                            ));
                        };
                        let report = bound.on_snapshot(&snapshot)?;
                        let ack = replica.ack_latest()?;
                        connection
                            .send_message(&Message::Ack(ack))
                            .map_err(secure_to_error)?;
                        reconcile = Some(report);
                        snapshot_applied = true;
                    }
                    Message::Reject(reject) => return Err(NetServiceError::Rejected(reject)),
                    other => {
                        return Err(NetServiceError::Protocol(format!(
                            "unexpected message during reconnect: {}",
                            message_name(&other)
                        )));
                    }
                },
                Ok(None) => {
                    return Err(NetServiceError::Protocol(
                        "server closed the connection during reconnect".to_owned(),
                    ));
                }
                Err(error) if is_timeout_secure(&error) => {}
                Err(error) => return Err(secure_to_error(error)),
            }
        }
        let Some(welcome) = welcome else {
            return Err(NetServiceError::Protocol(
                "reconnect finished without a welcome".to_owned(),
            ));
        };
        let snapshot_tick = replica.tick();
        self.connection = Some(connection);
        self.replica = replica;
        self.predictor = predictor;
        self.welcome = Some(welcome.clone());
        self.last_reconcile = reconcile.clone();
        self.state = ClientState::Joined;
        self.disconnect_info = None;
        self.reconnect_count += 1;
        Ok(ReconnectReport {
            welcome,
            resumed,
            snapshot_tick,
            reconcile,
        })
    }

    /// Open the TCP/TLS connection and authenticate with the saved
    /// credentials.
    fn open_connection(&self) -> Result<SecureConnection, NetServiceError> {
        let credentials = self.credentials.credentials();
        self.connector
            .connect_with(
                self.server_addr,
                &self.config.server_name,
                credentials,
                self.config.connect_timeout,
            )
            .map_err(secure_to_error)
    }

    /// Mark the transport as lost and record why. The [`SecureConnection`] is
    /// dropped (best-effort TLS close).
    fn lose_transport(&mut self, reason: String) {
        self.connection = None;
        self.state = ClientState::Disconnected;
        self.disconnect_info = Some(DisconnectInfo {
            can_reconnect: true,
            reason,
        });
    }

    /// Run the configured automatic reconnect budget after a disconnect.
    fn try_auto_reconnect(&mut self, report: &mut ClientReport) {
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

    /// Handle one message received on the live connection.
    fn handle_server_message(
        &mut self,
        message: Message,
        report: &mut ClientReport,
    ) -> Result<Handled, NetServiceError> {
        match message {
            Message::Snapshot(snapshot) => self.apply_snapshot(snapshot, report),
            Message::CommandAck(ack) => {
                if Some(ack.client) != self.replica.client()
                    || Some(ack.session) != self.replica.session()
                {
                    let reason = format!(
                        "command ack for {} {} does not match the bound session",
                        ack.client, ack.session
                    );
                    self.fail_protocol(reason.clone());
                    return Err(NetServiceError::Protocol(reason));
                }
                report.command_acks += 1;
                self.last_command_ack = Some(ack);
                Ok(Handled::Ok)
            }
            Message::Reject(reject) => {
                report.rejects += 1;
                self.last_reject = Some(reject);
                Ok(Handled::Ok)
            }
            Message::Welcome(welcome) => {
                if Some(&welcome) == self.welcome.as_ref() {
                    Ok(Handled::Ok)
                } else {
                    let reason = "unexpected welcome on an established connection".to_owned();
                    self.fail_protocol(reason.clone());
                    Err(NetServiceError::Protocol(reason))
                }
            }
            other => {
                let reason = format!("unexpected server message: {}", message_name(&other));
                self.fail_protocol(reason.clone());
                Err(NetServiceError::Protocol(reason))
            }
        }
    }

    /// Apply one snapshot to replica and predictor, send the `Ack`, and record
    /// the reconciliation report.
    fn apply_snapshot(
        &mut self,
        snapshot: Snapshot,
        report: &mut ClientReport,
    ) -> Result<Handled, NetServiceError> {
        if let Err(error) = self.replica.apply_snapshot(&snapshot) {
            self.fail_protocol(format!("replica refused snapshot: {error}"));
            return Err(NetServiceError::Replica(error));
        }
        let Some(predictor) = self.predictor.as_mut() else {
            let reason = "snapshot before welcome".to_owned();
            self.fail_protocol(reason.clone());
            return Err(NetServiceError::Protocol(reason));
        };
        let reconcile = match predictor.on_snapshot(&snapshot) {
            Ok(reconcile) => reconcile,
            Err(error) => {
                self.fail_protocol(format!("predictor refused snapshot: {error}"));
                return Err(NetServiceError::Predict(error));
            }
        };
        let ack = match self.replica.ack_latest() {
            Ok(ack) => ack,
            Err(error) => {
                self.fail_protocol(format!("cannot build ack: {error}"));
                return Err(NetServiceError::Replica(error));
            }
        };
        report.snapshots += 1;
        report.reconcile = Some(reconcile.clone());
        self.last_reconcile = Some(reconcile);
        let Some(connection) = self.connection.as_mut() else {
            return Ok(Handled::TransportLost("connection missing".to_owned()));
        };
        if let Err(error) = connection.send_message(&Message::Ack(ack)) {
            return Ok(Handled::TransportLost(format!(
                "sending ack failed: {error}"
            )));
        }
        report.acks_sent += 1;
        Ok(Handled::Ok)
    }

    /// Close the transport after a protocol violation, leaving the client
    /// disconnected but rechargeable.
    fn fail_protocol(&mut self, reason: String) {
        self.lose_transport(reason);
    }
}

/// Validate the join display name against the link bound before connecting.
fn validate_join_name(join_name: &str) -> Result<(), NetServiceError> {
    if join_name.len() > MAX_NAME_BYTES {
        return Err(NetServiceError::Config(format!(
            "join_name is {} bytes, limit is {MAX_NAME_BYTES}",
            join_name.len()
        )));
    }
    Ok(())
}

/// Resolve the prediction configuration: explicit value or derived from the
/// default link server configuration.
fn resolve_prediction(config: &ClientServiceConfig) -> Result<PredictionConfig, NetServiceError> {
    match config.prediction {
        Some(prediction) => {
            prediction.validate()?;
            Ok(prediction)
        }
        None => Ok(PredictionConfig::from_server_config(
            &ServerConfig::default(),
        )?),
    }
}

/// Deadline for one join or reconnect exchange.
fn join_deadline(budget: Duration) -> Result<Instant, NetServiceError> {
    Instant::now()
        .checked_add(budget)
        .ok_or_else(|| NetServiceError::Config("connect_timeout is too large".to_owned()))
}

/// Send the greeting and join request for `join_name`.
fn send_join(connection: &mut SecureConnection, join_name: &str) -> Result<(), NetServiceError> {
    connection
        .send_message(&Message::Hello(Hello {
            name: join_name.to_owned(),
        }))
        .map_err(secure_to_error)?;
    connection
        .send_message(&Message::Join(Join {
            client: ClientId::NONE,
            name: join_name.to_owned(),
        }))
        .map_err(secure_to_error)?;
    Ok(())
}

/// Map a secure-layer error of a connect/reconnect exchange into the service
/// error type: rejected credentials become [`NetServiceError::Auth`], socket
/// timeouts become [`NetServiceError::Timeout`], everything else stays
/// wrapped.
fn secure_to_error(error: SecureError) -> NetServiceError {
    match error {
        SecureError::AuthFailed => {
            NetServiceError::Auth("server rejected the credentials".to_owned())
        }
        SecureError::Io(inner) if is_timeout_io(&inner) => NetServiceError::Timeout,
        other => NetServiceError::Secure(other),
    }
}

/// Short name of a link message for protocol error strings.
fn message_name(message: &Message) -> &'static str {
    match message {
        Message::Hello(_) => "hello",
        Message::Join(_) => "join",
        Message::Welcome(_) => "welcome",
        Message::Input(_) => "input",
        Message::Snapshot(_) => "snapshot",
        Message::Ack(_) => "ack",
        Message::CommandAck(_) => "command_ack",
        Message::Reject(_) => "reject",
        Message::Leave(_) => "leave",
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
