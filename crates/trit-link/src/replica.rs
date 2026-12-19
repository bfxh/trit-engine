//! Read-only client-side replica of the authoritative snapshots.
//!
//! [`Replica`] holds no world and mutates nothing: it only accepts a `Welcome`
//! (binding it to one client id and session token) and full [`Snapshot`]
//! messages, keeps the latest applied snapshot plus a bounded rolling history of
//! previously applied snapshots, and refuses anything inconsistent. There is no
//! prediction, interpolation or rollback here.
//!
//! # Acceptance rules
//!
//! * A snapshot must be addressed to the bound client and session token.
//! * Its tick must not be older than the `Welcome` tick.
//! * `snapshot_seq` must strictly increase over the last applied snapshot
//!   (equal is [`ReplicaError::DuplicateSnapshot`], lower is
//!   [`ReplicaError::RegressingSnapshot`]); `tick` must not decrease (a snapshot
//!   at the same tick with a strictly newer sequence is accepted as a same-tick
//!   roster refresh).
//! * The player list must fit the replica's [`Limits`], contain no zero client
//!   or body id, no duplicate client id and no duplicate body id, and must
//!   include the replica's own client. Every listed entry is the full roster;
//!   absent players have left.
//! * Rejections never modify the replica: validation completes before the new
//!   snapshot is committed.
//!
//! On reconnect the server sends a fresh `Welcome` (new client id, body and
//! session in this authority) followed by a full snapshot. Calling
//! [`Replica::apply_welcome`] with the new welcome drops all old state and the
//! next full snapshot restores the replica from scratch.

use std::collections::{BTreeSet, VecDeque};
use std::fmt;

use crate::ids::{ClientId, SessionToken};
use crate::wire::{snapshot_frame_len, Ack, Limits, PlayerSnapshot, Snapshot, Welcome};

/// Default number of previously applied snapshots kept in [`Replica::history`].
pub const DEFAULT_REPLICA_HISTORY: usize = 8;

/// Reason a replica refused a welcome or snapshot.
///
/// A refused call leaves the replica exactly as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplicaError {
    /// No `Welcome` has been applied yet.
    NotJoined,
    /// No snapshot has been applied yet.
    NoSnapshot,
    /// The `Welcome` is malformed (zero client, body or session) or reuses the
    /// active session token with a different client or body.
    InvalidWelcome,
    /// The snapshot names a different client than the bound session.
    ClientMismatch {
        /// Client the replica is bound to.
        expected: ClientId,
        /// Client named by the snapshot.
        got: ClientId,
    },
    /// The snapshot carries a different session token than the bound session.
    SessionMismatch {
        /// Session token the replica is bound to.
        expected: SessionToken,
        /// Session token carried by the snapshot.
        got: SessionToken,
    },
    /// The snapshot tick is older than the tick reported in the `Welcome`.
    TickBeforeWelcome {
        /// Tick carried by the snapshot.
        tick: u64,
        /// Tick carried by the `Welcome`.
        welcome_tick: u64,
    },
    /// A snapshot with a sequence number that was already applied.
    DuplicateSnapshot {
        /// The repeated snapshot sequence number.
        snapshot_seq: u64,
    },
    /// A snapshot whose tick or sequence went backwards.
    RegressingSnapshot {
        /// Last applied tick.
        last_tick: u64,
        /// Last applied snapshot sequence number.
        last_seq: u64,
        /// Tick of the refused snapshot.
        tick: u64,
        /// Sequence number of the refused snapshot.
        snapshot_seq: u64,
    },
    /// The snapshot lists more players than the replica's limits allow.
    TooManyPlayers {
        /// Player count in the snapshot.
        count: usize,
        /// Configured limit.
        limit: usize,
    },
    /// The snapshot would encode larger than the replica's frame limit.
    SnapshotTooLarge {
        /// Encoded size in bytes.
        bytes: usize,
        /// Configured limit.
        limit: usize,
    },
    /// A player entry has a zero client id or zero body id.
    InvalidPlayer(ClientId),
    /// Two player entries share one client id.
    DuplicatePlayer(ClientId),
    /// Two player entries share one body id.
    DuplicateBody(u64),
    /// The player is not in the latest applied snapshot (or the full roster
    /// omitted the replica's own client).
    UnknownPlayer(ClientId),
}

