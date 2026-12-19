//! Authoritative server service: a runnable TCP/TLS loop over `trit-link`
//! (`AuthoritativeServer`), `trit-secure` (`SecureServer`/`SecureConnection`),
//! session leases and reconnect.
//!
//! # Threading and blocking model
//!
//! `trit-secure` is a strictly blocking transport without non-blocking or
//! split read/write APIs, and `trit-netsvc` must not require changes to it.
//! The service therefore runs three kinds of threads around the caller-owned
//! [`ServerService`]:
//!
//! * **Accept thread** (`trit-netsvc-accept`): loops on
//!   [`SecureServer::accept`], which performs the TLS handshake, mandatory
//!   mutual-TLS client-certificate verification (when the listener was built
//!   with an mTLS constructor) and the PSK/password authentication exchange.
//!   Because `accept` is blocking and serial, one slow handshake stalls new
//!   accepts for at most `SecureConfig::handshake_timeout` (inherent to
//!   `trit-secure`); failed handshakes are counted in
//!   [`ServiceReport::auth_failures`] and never stop the listener.
//! * **Connection worker thread** (`trit-netsvc-conn-<id>`), one per accepted
//!   connection: owns the [`SecureConnection`], drains queued outbound
//!   `trit-link` messages, calls `recv_message` and forwards received frames
//!   and termination events to the service over a bounded channel.
//!   `recv_message` blocks up to the connection's steady-state
//!   `SecureConfig::io_timeout`; that timeout is also the worst-case latency
//!   for noticing queued outbound frames and for reacting to a service-side
//!   close. **Configure `SecureConfig::io_timeout` to a small value (for
//!   example 10–50 ms) for interactive service loops**; the default of 5 s
//!   works but makes snapshot delivery and shutdown sluggish. A read timeout
//!   in the middle of a link frame is reported by `trit-link` as a framing
//!   error and closes the connection; normal single-frame writes arrive
//!   atomically, so this only affects peers that stall mid-frame.
//! * **Service thread** (the caller's thread): owns the
//!   [`AuthoritativeServer`], the connection table, sessions, leases and
//!   statistics. It never touches sockets directly; it consumes worker/accept
//!   events and performs ticks.
//!
//! # Driving the loop
//!
//! Time and ticks are driven explicitly by the caller; nothing ticks on its
//! own. Three entry points are provided:
//!
//! * [`ServerService::poll`] with a wait budget: drains all queued events,
//!   performs every scheduled tick that is due (`Instant::now() >=
//!   next_tick`), and returns as soon as any activity happened or the budget
//!   elapsed. While waiting it sleeps on the event channel until an event
//!   arrives or the next scheduled tick is due, whichever is first.
//! * [`ServerService::step_once`]: non-blocking pump of all queued events
//!   followed by exactly one authority tick, snapshot broadcast and lease
//!   expiry, then re-anchors the tick schedule to `now + tick_interval`. This
//!   is the deterministic tick driver for tests and fixed-step callers.
//! * [`ServerService::run`] with an `&AtomicBool` shutdown flag: loops on
//!   `poll` in slices no longer than 10 ms (and no longer than
//!   `tick_interval`) until the flag is set, then shuts down and returns the
//!   cumulative statistics.
//!
//! Scheduled ticks are spaced by [`ServerServiceConfig::tick_interval`], which
//! defaults to the `trit-link` default fixed step (`1_000_000_000 / 60` ns).
//! A single `poll` call catches up at most 16 overdue ticks and then
//! re-anchors the schedule to `now + tick_interval`, so a long pause never
//! produces an unbounded burst of ticks.
//!
//! # Protocol flow
//!
//! After `trit-secure` authenticated the connection, its identity is
//! [`SecureConnection::peer_identity`] — the authenticated PSK or password
//! username (mTLS listeners additionally verified the client certificate
//! before the username exchange). The worker then carries `trit-link` frames:
//!
//! * `Hello { name }` → validated through `AuthoritativeServer::hello`
//!   (counted in `handshakes`); an invalid name is answered with `Reject`
//!   (`NameTooLong`).
//! * `Join { client: NONE, name }` →
//!   * **Fresh join**: `AuthoritativeServer::handle_message(Join)` returns
//!     `Welcome` + `Snapshot`, which are queued to the client; the session is
//!     recorded under the authenticated identity (`joins`).
//!   * **Reconnect**: if the authenticated identity already owns a live
//!     session (online on another connection or retained as a lease), the
//!     session is resumed: the previous connection of that identity (if any)
//!     is closed, the lease is cleared, and the client receives the
//!     **original `Welcome`** (same `ClientId`, `SessionToken`, body and
//!     `Welcome::tick`) followed by a freshly built full snapshot
//!     (`reconnects`). `Replica::apply_welcome` treats the identical welcome
//!     as an idempotent no-op, so the client keeps its replica and predictor
//!     state (pending inputs, sequence counter) across the reconnect, and
//!     `Predictor::on_snapshot` reconciles the next snapshot normally.
//!   * A claimed non-zero `client` id or any authority refusal is answered
//!     with the authority's `Reject`.
//! * `Input` → only accepted from a joined connection and only when the
//!   `(client, session)` pair equals the connection's own session; an
//!   unjoined connection is refused with `Reject` (`UnexpectedMessage`) and a
//!   mismatched pair with `Reject` (`BadSession`), and nothing reaches the
//!   authority. Valid inputs go through
//!   `AuthoritativeServer::handle_message(Input)` (queue or `Reject`);
//!   applied commands are reported back as `CommandAck` messages taken from
//!   the tick report. `Action::Disconnect` removes the session immediately and
//!   closes the connection.
//! * `Ack` → same connection binding rules, then
//!   `AuthoritativeServer::handle_message(Ack)`.
//! * `Leave` → same binding rules, then the session is removed immediately
//!   (no lease) and the connection is closed.
//! * Any server-to-client message type or malformed request is refused by the
//!   authority with `Reject` (`UnexpectedMessage`) and counted in `rejects`;
//!   the connection stays open. Framing errors, oversized frames, TLS/IO
//!   failures and outbound queue overflow close only the offending connection
//!   and are counted (`connection_errors` / `backpressure_disconnects`).
//!
//! # Disconnect, lease and reconnect semantics
//!
//! A transport loss (clean TLS close, EOF, TLS or framing error, write
//! failure, backpressure close) of a joined connection does **not** call
//! `leave` immediately when [`ServerServiceConfig::lease_ticks`] is non-zero:
//! the session stays in the authority (its body remains in the world, other
//! players still see it and the idle policy applies as usual) and a
//! [`LeaseRecord`] is stored for it. The lease is usable while
//! `current_tick < expires_at_tick` with
//! `expires_at_tick = disconnected_at_tick + lease_ticks`, and it expires
//! after the first authority tick `T >= expires_at_tick`
//! ([`LeaseRecord::is_expired`]), which calls `leave`, despawns the body and
//! clears the identity binding (`leases_expired`). With `lease_ticks == 0` a
//! disconnect leaves the authority immediately.
//!
//! The reconnect key is the **authenticated username** from `trit-secure`,
//! not the link display name: a connection that authenticated as `alice`
//! resumes `alice`'s leased or online session even if its `Join.name`
//! differs (the original display name is kept), while `bob` sending
//! `Join { name: "alice" }` gets a fresh session of his own. Because a
//! reconnect is authenticated again on a new TLS connection with the same
//! credentials, the session token (a predictable counter, not a credential)
//! never authorizes a resume by itself.
//!
//! # Security notes and limits
//!
//! * Every connection must complete TLS (plus application authentication, and
//!   mTLS when the listener requires it) inside [`SecureServer::accept`]
//!   before any link frame is read.
//! * Messages are bound to the connection's own session: `Input`, `Ack` and
//!   `Leave` naming another client id or session token are rejected, so a
//!   connected client cannot drive another player's body even though link
//!   session tokens are sequential and guessable.
//! * `max_connections` bounds authenticated connections tracked by the
//!   service; excess connections are closed immediately and counted in
//!   `connections_rejected`. `outbox_capacity` bounds queued outbound link
//!   messages per connection; a connection whose outbox is full is closed
//!   (and enters the lease policy if it had joined) and counted in
//!   `backpressure_disconnects`. Inbound frame size limits come from
//!   `SecureConfig::limits` of the supplied [`SecureServer`]: configure
//!   `limits` at least as large as `ServerConfig::outbound_limits()` so
//!   snapshots fit the outbound cap.
//! * No message is ever sent to a leased session; snapshots built for leased
//!   sessions are discarded, and `CommandAck`s for a leased session are
//!   dropped. Ticks continue for leased sessions' bodies.
//! * No catch-up on wall-clock jumps beyond the 16-tick bound, no persistence
//!   of leases across restarts, no cross-server session transfer, and no
//!   background tick thread.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use trit_link::{
    Action, AuthoritativeServer, ClientId, Hello, Join, Message, Reject, RejectCode, ServerConfig,
    ServerError, SessionToken, Welcome, DEFAULT_DT_NS,
};
use trit_secure::{SecureConnection, SecureServer};
use trit_world::World;

