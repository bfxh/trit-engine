//! Reconciliation: pruning acknowledged/skipped inputs, replaying pending
//! inputs, authoritative mismatch handling and visual correction decay.

mod common;

use common::*;
use trit_link::{AuthoritativeServer, ServerConfig, SubmitOutcome, DEFAULT_DT_NS};
use trit_predict::Predictor;

#[test]
fn superseded_inputs_are_pruned_and_never_replayed() {
    let (mut server, welcome, mut predictor) = setup();
    let dt = DEFAULT_DT_NS;
    let v1 = [6_000, 0, 0]; // step [100, 0, 0]
    let v2 = [0, 3_000, 0]; // step [0, 50, 0]
    let v3 = [-1_200, 0, 600]; // step [-20, 0, 10]
    assert_eq!(step3(v1, dt), [100, 0, 0]);
    assert_eq!(step3(v2, dt), [0, 50, 0]);
    assert_eq!(step3(v3, dt), [-20, 0, 10]);

    let input1 = predictor.predict(v1).unwrap();
    let input2 = predictor.predict(v2).unwrap();
    let input3 = predictor.predict(v3).unwrap();
    assert_eq!((input1.seq, input2.seq, input3.seq), (1, 2, 3));
    assert_eq!(predictor.pending_len(), 3);
    let predicted_before = predictor.predicted_center_mm().unwrap();
    let visual_before = predictor.visual_center_mm().unwrap();
    assert_eq!(predicted_before, [80, 50, 10]);
    assert_eq!(visual_before, predicted_before);

    // Only the newest input reaches the server; seq 1 and 2 are superseded.
    let outcome = server.submit_command(input3.clone()).unwrap();
    assert_eq!(
        outcome,
        SubmitOutcome::Queued {
            seq: 3,
            velocity_mm_s: v3,
            clamped: false,
        }
    );
    server.tick().unwrap();
    let snapshot = snapshot_for(&mut server, welcome.client);
    let player = own(&snapshot, welcome.client);
    assert_eq!(player.last_seq, 3);
    assert_eq!(player.center_mm, [-20, 0, 10]);
    assert_eq!(player.center_mm, add3([0, 0, 0], step3(v3, dt)));
    assert_ne!(predicted_before, player.center_mm);

    let report = predictor.on_snapshot(&snapshot).unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.acked_seq, 3);
    assert_eq!(report.pruned, 3);
    assert_eq!(report.replayed, 0);
    assert_eq!(report.authoritative_center_mm, [-20, 0, 10]);
    // Nothing is replayed: the corrected prediction is the authority alone.
    assert_eq!(report.predicted_center_mm, [-20, 0, 10]);
    assert_eq!(report.previous_predicted_center_mm, Some([80, 50, 10]));
    assert_eq!(report.divergence_mm, [-100, -50, 0]);
    assert_eq!(report.divergence_mm, sub3([-20, 0, 10], predicted_before));
    assert_eq!(report.correction_mm, [100, 50, 0]);
    assert_eq!(
        report.correction_mm,
        sub3(visual_before, report.predicted_center_mm)
    );
    assert_eq!(report.visual_center_mm, predicted_before);

    assert_eq!(predictor.predicted_center_mm(), Some([-20, 0, 10]));
    assert_eq!(predictor.authoritative_center_mm(), Some([-20, 0, 10]));
    assert_eq!(predictor.correction_mm(), [100, 50, 0]);
    assert_eq!(predictor.visual_center_mm(), Some(predicted_before));
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.next_seq(), 4);
    assert_eq!(predictor.acked_seq(), Some(3));

    // The visual offset decays toward the corrected prediction; seq 1 and 2
    // never contribute again.
    let mut expected = [100i64, 50, 0];
    for _ in 0..7 {
        expected = [expected[0] / 2, expected[1] / 2, 0];
        let remaining = predictor.decay_correction();
        assert_eq!(remaining, expected);
        assert_eq!(
            predictor.visual_center_mm(),
            Some(add3([-20, 0, 10], remaining))
        );
        assert_eq!(predictor.predicted_center_mm(), Some([-20, 0, 10]));
    }
    assert_eq!(expected, [0, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([-20, 0, 10]));
    assert_eq!(predictor.predicted_center_mm(), Some([-20, 0, 10]));
}

