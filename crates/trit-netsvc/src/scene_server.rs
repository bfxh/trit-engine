//! Authoritative scene server service: a runnable TCP/TLS loop over
//! [`trit_scene_runtime::SceneRuntime`], the scene protocol
//! ([`crate::scene_wire`] / [`crate::scene_protocol`]), `trit-netcode` delta
//! snapshots and session leases.
//!
//! # Threading and blocking model
//!
//! The threading model mirrors the link [`crate::ServerService`]:
//!
//! * **Accept thread** (`trit-netsvc-scene-accept`): loops on blocking
//!   [`SecureServer::accept`], which performs the TLS handshake (including
//!   mandatory mutual-TLS client-certificate verification when the listener
//!   was built with an mTLS constructor) and the PSK/password authentication
//!   exchange. Failed accepts are counted in
//!   [`SceneServiceReport::auth_failures`] and never stop the listener.
//! * **Connection worker thread** (`trit-netsvc-scene-conn-<id>`), one per
//!   accepted connection: owns the [`SecureConnection`], drains queued
//!   outbound scene frames (wrapping them in carrier envelopes), reads carrier
//!   envelopes through [`SceneCarrierReader`], decodes client messages and
//!   forwards them plus termination events to the service over a bounded
//!   channel. A socket read timeout in the middle of a carrier frame is
//!   normal; a malformed envelope or scene frame closes only that connection.
//! * **Service thread** (the caller's thread): owns the [`SceneRuntime`], the
//!   handler, the connection/session/lease tables, the snapshot history and
//!   the statistics. It never touches sockets directly. Because the runtime
//!   (and its `Schedule` with boxed systems) stays on this thread, the runtime
//!   and systems do not need to be `Send`.
//!
//! # Driving the loop
//!
//! Time and ticks are driven explicitly by the caller:
//!
//! * [`SceneServerService::poll`] with a wait budget: drains queued events,
//!   performs every scheduled tick that is due (`Instant::now() >=
//!   next_tick`), and returns as soon as any activity happened or the budget
//!   elapsed.
//! * [`SceneServerService::step_once`]: non-blocking pump of all queued events
//!   followed by exactly one runtime step, replication snapshot broadcast and
//!   lease expiry, then re-anchors the tick schedule to `now +
//!   tick_interval_ns`. Deterministic driver for tests and fixed-step callers.
//! * [`SceneServerService::run`] with an `&AtomicBool` shutdown flag: loops on
//!   `poll` in slices of `min(tick_interval, 10 ms)` (at least 1 ms) until the
//!   flag is set, then shuts down and returns the cumulative statistics.
//!
//! Scheduled ticks are spaced by [`SceneServerConfig::tick_interval_ns`]
//! (default [`DEFAULT_SCENE_TICK_INTERVAL_NS`] = `16_666_666` ns, the 60 Hz
//! netcode fixed step). The wall-clock interval is independent of
//! `SceneRuntime::fixed_dt_ns` — the runtime always steps by its own fixed
//! step — so real-time services should set `tick_interval_ns` equal to the
//! runtime's `fixed_dt_ns` (and to the clients' prediction `fixed_dt_ns`),
//! while deterministic tests may set a very large interval (for example one
//! hour) and drive ticks with [`SceneServerService::step_once`]. A single
//! `poll` call catches up at most 16 overdue ticks and then re-anchors.
//!
//! # Protocol flow, session binding and input handling
//!
//! After `trit-secure` authenticated the connection, its identity is
//! `SecureConnection::peer_identity()` (the authenticated PSK or password
//! username; mTLS listeners also verified the client certificate). Every
//! decoded client frame carries the session token of the sending connection
//! for `Input`, `Ack`, `RequestFull` and `Leave`:
//!
//! * `Join { name }` → the display name is bounded to
//!   [`crate::scene_wire::MAX_SCENE_NAME_BYTES`] bytes. A `Join` on a
//!   connection that already joined is refused with
//!   [`SceneRejectCode::UnexpectedMessage`]. Otherwise the authenticated
//!   identity's live session (online on another connection or retained as a
//!   lease) is resumed, or a fresh session is created unless
//!   `max_clients` sessions exist ([`SceneRejectCode::ServerFull`]). The
//!   server answers with `Welcome` followed immediately by a **full** snapshot
//!   of the latest replication snapshot (or of the current scene at the
//!   current tick, pushed into the history as baseline, when no tick has run
//!   yet). On a fresh join `last_input_seq = 0`, `acked_tick = None` and
//!   `force_full = true`; the connection outbox is always fresh (per
//!   connection).
//! * `Input { seq, payload }` → requires a joined connection whose wire
//!   session token equals the connection's bound session and whose session
//!   entry is still online on this connection; otherwise
//!   [`SceneRejectCode::UnexpectedMessage`] (not joined) or
//!   [`SceneRejectCode::BadSession`] (wrong token / stale binding) is sent and
//!   nothing reaches the handler. Sequence policy: **only `seq >
//!   last_input_seq` is accepted**; gaps (skips) are allowed because TCP
//!   reordering is not an issue but a client may abandon a failed command.
//!   Zero, duplicate and older sequences are refused with
//!   [`SceneRejectCode::StaleSequence`] without calling the handler and
//!   without changing `last_input_seq`. For an accepted sequence the payload
//!   is validated again and passed to the [`SceneInputHandler`]. On `Ok(())`
//!   `last_input_seq` becomes `seq`, a `CommandAck { seq, accepted: true }` is
//!   queued, and the handler's edits to `runtime.scene()` /
//!   `runtime.resources()` appear in the next tick's snapshot. On `Err(error)`
//!   the handler failure is counted, `last_input_seq` is **not** changed, the
//!   scene edits made before the failure (if any) are the handler's
//!   responsibility, and `CommandAck { seq, accepted: false, error: Some(..) }`
//!   is queued. Inputs are applied in arrival order on the service thread
//!   between ticks; the handler runs exactly once per accepted sequence.
//! * `Ack { tick }` → requires the same session binding. Acks are monotonic:
//!   an ack is recorded only when `tick <= last_sent_tick` (the highest
//!   snapshot tick ever queued for this client); then `acked_tick` becomes
//!   `max(acked_tick, tick)` and `force_full` is cleared so the next tick can
//!   be a delta against `acked_tick` (falling back to full when that tick has
//!   been evicted from the snapshot history). Duplicate, older and
//!   out-of-order acks are therefore ignored; acks above `last_sent_tick` are
//!   ignored as well. All bound-valid acks count in
//!   [`SceneServiceReport::acks`].
//! * `RequestFull` → requires the session binding; sets `force_full = true`
//!   and immediately queues a full snapshot of the latest snapshot.
//! * `Leave` → requires the session binding; the session and its lease are
//!   removed immediately (no lease) and the connection is closed.
//! * Any other client message or a malformed carrier envelope / scene frame
//!   closes only the offending connection and applies the lease policy if it
//!   had joined; it is counted in `bad_frames` /
//!   [`SceneServiceReport::connection_errors`].
//!
//! # Ticks, replication and snapshots
//!
//! Each tick calls `SceneRuntime::step()`:
//!
//! * If the step fails (schedule error, system failure with rollback, time
//!   overflow) the failure is counted in `tick_failures` and `errors`, the
//!   message is stored in [`SceneServerService::last_error`], and the tick is
//!   skipped: the runtime did not advance, no snapshot is built or sent, and
//!   leases are not expired. The service loop keeps running so callers can
//!   inspect the error and repair the schedule.
//! * On success `ticks` is incremented and the runtime tick `T = runtime.
//!   time().tick()` is the snapshot tick. Leases with `T >= expires_at_tick`
//!   expire first. Then the configured [`ReplicationFilter`] builds the
//!   snapshot from `runtime.scene()` at tick `T`; a build failure (for example
//!   more than `MAX_SNAPSHOT_ENTITIES` entities) is recorded in `errors` and
//!   `last_error` and this tick's replication is skipped. Otherwise the
//!   snapshot is pushed into the bounded [`SnapshotHistory`]
//!   (`history_capacity`, 1..=256) and becomes the latest snapshot.
//! * For every online joined client a `Snapshot { tick: T, acked_input_seq:
//!   last_input_seq, encoded }` is queued: the encoding is
//!   `SnapshotHistory::encode_for(baseline, &current)` where `baseline` is
//!   `None` when `force_full` is set or `acked_tick` is `None`, else
//!   `acked_tick`. A retained baseline yields a delta; a missing or evicted
//!   baseline falls back to a full snapshot. `snapshot_full` /
//!   `snapshot_delta` count the queued snapshot kinds. If a client's bounded
//!   outbox (`outbox_capacity`) is full, only that connection is closed and
//!   enters the lease policy (`backpressure_disconnects`); the service never
//!   blocks on a slow client.
//! * Snapshots built at a tick are identical for every client before the
//!   per-client baseline encoding, so a client's replicated state after
//!   applying full and delta snapshots equals the server's filtered snapshot
//!   for that tick.
//!
//! # Leases, reconnect and takeover
//!
//! The lease key is the authenticated `peer_identity`, never the display
//! name. When a joined connection is lost (EOF, TLS/framing/write error,
//! malformed frame, takeover, backpressure close, [`SceneServerService::
//! disconnect_all`]) while `lease_ticks > 0`, the session stays in the table
//! with `online = None` and a [`SceneLeaseRecord`] is stored with
//! `expires_at_tick = disconnected_at_tick + lease_ticks` (saturating). The
//! lease is usable while `current_tick < expires_at_tick`; after the first
//! successful tick `T >= expires_at_tick` it expires: the lease and session
//! are removed and `leases_expired` is counted. Scene entities of a departed
//! client are **not** despawned automatically — the runtime scene is owned by
//! the caller's systems or administration code. With `lease_ticks == 0` a
//! lost joined connection removes the session immediately (`leaves`).
//!
//! While a session exists (online or leased) a `Join` from the same
//! authenticated identity resumes it: any previous online connection of that
//! session is closed without a new lease (takeover), the lease is cleared, and
//! the new connection receives `Welcome { resumed: true }` with the original
//! `client_id` and `session` followed by a **full** snapshot. The session
//! keeps its original display name, `last_input_seq` and `acked_tick`;
//! `force_full` is set so the next snapshots stay full until the client acks
//! the reconnect snapshot. A different authenticated identity that joins with
//! the same display name gets a fresh session and can never take over or
//! resume the first identity's session.
//!
//! # Security notes and limits
//!
//! * Every connection completes TLS and PSK/password (and optional mTLS)
//!   authentication inside `SecureServer::accept` before any scene frame is
//!   read. Authentication failures never count as joins.
//! * `Input`/`Ack`/`RequestFull`/`Leave` frames are bound to the connection's
//!   own `(client_id, session)` pair; a frame with a mismatching session
//!   token is refused with `BadSession` and never reaches the handler.
//! * `max_connections` bounds authenticated connections tracked by the
//!   service (`connections_rejected` for excess connections);
//!   `max_clients` bounds sessions (online and leased).
//! * `SecureConfig::limits` must satisfy
//!   [`crate::scene_protocol::validate_scene_secure_limits`] (at least 24
//!   `max_players` and 1802 `max_frame_bytes`); `new` checks the server's
//!   current configuration and returns [`SceneNetError::Config`] otherwise.
//! * Wire decoding never panics and bounds every allocation by the frame
//!   limit; envelopes and scene frames are validated before any state
//!   change.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use trit_netcode::{
    compute_delta, encode_delta, encode_full, ReplicationSnapshot, SnapshotHistory, SnapshotKind,
    DEFAULT_FIXED_DT_NS, MAX_HISTORY_CAPACITY,
};
use trit_replay::{NetInput, SceneNetReplay, SceneNetReplayRecorder};
use trit_scene::ComponentValue;
use trit_scene_runtime::SceneRuntime;
use trit_secure::{SecureConnection, SecureServer};

