//! Server-authoritative sessions, commands, ticks and full snapshots.
//!
//! [`AuthoritativeServer`] owns the [`World`] and is the only thing allowed to
//! change it. Clients never send positions, body ids or authoritative ticks:
//! an [`Input`] carries a velocity intent, a sequence number and an optional
//! non-movement [`Action`]. The server validates client, session and sequence,
//! clamps velocity to the configured cap, queues the command in a bounded
//! per-client pending queue and applies at most the latest legal command per
//! client per tick, in ascending client id order, before calling
//! [`World::tick`] once with the configured fixed `dt_ns`.
//!
//! # Tick driving and rules
//!
//! The crate has no background thread, timer or async runtime. The caller owns
//! the server and drives it:
//!
//! 1. Feed decoded client messages through [`AuthoritativeServer::handle_message`]
//!    (or the individual `join`, `submit_command`, `ack_snapshot`, `leave`
//!    methods) and send the returned messages back.
//! 2. Call [`AuthoritativeServer::tick`] once per fixed step. It drains each
//!    session's pending queue, applies the latest legal command per client
//!    (up to `max_commands_per_tick`, ascending client id order), sets every
//!    other connected body's velocity according to [`IdlePolicy`], then ticks
//!    the world exactly once. The returned [`TickReport`] carries one
//!    [`CommandAck`] per applied command with its `processed_seq`.
//! 3. Call [`AuthoritativeServer::snapshots`] (or `snapshot_for`) to build full
//!    snapshots and send them. A snapshot is read from the live world bodies
//!    after the tick, so `tick`, player states and `last_seq` always agree.
//! 4. On EOF, timeout or `Leave`, call [`AuthoritativeServer::leave`] (the
//!    `Leave` message and `Input` with [`Action::Disconnect`] do it for you) so
//!    the session is removed and the body is despawned.
//!
//! Sequence window: the first accepted `seq` for a session is `1`; every later
//! `seq` must satisfy `last_accepted < seq <= last_accepted + seq_window`.
//! Gaps are allowed on purpose (inputs are replaceable intents, not a byte
//! stream), so retransmission is simple: a rejected input did not consume its
//! sequence and may be retried with the same `seq`; an accepted input is only
//! superseded by a newer `seq`. Duplicate or older sequences are rejected as
//! stale. There is no per-sequence replay buffer and no UDP retransmission
//! layer: TCP already delivers frames in order, and if an application drops a
//! frame the next input supersedes it.
//!
//! Late commands: commands accepted between two ticks wait in the bounded
//! pending queue. At the tick boundary only the newest queued command per client
//! is considered; older queued commands are counted in
//! [`TickReport::superseded_commands`] and never applied. If the per-tick
//! budget is exhausted, the remaining commands (higher client ids first, since
//! ordering is ascending) are counted in [`TickReport::dropped_commands`] and
//! are lost; their sequences never become `processed_seq`, and those bodies
//! follow the idle policy for that tick. A dropped command does not linger into
//! the next tick. With the default [`IdlePolicy::Zero`], a client with no
//! applied command this tick has its velocity zeroed before the world ticks, so
//! a key that stops sending input does not stick.
//!
//! Acks: an [`Ack`] may only name a tick for which the server has built a
//! snapshot for that client and which is not lower than the previously acked
//! tick. Re-acking the same tick is idempotent; a lower tick is
//! `AckRegressed`, a higher tick than the newest snapshot built for the client
//! is `AckFuture`. The server keeps only two bounded values per session (the
//! highest tick acked and the highest tick for which a snapshot was built); it
//! keeps no snapshot history or per-tick ack map. Because the authority has no
//! clock, ack or snapshot timeouts are the caller's responsibility; under TCP a
//! slow or lost ack simply leaves `acked_tick` behind, and the next full
//! snapshot supersedes the previous one without any delta repair.
//!
//! Determinism: no randomness, wall clock or floating point takes part in the
//! simulation. Ticks, id and token allocation and snapshot sequences are
//! strictly increasing integers owned by the server; a client cannot name an
//! authoritative tick.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use trit_kernel::ZoneId;
use trit_world::{Aabb, World, WorldStats};

use crate::ids::{ClientId, SessionToken};
use crate::wire::{
    snapshot_frame_len, Ack, Action, CommandAck, Hello, Input, Join, Limits, Message,
    PlayerSnapshot, Reject, RejectCode, Snapshot, Welcome, INPUT_FRAME_LEN, MAX_DETAIL_BYTES,
    MAX_NAME_BYTES,
};

/// Default fixed step: 60 Hz expressed in nanoseconds (`1_000_000_000 / 60`).
pub const DEFAULT_DT_NS: u64 = 1_000_000_000 / 60;
/// Default maximum connected players.
pub const DEFAULT_MAX_CLIENTS: usize = 32;
/// Default cap on commands applied in one tick (one per client at most).
pub const DEFAULT_MAX_COMMANDS_PER_TICK: usize = 64;
/// Default bound on one client's pending command queue.
pub const DEFAULT_MAX_PENDING_PER_CLIENT: usize = 8;
/// Default movement speed cap per axis, millimetres per second.
pub const DEFAULT_MAX_SPEED_MM_S: i64 = 10_000;
/// Default cap on an encoded client-to-server frame, in bytes.
pub const DEFAULT_MAX_COMMAND_BYTES: usize = 512;
/// Default cap on an encoded snapshot frame, in bytes.
pub const DEFAULT_MAX_SNAPSHOT_BYTES: usize = 16 * 1024;
/// Default input sequence window ahead of the last accepted sequence.
pub const DEFAULT_SEQ_WINDOW: u64 = 64;

