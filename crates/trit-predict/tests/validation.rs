//! Configuration validation, welcome validation and atomic refusal of every
//! invalid prediction or snapshot.

mod common;

use common::*;
use trit_link::{
    AuthoritativeServer, ClientId, PlayerSnapshot, ServerConfig, SessionToken, Snapshot, Welcome,
    DEFAULT_DT_NS, DEFAULT_MAX_SPEED_MM_S,
};
use trit_predict::{
    PredictionConfig, PredictionError, Predictor, DEFAULT_MAX_PENDING, MAX_CONFIG_DT_NS,
    MAX_CONFIG_PENDING, MAX_CONFIG_SPEED_MM_S,
};

fn valid_welcome() -> Welcome {
    Welcome {
        client: ClientId::new(1),
        body: 9,
        session: SessionToken::new(1),
        tick: 0,
    }
}

#[test]
fn invalid_configs_are_rejected() {
    let welcome = valid_welcome();
    let bad = [
        PredictionConfig {
            dt_ns: 0,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            dt_ns: MAX_CONFIG_DT_NS + 1,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            dt_ns: u64::MAX,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            max_speed_mm_s: 0,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            max_speed_mm_s: -1,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            max_speed_mm_s: i64::MIN,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            max_speed_mm_s: MAX_CONFIG_SPEED_MM_S + 1,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            max_speed_mm_s: i64::MAX,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            max_pending: 0,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            max_pending: MAX_CONFIG_PENDING + 1,
            ..PredictionConfig::default()
        },
        PredictionConfig {
            max_pending: usize::MAX,
            ..PredictionConfig::default()
        },
    ];
    assert_eq!(bad.len(), 11);
    for config in bad {
        assert_eq!(
            config.validate(),
            Err(PredictionError::InvalidConfig),
            "validate {config:?}"
        );
        assert_eq!(
            PredictionConfig::new(config.dt_ns, config.max_speed_mm_s, config.max_pending),
            Err(PredictionError::InvalidConfig),
            "new {config:?}"
        );
        assert_eq!(
            Predictor::new(&welcome, config).unwrap_err(),
            PredictionError::InvalidConfig,
            "Predictor::new {config:?}"
        );
    }

    // Exact bounds are accepted.
    let valid = [
        PredictionConfig::new(1, 1, 1).unwrap(),
        PredictionConfig::new(MAX_CONFIG_DT_NS, MAX_CONFIG_SPEED_MM_S, MAX_CONFIG_PENDING).unwrap(),
        PredictionConfig::default(),
    ];
    for config in valid {
        assert_eq!(config.validate(), Ok(()), "{config:?}");
        assert!(Predictor::new(&welcome, config).is_ok(), "{config:?}");
    }
}

#[test]
fn default_config_and_server_config_constructor() {
    let default = PredictionConfig::default();
    assert_eq!(default.dt_ns, DEFAULT_DT_NS);
    assert_eq!(default.dt_ns, 1_000_000_000 / 60);
    assert_eq!(default.max_speed_mm_s, DEFAULT_MAX_SPEED_MM_S);
    assert_eq!(default.max_pending, DEFAULT_MAX_PENDING);
    assert_eq!(DEFAULT_MAX_PENDING, 256);
    assert_eq!(default.validate(), Ok(()));

    let server_default = ServerConfig::default();
    assert_eq!(
        PredictionConfig::from_server_config(&server_default).unwrap(),
        default
    );

    // A caller can also build the config directly from the server fields.
    let custom = ServerConfig {
        dt_ns: 8_333_333,
        max_speed_mm_s: 1_234,
        ..ServerConfig::default()
    };
    let from_server = PredictionConfig::from_server_config(&custom).unwrap();
    assert_eq!(
        from_server,
        PredictionConfig {
            dt_ns: 8_333_333,
            max_speed_mm_s: 1_234,
            max_pending: DEFAULT_MAX_PENDING,
        }
    );
    let manual = PredictionConfig::new(custom.dt_ns, custom.max_speed_mm_s, 64).unwrap();
    assert_eq!(manual.dt_ns, custom.dt_ns);
    assert_eq!(manual.max_speed_mm_s, custom.max_speed_mm_s);
    assert_eq!(manual.max_pending, 64);

    // Server configs outside the predictor's bounds are refused, not clamped.
    let out_of_bounds = [
        ServerConfig {
            dt_ns: 0,
            ..ServerConfig::default()
        },
        ServerConfig {
            dt_ns: 1_000_000_001,
            ..ServerConfig::default()
        },
        ServerConfig {
            dt_ns: u64::MAX,
            ..ServerConfig::default()
        },
        ServerConfig {
            max_speed_mm_s: 0,
            ..ServerConfig::default()
        },
        ServerConfig {
            max_speed_mm_s: -1,
            ..ServerConfig::default()
        },
        ServerConfig {
            max_speed_mm_s: MAX_CONFIG_SPEED_MM_S + 1,
            ..ServerConfig::default()
        },
    ];
    for server in out_of_bounds {
        assert_eq!(
            PredictionConfig::from_server_config(&server),
            Err(PredictionError::InvalidConfig),
            "{server:?}"
        );
    }
}