use crate::scene_aoi::{self, AoiState, SceneAoiConfig};
use crate::scene_bandwidth::{BandwidthState, SceneBandwidthBudget};
use crate::scene_error::SceneNetError;
use crate::scene_protocol::{send_scene_bytes, validate_scene_secure_limits, SceneCarrierReader};
use crate::scene_replication::ReplicationFilter;
use crate::scene_udp::{SceneUdpServerConfig, SceneUdpStats, ServerUdp};
use crate::scene_validator::SceneInputValidator;
use crate::scene_wire::{
    decode_client_message, encode_server_message, ClientMessage, SceneClientId, SceneCommandAck,
    SceneRejectCode, SceneRejection, SceneSessionToken, SceneSnapshot, SceneWelcome, ServerMessage,
    MAX_SCENE_NAME_BYTES, MAX_SCENE_TEXT_BYTES,
};

/// Default wall-clock interval between scheduled scene ticks: the 60 Hz
/// netcode fixed step (`16_666_666` ns).
pub const DEFAULT_SCENE_TICK_INTERVAL_NS: u64 = DEFAULT_FIXED_DT_NS;
/// Largest accepted wall-clock tick interval in nanoseconds (one hour).
///
/// Deterministic tests can set `tick_interval_ns` to this value to suspend
/// scheduled ticks while driving ticks explicitly with
/// [`SceneServerService::step_once`].
pub const MAX_SCENE_TICK_INTERVAL_NS: u64 = 3_600_000_000_000;
/// Default number of completed ticks a disconnected session is retained
/// (`lease_ticks`).
pub const DEFAULT_SCENE_LEASE_TICKS: u64 = 300;
/// Default maximum number of authenticated connections tracked by the scene
/// service.
pub const DEFAULT_SCENE_MAX_CONNECTIONS: usize = 64;
/// Default maximum number of scene sessions (online and leased).
pub const DEFAULT_SCENE_MAX_CLIENTS: usize = 64;
/// Default number of queued outbound scene frames per connection before the
/// connection is closed for backpressure.
pub const DEFAULT_SCENE_OUTBOX_CAPACITY: usize = 64;
/// Default number of replication snapshots kept by the snapshot history.
pub const DEFAULT_SCENE_HISTORY_CAPACITY: usize = 128;

const EVENT_QUEUE_CAPACITY: usize = 1024;
const MAX_CATCH_UP_TICKS: u64 = 16;

/// Static configuration of [`SceneServerService`].
///
/// Validate with [`SceneServerConfig::validate`]; [`SceneServerService::new`]
/// performs the same checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneServerConfig {
    /// Wall-clock interval between scheduled ticks driven by
    /// [`SceneServerService::poll`] and [`SceneServerService::run`], in
    /// nanoseconds; must be in `1..=MAX_SCENE_TICK_INTERVAL_NS` (one hour) and
    /// representable by `Instant`.
    ///
    /// The interval is independent of `SceneRuntime::fixed_dt_ns` (the runtime
    /// always steps by its own fixed step). For real-time pacing set it equal
    /// to the runtime's `fixed_dt_ns`; the default
    /// [`DEFAULT_SCENE_TICK_INTERVAL_NS`] is the 60 Hz netcode step
    /// (`16_666_666` ns). Deterministic tests can set a very large value and
    /// drive ticks with [`SceneServerService::step_once`].
    pub tick_interval_ns: u64,
    /// Number of completed ticks a session is retained after its connection is
    /// lost so the same authenticated identity can reconnect and resume it.
    ///
    /// `0` disables leases: a lost joined connection removes the session
    /// immediately. For `n > 0` the lease expires after the first successful
    /// runtime tick `T >= disconnected_at_tick + n`. Defaults to
    /// [`DEFAULT_SCENE_LEASE_TICKS`] (300, five seconds at 60 Hz).
    pub lease_ticks: u64,
    /// Maximum number of authenticated connections (joined or not) tracked at
    /// once. Excess authenticated connections are closed immediately and
    /// counted in [`SceneServiceReport::connections_rejected`].
    pub max_connections: usize,
    /// Maximum number of sessions (online and leased) the server holds. A
    /// fresh `Join` above this limit is refused with
    /// [`SceneRejectCode::ServerFull`]; resuming an existing session of the
    /// same identity is still allowed.
    pub max_clients: usize,
    /// Maximum number of outbound scene frames queued for one connection's
    /// worker. When the queue is full the connection is closed (applying the
    /// lease policy if it had joined) and counted in
    /// [`SceneServiceReport::backpressure_disconnects`].
    pub outbox_capacity: usize,
    /// Number of snapshots retained by the [`SnapshotHistory`] used as delta
    /// baselines; must be in `1..=MAX_HISTORY_CAPACITY` (1..=256). Defaults to
    /// [`DEFAULT_SCENE_HISTORY_CAPACITY`] (128).
    pub history_capacity: usize,
    /// Component filter applied when building replication snapshots from
    /// `runtime.scene()`.
    pub replication: ReplicationFilter,
    /// Optional area-of-interest configuration. When `None` every client
    /// receives every replicated entity (the original behavior).
    pub aoi: Option<SceneAoiConfig>,
    /// Optional per-client snapshot bandwidth budget. When `None` snapshots
    /// are never throttled.
    pub bandwidth: Option<SceneBandwidthBudget>,
    /// When `true`, accepted inputs are queued and applied in order at each
    /// tick through a [`SceneNetReplayRecorder`] so the session can be
    /// exported with [`SceneServerService::take_recording`]. When `false`
    /// (default) inputs are applied synchronously on receipt as before.
    pub recording: bool,
    /// Optional reliable UDP data-plane configuration. When `None` (default)
    /// every message travels over the TLS carrier.
    pub udp: Option<SceneUdpServerConfig>,
}

impl Default for SceneServerConfig {
    fn default() -> Self {
        Self {
            tick_interval_ns: DEFAULT_SCENE_TICK_INTERVAL_NS,
            lease_ticks: DEFAULT_SCENE_LEASE_TICKS,
            max_connections: DEFAULT_SCENE_MAX_CONNECTIONS,
            max_clients: DEFAULT_SCENE_MAX_CLIENTS,
            outbox_capacity: DEFAULT_SCENE_OUTBOX_CAPACITY,
            history_capacity: DEFAULT_SCENE_HISTORY_CAPACITY,
            replication: ReplicationFilter::All,
            aoi: None,
            bandwidth: None,
            recording: false,
            udp: None,
        }
    }
}

impl SceneServerConfig {
    /// Checks the configuration.
    ///
    /// Rejects `tick_interval_ns` outside `1..=MAX_SCENE_TICK_INTERVAL_NS`,
    /// zero `max_connections`, `max_clients` or `outbox_capacity`, and a
    /// `history_capacity` outside `1..=MAX_HISTORY_CAPACITY`. `lease_ticks`
    /// may be zero (leases disabled).
    pub fn validate(&self) -> Result<(), SceneNetError> {
        if self.tick_interval_ns == 0 || self.tick_interval_ns > MAX_SCENE_TICK_INTERVAL_NS {
            return Err(SceneNetError::Config(format!(
                "tick_interval_ns {} is outside 1..={MAX_SCENE_TICK_INTERVAL_NS}",
                self.tick_interval_ns
            )));
        }
        if Instant::now()
            .checked_add(Duration::from_nanos(self.tick_interval_ns))
            .is_none()
        {
            return Err(SceneNetError::Config(
                "tick_interval_ns is too large".to_owned(),
            ));
        }
        if self.max_connections == 0 {
            return Err(SceneNetError::Config(
                "max_connections must be non-zero".to_owned(),
            ));
        }
        if self.max_clients == 0 {
            return Err(SceneNetError::Config(
                "max_clients must be non-zero".to_owned(),
            ));
        }
        if self.outbox_capacity == 0 {
            return Err(SceneNetError::Config(
                "outbox_capacity must be non-zero".to_owned(),
            ));
        }
        if self.history_capacity == 0 || self.history_capacity > MAX_HISTORY_CAPACITY {
            return Err(SceneNetError::Config(format!(
                "history_capacity {} is outside 1..={MAX_HISTORY_CAPACITY}",
                self.history_capacity
            )));
        }
        if let Some(aoi) = &self.aoi {
            aoi.validate()?;
        }
        if let Some(bandwidth) = &self.bandwidth {
            bandwidth.validate()?;
        }
        if let Some(udp) = &self.udp {
            udp.validate()?;
        }
        Ok(())
    }
}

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

/// Handler that applies one validated client input to the authoritative
/// runtime.
///
/// The handler is called synchronously on the service thread while events are
/// drained (between ticks), exactly once per accepted input sequence, in
/// arrival order. It may edit `runtime.scene_mut()` and
/// `runtime.resources_mut()`; those edits are included in the next tick's
/// replication snapshot. Returning `Err(message)` refuses the input: the
/// session's `last_input_seq` is not advanced and the client receives
/// `CommandAck { accepted: false, error: Some(message) }` (the message is
/// truncated to [`MAX_SCENE_TEXT_BYTES`]). Any edits made before returning
/// `Err` are not rolled back by the service.
pub trait SceneInputHandler {
    /// Applies one input for `client` with sequence `seq` and `payload`.
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String>;
}

impl<F> SceneInputHandler for F
where
    F: FnMut(&mut SceneRuntime, SceneClientId, u64, &ComponentValue) -> Result<(), String>,
{
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        self(runtime, client, seq, payload)
    }
}

impl SceneInputHandler for Box<dyn SceneInputHandler> {
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        (**self).apply(runtime, client, seq, payload)
    }
}

/// Default input handler: stores each input payload as the runtime resource
/// `net.input.<client_id>`.
///
/// The resource name is built with `format!("net.input.{}", client.get())`,
/// which satisfies the resource-name rule (`[a-z0-9_.-]`, 1..=64 bytes).
/// Scene systems can read the value with
/// `ctx.resources.get("net.input.1")` on the next step. Resource insertion
/// errors (value validation or `MAX_RESOURCES`) are returned as handler
/// errors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceInputHandler;

impl ResourceInputHandler {
    /// Creates the default resource input handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Resource name used for one client (`net.input.<client_id>`).
    #[must_use]
    pub fn resource_name(client: SceneClientId) -> String {
        format!("net.input.{}", client.get())
    }
}

impl SceneInputHandler for ResourceInputHandler {
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        client: SceneClientId,
        _seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        let name = Self::resource_name(client);
        runtime
            .resources_mut()
            .insert(&name, payload.clone())
            .map(|_| ())
            .map_err(|error| format!("storing resource {name} failed: {error}"))
    }
}

/// Identifier of one accepted connection inside the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SceneConnId(u64);

/// Commands sent from the service to a connection worker.
#[derive(Debug)]
enum SceneConnCommand {
    /// Wrap and send one already-encoded scene frame.
    Send(Vec<u8>),
    /// Close the connection and stop the worker.
    Close,
}

/// Events sent from the accept thread and connection workers to the service.
#[derive(Debug)]
enum SceneEvent {
    Connected {
        conn_id: SceneConnId,
        identity: String,
        commands: SyncSender<SceneConnCommand>,
        close: Arc<AtomicBool>,
    },
    AcceptFailed,
    Inbound {
        conn_id: SceneConnId,
        session: SceneSessionToken,
        message: ClientMessage,
    },
    Closed {
        conn_id: SceneConnId,
    },
    Failed {
        conn_id: SceneConnId,
    },
    BadFrame {
        conn_id: SceneConnId,
    },
}

/// Outcome of trying to queue one outbound frame to a connection worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    Sent,
    Full,
    Gone,
}