impl fmt::Display for ReplicaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotJoined => f.write_str("replica has not applied a welcome"),
            Self::NoSnapshot => f.write_str("replica has not applied a snapshot"),
            Self::InvalidWelcome => f.write_str("invalid welcome"),
            Self::ClientMismatch { expected, got } => {
                write!(f, "snapshot for {got}, replica is bound to {expected}")
            }
            Self::SessionMismatch { expected, got } => {
                write!(f, "snapshot session {got} does not match {expected}")
            }
            Self::TickBeforeWelcome { tick, welcome_tick } => {
                write!(f, "snapshot tick {tick} is before welcome tick {welcome_tick}")
            }
            Self::DuplicateSnapshot { snapshot_seq } => {
                write!(f, "duplicate snapshot sequence {snapshot_seq}")
            }
            Self::RegressingSnapshot {
                last_tick,
                last_seq,
                tick,
                snapshot_seq,
            } => write!(
                f,
                "snapshot ({tick}, seq {snapshot_seq}) regresses below ({last_tick}, seq {last_seq})"
            ),
            Self::TooManyPlayers { count, limit } => {
                write!(f, "snapshot has {count} players, limit is {limit}")
            }
            Self::SnapshotTooLarge { bytes, limit } => {
                write!(f, "snapshot of {bytes} bytes exceeds limit {limit}")
            }
            Self::InvalidPlayer(client) => write!(f, "invalid player entry for {client}"),
            Self::DuplicatePlayer(client) => write!(f, "duplicate player {client}"),
            Self::DuplicateBody(body) => write!(f, "duplicate player body {body}"),
            Self::UnknownPlayer(client) => write!(f, "unknown player {client}"),
        }
    }
}

impl std::error::Error for ReplicaError {}

/// Client-side read-only view built from `Welcome` and full `Snapshot` messages.
///
/// See the module documentation for the exact acceptance rules.
#[derive(Clone, Debug)]
pub struct Replica {
    limits: Limits,
    history_cap: usize,
    welcome: Option<Welcome>,
    latest: Option<Snapshot>,
    history: VecDeque<Snapshot>,
}

impl Default for Replica {
    fn default() -> Self {
        Self::new()
    }
}

impl Replica {
    /// An unbound replica using [`Limits::default`] and
    /// [`DEFAULT_REPLICA_HISTORY`] history entries.
    pub fn new() -> Self {
        Self {
            limits: Limits::default(),
            history_cap: DEFAULT_REPLICA_HISTORY,
            welcome: None,
            latest: None,
            history: VecDeque::new(),
        }
    }

    /// Replace the decode/validation limits (for example with
    /// [`crate::ServerConfig::outbound_limits`]).
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Keep at most `capacity` previously applied snapshots in [`Replica::history`].
    ///
    /// `0` keeps no history, only [`Replica::latest`]. Shrinking the capacity
    /// drops the oldest entries immediately.
    pub fn with_history(mut self, capacity: usize) -> Self {
        self.history_cap = capacity;
        while self.history.len() > capacity {
            self.history.pop_front();
        }
        self
    }

    /// The bound `Welcome`, if any.
    pub fn welcome(&self) -> Option<&Welcome> {
        self.welcome.as_ref()
    }

    /// The bound client id, if any.
    pub fn client(&self) -> Option<ClientId> {
        self.welcome.as_ref().map(|welcome| welcome.client)
    }

    /// The bound session token, if any.
    pub fn session(&self) -> Option<SessionToken> {
        self.welcome.as_ref().map(|welcome| welcome.session)
    }

    /// Tick of the latest applied snapshot, if any.
    pub fn tick(&self) -> Option<u64> {
        self.latest.as_ref().map(|snapshot| snapshot.tick)
    }

    /// Bind to a `Welcome`, or rebind on reconnect to a new session.
    ///
    /// The first welcome stores the binding. A welcome with a different session
    /// token is treated as a reconnect: the binding is replaced and the latest
    /// snapshot and rolling history are cleared so the following full snapshot
    /// restores state from scratch. Re-applying the identical active welcome is
    /// an idempotent no-op; reusing the active session token with a different
    /// client or body is [`ReplicaError::InvalidWelcome`].
    pub fn apply_welcome(&mut self, welcome: &Welcome) -> Result<(), ReplicaError> {
        if welcome.client.is_none() || welcome.body == 0 || welcome.session.is_none() {
            return Err(ReplicaError::InvalidWelcome);
        }
        if let Some(current) = &self.welcome {
            if current.session == welcome.session {
                if current.client == welcome.client && current.body == welcome.body {
                    return Ok(());
                }
                return Err(ReplicaError::InvalidWelcome);
            }
        }
        self.welcome = Some(welcome.clone());
        self.latest = None;
        self.history.clear();
        Ok(())
    }