#[test]
fn queued_commands_superseded_by_the_server_are_not_replayed() {
    let (mut server, welcome, mut predictor) = setup();
    let dt = DEFAULT_DT_NS;
    let inputs: Vec<_> = [[6_000, 0, 0], [0, 3_000, 0], [-1_200, 0, 600]]
        .into_iter()
        .map(|velocity| predictor.predict(velocity).unwrap())
        .collect();
    assert_eq!(
        inputs.iter().map(|i| i.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    let predicted_before = predictor.predicted_center_mm().unwrap();
    assert_eq!(predicted_before, [80, 50, 10]);

    // All three are queued before the tick; the server keeps only the newest.
    for input in &inputs {
        let outcome = server.submit_command(input.clone()).unwrap();
        assert!(matches!(outcome, SubmitOutcome::Queued { .. }));
    }
    let tick_report = server.tick().unwrap();
    assert_eq!(tick_report.superseded_commands, 2);
    assert_eq!(tick_report.acks.len(), 1);
    assert_eq!(tick_report.acks[0].processed_seq, 3);
    assert_eq!(tick_report.acks[0].velocity_mm_s, [-1_200, 0, 600]);

    let snapshot = snapshot_for(&mut server, welcome.client);
    let player = own(&snapshot, welcome.client);
    assert_eq!(player.last_seq, 3);
    assert_eq!(
        player.center_mm,
        add3([0, 0, 0], step3([-1_200, 0, 600], dt))
    );
    assert_eq!(player.center_mm, [-20, 0, 10]);

    let report = predictor.on_snapshot(&snapshot).unwrap();
    assert_eq!(report.acked_seq, 3);
    assert_eq!(report.pruned, 3);
    assert_eq!(report.replayed, 0);
    assert_eq!(report.predicted_center_mm, [-20, 0, 10]);
    assert_eq!(report.predicted_center_mm, player.center_mm);
    assert_eq!(report.divergence_mm, [-100, -50, 0]);
    assert_eq!(report.correction_mm, [100, 50, 0]);
    assert_eq!(report.visual_center_mm, predicted_before);
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.predicted_center_mm(), Some([-20, 0, 10]));
    assert_eq!(predictor.visual_center_mm(), Some(predicted_before));
}

#[test]
fn pending_inputs_are_replayed_then_acked_in_order() {
    let (mut server, welcome, mut predictor) = setup();
    let dt = DEFAULT_DT_NS;
    let v1 = [6_000, 0, 0]; // step [100, 0, 0]
    let v2 = [0, 3_000, 0]; // step [0, 50, 0]
    let v3 = [-1_200, 0, 600]; // step [-20, 0, 10]

    // Tick 1: seq 1 is sent; seq 2 and seq 3 are predicted ahead and kept.
    let input1 = predictor.predict(v1).unwrap();
    server.submit_command(input1.clone()).unwrap();
    let input2 = predictor.predict(v2).unwrap();
    let input3 = predictor.predict(v3).unwrap();
    assert_eq!((input1.seq, input2.seq, input3.seq), (1, 2, 3));
    assert_eq!(pending_pairs(&predictor), vec![(1, v1), (2, v2), (3, v3)]);
    let predicted_before = predictor.predicted_center_mm().unwrap();
    let visual_before = predictor.visual_center_mm().unwrap();
    assert_eq!(predicted_before, [80, 50, 10]);

    let tick_report = server.tick().unwrap();
    assert_eq!(tick_report.acks.len(), 1);
    assert_eq!(tick_report.acks[0].processed_seq, 1);
    let snap1 = snapshot_for(&mut server, welcome.client);
    let server_center1 = own(&snap1, welcome.client).center_mm;
    assert_eq!(own(&snap1, welcome.client).last_seq, 1);
    assert_eq!(server_center1, [100, 0, 0]);
    // Before reconciliation the client is two ticks ahead of the server.
    assert_eq!(predictor.predicted_center_mm(), Some(predicted_before));
    assert_ne!(predicted_before, server_center1);

    let report1 = predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(report1.tick, 1);
    assert_eq!(report1.snapshot_seq, snap1.snapshot_seq);
    assert_eq!(report1.acked_seq, 1);
    assert_eq!(report1.pruned, 1);
    assert_eq!(report1.replayed, 2);
    assert_eq!(report1.authoritative_center_mm, [100, 0, 0]);
    assert_eq!(report1.predicted_center_mm, predicted_before);
    // authoritative + two future free-body ticks == the old prediction.
    assert_eq!(
        report1.predicted_center_mm,
        add3(add3(server_center1, step3(v2, dt)), step3(v3, dt))
    );
    assert_eq!(report1.previous_predicted_center_mm, Some(predicted_before));
    assert_eq!(report1.divergence_mm, [0, 0, 0]);
    assert_eq!(report1.correction_mm, [0, 0, 0]);
    assert_eq!(report1.visual_center_mm, visual_before);
    assert_eq!(pending_pairs(&predictor), vec![(2, v2), (3, v3)]);
    assert_eq!(predictor.predicted_center_mm(), Some(predicted_before));
    assert_eq!(predictor.visual_center_mm(), Some(visual_before));
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);
    assert_eq!(predictor.next_seq(), 4);
    assert_eq!(predictor.acked_seq(), Some(1));

    // Replaying the same snapshot at the same tick is idempotent.
    let state_before = state(&predictor);
    let repeat = predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(state(&predictor), state_before);
    assert_eq!(repeat.tick, 1);
    assert_eq!(repeat.acked_seq, 1);
    assert_eq!(repeat.pruned, 0);
    assert_eq!(repeat.replayed, 2);
    assert_eq!(repeat.authoritative_center_mm, [100, 0, 0]);
    assert_eq!(repeat.predicted_center_mm, predicted_before);
    assert_eq!(repeat.previous_predicted_center_mm, Some(predicted_before));
    assert_eq!(repeat.divergence_mm, [0, 0, 0]);
    assert_eq!(repeat.correction_mm, [0, 0, 0]);
    assert_eq!(repeat.visual_center_mm, predicted_before);

    // A same-tick roster refresh from the real server has a newer
    // snapshot_seq and identical state: still idempotent.
    let snap1_refresh = snapshot_for(&mut server, welcome.client);
    assert_eq!(snap1_refresh.tick, 1);
    assert!(snap1_refresh.snapshot_seq > snap1.snapshot_seq);
    let refresh = predictor.on_snapshot(&snap1_refresh).unwrap();
    assert_eq!(refresh.snapshot_seq, snap1_refresh.snapshot_seq);
    assert_eq!(state(&predictor), state_before);
    assert_eq!(refresh.pruned, 0);
    assert_eq!(refresh.replayed, 2);
    assert_eq!(refresh.predicted_center_mm, predicted_before);
    assert_eq!(refresh.divergence_mm, [0, 0, 0]);
    assert_eq!(refresh.correction_mm, [0, 0, 0]);

    // Tick 2: seq 2 is sent and applied; seq 3 is still pending.
    server.submit_command(input2.clone()).unwrap();
    let tick_report = server.tick().unwrap();
    assert_eq!(tick_report.acks[0].processed_seq, 2);
    let snap2 = snapshot_for(&mut server, welcome.client);
    let server_center2 = own(&snap2, welcome.client).center_mm;
    assert_eq!(own(&snap2, welcome.client).last_seq, 2);
    assert_eq!(server_center2, [100, 50, 0]);
    assert_eq!(server_center2, add3(server_center1, step3(v2, dt)));
    // Before reconciliation the prediction still carries seq 3.
    assert_eq!(predictor.predicted_center_mm(), Some(predicted_before));
    assert_ne!(predicted_before, server_center2);

    let report2 = predictor.on_snapshot(&snap2).unwrap();
    assert_eq!(report2.tick, 2);
    assert_eq!(report2.acked_seq, 2);
    assert_eq!(report2.pruned, 1);
    assert_eq!(report2.replayed, 1);
    assert_eq!(report2.authoritative_center_mm, server_center2);
    assert_eq!(report2.predicted_center_mm, [80, 50, 10]);
    assert_eq!(
        report2.predicted_center_mm,
        add3(server_center2, step3(v3, dt))
    );
    assert_eq!(report2.predicted_center_mm, predicted_before);
    assert_eq!(report2.divergence_mm, [0, 0, 0]);
    assert_eq!(report2.correction_mm, [0, 0, 0]);
    assert_eq!(report2.visual_center_mm, predicted_before);
    assert_eq!(pending_pairs(&predictor), vec![(3, v3)]);
    assert_eq!(predictor.predicted_center_mm(), Some([80, 50, 10]));

    // Tick 3: seq 3 is sent and applied; the server catches up exactly.
    server.submit_command(input3.clone()).unwrap();
    let tick_report = server.tick().unwrap();
    assert_eq!(tick_report.acks[0].processed_seq, 3);
    let snap3 = snapshot_for(&mut server, welcome.client);
    let server_center3 = own(&snap3, welcome.client).center_mm;
    assert_eq!(own(&snap3, welcome.client).last_seq, 3);
    assert_eq!(server_center3, [80, 50, 10]);
    assert_eq!(server_center3, predicted_before);
    assert_eq!(server_center3, add3(server_center2, step3(v3, dt)));
    // The prediction already equals the authority before reconciliation.
    assert_eq!(predictor.predicted_center_mm(), Some(server_center3));

    let report3 = predictor.on_snapshot(&snap3).unwrap();
    assert_eq!(report3.tick, 3);
    assert_eq!(report3.acked_seq, 3);
    assert_eq!(report3.pruned, 1);
    assert_eq!(report3.replayed, 0);
    assert_eq!(report3.authoritative_center_mm, server_center3);
    assert_eq!(report3.predicted_center_mm, server_center3);
    assert_eq!(report3.divergence_mm, [0, 0, 0]);
    assert_eq!(report3.correction_mm, [0, 0, 0]);
    assert_eq!(report3.visual_center_mm, server_center3);
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.predicted_center_mm(), Some(server_center3));
    assert_eq!(predictor.visual_center_mm(), Some(server_center3));
    assert_eq!(predictor.last_authoritative_tick(), Some(3));
    assert_eq!(predictor.acked_seq(), Some(3));
    assert_eq!(predictor.next_seq(), 4);
}