/// What the authority does with a connected player that has no command applied
/// in a tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IdlePolicy {
    /// Set the body's velocity to `[0, 0, 0]` before the world ticks.
    ///
    /// This is the default because it prevents a lost or stopped input stream
    /// from leaving a "stuck key" velocity on the body.
    #[default]
    Zero,
    /// Leave the velocity as the solver last left it.
    Hold,
}

/// Static configuration of an [`AuthoritativeServer`].
///
/// Every field is deterministic data; nothing here reads a clock or randomness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerConfig {
    /// World zone every player body is spawned into.
    pub zone: ZoneId,
    /// Server-chosen spawn centre for the first client, millimetres.
    pub spawn_center_mm: [i64; 3],
    /// Spacing along `+X` between successive clients' spawn positions,
    /// millimetres. Client `n` (1-based) spawns at
    /// `spawn_center_mm + [(n - 1) * spawn_spacing_mm, 0, 0]`, saturated to the
    /// `i64` range. `0` spawns everyone at the same point.
    pub spawn_spacing_mm: i64,
    /// Half extents of the box body spawned for each player, millimetres.
    pub player_half_mm: [i64; 3],
    /// Mass of each player body (must be non-zero so the body is movable).
    pub player_mass: u32,
    /// Fixed simulation step passed to [`World::tick`], nanoseconds.
    pub dt_ns: u64,
    /// Maximum simultaneous connected players.
    pub max_clients: usize,
    /// Maximum commands applied in one [`AuthoritativeServer::tick`].
    pub max_commands_per_tick: usize,
    /// Maximum commands held in one client's pending queue.
    pub max_pending_per_client: usize,
    /// Per-axis velocity clamp applied to submitted movement intents, mm/s.
    pub max_speed_mm_s: i64,
    /// Maximum encoded size of any client-to-server frame, in bytes.
    pub max_command_bytes: usize,
    /// Maximum encoded size of a `Snapshot` frame, in bytes.
    pub max_snapshot_bytes: usize,
    /// How far ahead of the last accepted sequence an input may be.
    pub seq_window: u64,
    /// Velocity policy for clients with no command applied in a tick.
    pub idle_policy: IdlePolicy,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            zone: ZoneId::new(1),
            spawn_center_mm: [0, 0, 0],
            spawn_spacing_mm: 0,
            player_half_mm: [400, 900, 400],
            player_mass: 70,
            dt_ns: DEFAULT_DT_NS,
            max_clients: DEFAULT_MAX_CLIENTS,
            max_commands_per_tick: DEFAULT_MAX_COMMANDS_PER_TICK,
            max_pending_per_client: DEFAULT_MAX_PENDING_PER_CLIENT,
            max_speed_mm_s: DEFAULT_MAX_SPEED_MM_S,
            max_command_bytes: DEFAULT_MAX_COMMAND_BYTES,
            max_snapshot_bytes: DEFAULT_MAX_SNAPSHOT_BYTES,
            seq_window: DEFAULT_SEQ_WINDOW,
            idle_policy: IdlePolicy::Zero,
        }
    }
}

impl ServerConfig {
    /// Check the configuration before a server is built.
    ///
    /// Among other checks this proves that a worst-case snapshot with
    /// `max_clients` players fits `max_snapshot_bytes`, so building a snapshot
    /// can never exceed the configured cap or allocate unbounded memory.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.dt_ns == 0 {
            return Err(ConfigError::ZeroTick);
        }
        if self.player_half_mm.iter().any(|extent| *extent <= 0) {
            return Err(ConfigError::InvalidHalfExtent);
        }
        if self.player_mass == 0 {
            return Err(ConfigError::ZeroMass);
        }
        if self.max_clients == 0 {
            return Err(ConfigError::ZeroClients);
        }
        if self.max_commands_per_tick == 0 {
            return Err(ConfigError::ZeroCommandsPerTick);
        }
        if self.max_pending_per_client == 0 {
            return Err(ConfigError::ZeroPendingCapacity);
        }
        if self.max_speed_mm_s < 0 {
            return Err(ConfigError::NegativeSpeedLimit);
        }
        if self.seq_window == 0 {
            return Err(ConfigError::ZeroSequenceWindow);
        }
        if self.spawn_spacing_mm < 0 {
            return Err(ConfigError::NegativeSpawnSpacing);
        }
        if self.max_command_bytes < INPUT_FRAME_LEN {
            return Err(ConfigError::CommandLimitTooSmall {
                limit: self.max_command_bytes,
                minimum: INPUT_FRAME_LEN,
            });
        }
        let minimum_snapshot = snapshot_frame_len(self.max_clients);
        if self.max_snapshot_bytes < minimum_snapshot {
            return Err(ConfigError::SnapshotLimitTooSmall {
                limit: self.max_snapshot_bytes,
                minimum: minimum_snapshot,
            });
        }
        for axis in 0..3 {
            if self.spawn_center_mm[axis]
                .checked_add(self.player_half_mm[axis])
                .is_none()
                || self.spawn_center_mm[axis]
                    .checked_sub(self.player_half_mm[axis])
                    .is_none()
            {
                return Err(ConfigError::SpawnOutOfRange);
            }
        }
        Ok(())
    }

    /// Decode limits for frames a server receives from clients.
    ///
    /// `max_frame_bytes` is `max_command_bytes`; player count is irrelevant for
    /// client messages but is set to `max_clients` so one limit type covers both
    /// directions.
    pub fn inbound_limits(&self) -> Limits {
        Limits {
            max_frame_bytes: self.max_command_bytes,
            max_name_bytes: MAX_NAME_BYTES,
            max_detail_bytes: MAX_DETAIL_BYTES,
            max_players: self.max_clients,
        }
    }

    /// Decode limits for frames a client receives from a server.
    ///
    /// `max_frame_bytes` is `max_snapshot_bytes`, which validation guarantees is
    /// at least the largest snapshot this server can produce and larger than any
    /// `Reject` frame; `max_players` is `max_clients`.
    pub fn outbound_limits(&self) -> Limits {
        Limits {
            max_frame_bytes: self.max_snapshot_bytes,
            max_name_bytes: MAX_NAME_BYTES,
            max_detail_bytes: MAX_DETAIL_BYTES,
            max_players: self.max_clients,
        }
    }
}