#[test]
fn invalid_welcomes_are_rejected() {
    let config = PredictionConfig::default();
    let good = valid_welcome();
    assert!(Predictor::new(&good, config).is_ok());

    let bad = [
        Welcome {
            client: ClientId::NONE,
            ..good.clone()
        },
        Welcome {
            body: 0,
            ..good.clone()
        },
        Welcome {
            session: SessionToken::NONE,
            ..good.clone()
        },
        Welcome {
            client: ClientId::NONE,
            body: 0,
            session: SessionToken::NONE,
            tick: 0,
        },
    ];
    for welcome in &bad {
        assert_eq!(
            Predictor::new(welcome, config).unwrap_err(),
            PredictionError::InvalidWelcome,
            "{welcome:?}"
        );
    }

    // Config validation runs before welcome validation.
    let bad_config = PredictionConfig {
        dt_ns: 0,
        ..PredictionConfig::default()
    };
    assert_eq!(
        Predictor::new(&bad[0], bad_config).unwrap_err(),
        PredictionError::InvalidConfig
    );
}

#[test]
fn no_authoritative_state_before_first_snapshot() {
    let mut server = AuthoritativeServer::new(ServerConfig::default()).unwrap();
    let welcome = join(&mut server, "alice");
    let config = PredictionConfig::from_server_config(server.config()).unwrap();
    let mut predictor = Predictor::new(&welcome, config).unwrap();
    let before = state(&predictor);
    assert!(!predictor.has_authoritative());

    for velocity in [[6_000, 0, 0], [i64::MIN, i64::MAX, 0], [0, 0, 0]] {
        assert_eq!(
            predictor.predict(velocity),
            Err(PredictionError::NoAuthoritativeState)
        );
        assert_eq!(state(&predictor), before);
        assert_eq!(predictor.next_seq(), 1);
        assert_eq!(predictor.pending_len(), 0);
        assert_eq!(predictor.predicted_center_mm(), None);
        assert_eq!(predictor.visual_center_mm(), None);
        assert_eq!(
            predictor.try_visual_center_mm(),
            Err(PredictionError::NoAuthoritativeState)
        );
        assert_eq!(predictor.correction_mm(), [0, 0, 0]);
        assert_eq!(predictor.last_authoritative_tick(), None);
        assert_eq!(predictor.acked_seq(), None);
    }

    // The first snapshot unlocks prediction with seq 1.
    let first = snapshot_for(&mut server, welcome.client);
    let report = predictor.on_snapshot(&first).unwrap();
    assert_eq!(report.predicted_center_mm, [0, 0, 0]);
    assert!(predictor.has_authoritative());
    let input = predictor.predict([6_000, 0, 0]).unwrap();
    assert_eq!(input.seq, 1);
    assert_eq!(predictor.next_seq(), 2);
    assert_eq!(predictor.predicted_center_mm(), Some([100, 0, 0]));
}