use crate::error::{is_timeout_secure, NetServiceError};
use crate::lease::LeaseRecord;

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
const EVENT_QUEUE_CAPACITY: usize = 1024;
/// Upper bound of scheduled ticks one `poll` call catches up after a pause.
const MAX_CATCH_UP_TICKS: u64 = 16;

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

/// Identifier of one accepted connection inside the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ConnId(u64);

/// Commands sent from the service to a connection worker.
#[derive(Debug)]
enum ConnCommand {
    /// Encode and send one link message over the connection.
    Send(Message),
    /// Close the connection and stop the worker.
    Close,
}

/// Events sent from the accept thread and connection workers to the service.
#[derive(Debug)]
enum Event {
    Connected {
        conn_id: ConnId,
        identity: String,
        commands: SyncSender<ConnCommand>,
        close: Arc<AtomicBool>,
    },
    AcceptFailed,
    Inbound {
        conn_id: ConnId,
        message: Message,
    },
    Closed {
        conn_id: ConnId,
    },
    Failed {
        conn_id: ConnId,
    },
}

/// Outcome of trying to queue one outbound message to a connection worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    Sent,
    Full,
    Gone,
}

/// One tracked authenticated connection.
#[derive(Debug)]
struct Connection {
    identity: String,
    commands: SyncSender<ConnCommand>,
    close: Arc<AtomicBool>,
    joined: Option<ClientId>,
}

/// One authority session tracked by the service.
#[derive(Debug)]
struct SessionEntry {
    identity: String,
    name: String,
    welcome: Welcome,
    online: Option<ConnId>,
}

