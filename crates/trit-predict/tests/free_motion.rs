//! Free-movement agreement between the predictor and the real authority.

mod common;

use common::*;
use trit_link::{
    decode, encode, Action, AuthoritativeServer, Input, Message, ServerConfig, SubmitOutcome,
    DEFAULT_DT_NS, DEFAULT_MAX_SPEED_MM_S,
};
use trit_predict::{PredictionConfig, PredictionError, Predictor, MAX_CONFIG_DT_NS};

#[test]
fn first_snapshot_initialises_state() {
    let mut server = AuthoritativeServer::new(ServerConfig::default()).unwrap();
    let welcome = join(&mut server, "alice");
    let config = PredictionConfig::from_server_config(server.config()).unwrap();
    let mut predictor = Predictor::new(&welcome, config).unwrap();

    assert_eq!(predictor.welcome(), &welcome);
    assert_eq!(predictor.config(), &config);
    assert!(!predictor.has_authoritative());
    assert_eq!(predictor.predicted_center_mm(), None);
    assert_eq!(predictor.authoritative_center_mm(), None);
    assert_eq!(predictor.visual_center_mm(), None);
    assert_eq!(
        predictor.try_visual_center_mm(),
        Err(PredictionError::NoAuthoritativeState)
    );
    assert_eq!(predictor.last_authoritative_tick(), None);
    assert_eq!(predictor.acked_seq(), None);
    assert_eq!(predictor.next_seq(), 1);
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.pending().len(), 0);
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);

    let snapshot = snapshot_for(&mut server, welcome.client);
    assert_eq!(snapshot.tick, 0);
    assert_eq!(snapshot.snapshot_seq, 1);
    let report = predictor.on_snapshot(&snapshot).unwrap();

    assert_eq!(report.tick, 0);
    assert_eq!(report.snapshot_seq, 1);
    assert_eq!(report.acked_seq, 0);
    assert_eq!(report.pruned, 0);
    assert_eq!(report.replayed, 0);
    assert_eq!(report.authoritative_center_mm, [0, 0, 0]);
    assert_eq!(report.predicted_center_mm, [0, 0, 0]);
    assert_eq!(report.previous_predicted_center_mm, None);
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(report.visual_center_mm, [0, 0, 0]);

    assert!(predictor.has_authoritative());
    assert_eq!(predictor.predicted_center_mm(), Some([0, 0, 0]));
    assert_eq!(predictor.authoritative_center_mm(), Some([0, 0, 0]));
    assert_eq!(predictor.visual_center_mm(), Some([0, 0, 0]));
    assert_eq!(predictor.try_visual_center_mm(), Ok([0, 0, 0]));
    assert_eq!(predictor.last_authoritative_tick(), Some(0));
    assert_eq!(predictor.acked_seq(), Some(0));
    assert_eq!(predictor.next_seq(), 1);
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);
}