#[test]
fn invalid_snapshots_are_rejected_without_state_changes() {
    // Two real players on spaced spawns so a snapshot roster has another entry
    // to keep when the local player is removed.
    let mut server = AuthoritativeServer::new(ServerConfig {
        spawn_spacing_mm: 5_000,
        ..ServerConfig::default()
    })
    .unwrap();
    let alice = join(&mut server, "alice");
    let bob = join(&mut server, "bob");
    let config = PredictionConfig::from_server_config(server.config()).unwrap();
    let mut predictor = Predictor::new(&alice, config).unwrap();
    let first = snapshot_for(&mut server, alice.client);
    predictor.on_snapshot(&first).unwrap();

    // Tick 1: seq 1 acknowledged cleanly.
    let seq1 = predictor.predict([6_000, 0, 0]).unwrap();
    server.submit_command(seq1).unwrap();
    server.tick().unwrap();
    let snap1 = snapshot_for(&mut server, alice.client);
    let clean = predictor.on_snapshot(&snap1).unwrap();
    assert_eq!(clean.predicted_center_mm, [100, 0, 0]);
    assert_eq!(clean.correction_mm, [0, 0, 0]);

    // Give the predictor a non-zero correction and a pending input so any
    // accidental mutation is visible.
    let mut shifted = snap1.clone();
    own_mut(&mut shifted, alice.client).center_mm = [160, 0, 0];
    let mismatch = predictor.on_snapshot(&shifted).unwrap();
    assert_eq!(mismatch.correction_mm, [-60, 0, 0]);
    let seq2 = predictor.predict([0, 3_000, 0]).unwrap();
    assert_eq!(seq2.seq, 2);
    assert_eq!(predictor.pending_len(), 1);
    assert_eq!(predictor.correction_mm(), [-60, 0, 0]);
    assert_eq!(predictor.predicted_center_mm(), Some([160, 50, 0]));
    assert_eq!(predictor.visual_center_mm(), Some([100, 50, 0]));
    assert_eq!(predictor.next_seq(), 3);

    // A fresh, valid snapshot for the same tick (real server state [100, 0, 0],
    // last_seq 1) is the base for the malformed variants.
    let base = snapshot_for(&mut server, alice.client);
    assert_eq!(base.tick, 1);
    assert_eq!(base.players.len(), 2);
    assert_eq!(own(&base, alice.client).center_mm, [100, 0, 0]);
    assert_eq!(own(&base, alice.client).last_seq, 1);
    let before = state(&predictor);
    assert_eq!(before.pending, vec![(2, [0, 3_000, 0])]);

    // Wrong recipient client.
    let mut wrong_client = base.clone();
    wrong_client.client = ClientId::new(999);
    let error = predictor.on_snapshot(&wrong_client).unwrap_err();
    assert_eq!(
        error,
        PredictionError::WrongClient {
            expected: alice.client,
            got: ClientId::new(999),
        }
    );
    assert_eq!(state(&predictor), before);

    // Wrong session token.
    let mut wrong_session = base.clone();
    wrong_session.session = SessionToken::new(999);
    let error = predictor.on_snapshot(&wrong_session).unwrap_err();
    assert_eq!(
        error,
        PredictionError::WrongSession {
            expected: alice.session,
            got: SessionToken::new(999),
        }
    );
    assert_eq!(state(&predictor), before);

    // Player list without the local client (Bob is still listed).
    let mut missing = base.clone();
    missing
        .players
        .retain(|player| player.client != alice.client);
    assert_eq!(missing.players.len(), 1);
    assert_eq!(missing.players[0].client, bob.client);
    let error = predictor.on_snapshot(&missing).unwrap_err();
    assert_eq!(
        error,
        PredictionError::MissingPlayer {
            client: alice.client
        }
    );
    assert_eq!(state(&predictor), before);

    // Local player entry with a different body id.
    let mut wrong_body = base.clone();
    own_mut(&mut wrong_body, alice.client).body = alice.body + 1;
    let error = predictor.on_snapshot(&wrong_body).unwrap_err();
    assert_eq!(
        error,
        PredictionError::BodyMismatch {
            expected: alice.body,
            got: alice.body + 1,
        }
    );
    assert_eq!(state(&predictor), before);

    // Local player marked disconnected.
    let mut disconnected = base.clone();
    own_mut(&mut disconnected, alice.client).connected = false;
    let error = predictor.on_snapshot(&disconnected).unwrap_err();
    assert_eq!(
        error,
        PredictionError::Disconnected {
            client: alice.client
        }
    );
    assert_eq!(state(&predictor), before);

    // Error precedence follows the documented validation order: client, then
    // session, then tick, then roster entry, body and connected flag.
    let mut client_and_session = wrong_client.clone();
    client_and_session.session = SessionToken::new(999);
    assert_eq!(
        predictor.on_snapshot(&client_and_session).unwrap_err(),
        PredictionError::WrongClient {
            expected: alice.client,
            got: ClientId::new(999),
        }
    );
    assert_eq!(state(&predictor), before);

    let mut session_and_body = wrong_session.clone();
    own_mut(&mut session_and_body, alice.client).body = alice.body + 1;
    assert_eq!(
        predictor.on_snapshot(&session_and_body).unwrap_err(),
        PredictionError::WrongSession {
            expected: alice.session,
            got: SessionToken::new(999),
        }
    );
    assert_eq!(state(&predictor), before);

    let mut body_and_disconnect = base.clone();
    own_mut(&mut body_and_disconnect, alice.client).body = alice.body + 1;
    own_mut(&mut body_and_disconnect, alice.client).connected = false;
    assert_eq!(
        predictor.on_snapshot(&body_and_disconnect).unwrap_err(),
        PredictionError::BodyMismatch {
            expected: alice.body,
            got: alice.body + 1,
        }
    );
    assert_eq!(state(&predictor), before);

    // Every refusal leaves the predictor fully usable: advance to tick 2 with
    // a valid hand-built snapshot (same tick authority centre and last_seq).
    let mut ahead = base.clone();
    ahead.tick = 2;
    let advanced = predictor.on_snapshot(&ahead).unwrap();
    assert_eq!(advanced.tick, 2);
    assert_eq!(advanced.pruned, 0);
    assert_eq!(advanced.replayed, 1);
    assert_eq!(advanced.authoritative_center_mm, [100, 0, 0]);
    assert_eq!(advanced.predicted_center_mm, [100, 50, 0]);
    assert_eq!(advanced.divergence_mm, [-60, 0, 0]);
    assert_eq!(advanced.correction_mm, [0, 0, 0]);
    assert_eq!(advanced.visual_center_mm, [100, 50, 0]);
    let before_tick2 = state(&predictor);
    assert_eq!(before_tick2.last_tick, Some(2));
    assert_eq!(before_tick2.pending, vec![(2, [0, 3_000, 0])]);

    // A snapshot with a regressed tick is refused atomically.
    let mut regressed = base.clone();
    regressed.tick = 1;
    let error = predictor.on_snapshot(&regressed).unwrap_err();
    assert_eq!(
        error,
        PredictionError::SnapshotRegressed {
            previous: 2,
            got: 1,
        }
    );
    assert_eq!(state(&predictor), before_tick2);

    // Tick regression is reported before the roster is inspected.
    let mut regressed_body = regressed.clone();
    own_mut(&mut regressed_body, alice.client).body = alice.body + 7;
    assert_eq!(
        predictor.on_snapshot(&regressed_body).unwrap_err(),
        PredictionError::SnapshotRegressed {
            previous: 2,
            got: 1,
        }
    );
    assert_eq!(state(&predictor), before_tick2);
    let mut regressed_missing = regressed.clone();
    regressed_missing
        .players
        .retain(|player| player.client != alice.client);
    assert_eq!(
        predictor.on_snapshot(&regressed_missing).unwrap_err(),
        PredictionError::SnapshotRegressed {
            previous: 2,
            got: 1,
        }
    );
    assert_eq!(state(&predictor), before_tick2);

    // Repeating the current tick is accepted and leaves the state unchanged.
    let same = predictor.on_snapshot(&ahead).unwrap();
    assert_eq!(same.tick, 2);
    assert_eq!(same.acked_seq, 1);
    assert_eq!(same.pruned, 0);
    assert_eq!(same.replayed, 1);
    assert_eq!(same.predicted_center_mm, [100, 50, 0]);
    assert_eq!(same.previous_predicted_center_mm, Some([100, 50, 0]));
    assert_eq!(same.divergence_mm, [0, 0, 0]);
    assert_eq!(same.correction_mm, [0, 0, 0]);
    assert_eq!(same.visual_center_mm, [100, 50, 0]);
    assert_eq!(state(&predictor), before_tick2);
}

