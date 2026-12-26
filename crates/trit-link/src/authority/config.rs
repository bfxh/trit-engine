//! Server defaults, `IdlePolicy`, `ServerConfig` and `ConfigError`.
//!
//! Split out of `authority.rs` in round 107; same code, own module.

use super::*;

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
