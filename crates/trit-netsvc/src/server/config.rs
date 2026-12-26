//! Server-service constants, `ServerServiceConfig` and the public report records.
//!
//! Split out of `server.rs` in round 107; same code, own module.

use super::*;

/// Default number of authority ticks a disconnected session is retained
/// (`lease_ticks`).
pub const DEFAULT_LEASE_TICKS: u64 = 300;

/// Default maximum number of authenticated connections tracked by the service
/// (`max_connections`).
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;

/// Default number of queued outbound link messages per connection before the
/// connection is closed for backpressure (`outbox_capacity`).
pub const DEFAULT_OUTBOX_CAPACITY: usize = 64;

/// Default wall-clock interval between scheduled authority ticks: the
/// `trit-link` default fixed step (`1_000_000_000 / 60` ns).
pub const DEFAULT_TICK_INTERVAL: Duration = Duration::from_nanos(DEFAULT_DT_NS);

/// Capacity of the shared event channel between workers and the service.
pub(super) const EVENT_QUEUE_CAPACITY: usize = 1024;

/// Upper bound of scheduled ticks one `poll` call catches up after a pause.
pub(super) const MAX_CATCH_UP_TICKS: u64 = 16;

/// Static configuration of [`ServerService`].
///
/// Validate with [`ServerServiceConfig::validate`]; [`ServerService::new`]
/// performs the same checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerServiceConfig {
    /// Number of authority ticks a session is retained after its connection is
    /// lost so the same authenticated identity can reconnect and resume it.
    ///
    /// `0` disables leases: a lost joined connection calls `leave`
    /// immediately. For `n > 0` the lease expires after the first authority
    /// tick `T >= disconnected_at_tick + n` (see [`LeaseRecord`]). The
    /// default is [`DEFAULT_LEASE_TICKS`] (300, i.e. five seconds at 60 Hz).
    pub lease_ticks: u64,
    /// Maximum number of authenticated connections (joined or not) tracked at
    /// once. Additional connections that complete TLS and authentication are
    /// closed immediately and counted in
    /// [`ServiceReport::connections_rejected`].
    pub max_connections: usize,
    /// Wall-clock interval between scheduled authority ticks driven by
    /// [`ServerService::poll`] and [`ServerService::run`].
    ///
    /// [`ServerService::step_once`] ignores the schedule and re-anchors it.
    /// Defaults to [`DEFAULT_TICK_INTERVAL`] (the 60 Hz `trit-link` step).
    pub tick_interval: Duration,
    /// Maximum number of outbound link messages queued for one connection's
    /// worker. When the queue is full the connection is closed (applying the
    /// lease policy if it had joined) and counted in
    /// [`ServiceReport::backpressure_disconnects`].
    pub outbox_capacity: usize,
}

impl Default for ServerServiceConfig {
    fn default() -> Self {
        Self {
            lease_ticks: DEFAULT_LEASE_TICKS,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            tick_interval: DEFAULT_TICK_INTERVAL,
            outbox_capacity: DEFAULT_OUTBOX_CAPACITY,
        }
    }
}

