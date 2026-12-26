//! Prediction limits, config, pending input, reconcile report and error type.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Largest fixed step a [`PredictionConfig`] accepts: one second in nanoseconds.
///
/// A larger step is refused with [`PredictionError::InvalidConfig`] so a single
/// predicted tick can never span an unreasonable amount of time.
pub const MAX_CONFIG_DT_NS: u64 = 1_000_000_000;

/// Largest per-axis speed cap a [`PredictionConfig`] accepts, millimetres per
/// second (1 000 km/s).
///
/// Combined with [`MAX_CONFIG_DT_NS`] and [`MAX_CONFIG_PENDING`] this bounds
/// every single-tick step to at most 1 000 000 000 mm and every pending replay
/// to well within `i64`, so only deliberately extreme authoritative centres can
/// overflow coordinates.
pub const MAX_CONFIG_SPEED_MM_S: i64 = 1_000_000_000;

/// Largest pending-input capacity a [`PredictionConfig`] accepts.
pub const MAX_CONFIG_PENDING: usize = 4096;

/// Pending-input capacity used by [`PredictionConfig::default`] and
/// [`PredictionConfig::from_server_config`].
pub const DEFAULT_MAX_PENDING: usize = 256;

/// Static configuration of a [`Predictor`].
///
/// The fields mirror the authority settings the prediction depends on: the
/// fixed step passed to the world tick and the per-axis velocity clamp applied
/// to submitted commands. [`PredictionConfig::from_server_config`] copies both
/// from a trit-link [`ServerConfig`] and validates them against this crate's
/// bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PredictionConfig {
    /// Fixed simulation step in nanoseconds; `1..=MAX_CONFIG_DT_NS`.
    pub dt_ns: u64,
    /// Per-axis velocity clamp in millimetres per second, applied as
    /// `velocity.clamp(-max_speed_mm_s, max_speed_mm_s)`; `1..=MAX_CONFIG_SPEED_MM_S`.
    pub max_speed_mm_s: i64,
    /// Maximum number of unacknowledged predicted inputs kept for replay;
    /// `1..=MAX_CONFIG_PENDING`.
    pub max_pending: usize,
}

impl Default for PredictionConfig {
    /// Safe defaults: the trit-link default 60 Hz step
    /// (`1_000_000_000 / 60` ns), the trit-link default speed cap
    /// (`10_000` mm/s) and [`DEFAULT_MAX_PENDING`] pending inputs.
    fn default() -> Self {
        Self {
            dt_ns: DEFAULT_DT_NS,
            max_speed_mm_s: DEFAULT_MAX_SPEED_MM_S,
            max_pending: DEFAULT_MAX_PENDING,
        }
    }
}

impl PredictionConfig {
    /// Build and validate a configuration.
    ///
    /// Returns [`PredictionError::InvalidConfig`] unless `dt_ns` is in
    /// `1..=MAX_CONFIG_DT_NS`, `max_speed_mm_s` is in
    /// `1..=MAX_CONFIG_SPEED_MM_S` and `max_pending` is in
    /// `1..=MAX_CONFIG_PENDING`.
    pub fn new(
        dt_ns: u64,
        max_speed_mm_s: i64,
        max_pending: usize,
    ) -> Result<Self, PredictionError> {
        let config = Self {
            dt_ns,
            max_speed_mm_s,
            max_pending,
        };
        config.validate()?;
        Ok(config)
    }

    /// Build a configuration from a server's `dt_ns` and `max_speed_mm_s`,
    /// using [`DEFAULT_MAX_PENDING`].
    ///
    /// A server whose `dt_ns` is zero or exceeds [`MAX_CONFIG_DT_NS`], or whose
    /// `max_speed_mm_s` is zero, negative or above [`MAX_CONFIG_SPEED_MM_S`], is
    /// refused with [`PredictionError::InvalidConfig`] instead of silently
    /// clamping; build the configuration explicitly if a different pending
    /// capacity is needed.
    pub fn from_server_config(server: &ServerConfig) -> Result<Self, PredictionError> {
        Self::new(server.dt_ns, server.max_speed_mm_s, DEFAULT_MAX_PENDING)
    }