/// Reason a [`ServerConfig`] was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// `dt_ns` is zero.
    ZeroTick,
    /// A player half extent is zero or negative.
    InvalidHalfExtent,
    /// `player_mass` is zero, which would make the player body immovable.
    ZeroMass,
    /// `max_clients` is zero.
    ZeroClients,
    /// `max_commands_per_tick` is zero.
    ZeroCommandsPerTick,
    /// `max_pending_per_client` is zero.
    ZeroPendingCapacity,
    /// `max_speed_mm_s` is negative.
    NegativeSpeedLimit,
    /// `seq_window` is zero.
    ZeroSequenceWindow,
    /// `spawn_spacing_mm` is negative.
    NegativeSpawnSpacing,
    /// `max_command_bytes` cannot even hold a minimal `Input` frame.
    CommandLimitTooSmall {
        /// Configured limit.
        limit: usize,
        /// Smallest workable limit.
        minimum: usize,
    },
    /// `max_snapshot_bytes` cannot hold a worst-case snapshot.
    SnapshotLimitTooSmall {
        /// Configured limit.
        limit: usize,
        /// Smallest workable limit for `max_clients` players.
        minimum: usize,
    },
    /// `spawn_center_mm` plus or minus the player half extents overflows `i64`.
    SpawnOutOfRange,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroTick => f.write_str("dt_ns must be non-zero"),
            Self::InvalidHalfExtent => f.write_str("player half extents must be positive"),
            Self::ZeroMass => f.write_str("player mass must be non-zero"),
            Self::ZeroClients => f.write_str("max_clients must be non-zero"),
            Self::ZeroCommandsPerTick => f.write_str("max_commands_per_tick must be non-zero"),
            Self::ZeroPendingCapacity => f.write_str("max_pending_per_client must be non-zero"),
            Self::NegativeSpeedLimit => f.write_str("max_speed_mm_s must not be negative"),
            Self::ZeroSequenceWindow => f.write_str("seq_window must be non-zero"),
            Self::NegativeSpawnSpacing => f.write_str("spawn_spacing_mm must not be negative"),
            Self::CommandLimitTooSmall { limit, minimum } => {
                write!(
                    f,
                    "max_command_bytes {limit} is below the minimum {minimum}"
                )
            }
            Self::SnapshotLimitTooSmall { limit, minimum } => {
                write!(
                    f,
                    "max_snapshot_bytes {limit} is below the minimum {minimum}"
                )
            }
            Self::SpawnOutOfRange => f.write_str("spawn position overflows millimetre coordinates"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Reason an authority operation was refused.
///
/// Every variant maps to one [`RejectCode`] through [`ServerError::reject_code`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerError {
    /// The server already holds `max_clients` sessions.
    ServerFull,
    /// The `Join` claimed a client id that was already issued, active or retired.
    DuplicateClientId(ClientId),
    /// The `Join` claimed a non-zero client id that was never issued; ids are
    /// server-assigned.
    ClientIdNotServerAssigned(ClientId),
    /// A `Hello` or `Join` name exceeds [`MAX_NAME_BYTES`].
    NameTooLong {
        /// Actual byte length.
        len: usize,
        /// Configured bound.
        limit: usize,
    },
    /// The client is not connected (never joined or already left).
    UnknownClient(ClientId),
    /// The session token does not match the active session.
    BadSession {
        /// Client whose session was addressed.
        client: ClientId,
    },
    /// The sequence is zero, a duplicate or older than the last accepted one.
    StaleSequence {
        /// Client that sent the input.
        client: ClientId,
        /// Rejected sequence.
        seq: u64,
        /// Highest sequence already accepted for the session.
        last_accepted: u64,
    },
    /// The sequence is further ahead than the configured window.
    SequenceTooFarAhead {
        /// Client that sent the input.
        client: ClientId,
        /// Rejected sequence.
        seq: u64,
        /// Highest sequence already accepted for the session.
        last_accepted: u64,
        /// Configured window.
        window: u64,
    },
    /// The client's bounded pending queue is full.
    QueueFull {
        /// Client whose queue was full.
        client: ClientId,
    },
    /// The acknowledged tick is lower than the highest tick already acked.
    AckRegressed {
        /// Client that sent the ack.
        client: ClientId,
        /// Rejected tick.
        tick: u64,
        /// Highest tick already acked.
        last_acked: u64,
    },
    /// The acknowledged tick is higher than the newest snapshot built for the
    /// client (or higher than the authority tick).
    AckFuture {
        /// Client that sent the ack.
        client: ClientId,
        /// Rejected tick.
        tick: u64,
        /// Highest tick the client may acknowledge.
        max_allowed: u64,
    },
    /// No snapshot has been built for the client yet, so no tick can be acked.
    NoSnapshotSent {
        /// Client that sent the ack.
        client: ClientId,
        /// Rejected tick.
        tick: u64,
    },
    /// The monotonic client id space is exhausted.
    ClientIdsExhausted,
    /// The monotonic session token space is exhausted.
    SessionTokensExhausted,
    /// The authority tick counter would overflow.
    TickOverflow,
    /// The snapshot sequence counter would overflow.
    SnapshotSeqExhausted,
    /// The encoded snapshot would exceed `max_snapshot_bytes`.
    SnapshotTooLarge {
        /// Encoded size in bytes.
        encoded: usize,
        /// Configured limit.
        limit: usize,
    },
    /// An active session's body is missing from the authoritative world.
    WorldDesync {
        /// Client whose body is missing.
        client: ClientId,
        /// Missing body id.
        body: u64,
    },
}