    /// Validate and apply one full snapshot.
    ///
    /// Validation is atomic: on error the latest snapshot, history and binding
    /// are unchanged. On success the previous latest snapshot moves into the
    /// bounded history (if capacity is non-zero) and `snapshot` becomes the new
    /// latest.
    pub fn apply_snapshot(&mut self, snapshot: &Snapshot) -> Result<(), ReplicaError> {
        let Some(welcome) = &self.welcome else {
            return Err(ReplicaError::NotJoined);
        };
        if snapshot.client != welcome.client {
            return Err(ReplicaError::ClientMismatch {
                expected: welcome.client,
                got: snapshot.client,
            });
        }
        if snapshot.session != welcome.session {
            return Err(ReplicaError::SessionMismatch {
                expected: welcome.session,
                got: snapshot.session,
            });
        }
        if snapshot.tick < welcome.tick {
            return Err(ReplicaError::TickBeforeWelcome {
                tick: snapshot.tick,
                welcome_tick: welcome.tick,
            });
        }
        if let Some(last) = &self.latest {
            if snapshot.snapshot_seq == last.snapshot_seq {
                return Err(ReplicaError::DuplicateSnapshot {
                    snapshot_seq: snapshot.snapshot_seq,
                });
            }
            if snapshot.snapshot_seq < last.snapshot_seq || snapshot.tick < last.tick {
                return Err(ReplicaError::RegressingSnapshot {
                    last_tick: last.tick,
                    last_seq: last.snapshot_seq,
                    tick: snapshot.tick,
                    snapshot_seq: snapshot.snapshot_seq,
                });
            }
        }
        let count = snapshot.players.len();
        if count > self.limits.max_players {
            return Err(ReplicaError::TooManyPlayers {
                count,
                limit: self.limits.max_players,
            });
        }
        let bytes = snapshot_frame_len(count);
        if bytes > self.limits.max_frame_bytes {
            return Err(ReplicaError::SnapshotTooLarge {
                bytes,
                limit: self.limits.max_frame_bytes,
            });
        }
        let mut seen_clients: BTreeSet<ClientId> = BTreeSet::new();
        let mut seen_bodies: BTreeSet<u64> = BTreeSet::new();
        for player in &snapshot.players {
            if player.client.is_none() || player.body == 0 {
                return Err(ReplicaError::InvalidPlayer(player.client));
            }
            if !seen_clients.insert(player.client) {
                return Err(ReplicaError::DuplicatePlayer(player.client));
            }
            if !seen_bodies.insert(player.body) {
                return Err(ReplicaError::DuplicateBody(player.body));
            }
        }
        if !seen_clients.contains(&welcome.client) {
            return Err(ReplicaError::UnknownPlayer(welcome.client));
        }

        if let Some(previous) = self.latest.take() {
            if self.history_cap > 0 {
                self.history.push_back(previous);
                while self.history.len() > self.history_cap {
                    self.history.pop_front();
                }
            }
        }
        self.latest = Some(snapshot.clone());
        Ok(())
    }

    /// The latest applied snapshot, if any.
    pub fn latest(&self) -> Option<&Snapshot> {
        self.latest.as_ref()
    }

    /// Previously applied snapshots, oldest first, bounded by the configured
    /// history capacity.
    pub fn history(&self) -> &VecDeque<Snapshot> {
        &self.history
    }

    /// Players in the latest applied snapshot, in ascending client id order.
    ///
    /// Empty before the first snapshot is applied.
    pub fn players(&self) -> &[PlayerSnapshot] {
        match &self.latest {
            Some(snapshot) => snapshot.players.as_slice(),
            None => &[],
        }
    }

    /// Look up a player in the latest applied snapshot.
    ///
    /// Returns [`ReplicaError::UnknownPlayer`] when the client is not part of
    /// the latest roster.
    pub fn player(&self, client: ClientId) -> Result<&PlayerSnapshot, ReplicaError> {
        if self.welcome.is_none() {
            return Err(ReplicaError::NotJoined);
        }
        let Some(latest) = &self.latest else {
            return Err(ReplicaError::NoSnapshot);
        };
        latest
            .players
            .iter()
            .find(|player| player.client == client)
            .ok_or(ReplicaError::UnknownPlayer(client))
    }

    /// Build the [`Ack`] for the latest applied snapshot.
    ///
    /// Sending it back is the client's job; the replica itself performs no IO.
    pub fn ack_latest(&self) -> Result<Ack, ReplicaError> {
        let Some(welcome) = &self.welcome else {
            return Err(ReplicaError::NotJoined);
        };
        let Some(latest) = &self.latest else {
            return Err(ReplicaError::NoSnapshot);
        };
        Ok(Ack {
            client: welcome.client,
            session: welcome.session,
            tick: latest.tick,
        })
    }
}
