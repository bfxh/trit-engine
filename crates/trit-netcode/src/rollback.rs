//! Generic entity prediction and rollback.
//!
//! [`RollbackPredictor`] owns one piece of client-predicted state `S` that
//! implements [`Predictable`]. Each local tick, [`RollbackPredictor::predict`]
//! clones the state, advances the clone by one fixed step with the player's
//! input and only commits when the step succeeds, so a failing simulation
//! never leaves partial updates behind. Inputs stay in a bounded pending queue
//! tagged with sequence numbers starting at `1`.
//!
//! When the authority sends an authoritative snapshot, the client calls
//! [`RollbackPredictor::on_authoritative`] with the highest input sequence the
//! authority has applied, the authoritative tick and the authoritative state
//! for this tick. Pending inputs with `seq <= acked_seq` are dropped; the
//! remaining pending inputs are replayed in order from the authoritative state
//! with the same fixed step. The result becomes the new predicted state, so
//! prediction continues seamlessly from the corrected tick
//! (`authoritative_tick + replayed_inputs`). Replay runs on a local copy, so
//! any failure leaves the predictor exactly as it was.
//!
//! [`EntityKinematicState`] is a ready-made [`Predictable`] entity: a position
//! and velocity in integer millimetres that integrates one fixed step per
//! input using `i128` checked arithmetic and exact half-away-from-zero
//! rounding. [`EntityKinematicPredictor`] is the matching type alias.

use std::collections::VecDeque;
use std::fmt;

/// Largest accepted fixed simulation step: one second in nanoseconds.
pub const MAX_FIXED_DT_NS: u64 = 1_000_000_000;
/// Largest accepted pending-input capacity.
pub const MAX_PENDING_INPUTS: usize = 4096;
/// Default fixed step: a 60 Hz tick in nanoseconds (`1_000_000_000 / 60`).
pub const DEFAULT_FIXED_DT_NS: u64 = 1_000_000_000 / 60;
/// Default pending-input capacity.
pub const DEFAULT_MAX_PENDING: usize = 256;

/// Why prediction, rollback or configuration validation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RollbackError {
    /// The fixed step was zero or exceeded [`MAX_FIXED_DT_NS`].
    InvalidFixedStep(u64),
    /// The pending capacity was zero or exceeded [`MAX_PENDING_INPUTS`].
    InvalidMaxPending(usize),
    /// The pending queue already holds the configured maximum number of inputs.
    PendingOverflow {
        /// Configured `max_pending` limit.
        limit: usize,
    },
    /// The input sequence counter cannot be advanced without overflowing `u64`.
    SeqExhausted,
    /// The predicted tick cannot be advanced without overflowing `u64`.
    TickOverflow(u64),
    /// The acknowledged sequence was never issued by this predictor.
    AckBeyondSent {
        /// Acknowledged input sequence.
        acked: u64,
        /// Highest sequence issued so far.
        sent: u64,
    },
    /// A [`Predictable::advance`] step failed.
    Simulate(String),
}

impl fmt::Display for RollbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFixedStep(dt_ns) => {
                write!(
                    f,
                    "invalid fixed step {dt_ns} ns (must be 1..={MAX_FIXED_DT_NS})"
                )
            }
            Self::InvalidMaxPending(limit) => {
                write!(
                    f,
                    "invalid max_pending {limit} (must be 1..={MAX_PENDING_INPUTS})"
                )
            }
            Self::PendingOverflow { limit } => {
                write!(f, "pending input queue is full (limit {limit})")
            }
            Self::SeqExhausted => f.write_str("input sequence space exhausted"),
            Self::TickOverflow(tick) => write!(f, "predicted tick {tick} cannot advance"),
            Self::AckBeyondSent { acked, sent } => {
                write!(
                    f,
                    "acknowledged seq {acked} exceeds highest sent seq {sent}"
                )
            }
            Self::Simulate(message) => write!(f, "simulation step failed: {message}"),
        }
    }
}

impl std::error::Error for RollbackError {}

/// Fixed-step configuration of a [`RollbackPredictor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RollbackConfig {
    /// Fixed simulation step in nanoseconds; `1..=MAX_FIXED_DT_NS`.
    pub fixed_dt_ns: u64,
    /// Maximum number of unacknowledged inputs kept for replay;
    /// `1..=MAX_PENDING_INPUTS`.
    pub max_pending: usize,
}

impl Default for RollbackConfig {
    /// 60 Hz fixed step (`16_666_666` ns) and [`DEFAULT_MAX_PENDING`] pending
    /// inputs.
    fn default() -> Self {
        Self {
            fixed_dt_ns: DEFAULT_FIXED_DT_NS,
            max_pending: DEFAULT_MAX_PENDING,
        }
    }
}

