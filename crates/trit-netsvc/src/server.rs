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

mod config;
mod conn;
mod helpers;
mod service_api;
mod service_drive;
mod service_events;
mod service_inbound;

use self::config::*;
pub use self::config::{
    ClientInfo, ServerServiceConfig, ServiceReport, ServiceStats, DEFAULT_LEASE_TICKS,
    DEFAULT_MAX_CONNECTIONS, DEFAULT_OUTBOX_CAPACITY, DEFAULT_TICK_INTERVAL,
};
use self::conn::*;
use self::helpers::*;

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

impl Drop for ServerService {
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
