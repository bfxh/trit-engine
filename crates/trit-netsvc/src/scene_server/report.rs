//! Report / stats / lease / client-info records returned by the scene server.
//!
//! Split out of `scene_server.rs` in round 107; same code, own module.

use super::*;

/// Activity report returned by one [`SceneServerService::poll`] or
/// [`SceneServerService::step_once`] call.
///
/// Every field counts what happened during that call only; cumulative totals
/// are available from [`SceneServerService::stats`] as [`SceneServiceStats`].
/// All counters saturate at `u64::MAX` in the cumulative totals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneServiceReport {
    /// Connections that completed TLS and authentication and were delivered
    /// to the service (including connections rejected for capacity).
    pub accepted: u64,
    /// Accept failures: TLS handshake failures, rejected credentials,
    /// authentication protocol errors, rate-limit rejections and accept I/O
    /// errors. Such failures never stop the listener and never count as joins.
    pub auth_failures: u64,
    /// Fresh sessions created by `Join`.
    pub joins: u64,
    /// Sessions resumed by an authenticated reconnect (from a lease or by
    /// taking over a still-online session of the same identity).
    pub reconnects: u64,
    /// `Input` frames that passed the session-binding check and reached the
    /// input handling path (including stale-sequence and handler rejections).
    pub inputs: u64,
    /// `CommandAck` messages queued to clients (accepted or rejected by the
    /// handler).
    pub command_acks: u64,
    /// `Reject` messages queued to clients.
    pub rejects: u64,
    /// Successful runtime steps performed.
    pub ticks: u64,
    /// Runtime steps that failed (schedule/system/clock error, rollback) and
    /// were skipped without advancing the runtime.
    pub tick_failures: u64,
    /// `Snapshot` messages queued to online clients (tick broadcasts, join /
    /// resume snapshots and `RequestFull` replies).
    pub snapshots_sent: u64,
    /// Queued snapshots encoded as full snapshots.
    pub snapshot_full: u64,
    /// Queued snapshots encoded as deltas.
    pub snapshot_delta: u64,
    /// Session-bound `Ack` frames processed (including ignored duplicate,
    /// older or future acks).
    pub acks: u64,
    /// `RequestFull` frames processed.
    pub request_full: u64,
    /// Tracked connections closed (peer EOF, TLS/IO/write error, bad frame,
    /// takeover, leave, backpressure or explicit close).
    pub disconnected: u64,
    /// Leases created because a joined connection was lost while
    /// `lease_ticks > 0`.
    pub leases_created: u64,
    /// Leases that expired and removed their session.
    pub leases_expired: u64,
    /// Sessions removed immediately without a lease (`Leave`, disconnect with
    /// `lease_ticks == 0`).
    pub leaves: u64,
    /// Inputs whose handler returned an error.
    pub handler_failures: u64,
    /// Connections terminated by a malformed carrier envelope or scene frame.
    pub bad_frames: u64,
    /// Connections terminated by a worker-reported TLS, I/O or write error.
    pub connection_errors: u64,
    /// Connections closed because their outbound queue was full.
    pub backpressure_disconnects: u64,
    /// Connections closed immediately because `max_connections` was reached.
    pub connections_rejected: u64,
    /// Internal non-fatal service errors: failed runtime steps, replication
    /// snapshot build failures, snapshot encode failures and join snapshot
    /// failures. Handler failures and malformed peer frames are counted in
    /// their own fields instead.
    pub errors: u64,
    /// Inputs refused by the configured [`SceneInputValidator`] (answered with
    /// `Reject { code: PolicyRejected }`; handler not called).
    pub policy_rejects: u64,
    /// Snapshot broadcasts skipped because the client's bandwidth bucket did
    /// not hold enough tokens.
    pub snapshots_throttled: u64,
    /// Encoded snapshot bytes actually charged against bandwidth budgets.
    pub bandwidth_bytes_sent: u64,
    /// Snapshot bytes that would have been sent but were throttled.
    pub bandwidth_bytes_throttled: u64,
    /// Whether a UDP data plane is configured on this service.
    pub udp_enabled: bool,
    /// UDP datagrams sent by the data plane during this call.
    pub udp_packets_sent: u64,
    /// Valid UDP datagrams received by the data plane during this call.
    pub udp_packets_received: u64,
    /// Reliable messages sent through the UDP data plane during this call.
    pub udp_messages_sent: u64,
    /// Reliable messages received through the UDP data plane during this call.
    pub udp_messages_received: u64,
    /// UDP data-plane fallbacks to TLS during this call.
    pub udp_fallbacks: u64,
}