/// One tracked authenticated connection.
#[derive(Debug)]
struct SceneConnection {
    identity: String,
    commands: SyncSender<SceneConnCommand>,
    close: Arc<AtomicBool>,
    joined: Option<(SceneClientId, SceneSessionToken)>,
}

/// One scene session tracked by the service.
#[derive(Debug)]
struct SceneSessionEntry {
    identity: String,
    name: String,
    session: SceneSessionToken,
    online: Option<SceneConnId>,
    last_input_seq: u64,
    queued_max_seq: u64,
    acked_tick: Option<u64>,
    last_sent_tick: u64,
    force_full: bool,
    /// Minimum ack tick that may clear `force_full`; `None` allows any ack.
    force_full_after: Option<u64>,
}

/// One accepted input waiting for the next recorded tick batch.
#[derive(Debug)]
struct PendingInput {
    client: SceneClientId,
    seq: u64,
    payload: ComponentValue,
}

/// Truncates handler-provided text to the scene wire text bound on a UTF-8
/// character boundary.
fn truncate_scene_text(text: &str) -> String {
    if text.len() <= MAX_SCENE_TEXT_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_SCENE_TEXT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Worker loop for one accepted [`SecureConnection`].
///
/// Alternates between draining outbound commands and blocking on carrier
/// envelope reads. The `close` flag is set by the service whenever it stops
/// tracking the connection, so a worker exits on its own even if its command
/// queue is full.
fn scene_connection_worker(
    conn_id: SceneConnId,
    mut connection: SecureConnection,
    commands: Receiver<SceneConnCommand>,
    events: SyncSender<SceneEvent>,
    close: Arc<AtomicBool>,
) {
    let mut reader = SceneCarrierReader::new();
    loop {
        if close.load(Ordering::SeqCst) {
            return;
        }
        loop {
            match commands.try_recv() {
                Ok(SceneConnCommand::Send(frame)) => {
                    if send_scene_bytes(&mut connection, &frame).is_err() {
                        if !close.load(Ordering::SeqCst) {
                            let _ = events.send(SceneEvent::Failed { conn_id });
                        }
                        return;
                    }
                }
                Ok(SceneConnCommand::Close) => return,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        match reader.recv_frame(&mut connection) {
            Ok(Some(raw)) => match decode_client_message(&raw) {
                Ok((session, message)) => {
                    if events
                        .send(SceneEvent::Inbound {
                            conn_id,
                            session,
                            message,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                Err(_) => {
                    if !close.load(Ordering::SeqCst) {
                        let _ = events.send(SceneEvent::BadFrame { conn_id });
                    }
                    return;
                }
            },
            Ok(None) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(SceneEvent::Closed { conn_id });
                }
                return;
            }
            Err(SceneNetError::Timeout) => {}
            Err(SceneNetError::Protocol(_)) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(SceneEvent::BadFrame { conn_id });
                }
                return;
            }
            Err(_) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(SceneEvent::Failed { conn_id });
                }
                return;
            }
        }
    }
}