#[test]
fn single_tick_free_movement_matches_authority() {
    let (mut server, welcome, mut predictor) = setup();
    let dt = DEFAULT_DT_NS;
    // 6000 mm/s at 60 Hz: 6000 * 16_666_666 / 1e9 = 99.999996 -> 100 mm.
    // 3000 mm/s: 49.999998 -> 50 mm. -6000 mm/s: -100 mm.
    let velocity = [6_000, -6_000, 3_000];
    let expected_step = [100, -100, 50];
    assert_eq!(step3(velocity, dt), expected_step);

    let input = predictor.predict(velocity).unwrap();
    assert_eq!(input.client, welcome.client);
    assert_eq!(input.session, welcome.session);
    assert_eq!(input.seq, 1);
    assert_eq!(input.velocity_mm_s, velocity);
    assert_eq!(input.action, Action::None);
    assert_eq!(predictor.next_seq(), 2);
    assert_eq!(predictor.pending_len(), 1);
    assert_eq!(pending_pairs(&predictor), vec![(1, velocity)]);
    assert_eq!(predictor.predicted_center_mm(), Some(expected_step));
    assert_eq!(predictor.visual_center_mm(), Some(expected_step));
    // Still the tick-0 authoritative base until a snapshot arrives.
    assert_eq!(predictor.authoritative_center_mm(), Some([0, 0, 0]));
    assert_eq!(predictor.last_authoritative_tick(), Some(0));

    let outcome = server.submit_command(input.clone()).unwrap();
    assert_eq!(
        outcome,
        SubmitOutcome::Queued {
            seq: 1,
            velocity_mm_s: velocity,
            clamped: false,
        }
    );
    let tick_report = server.tick().unwrap();
    assert_eq!(tick_report.tick, 1);
    assert_eq!(tick_report.acks.len(), 1);
    assert_eq!(tick_report.acks[0].processed_seq, 1);
    assert_eq!(tick_report.acks[0].velocity_mm_s, velocity);
    assert!(!tick_report.acks[0].clamped);

    let snapshot = snapshot_for(&mut server, welcome.client);
    let player = own(&snapshot, welcome.client);
    assert_eq!(player.center_mm, expected_step);
    assert_eq!(player.velocity_mm_s, velocity);
    assert_eq!(player.last_seq, 1);
    assert!(player.connected);
    assert_eq!(snapshot.tick, 1);

    // Before reconciliation the prediction already equals the authority.
    assert_eq!(predictor.predicted_center_mm(), Some(player.center_mm));

    let report = predictor.on_snapshot(&snapshot).unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.snapshot_seq, snapshot.snapshot_seq);
    assert_eq!(report.acked_seq, 1);
    assert_eq!(report.pruned, 1);
    assert_eq!(report.replayed, 0);
    assert_eq!(report.authoritative_center_mm, expected_step);
    assert_eq!(report.predicted_center_mm, expected_step);
    assert_eq!(report.previous_predicted_center_mm, Some(expected_step));
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(report.visual_center_mm, expected_step);

    assert_eq!(predictor.predicted_center_mm(), Some(expected_step));
    assert_eq!(predictor.authoritative_center_mm(), Some(expected_step));
    assert_eq!(predictor.visual_center_mm(), Some(expected_step));
    assert_eq!(predictor.correction_mm(), [0, 0, 0]);
    assert_eq!(predictor.pending_len(), 0);
    assert_eq!(predictor.next_seq(), 2);
    assert_eq!(predictor.last_authoritative_tick(), Some(1));
    assert_eq!(predictor.acked_seq(), Some(1));
}