/// Worker loop for one accepted [`SecureConnection`].
///
/// Alternates between draining outbound commands and blocking on
/// `recv_message` (bounded by the connection's `io_timeout`). The `close`
/// flag is set by the service whenever it stops tracking the connection, so a
/// worker exits on its own even if its command queue is full.
fn connection_worker(
    conn_id: ConnId,
    mut connection: SecureConnection,
    commands: Receiver<ConnCommand>,
    events: SyncSender<Event>,
    close: Arc<AtomicBool>,
) {
    loop {
        if close.load(Ordering::SeqCst) {
            return;
        }
        loop {
            match commands.try_recv() {
                Ok(ConnCommand::Send(message)) => {
                    if connection.send_message(&message).is_err() {
                        if !close.load(Ordering::SeqCst) {
                            let _ = events.send(Event::Failed { conn_id });
                        }
                        return;
                    }
                }
                Ok(ConnCommand::Close) => return,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        match connection.recv_message() {
            Ok(Some(message)) => {
                if events.send(Event::Inbound { conn_id, message }).is_err() {
                    return;
                }
            }
            Ok(None) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(Event::Closed { conn_id });
                }
                return;
            }
            Err(error) if is_timeout_secure(&error) => {}
            Err(_) => {
                if !close.load(Ordering::SeqCst) {
                    let _ = events.send(Event::Failed { conn_id });
                }
                return;
            }
        }
    }
}