#[test]
fn skipped_unacked_input_is_pruned_and_not_replayed() {
    let (mut server, welcome, mut predictor) = setup();

    // Tick 1: seq 1 acknowledged cleanly.
    let seq1 = predictor.predict([6_000, 0, 0]).unwrap();
    server.submit_command(seq1).unwrap();
    server.tick().unwrap();
    let snap1 = snapshot_for(&mut server, welcome.client);
    let clean = predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(clean.predicted_center_mm, [100, 0, 0]);
    assert_eq!(clean.correction_mm, [0, 0, 0]);

    // seq 2 is predicted but never sent; seq 3 is sent and skips over it.
    let v2 = [0, 3_000, 0]; // step [0, 50, 0]
    let v3 = [-1_200, 0, 600]; // step [-20, 0, 10]
    let seq2 = predictor.predict(v2).unwrap();
    let seq3 = predictor.predict(v3).unwrap();
    assert_eq!((seq2.seq, seq3.seq), (2, 3));
    let old_predicted = predictor.predicted_center_mm().unwrap();
    let old_visual = predictor.visual_center_mm().unwrap();
    assert_eq!(old_predicted, [80, 50, 10]);
    assert_eq!(old_visual, old_predicted);

    server.submit_command(seq3).unwrap();
    server.tick().unwrap();
    let snap2 = snapshot_for(&mut server, welcome.client);
    let player = own(&snap2, welcome.client);
    assert_eq!(player.last_seq, 3);
    assert_eq!(player.center_mm, [80, 0, 10]);
    assert_ne!(old_predicted, player.center_mm);

    let report = predictor.on_snapshot(&snap2).unwrap();
    assert_eq!(report.tick, 2);
    assert_eq!(report.acked_seq, 3);
    // Both seq 2 (skipped, never applied) and seq 3 (applied) are pruned.
    assert_eq!(report.pruned, 2);
    assert_eq!(report.replayed, 0);
    assert_eq!(pending_pairs(&predictor), vec![]);
    assert_eq!(report.authoritative_center_mm, [80, 0, 10]);
    assert_eq!(report.predicted_center_mm, [80, 0, 10]);
    assert_eq!(report.previous_predicted_center_mm, Some(old_predicted));
    // Only seq 2's step is missing from the authority.
    assert_eq!(report.divergence_mm, [0, -50, 0]);
    assert_eq!(report.correction_mm, [0, 50, 0]);
    assert_eq!(
        report.correction_mm,
        sub3(old_visual, report.predicted_center_mm)
    );
    assert_eq!(report.visual_center_mm, old_predicted);
    assert_eq!(report.visual_center_mm, [80, 50, 10]);
    assert_eq!(predictor.predicted_center_mm(), Some([80, 0, 10]));
    assert_eq!(predictor.visual_center_mm(), Some([80, 50, 10]));

    let mut expected = 50i64;
    for _ in 0..6 {
        expected /= 2;
        let remaining = predictor.decay_correction();
        assert_eq!(remaining, [0, expected, 0]);
        assert_eq!(
            predictor.visual_center_mm(),
            Some(add3([80, 0, 10], [0, expected, 0]))
        );
    }
    assert_eq!(expected, 0);
    assert_eq!(predictor.visual_center_mm(), Some([80, 0, 10]));
    assert_eq!(predictor.predicted_center_mm(), Some([80, 0, 10]));
}