#[test]
fn velocity_is_clamped_like_the_authority() {
    let (mut server, welcome, mut predictor) = setup();
    let max_speed = DEFAULT_MAX_SPEED_MM_S;
    assert_eq!(max_speed, 10_000);

    // i64::MIN must clamp to -max_speed without negation/abs overflow.
    let raw = [i64::MAX, i64::MIN, 25_000];
    assert_eq!(clamp3(raw, max_speed), [max_speed, -max_speed, max_speed]);

    // Sanity check against the authority: a raw out-of-range command submitted
    // directly is clamped by the server to the same bounds and reported so.
    {
        let mut raw_server = AuthoritativeServer::new(ServerConfig::default()).unwrap();
        let raw_welcome = join(&mut raw_server, "raw");
        let outcome = raw_server
            .submit_command(Input {
                client: raw_welcome.client,
                session: raw_welcome.session,
                seq: 1,
                velocity_mm_s: raw,
                action: Action::None,
            })
            .unwrap();
        assert_eq!(
            outcome,
            SubmitOutcome::Queued {
                seq: 1,
                velocity_mm_s: [max_speed, -max_speed, max_speed],
                clamped: true,
            }
        );
    }

    let input = predictor.predict(raw).unwrap();
    assert_ne!(input.velocity_mm_s, raw);
    assert_eq!(input.velocity_mm_s, [max_speed, -max_speed, max_speed]);
    assert_eq!(input.action, Action::None);
    // The predictor already clamped, so the authority sees an in-range command
    // and reports `clamped: false`; the resulting velocity is still identical.
    let outcome = server.submit_command(input.clone()).unwrap();
    assert_eq!(
        outcome,
        SubmitOutcome::Queued {
            seq: 1,
            velocity_mm_s: [max_speed, -max_speed, max_speed],
            clamped: false,
        }
    );
    server.tick().unwrap();
    let snapshot = snapshot_for(&mut server, welcome.client);
    let player = own(&snapshot, welcome.client);
    assert_eq!(player.velocity_mm_s, input.velocity_mm_s);
    assert_eq!(predictor.predicted_center_mm(), Some(player.center_mm));
    let report = predictor.on_snapshot(&snapshot).unwrap();
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(report.predicted_center_mm, player.center_mm);
    assert_eq!(report.acked_seq, 1);
    assert_eq!(report.pruned, 1);
    assert_eq!(report.replayed, 0);

    // Second tick: already-at-limit values stay unchanged, below-limit values
    // clamp up to -max_speed, and the predictor still agrees exactly.
    let raw = [i64::MIN, -10_001, -10_000];
    let expected = [-max_speed, -max_speed, -max_speed];
    let input = predictor.predict(raw).unwrap();
    assert_ne!(input.velocity_mm_s, raw);
    assert_eq!(input.seq, 2);
    assert_eq!(input.velocity_mm_s, expected);
    let outcome = server.submit_command(input.clone()).unwrap();
    assert_eq!(
        outcome,
        SubmitOutcome::Queued {
            seq: 2,
            velocity_mm_s: expected,
            clamped: false,
        }
    );
    server.tick().unwrap();
    let snapshot = snapshot_for(&mut server, welcome.client);
    let player = own(&snapshot, welcome.client);
    assert_eq!(player.velocity_mm_s, expected);
    assert_eq!(predictor.predicted_center_mm(), Some(player.center_mm));
    let report = predictor.on_snapshot(&snapshot).unwrap();
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(report.predicted_center_mm, player.center_mm);
    assert_eq!(report.acked_seq, 2);
}

#[test]
fn clamp_is_safe_at_i64_bounds_with_tiny_cap() {
    // Server and predictor share dt = 1 s and max_speed = 1 mm/s.
    let server_config = ServerConfig {
        dt_ns: 1_000_000_000,
        max_speed_mm_s: 1,
        ..ServerConfig::default()
    };
    let mut server = AuthoritativeServer::new(server_config).unwrap();
    let welcome = join(&mut server, "tiny");
    let mut predictor = predictor_for(&welcome, &server);
    let first = snapshot_for(&mut server, welcome.client);
    predictor.on_snapshot(&first).unwrap();

    let input = predictor.predict([i64::MIN, i64::MAX, -2]).unwrap();
    assert_eq!(input.velocity_mm_s, [-1, 1, -1]);
    server.submit_command(input.clone()).unwrap();
    server.tick().unwrap();
    let snapshot = snapshot_for(&mut server, welcome.client);
    let player = own(&snapshot, welcome.client);
    assert_eq!(player.center_mm, [-1, 1, -1]);
    assert_eq!(player.velocity_mm_s, [-1, 1, -1]);
    assert_eq!(predictor.predicted_center_mm(), Some([-1, 1, -1]));
    let report = predictor.on_snapshot(&snapshot).unwrap();
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(report.predicted_center_mm, [-1, 1, -1]);
}

/// Speed cap used by the rounding table. It is large enough for coarse
/// rounding checks while keeping one tick's swept box small for the authority's
/// broad phase.
const ROUNDING_SPEED: i64 = 60_000;