impl ServerServiceConfig {
    /// Check the configuration.
    ///
    /// Rejects `max_connections == 0`, `outbox_capacity == 0`, a zero
    /// `tick_interval` and a `tick_interval` too large for `Instant`
    /// arithmetic. `lease_ticks` may be zero (leases disabled).
    pub fn validate(&self) -> Result<(), NetServiceError> {
        if self.max_connections == 0 {
            return Err(NetServiceError::Config(
                "max_connections must be non-zero".to_owned(),
            ));
        }
        if self.outbox_capacity == 0 {
            return Err(NetServiceError::Config(
                "outbox_capacity must be non-zero".to_owned(),
            ));
        }
        if self.tick_interval.is_zero() {
            return Err(NetServiceError::Config(
                "tick_interval must be non-zero".to_owned(),
            ));
        }
        if Instant::now().checked_add(self.tick_interval).is_none() {
            return Err(NetServiceError::Config(
                "tick_interval is too large".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Activity report returned by one [`ServerService::poll`] or
/// [`ServerService::step_once`] call.
///
/// Every field counts what happened during that call only; cumulative totals
/// are available from [`ServerService::stats`] as [`ServiceStats`]. All
/// counters saturate at `u64::MAX` in the cumulative totals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServiceReport {
    /// Connections that completed TLS and authentication and were delivered to
    /// the service (including connections rejected for capacity).
    pub accepted: u64,
    /// `accept` failures: TLS handshake failures, rejected credentials,
    /// authentication protocol errors, rate-limit rejections and accept I/O
    /// errors. Such failures never stop the listener.
    pub auth_failures: u64,
    /// Valid `Hello` frames received.
    pub handshakes: u64,
    /// Fresh sessions created by `Join`.
    pub joins: u64,
    /// Sessions resumed by an authenticated reconnect (from a lease or by
    /// taking over a still-online session of the same identity).
    pub reconnects: u64,
    /// `Input` frames from joined connections that passed the session binding
    /// check and were forwarded to the authority (accepted or rejected).
    pub inputs: u64,
    /// `Ack` frames from joined connections that passed the session binding
    /// check and were forwarded to the authority.
    pub acks: u64,
    /// `Reject` messages queued to clients.
    pub rejects: u64,
    /// `CommandAck` messages queued to clients from tick reports.
    pub command_acks: u64,
    /// `Snapshot` messages queued to online clients.
    pub snapshots_sent: u64,
    /// Authority ticks performed.
    pub ticks: u64,
    /// Tracked connections that were closed (peer EOF, TLS/framing/IO error,
    /// write failure, takeover, leave, backpressure or explicit close).
    pub disconnected: u64,
    /// Leases created because a joined connection was lost while
    /// `lease_ticks > 0`.
    pub leases_created: u64,
    /// Leases that expired on a tick and caused the session to be left.
    pub leases_expired: u64,
    /// Sessions left immediately without a lease (`Leave`, `Input` with
    /// `Action::Disconnect`, or disconnect with `lease_ticks == 0`).
    pub leaves: u64,
    /// Connections terminated by a worker-reported link framing, TLS or I/O
    /// error (including oversized frames and failed outbound writes).
    pub connection_errors: u64,
    /// Connections closed because their outbound message queue was full.
    pub backpressure_disconnects: u64,
    /// Connections closed immediately because `max_connections` was reached.
    pub connections_rejected: u64,
}

/// Cumulative service statistics, returned by [`ServerService::run`] and
/// [`ServerService::shutdown`] and available from [`ServerService::stats`].
///
/// Fields have the same meaning as in [`ServiceReport`]; [`ServiceStats::record`]
/// adds one report into the totals (saturating at `u64::MAX`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServiceStats {
    /// See [`ServiceReport::accepted`].
    pub accepted: u64,
    /// See [`ServiceReport::auth_failures`].
    pub auth_failures: u64,
    /// See [`ServiceReport::handshakes`].
    pub handshakes: u64,
    /// See [`ServiceReport::joins`].
    pub joins: u64,
    /// See [`ServiceReport::reconnects`].
    pub reconnects: u64,
    /// See [`ServiceReport::inputs`].
    pub inputs: u64,
    /// See [`ServiceReport::acks`].
    pub acks: u64,
    /// See [`ServiceReport::rejects`].
    pub rejects: u64,
    /// See [`ServiceReport::command_acks`].
    pub command_acks: u64,
    /// See [`ServiceReport::snapshots_sent`].
    pub snapshots_sent: u64,
    /// See [`ServiceReport::ticks`].
    pub ticks: u64,
    /// See [`ServiceReport::disconnected`].
    pub disconnected: u64,
    /// See [`ServiceReport::leases_created`].
    pub leases_created: u64,
    /// See [`ServiceReport::leases_expired`].
    pub leases_expired: u64,
    /// See [`ServiceReport::leaves`].
    pub leaves: u64,
    /// See [`ServiceReport::connection_errors`].
    pub connection_errors: u64,
    /// See [`ServiceReport::backpressure_disconnects`].
    pub backpressure_disconnects: u64,
    /// See [`ServiceReport::connections_rejected`].
    pub connections_rejected: u64,
}

impl ServiceStats {
    /// Add one activity report into these cumulative totals (saturating).
    pub fn record(&mut self, report: &ServiceReport) {
        self.accepted = self.accepted.saturating_add(report.accepted);
        self.auth_failures = self.auth_failures.saturating_add(report.auth_failures);
        self.handshakes = self.handshakes.saturating_add(report.handshakes);
        self.joins = self.joins.saturating_add(report.joins);
        self.reconnects = self.reconnects.saturating_add(report.reconnects);
        self.inputs = self.inputs.saturating_add(report.inputs);
        self.acks = self.acks.saturating_add(report.acks);
        self.rejects = self.rejects.saturating_add(report.rejects);
        self.command_acks = self.command_acks.saturating_add(report.command_acks);
        self.snapshots_sent = self.snapshots_sent.saturating_add(report.snapshots_sent);
        self.ticks = self.ticks.saturating_add(report.ticks);
        self.disconnected = self.disconnected.saturating_add(report.disconnected);
        self.leases_created = self.leases_created.saturating_add(report.leases_created);
        self.leases_expired = self.leases_expired.saturating_add(report.leases_expired);
        self.leaves = self.leaves.saturating_add(report.leaves);
        self.connection_errors = self
            .connection_errors
            .saturating_add(report.connection_errors);
        self.backpressure_disconnects = self
            .backpressure_disconnects
            .saturating_add(report.backpressure_disconnects);
        self.connections_rejected = self
            .connections_rejected
            .saturating_add(report.connections_rejected);
    }
}

/// Snapshot of one session known to the service, online or leased.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientInfo {
    /// Server-assigned client id.
    pub client: ClientId,
    /// Session token of the session.
    pub session: SessionToken,
    /// World body id of the session.
    pub body: u64,
    /// Authenticated identity (secure-layer username) owning the session.
    pub identity: String,
    /// Display name the session joined with.
    pub name: String,
    /// Whether a live connection currently owns the session.
    pub connected: bool,
    /// Lease record when the session is waiting for a reconnect
    /// (`connected == false`).
    pub lease: Option<LeaseRecord>,
}
