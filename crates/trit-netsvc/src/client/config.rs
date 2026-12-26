//! Client-service constants, auth modes, auto-reconnect config and report records.
//!
//! Split out of `client.rs` in round 107; same code, own module.

use super::*;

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

    pub(super) fn credentials(&self) -> ClientCredentials<'_> {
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
pub(super) enum Handled {
    /// Message processed; keep polling within the budget.
    Ok,
    /// Sending an acknowledgement failed; the transport is gone.
    TransportLost(String),
}