impl RollbackConfig {
    /// Builds and validates a configuration.
    ///
    /// Returns [`RollbackError::InvalidFixedStep`] unless `fixed_dt_ns` is in
    /// `1..=MAX_FIXED_DT_NS` and [`RollbackError::InvalidMaxPending`] unless
    /// `max_pending` is in `1..=MAX_PENDING_INPUTS`.
    pub fn new(fixed_dt_ns: u64, max_pending: usize) -> Result<Self, RollbackError> {
        let config = Self {
            fixed_dt_ns,
            max_pending,
        };
        config.validate()?;
        Ok(config)
    }

    /// Checks both fields against their accepted ranges.
    pub fn validate(&self) -> Result<(), RollbackError> {
        if self.fixed_dt_ns == 0 || self.fixed_dt_ns > MAX_FIXED_DT_NS {
            return Err(RollbackError::InvalidFixedStep(self.fixed_dt_ns));
        }
        if self.max_pending == 0 || self.max_pending > MAX_PENDING_INPUTS {
            return Err(RollbackError::InvalidMaxPending(self.max_pending));
        }
        Ok(())
    }
}

/// A deterministic, cloneable state that can be advanced by one input.
///
/// Implementations must leave `self` unchanged when [`Predictable::advance`]
/// returns an error; [`RollbackPredictor`] additionally runs every step on a
/// clone, so both `predict` and rollback replay are atomic even if an
/// implementation mutates before failing.
pub trait Predictable: Clone + PartialEq {
    /// One player input for this state.
    type Input: Clone;

    /// Advances the state by one fixed step of `dt_ns` nanoseconds under
    /// `input`.
    ///
    /// Returns [`RollbackError::Simulate`] when the step cannot be simulated
    /// (for example arithmetic overflow).
    fn advance(&mut self, input: &Self::Input, dt_ns: u64) -> Result<(), RollbackError>;
}

/// What one successful [`RollbackPredictor::on_authoritative`] call did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RollbackReport {
    /// Highest input sequence acknowledged by the authoritative state.
    pub acked_seq: u64,
    /// Number of still-pending inputs replayed from the authoritative state.
    pub replayed_inputs: usize,
    /// Whether the resimulated state differs from the previously predicted
    /// state (`resimulated != old_state`).
    pub mispredicted: bool,
    /// Predicted tick before this reconciliation.
    pub previous_tick: u64,
    /// Predicted tick after reconciliation:
    /// `authoritative_tick + replayed_inputs`.
    pub corrected_tick: u64,
}

#[derive(Clone, Debug)]
struct PendingInput<I> {
    seq: u64,
    input: I,
}

/// Client-side predictor with an input history and authoritative rollback for
/// one [`Predictable`] entity state.
#[derive(Clone)]
pub struct RollbackPredictor<S: Predictable> {
    config: RollbackConfig,
    state: S,
    predicted_tick: u64,
    next_seq: u64,
    last_acked_seq: u64,
    pending: VecDeque<PendingInput<S::Input>>,
}

impl<S: Predictable + fmt::Debug> fmt::Debug for RollbackPredictor<S>
where
    S::Input: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RollbackPredictor")
            .field("config", &self.config)
            .field("state", &self.state)
            .field("predicted_tick", &self.predicted_tick)
            .field("next_seq", &self.next_seq)
            .field("last_acked_seq", &self.last_acked_seq)
            .field("pending_len", &self.pending.len())
            .finish()
    }
}

impl<S: Predictable> RollbackPredictor<S> {
    /// Creates a predictor starting from `initial` at `initial_tick`.
    ///
    /// The configuration is validated first, so a manually constructed
    /// [`RollbackConfig`] with out-of-range fields is refused here too.
    pub fn new(
        initial: S,
        initial_tick: u64,
        config: RollbackConfig,
    ) -> Result<Self, RollbackError> {
        config.validate()?;
        Ok(Self {
            config,
            state: initial,
            predicted_tick: initial_tick,
            next_seq: 1,
            last_acked_seq: 0,
            pending: VecDeque::new(),
        })
    }

    /// The configuration in force.
    #[must_use]
    pub fn config(&self) -> RollbackConfig {
        self.config
    }

    /// The current predicted state.
    #[must_use]
    pub fn state(&self) -> &S {
        &self.state
    }

    /// Tick of the current predicted state.
    #[must_use]
    pub fn predicted_tick(&self) -> u64 {
        self.predicted_tick
    }

    /// Highest acknowledged input sequence (`0` when none has been
    /// acknowledged yet).
    #[must_use]
    pub fn last_acked_seq(&self) -> u64 {
        self.last_acked_seq
    }