#[test]
fn modified_authoritative_center_is_smoothed_by_negative_correction() {
    let (mut server, welcome, mut predictor) = setup();

    let input = predictor.predict([6_000, 0, 0]).unwrap();
    server.submit_command(input).unwrap();
    server.tick().unwrap();
    let snap1 = snapshot_for(&mut server, welcome.client);
    assert_eq!(own(&snap1, welcome.client).center_mm, [100, 0, 0]);
    let clean = predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(clean.predicted_center_mm, [100, 0, 0]);
    assert_eq!(clean.correction_mm, [0, 0, 0]);
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);

    // Simulate an authoritative mismatch (for example an obstructed body) by
    // shifting the local player's centre 100 mm on +X in a copy of the real
    // snapshot. The tick and last_seq stay the same and are accepted.
    let mut shifted = snap1.clone();
    own_mut(&mut shifted, welcome.client).center_mm = [200, 0, 0];

    let report = predictor.on_snapshot(&shifted).unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.snapshot_seq, snap1.snapshot_seq);
    assert_eq!(report.acked_seq, 1);
    assert_eq!(report.pruned, 0);
    assert_eq!(report.replayed, 0);
    assert_eq!(report.authoritative_center_mm, [200, 0, 0]);
    assert_eq!(report.predicted_center_mm, [200, 0, 0]);
    assert_eq!(report.previous_predicted_center_mm, Some([100, 0, 0]));
    assert_eq!(report.divergence_mm, [100, 0, 0]);
    assert_eq!(report.correction_mm, [-100, 0, 0]);
    assert_eq!(
        report.correction_mm,
        sub3([100, 0, 0], report.predicted_center_mm)
    );
    assert_eq!(report.visual_center_mm, [100, 0, 0]);

    assert_eq!(predictor.predicted_center_mm(), Some([200, 0, 0]));
    assert_eq!(predictor.authoritative_center_mm(), Some([200, 0, 0]));
    assert_eq!(predictor.correction_mm(), [-100, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([100, 0, 0]));
    assert_eq!(predictor.last_authoritative_tick(), Some(1));
    assert_eq!(predictor.pending_len(), 0);

    // The authority itself is untouched: the real snapshot still says 100.
    let real = snapshot_for(&mut server, welcome.client);
    assert_eq!(own(&real, welcome.client).center_mm, [100, 0, 0]);

    // Halving toward zero: -100 -> -50 -> -25 -> -12 -> -6 -> -3 -> -1 -> 0.
    let mut expected = -100i64;
    assert_eq!(
        predictor.visual_center_mm(),
        Some(add3([200, 0, 0], [expected, 0, 0]))
    );
    for _ in 0..8 {
        expected /= 2;
        let remaining = predictor.decay_correction();
        assert_eq!(remaining, [expected, 0, 0]);
        assert_eq!(predictor.correction_mm(), [expected, 0, 0]);
        assert_eq!(
            predictor.visual_center_mm(),
            Some(add3([200, 0, 0], remaining))
        );
        assert_eq!(predictor.predicted_center_mm(), Some([200, 0, 0]));
    }
    assert_eq!(expected, 0);
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([200, 0, 0]));
    assert_eq!(predictor.predicted_center_mm(), Some([200, 0, 0]));
    assert_eq!(predictor.decay_correction(), [0, 0, 0]);
}