impl ServerError {
    /// The [`RejectCode`] this error is reported as on the wire.
    pub fn reject_code(&self) -> RejectCode {
        match self {
            Self::ServerFull => RejectCode::ServerFull,
            Self::DuplicateClientId(_) => RejectCode::DuplicateClientId,
            Self::ClientIdNotServerAssigned(_) => RejectCode::ClientIdNotServerAssigned,
            Self::NameTooLong { .. } => RejectCode::NameTooLong,
            Self::UnknownClient(_) => RejectCode::UnknownClient,
            Self::BadSession { .. } => RejectCode::BadSession,
            Self::StaleSequence { .. } => RejectCode::StaleSequence,
            Self::SequenceTooFarAhead { .. } => RejectCode::SequenceTooFarAhead,
            Self::QueueFull { .. } => RejectCode::QueueFull,
            Self::AckRegressed { .. } => RejectCode::AckRegressed,
            Self::AckFuture { .. } | Self::NoSnapshotSent { .. } => RejectCode::AckFuture,
            Self::ClientIdsExhausted
            | Self::SessionTokensExhausted
            | Self::TickOverflow
            | Self::SnapshotSeqExhausted
            | Self::SnapshotTooLarge { .. }
            | Self::WorldDesync { .. } => RejectCode::Unavailable,
        }
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerFull => f.write_str("server full"),
            Self::DuplicateClientId(client) => write!(f, "client id already issued: {client}"),
            Self::ClientIdNotServerAssigned(client) => {
                write!(f, "client id is server assigned: {client}")
            }
            Self::NameTooLong { len, limit } => {
                write!(f, "name is {len} bytes, limit is {limit}")
            }
            Self::UnknownClient(client) => write!(f, "unknown client: {client}"),
            Self::BadSession { client } => write!(f, "bad session token for {client}"),
            Self::StaleSequence {
                client,
                seq,
                last_accepted,
            } => write!(
                f,
                "stale sequence {seq} for {client}: last accepted is {last_accepted}"
            ),
            Self::SequenceTooFarAhead {
                client,
                seq,
                last_accepted,
                window,
            } => write!(
                f,
                "sequence {seq} for {client} is outside window {window} after {last_accepted}"
            ),
            Self::QueueFull { client } => write!(f, "pending queue full for {client}"),
            Self::AckRegressed {
                client,
                tick,
                last_acked,
            } => write!(
                f,
                "ack tick {tick} for {client} regressed below {last_acked}"
            ),
            Self::AckFuture {
                client,
                tick,
                max_allowed,
            } => write!(f, "ack tick {tick} for {client} exceeds {max_allowed}"),
            Self::NoSnapshotSent { client, tick } => {
                write!(f, "no snapshot sent to {client}; cannot ack tick {tick}")
            }
            Self::ClientIdsExhausted => f.write_str("client id space exhausted"),
            Self::SessionTokensExhausted => f.write_str("session token space exhausted"),
            Self::TickOverflow => f.write_str("authority tick overflow"),
            Self::SnapshotSeqExhausted => f.write_str("snapshot sequence overflow"),
            Self::SnapshotTooLarge { encoded, limit } => {
                write!(f, "snapshot of {encoded} bytes exceeds limit {limit}")
            }
            Self::WorldDesync { client, body } => {
                write!(f, "body {body} of {client} is missing from the world")
            }
        }
    }
}

impl std::error::Error for ServerError {}