    /// Check every field against its accepted range.
    ///
    /// Returns [`PredictionError::InvalidConfig`] on the first violation.
    pub fn validate(&self) -> Result<(), PredictionError> {
        if self.dt_ns == 0 || self.dt_ns > MAX_CONFIG_DT_NS {
            return Err(PredictionError::InvalidConfig);
        }
        if self.max_speed_mm_s <= 0 || self.max_speed_mm_s > MAX_CONFIG_SPEED_MM_S {
            return Err(PredictionError::InvalidConfig);
        }
        if self.max_pending == 0 || self.max_pending > MAX_CONFIG_PENDING {
            return Err(PredictionError::InvalidConfig);
        }
        Ok(())
    }

    /// Clamp one velocity per axis exactly like the authority's command clamp.
    ///
    /// Requires a validated configuration (`max_speed_mm_s > 0`).
    pub(super) fn clamp_velocity(&self, velocity_mm_s: [i64; 3]) -> [i64; 3] {
        let max_speed = self.max_speed_mm_s;
        [
            velocity_mm_s[0].clamp(-max_speed, max_speed),
            velocity_mm_s[1].clamp(-max_speed, max_speed),
            velocity_mm_s[2].clamp(-max_speed, max_speed),
        ]
    }
}

/// One predicted input that the server has not yet acknowledged.
///
/// Stored in the predictor's pending queue and replayed on reconciliation with
/// the already-clamped velocity that was returned in the [`Input`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingInput {
    /// Input sequence number carried by the [`Input`] returned from
    /// [`Predictor::predict`].
    pub seq: u64,
    /// Per-axis clamped velocity, millimetres per second.
    pub velocity_mm_s: [i64; 3],
}

/// What one successful [`Predictor::on_snapshot`] did.
///
/// All centres are millimetres and exact integers. See
/// [`Predictor::on_snapshot`] for the computation and the meaning of each
/// field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Authority tick carried by the reconciled snapshot.
    pub tick: u64,
    /// Snapshot sequence number carried by the reconciled snapshot. The
    /// predictor reports it but does not track or validate it.
    pub snapshot_seq: u64,
    /// The local player's `last_seq` in the snapshot: the highest input
    /// sequence the server has applied for this session (`0` if none).
    pub acked_seq: u64,
    /// Number of pending inputs removed because their `seq <= acked_seq`.
    /// They were acknowledged or skipped by the server and are never replayed.
    pub pruned: usize,
    /// Number of pending inputs kept (`seq > acked_seq`) and replayed, one tick
    /// each. Equals the pending queue length after reconciliation.
    pub replayed: usize,
    /// Authoritative centre of the local player read from the snapshot.
    pub authoritative_center_mm: [i64; 3],
    /// Predicted centre after reconciliation:
    /// `authoritative_center_mm` plus one free-body tick per replayed input.
    /// Stored as [`Predictor::predicted_center_mm`].
    pub predicted_center_mm: [i64; 3],
    /// Predicted centre before this reconciliation, or `None` on the first
    /// snapshot.
    pub previous_predicted_center_mm: Option<[i64; 3]>,
    /// Change applied to the prediction:
    /// `predicted_center_mm - previous_predicted_center_mm` per axis, or
    /// `[0, 0, 0]` on the first snapshot. Positive means the corrected
    /// prediction moved up.
    pub divergence_mm: [i64; 3],
    /// Visual offset stored by this reconciliation:
    /// `old_visual_center_mm - predicted_center_mm` per axis, where
    /// `old_visual_center_mm` was the visual centre before the call. Adding it
    /// to `predicted_center_mm` reproduces the pre-reconciliation visual centre,
    /// so rendering does not jump. Equals
    /// `previous_correction_mm - divergence_mm` whenever a previous prediction
    /// existed. Stored as [`Predictor::correction_mm`].
    pub correction_mm: [i64; 3],
    /// Visual centre after reconciliation:
    /// `predicted_center_mm + correction_mm`. Equals the visual centre before
    /// the call (or the predicted centre on the first snapshot).
    pub visual_center_mm: [i64; 3],
}

