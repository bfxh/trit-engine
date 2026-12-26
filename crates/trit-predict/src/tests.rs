//! `tests` for `lib.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;
use crate::predictor::step_mm;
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