    /// Number of unacknowledged inputs held for replay.
    #[must_use]
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Sequences of the pending inputs, oldest first.
    #[must_use]
    pub fn pending_seqs(&self) -> Vec<u64> {
        self.pending.iter().map(|pending| pending.seq).collect()
    }

    /// Highest input sequence issued so far (`0` before the first prediction).
    fn sent_seq(&self) -> u64 {
        self.next_seq - 1
    }

    /// Predicts one fixed tick with `input` and returns the input's sequence.
    ///
    /// Sequence numbers start at `1` and increase by one per successful call.
    /// The call refuses with [`RollbackError::PendingOverflow`] when the
    /// pending queue is full, [`RollbackError::SeqExhausted`] or
    /// [`RollbackError::TickOverflow`] when a counter would overflow, and
    /// propagates any [`Predictable::advance`] error. On any error nothing
    /// changes: no sequence is consumed, no pending input is added and the
    /// state and tick stay as they were. On success the state is advanced by
    /// one step of `config.fixed_dt_ns`, the predicted tick increases by one
    /// and the input is appended to the pending queue.
    pub fn predict(&mut self, input: S::Input) -> Result<u64, RollbackError> {
        if self.pending.len() >= self.config.max_pending {
            return Err(RollbackError::PendingOverflow {
                limit: self.config.max_pending,
            });
        }
        let following_seq = self
            .next_seq
            .checked_add(1)
            .ok_or(RollbackError::SeqExhausted)?;
        let next_tick = self
            .predicted_tick
            .checked_add(1)
            .ok_or(RollbackError::TickOverflow(self.predicted_tick))?;

        let mut next_state = self.state.clone();
        next_state.advance(&input, self.config.fixed_dt_ns)?;

        let seq = self.next_seq;
        self.state = next_state;
        self.predicted_tick = next_tick;
        self.next_seq = following_seq;
        self.pending.push_back(PendingInput { seq, input });
        Ok(seq)
    }

    /// Reconciles the prediction with an authoritative state.
    ///
    /// `acked_seq` is the highest input sequence the authority has applied;
    /// it must not exceed the highest sequence this predictor has issued,
    /// otherwise [`RollbackError::AckBeyondSent`] is returned and nothing
    /// changes. Pending inputs with `seq <= acked_seq` are dropped; the
    /// remaining inputs are replayed in sequence order from `baseline`, each
    /// with one step of `config.fixed_dt_ns`. `authoritative_tick` is the tick
    /// `baseline` corresponds to.
    ///
    /// If any replay step fails, the original state, predicted tick, pending
    /// queue and acknowledged sequence are left unchanged and the error is
    /// returned. On success:
    ///
    /// * the state becomes the replayed state;
    /// * `predicted_tick` becomes `authoritative_tick + replayed_inputs`;
    /// * `last_acked_seq` becomes `max(last_acked_seq, acked_seq)`;
    /// * `mispredicted` in the report is `replayed_state != old_state`.
    pub fn on_authoritative(
        &mut self,
        acked_seq: u64,
        authoritative_tick: u64,
        baseline: S,
    ) -> Result<RollbackReport, RollbackError> {
        let sent = self.sent_seq();
        if acked_seq > sent {
            return Err(RollbackError::AckBeyondSent {
                acked: acked_seq,
                sent,
            });
        }

        let mut kept = VecDeque::with_capacity(self.pending.len());
        for pending in &self.pending {
            if pending.seq > acked_seq {
                kept.push_back(pending.clone());
            }
        }

        // Replay on a local copy so a failing step leaves `self` untouched.
        let mut replayed_state = baseline;
        let mut replayed = 0usize;
        for pending in &kept {
            replayed_state.advance(&pending.input, self.config.fixed_dt_ns)?;
            replayed += 1;
        }
        let replayed_ticks = replayed as u64;
        let corrected_tick = authoritative_tick
            .checked_add(replayed_ticks)
            .ok_or(RollbackError::TickOverflow(authoritative_tick))?;

        let mispredicted = replayed_state != self.state;
        let previous_tick = self.predicted_tick;

        self.state = replayed_state;
        self.predicted_tick = corrected_tick;
        self.pending = kept;
        self.last_acked_seq = self.last_acked_seq.max(acked_seq);

        Ok(RollbackReport {
            acked_seq,
            replayed_inputs: replayed,
            mispredicted,
            previous_tick,
            corrected_tick,
        })
    }