/// Accept thread: performs blocking `trit-secure` accepts (TLS, optional mTLS
/// and authentication) and spawns one worker per accepted connection.
fn accept_loop(
    secure: Arc<SecureServer>,
    events: SyncSender<Event>,
    handles: mpsc::Sender<(ConnId, JoinHandle<()>)>,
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
                let conn_id = ConnId(next_id);
                next_id = next_id.wrapping_add(1);
                let identity = connection.peer_identity().to_owned();
                let (commands_tx, commands_rx) = mpsc::sync_channel::<ConnCommand>(outbox_capacity);
                let close = Arc::new(AtomicBool::new(false));
                let connected = Event::Connected {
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
                    .name(format!("trit-netsvc-conn-{}", conn_id.0))
                    .spawn(move || {
                        connection_worker(conn_id, connection, commands_rx, worker_events, close)
                    });
                match spawned {
                    Ok(handle) => {
                        if handles.send((conn_id, handle)).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        if events.send(Event::Failed { conn_id }).is_err() {
                            break;
                        }
                    }
                }
            }
            Err(_) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if events.send(Event::AcceptFailed).is_err() {
                    break;
                }
                // Never spin hot if the listener itself keeps failing.
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// Runnable authoritative server service.
///
/// See the [module documentation](self) for the threading model, the protocol
/// flow, lease and reconnect semantics and the security notes.
pub struct ServerService {
    secure: Arc<SecureServer>,
    authority: AuthoritativeServer,
    config: ServerServiceConfig,
    events_rx: Receiver<Event>,
    accept_stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    worker_handles_rx: mpsc::Receiver<(ConnId, JoinHandle<()>)>,
    pending_handles: BTreeMap<ConnId, JoinHandle<()>>,
    connections: BTreeMap<ConnId, Connection>,
    sessions: BTreeMap<ClientId, SessionEntry>,
    identity_index: BTreeMap<String, ClientId>,
    leases: BTreeMap<ClientId, LeaseRecord>,
    next_tick: Instant,
    stats: ServiceStats,
    closed: bool,
}

impl std::fmt::Debug for ServerService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerService")
            .field("local_addr", &self.secure.local_addr().ok())
            .field("config", &self.config)
            .field("tick", &self.authority.current_tick())
            .field("connections", &self.connections.len())
            .field("sessions", &self.sessions.len())
            .field("leases", &self.leases.len())
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl ServerService {
    /// Build a service around an already bound and configured [`SecureServer`]
    /// and a fresh default world.
    ///
    /// The secure server's authentication stores (PSK, password, mTLS client
    /// roots), TLS identity, rate limiter and `SecureConfig` are the caller's
    /// responsibility; configure `SecureConfig::limits` at least as large as
    /// `ServerConfig::outbound_limits()` so snapshots fit, and prefer a small
    /// `SecureConfig::io_timeout` (see the module documentation). The accept
    /// thread is started immediately; drop or [`ServerService::shutdown`] the
    /// service to stop it.
    ///
    /// Errors: invalid [`ServerServiceConfig`] or [`ServerConfig`]
    /// ([`NetServiceError::Config`] / [`NetServiceError::LinkConfig`]) or a
    /// failure to spawn the accept thread ([`NetServiceError::Io`]).
    pub fn new(
        secure_server: SecureServer,
        server_config: ServerConfig,
        config: ServerServiceConfig,
    ) -> Result<Self, NetServiceError> {
        let authority = AuthoritativeServer::new(server_config)?;
        Self::with_authority(secure_server, authority, config)
    }

    /// Like [`ServerService::new`], but around a caller-provided
    /// [`trit_world::World`] (for example a scene with statics). The starting
    /// authority tick is the world's tick count.
    pub fn new_with_world(
        secure_server: SecureServer,
        server_config: ServerConfig,
        config: ServerServiceConfig,
        world: World,
    ) -> Result<Self, NetServiceError> {
        let authority = AuthoritativeServer::with_world(server_config, world)?;
        Self::with_authority(secure_server, authority, config)
    }

    fn with_authority(
        secure_server: SecureServer,
        authority: AuthoritativeServer,
        config: ServerServiceConfig,
    ) -> Result<Self, NetServiceError> {
        config.validate()?;
        let next_tick = Instant::now()
            .checked_add(config.tick_interval)
            .ok_or_else(|| NetServiceError::Config("tick_interval is too large".to_owned()))?;
        let secure = Arc::new(secure_server);
        let (events_tx, events_rx) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
        let (handles_tx, handles_rx) = mpsc::channel();
        let accept_stop = Arc::new(AtomicBool::new(false));
        let accept_secure = Arc::clone(&secure);
        let accept_events = events_tx.clone();
        let accept_stop_thread = Arc::clone(&accept_stop);
        let outbox_capacity = config.outbox_capacity;
        let accept_thread = thread::Builder::new()
            .name("trit-netsvc-accept".to_owned())
            .spawn(move || {
                accept_loop(
                    accept_secure,
                    accept_events,
                    handles_tx,
                    accept_stop_thread,
                    outbox_capacity,
                )
            })?;
        Ok(Self {
            secure,
            authority,
            config,
            events_rx,
            accept_stop,
            accept_thread: Some(accept_thread),
            worker_handles_rx: handles_rx,
            pending_handles: BTreeMap::new(),
            connections: BTreeMap::new(),
            sessions: BTreeMap::new(),
            identity_index: BTreeMap::new(),
            leases: BTreeMap::new(),
            next_tick,
            stats: ServiceStats::default(),
            closed: false,
        })
    }

    /// Local address of the underlying [`SecureServer`] listener.
    pub fn local_addr(&self) -> Result<SocketAddr, NetServiceError> {
        Ok(self.secure.local_addr()?)
    }

    /// The underlying [`SecureServer`], for example to hot-rotate credentials
    /// or TLS material while the service runs.
    pub fn secure_server(&self) -> &SecureServer {
        &self.secure
    }

    /// The service configuration in force.
    pub fn config(&self) -> &ServerServiceConfig {
        &self.config
    }

    /// Read-only view of the authoritative server (sessions, world, tick).
    pub fn server(&self) -> &AuthoritativeServer {
        &self.authority
    }

    /// Mutable view of the authoritative server, for tests and shutdown
    /// orchestration. Mutating sessions behind the service's back is the
    /// caller's responsibility; prefer the service loop for normal operation.
    pub fn server_mut(&mut self) -> &mut AuthoritativeServer {
        &mut self.authority
    }

    /// Current authority tick.
    pub fn current_tick(&self) -> u64 {
        self.authority.current_tick()
    }

    /// Cumulative service statistics.
    pub fn stats(&self) -> ServiceStats {
        self.stats
    }

    /// Every tracked session, online or leased, in ascending client id order.
    pub fn clients(&self) -> Vec<ClientInfo> {
        self.sessions
            .iter()
            .map(|(client, entry)| ClientInfo {
                client: *client,
                session: entry.welcome.session,
                body: entry.welcome.body,
                identity: entry.identity.clone(),
                name: entry.name.clone(),
                connected: entry.online.is_some(),
                lease: self.leases.get(client).cloned(),
            })
            .collect()
    }

    /// Client ids of the sessions that currently have a live connection, in
    /// ascending order.
    pub fn online_clients(&self) -> Vec<ClientId> {
        self.sessions
            .iter()
            .filter(|(_, entry)| entry.online.is_some())
            .map(|(client, _)| *client)
            .collect()
    }

    /// The lease of `client`, if its session is currently waiting for a
    /// reconnect.
    pub fn lease(&self, client: ClientId) -> Option<&LeaseRecord> {
        self.leases.get(&client)
    }

    /// All live leases in ascending client id order.
    pub fn leases(&self) -> Vec<LeaseRecord> {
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

    /// Whether [`ServerService::shutdown`] already ran.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Event-driven pump with a wait budget.
    ///
    /// Processes all queued connection/accept events, performs every scheduled
    /// authority tick that is due (`Instant::now() >= next_tick`) with its
    /// `CommandAck` and `Snapshot` broadcasts and lease expiry, and returns as
    /// soon as any event was handled or any tick ran. If there is nothing to
    /// do it waits up to `timeout` for an event or for the next scheduled tick,
    /// whichever comes first (`timeout == 0` returns immediately after
    /// processing whatever is already queued and due).
    ///
    /// Errors are fatal service errors only (for example an authority tick or
    /// snapshot failure); per-connection failures are counted in the report.
    /// Returns [`NetServiceError::Closed`] after shutdown.
    pub fn poll(&mut self, timeout: Duration) -> Result<ServiceReport, NetServiceError> {
        if self.closed {
            return Err(NetServiceError::Closed);
        }
        let mut report = ServiceReport::default();
        let outcome = self.poll_inner(timeout, &mut report);
        self.stats.record(&report);
        outcome.map(|()| report)
    }

    /// Non-blocking event pump followed by exactly one authority tick.
    ///
    /// Drains every queued event, performs one `AuthoritativeServer::tick`,
    /// queues the resulting `CommandAck`s, expires due leases, broadcasts
    /// snapshots to all online clients and re-anchors the poll schedule to
    /// `now + tick_interval`. Returns the report of this call (`ticks == 1`).
    pub fn step_once(&mut self) -> Result<ServiceReport, NetServiceError> {
        if self.closed {
            return Err(NetServiceError::Closed);
        }
        let mut report = ServiceReport::default();
        let outcome = self.step_inner(&mut report);
        self.stats.record(&report);
        outcome.map(|()| report)
    }

    /// Blocking service loop: calls [`ServerService::poll`] in short slices
    /// until `shutdown` becomes `true`, then shuts the service down and
    /// returns the cumulative statistics.
    ///
    /// The poll slice is `min(tick_interval, 10 ms)` (at least 1 ms), which
    /// bounds how long a shutdown flag takes to be noticed.
    pub fn run(&mut self, shutdown: &AtomicBool) -> Result<ServiceStats, NetServiceError> {
        if self.closed {
            return Err(NetServiceError::Closed);
        }
        let slice = self
            .config
            .tick_interval
            .min(Duration::from_millis(10))
            .max(Duration::from_millis(1));
        while !shutdown.load(Ordering::Relaxed) {
            self.poll(slice)?;
        }
        self.shutdown()?;
        Ok(self.stats)
    }

    /// Close every tracked connection using the normal disconnect policy:
    /// joined sessions enter the lease (`lease_ticks > 0`) or leave
    /// immediately (`lease_ticks == 0`). Returns the number of connections
    /// closed. Sessions and leases that remain are removed by
    /// [`ServerService::shutdown`].
    pub fn disconnect_all(&mut self) -> Result<usize, NetServiceError> {
        if self.closed {
            return Err(NetServiceError::Closed);
        }
        self.reap_workers();
        let mut report = ServiceReport::default();
        let ids: Vec<ConnId> = self.connections.keys().copied().collect();
        let count = ids.len();
        for conn_id in ids {
            self.drop_connection(conn_id, &mut report);
        }
        self.stats.record(&report);
        Ok(count)
    }

    /// Stop the service: wake and join the accept thread, close every
    /// connection, join all workers, remove every remaining session (online
    /// and leased) from the authority and clear all tables. Idempotent;
    /// returns the cumulative statistics.
    ///
    /// Blocking is bounded by the secure layer's `io_timeout` (workers finish
    /// their current read) and `handshake_timeout` (a handshake in progress on
    /// the accept thread).
    pub fn shutdown(&mut self) -> Result<ServiceStats, NetServiceError> {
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
            let _ = connection.commands.try_send(ConnCommand::Close);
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
        let sessions: Vec<(ClientId, SessionToken)> = self
            .sessions
            .values()
            .map(|entry| (entry.welcome.client, entry.welcome.session))
            .collect();
        for (client, session) in sessions {
            let _ = self.authority.leave(client, session);
        }
        self.sessions.clear();
        self.identity_index.clear();
        self.leases.clear();
        Ok(self.stats)
    }

    /// Internal poll driver: fills `report`, leaves statistics accounting to
    /// the caller.
    fn poll_inner(
        &mut self,
        timeout: Duration,
        report: &mut ServiceReport,
    ) -> Result<(), NetServiceError> {
        self.reap_workers();
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| NetServiceError::Config("poll timeout is too large".to_owned()))?;
        loop {
            let mut progressed = self.drain_events(report)?;
            if self.run_due_ticks(report)? {
                progressed = true;
            }
            if progressed {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(());
            }
            let mut wait = deadline.saturating_duration_since(now);
            if let Some(until_tick) = self.next_tick.checked_duration_since(now) {
                if until_tick < wait {
                    wait = until_tick;
                }
            }
            if wait.is_zero() {
                thread::yield_now();
                continue;
            }
            match self.events_rx.recv_timeout(wait) {
                Ok(event) => self.handle_event(event, report)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => thread::sleep(wait),
            }
        }
    }

    /// Internal step driver: fills `report`, leaves statistics accounting to
    /// the caller.
    fn step_inner(&mut self, report: &mut ServiceReport) -> Result<(), NetServiceError> {
        self.reap_workers();
        self.drain_events(report)?;
        self.do_tick(report)?;
        self.next_tick = Instant::now()
            .checked_add(self.config.tick_interval)
            .ok_or_else(|| NetServiceError::Config("tick_interval is too large".to_owned()))?;
        Ok(())
    }

    /// Join finished workers and pick up handles delivered by the accept
    /// thread.
    fn reap_workers(&mut self) {
        while let Ok((conn_id, handle)) = self.worker_handles_rx.try_recv() {
            self.pending_handles.insert(conn_id, handle);
        }
        let finished: Vec<ConnId> = self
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

    /// Handle every event that is immediately available; returns whether any
    /// was handled.
    fn drain_events(&mut self, report: &mut ServiceReport) -> Result<bool, NetServiceError> {
        let mut any = false;
        loop {
            match self.events_rx.try_recv() {
                Ok(event) => {
                    any = true;
                    self.handle_event(event, report)?;
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => return Ok(any),
            }
        }
    }

    /// Perform every scheduled tick that is due; returns whether one ran.
    fn run_due_ticks(&mut self, report: &mut ServiceReport) -> Result<bool, NetServiceError> {
        let mut done = 0u64;
        while Instant::now() >= self.next_tick {
            self.do_tick(report)?;
            done += 1;
            if done >= MAX_CATCH_UP_TICKS {
                self.next_tick = Instant::now()
                    .checked_add(self.config.tick_interval)
                    .ok_or_else(|| {
                        NetServiceError::Config("tick_interval is too large".to_owned())
                    })?;
                break;
            }
            self.next_tick = self
                .next_tick
                .checked_add(self.config.tick_interval)
                .ok_or_else(|| NetServiceError::Config("tick_interval is too large".to_owned()))?;
        }
        Ok(done > 0)
    }

    /// One authority tick plus its outputs: `CommandAck`s, lease expiry and
    /// snapshot broadcast.
    fn do_tick(&mut self, report: &mut ServiceReport) -> Result<(), NetServiceError> {
        let tick_report = self.authority.tick()?;
        report.ticks += 1;

        // 1. CommandAck for every applied command, addressed to its session.
        for ack in tick_report.acks {
            let client = ack.client;
            let Some(conn_id) = self.sessions.get(&client).and_then(|entry| entry.online) else {
                continue;
            };
            if self.send_or_drop(conn_id, Message::CommandAck(ack), report) {
                report.command_acks += 1;
            }
        }

        // 2. Expire leases against the tick that just completed.
        let tick = self.authority.current_tick();
        let expired: Vec<ClientId> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.is_expired(tick))
            .map(|(client, _)| *client)
            .collect();
        for client in expired {
            self.leases.remove(&client);
            if let Some(entry) = self.sessions.remove(&client) {
                if self.identity_index.get(&entry.identity) == Some(&client) {
                    self.identity_index.remove(&entry.identity);
                }
                let _ = self.authority.leave(client, entry.welcome.session);
            }
            report.leases_expired += 1;
        }

        // 3. One full snapshot per online session from the authority.
        let snapshots = self.authority.snapshots()?;
        for (client, snapshot) in snapshots {
            let Some(conn_id) = self.sessions.get(&client).and_then(|entry| entry.online) else {
                continue;
            };
            if self.send_or_drop(conn_id, Message::Snapshot(snapshot), report) {
                report.snapshots_sent += 1;
            }
        }
        Ok(())
    }

    /// Apply one accept/worker event to the service state.
    fn handle_event(
        &mut self,
        event: Event,
        report: &mut ServiceReport,
    ) -> Result<(), NetServiceError> {
        match event {
            Event::Connected {
                conn_id,
                identity,
                commands,
                close,
            } => {
                report.accepted += 1;
                if self.connections.len() >= self.config.max_connections {
                    report.connections_rejected += 1;
                    close.store(true, Ordering::SeqCst);
                    let _ = commands.try_send(ConnCommand::Close);
                    return Ok(());
                }
                self.connections.insert(
                    conn_id,
                    Connection {
                        identity,
                        commands,
                        close,
                        joined: None,
                    },
                );
            }
            Event::AcceptFailed => {
                report.auth_failures += 1;
            }
            Event::Inbound { conn_id, message } => {
                self.handle_inbound(conn_id, message, report)?;
            }
            Event::Closed { conn_id } => {
                self.drop_connection(conn_id, report);
            }
            Event::Failed { conn_id } => {
                report.connection_errors += 1;
                self.drop_connection(conn_id, report);
            }
        }
        Ok(())
    }

    /// Session token of a currently tracked session.
    fn session_token(&self, client: ClientId) -> Option<SessionToken> {
        self.sessions
            .get(&client)
            .map(|entry| entry.welcome.session)
    }

    /// Close and forget one connection, applying the lease/leave policy to its
    /// joined session when this connection still owns it.
    fn drop_connection(&mut self, conn_id: ConnId, report: &mut ServiceReport) {
        let Some(connection) = self.close_worker_without_policy(conn_id) else {
            return;
        };
        report.disconnected += 1;
        let Some(client) = connection.joined else {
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
        let welcome = entry.welcome.clone();
        if self.config.lease_ticks == 0 {
            report.leaves += 1;
            self.remove_session(client);
        } else {
            let tick = self.authority.current_tick();
            let lease = LeaseRecord {
                identity,
                client,
                session: welcome.session,
                body: welcome.body,
                name,
                disconnected_at_tick: tick,
                expires_at_tick: tick.saturating_add(self.config.lease_ticks),
            };
            if let Some(entry) = self.sessions.get_mut(&client) {
                entry.online = None;
            }
            self.leases.insert(client, lease);
            report.leases_created += 1;
        }
    }

    /// Remove a tracked connection and tell its worker to stop, without
    /// touching session state. Returns the removed connection.
    fn close_worker_without_policy(&mut self, conn_id: ConnId) -> Option<Connection> {
        let connection = self.connections.remove(&conn_id)?;
        connection.close.store(true, Ordering::SeqCst);
        let _ = connection.commands.try_send(ConnCommand::Close);
        Some(connection)
    }

    /// Remove a session from the authority (if still present) and forget all
    /// service-side bookkeeping for it.
    fn remove_session(&mut self, client: ClientId) {
        self.leases.remove(&client);
        if let Some(entry) = self.sessions.remove(&client) {
            if self.identity_index.get(&entry.identity) == Some(&client) {
                self.identity_index.remove(&entry.identity);
            }
            let _ = self.authority.leave(client, entry.welcome.session);
        }
    }

    /// Handle a voluntary leave that the authority already applied (`Leave`
    /// or `Input` with `Action::Disconnect`): forget the session, close the
    /// connection and count both events.
    fn session_left(&mut self, client: ClientId, conn_id: ConnId, report: &mut ServiceReport) {
        report.leaves += 1;
        self.leases.remove(&client);
        if let Some(entry) = self.sessions.remove(&client) {
            if self.identity_index.get(&entry.identity) == Some(&client) {
                self.identity_index.remove(&entry.identity);
            }
        }
        self.drop_connection(conn_id, report);
    }

    /// Try to queue one outbound message to a connection worker.
    fn try_deliver(
        &mut self,
        conn_id: ConnId,
        message: Message,
        report: &mut ServiceReport,
    ) -> Delivery {
        let is_reject = matches!(message, Message::Reject(_));
        let Some(connection) = self.connections.get(&conn_id) else {
            return Delivery::Gone;
        };
        match connection.commands.try_send(ConnCommand::Send(message)) {
            Ok(()) => {
                if is_reject {
                    report.rejects += 1;
                }
                Delivery::Sent
            }
            Err(TrySendError::Full(_)) => Delivery::Full,
            Err(TrySendError::Disconnected(_)) => Delivery::Gone,
        }
    }

    /// Queue one outbound message; on failure close the connection through the
    /// normal disconnect policy and return `false`.
    fn send_or_drop(
        &mut self,
        conn_id: ConnId,
        message: Message,
        report: &mut ServiceReport,
    ) -> bool {
        match self.try_deliver(conn_id, message, report) {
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

    /// Refuse a session-addressed message (`Input`, `Ack`, `Leave`) received
    /// on a connection that has not joined yet.
    fn reject_unexpected(&mut self, conn_id: ConnId, report: &mut ServiceReport) {
        let reject = Reject {
            code: RejectCode::UnexpectedMessage,
            client: ClientId::NONE,
            session: SessionToken::NONE,
            detail: RejectCode::UnexpectedMessage.message().to_owned(),
        };
        self.send_or_drop(conn_id, Message::Reject(reject), report);
    }

    /// Queue every reply of a `handle_message`-style response.
    fn send_replies(&mut self, conn_id: ConnId, replies: Vec<Message>, report: &mut ServiceReport) {
        for reply in replies {
            if !self.send_or_drop(conn_id, reply, report) {
                break;
            }
        }
    }

    /// Process one decoded link frame received on `conn_id`.
    fn handle_inbound(
        &mut self,
        conn_id: ConnId,
        message: Message,
        report: &mut ServiceReport,
    ) -> Result<(), NetServiceError> {
        let Some(connection) = self.connections.get(&conn_id) else {
            // Event from a connection the service already forgot (takeover,
            // backpressure close, local close): ignore.
            return Ok(());
        };
        let identity = connection.identity.clone();
        let joined = connection.joined;
        match message {
            Message::Hello(hello) => match self.authority.hello(&hello) {
                Ok(()) => report.handshakes += 1,
                Err(error) => {
                    let reject = reject_for_error(&error, ClientId::NONE, SessionToken::NONE);
                    self.send_or_drop(conn_id, Message::Reject(reject), report);
                }
            },
            Message::Join(join) => {
                if let Some(client) = joined {
                    if let Some(session) = self.session_token(client) {
                        let reject = Reject {
                            code: RejectCode::UnexpectedMessage,
                            client,
                            session,
                            detail: RejectCode::UnexpectedMessage.message().to_owned(),
                        };
                        self.send_or_drop(conn_id, Message::Reject(reject), report);
                    }
                    return Ok(());
                }
                self.handle_join(conn_id, &identity, join, report);
            }
            Message::Input(input) => {
                let Some(client) = joined else {
                    // Not joined: no session may be driven from this connection.
                    self.reject_unexpected(conn_id, report);
                    return Ok(());
                };
                let Some(session) = self.session_token(client) else {
                    return Ok(());
                };
                if input.client != client || input.session != session {
                    let reject = reject_bad_session(input.client, input.session);
                    self.send_or_drop(conn_id, Message::Reject(reject), report);
                    return Ok(());
                }
                let disconnect_action = input.action == Action::Disconnect;
                report.inputs += 1;
                let replies = self.authority.handle_message(Message::Input(input));
                let rejected = !replies.is_empty();
                self.send_replies(conn_id, replies, report);
                if disconnect_action && !rejected {
                    self.session_left(client, conn_id, report);
                }
            }
            Message::Ack(ack) => {
                let Some(client) = joined else {
                    self.reject_unexpected(conn_id, report);
                    return Ok(());
                };
                let Some(session) = self.session_token(client) else {
                    return Ok(());
                };
                if ack.client != client || ack.session != session {
                    let reject = reject_bad_session(ack.client, ack.session);
                    self.send_or_drop(conn_id, Message::Reject(reject), report);
                    return Ok(());
                }
                report.acks += 1;
                let replies = self.authority.handle_message(Message::Ack(ack));
                self.send_replies(conn_id, replies, report);
            }
            Message::Leave(leave) => {
                let Some(client) = joined else {
                    self.reject_unexpected(conn_id, report);
                    return Ok(());
                };
                let Some(session) = self.session_token(client) else {
                    return Ok(());
                };
                if leave.client != client || leave.session != session {
                    let reject = reject_bad_session(leave.client, leave.session);
                    self.send_or_drop(conn_id, Message::Reject(reject), report);
                    return Ok(());
                }
                let replies = self.authority.handle_message(Message::Leave(leave));
                let rejected = !replies.is_empty();
                self.send_replies(conn_id, replies, report);
                if !rejected {
                    self.session_left(client, conn_id, report);
                }
            }
            other => {
                let replies = self.authority.handle_message(other);
                self.send_replies(conn_id, replies, report);
            }
        }
        Ok(())
    }

    /// Process a `Join` on an unjoined connection: resume a live session of
    /// the same authenticated identity, or create a fresh session through the
    /// authority.
    fn handle_join(
        &mut self,
        conn_id: ConnId,
        identity: &str,
        join: Join,
        report: &mut ServiceReport,
    ) {
        // The display name is validated against the same bound the authority
        // applies to Join; a resumed session keeps its original name.
        if let Err(error) = self.authority.hello(&Hello {
            name: join.name.clone(),
        }) {
            let reject = reject_for_error(&error, ClientId::NONE, SessionToken::NONE);
            self.send_or_drop(conn_id, Message::Reject(reject), report);
            return;
        }
        if join.client == ClientId::NONE {
            if let Some(&client) = self.identity_index.get(identity) {
                if self.sessions.contains_key(&client) {
                    self.resume_session(conn_id, client, report);
                    return;
                }
            }
        }
        let name = join.name.clone();
        let replies = self.authority.handle_message(Message::Join(join));
        let welcome = match replies.as_slice() {
            [Message::Welcome(welcome), Message::Snapshot(_)] => Some(welcome.clone()),
            _ => None,
        };
        let Some(welcome) = welcome else {
            self.send_replies(conn_id, replies, report);
            return;
        };
        let client = welcome.client;
        self.sessions.insert(
            client,
            SessionEntry {
                identity: identity.to_owned(),
                name,
                welcome,
                online: Some(conn_id),
            },
        );
        self.identity_index.insert(identity.to_owned(), client);
        if let Some(connection) = self.connections.get_mut(&conn_id) {
            connection.joined = Some(client);
        }
        report.joins += 1;
        for reply in replies {
            if !self.send_or_drop(conn_id, reply, report) {
                return;
            }
        }
    }

    /// Resume an existing session (online or leased) for a new connection of
    /// the same authenticated identity: take over from any previous
    /// connection, clear the lease and send the original `Welcome` plus a
    /// fresh full snapshot.
    fn resume_session(&mut self, conn_id: ConnId, client: ClientId, report: &mut ServiceReport) {
        let Some(entry) = self.sessions.get(&client) else {
            return;
        };
        let welcome = entry.welcome.clone();
        let previous = entry.online;
        if let Some(old_conn) = previous {
            if old_conn != conn_id && self.close_worker_without_policy(old_conn).is_some() {
                report.disconnected += 1;
            }
        }
        self.leases.remove(&client);
        if let Some(entry) = self.sessions.get_mut(&client) {
            entry.online = Some(conn_id);
        }
        if let Some(connection) = self.connections.get_mut(&conn_id) {
            connection.joined = Some(client);
        }
        match self.authority.snapshot_for(client) {
            Ok(snapshot) => {
                let ok = self.send_or_drop(conn_id, Message::Welcome(welcome), report)
                    && self.send_or_drop(conn_id, Message::Snapshot(snapshot), report);
                if ok {
                    report.reconnects += 1;
                }
                // On a delivery failure `send_or_drop` already dropped the
                // connection and applied the lease/leave policy to the session.
            }
            Err(error) => {
                // The authority could not build a snapshot for the resumed
                // session: roll the session back and refuse the Join.
                let session = welcome.session;
                self.remove_session(client);
                let reject = reject_for_error(&error, client, session);
                self.send_or_drop(conn_id, Message::Reject(reject), report);
            }
        }
    }
}

impl Drop for ServerService {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.shutdown();
        }
    }
}

/// Build a `Reject` for an authority error, mirroring `trit-link`'s mapping.
fn reject_for_error(error: &ServerError, client: ClientId, session: SessionToken) -> Reject {
    let code = error.reject_code();
    Reject {
        code,
        client,
        session,
        detail: code.message().to_owned(),
    }
}

/// Build the `BadSession` rejection used when a joined connection names a
/// client/session pair other than its own.
fn reject_bad_session(client: ClientId, session: SessionToken) -> Reject {
    Reject {
        code: RejectCode::BadSession,
        client,
        session,
        detail: RejectCode::BadSession.message().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_config_validation() {
        let ok = ServerServiceConfig::default();
        assert_eq!(ok.lease_ticks, DEFAULT_LEASE_TICKS);
        assert_eq!(ok.max_connections, DEFAULT_MAX_CONNECTIONS);
        assert_eq!(ok.outbox_capacity, DEFAULT_OUTBOX_CAPACITY);
        assert_eq!(ok.tick_interval, DEFAULT_TICK_INTERVAL);
        assert!(ok.validate().is_ok());

        let zero_lease = ServerServiceConfig {
            lease_ticks: 0,
            ..ok.clone()
        };
        assert!(zero_lease.validate().is_ok());

        let bad = [
            ServerServiceConfig {
                max_connections: 0,
                ..ok.clone()
            },
            ServerServiceConfig {
                outbox_capacity: 0,
                ..ok.clone()
            },
            ServerServiceConfig {
                tick_interval: Duration::ZERO,
                ..ok.clone()
            },
            ServerServiceConfig {
                tick_interval: Duration::MAX,
                ..ok
            },
        ];
        for config in bad {
            assert!(matches!(config.validate(), Err(NetServiceError::Config(_))));
        }
    }

    #[test]
    fn stats_record_saturates_and_accumulates() {
        let mut stats = ServiceStats::default();
        let report = ServiceReport {
            accepted: 2,
            joins: 1,
            ticks: 3,
            snapshots_sent: 4,
            ..ServiceReport::default()
        };
        stats.record(&report);
        stats.record(&report);
        assert_eq!(stats.accepted, 4);
        assert_eq!(stats.joins, 2);
        assert_eq!(stats.ticks, 6);
        assert_eq!(stats.snapshots_sent, 8);
        assert_eq!(stats.reconnects, 0);

        let mut saturated = ServiceStats {
            accepted: u64::MAX,
            ..ServiceStats::default()
        };
        saturated.record(&report);
        assert_eq!(saturated.accepted, u64::MAX);
        assert_eq!(saturated.ticks, 3);
    }
}
