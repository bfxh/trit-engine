//! Coordinate overflow handling: every overflow is an explicit
//! `CoordinateOverflow` error and leaves the predictor unchanged.

mod common;

use common::*;
use trit_link::{
    AuthoritativeServer, ClientId, Join, PlayerSnapshot, ServerConfig, SessionToken, Snapshot,
    Welcome,
};
use trit_predict::{
    PredictionConfig, PredictionError, Predictor, MAX_CONFIG_DT_NS, MAX_CONFIG_SPEED_MM_S,
};

/// A real server-assigned welcome (client 1, body 1, session 1, tick 0).
fn real_welcome() -> Welcome {
    let mut server = AuthoritativeServer::new(ServerConfig::default()).unwrap();
    server
        .join(Join {
            client: ClientId::NONE,
            name: "overflow".to_owned(),
        })
        .unwrap()
}

/// A hand-built snapshot for the local player only, with explicit tick and
/// centre. Used to place the authoritative centre at i64 extremes, which the
/// real server would never produce.
fn manual_snapshot(
    welcome: &Welcome,
    tick: u64,
    snapshot_seq: u64,
    center_mm: [i64; 3],
    last_seq: u64,
) -> Snapshot {
    Snapshot {
        client: welcome.client,
        session: welcome.session,
        tick,
        snapshot_seq,
        players: vec![PlayerSnapshot {
            client: welcome.client,
            body: welcome.body,
            center_mm,
            velocity_mm_s: [0; 3],
            last_seq,
            connected: true,
        }],
    }
}

#[test]
fn predict_overflow_is_atomic() {
    let welcome = real_welcome();
    let config = PredictionConfig::new(MAX_CONFIG_DT_NS, MAX_CONFIG_SPEED_MM_S, 8).unwrap();
    let mut predictor = Predictor::new(&welcome, config).unwrap();
    let base = [i64::MAX - 5, 0, 0];
    let init = predictor
        .on_snapshot(&manual_snapshot(&welcome, 0, 1, base, 0))
        .unwrap();
    assert_eq!(init.predicted_center_mm, base);
    assert_eq!(predictor.predicted_center_mm(), Some(base));

    // +1_000_000_000 mm in one 1 s tick would exceed i64::MAX.
    let before = state(&predictor);
    let error = predictor
        .predict([MAX_CONFIG_SPEED_MM_S, 0, 0])
        .unwrap_err();
    assert_eq!(error, PredictionError::CoordinateOverflow);
    assert_eq!(state(&predictor), before);
    assert_eq!(predictor.next_seq(), 1);
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.predicted_center_mm(), Some(base));
    assert_eq!(predictor.visual_center_mm(), Some(base));
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);

    // Moving the other way fits and consumes seq 1.
    let input = predictor.predict([-MAX_CONFIG_SPEED_MM_S, 0, 0]).unwrap();
    let expected = [i64::MAX - 5 - 1_000_000_000, 0, 0];
    assert_eq!(input.seq, 1);
    assert_eq!(input.velocity_mm_s, [-MAX_CONFIG_SPEED_MM_S, 0, 0]);
    assert_eq!(predictor.predicted_center_mm(), Some(expected));
    assert_eq!(predictor.visual_center_mm(), Some(expected));
    assert_eq!(predictor.next_seq(), 2);
    assert_eq!(
        pending_pairs(&predictor),
        vec![(1, [-MAX_CONFIG_SPEED_MM_S, 0, 0])]
    );

    // Reconcile against the matching authoritative centre, staying clean.
    let report = predictor
        .on_snapshot(&manual_snapshot(&welcome, 1, 2, expected, 1))
        .unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.acked_seq, 1);
    assert_eq!(report.pruned, 1);
    assert_eq!(report.replayed, 0);
    assert_eq!(report.authoritative_center_mm, expected);
    assert_eq!(report.predicted_center_mm, expected);
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(report.visual_center_mm, expected);
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.next_seq(), 2);
}