    /// Drops pending inputs with `seq <= acked_seq` without touching the
    /// predicted state or tick, and records the acknowledgement.
    ///
    /// Returns how many inputs were dropped. Fails with
    /// [`RollbackError::AckBeyondSent`] (changing nothing) when `acked_seq`
    /// exceeds the highest issued sequence.
    pub fn discard_acknowledged(&mut self, acked_seq: u64) -> Result<usize, RollbackError> {
        let sent = self.sent_seq();
        if acked_seq > sent {
            return Err(RollbackError::AckBeyondSent {
                acked: acked_seq,
                sent,
            });
        }
        let before = self.pending.len();
        self.pending.retain(|pending| pending.seq > acked_seq);
        self.last_acked_seq = self.last_acked_seq.max(acked_seq);
        Ok(before - self.pending.len())
    }

    /// Replaces the predicted state and starts a fresh input timeline.
    ///
    /// Sets the state to `state` and the predicted tick to `tick`, clears the
    /// pending queue and the acknowledged sequence, and restarts input
    /// sequences at `1`.
    pub fn reset(&mut self, state: S, tick: u64) {
        self.state = state;
        self.predicted_tick = tick;
        self.next_seq = 1;
        self.last_acked_seq = 0;
        self.pending.clear();
    }
}

/// Position and velocity of one kinematic entity in integer millimetres.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntityKinematicState {
    /// Position in millimetres.
    pub position_mm: [i64; 3],
    /// Velocity in millimetres per second.
    pub velocity_mm_s: [i64; 3],
}

impl EntityKinematicState {
    /// Builds a state from a position and velocity.
    #[must_use]
    pub fn new(position_mm: [i64; 3], velocity_mm_s: [i64; 3]) -> Self {
        Self {
            position_mm,
            velocity_mm_s,
        }
    }
}

/// One movement input for [`EntityKinematicState`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntityMoveInput {
    /// Requested velocity in millimetres per second, applied for one fixed
    /// step.
    pub velocity_mm_s: [i64; 3],
}

impl EntityMoveInput {
    /// Builds an input with the given per-axis velocity.
    #[must_use]
    pub fn new(velocity_mm_s: [i64; 3]) -> Self {
        Self { velocity_mm_s }
    }
}

/// One axis of `velocity_mm_s * dt_ns / 1_000_000_000` rounded to the nearest
/// millimetre with exact halves away from zero, computed in checked `i128`.
fn kinematic_step_mm(velocity_mm_s: i64, dt_ns: u64) -> Result<i128, RollbackError> {
    const HALF_NS: i128 = 500_000_000;
    const NS_PER_SECOND: i128 = 1_000_000_000;
    let numerator = i128::from(velocity_mm_s)
        .checked_mul(i128::from(dt_ns))
        .ok_or_else(|| RollbackError::Simulate("velocity * dt overflows i128".to_owned()))?;
    let rounded = if numerator >= 0 {
        numerator
            .checked_add(HALF_NS)
            .ok_or_else(|| RollbackError::Simulate("rounding overflows i128".to_owned()))?
    } else {
        numerator
            .checked_sub(HALF_NS)
            .ok_or_else(|| RollbackError::Simulate("rounding overflows i128".to_owned()))?
    };
    Ok(rounded / NS_PER_SECOND)
}

/// Integrates one axis: `position + step`, rejecting `i64` overflow.
fn integrate_axis(position_mm: i64, velocity_mm_s: i64, dt_ns: u64) -> Result<i64, RollbackError> {
    let step = kinematic_step_mm(velocity_mm_s, dt_ns)?;
    let position = i128::from(position_mm)
        .checked_add(step)
        .ok_or_else(|| RollbackError::Simulate("position integration overflows i128".to_owned()))?;
    i64::try_from(position)
        .map_err(|_| RollbackError::Simulate("position overflows i64".to_owned()))
}

impl Predictable for EntityKinematicState {
    type Input = EntityMoveInput;

    /// Sets the velocity to `input.velocity_mm_s` and advances the position on
    /// every axis by `round_half_away(velocity * dt_ns / 1_000_000_000)`.
    ///
    /// All new positions are computed before any field is written, so an
    /// overflow returns [`RollbackError::Simulate`] and leaves the state
    /// unchanged.
    fn advance(&mut self, input: &Self::Input, dt_ns: u64) -> Result<(), RollbackError> {
        let next_position = [
            integrate_axis(self.position_mm[0], input.velocity_mm_s[0], dt_ns)?,
            integrate_axis(self.position_mm[1], input.velocity_mm_s[1], dt_ns)?,
            integrate_axis(self.position_mm[2], input.velocity_mm_s[2], dt_ns)?,
        ];
        self.position_mm = next_position;
        self.velocity_mm_s = input.velocity_mm_s;
        Ok(())
    }
}

/// Predictor specialised to [`EntityKinematicState`] and [`EntityMoveInput`].
pub type EntityKinematicPredictor = RollbackPredictor<EntityKinematicState>;

#[cfg(test)]
mod tests;