/// Accept thread: performs blocking `trit-secure` accepts (TLS, optional mTLS
/// and PSK/password authentication) and spawns one worker per connection.
fn scene_accept_loop(
    secure: Arc<SecureServer>,
    events: SyncSender<SceneEvent>,
    handles: mpsc::Sender<(SceneConnId, JoinHandle<()>)>,
    stop: Arc<AtomicBool>,
    outbox_capacity: usize,
) {
    let mut next_id: u64 = 1;
    while !stop.load(Ordering::SeqCst) {
        match secure.accept() {
            Ok(connection) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let conn_id = SceneConnId(next_id);
                next_id = next_id.wrapping_add(1);
                let identity = connection.peer_identity().to_owned();
                let (commands_tx, commands_rx) =
                    mpsc::sync_channel::<SceneConnCommand>(outbox_capacity);
                let close = Arc::new(AtomicBool::new(false));
                let connected = SceneEvent::Connected {
                    conn_id,
                    identity,
                    commands: commands_tx,
                    close: Arc::clone(&close),
                };
                // Announce the connection before its worker can emit events so
                // the service always sees `Connected` first.
                if events.send(connected).is_err() {
                    break;
                }
                let worker_events = events.clone();
                let spawned = thread::Builder::new()
                    .name(format!("trit-netsvc-scene-conn-{}", conn_id.0))
                    .spawn(move || {
                        scene_connection_worker(
                            conn_id,
                            connection,
                            commands_rx,
                            worker_events,
                            close,
                        )
                    });
                match spawned {
                    Ok(handle) => {
                        if handles.send((conn_id, handle)).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        if events.send(SceneEvent::Failed { conn_id }).is_err() {
                            break;
                        }
                    }
                }
            }
            Err(_) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if events.send(SceneEvent::AcceptFailed).is_err() {
                    break;
                }
                // Never spin hot if the listener itself keeps failing.
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// Runnable authoritative scene server service.
///
/// See the [module documentation](self) for the threading model, protocol
/// flow, tick/replication semantics, lease/reconnect rules and security notes.
pub struct SceneServerService {
    secure: Arc<SecureServer>,
    runtime: SceneRuntime,
    config: SceneServerConfig,
    handler: Box<dyn SceneInputHandler>,
    history: SnapshotHistory,
    history_ticks: VecDeque<u64>,
    last_snapshot: Option<ReplicationSnapshot>,
    validator: Option<Box<dyn SceneInputValidator>>,
    aoi_state: AoiState,
    client_histories: BTreeMap<SceneClientId, VecDeque<ReplicationSnapshot>>,
    latest_client_snapshots: BTreeMap<SceneClientId, ReplicationSnapshot>,
    bandwidth_state: BandwidthState,
    recorder: Option<SceneNetReplayRecorder>,
    pending_inputs: VecDeque<PendingInput>,
    udp: Option<ServerUdp>,
    udp_reported: SceneUdpStats,
    events_rx: Receiver<SceneEvent>,
    accept_stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    worker_handles_rx: mpsc::Receiver<(SceneConnId, JoinHandle<()>)>,
    pending_handles: BTreeMap<SceneConnId, JoinHandle<()>>,
    connections: BTreeMap<SceneConnId, SceneConnection>,
    sessions: BTreeMap<SceneClientId, SceneSessionEntry>,
    identity_index: BTreeMap<String, SceneClientId>,
    leases: BTreeMap<SceneClientId, SceneLeaseRecord>,
    next_client_id: u64,
    next_session_token: u64,
    next_tick: Instant,
    stats: SceneServiceStats,
    last_error: Option<String>,
    closed: bool,
}

impl fmt::Debug for SceneServerService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneServerService")
            .field("local_addr", &self.secure.local_addr().ok())
            .field("config", &self.config)
            .field("tick", &self.runtime.time().tick)
            .field("connections", &self.connections.len())
            .field("sessions", &self.sessions.len())
            .field("leases", &self.leases.len())
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl SceneServerService {
    /// Builds a scene service around an already bound and configured
    /// [`SecureServer`], a caller-built [`SceneRuntime`] and an input handler.
    ///
    /// The runtime keeps its own schedule/systems and fixed step; the caller's
    /// thread drives it through [`SceneServerService::poll`],
    /// [`SceneServerService::step_once`] or [`SceneServerService::run`]. The
    /// secure server's authentication stores (PSK, password, mTLS client
    /// roots), TLS identity, rate limiter and `SecureConfig` are the caller's
    /// responsibility. `SecureConfig::limits` must satisfy
    /// [`validate_scene_secure_limits`] (at least 24 `max_players` and 1802
    /// `max_frame_bytes`); the `trit_link::Limits` defaults satisfy this. A
    /// small `io_timeout` (for example 10–50 ms) keeps the loop responsive.
    /// The accept thread is started immediately; drop or
    /// [`SceneServerService::shutdown`] the service to stop it.
    ///
    /// Errors: invalid [`SceneServerConfig`],
    /// insufficient `SecureConfig::limits`, invalid history capacity or a
    /// failure to spawn the accept thread.
    pub fn new(
        secure_server: SecureServer,
        runtime: SceneRuntime,
        config: SceneServerConfig,
        handler: Box<dyn SceneInputHandler>,
    ) -> Result<Self, SceneNetError> {
        config.validate()?;
        validate_scene_secure_limits(&secure_server.config().limits)?;
        let history = SnapshotHistory::new(config.history_capacity)
            .map_err(|error| SceneNetError::Config(format!("invalid history_capacity: {error}")))?;
        let recorder = if config.recording {
            Some(SceneNetReplayRecorder::new(&runtime).map_err(SceneNetError::Replay)?)
        } else {
            None
        };
        let udp = match &config.udp {
            Some(udp_config) => Some(ServerUdp::new(udp_config)?),
            None => None,
        };
        let next_tick = Instant::now()
            .checked_add(Duration::from_nanos(config.tick_interval_ns))
            .ok_or_else(|| SceneNetError::Config("tick_interval_ns is too large".to_owned()))?;
        let secure = Arc::new(secure_server);
        let (events_tx, events_rx) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
        let (handles_tx, handles_rx) = mpsc::channel();
        let accept_stop = Arc::new(AtomicBool::new(false));
        let accept_secure = Arc::clone(&secure);
        let accept_events = events_tx.clone();
        let accept_stop_thread = Arc::clone(&accept_stop);
        let outbox_capacity = config.outbox_capacity;
        let accept_thread = thread::Builder::new()
            .name("trit-netsvc-scene-accept".to_owned())
            .spawn(move || {
                scene_accept_loop(
                    accept_secure,
                    accept_events,
                    handles_tx,
                    accept_stop_thread,
                    outbox_capacity,
                )
            })?;
        Ok(Self {
            secure,
            runtime,
            config,
            handler,
            history,
            history_ticks: VecDeque::new(),
            last_snapshot: None,
            validator: None,
            aoi_state: AoiState::default(),
            client_histories: BTreeMap::new(),
            latest_client_snapshots: BTreeMap::new(),
            bandwidth_state: BandwidthState::default(),
            recorder,
            pending_inputs: VecDeque::new(),
            udp,
            udp_reported: SceneUdpStats::default(),
            events_rx,
            accept_stop,
            accept_thread: Some(accept_thread),
            worker_handles_rx: handles_rx,
            pending_handles: BTreeMap::new(),
            connections: BTreeMap::new(),
            sessions: BTreeMap::new(),
            identity_index: BTreeMap::new(),
            leases: BTreeMap::new(),
            next_client_id: 1,
            next_session_token: 1,
            next_tick,
            stats: SceneServiceStats::default(),
            last_error: None,
            closed: false,
        })
    }

    /// Builds a scene service with the built-in [`ResourceInputHandler`].
    pub fn new_with_default_handler(
        secure_server: SecureServer,
        runtime: SceneRuntime,
        config: SceneServerConfig,
    ) -> Result<Self, SceneNetError> {
        Self::new(
            secure_server,
            runtime,
            config,
            Box::new(ResourceInputHandler::new()),
        )
    }

    /// Local address of the underlying [`SecureServer`] listener.
    pub fn local_addr(&self) -> Result<SocketAddr, SceneNetError> {
        Ok(self.secure.local_addr()?)
    }

    /// The underlying [`SecureServer`].
    pub fn secure_server(&self) -> &SecureServer {
        &self.secure
    }

    /// The service configuration in force.
    pub fn config(&self) -> &SceneServerConfig {
        &self.config
    }

    /// Read-only view of the authoritative runtime (scene, resources, timers,
    /// clock, schedule, changes).
    pub fn runtime(&self) -> &SceneRuntime {
        &self.runtime
    }

    /// Mutable view of the authoritative runtime, intended for tests and
    /// administrative orchestration only.
    ///
    /// Direct edits made between ticks (scene entities/components, resources,
    /// schedule, timers) are picked up by the next tick's replication
    /// snapshot; they do not rewrite already stored history baselines or
    /// already queued snapshots, so existing clients reconcile them through
    /// the next snapshot delta. Mutating the runtime while the service loop is
    /// running is the caller's responsibility.
    pub fn runtime_mut(&mut self) -> &mut SceneRuntime {
        &mut self.runtime
    }

    /// Installs an input validator / anti-cheat hook (replaces any previous
    /// one).
    pub fn set_input_validator(&mut self, validator: Box<dyn SceneInputValidator>) {
        self.validator = Some(validator);
    }

    /// Removes the installed input validator, if any.
    pub fn clear_input_validator(&mut self) {
        self.validator = None;
    }

    /// Builder-style variant of [`SceneServerService::set_input_validator`].
    #[must_use]
    pub fn with_validator(mut self, validator: Box<dyn SceneInputValidator>) -> Self {
        self.set_input_validator(validator);
        self
    }

    /// Binds `client` to a focus entity for area-of-interest filtering
    /// (`None` removes the focus and makes the client unfiltered again).
    ///
    /// Focus mappings belong to a session; they survive leases until the
    /// session is removed. They only take effect when
    /// [`SceneServerConfig::aoi`] is configured.
    pub fn set_client_focus(
        &mut self,
        client: SceneClientId,
        entity: Option<trit_scene::EntityId>,
    ) {
        let was_focused = self.aoi_state.focus(client).is_some();
        self.aoi_state.set_focus(client, entity);
        // Clearing the focus switches the client from per-client AOI history
        // back to the global unfiltered baseline; the client's actual replica
        // is still filtered, so force a full snapshot next tick.
        if was_focused && entity.is_none() {
            let next_tick = self.runtime.time().tick.saturating_add(1);
            if let Some(entry) = self.sessions.get_mut(&client) {
                entry.force_full = true;
                entry.force_full_after = Some(next_tick);
            }
        }
    }

    /// Current focus entity of `client`, if configured.
    pub fn client_focus(&self, client: SceneClientId) -> Option<trit_scene::EntityId> {
        self.aoi_state.focus(client)
    }

    /// Number of snapshots currently retained as delta baselines.
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Oldest snapshot tick still retained as a delta baseline.
    pub fn history_oldest_tick(&self) -> Option<u64> {
        self.history_ticks.front().copied()
    }

    /// Capacity of the snapshot baseline history.
    pub fn history_capacity(&self) -> usize {
        self.history.capacity()
    }

    /// Starts recording authoritative input frames with a
    /// [`SceneNetReplayRecorder`] initialized from the current runtime state.
    ///
    /// While a recording is active accepted inputs are queued and applied in
    /// order at each tick through the recorder (see the module docs); call
    /// [`SceneServerService::take_recording`] to finish and export the replay.
    pub fn start_recording(&mut self) -> Result<(), SceneNetError> {
        if self.recorder.is_none() {
            self.recorder =
                Some(SceneNetReplayRecorder::new(&self.runtime).map_err(SceneNetError::Replay)?);
        }
        Ok(())
    }

    /// Whether a recording is active.
    pub fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }

    /// Finishes and returns the current recording, if any (leaves the service
    /// not recording). Queued inputs not yet applied at a tick are not part of
    /// the returned replay.
    pub fn take_recording(&mut self) -> Option<SceneNetReplay> {
        self.recorder.take().map(SceneNetReplayRecorder::finish)
    }

    /// Local address of the server's UDP data plane (direct socket address or
    /// NAT channel local address), if configured.
    pub fn udp_local_addr(&self) -> Option<SocketAddr> {
        self.udp.as_ref().map(ServerUdp::local_addr)
    }

    /// Cumulative UDP data-plane statistics (disabled counters when UDP is not
    /// configured).
    pub fn udp_stats(&self) -> SceneUdpStats {
        self.udp
            .as_ref()
            .map_or_else(SceneUdpStats::default, ServerUdp::stats)
    }

    /// Online clients whose reliable UDP data plane completed its handshake.
    pub fn udp_ready_clients(&self) -> Vec<SceneClientId> {
        self.udp
            .as_ref()
            .map(ServerUdp::active_clients)
            .unwrap_or_default()
    }

    /// Current runtime tick (`runtime.time().tick()`).
    pub fn current_tick(&self) -> u64 {
        self.runtime.time().tick
    }

    /// Tick of the latest published replication snapshot, if any.
    pub fn last_snapshot_tick(&self) -> Option<u64> {
        self.last_snapshot.as_ref().map(|snapshot| snapshot.tick)
    }

    /// Cumulative service statistics.
    pub fn stats(&self) -> SceneServiceStats {
        self.stats
    }

    /// The most recent internal non-fatal service error (tick failure,
    /// replication failure, snapshot encode failure), if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Every tracked session, online or leased, in ascending client id order.
    pub fn clients(&self) -> Vec<SceneClientInfo> {
        self.sessions
            .iter()
            .map(|(client, entry)| SceneClientInfo {
                client: *client,
                session: entry.session,
                identity: entry.identity.clone(),
                name: entry.name.clone(),
                connected: entry.online.is_some(),
                last_input_seq: entry.last_input_seq,
                acked_tick: entry.acked_tick,
                last_sent_tick: entry.last_sent_tick,
                force_full: entry.force_full,
                lease: self.leases.get(client).cloned(),
            })
            .collect()
    }

    /// Snapshot of one session's bookkeeping, online or leased.
    pub fn client(&self, client: SceneClientId) -> Option<SceneClientInfo> {
        self.sessions.get(&client).map(|entry| SceneClientInfo {
            client,
            session: entry.session,
            identity: entry.identity.clone(),
            name: entry.name.clone(),
            connected: entry.online.is_some(),
            last_input_seq: entry.last_input_seq,
            acked_tick: entry.acked_tick,
            last_sent_tick: entry.last_sent_tick,
            force_full: entry.force_full,
            lease: self.leases.get(&client).cloned(),
        })
    }

    /// Client ids of the sessions that currently have a live connection, in
    /// ascending order.
    pub fn online_clients(&self) -> Vec<SceneClientId> {
        self.sessions
            .iter()
            .filter(|(_, entry)| entry.online.is_some())
            .map(|(client, _)| *client)
            .collect()
    }

    /// The lease of `client`, if its session is currently waiting for a
    /// reconnect.
    pub fn lease(&self, client: SceneClientId) -> Option<&SceneLeaseRecord> {
        self.leases.get(&client)
    }

    /// All live leases in ascending client id order.
    pub fn leases(&self) -> Vec<SceneLeaseRecord> {
        self.leases.values().cloned().collect()
    }

    /// Number of live leases.
    pub fn lease_count(&self) -> usize {
        self.leases.len()
    }

    /// Number of tracked authenticated connections (joined or not).
    pub fn connection_count(&self) -> usize {
        self.connections.len()
    }

    /// Whether [`SceneServerService::shutdown`] already ran.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Event-driven pump with a wait budget.
    ///
    /// Processes all queued connection/accept events (including input
    /// handling and acks), performs every scheduled tick that is due
    /// (`Instant::now() >= next_tick`) with its snapshot broadcast and lease
    /// expiry, and returns as soon as any event was handled or any tick ran.
    /// If there is nothing to do it waits up to `timeout` for an event or for
    /// the next scheduled tick, whichever comes first (`timeout == 0` returns
    /// immediately after processing whatever is already queued and due).
    ///
    /// Runtime step failures, replication failures and per-connection
    /// failures are recorded in the returned report and the statistics; they
    /// do not abort the loop. Returns [`SceneNetError::Closed`] after
    /// shutdown.
    pub fn poll(&mut self, timeout: Duration) -> Result<SceneServiceReport, SceneNetError> {
        if self.closed {
            return Err(SceneNetError::Closed);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| SceneNetError::Config("poll timeout is too large".to_owned()))?;
        let mut report = SceneServiceReport::default();
        self.poll_inner(deadline, &mut report);
        self.collect_udp_report(&mut report);
        self.stats.record(&report);
        Ok(report)
    }

    /// Non-blocking event pump followed by exactly one runtime step.
    ///
    /// Drains every queued event (accepts, disconnects, joins, inputs, acks,
    /// request-full, leaves), performs one `SceneRuntime::step`, expires due
    /// leases, builds the replication snapshot, broadcasts per-client full or
    /// delta snapshots and re-anchors the poll schedule to `now +
    /// tick_interval_ns`. Returns the report of this call (`ticks == 1` on a
    /// successful runtime step, `tick_failures == 1` when the step failed).
    pub fn step_once(&mut self) -> Result<SceneServiceReport, SceneNetError> {
        if self.closed {
            return Err(SceneNetError::Closed);
        }
        let mut report = SceneServiceReport::default();
        self.reap_workers();
        self.poll_udp(&mut report);
        self.drain_events(&mut report);
        self.do_tick(&mut report);
        self.poll_udp(&mut report);
        self.next_tick = Instant::now()
            .checked_add(Duration::from_nanos(self.config.tick_interval_ns))
            .ok_or_else(|| SceneNetError::Config("tick_interval_ns is too large".to_owned()))?;
        self.collect_udp_report(&mut report);
        self.stats.record(&report);
        Ok(report)
    }

    /// Blocking service loop: calls [`SceneServerService::poll`] in short
    /// slices until `shutdown` becomes `true`, then shuts the service down and
    /// returns the cumulative statistics.
    ///
    /// The poll slice is `min(tick_interval, 10 ms)` (at least 1 ms), which
    /// bounds how long a shutdown flag takes to be noticed.
    pub fn run(&mut self, shutdown: &AtomicBool) -> Result<SceneServiceStats, SceneNetError> {
        if self.closed {
            return Err(SceneNetError::Closed);
        }
        let interval = Duration::from_nanos(self.config.tick_interval_ns);
        let slice = interval
            .min(Duration::from_millis(10))
            .max(Duration::from_millis(1));
        while !shutdown.load(Ordering::Relaxed) {
            self.poll(slice)?;
        }
        self.shutdown()?;
        Ok(self.stats)
    }

    /// Closes every tracked connection using the normal disconnect policy:
    /// joined sessions enter the lease (`lease_ticks > 0`) or leave
    /// immediately (`lease_ticks == 0`). Returns the number of connections
    /// closed. Sessions and leases that remain are removed by
    /// [`SceneServerService::shutdown`].
    pub fn disconnect_all(&mut self) -> Result<usize, SceneNetError> {
        if self.closed {
            return Err(SceneNetError::Closed);
        }
        self.reap_workers();
        let mut report = SceneServiceReport::default();
        let ids: Vec<SceneConnId> = self.connections.keys().copied().collect();
        let count = ids.len();
        for conn_id in ids {
            self.drop_connection(conn_id, &mut report);
        }
        self.poll_udp(&mut report);
        self.collect_udp_report(&mut report);
        self.stats.record(&report);
        Ok(count)
    }

    /// Stops the service: wakes and joins the accept thread, closes every
    /// connection, joins all workers, clears every session, lease and
    /// identity binding and marks the service closed. The runtime keeps its
    /// scene state. Idempotent; returns the cumulative statistics.
    ///
    /// Blocking is bounded by the secure layer's `io_timeout` (workers finish
    /// their current read) and `handshake_timeout` (a handshake in progress on
    /// the accept thread).
    pub fn shutdown(&mut self) -> Result<SceneServiceStats, SceneNetError> {
        if self.closed {
            return Ok(self.stats);
        }
        self.closed = true;
        self.accept_stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept thread with one dummy loopback connection
        // that is closed immediately, so its handshake fails fast.
        if let Ok(addr) = self.secure.local_addr() {
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
        }
        for (_, connection) in std::mem::take(&mut self.connections) {
            connection.close.store(true, Ordering::SeqCst);
            let _ = connection.commands.try_send(SceneConnCommand::Close);
        }
        // Replace and drop the event receiver: workers blocked on a full event
        // queue fail fast instead of waiting for space that is never freed.
        let (placeholder_tx, placeholder_rx) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.events_rx, placeholder_rx));
        drop(placeholder_tx);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        while let Ok((conn_id, handle)) = self.worker_handles_rx.try_recv() {
            self.pending_handles.insert(conn_id, handle);
        }
        for (_, handle) in std::mem::take(&mut self.pending_handles) {
            let _ = handle.join();
        }
        self.sessions.clear();
        self.identity_index.clear();
        self.leases.clear();
        self.aoi_state = AoiState::default();
        self.client_histories.clear();
        self.latest_client_snapshots.clear();
        self.bandwidth_state = BandwidthState::default();
        self.pending_inputs.clear();
        let mut report = SceneServiceReport::default();
        self.collect_udp_report(&mut report);
        self.stats.record(&report);
        Ok(self.stats)
    }

    /// Internal poll driver.
    fn poll_inner(&mut self, deadline: Instant, report: &mut SceneServiceReport) {
        self.reap_workers();
        loop {
            let mut progressed = self.poll_udp(report);
            if self.drain_events(report) {
                progressed = true;
            }
            if self.run_due_ticks(report) {
                progressed = true;
            }
            if progressed {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let mut wait = deadline.saturating_duration_since(now);
            if let Some(until_tick) = self.next_tick.checked_duration_since(now) {
                if until_tick < wait {
                    wait = until_tick;
                }
            }
            if self.udp.is_some() {
                wait = wait.min(Duration::from_millis(2));
            }
            if wait.is_zero() {
                thread::yield_now();
                continue;
            }
            match self.events_rx.recv_timeout(wait) {
                Ok(event) => self.handle_event(event, report),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => thread::sleep(wait),
            }
        }
    }

    /// Joins finished workers and picks up handles delivered by the accept
    /// thread.
    fn reap_workers(&mut self) {
        while let Ok((conn_id, handle)) = self.worker_handles_rx.try_recv() {
            self.pending_handles.insert(conn_id, handle);
        }
        let finished: Vec<SceneConnId> = self
            .pending_handles
            .iter()
            .filter(|(_, handle)| handle.is_finished())
            .map(|(conn_id, _)| *conn_id)
            .collect();
        for conn_id in finished {
            if let Some(handle) = self.pending_handles.remove(&conn_id) {
                let _ = handle.join();
            }
        }
    }

    /// Handles every event that is immediately available; returns whether any
    /// was handled.
    fn drain_events(&mut self, report: &mut SceneServiceReport) -> bool {
        let mut any = false;
        loop {
            match self.events_rx.try_recv() {
                Ok(event) => {
                    any = true;
                    self.handle_event(event, report);
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => return any,
            }
        }
    }

    /// Performs every scheduled tick that is due; returns whether one ran.
    fn run_due_ticks(&mut self, report: &mut SceneServiceReport) -> bool {
        let interval = Duration::from_nanos(self.config.tick_interval_ns);
        let mut done = 0u64;
        while Instant::now() >= self.next_tick {
            self.do_tick(report);
            done += 1;
            if done >= MAX_CATCH_UP_TICKS {
                if let Some(next) = Instant::now().checked_add(interval) {
                    self.next_tick = next;
                }
                break;
            }
            match self.next_tick.checked_add(interval) {
                Some(next) => self.next_tick = next,
                None => break,
            }
        }
        done > 0
    }

    /// One runtime step plus its outputs: lease expiry, replication snapshot
    /// build and per-client snapshot broadcast.
    fn do_tick(&mut self, report: &mut SceneServiceReport) {
        if self.config.bandwidth.is_some() {
            self.bandwidth_state.refill_all();
        }
        if self.recorder.is_some() {
            if !self.do_recording_step(report) {
                return;
            }
        } else if let Err(error) = self.runtime.step() {
            report.tick_failures += 1;
            report.errors += 1;
            self.last_error = Some(format!("runtime step failed: {error}"));
            return;
        }
        report.ticks += 1;
        let tick = self.runtime.time().tick;

        // 1. Expire leases against the tick that just completed.
        let expired: Vec<SceneClientId> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.is_expired(tick))
            .map(|(client, _)| *client)
            .collect();
        for client in expired {
            self.expire_lease(client, report);
        }

        // 2. Build and remember the replication snapshot for this tick.
        let current = match self
            .config
            .replication
            .build_snapshot(self.runtime.scene(), tick)
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!(
                    "replication snapshot failed at tick {tick}: {error}"
                ));
                return;
            }
        };
        if let Err(error) = self.history.push(current.clone()) {
            report.errors += 1;
            self.last_error = Some(format!("snapshot history rejected tick {tick}: {error}"));
            return;
        }
        self.push_history_tick(tick);
        self.last_snapshot = Some(current.clone());

        // 3. One encoded snapshot or delta per online joined client.
        self.broadcast_snapshot(&current, report);
    }

    /// Mirrors the global history's retained ticks so the service can report
    /// the oldest baseline tick without touching `trit-netcode` internals.
    fn push_history_tick(&mut self, tick: u64) {
        if let Some(position) = self.history_ticks.iter().position(|&value| value == tick) {
            self.history_ticks.remove(position);
        }
        self.history_ticks.push_back(tick);
        let capacity = self.history.capacity();
        while self.history_ticks.len() > capacity {
            self.history_ticks.pop_front();
        }
    }

    /// Computes the AOI-filtered snapshot for `client` at the tick of
    /// `current`, updating its interest set and per-client history.
    ///
    /// Returns `Ok(None)` when no AOI is configured or the client has no focus
    /// (the client receives the unfiltered `current` snapshot).
    fn client_snapshot_for(
        &mut self,
        client: SceneClientId,
        current: &ReplicationSnapshot,
    ) -> Result<Option<ReplicationSnapshot>, SceneNetError> {
        let Some(aoi_config) = self.config.aoi.clone() else {
            return Ok(None);
        };
        let focus = self.aoi_state.focus(client);
        let previous = self.aoi_state.interest(client);
        let Some(interest) =
            scene_aoi::compute_interest(self.runtime.scene(), &aoi_config, focus, &previous)
        else {
            return Ok(None);
        };
        let snapshot = scene_aoi::filter_snapshot_to_interest(current, &interest)?;
        self.aoi_state.set_interest(client, interest);
        self.latest_client_snapshots
            .insert(client, snapshot.clone());
        let capacity = self.config.history_capacity;
        let history = self.client_histories.entry(client).or_default();
        match history.back_mut() {
            Some(back) if back.tick == snapshot.tick => *back = snapshot.clone(),
            _ => {
                history.push_back(snapshot.clone());
                while history.len() > capacity {
                    history.pop_front();
                }
            }
        }
        Ok(Some(snapshot))
    }

    /// Encodes `snapshot` for `client` against `baseline`.
    ///
    /// AOI-filtered clients use their own per-client history; other clients
    /// use the global bounded history (falling back to full when the baseline
    /// was evicted). Returns the encoded bytes and whether it is a delta.
    fn encode_snapshot_for_client(
        &self,
        client: SceneClientId,
        snapshot: &ReplicationSnapshot,
        aoi_filtered: bool,
        baseline: Option<u64>,
    ) -> Result<(Vec<u8>, bool), SceneNetError> {
        if aoi_filtered {
            let base = baseline.and_then(|tick| {
                self.client_histories
                    .get(&client)
                    .and_then(|history| history.iter().rev().find(|entry| entry.tick == tick))
            });
            if let Some(base) = base {
                let delta = compute_delta(base, snapshot).map_err(SceneNetError::Netcode)?;
                let bytes = encode_delta(&delta).map_err(SceneNetError::Netcode)?;
                return Ok((bytes, true));
            }
            let bytes = encode_full(snapshot).map_err(SceneNetError::Netcode)?;
            return Ok((bytes, false));
        }
        let encoded = self
            .history
            .encode_for(baseline, snapshot)
            .map_err(SceneNetError::Netcode)?;
        Ok((encoded.bytes, matches!(encoded.kind, SnapshotKind::Delta)))
    }

    /// Drains the UDP data plane (datagrams, reliable state, handshakes) and
    /// feeds decoded client frames into the normal inbound path.
    fn poll_udp(&mut self, report: &mut SceneServiceReport) -> bool {
        let Some(udp) = self.udp.as_mut() else {
            return false;
        };
        let events = udp.drain();
        let mut any = !events.messages.is_empty() || !events.failed.is_empty();
        for client in events.failed {
            if let Some(udp) = self.udp.as_mut() {
                udp.note_fallback();
            }
            self.notify_udp_disabled(client, report);
        }
        for (client, frame) in events.messages {
            let Some(entry) = self.sessions.get(&client) else {
                continue;
            };
            let Some(conn_id) = entry.online else {
                continue;
            };
            if let Ok((session, message)) = decode_client_message(&frame) {
                match message {
                    ClientMessage::Input { .. } | ClientMessage::Ack { .. } => {
                        self.handle_inbound(conn_id, session, message, report);
                        any = true;
                    }
                    _ => {}
                }
            }
        }
        any
    }

    /// Sends `ServerMessage::UdpDisable` over TLS to the client's live
    /// connection, if any.
    fn notify_udp_disabled(&mut self, client: SceneClientId, report: &mut SceneServiceReport) {
        let conn_id = self.sessions.get(&client).and_then(|entry| entry.online);
        if let Some(conn_id) = conn_id {
            let _ = self.send_server_message(conn_id, &ServerMessage::UdpDisable, report);
        }
    }

    /// Copies UDP counter deltas since the previous report into `report`.
    fn collect_udp_report(&mut self, report: &mut SceneServiceReport) {
        let Some(udp) = self.udp.as_ref() else {
            return;
        };
        let now = udp.stats();
        let previous = self.udp_reported;
        report.udp_enabled = true;
        report.udp_packets_sent = report
            .udp_packets_sent
            .saturating_add(now.packets_sent.saturating_sub(previous.packets_sent));
        report.udp_packets_received = report.udp_packets_received.saturating_add(
            now.packets_received
                .saturating_sub(previous.packets_received),
        );
        report.udp_messages_sent = report
            .udp_messages_sent
            .saturating_add(now.messages_sent.saturating_sub(previous.messages_sent));
        report.udp_messages_received = report.udp_messages_received.saturating_add(
            now.messages_received
                .saturating_sub(previous.messages_received),
        );
        report.udp_fallbacks = report
            .udp_fallbacks
            .saturating_add(now.fallbacks.saturating_sub(previous.fallbacks));
        self.udp_reported = now;
    }

    /// Applies the queued input batch of one recorded tick through the
    /// recorder (which checkpoints, applies, steps and digests the runtime).
    /// Returns `false` when apply or step failed (nothing was recorded and the
    /// runtime was rolled back); command acks are queued in both cases.
    fn do_recording_step(&mut self, report: &mut SceneServiceReport) -> bool {
        let mut batch: Vec<PendingInput> = Vec::new();
        while let Some(pending) = self.pending_inputs.pop_front() {
            if self.sessions.contains_key(&pending.client) {
                batch.push(pending);
            }
        }
        let net_inputs: Vec<NetInput> = batch
            .iter()
            .map(|pending| NetInput {
                client: pending.client.get(),
                payload: pending.payload.clone(),
            })
            .collect();
        let result = {
            let SceneServerService {
                recorder,
                runtime,
                handler,
                ..
            } = self;
            let mut index = 0usize;
            recorder.as_mut().expect("recorder active").record_step(
                runtime,
                &net_inputs,
                |runtime, _client, payload| {
                    let Some(pending) = batch.get(index) else {
                        return Err("recorded input batch is shorter than its inputs".to_owned());
                    };
                    index += 1;
                    if pending.payload != *payload {
                        return Err("recorded input payload mismatch".to_owned());
                    }
                    handler.apply(runtime, pending.client, pending.seq, payload)
                },
            )
        };
        match result {
            Ok(_digest) => {
                for pending in &batch {
                    if let Some(entry) = self.sessions.get_mut(&pending.client) {
                        entry.last_input_seq = entry.last_input_seq.max(pending.seq);
                        entry.queued_max_seq = entry.queued_max_seq.max(entry.last_input_seq);
                    }
                    let conn_id = self
                        .sessions
                        .get(&pending.client)
                        .and_then(|entry| entry.online);
                    if let Some(conn_id) = conn_id {
                        let message = ServerMessage::CommandAck(SceneCommandAck {
                            seq: pending.seq,
                            accepted: true,
                            error: None,
                        });
                        if self.send_server_message(conn_id, &message, report) {
                            report.command_acks += 1;
                        }
                    }
                }
                true
            }
            Err(error) => {
                let (is_handler_failure, failure_client, failure_text) = match &error {
                    trit_replay::NetReplayError::ApplyFailed { client, error, .. } => {
                        (true, Some(*client), error.clone())
                    }
                    other => (false, None, other.to_string()),
                };
                if is_handler_failure {
                    report.handler_failures += 1;
                }
                report.tick_failures += 1;
                report.errors += 1;
                self.last_error = Some(format!("recorded tick failed: {error}"));
                let batch_failure = truncate_scene_text(&failure_text);
                for pending in &batch {
                    if let Some(entry) = self.sessions.get_mut(&pending.client) {
                        entry.queued_max_seq = entry.last_input_seq;
                    }
                    let conn_id = self
                        .sessions
                        .get(&pending.client)
                        .and_then(|entry| entry.online);
                    if let Some(conn_id) = conn_id {
                        let message_text = if Some(pending.client.get()) == failure_client {
                            batch_failure.clone()
                        } else {
                            truncate_scene_text(&format!("input batch rolled back: {failure_text}"))
                        };
                        let message = ServerMessage::CommandAck(SceneCommandAck {
                            seq: pending.seq,
                            accepted: false,
                            error: Some(message_text),
                        });
                        if self.send_server_message(conn_id, &message, report) {
                            report.command_acks += 1;
                        }
                    }
                }
                false
            }
        }
    }

    /// Drops per-session AOI, bandwidth, history and UDP bookkeeping.
    fn cleanup_client_state(&mut self, client: SceneClientId) {
        self.aoi_state.remove(client);
        self.client_histories.remove(&client);
        self.latest_client_snapshots.remove(&client);
        self.bandwidth_state.remove(client);
        if let Some(udp) = self.udp.as_mut() {
            let _ = udp.remove_client(client);
        }
    }

    /// Queues a snapshot (full or delta per client baseline) to every online
    /// session, applying AOI filtering and bandwidth budgets when configured.
    fn broadcast_snapshot(
        &mut self,
        current: &ReplicationSnapshot,
        report: &mut SceneServiceReport,
    ) {
        let clients: Vec<(SceneClientId, SceneConnId)> = self
            .sessions
            .iter()
            .filter_map(|(client, entry)| entry.online.map(|conn_id| (*client, conn_id)))
            .collect();
        let bandwidth_enabled = self.config.bandwidth.is_some();
        for (client, conn_id) in clients {
            let (baseline, acked_input_seq) = match self.sessions.get(&client) {
                Some(entry) if entry.online == Some(conn_id) => (
                    if entry.force_full {
                        None
                    } else {
                        entry.acked_tick
                    },
                    entry.last_input_seq,
                ),
                _ => continue,
            };
            let client_snapshot = match self.client_snapshot_for(client, current) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    report.errors += 1;
                    self.last_error = Some(format!(
                        "aoi snapshot for {client} failed at tick {}: {error}",
                        current.tick
                    ));
                    continue;
                }
            };
            let aoi_filtered = client_snapshot.is_some();
            let snapshot_ref = client_snapshot.as_ref().unwrap_or(current);
            let (encoded, is_delta) =
                match self.encode_snapshot_for_client(client, snapshot_ref, aoi_filtered, baseline)
                {
                    Ok(encoded) => encoded,
                    Err(error) => {
                        report.errors += 1;
                        self.last_error = Some(format!(
                            "encoding snapshot tick {} for {client} failed: {error}",
                            current.tick
                        ));
                        continue;
                    }
                };
            let cost = encoded.len();
            if bandwidth_enabled && !self.bandwidth_state.try_consume(client, cost) {
                report.snapshots_throttled += 1;
                report.bandwidth_bytes_throttled =
                    report.bandwidth_bytes_throttled.saturating_add(cost as u64);
                continue;
            }
            let message = ServerMessage::Snapshot(SceneSnapshot {
                tick: current.tick,
                acked_input_seq,
                encoded,
            });
            if self.send_server_message(conn_id, &message, report) {
                report.snapshots_sent += 1;
                if is_delta {
                    report.snapshot_delta += 1;
                } else {
                    report.snapshot_full += 1;
                }
                if bandwidth_enabled {
                    report.bandwidth_bytes_sent =
                        report.bandwidth_bytes_sent.saturating_add(cost as u64);
                }
                if let Some(entry) = self.sessions.get_mut(&client) {
                    if entry.online == Some(conn_id) {
                        entry.last_sent_tick = entry.last_sent_tick.max(current.tick);
                    }
                }
            }
        }
    }

    /// Applies one accept/worker event to the service state.
    fn handle_event(&mut self, event: SceneEvent, report: &mut SceneServiceReport) {
        match event {
            SceneEvent::Connected {
                conn_id,
                identity,
                commands,
                close,
            } => {
                report.accepted += 1;
                if self.connections.len() >= self.config.max_connections {
                    report.connections_rejected += 1;
                    close.store(true, Ordering::SeqCst);
                    let _ = commands.try_send(SceneConnCommand::Close);
                    return;
                }
                self.connections.insert(
                    conn_id,
                    SceneConnection {
                        identity,
                        commands,
                        close,
                        joined: None,
                    },
                );
            }
            SceneEvent::AcceptFailed => {
                report.auth_failures += 1;
            }
            SceneEvent::Inbound {
                conn_id,
                session,
                message,
            } => {
                self.handle_inbound(conn_id, session, message, report);
            }
            SceneEvent::Closed { conn_id } => {
                self.drop_connection(conn_id, report);
            }
            SceneEvent::Failed { conn_id } => {
                report.connection_errors += 1;
                self.drop_connection(conn_id, report);
            }
            SceneEvent::BadFrame { conn_id } => {
                report.bad_frames += 1;
                self.drop_connection(conn_id, report);
            }
        }
    }

    /// Verifies that a post-join frame came from a joined connection whose
    /// wire session token matches the server-side session still owned by this
    /// connection. On failure sends the appropriate `Reject` and returns
    /// `None`; nothing reaches the handler or session state.
    fn bind_session(
        &mut self,
        conn_id: SceneConnId,
        joined: Option<(SceneClientId, SceneSessionToken)>,
        wire_session: SceneSessionToken,
        seq: Option<u64>,
        report: &mut SceneServiceReport,
    ) -> Option<SceneClientId> {
        let Some((client, bound_session)) = joined else {
            self.send_reject(conn_id, seq, SceneRejectCode::UnexpectedMessage, report);
            return None;
        };
        if wire_session != bound_session {
            self.send_reject(conn_id, seq, SceneRejectCode::BadSession, report);
            return None;
        }
        let Some(entry) = self.sessions.get(&client) else {
            self.send_reject(conn_id, seq, SceneRejectCode::BadSession, report);
            return None;
        };
        if entry.session != bound_session || entry.online != Some(conn_id) {
            self.send_reject(conn_id, seq, SceneRejectCode::BadSession, report);
            return None;
        }
        Some(client)
    }

    /// Processes one decoded client frame received on `conn_id`.
    fn handle_inbound(
        &mut self,
        conn_id: SceneConnId,
        session: SceneSessionToken,
        message: ClientMessage,
        report: &mut SceneServiceReport,
    ) {
        let Some(connection) = self.connections.get(&conn_id) else {
            // Event from a connection the service already forgot (takeover,
            // backpressure close, local close): ignore.
            return;
        };
        let identity = connection.identity.clone();
        let joined = connection.joined;
        match message {
            ClientMessage::Join { name } => {
                if joined.is_some() {
                    self.send_reject(conn_id, None, SceneRejectCode::UnexpectedMessage, report);
                    return;
                }
                self.handle_join(conn_id, &identity, name, None, report);
            }
            ClientMessage::JoinResume { name, resume_tick } => {
                if joined.is_some() {
                    self.send_reject(conn_id, None, SceneRejectCode::UnexpectedMessage, report);
                    return;
                }
                self.handle_join(conn_id, &identity, name, Some(resume_tick), report);
            }
            ClientMessage::Input { seq, payload } => {
                let Some(client) = self.bind_session(conn_id, joined, session, Some(seq), report)
                else {
                    return;
                };
                self.handle_input(conn_id, client, seq, payload, report);
            }
            ClientMessage::Ack { tick } => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_ack(client, tick, report);
            }
            ClientMessage::RequestFull => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_request_full(conn_id, client, report);
            }
            ClientMessage::Leave => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_leave(conn_id, client, report);
            }
            ClientMessage::UdpOffer { addr } => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_udp_offer(conn_id, client, addr, report);
            }
            ClientMessage::UdpDisable => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_udp_disable(client);
            }
        }
    }

    /// Processes `UdpOffer`: allocates a reliable connection id, registers the
    /// peer and answers with `UdpAccept` over TLS.
    fn handle_udp_offer(
        &mut self,
        conn_id: SceneConnId,
        client: SceneClientId,
        addr: SocketAddr,
        report: &mut SceneServiceReport,
    ) {
        let Some(session) = self.sessions.get(&client).map(|entry| entry.session) else {
            return;
        };
        let Some(udp) = self.udp.as_mut() else {
            self.send_reject(conn_id, None, SceneRejectCode::UnexpectedMessage, report);
            return;
        };
        match udp.on_offer(client, session, addr) {
            Ok((udp_conn_id, server_addr)) => {
                let message = ServerMessage::UdpAccept {
                    conn_id: udp_conn_id,
                    addr: server_addr,
                };
                let _ = self.send_server_message(conn_id, &message, report);
            }
            Err(code) => self.send_reject(conn_id, None, code, report),
        }
    }

    /// Processes the client's TLS `UdpDisable`: drops the UDP peer and counts
    /// the fallback.
    fn handle_udp_disable(&mut self, client: SceneClientId) {
        if let Some(udp) = self.udp.as_mut() {
            if udp.remove_client(client) {
                udp.note_fallback();
            }
        }
    }

    fn allocate_client_id(&mut self) -> Option<SceneClientId> {
        let client = SceneClientId::new(self.next_client_id)?;
        self.next_client_id = self.next_client_id.checked_add(1).unwrap_or(0);
        Some(client)
    }

    fn allocate_session_token(&mut self) -> Option<SceneSessionToken> {
        let session = SceneSessionToken::new(self.next_session_token)?;
        self.next_session_token = self.next_session_token.checked_add(1).unwrap_or(0);
        Some(session)
    }

    /// Returns the latest replication snapshot, building and remembering the
    /// current scene state at the current tick when no snapshot exists yet.
    fn ensure_join_snapshot(&mut self) -> Result<ReplicationSnapshot, SceneNetError> {
        if let Some(snapshot) = &self.last_snapshot {
            return Ok(snapshot.clone());
        }
        let tick = self.runtime.time().tick;
        let snapshot = self
            .config
            .replication
            .build_snapshot(self.runtime.scene(), tick)?;
        self.history.push(snapshot.clone())?;
        self.last_snapshot = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// Processes a `Join` / `JoinResume` on an unjoined connection: resumes
    /// the live session of the same authenticated identity (online takeover or
    /// lease) or creates a fresh session.
    fn handle_join(
        &mut self,
        conn_id: SceneConnId,
        identity: &str,
        name: String,
        resume_tick: Option<u64>,
        report: &mut SceneServiceReport,
    ) {
        if name.len() > MAX_SCENE_NAME_BYTES {
            self.send_reject(conn_id, None, SceneRejectCode::NameTooLong, report);
            return;
        }
        let now_tick = self.runtime.time().tick;
        if let Some(&client) = self.identity_index.get(identity) {
            let expired = self
                .leases
                .get(&client)
                .is_some_and(|lease| lease.is_expired(now_tick));
            if expired {
                self.expire_lease(client, report);
            }
        }
        if let Some(&client) = self.identity_index.get(identity) {
            if self.sessions.contains_key(&client) {
                self.resume_session(conn_id, identity, client, resume_tick, report);
                return;
            }
        }
        if self.sessions.len() >= self.config.max_clients {
            self.send_reject(conn_id, None, SceneRejectCode::ServerFull, report);
            return;
        }
        let snapshot = match self.ensure_join_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("building join snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        let Some(client_id) = self.allocate_client_id() else {
            self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
            return;
        };
        let Some(session) = self.allocate_session_token() else {
            self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
            return;
        };
        self.cleanup_client_state(client_id);
        let join_snapshot = match self.client_snapshot_for(client_id, &snapshot) {
            Ok(Some(filtered)) => filtered,
            Ok(None) => snapshot.clone(),
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("building filtered join snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        let encoded_full = match encode_full(&join_snapshot) {
            Ok(bytes) => bytes,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("encoding join snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        if let Some(budget) = self.config.bandwidth {
            self.bandwidth_state
                .add_client(client_id, &budget, self.config.tick_interval_ns);
        }
        let welcome = SceneWelcome {
            client_id,
            session,
            resumed: false,
            tick: now_tick,
        };
        self.sessions.insert(
            client_id,
            SceneSessionEntry {
                identity: identity.to_owned(),
                name,
                session,
                online: Some(conn_id),
                last_input_seq: 0,
                queued_max_seq: 0,
                acked_tick: None,
                last_sent_tick: 0,
                force_full: true,
                force_full_after: None,
            },
        );
        self.identity_index.insert(identity.to_owned(), client_id);
        if let Some(connection) = self.connections.get_mut(&conn_id) {
            connection.joined = Some((client_id, session));
        }
        report.joins += 1;
        if !self.send_server_message(conn_id, &ServerMessage::Welcome(welcome), report) {
            return;
        }
        let message = ServerMessage::Snapshot(SceneSnapshot {
            tick: join_snapshot.tick,
            acked_input_seq: 0,
            encoded: encoded_full,
        });
        if self.send_server_message(conn_id, &message, report) {
            report.snapshots_sent += 1;
            report.snapshot_full += 1;
            if let Some(entry) = self.sessions.get_mut(&client_id) {
                if entry.online == Some(conn_id) {
                    entry.last_sent_tick = entry.last_sent_tick.max(join_snapshot.tick);
                }
            }
        }
    }

    /// Resumes an existing session (online or leased) for a new connection of
    /// the same authenticated identity: takes over from any previous
    /// connection, clears the lease, keeps client id, session, display name,
    /// `last_input_seq` and `acked_tick`.
    ///
    /// When `resume_tick` is given, `resume_tick <= last_sent_tick`, the latest
    /// snapshot is newer than `resume_tick` and the baseline snapshot at
    /// `resume_tick` is still retained (global history for unfiltered clients,
    /// per-client history for AOI-filtered clients), the client receives an
    /// immediate **delta** against that baseline; otherwise it receives a full
    /// snapshot. `force_full` stays set so subsequent snapshots are full until
    /// the client acknowledges the resume snapshot.
    fn resume_session(
        &mut self,
        conn_id: SceneConnId,
        identity: &str,
        client_id: SceneClientId,
        resume_tick: Option<u64>,
        report: &mut SceneServiceReport,
    ) {
        let (session, last_input_seq, previous, last_sent_tick) =
            match self.sessions.get(&client_id) {
                Some(entry) => (
                    entry.session,
                    entry.last_input_seq,
                    entry.online,
                    entry.last_sent_tick,
                ),
                None => return,
            };
        let snapshot = match self.ensure_join_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("building resume snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        let client_filtered = match self.client_snapshot_for(client_id, &snapshot) {
            Ok(filtered) => filtered,
            Err(error) => {
                report.errors += 1;
                self.last_error =
                    Some(format!("building filtered resume snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        let aoi_filtered = client_filtered.is_some();
        let target_snapshot = client_filtered.as_ref().unwrap_or(&snapshot);
        let mut delta_bytes: Option<Vec<u8>> = None;
        if let Some(rt) = resume_tick {
            if rt <= last_sent_tick && target_snapshot.tick > rt {
                let base = if aoi_filtered {
                    self.client_histories
                        .get(&client_id)
                        .and_then(|history| history.iter().rev().find(|entry| entry.tick == rt))
                } else {
                    self.history.get(rt)
                };
                if let Some(base) = base {
                    if let Ok(delta) = compute_delta(base, target_snapshot) {
                        if let Ok(bytes) = encode_delta(&delta) {
                            delta_bytes = Some(bytes);
                        }
                    }
                }
            }
        }
        let (encoded, is_delta) = match delta_bytes {
            Some(bytes) => (bytes, true),
            None => match encode_full(target_snapshot) {
                Ok(bytes) => (bytes, false),
                Err(error) => {
                    report.errors += 1;
                    self.last_error = Some(format!("encoding resume snapshot failed: {error}"));
                    self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                    return;
                }
            },
        };
        if let Some(old_conn) = previous {
            if old_conn != conn_id && self.close_worker_without_policy(old_conn).is_some() {
                report.disconnected += 1;
            }
        }
        self.leases.remove(&client_id);
        if let Some(udp) = self.udp.as_mut() {
            let _ = udp.remove_client(client_id);
        }
        let welcome = SceneWelcome {
            client_id,
            session,
            resumed: true,
            tick: self.runtime.time().tick,
        };
        if let Some(entry) = self.sessions.get_mut(&client_id) {
            entry.online = Some(conn_id);
            entry.force_full = true;
            entry.force_full_after = None;
        }
        if let Some(connection) = self.connections.get_mut(&conn_id) {
            connection.joined = Some((client_id, session));
        }
        self.identity_index.insert(identity.to_owned(), client_id);
        report.reconnects += 1;
        if !self.send_server_message(conn_id, &ServerMessage::Welcome(welcome), report) {
            return;
        }
        let message = ServerMessage::Snapshot(SceneSnapshot {
            tick: target_snapshot.tick,
            acked_input_seq: last_input_seq,
            encoded,
        });
        if self.send_server_message(conn_id, &message, report) {
            report.snapshots_sent += 1;
            if is_delta {
                report.snapshot_delta += 1;
            } else {
                report.snapshot_full += 1;
            }
            if let Some(entry) = self.sessions.get_mut(&client_id) {
                if entry.online == Some(conn_id) {
                    entry.last_sent_tick = entry.last_sent_tick.max(target_snapshot.tick);
                }
            }
        }
    }

    /// Applies one session-bound input: sequence check, payload validation,
    /// input validator hook, optional recording queue and handler invocation
    /// with `CommandAck`.
    fn handle_input(
        &mut self,
        conn_id: SceneConnId,
        client: SceneClientId,
        seq: u64,
        payload: ComponentValue,
        report: &mut SceneServiceReport,
    ) {
        report.inputs += 1;
        let last = self
            .sessions
            .get(&client)
            .map_or(0, |entry| entry.last_input_seq.max(entry.queued_max_seq));
        if seq <= last {
            self.send_reject(conn_id, Some(seq), SceneRejectCode::StaleSequence, report);
            return;
        }
        if payload.validate().is_err() {
            self.send_reject(conn_id, Some(seq), SceneRejectCode::InvalidPayload, report);
            return;
        }
        if let Some(validator) = self.validator.as_mut() {
            if let Err(message) = validator.validate(&self.runtime, client, seq, &payload) {
                report.policy_rejects += 1;
                let text = if message.is_empty() {
                    SceneRejectCode::PolicyRejected.message().to_owned()
                } else {
                    truncate_scene_text(&message)
                };
                let rejection = ServerMessage::Reject(SceneRejection {
                    seq: Some(seq),
                    code: SceneRejectCode::PolicyRejected,
                    message: text,
                });
                if self.send_server_message(conn_id, &rejection, report) {
                    report.rejects += 1;
                }
                return;
            }
        }
        if self.recorder.is_some() {
            if let Some(entry) = self.sessions.get_mut(&client) {
                if entry.online == Some(conn_id) {
                    entry.queued_max_seq = entry.queued_max_seq.max(seq);
                }
            }
            self.pending_inputs.push_back(PendingInput {
                client,
                seq,
                payload,
            });
            return;
        }
        let outcome = self.handler.apply(&mut self.runtime, client, seq, &payload);
        match outcome {
            Ok(()) => {
                if let Some(entry) = self.sessions.get_mut(&client) {
                    if entry.online == Some(conn_id) {
                        entry.last_input_seq = seq;
                        entry.queued_max_seq = entry.queued_max_seq.max(seq);
                    }
                }
                let message = ServerMessage::CommandAck(SceneCommandAck {
                    seq,
                    accepted: true,
                    error: None,
                });
                if self.send_server_message(conn_id, &message, report) {
                    report.command_acks += 1;
                }
            }
            Err(error) => {
                report.handler_failures += 1;
                let message = ServerMessage::CommandAck(SceneCommandAck {
                    seq,
                    accepted: false,
                    error: Some(truncate_scene_text(&error)),
                });
                if self.send_server_message(conn_id, &message, report) {
                    report.command_acks += 1;
                }
            }
        }
    }

    /// Applies one session-bound ack: monotonic, bounded by `last_sent_tick`.
    fn handle_ack(&mut self, client: SceneClientId, tick: u64, report: &mut SceneServiceReport) {
        report.acks += 1;
        let Some(entry) = self.sessions.get_mut(&client) else {
            return;
        };
        if tick > entry.last_sent_tick {
            return;
        }
        entry.acked_tick = Some(entry.acked_tick.map_or(tick, |previous| previous.max(tick)));
        if entry.force_full_after.is_none_or(|minimum| tick >= minimum) {
            entry.force_full = false;
            entry.force_full_after = None;
        }
    }

    /// Handles `RequestFull`: forces full snapshots and immediately queues a
    /// full snapshot of the latest snapshot (AOI-filtered for focused clients).
    /// The reply bypasses bandwidth budgets.
    fn handle_request_full(
        &mut self,
        conn_id: SceneConnId,
        client: SceneClientId,
        report: &mut SceneServiceReport,
    ) {
        report.request_full += 1;
        if let Some(entry) = self.sessions.get_mut(&client) {
            entry.force_full = true;
            entry.force_full_after = None;
        }
        let Some(snapshot) = self.last_snapshot.clone() else {
            return;
        };
        let client_snapshot = match self.client_snapshot_for(client, &snapshot) {
            Ok(Some(filtered)) => filtered,
            Ok(None) => snapshot.clone(),
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!(
                    "building full snapshot for {client} failed: {error}"
                ));
                return;
            }
        };
        let acked_input_seq = self
            .sessions
            .get(&client)
            .map_or(0, |entry| entry.last_input_seq);
        let encoded = match encode_full(&client_snapshot) {
            Ok(bytes) => bytes,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!(
                    "encoding full snapshot tick {} for {client} failed: {error}",
                    client_snapshot.tick
                ));
                return;
            }
        };
        let message = ServerMessage::Snapshot(SceneSnapshot {
            tick: client_snapshot.tick,
            acked_input_seq,
            encoded,
        });
        if self.send_server_message(conn_id, &message, report) {
            report.snapshots_sent += 1;
            report.snapshot_full += 1;
            if let Some(entry) = self.sessions.get_mut(&client) {
                if entry.online == Some(conn_id) {
                    entry.last_sent_tick = entry.last_sent_tick.max(client_snapshot.tick);
                }
            }
        }
    }

    /// Handles `Leave`: removes the session and lease immediately and closes
    /// the connection.
    fn handle_leave(
        &mut self,
        conn_id: SceneConnId,
        client: SceneClientId,
        report: &mut SceneServiceReport,
    ) {
        report.leaves += 1;
        self.remove_session(client);
        self.drop_connection(conn_id, report);
    }

    /// Closes and forgets one connection, applying the lease/leave policy to
    /// its joined session when this connection still owns it.
    fn drop_connection(&mut self, conn_id: SceneConnId, report: &mut SceneServiceReport) {
        let Some(connection) = self.close_worker_without_policy(conn_id) else {
            return;
        };
        report.disconnected += 1;
        let Some((client, session)) = connection.joined else {
            return;
        };
        let Some(entry) = self.sessions.get(&client) else {
            return;
        };
        if entry.online != Some(conn_id) {
            // The session was already resumed by another connection.
            return;
        }
        let identity = entry.identity.clone();
        let name = entry.name.clone();
        if self.config.lease_ticks == 0 {
            report.leaves += 1;
            self.remove_session(client);
        } else {
            let tick = self.runtime.time().tick;
            let lease = SceneLeaseRecord {
                identity,
                client,
                session,
                name,
                disconnected_at_tick: tick,
                expires_at_tick: tick.saturating_add(self.config.lease_ticks),
            };
            if let Some(entry) = self.sessions.get_mut(&client) {
                entry.online = None;
                entry.force_full = true;
                entry.force_full_after = None;
            }
            self.leases.insert(client, lease);
            report.leases_created += 1;
        }
        if let Some(udp) = self.udp.as_mut() {
            let _ = udp.remove_client(client);
        }
    }

    /// Removes a tracked connection and tells its worker to stop, without
    /// touching session state. Returns the removed connection.
    fn close_worker_without_policy(&mut self, conn_id: SceneConnId) -> Option<SceneConnection> {
        let connection = self.connections.remove(&conn_id)?;
        connection.close.store(true, Ordering::SeqCst);
        let _ = connection.commands.try_send(SceneConnCommand::Close);
        Some(connection)
    }

    /// Removes a session and its lease and forgets all service-side
    /// bookkeeping for it. The runtime scene is not modified.
    fn remove_session(&mut self, client: SceneClientId) {
        self.leases.remove(&client);
        if let Some(entry) = self.sessions.remove(&client) {
            if self.identity_index.get(&entry.identity) == Some(&client) {
                self.identity_index.remove(&entry.identity);
            }
        }
        self.cleanup_client_state(client);
    }

    /// Removes an expired lease and its session and counts the expiry.
    fn expire_lease(&mut self, client: SceneClientId, report: &mut SceneServiceReport) {
        if self.leases.remove(&client).is_none() {
            return;
        }
        if let Some(entry) = self.sessions.remove(&client) {
            if self.identity_index.get(&entry.identity) == Some(&client) {
                self.identity_index.remove(&entry.identity);
            }
        }
        self.cleanup_client_state(client);
        report.leases_expired += 1;
    }

    /// Tries to queue one already-encoded scene frame to a connection worker.
    fn try_deliver(&mut self, conn_id: SceneConnId, frame: Vec<u8>) -> Delivery {
        let Some(connection) = self.connections.get(&conn_id) else {
            return Delivery::Gone;
        };
        match connection.commands.try_send(SceneConnCommand::Send(frame)) {
            Ok(()) => Delivery::Sent,
            Err(TrySendError::Full(_)) => Delivery::Full,
            Err(TrySendError::Disconnected(_)) => Delivery::Gone,
        }
    }

    /// Queues one already-encoded scene frame; on failure closes the
    /// connection through the normal disconnect policy and returns `false`.
    fn send_or_drop(
        &mut self,
        conn_id: SceneConnId,
        frame: Vec<u8>,
        report: &mut SceneServiceReport,
    ) -> bool {
        match self.try_deliver(conn_id, frame) {
            Delivery::Sent => true,
            Delivery::Full => {
                report.backpressure_disconnects += 1;
                self.drop_connection(conn_id, report);
                false
            }
            Delivery::Gone => {
                self.drop_connection(conn_id, report);
                false
            }
        }
    }

    /// Encodes and queues one server message. Data-plane-eligible messages
    /// (`Snapshot`, `CommandAck`, `Reject`) travel through the reliable UDP
    /// connection when the client's UDP data plane is active and fall back to
    /// TLS (with `UdpDisable`) on send failure. Encoding failures are recorded
    /// as internal errors.
    fn send_server_message(
        &mut self,
        conn_id: SceneConnId,
        message: &ServerMessage,
        report: &mut SceneServiceReport,
    ) -> bool {
        let frame = match encode_server_message(message) {
            Ok(frame) => frame,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("encoding server message failed: {error}"));
                return false;
            }
        };
        let data_plane_eligible = matches!(
            message,
            ServerMessage::Snapshot(_) | ServerMessage::CommandAck(_) | ServerMessage::Reject(_)
        );
        if data_plane_eligible {
            let client = self
                .connections
                .get(&conn_id)
                .and_then(|connection| connection.joined)
                .map(|(client, _)| client);
            if let Some(client) = client {
                let active = self.udp.as_ref().is_some_and(|udp| udp.is_active(client));
                if active {
                    let sent = self
                        .udp
                        .as_mut()
                        .is_some_and(|udp| udp.send_frame(client, &frame).is_ok());
                    if sent {
                        return true;
                    }
                    if let Some(udp) = self.udp.as_mut() {
                        udp.note_fallback();
                    }
                    if let Ok(disable_frame) = encode_server_message(&ServerMessage::UdpDisable) {
                        let _ = self.send_or_drop(conn_id, disable_frame, report);
                    }
                }
            }
        }
        self.send_or_drop(conn_id, frame, report)
    }

    /// Queues a `Reject` with a static code message and counts it.
    fn send_reject(
        &mut self,
        conn_id: SceneConnId,
        seq: Option<u64>,
        code: SceneRejectCode,
        report: &mut SceneServiceReport,
    ) {
        let message = ServerMessage::Reject(SceneRejection {
            seq,
            code,
            message: code.message().to_owned(),
        });
        if self.send_server_message(conn_id, &message, report) {
            report.rejects += 1;
        }
    }
}