/// Result of a validated command submission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// The command was accepted into the bounded pending queue with the given
    /// (possibly clamped) velocity. It will be considered at the next tick.
    Queued {
        /// Accepted sequence number.
        seq: u64,
        /// Velocity actually stored, after per-axis clamping.
        velocity_mm_s: [i64; 3],
        /// Whether clamping changed the submitted velocity.
        clamped: bool,
    },
    /// The input carried [`Action::Disconnect`]; the session and body were
    /// removed instead of queueing its velocity.
    Disconnected {
        /// Body id that was despawned.
        body: u64,
        /// Whether [`World::despawn`] reported that it removed the body.
        despawned: bool,
    },
}

/// Result of removing a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaveInfo {
    /// Client that left.
    pub client: ClientId,
    /// Body id that was despawned.
    pub body: u64,
    /// Whether [`World::despawn`] reported that it removed the body.
    pub despawned: bool,
}

/// What one [`AuthoritativeServer::tick`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TickReport {
    /// Authority tick that was just completed.
    pub tick: u64,
    /// One acknowledgement per applied command, in ascending client id order.
    pub acks: Vec<CommandAck>,
    /// Commands dropped because `max_commands_per_tick` was exhausted.
    ///
    /// They were never applied and will not be retried; the affected bodies
    /// followed the idle policy for this tick.
    pub dropped_commands: usize,
    /// Older queued commands discarded because a newer command from the same
    /// client was preferred this tick.
    pub superseded_commands: usize,
    /// Statistics returned by the single [`World::tick`] call.
    pub stats: WorldStats,
}

/// The authoritative game server core: owns the world, sessions, tick and ids.
///
/// See the module documentation for the protocol rules the server enforces.
#[derive(Debug)]
pub struct AuthoritativeServer {
    config: ServerConfig,
    world: World,
    tick: u64,
    next_client_id: u64,
    next_session: u64,
    next_snapshot_seq: u64,
    sessions: BTreeMap<ClientId, Session>,
}

#[derive(Debug)]
struct Session {
    token: SessionToken,
    body: u64,
    name: String,
    pending: VecDeque<PendingCommand>,
    last_accepted_seq: u64,
    last_processed_seq: u64,
    highest_snapshot_tick: Option<u64>,
    acked_tick: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct PendingCommand {
    seq: u64,
    velocity_mm_s: [i64; 3],
    clamped: bool,
}

impl AuthoritativeServer {
    /// Build a server with an empty default [`World`].
    ///
    /// Starts at the world's tick (zero for a fresh world).
    pub fn new(config: ServerConfig) -> Result<Self, ConfigError> {
        Self::with_world(config, World::default())
    }

    /// Build a server around a caller-provided world (for scenes with statics).
    ///
    /// The starting authority tick is `world.ticks()`. The server takes
    /// ownership of the world and never hands out mutable access.
    pub fn with_world(config: ServerConfig, world: World) -> Result<Self, ConfigError> {
        config.validate()?;
        let tick = world.ticks();
        Ok(Self {
            config,
            world,
            tick,
            next_client_id: 1,
            next_session: 1,
            next_snapshot_seq: 1,
            sessions: BTreeMap::new(),
        })
    }

    /// The configuration in force.
    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    /// Current authority tick; equal to the owned world's tick.
    pub fn current_tick(&self) -> u64 {
        self.tick
    }

    /// Read-only view of the authoritative world (for inspection and tests).
    pub fn world(&self) -> &World {
        &self.world
    }

    /// Number of currently connected sessions.
    pub fn client_count(&self) -> usize {
        self.sessions.len()
    }

    /// Connected client ids in ascending order (the deterministic tick order).
    pub fn clients(&self) -> impl Iterator<Item = ClientId> + '_ {
        self.sessions.keys().copied()
    }

    /// World body id of a connected client.
    pub fn body_of(&self, client: ClientId) -> Option<u64> {
        self.sessions.get(&client).map(|session| session.body)
    }

    /// Display name a client joined with, if it is connected.
    pub fn player_name(&self, client: ClientId) -> Option<&str> {
        self.sessions
            .get(&client)
            .map(|session| session.name.as_str())
    }

    /// Highest input sequence applied for a connected client (`0` if none).
    pub fn last_processed_seq(&self, client: ClientId) -> Option<u64> {
        self.sessions
            .get(&client)
            .map(|session| session.last_processed_seq)
    }

    /// Highest snapshot tick acknowledged by a connected client.
    pub fn acked_tick(&self, client: ClientId) -> Option<u64> {
        self.sessions
            .get(&client)
            .and_then(|session| session.acked_tick)
    }

    /// Validate a state-free greeting.
    ///
    /// `Hello` has no authority effect; only the name bound is checked.
    pub fn hello(&self, hello: &Hello) -> Result<(), ServerError> {
        if hello.name.len() > MAX_NAME_BYTES {
            return Err(ServerError::NameTooLong {
                len: hello.name.len(),
                limit: MAX_NAME_BYTES,
            });
        }
        Ok(())
    }