/// Reason a predictor refused a configuration, welcome, prediction or snapshot.
///
/// Every error returned by [`Predictor::predict`], [`Predictor::on_snapshot`],
/// [`Predictor::try_visual_center_mm`] or [`Predictor::new`] leaves the
/// predictor exactly as it was before the call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PredictionError {
    /// The configuration violates a [`PredictionConfig`] bound.
    InvalidConfig,
    /// The `Welcome` has a zero client id, a zero body id or a zero session
    /// token.
    InvalidWelcome,
    /// No authoritative snapshot has been reconciled yet, so there is no centre
    /// to predict from.
    NoAuthoritativeState,
    /// The pending queue already holds `limit` unacknowledged inputs.
    PendingFull {
        /// Configured `max_pending` limit.
        limit: usize,
    },
    /// The next input sequence cannot be incremented without overflowing `u64`.
    SeqExhausted,
    /// A predicted or visual centre, or a correction/divergence component, does
    /// not fit in `i64`. The predictor is left unchanged.
    CoordinateOverflow,
    /// The snapshot is addressed to a different client than the bound welcome.
    WrongClient {
        /// Client id the predictor is bound to.
        expected: ClientId,
        /// Client id named by the snapshot.
        got: ClientId,
    },
    /// The snapshot carries a different session token than the bound welcome.
    WrongSession {
        /// Session token the predictor is bound to.
        expected: SessionToken,
        /// Session token carried by the snapshot.
        got: SessionToken,
    },
    /// The snapshot's player list does not contain the bound client.
    MissingPlayer {
        /// Client id that was not found.
        client: ClientId,
    },
    /// The local player entry names a different body than the welcome.
    BodyMismatch {
        /// Body id from the welcome.
        expected: u64,
        /// Body id listed in the snapshot.
        got: u64,
    },
    /// The local player entry is marked as disconnected (`connected == false`).
    ///
    /// The predictor state is not modified; the caller should stop predicting
    /// and discard the predictor (a reconnect needs a new `Welcome`).
    Disconnected {
        /// Client id of the disconnected player.
        client: ClientId,
    },
    /// The snapshot tick is lower than the last reconciled tick, or lower than
    /// the welcome tick before any snapshot was reconciled.
    SnapshotRegressed {
        /// Lower bound: the last reconciled tick, or the welcome tick if no
        /// snapshot has been reconciled yet.
        previous: u64,
        /// Tick carried by the refused snapshot.
        got: u64,
    },
}

impl fmt::Display for PredictionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig => f.write_str("invalid prediction configuration"),
            Self::InvalidWelcome => f.write_str("invalid welcome"),
            Self::NoAuthoritativeState => {
                f.write_str("no authoritative snapshot has been reconciled yet")
            }
            Self::PendingFull { limit } => {
                write!(f, "pending input queue is full (limit {limit})")
            }
            Self::SeqExhausted => f.write_str("input sequence space exhausted"),
            Self::CoordinateOverflow => f.write_str("predicted coordinate overflows i64"),
            Self::WrongClient { expected, got } => {
                write!(f, "snapshot for {got}, predictor is bound to {expected}")
            }
            Self::WrongSession { expected, got } => {
                write!(f, "snapshot session {got} does not match {expected}")
            }
            Self::MissingPlayer { client } => {
                write!(f, "snapshot does not list player {client}")
            }
            Self::BodyMismatch { expected, got } => {
                write!(f, "snapshot player body {got} does not match {expected}")
            }
            Self::Disconnected { client } => {
                write!(f, "player {client} is marked disconnected")
            }
            Self::SnapshotRegressed { previous, got } => {
                write!(f, "snapshot tick {got} regressed below {previous}")
            }
        }
    }
}

impl std::error::Error for PredictionError {}