#[test]
fn rounding_matches_authority() {
    struct Case {
        dt_ns: u64,
        velocity: [i64; 3],
        expected_center: [i64; 3],
        clamped: bool,
    }
    let cases = [
        // 60 Hz (16_666_666 ns): 10 000 mm/s -> 166.66666 -> 167.
        Case {
            dt_ns: DEFAULT_DT_NS,
            velocity: [10_000, 0, 0],
            expected_center: [167, 0, 0],
            clamped: false,
        },
        Case {
            dt_ns: DEFAULT_DT_NS,
            velocity: [-10_000, 0, 0],
            expected_center: [-167, 0, 0],
            clamped: false,
        },
        // 30 mm/s -> 0.49999998 -> 0; 31 mm/s -> 0.516666646 -> 1.
        Case {
            dt_ns: DEFAULT_DT_NS,
            velocity: [30, -30, 31],
            expected_center: [0, 0, 1],
            clamped: false,
        },
        Case {
            dt_ns: DEFAULT_DT_NS,
            velocity: [-31, 0, 0],
            expected_center: [-1, 0, 0],
            clamped: false,
        },
        // Exact halves round away from zero in both directions.
        Case {
            dt_ns: 500_000_000,
            velocity: [1, -1, 3],
            expected_center: [1, -1, 2],
            clamped: false,
        },
        Case {
            dt_ns: 500_000_000,
            velocity: [-3, 0, 0],
            expected_center: [-2, 0, 0],
            clamped: false,
        },
        // A whole-second step is exact.
        Case {
            dt_ns: 1_000_000_000,
            velocity: [1_234, -1_234, 0],
            expected_center: [1_234, -1_234, 0],
            clamped: false,
        },
        // A whole-second step is exact, including the full configured cap.
        Case {
            dt_ns: MAX_CONFIG_DT_NS,
            velocity: [ROUNDING_SPEED, -ROUNDING_SPEED, 0],
            expected_center: [ROUNDING_SPEED, -ROUNDING_SPEED, 0],
            clamped: false,
        },
        // Out-of-range velocity is clamped first, then stepped.
        Case {
            dt_ns: 1_000_000_000,
            velocity: [ROUNDING_SPEED + 1, -ROUNDING_SPEED - 1, 5],
            expected_center: [ROUNDING_SPEED, -ROUNDING_SPEED, 5],
            clamped: true,
        },
    ];

    for case in cases {
        let server_config = ServerConfig {
            dt_ns: case.dt_ns,
            max_speed_mm_s: ROUNDING_SPEED,
            ..ServerConfig::default()
        };
        let mut server = AuthoritativeServer::new(server_config).unwrap();
        let welcome = join(&mut server, "rounding");
        let config = PredictionConfig::from_server_config(server.config()).unwrap();
        let mut predictor = Predictor::new(&welcome, config).unwrap();
        let first = snapshot_for(&mut server, welcome.client);
        let init = predictor.on_snapshot(&first).unwrap();
        assert_eq!(init.predicted_center_mm, [0, 0, 0]);

        let input = predictor.predict(case.velocity).unwrap();
        assert_eq!(input.velocity_mm_s, clamp3(case.velocity, ROUNDING_SPEED));
        assert_eq!(input.velocity_mm_s != case.velocity, case.clamped);
        // The predictor clamped before sending, so the authority's own
        // `clamped` flag is false; the stored velocity is the clamped one.
        let outcome = server.submit_command(input.clone()).unwrap();
        assert_eq!(
            outcome,
            SubmitOutcome::Queued {
                seq: 1,
                velocity_mm_s: input.velocity_mm_s,
                clamped: false,
            }
        );
        server.tick().unwrap();
        let snapshot = snapshot_for(&mut server, welcome.client);
        let player = own(&snapshot, welcome.client);
        assert_eq!(player.center_mm, case.expected_center, "dt {}", case.dt_ns);
        assert_eq!(predictor.predicted_center_mm(), Some(case.expected_center));
        let report = predictor.on_snapshot(&snapshot).unwrap();
        assert_eq!(report.predicted_center_mm, case.expected_center);
        assert_eq!(report.authoritative_center_mm, case.expected_center);
        assert_eq!(report.divergence_mm, [0, 0, 0]);
        assert_eq!(report.correction_mm, [0, 0, 0]);
        assert_eq!(report.visual_center_mm, case.expected_center);
        assert_eq!(report.acked_seq, 1);
        assert_eq!(report.pruned, 1);
        assert_eq!(report.replayed, 0);
    }
}