#[test]
fn correction_overflow_is_atomic() {
    let welcome = real_welcome();
    let mut predictor = Predictor::new(&welcome, PredictionConfig::default()).unwrap();
    let high = [i64::MAX - 10, 0, 0];
    predictor
        .on_snapshot(&manual_snapshot(&welcome, 0, 1, high, 0))
        .unwrap();
    assert_eq!(predictor.predicted_center_mm(), Some(high));
    assert_eq!(predictor.visual_center_mm(), Some(high));

    // Jumping from near i64::MAX to near i64::MIN would need a visual offset
    // of about 2^64, which does not fit in i64.
    let low = [i64::MIN + 10, 0, 0];
    let before = state(&predictor);
    let error = predictor
        .on_snapshot(&manual_snapshot(&welcome, 1, 2, low, 0))
        .unwrap_err();
    assert_eq!(error, PredictionError::CoordinateOverflow);
    assert_eq!(state(&predictor), before);
    assert_eq!(predictor.last_authoritative_tick(), Some(0));
    assert_eq!(predictor.authoritative_center_mm(), Some(high));
    assert_eq!(predictor.predicted_center_mm(), Some(high));
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some(high));
    assert_eq!(predictor.acked_seq(), Some(0));
    assert_eq!(predictor.next_seq(), 1);
    assert_eq!(predictor.pending_len(), 0);

    // A representable shift in the same direction is accepted.
    let shifted = [i64::MAX - 500, 0, 0];
    let report = predictor
        .on_snapshot(&manual_snapshot(&welcome, 1, 2, shifted, 0))
        .unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.predicted_center_mm, shifted);
    assert_eq!(report.authoritative_center_mm, shifted);
    assert_eq!(report.previous_predicted_center_mm, Some(high));
    assert_eq!(report.divergence_mm, [-490, 0, 0]);
    assert_eq!(report.correction_mm, [490, 0, 0]);
    assert_eq!(report.visual_center_mm, high);
    assert_eq!(predictor.predicted_center_mm(), Some(shifted));
    assert_eq!(predictor.correction_mm(), [490, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some(high));
    assert_eq!(predictor.last_authoritative_tick(), Some(1));
}

#[test]
fn visual_overflow_during_predict_is_atomic() {
    let welcome = real_welcome();
    let config = PredictionConfig::new(MAX_CONFIG_DT_NS, MAX_CONFIG_SPEED_MM_S, 8).unwrap();
    let mut predictor = Predictor::new(&welcome, config).unwrap();
    let top = [i64::MAX, 0, 0];
    predictor
        .on_snapshot(&manual_snapshot(&welcome, 0, 1, top, 0))
        .unwrap();

    // The authority drops 1000 mm; the visual centre stays at i64::MAX through
    // a +1000 mm correction.
    let shifted = [i64::MAX - 1_000, 0, 0];
    let report = predictor
        .on_snapshot(&manual_snapshot(&welcome, 1, 2, shifted, 0))
        .unwrap();
    assert_eq!(report.predicted_center_mm, shifted);
    assert_eq!(report.divergence_mm, [-1_000, 0, 0]);
    assert_eq!(report.correction_mm, [1_000, 0, 0]);
    assert_eq!(report.visual_center_mm, top);
    assert_eq!(predictor.visual_center_mm(), Some(top));

    // +500 mm keeps the predicted centre in range but would push
    // `predicted + correction` past i64::MAX, so the whole call is refused.
    let before = state(&predictor);
    let error = predictor.predict([500, 0, 0]).unwrap_err();
    assert_eq!(error, PredictionError::CoordinateOverflow);
    assert_eq!(state(&predictor), before);
    assert_eq!(predictor.next_seq(), 1);
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.predicted_center_mm(), Some(shifted));
    assert_eq!(predictor.correction_mm(), [1_000, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some(top));

    // -500 mm keeps both in range and is accepted.
    let input = predictor.predict([-500, 0, 0]).unwrap();
    assert_eq!(input.seq, 1);
    assert_eq!(input.velocity_mm_s, [-500, 0, 0]);
    assert_eq!(predictor.next_seq(), 2);
    assert_eq!(predictor.pending_len(), 1);
    assert_eq!(
        predictor.predicted_center_mm(),
        Some([i64::MAX - 1_500, 0, 0])
    );
    assert_eq!(predictor.correction_mm(), [1_000, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([i64::MAX - 500, 0, 0]));
    assert_eq!(pending_pairs(&predictor), vec![(1, [-500, 0, 0])]);
}

#[test]
fn pending_replay_overflow_is_atomic() {
    let welcome = real_welcome();
    let config = PredictionConfig::new(MAX_CONFIG_DT_NS, 10_000, 8).unwrap();
    let mut predictor = Predictor::new(&welcome, config).unwrap();
    predictor
        .on_snapshot(&manual_snapshot(&welcome, 0, 1, [0, 0, 0], 0))
        .unwrap();

    // Predict +1000 mm for one tick; seq 1 is not yet acknowledged.
    let input = predictor.predict([1_000, 0, 0]).unwrap();
    assert_eq!(input.seq, 1);
    assert_eq!(predictor.predicted_center_mm(), Some([1_000, 0, 0]));
    let before = state(&predictor);

    // An authoritative base near i64::MAX with seq 1 still pending: replaying
    // the pending input on top of it overflows. Nothing may change, including
    // the pending queue and the last authoritative tick.
    let overflowing = manual_snapshot(&welcome, 1, 2, [i64::MAX - 10, 0, 0], 0);
    let error = predictor.on_snapshot(&overflowing).unwrap_err();
    assert_eq!(error, PredictionError::CoordinateOverflow);
    assert_eq!(state(&predictor), before);
    assert_eq!(predictor.last_authoritative_tick(), Some(0));
    assert_eq!(predictor.authoritative_center_mm(), Some([0, 0, 0]));
    assert_eq!(predictor.predicted_center_mm(), Some([1_000, 0, 0]));
    assert_eq!(predictor.visual_center_mm(), Some([1_000, 0, 0]));
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);
    assert_eq!(predictor.acked_seq(), Some(0));
    assert_eq!(pending_pairs(&predictor), vec![(1, [1_000, 0, 0])]);

    // The same tick with a representable base succeeds: seq 1 stays pending
    // and is replayed, and the prediction is unchanged.
    let report = predictor
        .on_snapshot(&manual_snapshot(&welcome, 1, 3, [0, 0, 0], 0))
        .unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.acked_seq, 0);
    assert_eq!(report.pruned, 0);
    assert_eq!(report.replayed, 1);
    assert_eq!(report.authoritative_center_mm, [0, 0, 0]);
    assert_eq!(report.predicted_center_mm, [1_000, 0, 0]);
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(report.visual_center_mm, [1_000, 0, 0]);
    assert_eq!(pending_pairs(&predictor), vec![(1, [1_000, 0, 0])]);
    assert_eq!(predictor.last_authoritative_tick(), Some(1));
}