impl Drop for SceneServerService {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_config_validation_and_defaults() {
        let ok = SceneServerConfig::default();
        assert_eq!(ok.tick_interval_ns, DEFAULT_SCENE_TICK_INTERVAL_NS);
        assert_eq!(ok.tick_interval_ns, 16_666_666);
        assert_eq!(ok.lease_ticks, DEFAULT_SCENE_LEASE_TICKS);
        assert_eq!(ok.max_connections, DEFAULT_SCENE_MAX_CONNECTIONS);
        assert_eq!(ok.max_clients, DEFAULT_SCENE_MAX_CLIENTS);
        assert_eq!(ok.outbox_capacity, DEFAULT_SCENE_OUTBOX_CAPACITY);
        assert_eq!(ok.history_capacity, DEFAULT_SCENE_HISTORY_CAPACITY);
        assert_eq!(ok.replication, ReplicationFilter::All);
        assert!(ok.validate().is_ok());

        let zero_lease = SceneServerConfig {
            lease_ticks: 0,
            ..ok.clone()
        };
        assert!(zero_lease.validate().is_ok());

        let bad = [
            SceneServerConfig {
                tick_interval_ns: 0,
                ..ok.clone()
            },
            SceneServerConfig {
                tick_interval_ns: u64::MAX,
                ..ok.clone()
            },
            SceneServerConfig {
                max_connections: 0,
                ..ok.clone()
            },
            SceneServerConfig {
                max_clients: 0,
                ..ok.clone()
            },
            SceneServerConfig {
                outbox_capacity: 0,
                ..ok.clone()
            },
            SceneServerConfig {
                history_capacity: 0,
                ..ok.clone()
            },
            SceneServerConfig {
                history_capacity: MAX_HISTORY_CAPACITY + 1,
                ..ok
            },
        ];
        for (index, config) in bad.iter().enumerate() {
            assert!(
                matches!(config.validate(), Err(SceneNetError::Config(_))),
                "config {index} should be rejected"
            );
        }
    }