/// Drive `ticks` clean predict -> submit -> tick -> snapshot -> reconcile
/// steps on a fresh default server and return the authoritative centre after
/// every tick.
fn run_continuous(ticks: u64) -> Vec<[i64; 3]> {
    let (mut server, welcome, mut predictor) = setup();
    let max_speed = DEFAULT_MAX_SPEED_MM_S;
    let mut centers = Vec::with_capacity(ticks as usize);
    for tick in 0..ticks {
        let raw = match tick % 7 {
            0 => [6_000, -3_000, 9_000],
            1 => [-12_000, 4_500, -9_000],
            2 => [0, 0, 0],
            3 => [31, -31, 1],
            4 => [i64::MAX / 2, i64::MIN, 777],
            5 => [-7_777, 1, 2],
            _ => [10_000, 10_000, -10_000],
        };
        let expected_velocity = clamp3(raw, max_speed);
        let input = predictor.predict(raw).unwrap();
        assert_eq!(input.seq, tick + 1);
        assert_eq!(input.client, welcome.client);
        assert_eq!(input.session, welcome.session);
        assert_eq!(input.action, Action::None);
        assert_eq!(input.velocity_mm_s, expected_velocity);
        assert_eq!(predictor.next_seq(), tick + 2);
        assert_eq!(predictor.pending_len(), 1);

        let outcome = server.submit_command(input.clone()).unwrap();
        assert_eq!(
            outcome,
            SubmitOutcome::Queued {
                seq: tick + 1,
                velocity_mm_s: expected_velocity,
                clamped: false,
            }
        );
        server.tick().unwrap();
        let snapshot = snapshot_for(&mut server, welcome.client);
        let authoritative = own(&snapshot, welcome.client).center_mm;
        // Predicted before reconciliation already equals the authority exactly.
        assert_eq!(predictor.predicted_center_mm(), Some(authoritative));

        let report = predictor.on_snapshot(&snapshot).unwrap();
        assert_eq!(report.tick, tick + 1);
        assert_eq!(report.acked_seq, tick + 1);
        assert_eq!(report.pruned, 1);
        assert_eq!(report.replayed, 0);
        assert_eq!(report.authoritative_center_mm, authoritative);
        assert_eq!(report.predicted_center_mm, authoritative);
        assert_eq!(report.divergence_mm, [0, 0, 0]);
        assert_eq!(report.correction_mm, [0, 0, 0]);
        assert_eq!(report.visual_center_mm, authoritative);
        assert_eq!(predictor.predicted_center_mm(), Some(authoritative));
        assert_eq!(predictor.visual_center_mm(), Some(authoritative));
        assert_eq!(predictor.correction_mm(), [0, 0, 0]);
        assert_eq!(predictor.pending_len(), 0);
        assert_eq!(predictor.last_authoritative_tick(), Some(tick + 1));
        assert_eq!(predictor.acked_seq(), Some(tick + 1));
        centers.push(authoritative);
    }
    centers
}

#[test]
fn continuous_motion_over_150_ticks_is_exact() {
    let ticks = 150u64;
    let centers = run_continuous(ticks);
    assert_eq!(centers.len(), ticks as usize);

    // Independent reference accumulation in pure integers.
    let max_speed = DEFAULT_MAX_SPEED_MM_S;
    let mut reference = [0i64; 3];
    for tick in 0..ticks {
        let raw = match tick % 7 {
            0 => [6_000, -3_000, 9_000],
            1 => [-12_000, 4_500, -9_000],
            2 => [0, 0, 0],
            3 => [31, -31, 1],
            4 => [i64::MAX / 2, i64::MIN, 777],
            5 => [-7_777, 1, 2],
            _ => [10_000, 10_000, -10_000],
        };
        reference = add3(reference, step3(clamp3(raw, max_speed), DEFAULT_DT_NS));
        assert_eq!(centers[tick as usize], reference);
    }
    // The motion is non-trivial: it moved and never stayed at the origin.
    assert_ne!(centers[0], [0, 0, 0]);
    assert_ne!(*centers.last().unwrap(), [0, 0, 0]);
}

