//! **L3 · predict** — client-side movement prediction, authoritative
//! reconciliation and visual smoothing offsets for [`trit_link`] sessions.
//!
//! [`Predictor`] binds to the [`Welcome`] issued by a trit-link authority and
//! consumes that authority's full [`Snapshot`] messages. It predicts only the
//! local player's free translational motion for upcoming ticks and reconciles
//! each authoritative snapshot against that prediction. It never modifies the
//! authority, never writes to the network and never invents authoritative
//! state.
//!
//! # Prediction model
//!
//! The authoritative server moves a player body once per tick: it writes the
//! clamp of the latest applied command velocity into the body (or `[0, 0, 0]`
//! when no command is applied and the idle policy zeroes it), advances the
//! world by the fixed `dt_ns`, and copies the resulting box centre back to the
//! body. For an unobstructed body that step is, per axis:
//!
//! ```text
//! n = velocity_mm_s * dt_ns                    (exact integer, i128)
//! step_mm = (n + 500_000_000) / 1_000_000_000  if n >= 0
//!         = (n - 500_000_000) / 1_000_000_000  if n < 0
//! center_mm += step_mm
//! ```
//!
//! Integer division truncates toward zero, so `step_mm` is
//! `velocity_mm_s * dt_ns / 1_000_000_000` rounded to the nearest millimetre
//! with exact halves rounded away from zero. No residual is carried between
//! ticks: every tick rounds its own displacement. [`Predictor`] reproduces this
//! formula exactly using integer arithmetic only (no floating point), with
//! `i128` intermediates so no intermediate wraps.
//!
//! Each call to [`Predictor::predict`] is one local tick: it clamps the
//! velocity per axis to `[-max_speed_mm_s, max_speed_mm_s]` (the same clamp the
//! authority applies to submitted commands), advances the predicted centre by
//! one step, records the input as pending and returns the [`Input`] for the
//! caller to send. Prediction starts only after the first authoritative
//! snapshot; before that the centre is unknown.
//!
//! # Reconciliation
//!
//! [`Predictor::on_snapshot`] validates the snapshot, takes the local player's
//! authoritative centre from it as the new base and replays every still
//! unacknowledged pending input (`seq > own.last_seq`), one tick per input, in
//! sequence order. Pending inputs with `seq <= own.last_seq` are removed
//! without replay: an acknowledged input is already inside the authoritative
//! centre, and an input the server skipped (superseded by a newer sequence or
//! dropped) can never be applied later, so replaying it would be wrong.
//!
//! The resulting centre is the new `predicted_center_mm`. Because snapshots
//! arrive asynchronously the corrected prediction can jump. To keep rendering
//! continuous, the predictor stores a visual offset:
//!
//! ```text
//! old_visual = previous predicted centre + previous correction
//! correction = old_visual - new predicted centre
//! visual     = new predicted centre + correction      (= old_visual)
//! ```
//!
//! [`Predictor::decay_correction`] halves each correction component toward zero
//! (integer truncation: `-1` becomes `0`, `-3` becomes `-1`) once per call, so
//! the caller chooses the cadence (per render frame or per fixed step) with no
//! wall clock; the visual centre then converges on the predicted centre.
//! [`Predictor::clear_correction`] snaps it immediately.
//!
//! # Scope and non-goals
//!
//! * Only the local player's own body is predicted. Other players in a snapshot
//!   are ignored; there is no remote-player prediction, interpolation or
//!   rollback.
//! * Only free translational movement is predicted. Static geometry, moving
//!   platforms, blocks by other bodies, rotation and any other solver response
//!   are not simulated here; the authoritative snapshot overrides the
//!   prediction and the difference becomes visual correction. With an
//!   obstructed body the prediction is optimistic until the next snapshot
//!   corrects it.
//! * A pending input is modelled as one future tick in which the server applies
//!   that command. If the server instead supersedes or drops the command
//!   (several commands queued before one tick, per-tick command budget
//!   exhausted, a transport loss followed by a newer input, or an idle tick
//!   before the command arrives), the next snapshot disagrees and
//!   reconciliation fixes the predicted centre and visual offset.
//! * No other entity is rolled back, no world or physics state is owned, and no
//!   network I/O is performed. The caller sends the returned [`Input`] and feeds
//!   the resulting snapshots back.
//!
//! # Calling sequence and retransmission
//!
//! 1. Build a [`Predictor`] from the `Welcome` and a [`PredictionConfig`] built
//!    from the server's `dt_ns` and `max_speed_mm_s` (for example with
//!    [`PredictionConfig::from_server_config`]).
//! 2. Feed the first snapshot to [`Predictor::on_snapshot`] to establish the
//!    authoritative centre.
//! 3. Once per fixed client tick call [`Predictor::predict`] with the desired
//!    velocity and send the returned [`Input`] unchanged. `predict` performs no
//!    network I/O. If the transport drops the frame, resend that same `Input`
//!    (same `seq`) without calling `predict` again; calling `predict` again
//!    would consume a new sequence and advance the prediction by another tick.
//!    If the server rejects an input (for example its queue is full), do not
//!    predict a second time for the same tick: retry the same frame once the
//!    server can accept it, or let the next snapshot reconcile.
//! 4. Feed every snapshot addressed to this session to
//!    [`Predictor::on_snapshot`], inspect the returned [`ReconcileReport`], and
//!    call [`Predictor::decay_correction`] once per render frame or fixed step.
//! 5. Render at [`Predictor::visual_center_mm`] (predicted centre plus the
//!    decaying correction); read [`Predictor::predicted_center_mm`] for the
//!    unsmoothed prediction.
//!
//! All state-changing calls validate and compute first and commit last: on any
//! error the predictor is exactly as it was before the call.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::VecDeque;
use std::fmt;