#[test]
fn divergence_overflow_is_atomic_even_when_correction_fits() {
    // Build a state where the previous prediction is near i64::MIN with a
    // visual centre near zero, then move the prediction by more than i64::MAX
    // while the new correction and visual centre both still fit.
    let welcome = Welcome {
        client: ClientId::new(1),
        body: 1,
        session: SessionToken::new(1),
        tick: 0,
    };
    let mut predictor = Predictor::new(&welcome, PredictionConfig::default()).unwrap();

    // Step 1: predicted = visual = 49.
    let first = predictor
        .on_snapshot(&manual_snapshot(&welcome, 0, 1, [49, 0, 0], 0))
        .unwrap();
    assert_eq!(first.predicted_center_mm, [49, 0, 0]);

    // Step 2: authority near i64::MIN. The correction becomes i64::MAX and
    // the visual centre stays at 49.
    let low = i64::MIN + 50;
    let second = predictor
        .on_snapshot(&manual_snapshot(&welcome, 1, 2, [low, 0, 0], 0))
        .unwrap();
    assert_eq!(second.predicted_center_mm, [low, 0, 0]);
    assert_eq!(second.previous_predicted_center_mm, Some([49, 0, 0]));
    assert_eq!(second.divergence_mm, [low - 49, 0, 0]);
    assert_eq!(second.correction_mm, [i64::MAX, 0, 0]);
    assert_eq!(second.visual_center_mm, [49, 0, 0]);
    assert_eq!(predictor.predicted_center_mm(), Some([low, 0, 0]));
    assert_eq!(predictor.correction_mm(), [i64::MAX, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([49, 0, 0]));
    assert_eq!(predictor.last_authoritative_tick(), Some(1));

    // Step 3: authority at 100. The new correction (49 - 100 = -51) and the
    // visual centre (49) both fit, but the divergence
    // `100 - (i64::MIN + 50)` exceeds i64::MAX, so the report cannot be
    // represented and the call fails without changing anything.
    let before = state(&predictor);
    let error = predictor
        .on_snapshot(&manual_snapshot(&welcome, 2, 3, [100, 0, 0], 0))
        .unwrap_err();
    assert_eq!(error, PredictionError::CoordinateOverflow);
    assert_eq!(state(&predictor), before);
    assert_eq!(predictor.last_authoritative_tick(), Some(1));
    assert_eq!(predictor.authoritative_center_mm(), Some([low, 0, 0]));
    assert_eq!(predictor.predicted_center_mm(), Some([low, 0, 0]));
    assert_eq!(predictor.correction_mm(), [i64::MAX, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([49, 0, 0]));
    assert_eq!(predictor.acked_seq(), Some(0));
    assert_eq!(predictor.next_seq(), 1);
    assert_eq!(predictor.pending_len(), 0);

    // Step 4: a snapshot whose divergence fits (10) is accepted; the huge
    // correction remains exact and halving reaches zero without overflow.
    let third = predictor
        .on_snapshot(&manual_snapshot(&welcome, 2, 4, [i64::MIN + 60, 0, 0], 0))
        .unwrap();
    assert_eq!(third.tick, 2);
    assert_eq!(third.predicted_center_mm, [i64::MIN + 60, 0, 0]);
    assert_eq!(third.previous_predicted_center_mm, Some([low, 0, 0]));
    assert_eq!(third.divergence_mm, [10, 0, 0]);
    assert_eq!(third.correction_mm, [i64::MAX - 10, 0, 0]);
    assert_eq!(third.correction_mm, [49 - (i64::MIN + 60), 0, 0]);
    assert_eq!(third.visual_center_mm, [49, 0, 0]);
    assert_eq!(predictor.predicted_center_mm(), Some([i64::MIN + 60, 0, 0]));
    assert_eq!(predictor.correction_mm(), [i64::MAX - 10, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([49, 0, 0]));
    assert_eq!(predictor.decay_correction(), [(i64::MAX - 10) / 2, 0, 0]);
    for _ in 0..64 {
        predictor.decay_correction();
    }
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([i64::MIN + 60, 0, 0]));
}