    #[test]
    fn stats_record_saturates_and_accumulates() {
        let mut stats = SceneServiceStats::default();
        let report = SceneServiceReport {
            accepted: 2,
            joins: 1,
            ticks: 3,
            snapshot_delta: 4,
            errors: 1,
            ..SceneServiceReport::default()
        };
        stats.record(&report);
        stats.record(&report);
        assert_eq!(stats.accepted, 4);
        assert_eq!(stats.joins, 2);
        assert_eq!(stats.ticks, 6);
        assert_eq!(stats.snapshot_delta, 8);
        assert_eq!(stats.errors, 2);
        assert_eq!(stats.reconnects, 0);

        let mut saturated = SceneServiceStats {
            accepted: u64::MAX,
            ..SceneServiceStats::default()
        };
        saturated.record(&report);
        assert_eq!(saturated.accepted, u64::MAX);
        assert_eq!(saturated.ticks, 3);
    }

    #[test]
    fn lease_expiry_boundary_and_saturation() {
        let lease = SceneLeaseRecord {
            identity: "alice".to_owned(),
            client: SceneClientId::new(7).unwrap(),
            session: SceneSessionToken::new(3).unwrap(),
            name: "Alice".to_owned(),
            disconnected_at_tick: 100,
            expires_at_tick: 103,
        };
        assert!(!lease.is_expired(100));
        assert!(!lease.is_expired(102));
        assert!(lease.is_expired(103));
        assert_eq!(lease.remaining_ticks(100), 3);
        assert_eq!(lease.remaining_ticks(102), 1);
        assert_eq!(lease.remaining_ticks(103), 0);

        let saturated = SceneLeaseRecord {
            expires_at_tick: u64::MAX,
            disconnected_at_tick: u64::MAX - 1,
            ..lease
        };
        assert!(!saturated.is_expired(u64::MAX - 1));
        assert!(saturated.is_expired(u64::MAX));
    }