use trit_link::{
    Action, ClientId, Input, ServerConfig, SessionToken, Snapshot, Welcome, DEFAULT_DT_NS,
    DEFAULT_MAX_SPEED_MM_S,
};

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
    fn clamp_velocity(&self, velocity_mm_s: [i64; 3]) -> [i64; 3] {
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

/// Client-side predictor and reconciler for one local player session.
///
/// Created from the server's [`Welcome`]; see the [module documentation](self)
/// for the model, calling sequence and non-goals.
#[derive(Clone, Debug)]
pub struct Predictor {
    welcome: Welcome,
    config: PredictionConfig,
    next_seq: u64,
    pending: VecDeque<PendingInput>,
    predicted_center_mm: Option<[i64; 3]>,
    correction_mm: [i64; 3],
    authoritative_center_mm: Option<[i64; 3]>,
    last_authoritative_tick: Option<u64>,
    last_acked_seq: Option<u64>,
}

impl Predictor {
    /// Bind a predictor to a `Welcome` and configuration.
    ///
    /// The welcome must have a non-zero client id, a non-zero body id and a
    /// non-zero session token (the same shape trit-link's authority issues);
    /// otherwise [`PredictionError::InvalidWelcome`] is returned. The
    /// configuration is validated first ([`PredictionError::InvalidConfig`]).
    ///
    /// The predicted centre starts unknown and stays `None` until the first
    /// successful [`Predictor::on_snapshot`].
    pub fn new(welcome: &Welcome, config: PredictionConfig) -> Result<Self, PredictionError> {
        config.validate()?;
        if welcome.client.is_none() || welcome.body == 0 || welcome.session.is_none() {
            return Err(PredictionError::InvalidWelcome);
        }
        Ok(Self {
            welcome: welcome.clone(),
            config,
            next_seq: 1,
            pending: VecDeque::new(),
            predicted_center_mm: None,
            correction_mm: [0; 3],
            authoritative_center_mm: None,
            last_authoritative_tick: None,
            last_acked_seq: None,
        })
    }

    /// The bound `Welcome`.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// The configuration in force.
    pub fn config(&self) -> &PredictionConfig {
        &self.config
    }

    /// Sequence number the next [`Predictor::predict`] call will use.
    ///
    /// Starts at `1` and increases by one per successful prediction.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Unacknowledged inputs in ascending sequence order, oldest first.
    pub fn pending(&self) -> &VecDeque<PendingInput> {
        &self.pending
    }

    /// Number of unacknowledged inputs held for replay.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Whether an authoritative snapshot has been reconciled yet.
    pub fn has_authoritative(&self) -> bool {
        self.predicted_center_mm.is_some()
    }

    /// Predicted local-player centre, or `None` before the first snapshot.
    ///
    /// This is the authoritative base plus the replayed pending inputs; it
    /// excludes the visual correction.
    pub fn predicted_center_mm(&self) -> Option<[i64; 3]> {
        self.predicted_center_mm
    }

    /// Local-player centre of the most recently reconciled authoritative
    /// snapshot, or `None` before the first snapshot.
    pub fn authoritative_center_mm(&self) -> Option<[i64; 3]> {
        self.authoritative_center_mm
    }

    /// Authority tick of the most recently reconciled snapshot, or `None`
    /// before the first snapshot.
    pub fn last_authoritative_tick(&self) -> Option<u64> {
        self.last_authoritative_tick
    }

    /// Highest acknowledged input sequence seen in a reconciled snapshot (`0`
    /// means the server has applied no input), or `None` before the first
    /// snapshot.
    pub fn acked_seq(&self) -> Option<u64> {
        self.last_acked_seq
    }

    /// Current visual offset added to the predicted centre.
    pub fn correction_mm(&self) -> [i64; 3] {
        self.correction_mm
    }

    /// Visual centre: predicted centre plus the current correction.
    ///
    /// `None` before the first snapshot. Successful [`Predictor::predict`] and
    /// [`Predictor::on_snapshot`] calls keep the sum representable in `i64`, so
    /// `None` after the first snapshot cannot occur in normal operation; use
    /// [`Predictor::try_visual_center_mm`] for an explicit error instead of an
    /// option.
    pub fn visual_center_mm(&self) -> Option<[i64; 3]> {
        self.try_visual_center_mm().ok()
    }

    /// Fallible form of [`Predictor::visual_center_mm`].
    ///
    /// Returns [`PredictionError::NoAuthoritativeState`] before the first
    /// snapshot and [`PredictionError::CoordinateOverflow`] if the sum of
    /// predicted centre and correction does not fit in `i64` (prevented by the
    /// state-update checks, so this is purely defensive).
    pub fn try_visual_center_mm(&self) -> Result<[i64; 3], PredictionError> {
        let predicted = self
            .predicted_center_mm
            .ok_or(PredictionError::NoAuthoritativeState)?;
        center_from_i128(add_center(predicted, self.correction_mm))
    }

    /// Predict one local tick and return the `Input` to send.
    ///
    /// In order, the call:
    ///
    /// 1. Refuses with [`PredictionError::NoAuthoritativeState`] if no snapshot
    ///    has been reconciled yet.
    /// 2. Refuses with [`PredictionError::PendingFull`] if `pending.len() >=
    ///    max_pending`.
    /// 3. Refuses with [`PredictionError::SeqExhausted`] if the sequence
    ///    counter cannot be incremented after this input (`next_seq` is
    ///    `u64::MAX`; that value is never issued).
    /// 4. Clamps each velocity axis to `[-max_speed_mm_s, max_speed_mm_s]` with
    ///    `i64::clamp`, exactly like the authority's command clamp (so
    ///    `i64::MIN` clamps safely to `-max_speed_mm_s` without negation).
    /// 5. Advances the predicted centre by one free-body tick of the clamped
    ///    velocity using the authority's integer formula, and checks that both
    ///    the new predicted centre and `new predicted + current correction`
    ///    fit in `i64` ([`PredictionError::CoordinateOverflow`] otherwise).
    /// 6. Commits the new centre, pushes the input onto the pending queue,
    ///    advances `next_seq`, and returns
    ///    `Input { client, session, seq, velocity_mm_s: clamped, action:
    ///    Action::None }`.
    ///
    /// Every error is atomic: no sequence is consumed, no pending input is
    /// added, the centre and correction are untouched. The predictor performs
    /// no I/O and does not send anything; the caller owns transport, including
    /// resending the same `Input` (same `seq`, without calling `predict` again)
    /// after a drop or a rejection, and dropping it when superseded. One
    /// successful call is exactly one locally simulated tick.
    pub fn predict(&mut self, velocity_mm_s: [i64; 3]) -> Result<Input, PredictionError> {
        let predicted = self
            .predicted_center_mm
            .ok_or(PredictionError::NoAuthoritativeState)?;
        if self.pending.len() >= self.config.max_pending {
            return Err(PredictionError::PendingFull {
                limit: self.config.max_pending,
            });
        }
        let following_seq = self
            .next_seq
            .checked_add(1)
            .ok_or(PredictionError::SeqExhausted)?;

        let clamped = self.config.clamp_velocity(velocity_mm_s);
        let dt_ns = self.config.dt_ns;

        let next_predicted = [
            i128::from(predicted[0]) + step_mm(clamped[0], dt_ns),
            i128::from(predicted[1]) + step_mm(clamped[1], dt_ns),
            i128::from(predicted[2]) + step_mm(clamped[2], dt_ns),
        ];
        let next_predicted_i64 = center_from_i128(next_predicted)?;
        // Keep `predicted + correction` representable at all times so the
        // visual getters can never overflow.
        let next_visual = [
            next_predicted[0] + i128::from(self.correction_mm[0]),
            next_predicted[1] + i128::from(self.correction_mm[1]),
            next_predicted[2] + i128::from(self.correction_mm[2]),
        ];
        center_from_i128(next_visual)?;

        let input = Input {
            client: self.welcome.client,
            session: self.welcome.session,
            seq: self.next_seq,
            velocity_mm_s: clamped,
            action: Action::None,
        };

        self.next_seq = following_seq;
        self.predicted_center_mm = Some(next_predicted_i64);
        self.pending.push_back(PendingInput {
            seq: input.seq,
            velocity_mm_s: clamped,
        });
        Ok(input)
    }

    /// Validate an authoritative snapshot, reconcile the prediction and update
    /// the visual correction.
    ///
    /// # Validation
    ///
    /// In order, the snapshot is refused without changing any state when:
    ///
    /// * `snapshot.client` differs from the welcome client
    ///   ([`PredictionError::WrongClient`]);
    /// * `snapshot.session` differs from the welcome session
    ///   ([`PredictionError::WrongSession`]);
    /// * `snapshot.tick` is lower than the last reconciled tick, or lower than
    ///   the welcome tick before any snapshot was reconciled
    ///   ([`PredictionError::SnapshotRegressed`] with `previous` set to that
    ///   lower bound);
    /// * the player list has no entry for the bound client
    ///   ([`PredictionError::MissingPlayer`]);
    /// * that entry's `body` differs from the welcome body
    ///   ([`PredictionError::BodyMismatch`]);
    /// * that entry has `connected == false` ([`PredictionError::Disconnected`]).
    ///
    /// A snapshot with the same tick as the last reconciled one is accepted:
    /// reconciliation is computed from the snapshot's authoritative centre and
    /// the current pending queue, so replaying an unchanged snapshot leaves the
    /// state unchanged. `snapshot_seq` is reported but not tracked or
    /// validated. Other players in the snapshot are ignored, and the snapshot's
    /// `velocity_mm_s` is not used: the authoritative centre already includes
    /// the tick the server just ran, and each pending input supplies its own
    /// velocity for its future tick.
    ///
    /// # Reconciliation
    ///
    /// 1. `acked_seq = own.last_seq`.
    /// 2. Pending inputs with `seq <= acked_seq` are pruned (counted in
    ///    [`ReconcileReport::pruned`]) and never replayed; those with
    ///    `seq > acked_seq` are kept and replayed in order.
    /// 3. Starting from `own.center_mm`, each kept pending input advances the
    ///    centre by one free-body tick of its clamped velocity, producing
    ///    `new_predicted`.
    /// 4. `old_visual` is the previous predicted centre plus the previous
    ///    correction, or `new_predicted` on the first snapshot.
    /// 5. `new_correction = old_visual - new_predicted`, so
    ///    `new_predicted + new_correction == old_visual`: the visual centre is
    ///    preserved across reconciliation and then decays towards the prediction
    ///    through [`Predictor::decay_correction`].
    /// 6. `divergence = new_predicted - previous_predicted` (`[0, 0, 0]` on the
    ///    first snapshot).
    ///
    /// All arithmetic runs in `i128` first; if any predicted centre, correction,
    /// divergence or visual sum does not fit in `i64` the call returns
    /// [`PredictionError::CoordinateOverflow`] and changes nothing (tick,
    /// pending queue, centre, correction and `acked_seq` all stay as they
    /// were).
    ///
    /// On success the snapshot becomes the authoritative base until the next
    /// snapshot. With no pending inputs left, `predicted_center_mm` equals
    /// `authoritative_center_mm`.
    pub fn on_snapshot(&mut self, snapshot: &Snapshot) -> Result<ReconcileReport, PredictionError> {
        let client = self.welcome.client;
        let session = self.welcome.session;
        let body = self.welcome.body;

        if snapshot.client != client {
            return Err(PredictionError::WrongClient {
                expected: client,
                got: snapshot.client,
            });
        }
        if snapshot.session != session {
            return Err(PredictionError::WrongSession {
                expected: session,
                got: snapshot.session,
            });
        }
        let lowest_tick = self.last_authoritative_tick.unwrap_or(self.welcome.tick);
        if snapshot.tick < lowest_tick {
            return Err(PredictionError::SnapshotRegressed {
                previous: lowest_tick,
                got: snapshot.tick,
            });
        }
        let Some(own) = snapshot
            .players
            .iter()
            .find(|player| player.client == client)
        else {
            return Err(PredictionError::MissingPlayer { client });
        };
        if own.body != body {
            return Err(PredictionError::BodyMismatch {
                expected: body,
                got: own.body,
            });
        }
        if !own.connected {
            return Err(PredictionError::Disconnected { client });
        }

        let acked_seq = own.last_seq;
        let mut kept = VecDeque::with_capacity(self.pending.len());
        let mut pruned = 0usize;
        for pending in &self.pending {
            if pending.seq <= acked_seq {
                pruned += 1;
            } else {
                kept.push_back(*pending);
            }
        }

        // Replay the still-unacknowledged inputs from the authoritative base,
        // one free-body tick each, entirely in i128 before any state change.
        let dt_ns = self.config.dt_ns;
        let mut replayed_center = [
            i128::from(own.center_mm[0]),
            i128::from(own.center_mm[1]),
            i128::from(own.center_mm[2]),
        ];
        for pending in &kept {
            for axis in 0..3 {
                replayed_center[axis] += step_mm(pending.velocity_mm_s[axis], dt_ns);
            }
        }
        let predicted = center_from_i128(replayed_center)?;

        let previous_predicted = self.predicted_center_mm;
        let old_visual = match previous_predicted {
            Some(previous) => center_from_i128(add_center(previous, self.correction_mm))?,
            None => predicted,
        };
        let correction = center_from_i128([
            i128::from(old_visual[0]) - i128::from(predicted[0]),
            i128::from(old_visual[1]) - i128::from(predicted[1]),
            i128::from(old_visual[2]) - i128::from(predicted[2]),
        ])?;
        let visual = center_from_i128(add_center(predicted, correction))?;
        let divergence = match previous_predicted {
            Some(previous) => center_from_i128([
                i128::from(predicted[0]) - i128::from(previous[0]),
                i128::from(predicted[1]) - i128::from(previous[1]),
                i128::from(predicted[2]) - i128::from(previous[2]),
            ])?,
            None => [0; 3],
        };

        let report = ReconcileReport {
            tick: snapshot.tick,
            snapshot_seq: snapshot.snapshot_seq,
            acked_seq,
            pruned,
            replayed: kept.len(),
            authoritative_center_mm: own.center_mm,
            predicted_center_mm: predicted,
            previous_predicted_center_mm: previous_predicted,
            divergence_mm: divergence,
            correction_mm: correction,
            visual_center_mm: visual,
        };

        self.pending = kept;
        self.predicted_center_mm = Some(predicted);
        self.correction_mm = correction;
        self.authoritative_center_mm = Some(own.center_mm);
        self.last_authoritative_tick = Some(snapshot.tick);
        self.last_acked_seq = Some(match self.last_acked_seq {
            Some(previous) => previous.max(acked_seq),
            None => acked_seq,
        });
        Ok(report)
    }

    /// Halve every correction component toward zero once and return the
    /// remaining correction.
    ///
    /// Integer division truncates toward zero, so `1` and `-1` become `0`,
    /// `-3` becomes `-1`, and the correction reaches zero in finitely many
    /// calls. The predicted centre is untouched, so the visual centre moves
    /// toward it. The caller chooses the cadence (once per render frame or per
    /// fixed step); no wall clock is read. Calling it before the first snapshot
    /// is a no-op that returns `[0, 0, 0]`.
    pub fn decay_correction(&mut self) -> [i64; 3] {
        for component in &mut self.correction_mm {
            *component /= 2;
        }
        self.correction_mm
    }

    /// Drop the visual correction immediately, snapping the visual centre onto
    /// the predicted centre.
    pub fn clear_correction(&mut self) {
        self.correction_mm = [0; 3];
    }
}

/// One free-body tick: `velocity_mm_s * dt_ns / 1_000_000_000` rounded to the
/// nearest millimetre, exact halves away from zero, matching the authority's
/// integer integration. Computed in `i128`; the result is in `i128` so the
/// caller decides how overflow is reported.
fn step_mm(velocity_mm_s: i64, dt_ns: u64) -> i128 {
    let numerator = i128::from(velocity_mm_s) * i128::from(dt_ns);
    let half = 500_000_000i128;
    if numerator >= 0 {
        (numerator + half) / 1_000_000_000
    } else {
        (numerator - half) / 1_000_000_000
    }
}

/// Componentwise `a + b` in `i128`, so the addition cannot overflow.
fn add_center(a: [i64; 3], b: [i64; 3]) -> [i128; 3] {
    [
        i128::from(a[0]) + i128::from(b[0]),
        i128::from(a[1]) + i128::from(b[1]),
        i128::from(a[2]) + i128::from(b[2]),
    ]
}

/// Convert a centre from `i128` to `i64`, reporting
/// [`PredictionError::CoordinateOverflow`] instead of wrapping or saturating.
fn center_from_i128(center: [i128; 3]) -> Result<[i64; 3], PredictionError> {
    Ok([
        i64::try_from(center[0]).map_err(|_| PredictionError::CoordinateOverflow)?,
        i64::try_from(center[1]).map_err(|_| PredictionError::CoordinateOverflow)?,
        i64::try_from(center[2]).map_err(|_| PredictionError::CoordinateOverflow)?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_link::PlayerSnapshot;

    fn welcome() -> Welcome {
        Welcome {
            client: ClientId::new(1),
            body: 7,
            session: SessionToken::new(1),
            tick: 0,
        }
    }

    fn snapshot_at(welcome: &Welcome, tick: u64, center_mm: [i64; 3]) -> Snapshot {
        Snapshot {
            client: welcome.client,
            session: welcome.session,
            tick,
            snapshot_seq: tick + 1,
            players: vec![PlayerSnapshot {
                client: welcome.client,
                body: welcome.body,
                center_mm,
                velocity_mm_s: [0; 3],
                last_seq: 0,
                connected: true,
            }],
        }
    }

    #[test]
    fn step_rounding_matches_the_authority_formula() {
        let dt_60hz = DEFAULT_DT_NS;
        // 60 Hz step = 16_666_666 ns: 10 000 mm/s -> 166.66666 -> 167.
        assert_eq!(step_mm(10_000, dt_60hz), 167);
        assert_eq!(step_mm(-10_000, dt_60hz), -167);
        // 30 mm/s -> 0.49999998 -> 0; 31 mm/s -> 0.516666646 -> 1.
        assert_eq!(step_mm(30, dt_60hz), 0);
        assert_eq!(step_mm(31, dt_60hz), 1);
        assert_eq!(step_mm(-30, dt_60hz), 0);
        assert_eq!(step_mm(-31, dt_60hz), -1);
        // Exact halves round away from zero.
        assert_eq!(step_mm(1, 500_000_000), 1);
        assert_eq!(step_mm(-1, 500_000_000), -1);
        assert_eq!(step_mm(3, 500_000_000), 2);
        assert_eq!(step_mm(-3, 500_000_000), -2);
        // Whole-second steps are exact.
        assert_eq!(step_mm(1_234, 1_000_000_000), 1_234);
        assert_eq!(step_mm(-1_234, 1_000_000_000), -1_234);
        assert_eq!(step_mm(0, dt_60hz), 0);
    }

    #[test]
    fn decay_truncates_toward_zero() {
        let config = PredictionConfig::default();
        let welcome = welcome();
        let mut predictor = Predictor::new(&welcome, config).unwrap();
        // Before any snapshot the correction is zero and decaying is a no-op.
        assert_eq!(predictor.decay_correction(), [0, 0, 0]);

        predictor
            .on_snapshot(&snapshot_at(&welcome, 0, [0, 0, 0]))
            .unwrap();
        predictor.correction_mm = [5, -5, -1];
        assert_eq!(predictor.decay_correction(), [2, -2, 0]);
        predictor.correction_mm = [1, -3, i64::MIN];
        assert_eq!(
            predictor.decay_correction(),
            [0, -1, i64::MIN / 2],
            "halving never overflows, even at i64::MIN"
        );
        predictor.correction_mm = [7, -7, 0];
        predictor.clear_correction();
        assert_eq!(predictor.correction_mm, [0, 0, 0]);
    }

    #[test]
    fn sequence_exhaustion_is_atomic() {
        let config = PredictionConfig::default();
        let welcome = welcome();
        let mut predictor = Predictor::new(&welcome, config).unwrap();
        predictor
            .on_snapshot(&snapshot_at(&welcome, 0, [0, 0, 0]))
            .unwrap();

        // `u64::MAX` is never issued because the counter could not advance.
        predictor.next_seq = u64::MAX;
        let before = (
            predictor.predicted_center_mm,
            predictor.correction_mm,
            predictor.pending.clone(),
            predictor.next_seq,
        );
        let error = predictor.predict([100, 0, 0]).unwrap_err();
        assert_eq!(error, PredictionError::SeqExhausted);
        assert_eq!(
            (
                predictor.predicted_center_mm,
                predictor.correction_mm,
                predictor.pending.clone(),
                predictor.next_seq,
            ),
            before
        );

        // `u64::MAX - 1` can still be issued once; the following call fails.
        predictor.next_seq = u64::MAX - 1;
        let input = predictor.predict([100, 0, 0]).unwrap();
        assert_eq!(input.seq, u64::MAX - 1);
        assert_eq!(predictor.next_seq, u64::MAX);
        let error = predictor.predict([100, 0, 0]).unwrap_err();
        assert_eq!(error, PredictionError::SeqExhausted);
        assert_eq!(predictor.next_seq, u64::MAX);
        assert_eq!(predictor.pending.len(), 1);
    }
}