#[test]
fn modified_authoritative_center_is_smoothed_by_positive_correction() {
    let (mut server, welcome, mut predictor) = setup();

    let input = predictor.predict([6_000, 0, 0]).unwrap();
    server.submit_command(input).unwrap();
    server.tick().unwrap();
    let snap1 = snapshot_for(&mut server, welcome.client);
    predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(predictor.predicted_center_mm(), Some([100, 0, 0]));

    // Tick 2 on the real server with no input: IdlePolicy::Zero keeps the
    // centre at [100, 0, 0].
    server.tick().unwrap();
    let snap2 = snapshot_for(&mut server, welcome.client);
    assert_eq!(snap2.tick, 2);
    assert_eq!(own(&snap2, welcome.client).center_mm, [100, 0, 0]);

    // Simulate the authority placing the body 101 mm further back.
    let mut shifted = snap2.clone();
    own_mut(&mut shifted, welcome.client).center_mm = [-1, 0, 0];

    let report = predictor.on_snapshot(&shifted).unwrap();
    assert_eq!(report.tick, 2);
    assert_eq!(report.acked_seq, 1);
    assert_eq!(report.authoritative_center_mm, [-1, 0, 0]);
    assert_eq!(report.predicted_center_mm, [-1, 0, 0]);
    assert_eq!(report.previous_predicted_center_mm, Some([100, 0, 0]));
    assert_eq!(report.divergence_mm, [-101, 0, 0]);
    assert_eq!(report.correction_mm, [101, 0, 0]);
    assert_eq!(
        report.correction_mm,
        sub3([100, 0, 0], report.predicted_center_mm)
    );
    assert_eq!(report.visual_center_mm, [100, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([100, 0, 0]));
    assert_eq!(predictor.correction_mm(), [101, 0, 0]);

    // Halving toward zero: 101 -> 50 -> 25 -> 12 -> 6 -> 3 -> 1 -> 0.
    let mut expected = 101i64;
    for _ in 0..7 {
        expected /= 2;
        let remaining = predictor.decay_correction();
        assert_eq!(remaining, [expected, 0, 0]);
        assert_eq!(
            predictor.visual_center_mm(),
            Some(add3([-1, 0, 0], [expected, 0, 0]))
        );
        assert_eq!(predictor.predicted_center_mm(), Some([-1, 0, 0]));
    }
    assert_eq!(expected, 0);
    assert_eq!(predictor.visual_center_mm(), Some([-1, 0, 0]));

    // Build a new correction on a later tick, then clear it: the visual centre
    // snaps to the predicted centre.
    let mut shifted3 = shifted.clone();
    shifted3.tick = 3;
    shifted3.snapshot_seq += 1;
    own_mut(&mut shifted3, welcome.client).center_mm = [-102, 0, 0];
    let report = predictor.on_snapshot(&shifted3).unwrap();
    assert_eq!(report.tick, 3);
    assert_eq!(report.previous_predicted_center_mm, Some([-1, 0, 0]));
    assert_eq!(report.predicted_center_mm, [-102, 0, 0]);
    assert_eq!(report.divergence_mm, [-101, 0, 0]);
    assert_eq!(report.correction_mm, [101, 0, 0]);
    assert_eq!(report.visual_center_mm, [-1, 0, 0]);
    assert_eq!(predictor.correction_mm(), [101, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([-1, 0, 0]));

    predictor.clear_correction();
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([-102, 0, 0]));
    assert_eq!(predictor.predicted_center_mm(), Some([-102, 0, 0]));
    assert_eq!(predictor.decay_correction(), [0, 0, 0]);
}

#[test]
fn correction_equals_old_correction_minus_divergence() {
    let (mut server, welcome, mut predictor) = setup();

    let input = predictor.predict([6_000, 0, 0]).unwrap();
    server.submit_command(input).unwrap();
    server.tick().unwrap();
    let snap1 = snapshot_for(&mut server, welcome.client);
    predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(predictor.predicted_center_mm(), Some([100, 0, 0]));

    // First shift: authoritative +100 mm -> correction -100.
    let mut first_shift = snap1.clone();
    own_mut(&mut first_shift, welcome.client).center_mm = [200, 0, 0];
    let first = predictor.on_snapshot(&first_shift).unwrap();
    assert_eq!(first.divergence_mm, [100, 0, 0]);
    assert_eq!(first.correction_mm, [-100, 0, 0]);
    assert_eq!(first.visual_center_mm, [100, 0, 0]);
    // Decay part-way so the old correction is non-zero and not equal to the
    // negation of any pending divergence.
    assert_eq!(predictor.decay_correction(), [-50, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([150, 0, 0]));

    let old_correction = predictor.correction_mm();
    let old_visual = predictor.visual_center_mm().unwrap();
    let old_predicted = predictor.predicted_center_mm().unwrap();
    assert_eq!(old_correction, [-50, 0, 0]);
    assert_eq!(old_visual, [150, 0, 0]);
    assert_eq!(old_predicted, [200, 0, 0]);

    // Second shift on a later tick: authoritative 130 mm.
    let mut second_shift = snap1.clone();
    second_shift.tick = 2;
    own_mut(&mut second_shift, welcome.client).center_mm = [130, 0, 0];
    let second = predictor.on_snapshot(&second_shift).unwrap();
    assert_eq!(second.tick, 2);
    assert_eq!(second.previous_predicted_center_mm, Some(old_predicted));
    assert_eq!(second.predicted_center_mm, [130, 0, 0]);
    assert_eq!(second.authoritative_center_mm, [130, 0, 0]);
    assert_eq!(second.divergence_mm, [-70, 0, 0]);
    assert_eq!(
        second.correction_mm,
        sub3(old_correction, second.divergence_mm)
    );
    assert_eq!(second.correction_mm, [20, 0, 0]);
    assert_eq!(
        second.correction_mm,
        sub3(old_visual, second.predicted_center_mm)
    );
    assert_eq!(second.visual_center_mm, old_visual);
    assert_eq!(predictor.correction_mm(), [20, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some(old_visual));
    assert_eq!(predictor.decay_correction(), [10, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([140, 0, 0]));
}

#[test]
fn modified_authoritative_center_with_pending_replay() {
    let (mut server, welcome, mut predictor) = setup();
    let dt = DEFAULT_DT_NS;
    let v1 = [6_000, 0, 0]; // step [100, 0, 0]
    let v2 = [0, 3_000, 0]; // step [0, 50, 0]

    // Tick 1: seq 1 is sent, seq 2 stays pending.
    let input1 = predictor.predict(v1).unwrap();
    server.submit_command(input1).unwrap();
    let input2 = predictor.predict(v2).unwrap();
    assert_eq!(input2.seq, 2);
    assert_eq!(pending_pairs(&predictor), vec![(1, v1), (2, v2)]);
    server.tick().unwrap();
    let snap1 = snapshot_for(&mut server, welcome.client);
    assert_eq!(own(&snap1, welcome.client).last_seq, 1);
    assert_eq!(own(&snap1, welcome.client).center_mm, [100, 0, 0]);

    let old_predicted = predictor.predicted_center_mm().unwrap();
    let old_visual = predictor.visual_center_mm().unwrap();
    assert_eq!(old_predicted, add3([100, 0, 0], step3(v2, dt)));
    assert_eq!(old_predicted, [100, 50, 0]);
    assert_eq!(old_visual, old_predicted);

    // Shift the authoritative centre +100 mm on X while seq 2 is still pending.
    let mut shifted = snap1.clone();
    own_mut(&mut shifted, welcome.client).center_mm = [200, 0, 0];
    let report = predictor.on_snapshot(&shifted).unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.acked_seq, 1);
    assert_eq!(report.pruned, 1);
    assert_eq!(report.replayed, 1);
    assert_eq!(report.authoritative_center_mm, [200, 0, 0]);
    // The kept pending input is replayed on top of the shifted authority.
    assert_eq!(report.predicted_center_mm, [200, 50, 0]);
    assert_eq!(
        report.predicted_center_mm,
        add3(report.authoritative_center_mm, step3(v2, dt))
    );
    assert_eq!(report.previous_predicted_center_mm, Some(old_predicted));
    assert_eq!(report.divergence_mm, [100, 0, 0]);
    assert_eq!(report.correction_mm, [-100, 0, 0]);
    assert_eq!(
        report.correction_mm,
        sub3(old_visual, report.predicted_center_mm)
    );
    assert_eq!(report.visual_center_mm, old_visual);
    assert_eq!(report.visual_center_mm, [100, 50, 0]);

    assert_eq!(pending_pairs(&predictor), vec![(2, v2)]);
    assert_eq!(predictor.predicted_center_mm(), Some([200, 50, 0]));
    assert_eq!(predictor.authoritative_center_mm(), Some([200, 0, 0]));
    assert_eq!(predictor.visual_center_mm(), Some([100, 50, 0]));
    assert_eq!(predictor.correction_mm(), [-100, 0, 0]);

    // Decay converges the visual centre onto the corrected prediction.
    let mut expected = -100i64;
    for _ in 0..7 {
        expected /= 2;
        let remaining = predictor.decay_correction();
        assert_eq!(remaining, [expected, 0, 0]);
        assert_eq!(
            predictor.visual_center_mm(),
            Some(add3([200, 50, 0], remaining))
        );
    }
    assert_eq!(expected, 0);
    assert_eq!(predictor.visual_center_mm(), Some([200, 50, 0]));
    assert_eq!(pending_pairs(&predictor), vec![(2, v2)]);
}

#[test]
fn skipped_input_plus_authoritative_shift_combines_correction() {
    let (mut server, welcome, mut predictor) = setup();

    // Tick 1: seq 1 acknowledged cleanly -> [100, 0, 0].
    let seq1 = predictor.predict([6_000, 0, 0]).unwrap();
    server.submit_command(seq1).unwrap();
    server.tick().unwrap();
    let snap1 = snapshot_for(&mut server, welcome.client);
    let clean = predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(clean.predicted_center_mm, [100, 0, 0]);

    // seq 2 is predicted but never sent; seq 3 is sent and supersedes it.
    let v2 = [0, 3_000, 0]; // step [0, 50, 0]
    let v3 = [0, 0, 600]; // step [0, 0, 10]
    let seq2 = predictor.predict(v2).unwrap();
    let seq3 = predictor.predict(v3).unwrap();
    assert_eq!((seq2.seq, seq3.seq), (2, 3));
    let old_predicted = predictor.predicted_center_mm().unwrap();
    let old_visual = predictor.visual_center_mm().unwrap();
    assert_eq!(old_predicted, [100, 50, 10]);
    assert_eq!(old_visual, old_predicted);

    server.submit_command(seq3).unwrap();
    server.tick().unwrap();
    let snap2 = snapshot_for(&mut server, welcome.client);
    let player = own(&snap2, welcome.client);
    assert_eq!(player.last_seq, 3);
    assert_eq!(player.center_mm, [100, 0, 10]);
    assert_ne!(old_predicted, player.center_mm);

    // Shift the authoritative centre +100 mm on X on top of the skipped seq 2.
    let mut shifted = snap2.clone();
    own_mut(&mut shifted, welcome.client).center_mm = [200, 0, 10];
    let report = predictor.on_snapshot(&shifted).unwrap();
    assert_eq!(report.tick, 2);
    assert_eq!(report.acked_seq, 3);
    assert_eq!(report.pruned, 2);
    assert_eq!(report.replayed, 0);
    assert_eq!(pending_pairs(&predictor), vec![]);
    assert_eq!(report.authoritative_center_mm, [200, 0, 10]);
    assert_eq!(report.predicted_center_mm, [200, 0, 10]);
    assert_eq!(report.previous_predicted_center_mm, Some(old_predicted));
    // Shift +100 on X and the skipped seq 2 step -50 on Y.
    assert_eq!(report.divergence_mm, [100, -50, 0]);
    assert_eq!(report.correction_mm, [-100, 50, 0]);
    assert_eq!(
        report.correction_mm,
        sub3(old_visual, report.predicted_center_mm)
    );
    assert_eq!(report.visual_center_mm, old_visual);
    assert_eq!(report.visual_center_mm, [100, 50, 10]);
    assert_eq!(predictor.predicted_center_mm(), Some([200, 0, 10]));
    assert_eq!(predictor.visual_center_mm(), Some([100, 50, 10]));
    assert_eq!(predictor.correction_mm(), [-100, 50, 0]);

    // Full decay: visual converges onto the corrected prediction.
    let mut expected = [-100i64, 50, 0];
    for _ in 0..8 {
        expected = [expected[0] / 2, expected[1] / 2, 0];
        let remaining = predictor.decay_correction();
        assert_eq!(remaining, expected);
        assert_eq!(
            predictor.visual_center_mm(),
            Some(add3([200, 0, 10], remaining))
        );
    }
    assert_eq!(expected, [0, 0, 0]);
    assert_eq!(predictor.visual_center_mm(), Some([200, 0, 10]));
}

#[test]
fn idle_server_tick_then_delayed_send_replays_exactly() {
    let (mut server, welcome, mut predictor) = setup();
    let dt = DEFAULT_DT_NS;

    // Tick 1: seq 1 sent and acknowledged.
    let input1 = predictor.predict([6_000, 0, 0]).unwrap();
    server.submit_command(input1).unwrap();
    server.tick().unwrap();
    let snap1 = snapshot_for(&mut server, welcome.client);
    let first = predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(first.predicted_center_mm, [100, 0, 0]);
    assert_eq!(first.correction_mm, [0, 0, 0]);

    // Predict seq 2 but do not send it yet.
    let v2 = [0, 3_000, 0]; // step [0, 50, 0]
    let input2 = predictor.predict(v2).unwrap();
    assert_eq!(input2.seq, 2);
    let predicted_before = predictor.predicted_center_mm().unwrap();
    assert_eq!(predicted_before, [100, 50, 0]);

    // The server ticks with no command applied: IdlePolicy::Zero zeroes the
    // velocity and the body stays at [100, 0, 0].
    let tick_report = server.tick().unwrap();
    assert!(tick_report.acks.is_empty());
    let snap2 = snapshot_for(&mut server, welcome.client);
    let player = own(&snap2, welcome.client);
    assert_eq!(snap2.tick, 2);
    assert_eq!(player.center_mm, [100, 0, 0]);
    assert_eq!(player.velocity_mm_s, [0, 0, 0]);
    assert_eq!(player.last_seq, 1);
    // Before reconciliation the client is one predicted tick ahead.
    assert_eq!(predictor.predicted_center_mm(), Some(predicted_before));
    assert_ne!(predicted_before, player.center_mm);

    // Reconcile: seq 2 is still pending and is replayed on the idle base, so
    // the prediction is unchanged and no correction is generated.
    let report = predictor.on_snapshot(&snap2).unwrap();
    assert_eq!(report.tick, 2);
    assert_eq!(report.acked_seq, 1);
    assert_eq!(report.pruned, 0);
    assert_eq!(report.replayed, 1);
    assert_eq!(report.authoritative_center_mm, [100, 0, 0]);
    assert_eq!(report.predicted_center_mm, predicted_before);
    assert_eq!(report.predicted_center_mm, add3([100, 0, 0], step3(v2, dt)));
    assert_eq!(report.previous_predicted_center_mm, Some(predicted_before));
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(report.visual_center_mm, predicted_before);
    assert_eq!(pending_pairs(&predictor), vec![(2, v2)]);
    assert_eq!(predictor.next_seq(), 3);
    assert_eq!(predictor.predicted_center_mm(), Some(predicted_before));

    // The caller resends the same Input object (same seq) without predicting
    // again; the next tick applies it and matches the prediction exactly.
    let outcome = server.submit_command(input2.clone()).unwrap();
    assert_eq!(
        outcome,
        SubmitOutcome::Queued {
            seq: 2,
            velocity_mm_s: v2,
            clamped: false,
        }
    );
    server.tick().unwrap();
    let snap3 = snapshot_for(&mut server, welcome.client);
    let player = own(&snap3, welcome.client);
    assert_eq!(snap3.tick, 3);
    assert_eq!(player.center_mm, predicted_before);
    assert_eq!(player.last_seq, 2);
    assert_eq!(predictor.predicted_center_mm(), Some(player.center_mm));

    let report = predictor.on_snapshot(&snap3).unwrap();
    assert_eq!(report.tick, 3);
    assert_eq!(report.acked_seq, 2);
    assert_eq!(report.pruned, 1);
    assert_eq!(report.replayed, 0);
    assert_eq!(report.authoritative_center_mm, predicted_before);
    assert_eq!(report.predicted_center_mm, predicted_before);
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(report.visual_center_mm, predicted_before);
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.visual_center_mm(), Some(predicted_before));
    assert_eq!(predictor.next_seq(), 3);
}

#[test]
fn same_tick_snapshot_with_stale_snapshot_seq_is_accepted_but_not_tracked() {
    // The predictor deliberately does not track snapshot_seq; only the tick is
    // checked for regression. A hand-built same-tick snapshot with a lower
    // snapshot_seq is still reconciled from its authoritative centre.
    let (mut server, welcome, mut predictor) = setup();
    let input = predictor.predict([6_000, 0, 0]).unwrap();
    server.submit_command(input).unwrap();
    server.tick().unwrap();
    let snap = snapshot_for(&mut server, welcome.client);
    predictor.on_snapshot(&snap).unwrap();
    let snapshot_seq = snap.snapshot_seq;

    let mut clone = snap.clone();
    clone.snapshot_seq = snapshot_seq + 10;
    let fresh = predictor.on_snapshot(&clone).unwrap();
    assert_eq!(fresh.snapshot_seq, snapshot_seq + 10);
    assert_eq!(fresh.divergence_mm, [0, 0, 0]);

    let mut older = snap.clone();
    older.snapshot_seq = 1;
    let report = predictor.on_snapshot(&older).unwrap();
    assert_eq!(report.snapshot_seq, 1);
    assert_eq!(report.tick, snap.tick);
    assert_eq!(report.predicted_center_mm, [100, 0, 0]);
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(predictor.predicted_center_mm(), Some([100, 0, 0]));
}

#[test]
fn predictor_with_custom_pending_limit_uses_shared_replay_model() {
    // A tiny pending limit still replays correctly; the limit only caps how
    // far ahead a caller may predict.
    let mut server = AuthoritativeServer::new(ServerConfig::default()).unwrap();
    let welcome = join(&mut server, "tiny-pending");
    let config = trit_predict::PredictionConfig::new(DEFAULT_DT_NS, 10_000, 1).unwrap();
    let mut predictor = Predictor::new(&welcome, config).unwrap();
    let first = snapshot_for(&mut server, welcome.client);
    predictor.on_snapshot(&first).unwrap();

    let seq1 = predictor.predict([6_000, 0, 0]).unwrap();
    assert_eq!(seq1.seq, 1);
    // Pending is full at one.
    assert_eq!(
        predictor.predict([0, 3_000, 0]),
        Err(trit_predict::PredictionError::PendingFull { limit: 1 })
    );
    server.submit_command(seq1).unwrap();
    server.tick().unwrap();
    let snap1 = snapshot_for(&mut server, welcome.client);
    let report = predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(report.pruned, 1);
    assert_eq!(report.replayed, 0);
    assert_eq!(report.predicted_center_mm, [100, 0, 0]);
    assert_eq!(predictor.pending_len(), 0);
}