    /// Join: allocate a never-reused client id and session token and spawn a
    /// real player body at a server-chosen position.
    ///
    /// `request.client` must be [`ClientId::NONE`]; the server owns the id
    /// space. A non-zero claim is rejected: an already-issued id (active or
    /// retired) as [`ServerError::DuplicateClientId`], any other as
    /// [`ServerError::ClientIdNotServerAssigned`]. A full server rejects with
    /// [`ServerError::ServerFull`]. Failed joins consume no id, token or body.
    pub fn join(&mut self, request: Join) -> Result<Welcome, ServerError> {
        if request.client != ClientId::NONE {
            if request.client.get() < self.next_client_id {
                return Err(ServerError::DuplicateClientId(request.client));
            }
            return Err(ServerError::ClientIdNotServerAssigned(request.client));
        }
        if request.name.len() > MAX_NAME_BYTES {
            return Err(ServerError::NameTooLong {
                len: request.name.len(),
                limit: MAX_NAME_BYTES,
            });
        }
        if self.sessions.len() >= self.config.max_clients {
            return Err(ServerError::ServerFull);
        }
        let next_client_id = self.next_client_id;
        let Some(following_client_id) = next_client_id.checked_add(1) else {
            return Err(ServerError::ClientIdsExhausted);
        };
        let session_token = self.next_session;
        let Some(following_session) = session_token.checked_add(1) else {
            return Err(ServerError::SessionTokensExhausted);
        };
        let client = ClientId::new(next_client_id);
        let session = SessionToken::new(session_token);
        let body = self.spawn_player(client);
        self.next_client_id = following_client_id;
        self.next_session = following_session;
        self.sessions.insert(
            client,
            Session {
                token: session,
                body,
                name: request.name,
                pending: VecDeque::new(),
                last_accepted_seq: 0,
                last_processed_seq: 0,
                highest_snapshot_tick: None,
                acked_tick: None,
            },
        );
        Ok(Welcome {
            client,
            body,
            session,
            tick: self.tick,
        })
    }

    fn spawn_player(&mut self, client: ClientId) -> u64 {
        let config = &self.config;
        let slot = i128::from(client.get().saturating_sub(1));
        let offset = slot.saturating_mul(i128::from(config.spawn_spacing_mm));
        let x = i128::from(config.spawn_center_mm[0])
            .saturating_add(offset)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        let center = [x, config.spawn_center_mm[1], config.spawn_center_mm[2]];
        let half = config.player_half_mm;
        let aabb = Aabb::new(
            [
                center[0].saturating_sub(half[0]),
                center[1].saturating_sub(half[1]),
                center[2].saturating_sub(half[2]),
            ],
            [
                center[0].saturating_add(half[0]),
                center[1].saturating_add(half[1]),
                center[2].saturating_add(half[2]),
            ],
        );
        self.world
            .spawn(config.zone.get(), aabb, [0, 0, 0], config.player_mass)
    }