/// Cumulative service statistics, returned by [`SceneServerService::run`] and
/// [`SceneServerService::shutdown`] and available from
/// [`SceneServerService::stats`].
///
/// Fields have the same meaning as in [`SceneServiceReport`];
/// [`SceneServiceStats::record`] adds one report into the totals (saturating
/// at `u64::MAX`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneServiceStats {
    /// See [`SceneServiceReport::accepted`].
    pub accepted: u64,
    /// See [`SceneServiceReport::auth_failures`].
    pub auth_failures: u64,
    /// See [`SceneServiceReport::joins`].
    pub joins: u64,
    /// See [`SceneServiceReport::reconnects`].
    pub reconnects: u64,
    /// See [`SceneServiceReport::inputs`].
    pub inputs: u64,
    /// See [`SceneServiceReport::command_acks`].
    pub command_acks: u64,
    /// See [`SceneServiceReport::rejects`].
    pub rejects: u64,
    /// See [`SceneServiceReport::ticks`].
    pub ticks: u64,
    /// See [`SceneServiceReport::tick_failures`].
    pub tick_failures: u64,
    /// See [`SceneServiceReport::snapshots_sent`].
    pub snapshots_sent: u64,
    /// See [`SceneServiceReport::snapshot_full`].
    pub snapshot_full: u64,
    /// See [`SceneServiceReport::snapshot_delta`].
    pub snapshot_delta: u64,
    /// See [`SceneServiceReport::acks`].
    pub acks: u64,
    /// See [`SceneServiceReport::request_full`].
    pub request_full: u64,
    /// See [`SceneServiceReport::disconnected`].
    pub disconnected: u64,
    /// See [`SceneServiceReport::leases_created`].
    pub leases_created: u64,
    /// See [`SceneServiceReport::leases_expired`].
    pub leases_expired: u64,
    /// See [`SceneServiceReport::leaves`].
    pub leaves: u64,
    /// See [`SceneServiceReport::handler_failures`].
    pub handler_failures: u64,
    /// See [`SceneServiceReport::bad_frames`].
    pub bad_frames: u64,
    /// See [`SceneServiceReport::connection_errors`].
    pub connection_errors: u64,
    /// See [`SceneServiceReport::backpressure_disconnects`].
    pub backpressure_disconnects: u64,
    /// See [`SceneServiceReport::connections_rejected`].
    pub connections_rejected: u64,
    /// See [`SceneServiceReport::errors`].
    pub errors: u64,
    /// See [`SceneServiceReport::policy_rejects`].
    pub policy_rejects: u64,
    /// See [`SceneServiceReport::snapshots_throttled`].
    pub snapshots_throttled: u64,
    /// See [`SceneServiceReport::bandwidth_bytes_sent`].
    pub bandwidth_bytes_sent: u64,
    /// See [`SceneServiceReport::bandwidth_bytes_throttled`].
    pub bandwidth_bytes_throttled: u64,
    /// Whether a UDP data plane is configured on this service.
    pub udp_enabled: bool,
    /// See [`SceneServiceReport::udp_packets_sent`].
    pub udp_packets_sent: u64,
    /// See [`SceneServiceReport::udp_packets_received`].
    pub udp_packets_received: u64,
    /// See [`SceneServiceReport::udp_messages_sent`].
    pub udp_messages_sent: u64,
    /// See [`SceneServiceReport::udp_messages_received`].
    pub udp_messages_received: u64,
    /// See [`SceneServiceReport::udp_fallbacks`].
    pub udp_fallbacks: u64,
}