#[test]
fn snapshot_tick_before_welcome_tick_is_rejected_atomically() {
    let welcome = Welcome {
        client: ClientId::new(3),
        body: 3,
        session: SessionToken::new(3),
        tick: 5,
    };
    let mut predictor = Predictor::new(&welcome, PredictionConfig::default()).unwrap();
    let make = |tick: u64| Snapshot {
        client: welcome.client,
        session: welcome.session,
        tick,
        snapshot_seq: 1,
        players: vec![PlayerSnapshot {
            client: welcome.client,
            body: welcome.body,
            center_mm: [10, 20, 30],
            velocity_mm_s: [0; 3],
            last_seq: 0,
            connected: true,
        }],
    };

    let before = state(&predictor);
    let error = predictor.on_snapshot(&make(4)).unwrap_err();
    assert_eq!(
        error,
        PredictionError::SnapshotRegressed {
            previous: 5,
            got: 4,
        }
    );
    assert_eq!(state(&predictor), before);
    assert!(!predictor.has_authoritative());

    // Tick equal to the welcome tick is the first acceptable snapshot.
    let report = predictor.on_snapshot(&make(5)).unwrap();
    assert_eq!(report.tick, 5);
    assert_eq!(report.predicted_center_mm, [10, 20, 30]);
    assert_eq!(report.previous_predicted_center_mm, None);
    assert_eq!(report.visual_center_mm, [10, 20, 30]);
    assert_eq!(predictor.last_authoritative_tick(), Some(5));

    // Once reconciled, same-tick replay is accepted and a lower tick regresses
    // below the last reconciled tick.
    let same = predictor.on_snapshot(&make(5)).unwrap();
    assert_eq!(same.tick, 5);
    assert_eq!(same.predicted_center_mm, [10, 20, 30]);
    assert_eq!(same.divergence_mm, [0, 0, 0]);
    assert_eq!(same.correction_mm, [0, 0, 0]);
    let before = state(&predictor);
    let error = predictor.on_snapshot(&make(4)).unwrap_err();
    assert_eq!(
        error,
        PredictionError::SnapshotRegressed {
            previous: 5,
            got: 4,
        }
    );
    assert_eq!(state(&predictor), before);
}