#[test]
fn continuous_motion_is_deterministic() {
    let first = run_continuous(120);
    let second = run_continuous(120);
    assert_eq!(first, second);
}

#[test]
fn wire_loopback_over_150_ticks_is_exact() {
    let mut server = AuthoritativeServer::new(ServerConfig::default()).unwrap();
    let welcome = join(&mut server, "loopback");
    let config = PredictionConfig::from_server_config(server.config()).unwrap();
    let mut predictor = Predictor::new(&welcome, config).unwrap();
    let inbound = server.config().inbound_limits();
    let outbound = server.config().outbound_limits();

    // First snapshot through the real wire codec.
    let built = snapshot_for(&mut server, welcome.client);
    let frame = encode(&Message::Snapshot(built.clone()));
    let Message::Snapshot(first) = decode(&frame, &outbound).unwrap() else {
        panic!("expected a snapshot frame");
    };
    assert_eq!(first, built);
    let init = predictor.on_snapshot(&first).unwrap();
    assert_eq!(init.tick, 0);
    assert_eq!(init.predicted_center_mm, [0, 0, 0]);

    let max_speed = DEFAULT_MAX_SPEED_MM_S;
    let mut reference = [0i64; 3];
    for tick in 0..150u64 {
        let raw = match tick % 5 {
            0 => [6_000, -3_000, 9_000],
            1 => [-15_000, 2_000, 10_000],
            2 => [0, 0, 0],
            3 => [1_234, -4_321, 999],
            _ => [-31, 31, -1],
        };
        let input = predictor.predict(raw).unwrap();
        assert_eq!(input.seq, tick + 1);

        // Client -> server through the wire codec and handle_message.
        let frame = encode(&Message::Input(input.clone()));
        let Message::Input(decoded) = decode(&frame, &inbound).unwrap() else {
            panic!("expected an input frame");
        };
        assert_eq!(decoded, input);
        let replies = server.handle_message(Message::Input(decoded));
        assert!(replies.is_empty(), "accepted inputs produce no reply");
        let tick_report = server.tick().unwrap();
        assert_eq!(tick_report.tick, tick + 1);
        assert_eq!(tick_report.acks.len(), 1);
        assert_eq!(tick_report.acks[0].processed_seq, tick + 1);
        // The predictor already clamped the velocity, so the authority applies
        // it unchanged and reports `clamped: false`.
        assert!(!tick_report.acks[0].clamped);
        assert_eq!(tick_report.acks[0].velocity_mm_s, input.velocity_mm_s);

        // Server -> client through the wire codec.
        let built = snapshot_for(&mut server, welcome.client);
        let frame = encode(&Message::Snapshot(built.clone()));
        let Message::Snapshot(decoded) = decode(&frame, &outbound).unwrap() else {
            panic!("expected a snapshot frame");
        };
        assert_eq!(decoded, built);
        let player = own(&decoded, welcome.client);
        assert_eq!(player.last_seq, tick + 1);
        reference = add3(reference, step3(clamp3(raw, max_speed), DEFAULT_DT_NS));
        assert_eq!(player.center_mm, reference);
        assert_eq!(predictor.predicted_center_mm(), Some(reference));

        let report = predictor.on_snapshot(&decoded).unwrap();
        assert_eq!(report.tick, tick + 1);
        assert_eq!(report.acked_seq, tick + 1);
        assert_eq!(report.pruned, 1);
        assert_eq!(report.replayed, 0);
        assert_eq!(report.authoritative_center_mm, reference);
        assert_eq!(report.predicted_center_mm, reference);
        assert_eq!(report.divergence_mm, [0, 0, 0]);
        assert_eq!(report.correction_mm, [0, 0, 0]);
        assert_eq!(report.visual_center_mm, reference);
        assert_eq!(predictor.visual_center_mm(), Some(reference));
        assert_eq!(predictor.pending_len(), 0);
    }
}