    /// Submit a client command after validating client, session and sequence.
    ///
    /// Validation order: client exists, session matches, `seq` is strictly above
    /// the last accepted sequence and within `seq_window`, then action and queue
    /// capacity. Velocity components are clamped to `[-max_speed_mm_s,
    /// max_speed_mm_s]` and acceptance reports `clamped: true` instead of
    /// silently widening authority. A full queue rejects with
    /// [`ServerError::QueueFull`] and does not consume the sequence, so the same
    /// `seq` may be retried once space is available.
    ///
    /// [`Action::Disconnect`] validates the same way and then removes the
    /// session and despawns the body; its velocity is not queued.
    pub fn submit_command(&mut self, input: Input) -> Result<SubmitOutcome, ServerError> {
        let client = input.client;
        let Some(session) = self.sessions.get(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        if session.token != input.session {
            return Err(ServerError::BadSession { client });
        }
        let last_accepted = session.last_accepted_seq;
        if input.seq <= last_accepted {
            return Err(ServerError::StaleSequence {
                client,
                seq: input.seq,
                last_accepted,
            });
        }
        let window = self.config.seq_window;
        if input.seq - last_accepted > window {
            return Err(ServerError::SequenceTooFarAhead {
                client,
                seq: input.seq,
                last_accepted,
                window,
            });
        }
        if input.action == Action::Disconnect {
            let info = self.leave(client, input.session)?;
            return Ok(SubmitOutcome::Disconnected {
                body: info.body,
                despawned: info.despawned,
            });
        }
        let max_speed = self.config.max_speed_mm_s;
        let clamped_velocity = [
            input.velocity_mm_s[0].clamp(-max_speed, max_speed),
            input.velocity_mm_s[1].clamp(-max_speed, max_speed),
            input.velocity_mm_s[2].clamp(-max_speed, max_speed),
        ];
        let clamped = clamped_velocity != input.velocity_mm_s;
        let Some(session) = self.sessions.get_mut(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        if session.pending.len() >= self.config.max_pending_per_client {
            return Err(ServerError::QueueFull { client });
        }
        session.pending.push_back(PendingCommand {
            seq: input.seq,
            velocity_mm_s: clamped_velocity,
            clamped,
        });
        session.last_accepted_seq = input.seq;
        Ok(SubmitOutcome::Queued {
            seq: input.seq,
            velocity_mm_s: clamped_velocity,
            clamped,
        })
    }

    /// Advance the authority by one fixed step.
    ///
    /// For each session the newest pending command is taken (older pending
    /// commands are superseded), commands are applied in ascending client id
    /// order up to `max_commands_per_tick`, each applied command calls
    /// [`World::set_velocity`] and records its `processed_seq`, every remaining
    /// session gets the idle policy, and finally [`World::tick`] runs once with
    /// `dt_ns`. The authority tick advances by exactly one and is never supplied
    /// by a client.
    pub fn tick(&mut self) -> Result<TickReport, ServerError> {
        let next_tick = self.tick.checked_add(1).ok_or(ServerError::TickOverflow)?;
        let zone = self.config.zone.get();

        // `latest` ends up in ascending ClientId order because `sessions` is a
        // BTreeMap keyed by ClientId.
        let mut latest: Vec<(ClientId, PendingCommand)> = Vec::new();
        let mut superseded = 0usize;
        for (client, session) in self.sessions.iter_mut() {
            if let Some(command) = session.pending.pop_back() {
                superseded += session.pending.len();
                session.pending.clear();
                latest.push((*client, command));
            }
        }

        let mut acks: Vec<CommandAck> = Vec::new();
        let mut applied: BTreeSet<ClientId> = BTreeSet::new();
        let mut dropped = 0usize;
        for (client, command) in latest {
            if acks.len() >= self.config.max_commands_per_tick {
                dropped += 1;
                continue;
            }
            let Some(session) = self.sessions.get(&client) else {
                dropped += 1;
                continue;
            };
            let body = session.body;
            let token = session.token;
            if self.world.set_velocity(zone, body, command.velocity_mm_s) {
                if let Some(session) = self.sessions.get_mut(&client) {
                    session.last_processed_seq = command.seq;
                }
                applied.insert(client);
                acks.push(CommandAck {
                    client,
                    session: token,
                    tick: next_tick,
                    processed_seq: command.seq,
                    velocity_mm_s: command.velocity_mm_s,
                    clamped: command.clamped,
                });
            } else {
                // Defensive: an active session's body should always exist.
                dropped += 1;
            }
        }

        if self.config.idle_policy == IdlePolicy::Zero {
            for (client, session) in &self.sessions {
                if !applied.contains(client) {
                    self.world.set_velocity(zone, session.body, [0, 0, 0]);
                }
            }
        }

        let stats = self.world.tick(self.config.dt_ns);
        debug_assert_eq!(self.world.ticks(), next_tick);
        self.tick = next_tick;
        Ok(TickReport {
            tick: next_tick,
            acks,
            dropped_commands: dropped,
            superseded_commands: superseded,
            stats,
        })
    }

    /// Build a full snapshot for `client`, read from the live world bodies.
    ///
    /// The snapshot gets the next global `snapshot_seq` and the current tick,
    /// lists every connected player in ascending client id order with the
    /// body's actual centre and velocity after the latest tick, and records the
    /// tick as the highest tick for which this client may send an [`Ack`].
    /// The size is checked against `max_snapshot_bytes` before allocating the
    /// player list or consuming a sequence number.
    pub fn snapshot_for(&mut self, client: ClientId) -> Result<Snapshot, ServerError> {
        let Some(session) = self.sessions.get(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        let token = session.token;
        let player_count = self.sessions.len();
        let frame_len = snapshot_frame_len(player_count);
        if frame_len > self.config.max_snapshot_bytes {
            return Err(ServerError::SnapshotTooLarge {
                encoded: frame_len,
                limit: self.config.max_snapshot_bytes,
            });
        }
        let next_seq = self.next_snapshot_seq;
        let Some(following_seq) = next_seq.checked_add(1) else {
            return Err(ServerError::SnapshotSeqExhausted);
        };
        let zone = self.world.zone(self.config.zone.get());
        let mut players = Vec::with_capacity(player_count);
        for (player_client, player_session) in &self.sessions {
            let Some(body) = zone.and_then(|zone| zone.body(player_session.body)) else {
                return Err(ServerError::WorldDesync {
                    client: *player_client,
                    body: player_session.body,
                });
            };
            players.push(PlayerSnapshot {
                client: *player_client,
                body: body.id,
                center_mm: body.center_mm,
                velocity_mm_s: body.velocity_mm_s,
                last_seq: player_session.last_processed_seq,
                connected: true,
            });
        }
        let tick = self.tick;
        self.next_snapshot_seq = following_seq;
        if let Some(session) = self.sessions.get_mut(&client) {
            session.highest_snapshot_tick = Some(tick);
        }
        Ok(Snapshot {
            client,
            session: token,
            tick,
            snapshot_seq: next_seq,
            players,
        })
    }

    /// Build one full snapshot per connected client, in ascending client id
    /// order. Each snapshot has its own `snapshot_seq` and recipient session.
    pub fn snapshots(&mut self) -> Result<Vec<(ClientId, Snapshot)>, ServerError> {
        let clients: Vec<ClientId> = self.sessions.keys().copied().collect();
        let mut out = Vec::with_capacity(clients.len());
        for client in clients {
            out.push((client, self.snapshot_for(client)?));
        }
        Ok(out)
    }

    /// Apply a client's acknowledgement of a snapshot tick.
    ///
    /// The tick must not be lower than the highest tick already acked, and must
    /// not be higher than the newest tick for which a snapshot was built for
    /// this client (nor higher than the authority tick). Re-acking the same
    /// tick succeeds without changing state. Only the highest acked tick is
    /// stored per session, so ack tracking is bounded by `max_clients`.
    pub fn ack_snapshot(&mut self, ack: Ack) -> Result<(), ServerError> {
        let current_tick = self.tick;
        let client = ack.client;
        let Some(session) = self.sessions.get_mut(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        if session.token != ack.session {
            return Err(ServerError::BadSession { client });
        }
        if let Some(last_acked) = session.acked_tick {
            if ack.tick < last_acked {
                return Err(ServerError::AckRegressed {
                    client,
                    tick: ack.tick,
                    last_acked,
                });
            }
        }
        let Some(sent_tick) = session.highest_snapshot_tick else {
            return Err(ServerError::NoSnapshotSent {
                client,
                tick: ack.tick,
            });
        };
        let max_allowed = sent_tick.min(current_tick);
        if ack.tick > max_allowed {
            return Err(ServerError::AckFuture {
                client,
                tick: ack.tick,
                max_allowed,
            });
        }
        session.acked_tick = Some(
            session
                .acked_tick
                .map_or(ack.tick, |last_acked| last_acked.max(ack.tick)),
        );
        Ok(())
    }

    /// Remove a session and despawn its body through [`World::despawn`].
    ///
    /// Pending commands are discarded with the session. Wrong session tokens
    /// and unknown or already-left clients are rejected without changing state.
    pub fn leave(
        &mut self,
        client: ClientId,
        session: SessionToken,
    ) -> Result<LeaveInfo, ServerError> {
        let Some(existing) = self.sessions.get(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        if existing.token != session {
            return Err(ServerError::BadSession { client });
        }
        let Some(removed) = self.sessions.remove(&client) else {
            return Err(ServerError::UnknownClient(client));
        };
        let despawned = self.world.despawn(self.config.zone.get(), removed.body);
        Ok(LeaveInfo {
            client,
            body: removed.body,
            despawned,
        })
    }

    /// Handle one decoded client message and return the replies to send, in
    /// order.
    ///
    /// * `Hello` is validated and ignored (no reply on success).
    /// * `Join` success returns `Welcome` followed immediately by a full
    ///   `Snapshot`, so a fresh or reconnected client is restored from complete
    ///   state without any delta history.
    /// * `Input` and `Ack` succeed silently; the tick report and snapshots carry
    ///   the results. `Input` with [`Action::Disconnect`] and `Leave` remove the
    ///   session silently.
    /// * Any refusal returns a single [`Message::Reject`] with the mapped
    ///   [`RejectCode`] and a static detail string.
    /// * Server-to-client message types sent to the server are refused as
    ///   `UnexpectedMessage`.
    pub fn handle_message(&mut self, message: Message) -> Vec<Message> {
        match message {
            Message::Hello(hello) => match self.hello(&hello) {
                Ok(()) => Vec::new(),
                Err(error) => vec![Message::Reject(reject_for(
                    &error,
                    ClientId::NONE,
                    SessionToken::NONE,
                ))],
            },
            Message::Join(join) => {
                let claimed = join.client;
                match self.join(join) {
                    Ok(welcome) => {
                        let client = welcome.client;
                        let session = welcome.session;
                        match self.snapshot_for(client) {
                            Ok(snapshot) => {
                                vec![Message::Welcome(welcome), Message::Snapshot(snapshot)]
                            }
                            Err(error) => {
                                // Defensive rollback; validated configs cannot
                                // reach this path in normal operation.
                                let _ = self.leave(client, session);
                                vec![Message::Reject(reject_for(&error, client, session))]
                            }
                        }
                    }
                    Err(error) => vec![Message::Reject(reject_for(
                        &error,
                        claimed,
                        SessionToken::NONE,
                    ))],
                }
            }
            Message::Input(input) => {
                let (client, session) = (input.client, input.session);
                match self.submit_command(input) {
                    Ok(_) => Vec::new(),
                    Err(error) => vec![Message::Reject(reject_for(&error, client, session))],
                }
            }
            Message::Ack(ack) => {
                let (client, session) = (ack.client, ack.session);
                match self.ack_snapshot(ack) {
                    Ok(()) => Vec::new(),
                    Err(error) => vec![Message::Reject(reject_for(&error, client, session))],
                }
            }
            Message::Leave(leave) => {
                let (client, session) = (leave.client, leave.session);
                match self.leave(client, session) {
                    Ok(_) => Vec::new(),
                    Err(error) => vec![Message::Reject(reject_for(&error, client, session))],
                }
            }
            other => {
                let (client, session) = message_identity(&other);
                vec![Message::Reject(Reject {
                    code: RejectCode::UnexpectedMessage,
                    client,
                    session,
                    detail: RejectCode::UnexpectedMessage.message().to_owned(),
                })]
            }
        }
    }
}

fn reject_for(error: &ServerError, client: ClientId, session: SessionToken) -> Reject {
    let code = error.reject_code();
    Reject {
        code,
        client,
        session,
        detail: code.message().to_owned(),
    }
}

fn message_identity(message: &Message) -> (ClientId, SessionToken) {
    match message {
        Message::Join(join) => (join.client, SessionToken::NONE),
        Message::Welcome(welcome) => (welcome.client, welcome.session),
        Message::Input(input) => (input.client, input.session),
        Message::Snapshot(snapshot) => (snapshot.client, snapshot.session),
        Message::Ack(ack) => (ack.client, ack.session),
        Message::CommandAck(ack) => (ack.client, ack.session),
        Message::Reject(reject) => (reject.client, reject.session),
        Message::Leave(leave) => (leave.client, leave.session),
        Message::Hello(_) => (ClientId::NONE, SessionToken::NONE),
    }
}