#[test]
fn pending_full_is_atomic_and_recovers_after_prune() {
    let config = PredictionConfig::new(DEFAULT_DT_NS, DEFAULT_MAX_SPEED_MM_S, 2).unwrap();
    let mut server = AuthoritativeServer::new(ServerConfig::default()).unwrap();
    let welcome = join(&mut server, "alice");
    let mut predictor = Predictor::new(&welcome, config).unwrap();
    let first = snapshot_for(&mut server, welcome.client);
    predictor.on_snapshot(&first).unwrap();

    let input1 = predictor.predict([6_000, 0, 0]).unwrap();
    let input2 = predictor.predict([0, 3_000, 0]).unwrap();
    assert_eq!((input1.seq, input2.seq), (1, 2));
    assert_eq!(predictor.pending_len(), 2);
    let before = state(&predictor);
    assert_eq!(before.next_seq, 3);
    assert_eq!(before.predicted, Some([100, 50, 0]));

    for velocity in [[3_000, 0, 0], [i64::MIN, i64::MAX, i64::MAX], [0, 0, 0]] {
        assert_eq!(
            predictor.predict(velocity),
            Err(PredictionError::PendingFull { limit: 2 })
        );
        assert_eq!(state(&predictor), before);
        assert_eq!(predictor.next_seq(), 3);
        assert_eq!(predictor.pending_len(), 2);
        assert_eq!(predictor.predicted_center_mm(), Some([100, 50, 0]));
        assert_eq!(predictor.visual_center_mm(), Some([100, 50, 0]));
    }

    // The server applies seq 1 only; reconciliation prunes it and frees space.
    server.submit_command(input1.clone()).unwrap();
    server.tick().unwrap();
    let snap = snapshot_for(&mut server, welcome.client);
    let server_center = own(&snap, welcome.client).center_mm;
    assert_eq!(own(&snap, welcome.client).last_seq, 1);
    assert_eq!(server_center, [100, 0, 0]);
    let report = predictor.on_snapshot(&snap).unwrap();
    assert_eq!(report.acked_seq, 1);
    assert_eq!(report.pruned, 1);
    assert_eq!(report.replayed, 1);
    assert_eq!(report.authoritative_center_mm, [100, 0, 0]);
    assert_eq!(report.predicted_center_mm, [100, 50, 0]);
    assert_eq!(report.divergence_mm, [0, 0, 0]);
    assert_eq!(report.correction_mm, [0, 0, 0]);
    assert_eq!(predictor.pending_len(), 1);
    assert_eq!(predictor.next_seq(), 3);

    // Space is available again: seq 3 is accepted.
    let input3 = predictor.predict([3_000, 0, 0]).unwrap();
    assert_eq!(input3.seq, 3);
    assert_eq!(input3.velocity_mm_s, [3_000, 0, 0]);
    assert_eq!(predictor.next_seq(), 4);
    assert_eq!(predictor.pending_len(), 2);
    assert_eq!(
        pending_pairs(&predictor),
        vec![(2, [0, 3_000, 0]), (3, [3_000, 0, 0])]
    );
    assert_eq!(predictor.predicted_center_mm(), Some([150, 50, 0]));
    assert_eq!(predictor.visual_center_mm(), Some([150, 50, 0]));
}