#[test]
fn multiple_clients_only_own_player_is_predicted() {
    // Spread spawns so the two player boxes never overlap or push each other.
    let server_config = ServerConfig {
        spawn_spacing_mm: 5_000,
        ..ServerConfig::default()
    };
    let mut server = AuthoritativeServer::new(server_config).unwrap();
    let alice = join(&mut server, "alice");
    let bob = join(&mut server, "bob");
    assert_ne!(alice.client, bob.client);
    assert_eq!(snapshot_for(&mut server, alice.client).players.len(), 2);

    let config = PredictionConfig::from_server_config(server.config()).unwrap();
    let mut predictor = Predictor::new(&alice, config).unwrap();
    let first = snapshot_for(&mut server, alice.client);
    assert_eq!(first.players.len(), 2);
    let alice_start = own(&first, alice.client).center_mm;
    let bob_start = own(&first, bob.client).center_mm;
    assert_ne!(alice_start, bob_start);
    let init = predictor.on_snapshot(&first).unwrap();
    assert_eq!(init.predicted_center_mm, alice_start);

    let bob_velocity = [1_000, 500, -250];
    let mut alice_reference = alice_start;
    for tick in 0..6u64 {
        let alice_velocity = [600 * (tick as i64 + 1), -300, 120];
        let input = predictor.predict(alice_velocity).unwrap();
        // The predicted input is always for Alice's own session.
        assert_eq!(input.client, alice.client);
        assert_eq!(input.session, alice.session);
        assert_eq!(input.seq, tick + 1);
        assert_eq!(input.action, Action::None);

        // Bob sends raw inputs directly; the predictor has no view of Bob.
        let bob_input = Input {
            client: bob.client,
            session: bob.session,
            seq: tick + 1,
            velocity_mm_s: bob_velocity,
            action: Action::None,
        };
        server.submit_command(bob_input).unwrap();
        server.submit_command(input).unwrap();
        server.tick().unwrap();

        let snapshot = snapshot_for(&mut server, alice.client);
        assert_eq!(snapshot.players.len(), 2);
        // Full roster in ascending client id order.
        assert!(snapshot.players[0].client < snapshot.players[1].client);
        assert!(snapshot.players.iter().any(|p| p.client == bob.client));
        let bob_player = own(&snapshot, bob.client);
        assert_eq!(bob_player.last_seq, tick + 1);
        assert_ne!(bob_player.center_mm, bob_start, "Bob really moved");

        alice_reference = add3(alice_reference, step3(alice_velocity, DEFAULT_DT_NS));
        let alice_player = own(&snapshot, alice.client);
        assert_eq!(alice_player.center_mm, alice_reference);
        assert_eq!(predictor.predicted_center_mm(), Some(alice_reference));

        let report = predictor.on_snapshot(&snapshot).unwrap();
        assert_eq!(report.tick, tick + 1);
        assert_eq!(report.acked_seq, tick + 1);
        assert_eq!(report.pruned, 1);
        assert_eq!(report.replayed, 0);
        assert_eq!(report.authoritative_center_mm, alice_reference);
        assert_eq!(report.predicted_center_mm, alice_reference);
        assert_eq!(report.divergence_mm, [0, 0, 0]);
        assert_eq!(report.correction_mm, [0, 0, 0]);
        assert_eq!(report.visual_center_mm, alice_reference);
        assert_eq!(predictor.pending_len(), 0);
        assert_eq!(predictor.next_seq(), tick + 2);
    }
}
