//! `tests` for `rollback.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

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
    let error = RollbackPredictor::new(EntityKinematicState::default(), 0, invalid).unwrap_err();
    assert_eq!(error, RollbackError::InvalidFixedStep(0));
    let invalid = RollbackConfig {
        fixed_dt_ns: 1,
        max_pending: 0,
    };
    let error = RollbackPredictor::new(EntityKinematicState::default(), 0, invalid).unwrap_err();
    assert_eq!(error, RollbackError::InvalidMaxPending(0));

    // Errors are displayable and implement `std::error::Error`.
    let error: Box<dyn std::error::Error> = Box::new(RollbackError::PendingOverflow { limit: 2 });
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
    let mut predictor = RollbackPredictor::new(Counter { value: 0, steps: 0 }, 0, config).unwrap();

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