    #[test]
    fn truncate_scene_text_respects_utf8_boundaries() {
        assert_eq!(truncate_scene_text("short"), "short");
        let exact = "a".repeat(MAX_SCENE_TEXT_BYTES);
        assert_eq!(truncate_scene_text(&exact).len(), MAX_SCENE_TEXT_BYTES);
        let long = "é".repeat(MAX_SCENE_TEXT_BYTES);
        let truncated = truncate_scene_text(&long);
        assert!(truncated.len() <= MAX_SCENE_TEXT_BYTES);
        assert!(truncated.is_char_boundary(truncated.len()));
        assert!(truncated.len() > MAX_SCENE_TEXT_BYTES - 2);
    }

    #[test]
    fn resource_handler_names_follow_the_client_id_format() {
        let mut runtime = SceneRuntime::new(trit_scene::Scene::new(), 16_666_666).unwrap();
        let client = SceneClientId::new(12).unwrap();
        let mut handler = ResourceInputHandler::new();
        assert_eq!(ResourceInputHandler::resource_name(client), "net.input.12");
        let payload = ComponentValue::Vec3i([1, 2, 3]);
        handler.apply(&mut runtime, client, 1, &payload).unwrap();
        assert_eq!(runtime.resources().get("net.input.12"), Some(&payload));
    }
}
