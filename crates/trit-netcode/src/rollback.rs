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
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Counter {
        value: i64,
        steps: u64,
    }

    #[derive(Clone, Copy, Debug)]
    struct AddInput {
        delta: i64,
    }

    impl Predictable for Counter {
        type Input = AddInput;

        fn advance(&mut self, input: &Self::Input, dt_ns: u64) -> Result<(), RollbackError> {
            if dt_ns == 0 {
                return Err(RollbackError::Simulate("zero dt".to_owned()));
            }
            self.value = self
                .value
                .checked_add(input.delta)
                .ok_or_else(|| RollbackError::Simulate("counter overflow".to_owned()))?;
            self.steps += 1;
            Ok(())
        }
    }

    fn state(position: [i64; 3], velocity: [i64; 3]) -> EntityKinematicState {
        EntityKinematicState::new(position, velocity)
    }

    fn move_input(velocity: [i64; 3]) -> EntityMoveInput {
        EntityMoveInput::new(velocity)
    }

    #[test]
    fn config_validation_and_defaults() {
        let default = RollbackConfig::default();
        assert_eq!(default.fixed_dt_ns, DEFAULT_FIXED_DT_NS);
        assert_eq!(default.fixed_dt_ns, 16_666_666);
        assert_eq!(default.max_pending, DEFAULT_MAX_PENDING);
        assert_eq!(default.max_pending, 256);
        default.validate().unwrap();

        assert_eq!(
            RollbackConfig::new(1, 1),
            Ok(RollbackConfig {
                fixed_dt_ns: 1,
                max_pending: 1,
            })
        );
        assert!(RollbackConfig::new(MAX_FIXED_DT_NS, MAX_PENDING_INPUTS).is_ok());
        assert_eq!(
            RollbackConfig::new(0, 1),
            Err(RollbackError::InvalidFixedStep(0))
        );
        assert_eq!(
            RollbackConfig::new(MAX_FIXED_DT_NS + 1, 1),
            Err(RollbackError::InvalidFixedStep(MAX_FIXED_DT_NS + 1))
        );
        assert_eq!(
            RollbackConfig::new(1, 0),
            Err(RollbackError::InvalidMaxPending(0))
        );
        assert_eq!(
            RollbackConfig::new(1, MAX_PENDING_INPUTS + 1),
            Err(RollbackError::InvalidMaxPending(MAX_PENDING_INPUTS + 1))
        );

        // `new` on the predictor validates a manually built configuration too.
        let invalid = RollbackConfig {
            fixed_dt_ns: 0,
            max_pending: 4,
        };
        let error =
            RollbackPredictor::new(EntityKinematicState::default(), 0, invalid).unwrap_err();
        assert_eq!(error, RollbackError::InvalidFixedStep(0));
        let invalid = RollbackConfig {
            fixed_dt_ns: 1,
            max_pending: 0,
        };
        let error =
            RollbackPredictor::new(EntityKinematicState::default(), 0, invalid).unwrap_err();
        assert_eq!(error, RollbackError::InvalidMaxPending(0));

        // Errors are displayable and implement `std::error::Error`.
        let error: Box<dyn std::error::Error> =
            Box::new(RollbackError::PendingOverflow { limit: 2 });
        assert!(error.to_string().contains("pending"));
        assert!(!RollbackError::Simulate("boom".to_owned())
            .to_string()
            .is_empty());
        assert!(!RollbackError::InvalidFixedStep(0).to_string().is_empty());
        assert!(!RollbackError::InvalidMaxPending(0).to_string().is_empty());
        assert!(!RollbackError::SeqExhausted.to_string().is_empty());
        assert!(!RollbackError::TickOverflow(9).to_string().is_empty());
        assert!(!RollbackError::AckBeyondSent { acked: 2, sent: 1 }
            .to_string()
            .is_empty());
    }

    #[test]
    fn matching_authority_without_pending_does_not_correct() {
        let config = RollbackConfig::new(1_000_000_000, 16).unwrap();
        let initial = state([0, 0, 0], [0, 0, 0]);
        let mut predictor = RollbackPredictor::new(initial, 40, config).unwrap();

        let seq = predictor.predict(move_input([10, 0, -4])).unwrap();
        assert_eq!(seq, 1);
        let predicted_state = state([10, 0, -4], [10, 0, -4]);
        assert_eq!(predictor.state(), &predicted_state);
        assert_eq!(predictor.predicted_tick(), 41);
        assert_eq!(predictor.pending_seqs(), vec![1]);

        // Authority agrees: the input was applied and the state matches.
        let report = predictor
            .on_authoritative(1, 41, predicted_state.clone())
            .unwrap();
        assert_eq!(
            report,
            RollbackReport {
                acked_seq: 1,
                replayed_inputs: 0,
                mispredicted: false,
                previous_tick: 41,
                corrected_tick: 41,
            }
        );
        assert_eq!(predictor.state(), &predicted_state);
        assert_eq!(predictor.predicted_tick(), 41);
        assert_eq!(predictor.last_acked_seq(), 1);
        assert_eq!(predictor.pending_len(), 0);
        assert!(predictor.pending_seqs().is_empty());
    }

    #[test]
    fn partial_ack_replays_remaining_and_reports_misprediction() {
        let config = RollbackConfig::new(1_000_000_000, 8).unwrap();
        let initial = state([0, 0, 0], [0, 0, 0]);
        let mut predictor = RollbackPredictor::new(initial.clone(), 100, config).unwrap();

        assert_eq!(predictor.predict(move_input([10, 0, 0])).unwrap(), 1);
        assert_eq!(predictor.predict(move_input([0, 20, 0])).unwrap(), 2);
        assert_eq!(predictor.predict(move_input([0, 0, 30])).unwrap(), 3);
        assert_eq!(predictor.state(), &state([10, 20, 30], [0, 0, 30]));
        assert_eq!(predictor.predicted_tick(), 103);

        // The server acknowledged seq 1 at tick 101 and agrees with the
        // prediction, so replaying seq 2 and 3 reproduces the old state.
        let baseline = state([10, 0, 0], [10, 0, 0]);
        let report = predictor.on_authoritative(1, 101, baseline).unwrap();
        assert_eq!(
            report,
            RollbackReport {
                acked_seq: 1,
                replayed_inputs: 2,
                mispredicted: false,
                previous_tick: 103,
                corrected_tick: 103,
            }
        );
        assert_eq!(predictor.state(), &state([10, 20, 30], [0, 0, 30]));
        assert_eq!(predictor.pending_seqs(), vec![2, 3]);
        assert_eq!(predictor.last_acked_seq(), 1);
        assert_eq!(predictor.predicted_tick(), 103);

        // The next authoritative state differs (the server resolved a
        // collision), so replaying the remaining input produces a correction.
        let corrected_baseline = state([15, 0, 0], [0, 20, 0]);
        let report = predictor
            .on_authoritative(2, 102, corrected_baseline)
            .unwrap();
        assert_eq!(
            report,
            RollbackReport {
                acked_seq: 2,
                replayed_inputs: 1,
                mispredicted: true,
                previous_tick: 103,
                corrected_tick: 103,
            }
        );
        assert_eq!(predictor.state(), &state([15, 0, 30], [0, 0, 30]));
        assert_eq!(predictor.pending_seqs(), vec![3]);
        assert_eq!(predictor.last_acked_seq(), 2);
        assert_eq!(predictor.predicted_tick(), 103);

        // Acknowledging the final input replays nothing; the authoritative
        // tick can differ from the previous predicted tick.
        let final_baseline = state([15, 0, 30], [0, 0, 30]);
        let report = predictor
            .on_authoritative(3, 110, final_baseline.clone())
            .unwrap();
        assert_eq!(
            report,
            RollbackReport {
                acked_seq: 3,
                replayed_inputs: 0,
                mispredicted: false,
                previous_tick: 103,
                corrected_tick: 110,
            }
        );
        assert_eq!(predictor.state(), &final_baseline);
        assert_eq!(predictor.predicted_tick(), 110);
        assert_eq!(predictor.last_acked_seq(), 3);
        assert!(predictor.pending_seqs().is_empty());
    }

    #[test]
    fn ack_zero_keeps_everything_and_all_acked_replays_nothing() {
        let config = RollbackConfig::new(1_000_000_000, 8).unwrap();
        let initial = state([0, 0, 0], [0, 0, 0]);
        let mut predictor = RollbackPredictor::new(initial.clone(), 0, config).unwrap();

        for velocity in [[1, 0, 0], [2, 0, 0], [3, 0, 0]] {
            predictor.predict(move_input(velocity)).unwrap();
        }
        assert_eq!(predictor.state(), &state([6, 0, 0], [3, 0, 0]));
        assert_eq!(predictor.predicted_tick(), 3);

        // ack 0: nothing acknowledged, every pending input is replayed from
        // the authoritative baseline at tick 0.
        let report = predictor.on_authoritative(0, 0, initial.clone()).unwrap();
        assert_eq!(
            report,
            RollbackReport {
                acked_seq: 0,
                replayed_inputs: 3,
                mispredicted: false,
                previous_tick: 3,
                corrected_tick: 3,
            }
        );
        assert_eq!(predictor.pending_seqs(), vec![1, 2, 3]);
        assert_eq!(predictor.last_acked_seq(), 0);
        assert_eq!(predictor.state(), &state([6, 0, 0], [3, 0, 0]));

        // All inputs acknowledged: nothing is replayed.
        let baseline = state([6, 0, 0], [3, 0, 0]);
        let report = predictor.on_authoritative(3, 3, baseline.clone()).unwrap();
        assert_eq!(
            report,
            RollbackReport {
                acked_seq: 3,
                replayed_inputs: 0,
                mispredicted: false,
                previous_tick: 3,
                corrected_tick: 3,
            }
        );
        assert_eq!(predictor.pending_len(), 0);
        assert_eq!(predictor.last_acked_seq(), 3);
        assert_eq!(predictor.state(), &baseline);

        // A regressive ack is accepted and does not lower `last_acked_seq`.
        let report = predictor.on_authoritative(1, 3, baseline.clone()).unwrap();
        assert_eq!(report.replayed_inputs, 0);
        assert_eq!(predictor.last_acked_seq(), 3);
        assert_eq!(predictor.state(), &baseline);
    }

    #[test]
    fn ack_beyond_sent_is_rejected_atomically() {
        let config = RollbackConfig::new(1_000_000_000, 8).unwrap();
        let initial = state([0, 0, 0], [0, 0, 0]);
        let mut predictor = RollbackPredictor::new(initial.clone(), 0, config).unwrap();

        // Nothing sent yet.
        assert_eq!(
            predictor.on_authoritative(1, 0, initial.clone()),
            Err(RollbackError::AckBeyondSent { acked: 1, sent: 0 })
        );

        predictor.predict(move_input([1, 0, 0])).unwrap();
        predictor.predict(move_input([1, 0, 0])).unwrap();
        let before_state = predictor.state().clone();
        let before_tick = predictor.predicted_tick();
        let before_seqs = predictor.pending_seqs();

        assert_eq!(
            predictor.on_authoritative(3, 2, initial.clone()),
            Err(RollbackError::AckBeyondSent { acked: 3, sent: 2 })
        );
        assert_eq!(predictor.state(), &before_state);
        assert_eq!(predictor.predicted_tick(), before_tick);
        assert_eq!(predictor.pending_seqs(), before_seqs);
        assert_eq!(predictor.last_acked_seq(), 0);

        // The highest valid ack (equal to sent) is accepted.
        let report = predictor
            .on_authoritative(2, 2, state([2, 0, 0], [1, 0, 0]))
            .unwrap();
        assert_eq!(report.replayed_inputs, 0);
        assert_eq!(predictor.last_acked_seq(), 2);
    }

    #[test]
    fn pending_overflow_is_rejected_atomically() {
        let config = RollbackConfig::new(1_000_000_000, 2).unwrap();
        let initial = state([0, 0, 0], [0, 0, 0]);
        let mut predictor = RollbackPredictor::new(initial.clone(), 0, config).unwrap();

        assert_eq!(predictor.predict(move_input([1, 0, 0])).unwrap(), 1);
        assert_eq!(predictor.predict(move_input([1, 0, 0])).unwrap(), 2);
        let before_state = predictor.state().clone();
        let before_tick = predictor.predicted_tick();
        let before_seqs = predictor.pending_seqs();

        assert_eq!(
            predictor.predict(move_input([5, 0, 0])),
            Err(RollbackError::PendingOverflow { limit: 2 })
        );
        assert_eq!(predictor.state(), &before_state);
        assert_eq!(predictor.predicted_tick(), before_tick);
        assert_eq!(predictor.pending_seqs(), before_seqs);

        // Acknowledging frees a slot; the failed call consumed no sequence.
        predictor
            .on_authoritative(1, 1, state([1, 0, 0], [1, 0, 0]))
            .unwrap();
        assert_eq!(predictor.state(), &state([2, 0, 0], [1, 0, 0]));
        assert_eq!(predictor.pending_seqs(), vec![2]);
        assert_eq!(predictor.predict(move_input([2, 0, 0])).unwrap(), 3);
        assert_eq!(predictor.state(), &state([4, 0, 0], [2, 0, 0]));
        assert_eq!(predictor.pending_seqs(), vec![2, 3]);
        assert_eq!(predictor.predicted_tick(), 3);
    }

    #[test]
    fn generic_predictable_predict_failure_is_atomic_and_discard_works() {
        let config = RollbackConfig::new(5, 4).unwrap();
        let mut predictor =
            RollbackPredictor::new(Counter { value: 0, steps: 0 }, 0, config).unwrap();

        assert_eq!(predictor.predict(AddInput { delta: 5 }).unwrap(), 1);
        assert_eq!(predictor.state(), &Counter { value: 5, steps: 1 });
        assert_eq!(predictor.predicted_tick(), 1);

        // Overflowing step: nothing changes, sequence is not consumed.
        assert_eq!(
            predictor.predict(AddInput { delta: i64::MAX }),
            Err(RollbackError::Simulate("counter overflow".to_owned()))
        );
        assert_eq!(predictor.state(), &Counter { value: 5, steps: 1 });
        assert_eq!(predictor.predicted_tick(), 1);
        assert_eq!(predictor.pending_seqs(), vec![1]);

        assert_eq!(predictor.predict(AddInput { delta: 7 }).unwrap(), 2);
        assert_eq!(predictor.predict(AddInput { delta: 8 }).unwrap(), 3);
        assert_eq!(
            predictor.state(),
            &Counter {
                value: 20,
                steps: 3
            }
        );
        assert_eq!(predictor.pending_seqs(), vec![1, 2, 3]);
        assert_eq!(predictor.predicted_tick(), 3);
        // The fixed step from the configuration was passed to `advance`.
        assert_eq!(predictor.config().fixed_dt_ns, 5);

        // Replaying from a baseline reproduces the pending inputs.
        let baseline = Counter { value: 0, steps: 0 };
        let report = predictor.on_authoritative(0, 0, baseline.clone()).unwrap();
        assert_eq!(report.replayed_inputs, 3);
        assert_eq!(report.corrected_tick, 3);
        assert!(!report.mispredicted);
        assert_eq!(predictor.state().value, 20);
        assert_eq!(predictor.state().steps, 3);

        // Corrected baseline: only seq 2 and 3 are replayed.
        let report = predictor
            .on_authoritative(
                1,
                10,
                Counter {
                    value: 100,
                    steps: 7,
                },
            )
            .unwrap();
        assert_eq!(report.replayed_inputs, 2);
        assert_eq!(report.corrected_tick, 12);
        assert!(report.mispredicted);
        assert_eq!(report.previous_tick, 3);
        assert_eq!(
            predictor.state(),
            &Counter {
                value: 115,
                steps: 9
            }
        );
        assert_eq!(predictor.pending_seqs(), vec![2, 3]);
        assert_eq!(predictor.last_acked_seq(), 1);

        // discard_acknowledged drops inputs without touching the state.
        let state_before = predictor.state().clone();
        assert_eq!(predictor.discard_acknowledged(2), Ok(1));
        assert_eq!(predictor.pending_seqs(), vec![3]);
        assert_eq!(predictor.last_acked_seq(), 2);
        assert_eq!(predictor.state(), &state_before);
        assert_eq!(predictor.predicted_tick(), 12);
        assert_eq!(predictor.discard_acknowledged(1), Ok(0));
        assert_eq!(predictor.last_acked_seq(), 2);
        assert_eq!(
            predictor.discard_acknowledged(4),
            Err(RollbackError::AckBeyondSent { acked: 4, sent: 3 })
        );
        assert_eq!(predictor.pending_seqs(), vec![3]);

        // reset clears pending inputs and acknowledgements and restarts seqs.
        predictor.reset(
            Counter {
                value: -1,
                steps: 0,
            },
            50,
        );
        assert_eq!(
            predictor.state(),
            &Counter {
                value: -1,
                steps: 0
            }
        );
        assert_eq!(predictor.predicted_tick(), 50);
        assert_eq!(predictor.last_acked_seq(), 0);
        assert!(predictor.pending_seqs().is_empty());
        assert_eq!(
            predictor.on_authoritative(1, 50, Counter { value: 0, steps: 0 }),
            Err(RollbackError::AckBeyondSent { acked: 1, sent: 0 })
        );
        assert_eq!(predictor.predict(AddInput { delta: 2 }).unwrap(), 1);
        assert_eq!(predictor.state().value, 1);
        assert_eq!(predictor.predicted_tick(), 51);
    }

    #[test]
    fn replay_failure_is_atomic() {
        let config = RollbackConfig::new(1_000_000_000, 4).unwrap();
        let initial = state([0, 0, 0], [0, 0, 0]);
        let mut predictor = RollbackPredictor::new(initial, 0, config).unwrap();

        // Two predictions succeed from the small starting position.
        assert_eq!(predictor.predict(move_input([1, 0, 0])).unwrap(), 1);
        assert_eq!(predictor.predict(move_input([1, 0, 0])).unwrap(), 2);
        assert_eq!(predictor.state(), &state([2, 0, 0], [1, 0, 0]));
        assert_eq!(predictor.predicted_tick(), 2);

        // Replaying from a baseline at i64::MAX overflows on the first step.
        let baseline = state([i64::MAX, 0, 0], [0, 0, 0]);
        let error = predictor.on_authoritative(0, 0, baseline).unwrap_err();
        assert!(matches!(error, RollbackError::Simulate(_)));

        // Nothing changed: state, tick, pending queue and ack.
        assert_eq!(predictor.state(), &state([2, 0, 0], [1, 0, 0]));
        assert_eq!(predictor.predicted_tick(), 2);
        assert_eq!(predictor.pending_seqs(), vec![1, 2]);
        assert_eq!(predictor.last_acked_seq(), 0);
        assert_eq!(predictor.pending_len(), 2);

        // A valid baseline afterwards still works.
        let report = predictor
            .on_authoritative(1, 1, state([5, 0, 0], [1, 0, 0]))
            .unwrap();
        assert_eq!(report.replayed_inputs, 1);
        assert_eq!(report.corrected_tick, 2);
        assert_eq!(predictor.state(), &state([6, 0, 0], [1, 0, 0]));
    }

    #[test]
    fn entity_kinematic_multi_step_integration_and_correction() {
        let config = RollbackConfig::new(500_000_000, 8).unwrap();
        let initial = state([0, 0, 0], [0, 0, 0]);
        let mut predictor: EntityKinematicPredictor =
            RollbackPredictor::new(initial, 10, config).unwrap();
        assert_eq!(predictor.state(), &state([0, 0, 0], [0, 0, 0]));
        assert_eq!(predictor.predicted_tick(), 10);

        // Half-second steps: round half away from zero per axis.
        assert_eq!(predictor.predict(move_input([3, -3, 1])).unwrap(), 1);
        assert_eq!(predictor.state(), &state([2, -2, 1], [3, -3, 1]));
        assert_eq!(predictor.pending_seqs(), vec![1]);
        assert_eq!(predictor.predicted_tick(), 11);

        assert_eq!(predictor.predict(move_input([100, 0, -5])).unwrap(), 2);
        // [100, 0, -5] * 0.5 = [50, 0, -2.5] -> [50, 0, -3].
        assert_eq!(predictor.state(), &state([52, -2, -2], [100, 0, -5]));
        assert_eq!(predictor.pending_seqs(), vec![1, 2]);

        assert_eq!(predictor.predict(move_input([-1, 1, 0])).unwrap(), 3);
        // [-0.5, 0.5, 0] -> [-1, 1, 0].
        assert_eq!(predictor.state(), &state([51, -1, -2], [-1, 1, 0]));
        assert_eq!(predictor.predicted_tick(), 13);

        // Authority acknowledges seq 1 and agrees with the predicted state at
        // tick 11; seq 2 and 3 are replayed from there.
        let baseline = state([2, -2, 1], [3, -3, 1]);
        let report = predictor.on_authoritative(1, 11, baseline).unwrap();
        assert_eq!(
            report,
            RollbackReport {
                acked_seq: 1,
                replayed_inputs: 2,
                mispredicted: false,
                previous_tick: 13,
                corrected_tick: 13,
            }
        );
        assert_eq!(predictor.state(), &state([51, -1, -2], [-1, 1, 0]));
        assert_eq!(predictor.pending_seqs(), vec![2, 3]);
        assert_eq!(predictor.last_acked_seq(), 1);

        // Authority rejects the prediction (different position at tick 12,
        // seq 2 acknowledged); seq 3 is replayed from the authoritative state.
        let corrected = state([60, 0, 0], [0, 0, 0]);
        let report = predictor.on_authoritative(2, 12, corrected).unwrap();
        assert_eq!(
            report,
            RollbackReport {
                acked_seq: 2,
                replayed_inputs: 1,
                mispredicted: true,
                previous_tick: 13,
                corrected_tick: 13,
            }
        );
        // 60 + (-1 * 0.5 -> -1) = 59, 0 + 1 = 1, 0 + 0 = 0.
        assert_eq!(predictor.state(), &state([59, 1, 0], [-1, 1, 0]));
        assert_eq!(predictor.pending_seqs(), vec![3]);
        assert_eq!(predictor.pending_len(), 1);
        assert_eq!(predictor.last_acked_seq(), 2);
        assert_eq!(predictor.predicted_tick(), 13);

        // Final acknowledgement at an authoritative tick of 20.
        let final_state = state([59, 1, 0], [-1, 1, 0]);
        let report = predictor
            .on_authoritative(3, 20, final_state.clone())
            .unwrap();
        assert_eq!(
            report,
            RollbackReport {
                acked_seq: 3,
                replayed_inputs: 0,
                mispredicted: false,
                previous_tick: 13,
                corrected_tick: 20,
            }
        );
        assert_eq!(predictor.state(), &final_state);
        assert_eq!(predictor.predicted_tick(), 20);
        assert_eq!(predictor.last_acked_seq(), 3);
        assert!(predictor.pending_seqs().is_empty());
    }

    #[test]
    fn entity_kinematic_overflow_boundaries_are_atomic() {
        // Direct integration checks for the rounding formula.
        let mut entity = state([0, 0, 0], [0, 0, 0]);
        entity
            .advance(&move_input([10_000, -10_000, 31]), 16_666_666)
            .unwrap();
        // 10_000 * 16_666_666 ns -> 166.66666 -> 167; -31 -> -0.516... -> -1.
        assert_eq!(entity.position_mm, [167, -167, 1]);
        assert_eq!(entity.velocity_mm_s, [10_000, -10_000, 31]);

        // Exact halves round away from zero.
        let mut halves = state([0, 0, 0], [0, 0, 0]);
        halves
            .advance(&move_input([1, -1, 3]), 500_000_000)
            .unwrap();
        assert_eq!(halves.position_mm, [1, -1, 2]);

        // Batch-level default step (60 Hz).
        let default_config = RollbackConfig::default();
        assert_eq!(default_config.fixed_dt_ns, 16_666_666);

        // Positive overflow: position + step exceeds i64::MAX. The failed
        // advance must not write the new velocity either.
        let mut maxed = state([i64::MAX, 0, 0], [0, 0, 0]);
        let error = maxed
            .advance(&move_input([5, 0, 0]), 1_000_000_000)
            .unwrap_err();
        assert!(matches!(error, RollbackError::Simulate(_)));
        assert_eq!(maxed, state([i64::MAX, 0, 0], [0, 0, 0]));

        // Negative overflow at i64::MIN.
        let mut minned = state([i64::MIN, 0, 0], [0, 0, 0]);
        let error = minned
            .advance(&move_input([-1, 0, 0]), 1_000_000_000)
            .unwrap_err();
        assert!(matches!(error, RollbackError::Simulate(_)));
        assert_eq!(minned, state([i64::MIN, 0, 0], [0, 0, 0]));

        // Reaching i64::MAX exactly succeeds; the following step overflows.
        let mut edge = state([i64::MAX - 1, 0, 0], [0, 0, 0]);
        edge.advance(&move_input([1, 0, 0]), 1_000_000_000).unwrap();
        assert_eq!(edge.position_mm, [i64::MAX, 0, 0]);
        assert_eq!(edge.velocity_mm_s, [1, 0, 0]);
        let error = edge
            .advance(&move_input([1, 0, 0]), 1_000_000_000)
            .unwrap_err();
        assert!(matches!(error, RollbackError::Simulate(_)));
        assert_eq!(edge, state([i64::MAX, 0, 0], [1, 0, 0]));

        // Velocity i64::MIN with a full second step reaches exactly i64::MIN.
        let mut min_step = state([0, 0, 0], [0, 0, 0]);
        min_step
            .advance(&move_input([i64::MIN, 0, 0]), 1_000_000_000)
            .unwrap();
        assert_eq!(min_step.position_mm, [i64::MIN, 0, 0]);
        let error = min_step
            .advance(&move_input([i64::MIN, 0, 0]), 1_000_000_000)
            .unwrap_err();
        assert!(matches!(error, RollbackError::Simulate(_)));
        assert_eq!(min_step.position_mm, [i64::MIN, 0, 0]);

        // Huge direct dt: i64::MAX * u64::MAX fits i128, but the rounded step
        // no longer fits i64.
        let mut huge_dt = state([0, 0, 0], [0, 0, 0]);
        let error = huge_dt
            .advance(&move_input([i64::MAX, 0, 0]), u64::MAX)
            .unwrap_err();
        assert!(matches!(error, RollbackError::Simulate(_)));
        assert_eq!(huge_dt, state([0, 0, 0], [0, 0, 0]));

        // Through the predictor: a failed predict is atomic and consumes no
        // sequence number.
        let config = RollbackConfig::new(1_000_000_000, 4).unwrap();
        let mut predictor =
            RollbackPredictor::new(state([i64::MAX, 0, 0], [0, 0, 0]), 3, config).unwrap();
        let error = predictor.predict(move_input([1, 0, 0])).unwrap_err();
        assert!(matches!(error, RollbackError::Simulate(_)));
        assert_eq!(predictor.state(), &state([i64::MAX, 0, 0], [0, 0, 0]));
        assert_eq!(predictor.predicted_tick(), 3);
        assert_eq!(predictor.pending_len(), 0);
        assert_eq!(predictor.predict(move_input([0, 0, 0])).unwrap(), 1);
        assert_eq!(predictor.state(), &state([i64::MAX, 0, 0], [0, 0, 0]));
        assert_eq!(predictor.predicted_tick(), 4);
    }

    #[test]
    fn deterministic_sequences_produce_identical_results() {
        let run = || {
            let config = RollbackConfig::new(250_000_000, 8).unwrap();
            let initial = state([100, -50, 7], [0, 0, 0]);
            let mut predictor = RollbackPredictor::new(initial, 0, config).unwrap();
            let mut seqs = Vec::new();
            for velocity in [[4, -8, 3], [0, 0, 0], [-9, 2, 6], [1, 1, 1]] {
                seqs.push(predictor.predict(move_input(velocity)).unwrap());
            }
            let first_report = predictor
                .on_authoritative(1, 1, state([102, -52, 8], [4, -8, 3]))
                .unwrap();
            let second_report = predictor
                .on_authoritative(2, 3, state([95, -45, 12], [0, 0, 0]))
                .unwrap();
            (
                seqs,
                predictor.state().clone(),
                predictor.predicted_tick(),
                predictor.last_acked_seq(),
                predictor.pending_seqs(),
                first_report,
                second_report,
            )
        };
        let first = run();
        let second = run();
        assert_eq!(first, second);
        assert_eq!(first.0, vec![1, 2, 3, 4]);
        assert_eq!(first.4, vec![3, 4]);
        assert_eq!(first.6.replayed_inputs, 2);
        assert_eq!(first.6.corrected_tick, 5);
        assert!(first.6.mispredicted);
    }
}