impl SceneServiceStats {
    /// Adds one activity report into these cumulative totals (saturating).
    pub fn record(&mut self, report: &SceneServiceReport) {
        self.accepted = self.accepted.saturating_add(report.accepted);
        self.auth_failures = self.auth_failures.saturating_add(report.auth_failures);
        self.joins = self.joins.saturating_add(report.joins);
        self.reconnects = self.reconnects.saturating_add(report.reconnects);
        self.inputs = self.inputs.saturating_add(report.inputs);
        self.command_acks = self.command_acks.saturating_add(report.command_acks);
        self.rejects = self.rejects.saturating_add(report.rejects);
        self.ticks = self.ticks.saturating_add(report.ticks);
        self.tick_failures = self.tick_failures.saturating_add(report.tick_failures);
        self.snapshots_sent = self.snapshots_sent.saturating_add(report.snapshots_sent);
        self.snapshot_full = self.snapshot_full.saturating_add(report.snapshot_full);
        self.snapshot_delta = self.snapshot_delta.saturating_add(report.snapshot_delta);
        self.acks = self.acks.saturating_add(report.acks);
        self.request_full = self.request_full.saturating_add(report.request_full);
        self.disconnected = self.disconnected.saturating_add(report.disconnected);
        self.leases_created = self.leases_created.saturating_add(report.leases_created);
        self.leases_expired = self.leases_expired.saturating_add(report.leases_expired);
        self.leaves = self.leaves.saturating_add(report.leaves);
        self.handler_failures = self
            .handler_failures
            .saturating_add(report.handler_failures);
        self.bad_frames = self.bad_frames.saturating_add(report.bad_frames);
        self.connection_errors = self
            .connection_errors
            .saturating_add(report.connection_errors);
        self.backpressure_disconnects = self
            .backpressure_disconnects
            .saturating_add(report.backpressure_disconnects);
        self.connections_rejected = self
            .connections_rejected
            .saturating_add(report.connections_rejected);
        self.errors = self.errors.saturating_add(report.errors);
        self.policy_rejects = self.policy_rejects.saturating_add(report.policy_rejects);
        self.snapshots_throttled = self
            .snapshots_throttled
            .saturating_add(report.snapshots_throttled);
        self.bandwidth_bytes_sent = self
            .bandwidth_bytes_sent
            .saturating_add(report.bandwidth_bytes_sent);
        self.bandwidth_bytes_throttled = self
            .bandwidth_bytes_throttled
            .saturating_add(report.bandwidth_bytes_throttled);
        self.udp_enabled |= report.udp_enabled;
        self.udp_packets_sent = self
            .udp_packets_sent
            .saturating_add(report.udp_packets_sent);
        self.udp_packets_received = self
            .udp_packets_received
            .saturating_add(report.udp_packets_received);
        self.udp_messages_sent = self
            .udp_messages_sent
            .saturating_add(report.udp_messages_sent);
        self.udp_messages_received = self
            .udp_messages_received
            .saturating_add(report.udp_messages_received);
        self.udp_fallbacks = self.udp_fallbacks.saturating_add(report.udp_fallbacks);
    }
}

/// A retained scene session waiting for its owner to reconnect.
///
/// Lease records are immutable snapshots produced by
/// [`SceneServerService::lease`] / [`SceneServerService::leases`] and
/// [`SceneServerService::clients`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneLeaseRecord {
    /// Authenticated identity (secure-layer username) that owns the session.
    pub identity: String,
    /// Server-assigned client id of the retained session.
    pub client: SceneClientId,
    /// Session token of the retained session (same as before the disconnect).
    pub session: SceneSessionToken,
    /// Display name the session originally joined with.
    pub name: String,
    /// Runtime tick at the moment the disconnect was processed.
    pub disconnected_at_tick: u64,
    /// Runtime tick at which the lease expires
    /// (`disconnected_at_tick + lease_ticks`, saturating).
    pub expires_at_tick: u64,
}

impl SceneLeaseRecord {
    /// Whether the lease has expired at runtime tick `tick`
    /// (`tick >= expires_at_tick`).
    #[must_use]
    pub fn is_expired(&self, tick: u64) -> bool {
        tick >= self.expires_at_tick
    }

    /// Runtime ticks remaining before expiry at `tick` (saturating, `0` once
    /// expired).
    #[must_use]
    pub fn remaining_ticks(&self, tick: u64) -> u64 {
        self.expires_at_tick.saturating_sub(tick)
    }
}

/// Snapshot of one scene session known to the service, online or leased.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneClientInfo {
    /// Server-assigned client id.
    pub client: SceneClientId,
    /// Session token of the session.
    pub session: SceneSessionToken,
    /// Authenticated identity (secure-layer username) owning the session.
    pub identity: String,
    /// Display name the session joined with.
    pub name: String,
    /// Whether a live connection currently owns the session.
    pub connected: bool,
    /// Highest input sequence accepted for this session (`0` if none).
    pub last_input_seq: u64,
    /// Highest snapshot tick acknowledged by the client, if any.
    pub acked_tick: Option<u64>,
    /// Highest snapshot tick ever queued for this client's connection.
    pub last_sent_tick: u64,
    /// Whether the next snapshot is forced to full until a valid ack.
    pub force_full: bool,
    /// Lease record when the session is waiting for a reconnect
    /// (`connected == false`).
    pub lease: Option<SceneLeaseRecord>,
}
