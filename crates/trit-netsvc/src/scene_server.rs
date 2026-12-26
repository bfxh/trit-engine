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

mod config;
mod conn;
mod report;
mod service_api;
mod service_delivery;
mod service_drive;
mod service_events;
mod service_sessions;
mod service_snapshot;

use self::config::*;
pub use self::config::{
    ResourceInputHandler, SceneInputHandler, SceneServerConfig, DEFAULT_SCENE_HISTORY_CAPACITY,
    DEFAULT_SCENE_LEASE_TICKS, DEFAULT_SCENE_MAX_CLIENTS, DEFAULT_SCENE_MAX_CONNECTIONS,
    DEFAULT_SCENE_OUTBOX_CAPACITY, DEFAULT_SCENE_TICK_INTERVAL_NS, MAX_SCENE_TICK_INTERVAL_NS,
};
use self::conn::*;
pub use self::report::{SceneClientInfo, SceneLeaseRecord, SceneServiceReport, SceneServiceStats};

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
