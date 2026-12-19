//! Authoritative server, session/command/snapshot rules and replica validation.

use trit_kernel::ZoneId;
use trit_link::{
    decode, encode, snapshot_frame_len, Ack, Action, AuthoritativeServer, ClientId, ConfigError,
    Hello, IdlePolicy, Input, Join, Leave, LeaveInfo, Limits, Message, PlayerSnapshot, RejectCode,
    Replica, ReplicaError, ServerConfig, ServerError, SessionToken, Snapshot, SubmitOutcome,
    Welcome, INPUT_FRAME_LEN, MAX_NAME_BYTES,
};
use trit_world::{Aabb, Body, World};

fn config() -> ServerConfig {
    ServerConfig {
        zone: ZoneId::new(7),
        spawn_center_mm: [0, 1_000, 0],
        spawn_spacing_mm: 2_000,
        player_half_mm: [200, 500, 200],
        player_mass: 70,
        dt_ns: 1_000_000_000 / 60,
        max_clients: 4,
        max_commands_per_tick: 8,
        max_pending_per_client: 4,
        max_speed_mm_s: 1_000,
        max_command_bytes: 512,
        max_snapshot_bytes: 4_096,
        seq_window: 8,
        idle_policy: IdlePolicy::Zero,
    }
}

fn server() -> AuthoritativeServer {
    AuthoritativeServer::new(config()).expect("valid config")
}

fn join_one(server: &mut AuthoritativeServer, name: &str) -> Welcome {
    server
        .join(Join {
            client: ClientId::NONE,
            name: name.to_owned(),
        })
        .expect("join succeeds")
}

fn input(welcome: &Welcome, seq: u64, velocity: [i64; 3]) -> Input {
    Input {
        client: welcome.client,
        session: welcome.session,
        seq,
        velocity_mm_s: velocity,
        action: Action::None,
    }
}

fn body_of(server: &AuthoritativeServer, welcome: &Welcome) -> Body {
    *server
        .world()
        .zone(server.config().zone.get())
        .and_then(|zone| zone.body(welcome.body))
        .expect("player body exists in the authoritative world")
}

fn roster_player(client: u64, body: u64, x: i64) -> PlayerSnapshot {
    PlayerSnapshot {
        client: ClientId::new(client),
        body,
        center_mm: [x, 0, 0],
        velocity_mm_s: [0, 0, 0],
        last_seq: 0,
        connected: true,
    }
}

fn rep_snapshot(
    client: u64,
    session: u64,
    tick: u64,
    seq: u64,
    players: Vec<PlayerSnapshot>,
) -> Snapshot {
    Snapshot {
        client: ClientId::new(client),
        session: SessionToken::new(session),
        tick,
        snapshot_seq: seq,
        players,
    }
}

#[test]
fn join_allocates_fresh_ids_tokens_and_real_bodies() {
    let mut s = server();
    assert_eq!(s.client_count(), 0);
    assert_eq!(s.current_tick(), 0);
    assert_eq!(s.world().body_count(), 0);

    let w1 = join_one(&mut s, "alice");
    let w2 = join_one(&mut s, "bob");
    assert_eq!(w1.client, ClientId::new(1));
    assert_eq!(w2.client, ClientId::new(2));
    assert_eq!(w1.session, SessionToken::new(1));
    assert_eq!(w2.session, SessionToken::new(2));
    assert_ne!(w1.body, w2.body);
    assert_eq!(w1.tick, 0);
    assert_eq!(w1.tick, s.current_tick());
    assert_eq!(s.client_count(), 2);
    assert_eq!(s.clients().collect::<Vec<_>>(), vec![w1.client, w2.client]);
    assert_eq!(s.player_name(w1.client), Some("alice"));
    assert_eq!(s.body_of(w2.client), Some(w2.body));

    // Real bodies exist at server-chosen spawn positions.
    let b1 = body_of(&s, &w1);
    let b2 = body_of(&s, &w2);
    assert_eq!(b1.id, w1.body);
    assert_eq!(b2.id, w2.body);
    assert_eq!(b1.center_mm, [0, 1_000, 0]);
    assert_eq!(b2.center_mm, [2_000, 1_000, 0]);
    assert_eq!(b1.half_mm, [200, 500, 200]);
    assert_eq!(b1.velocity_mm_s, [0, 0, 0]);
    assert_eq!(b2.velocity_mm_s, [0, 0, 0]);
    assert_eq!(s.world().zone(7).unwrap().bodies().len(), 2);

    // Duplicate / client-chosen join ids are rejected and consume nothing.
    let duplicate = s
        .join(Join {
            client: w1.client,
            name: "clone".to_owned(),
        })
        .unwrap_err();
    assert_eq!(duplicate, ServerError::DuplicateClientId(w1.client));
    assert_eq!(duplicate.reject_code(), RejectCode::DuplicateClientId);
    let unassigned = s
        .join(Join {
            client: ClientId::new(99),
            name: String::new(),
        })
        .unwrap_err();
    assert_eq!(
        unassigned,
        ServerError::ClientIdNotServerAssigned(ClientId::new(99))
    );
    assert_eq!(s.client_count(), 2);
    assert_eq!(s.world().body_count(), 2);

    // Overlong names are rejected and consume nothing.
    let long_name = "x".repeat(MAX_NAME_BYTES + 1);
    let too_long = s
        .join(Join {
            client: ClientId::NONE,
            name: long_name,
        })
        .unwrap_err();
    assert_eq!(
        too_long,
        ServerError::NameTooLong {
            len: MAX_NAME_BYTES + 1,
            limit: MAX_NAME_BYTES,
        }
    );

    // Failed joins did not consume id or token: the next joins are 3 and 4.
    let w3 = join_one(&mut s, "carol");
    let w4 = join_one(&mut s, "dave");
    assert_eq!(w3.client, ClientId::new(3));
    assert_eq!(w3.session, SessionToken::new(3));
    assert_eq!(w4.client, ClientId::new(4));
    assert_eq!(w4.session, SessionToken::new(4));
    assert_eq!(s.client_count(), 4);
    assert_eq!(s.world().body_count(), 4);

    // Full server rejects further joins without spawning anything.
    let full = s
        .join(Join {
            client: ClientId::NONE,
            name: "eve".to_owned(),
        })
        .unwrap_err();
    assert_eq!(full, ServerError::ServerFull);
    assert_eq!(full.reject_code(), RejectCode::ServerFull);
    assert_eq!(s.client_count(), 4);
    assert_eq!(s.world().body_count(), 4);
}

#[test]
fn leave_despawns_and_ids_are_never_reused() {
    let mut s = server();
    let w1 = join_one(&mut s, "a");
    let w2 = join_one(&mut s, "b");

    // Wrong session token changes nothing.
    assert_eq!(
        s.leave(w1.client, w2.session).unwrap_err(),
        ServerError::BadSession { client: w1.client }
    );
    assert_eq!(s.client_count(), 2);
    assert!(s.world().zone(7).unwrap().body(w1.body).is_some());

    // Correct leave removes the session and despawns the body.
    let info = s.leave(w1.client, w1.session).unwrap();
    assert_eq!(
        info,
        LeaveInfo {
            client: w1.client,
            body: w1.body,
            despawned: true,
        }
    );
    assert_eq!(s.client_count(), 1);
    assert!(s.world().zone(7).unwrap().body(w1.body).is_none());
    assert_eq!(s.body_of(w1.client), None);

    // A left client is unknown to every later operation.
    assert_eq!(
        s.leave(w1.client, w1.session).unwrap_err(),
        ServerError::UnknownClient(w1.client)
    );
    assert_eq!(
        s.submit_command(input(&w1, 1, [1, 0, 0])).unwrap_err(),
        ServerError::UnknownClient(w1.client)
    );
    assert_eq!(
        s.ack_snapshot(Ack {
            client: w1.client,
            session: w1.session,
            tick: 0,
        })
        .unwrap_err(),
        ServerError::UnknownClient(w1.client)
    );
    assert_eq!(
        s.snapshot_for(w1.client).unwrap_err(),
        ServerError::UnknownClient(w1.client)
    );

    // A new join gets a fresh client id, token and body; nothing is reused.
    let w3 = join_one(&mut s, "c");
    assert_eq!(w3.client, ClientId::new(3));
    assert_eq!(w3.session, SessionToken::new(3));
    assert_ne!(w3.body, w1.body);
    assert_ne!(w3.body, w2.body);
    assert_eq!(s.client_count(), 2);

    // The retired id stays retired.
    assert_eq!(
        s.join(Join {
            client: w1.client,
            name: "a".to_owned(),
        })
        .unwrap_err(),
        ServerError::DuplicateClientId(w1.client)
    );
    assert_eq!(s.client_count(), 2);
}

#[test]
fn disconnect_action_and_leave_message_remove_sessions() {
    let mut s = server();
    let w1 = join_one(&mut s, "a");
    let w2 = join_one(&mut s, "b");

    // A disconnect with a stale sequence is refused and keeps the session.
    let stale_disconnect = Input {
        client: w2.client,
        session: w2.session,
        seq: 0,
        velocity_mm_s: [0, 0, 0],
        action: Action::Disconnect,
    };
    assert_eq!(
        s.submit_command(stale_disconnect).unwrap_err(),
        ServerError::StaleSequence {
            client: w2.client,
            seq: 0,
            last_accepted: 0,
        }
    );
    assert_eq!(s.client_count(), 2);

    // A valid disconnect removes the session and despawns the body; the carried
    // velocity is never queued.
    let disconnect = Input {
        client: w2.client,
        session: w2.session,
        seq: 1,
        velocity_mm_s: [500, 0, 0],
        action: Action::Disconnect,
    };
    assert_eq!(
        s.submit_command(disconnect).unwrap(),
        SubmitOutcome::Disconnected {
            body: w2.body,
            despawned: true,
        }
    );
    assert_eq!(s.client_count(), 1);
    assert!(s.world().zone(7).unwrap().body(w2.body).is_none());
    let report = s.tick().unwrap();
    assert!(report.acks.is_empty());
    assert!(report.superseded_commands == 0);

    // Leave through handle_message removes the session silently.
    let replies = s.handle_message(Message::Leave(Leave {
        client: w1.client,
        session: w1.session,
    }));
    assert!(replies.is_empty());
    assert_eq!(s.client_count(), 0);
    assert!(s.world().zone(7).unwrap().body(w1.body).is_none());

    // Leaving twice is rejected.
    let replies = s.handle_message(Message::Leave(Leave {
        client: w1.client,
        session: w1.session,
    }));
    match &replies[..] {
        [Message::Reject(reject)] => {
            assert_eq!(reject.code, RejectCode::UnknownClient);
            assert_eq!(reject.client, w1.client);
            assert_eq!(reject.session, w1.session);
            assert_eq!(reject.detail, RejectCode::UnknownClient.message());
        }
        other => panic!("expected Reject, got {other:?}"),
    }
}

#[test]
fn input_validation_rejects_bad_session_sequences_and_queue_overflow() {
    let mut s = server(); // seq_window = 8, max_pending_per_client = 4
    let w = join_one(&mut s, "a");

    // Unknown client.
    let unknown = Input {
        client: ClientId::new(42),
        session: w.session,
        seq: 1,
        velocity_mm_s: [0, 0, 0],
        action: Action::None,
    };
    assert_eq!(
        s.submit_command(unknown).unwrap_err(),
        ServerError::UnknownClient(ClientId::new(42))
    );

    // Wrong session token.
    let bad_session = Input {
        client: w.client,
        session: SessionToken::new(99),
        seq: 1,
        velocity_mm_s: [0, 0, 0],
        action: Action::None,
    };
    assert_eq!(
        s.submit_command(bad_session).unwrap_err(),
        ServerError::BadSession { client: w.client }
    );

    // Sequence zero is stale (the first accepted sequence is 1).
    assert_eq!(
        s.submit_command(input(&w, 0, [1, 0, 0])).unwrap_err(),
        ServerError::StaleSequence {
            client: w.client,
            seq: 0,
            last_accepted: 0,
        }
    );

    // Outside the window: 9 is more than 8 ahead of 0.
    assert_eq!(
        s.submit_command(input(&w, 9, [1, 0, 0])).unwrap_err(),
        ServerError::SequenceTooFarAhead {
            client: w.client,
            seq: 9,
            last_accepted: 0,
            window: 8,
        }
    );

    // Gaps are allowed inside the window: seq 8 is exactly at the edge.
    assert_eq!(
        s.submit_command(input(&w, 8, [10, 20, 30])).unwrap(),
        SubmitOutcome::Queued {
            seq: 8,
            velocity_mm_s: [10, 20, 30],
            clamped: false,
        }
    );

    // Duplicate and older sequences are stale.
    assert_eq!(
        s.submit_command(input(&w, 8, [20, 0, 0])).unwrap_err(),
        ServerError::StaleSequence {
            client: w.client,
            seq: 8,
            last_accepted: 8,
        }
    );
    assert_eq!(
        s.submit_command(input(&w, 3, [20, 0, 0])).unwrap_err(),
        ServerError::StaleSequence {
            client: w.client,
            seq: 3,
            last_accepted: 8,
        }
    );
    assert_eq!(
        s.submit_command(input(&w, 17, [0, 0, 0])).unwrap_err(),
        ServerError::SequenceTooFarAhead {
            client: w.client,
            seq: 17,
            last_accepted: 8,
            window: 8,
        }
    );

    // Fill the four-entry pending queue (seq 8 already queued).
    for seq in 9..=11 {
        assert_eq!(
            s.submit_command(input(&w, seq, [1, 0, 0])).unwrap(),
            SubmitOutcome::Queued {
                seq,
                velocity_mm_s: [1, 0, 0],
                clamped: false,
            }
        );
    }
    // Queue is full; the rejection does not consume seq 12.
    assert_eq!(
        s.submit_command(input(&w, 12, [1, 0, 0])).unwrap_err(),
        ServerError::QueueFull { client: w.client }
    );

    // Tick drains the queue: only the newest command (seq 11) applies, the three
    // older queued commands are counted as superseded.
    let report = s.tick().unwrap();
    assert_eq!(report.acks.len(), 1);
    assert_eq!(report.acks[0].client, w.client);
    assert_eq!(report.acks[0].processed_seq, 11);
    assert_eq!(report.acks[0].tick, 1);
    assert_eq!(report.superseded_commands, 3);
    assert_eq!(report.dropped_commands, 0);
    assert_eq!(s.last_processed_seq(w.client), Some(11));
    assert_eq!(body_of(&s, &w).velocity_mm_s, [1, 0, 0]);

    // Because the QueueFull rejection consumed no sequence, seq 12 works now.
    assert_eq!(
        s.submit_command(input(&w, 12, [5, 0, 0])).unwrap(),
        SubmitOutcome::Queued {
            seq: 12,
            velocity_mm_s: [5, 0, 0],
            clamped: false,
        }
    );
    let report = s.tick().unwrap();
    assert_eq!(report.acks.len(), 1);
    assert_eq!(report.acks[0].processed_seq, 12);
}

#[test]
fn velocity_is_clamped_per_axis_and_reported() {
    let mut s = server(); // max_speed_mm_s = 1000
    let w1 = join_one(&mut s, "a");

    let outcome = s
        .submit_command(input(&w1, 1, [i64::MAX, i64::MIN, 1_000]))
        .unwrap();
    assert_eq!(
        outcome,
        SubmitOutcome::Queued {
            seq: 1,
            velocity_mm_s: [1_000, -1_000, 1_000],
            clamped: true,
        }
    );
    let report = s.tick().unwrap();
    assert_eq!(report.acks.len(), 1);
    let ack = &report.acks[0];
    assert_eq!(ack.processed_seq, 1);
    assert_eq!(ack.tick, 1);
    assert!(ack.clamped);
    assert_eq!(ack.velocity_mm_s, [1_000, -1_000, 1_000]);
    let body = body_of(&s, &w1);
    assert_eq!(body.velocity_mm_s, [1_000, -1_000, 1_000]);
    // The clamped velocity moved the body by one fixed step, not by i64::MAX.
    assert!(body.center_mm[0] > 0 && body.center_mm[0] < 100);
    assert!(body.center_mm[1] < 1_000 && body.center_mm[1] > 900);

    // Values inside the cap are not clamped or altered.
    let w2 = join_one(&mut s, "b");
    assert_eq!(
        s.submit_command(input(&w2, 1, [-1_000, 0, 999])).unwrap(),
        SubmitOutcome::Queued {
            seq: 1,
            velocity_mm_s: [-1_000, 0, 999],
            clamped: false,
        }
    );
}

#[test]
fn idle_players_are_zeroed_by_default_and_hold_keeps_velocity() {
    let mut s = server();
    let w = join_one(&mut s, "a");
    let before = body_of(&s, &w).center_mm;

    s.submit_command(input(&w, 1, [600, 0, 0])).unwrap();
    let r1 = s.tick().unwrap();
    assert_eq!(r1.tick, 1);
    assert_eq!(r1.acks.len(), 1);
    let after1 = body_of(&s, &w);
    assert_eq!(after1.velocity_mm_s, [600, 0, 0]);
    assert!(
        after1.center_mm[0] > before[0],
        "applied input moves the body"
    );
    assert_eq!(after1.center_mm[1], before[1]);
    assert_eq!(after1.center_mm[2], before[2]);

    // No new command next tick: default Zero policy zeroes velocity, body stops.
    let r2 = s.tick().unwrap();
    assert_eq!(r2.tick, 2);
    assert!(r2.acks.is_empty());
    let after2 = body_of(&s, &w);
    assert_eq!(after2.velocity_mm_s, [0, 0, 0]);
    assert_eq!(after2.center_mm, after1.center_mm);

    // A stale duplicate input does not revive anything either.
    assert_eq!(
        s.submit_command(input(&w, 1, [600, 0, 0])).unwrap_err(),
        ServerError::StaleSequence {
            client: w.client,
            seq: 1,
            last_accepted: 1,
        }
    );
    let after3 = s.tick().unwrap();
    assert!(after3.acks.is_empty());
    assert_eq!(body_of(&s, &w).center_mm, after1.center_mm);

    // Hold policy keeps the solver's last velocity.
    let mut hold_config = config();
    hold_config.idle_policy = IdlePolicy::Hold;
    hold_config.max_clients = 1;
    let mut hold = AuthoritativeServer::new(hold_config).unwrap();
    let wh = join_one(&mut hold, "h");
    hold.submit_command(input(&wh, 1, [600, 0, 0])).unwrap();
    hold.tick().unwrap();
    let pos1 = body_of(&hold, &wh).center_mm;
    let r = hold.tick().unwrap();
    assert!(r.acks.is_empty());
    let held = body_of(&hold, &wh);
    assert_eq!(held.velocity_mm_s, [600, 0, 0]);
    assert!(held.center_mm[0] > pos1[0]);
}

#[test]
fn commands_apply_once_per_client_in_ascending_order_and_tick_matches_world() {
    let mut s = server();
    let w1 = join_one(&mut s, "a");
    let w2 = join_one(&mut s, "b");
    let w3 = join_one(&mut s, "c");

    // Submit out of order and twice for client 1.
    s.submit_command(input(&w3, 1, [300, 0, 0])).unwrap();
    s.submit_command(input(&w1, 1, [50, 0, 0])).unwrap();
    s.submit_command(input(&w1, 2, [100, 0, 0])).unwrap();
    s.submit_command(input(&w2, 1, [200, 0, 0])).unwrap();

    let report = s.tick().unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(s.current_tick(), 1);
    assert_eq!(s.world().ticks(), 1);
    assert_eq!(report.stats.ticks, 1);
    assert_eq!(report.superseded_commands, 1);
    assert_eq!(report.dropped_commands, 0);

    // Ascending client id order, one command per client, latest sequence.
    let clients: Vec<ClientId> = report.acks.iter().map(|ack| ack.client).collect();
    assert_eq!(clients, vec![w1.client, w2.client, w3.client]);
    let seqs: Vec<u64> = report.acks.iter().map(|ack| ack.processed_seq).collect();
    assert_eq!(seqs, vec![2, 1, 1]);
    for (ack, welcome) in report.acks.iter().zip([&w1, &w2, &w3]) {
        assert_eq!(ack.session, welcome.session);
        assert_eq!(ack.tick, 1);
        assert!(!ack.clamped);
    }

    let b1 = body_of(&s, &w1);
    let b2 = body_of(&s, &w2);
    let b3 = body_of(&s, &w3);
    assert_eq!(b1.velocity_mm_s, [100, 0, 0]);
    assert_eq!(b2.velocity_mm_s, [200, 0, 0]);
    assert_eq!(b3.velocity_mm_s, [300, 0, 0]);
    assert!(b1.center_mm[0] > 0 && b1.center_mm[0] < 100);
    assert!(b2.center_mm[0] > 2_000 && b2.center_mm[0] < 2_100);
    assert!(b3.center_mm[0] > 4_000 && b3.center_mm[0] < 4_100);
    assert_eq!(s.last_processed_seq(w1.client), Some(2));

    // Next tick without commands: strictly monotonic tick, idle zero.
    let r2 = s.tick().unwrap();
    assert_eq!(r2.tick, 2);
    assert_eq!(s.current_tick(), 2);
    assert_eq!(s.world().ticks(), 2);
    assert!(r2.acks.is_empty());
    assert_eq!(body_of(&s, &w1).velocity_mm_s, [0, 0, 0]);
    assert_eq!(body_of(&s, &w2).velocity_mm_s, [0, 0, 0]);
    assert_eq!(body_of(&s, &w3).velocity_mm_s, [0, 0, 0]);

    // A command submitted after tick 2 applies at tick 3.
    s.submit_command(input(&w2, 2, [-50, 0, 0])).unwrap();
    let r3 = s.tick().unwrap();
    assert_eq!(r3.tick, 3);
    assert_eq!(r3.acks.len(), 1);
    assert_eq!(r3.acks[0].client, w2.client);
    assert_eq!(r3.acks[0].processed_seq, 2);
    assert_eq!(r3.acks[0].tick, 3);
    assert_eq!(body_of(&s, &w2).velocity_mm_s, [-50, 0, 0]);
    assert_eq!(body_of(&s, &w1).velocity_mm_s, [0, 0, 0]);
}

#[test]
fn per_tick_budget_drops_higher_client_ids_deterministically() {
    let mut cfg = config();
    cfg.max_commands_per_tick = 2;
    cfg.max_clients = 4;
    let mut s = AuthoritativeServer::new(cfg).unwrap();
    let w1 = join_one(&mut s, "a");
    let w2 = join_one(&mut s, "b");
    let w3 = join_one(&mut s, "c");
    for (welcome, speed) in [(&w1, 100), (&w2, 200), (&w3, 300)] {
        s.submit_command(input(welcome, 1, [speed, 0, 0])).unwrap();
    }

    let report = s.tick().unwrap();
    assert_eq!(report.acks.len(), 2);
    assert_eq!(
        report.acks.iter().map(|ack| ack.client).collect::<Vec<_>>(),
        vec![w1.client, w2.client]
    );
    assert_eq!(report.dropped_commands, 1);
    assert!(report.superseded_commands == 0);
    assert_eq!(s.last_processed_seq(w3.client), Some(0));
    // The dropped client follows the idle policy (zero) for that tick.
    let b3 = body_of(&s, &w3);
    assert_eq!(b3.velocity_mm_s, [0, 0, 0]);
    assert_eq!(b3.center_mm, [4_000, 1_000, 0]);

    // The dropped command did not linger into the next tick.
    let r2 = s.tick().unwrap();
    assert!(r2.acks.is_empty());
    assert_eq!(s.last_processed_seq(w3.client), Some(0));
    assert_eq!(body_of(&s, &w3).center_mm, [4_000, 1_000, 0]);

    // A fresh sequence for client 3 is accepted and applied.
    s.submit_command(input(&w3, 2, [300, 0, 0])).unwrap();
    let r3 = s.tick().unwrap();
    assert_eq!(r3.tick, 3);
    assert_eq!(r3.acks.len(), 1);
    assert_eq!(r3.acks[0].client, w3.client);
    assert_eq!(r3.acks[0].processed_seq, 2);
    assert_eq!(body_of(&s, &w3).velocity_mm_s, [300, 0, 0]);
}

#[test]
fn snapshot_reflects_authoritative_body_state_and_sequences() {
    let mut s = server();
    let w1 = join_one(&mut s, "a");
    let w2 = join_one(&mut s, "b");
    s.submit_command(input(&w1, 1, [600, 0, 0])).unwrap();
    let report = s.tick().unwrap();
    assert_eq!(report.tick, 1);

    let snapshot = s.snapshot_for(w2.client).unwrap();
    assert_eq!(snapshot.client, w2.client);
    assert_eq!(snapshot.session, w2.session);
    assert_eq!(snapshot.tick, 1);
    assert_eq!(snapshot.snapshot_seq, 1);
    assert_eq!(snapshot.players.len(), 2);
    assert_eq!(
        snapshot
            .players
            .iter()
            .map(|player| player.client)
            .collect::<Vec<_>>(),
        vec![w1.client, w2.client]
    );

    // Player state is exactly the live world body state after the tick.
    let b1 = body_of(&s, &w1);
    let b2 = body_of(&s, &w2);
    let p1 = &snapshot.players[0];
    let p2 = &snapshot.players[1];
    assert_eq!(p1.client, w1.client);
    assert_eq!(p1.body, w1.body);
    assert_eq!(p1.center_mm, b1.center_mm);
    assert_eq!(p1.velocity_mm_s, b1.velocity_mm_s);
    assert_eq!(p1.velocity_mm_s, [600, 0, 0]);
    assert_eq!(p1.last_seq, 1);
    assert!(p1.connected);
    assert!(p1.center_mm[0] > 0);
    assert_eq!(p2.client, w2.client);
    assert_eq!(p2.body, w2.body);
    assert_eq!(p2.center_mm, b2.center_mm);
    assert_eq!(p2.velocity_mm_s, [0, 0, 0]);
    assert_eq!(p2.last_seq, 0);
    assert!(p2.connected);

    // A second snapshot consumes the next sequence while still describing the
    // same tick.
    let snap2 = s.snapshot_for(w1.client).unwrap();
    assert_eq!(snap2.snapshot_seq, 2);
    assert_eq!(snap2.tick, 1);
    assert_eq!(snap2.client, w1.client);
    assert_eq!(snap2.session, w1.session);

    // snapshots() yields one full snapshot per client, in client id order.
    let all = s.snapshots().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].0, w1.client);
    assert_eq!(all[0].1.client, w1.client);
    assert_eq!(all[0].1.session, w1.session);
    assert_eq!(all[0].1.snapshot_seq, 3);
    assert_eq!(all[1].0, w2.client);
    assert_eq!(all[1].1.client, w2.client);
    assert_eq!(all[1].1.session, w2.session);
    assert_eq!(all[1].1.snapshot_seq, 4);
    assert_eq!(all[0].1.tick, 1);
    assert_eq!(all[1].1.tick, 1);

    // Encoded size matches the advertised helper and decodes cleanly.
    for (_, snapshot) in &all {
        let frame = encode(&Message::Snapshot(snapshot.clone()));
        assert_eq!(frame.len(), snapshot_frame_len(2));
        assert_eq!(
            decode(&frame, &Limits::default()).unwrap(),
            Message::Snapshot(snapshot.clone())
        );
    }
}

#[test]
fn ack_rules_are_monotonic_and_bounded() {
    let mut s = server();
    let w = join_one(&mut s, "a");

    // No snapshot built yet: nothing can be acknowledged, even tick 0.
    assert_eq!(
        s.ack_snapshot(Ack {
            client: w.client,
            session: w.session,
            tick: 0,
        })
        .unwrap_err(),
        ServerError::NoSnapshotSent {
            client: w.client,
            tick: 0,
        }
    );
    assert_eq!(
        s.ack_snapshot(Ack {
            client: ClientId::new(9),
            session: w.session,
            tick: 0,
        })
        .unwrap_err(),
        ServerError::UnknownClient(ClientId::new(9))
    );
    assert_eq!(
        s.ack_snapshot(Ack {
            client: w.client,
            session: SessionToken::new(9),
            tick: 0,
        })
        .unwrap_err(),
        ServerError::BadSession { client: w.client }
    );
    assert_eq!(s.acked_tick(w.client), None);

    // Snapshot at tick 0 can be acknowledged, and re-acking is idempotent.
    let snap0 = s.snapshot_for(w.client).unwrap();
    assert_eq!(snap0.tick, 0);
    s.ack_snapshot(Ack {
        client: w.client,
        session: w.session,
        tick: 0,
    })
    .unwrap();
    assert_eq!(s.acked_tick(w.client), Some(0));
    s.ack_snapshot(Ack {
        client: w.client,
        session: w.session,
        tick: 0,
    })
    .unwrap();
    assert_eq!(s.acked_tick(w.client), Some(0));

    // Advance two ticks without building snapshots: tick 2 is still "future"
    // for this client because no snapshot at that tick was sent.
    s.tick().unwrap();
    s.tick().unwrap();
    assert_eq!(
        s.ack_snapshot(Ack {
            client: w.client,
            session: w.session,
            tick: 2,
        })
        .unwrap_err(),
        ServerError::AckFuture {
            client: w.client,
            tick: 2,
            max_allowed: 0,
        }
    );
    assert_eq!(s.acked_tick(w.client), Some(0));

    let snap2 = s.snapshot_for(w.client).unwrap();
    assert_eq!(snap2.tick, 2);
    s.ack_snapshot(Ack {
        client: w.client,
        session: w.session,
        tick: 2,
    })
    .unwrap();
    assert_eq!(s.acked_tick(w.client), Some(2));

    // Regression is rejected and never lowers the stored tick.
    let regressed = s
        .ack_snapshot(Ack {
            client: w.client,
            session: w.session,
            tick: 1,
        })
        .unwrap_err();
    assert_eq!(
        regressed,
        ServerError::AckRegressed {
            client: w.client,
            tick: 1,
            last_acked: 2,
        }
    );
    assert_eq!(regressed.reject_code(), RejectCode::AckRegressed);
    assert_eq!(s.acked_tick(w.client), Some(2));

    // Tick 3 was never sent as a snapshot, and is beyond the authority tick.
    let future = s
        .ack_snapshot(Ack {
            client: w.client,
            session: w.session,
            tick: 3,
        })
        .unwrap_err();
    assert_eq!(
        future,
        ServerError::AckFuture {
            client: w.client,
            tick: 3,
            max_allowed: 2,
        }
    );
    assert_eq!(future.reject_code(), RejectCode::AckFuture);
    assert_eq!(
        ServerError::NoSnapshotSent {
            client: w.client,
            tick: 0,
        }
        .reject_code(),
        RejectCode::AckFuture
    );
    assert_eq!(s.acked_tick(w.client), Some(2));
}

#[test]
fn handle_message_protocol_flow_including_rejects() {
    let mut s = server();
    assert!(s
        .handle_message(Message::Hello(Hello {
            name: "alice".to_owned(),
        }))
        .is_empty());

    let long_name = "n".repeat(MAX_NAME_BYTES + 1);
    let replies = s.handle_message(Message::Hello(Hello { name: long_name }));
    match &replies[..] {
        [Message::Reject(reject)] => {
            assert_eq!(reject.code, RejectCode::NameTooLong);
            assert_eq!(reject.client, ClientId::NONE);
            assert_eq!(reject.session, SessionToken::NONE);
            assert_eq!(reject.detail, RejectCode::NameTooLong.message());
        }
        other => panic!("expected Reject, got {other:?}"),
    }

    // Join via handle_message → Welcome followed by a full Snapshot.
    let replies = s.handle_message(Message::Join(Join {
        client: ClientId::NONE,
        name: "alice".to_owned(),
    }));
    assert_eq!(replies.len(), 2);
    let welcome = match &replies[0] {
        Message::Welcome(welcome) => welcome.clone(),
        other => panic!("expected Welcome, got {other:?}"),
    };
    let snapshot = match &replies[1] {
        Message::Snapshot(snapshot) => snapshot.clone(),
        other => panic!("expected Snapshot, got {other:?}"),
    };
    assert_eq!(welcome.tick, 0);
    assert_eq!(snapshot.tick, 0);
    assert_eq!(snapshot.client, welcome.client);
    assert_eq!(snapshot.session, welcome.session);
    assert_eq!(snapshot.snapshot_seq, 1);
    assert_eq!(snapshot.players.len(), 1);
    assert_eq!(snapshot.players[0].client, welcome.client);
    assert_eq!(snapshot.players[0].body, welcome.body);
    assert!(snapshot.players[0].connected);

    // Input is silent; tick produces the CommandAck; ack is accepted silently.
    assert!(s
        .handle_message(Message::Input(input(&welcome, 1, [500, 0, 0])))
        .is_empty());
    let report = s.tick().unwrap();
    assert_eq!(report.acks.len(), 1);
    assert_eq!(report.acks[0].processed_seq, 1);
    assert!(s
        .handle_message(Message::Ack(Ack {
            client: welcome.client,
            session: welcome.session,
            tick: 0,
        }))
        .is_empty());
    assert_eq!(s.acked_tick(welcome.client), Some(0));

    // Wrong-session input → Reject carrying the message's client and session.
    let bad_session = SessionToken::new(77);
    let replies = s.handle_message(Message::Input(Input {
        client: welcome.client,
        session: bad_session,
        seq: 2,
        velocity_mm_s: [0, 0, 0],
        action: Action::None,
    }));
    match &replies[..] {
        [Message::Reject(reject)] => {
            assert_eq!(reject.code, RejectCode::BadSession);
            assert_eq!(reject.client, welcome.client);
            assert_eq!(reject.session, bad_session);
            assert_eq!(reject.detail, RejectCode::BadSession.message());
        }
        other => panic!("expected Reject, got {other:?}"),
    }
    // The rejected input neither changed the ack nor queued anything.
    assert_eq!(s.acked_tick(welcome.client), Some(0));
    let next = s.tick().unwrap();
    assert!(next.acks.is_empty());

    // Ack for a future tick is rejected through handle_message.
    let replies = s.handle_message(Message::Ack(Ack {
        client: welcome.client,
        session: welcome.session,
        tick: 5,
    }));
    match &replies[..] {
        [Message::Reject(reject)] => assert_eq!(reject.code, RejectCode::AckFuture),
        other => panic!("expected Reject, got {other:?}"),
    }
    // Re-acking tick 0 is still accepted (not a regression).
    assert!(s
        .handle_message(Message::Ack(Ack {
            client: welcome.client,
            session: welcome.session,
            tick: 0,
        }))
        .is_empty());

    // Server-to-client message types sent to the server are refused.
    let replies = s.handle_message(Message::Snapshot(Snapshot {
        client: welcome.client,
        session: welcome.session,
        tick: 0,
        snapshot_seq: 99,
        players: Vec::new(),
    }));
    match &replies[..] {
        [Message::Reject(reject)] => {
            assert_eq!(reject.code, RejectCode::UnexpectedMessage);
            assert_eq!(reject.client, welcome.client);
            assert_eq!(reject.session, welcome.session);
        }
        other => panic!("expected Reject, got {other:?}"),
    }

    // Duplicate join id through handle_message.
    let replies = s.handle_message(Message::Join(Join {
        client: welcome.client,
        name: "clone".to_owned(),
    }));
    match &replies[..] {
        [Message::Reject(reject)] => {
            assert_eq!(reject.code, RejectCode::DuplicateClientId);
            assert_eq!(reject.client, welcome.client);
            assert_eq!(reject.session, SessionToken::NONE);
        }
        other => panic!("expected Reject, got {other:?}"),
    }

    // Unknown client through handle_message.
    let replies = s.handle_message(Message::Input(Input {
        client: ClientId::new(50),
        session: welcome.session,
        seq: 1,
        velocity_mm_s: [0, 0, 0],
        action: Action::None,
    }));
    match &replies[..] {
        [Message::Reject(reject)] => {
            assert_eq!(reject.code, RejectCode::UnknownClient);
            assert_eq!(reject.client, ClientId::new(50));
        }
        other => panic!("expected Reject, got {other:?}"),
    }

    // A stale sequence through handle_message.
    let replies = s.handle_message(Message::Input(input(&welcome, 1, [10, 0, 0])));
    match &replies[..] {
        [Message::Reject(reject)] => {
            assert_eq!(reject.code, RejectCode::StaleSequence);
            assert_eq!(reject.client, welcome.client);
            assert_eq!(reject.session, welcome.session);
        }
        other => panic!("expected Reject, got {other:?}"),
    }
}

#[test]
fn clients_cannot_drive_other_bodies_or_inject_world_state() {
    let mut s = server();
    let w1 = join_one(&mut s, "a");
    let w2 = join_one(&mut s, "b");
    let b1_before = body_of(&s, &w1);
    let b2_before = body_of(&s, &w2);

    // Client 1 names client 2 but presents its own session token: rejected.
    let forged = Input {
        client: w2.client,
        session: w1.session,
        seq: 1,
        velocity_mm_s: [900, 900, 900],
        action: Action::None,
    };
    assert_eq!(
        s.submit_command(forged).unwrap_err(),
        ServerError::BadSession { client: w2.client }
    );

    // Server-to-client messages injected into the authority are refused.
    let injections = vec![
        Message::Welcome(w2.clone()),
        Message::Snapshot(rep_snapshot(
            2,
            2,
            0,
            1,
            vec![roster_player(2, w2.body, 123_456)],
        )),
        Message::CommandAck(trit_link::CommandAck {
            client: w2.client,
            session: w2.session,
            tick: 0,
            processed_seq: 77,
            velocity_mm_s: [900, 900, 900],
            clamped: false,
        }),
        Message::Reject(trit_link::Reject {
            code: RejectCode::ServerFull,
            client: w2.client,
            session: w2.session,
            detail: "fake".to_owned(),
        }),
    ];
    for injected in injections {
        let replies = s.handle_message(injected);
        match &replies[..] {
            [Message::Reject(reject)] => {
                assert_eq!(reject.code, RejectCode::UnexpectedMessage);
            }
            other => panic!("expected UnexpectedMessage Reject, got {other:?}"),
        }
    }

    // No state changed: tick, sessions, bodies, sequences and centres.
    assert_eq!(s.current_tick(), 0);
    assert_eq!(s.client_count(), 2);
    assert_eq!(s.last_processed_seq(w1.client), Some(0));
    assert_eq!(s.last_processed_seq(w2.client), Some(0));
    assert_eq!(body_of(&s, &w1), b1_before);
    assert_eq!(body_of(&s, &w2), b2_before);

    // A legitimate input from client 1 only moves client 1's body.
    assert!(s
        .handle_message(Message::Input(input(&w1, 1, [300, 0, 0])))
        .is_empty());
    let report = s.tick().unwrap();
    assert_eq!(report.acks.len(), 1);
    assert_eq!(report.acks[0].client, w1.client);
    let b1_after = body_of(&s, &w1);
    let b2_after = body_of(&s, &w2);
    assert_eq!(b2_after.velocity_mm_s, [0, 0, 0]);
    assert_eq!(b2_after.center_mm, b2_before.center_mm);
    assert_eq!(b1_after.velocity_mm_s, [300, 0, 0]);
    assert!(b1_after.center_mm[0] > b1_before.center_mm[0]);
}

#[test]
fn reconnect_after_leave_gets_fresh_identity_and_full_snapshot() {
    let mut s = server();

    // Client A joins through handle_message and moves for one tick.
    let replies = s.handle_message(Message::Join(Join {
        client: ClientId::NONE,
        name: "a".to_owned(),
    }));
    let wa = match &replies[0] {
        Message::Welcome(welcome) => welcome.clone(),
        other => panic!("expected Welcome, got {other:?}"),
    };
    s.handle_message(Message::Input(input(&wa, 1, [600, 0, 0])));
    s.tick().unwrap();

    // Client B joins: Welcome + full Snapshot with A and B.
    let replies = s.handle_message(Message::Join(Join {
        client: ClientId::NONE,
        name: "b".to_owned(),
    }));
    let wb = match &replies[0] {
        Message::Welcome(welcome) => welcome.clone(),
        other => panic!("expected Welcome, got {other:?}"),
    };
    let sb = match &replies[1] {
        Message::Snapshot(snapshot) => snapshot.clone(),
        other => panic!("expected Snapshot, got {other:?}"),
    };
    assert_eq!(wb.tick, 1);
    assert_eq!(sb.tick, 1);
    assert_eq!(sb.client, wb.client);
    assert_eq!(sb.session, wb.session);
    assert_eq!(sb.players.len(), 2);
    assert_eq!(sb.players[0].client, wa.client);
    assert_eq!(sb.players[0].last_seq, 1);
    assert_eq!(sb.players[1].client, wb.client);
    assert_eq!(sb.players[1].body, wb.body);

    // B leaves; A stays connected.
    assert!(s
        .handle_message(Message::Leave(Leave {
            client: wb.client,
            session: wb.session,
        }))
        .is_empty());
    assert_eq!(s.client_count(), 1);

    // B reconnects: new client id, token and body, plus a full snapshot.
    let replies = s.handle_message(Message::Join(Join {
        client: ClientId::NONE,
        name: "b".to_owned(),
    }));
    let wc = match &replies[0] {
        Message::Welcome(welcome) => welcome.clone(),
        other => panic!("expected Welcome, got {other:?}"),
    };
    let sc = match &replies[1] {
        Message::Snapshot(snapshot) => snapshot.clone(),
        other => panic!("expected Snapshot, got {other:?}"),
    };
    assert_eq!(wc.client, ClientId::new(3));
    assert_eq!(wc.session, SessionToken::new(3));
    assert_ne!(wc.body, wb.body);
    assert_eq!(wc.tick, 1);
    assert_eq!(sc.tick, 1);
    assert_eq!(sc.client, wc.client);
    assert_eq!(sc.session, wc.session);
    assert_eq!(sc.players.len(), 2);
    let ids: Vec<ClientId> = sc.players.iter().map(|player| player.client).collect();
    assert_eq!(ids, vec![wa.client, wc.client]);
    assert!(!ids.contains(&wb.client));
    assert_eq!(sc.players[0].last_seq, 1);
    assert_eq!(sc.players[1].body, wc.body);
    assert_eq!(sc.players[1].last_seq, 0);

    // A replica bound to B's old session can rebind to the new welcome; the old
    // full snapshot is then rejected and the new full snapshot restores state.
    let mut replica = Replica::new().with_limits(s.config().outbound_limits());
    replica.apply_welcome(&wb).unwrap();
    replica.apply_snapshot(&sb).unwrap();
    assert_eq!(replica.players().len(), 2);
    assert_eq!(
        replica.ack_latest().unwrap(),
        Ack {
            client: wb.client,
            session: wb.session,
            tick: 1,
        }
    );
    // The old session is gone on the server: its ack is rejected.
    assert_eq!(
        s.ack_snapshot(replica.ack_latest().unwrap()).unwrap_err(),
        ServerError::UnknownClient(wb.client)
    );

    replica.apply_welcome(&wc).unwrap();
    assert!(replica.latest().is_none());
    assert!(replica.history().is_empty());
    assert_eq!(replica.client(), Some(wc.client));
    assert_eq!(replica.session(), Some(wc.session));
    assert_eq!(
        replica.apply_snapshot(&sb).unwrap_err(),
        ReplicaError::ClientMismatch {
            expected: wc.client,
            got: wb.client,
        }
    );
    replica.apply_snapshot(&sc).unwrap();
    assert_eq!(replica.tick(), Some(1));
    assert_eq!(replica.players().len(), 2);
    assert_eq!(replica.player(wa.client).unwrap().last_seq, 1);
    assert_eq!(replica.player(wc.client).unwrap().body, wc.body);
    assert_eq!(
        replica.player(wb.client).unwrap_err(),
        ReplicaError::UnknownPlayer(wb.client)
    );
    assert_eq!(
        replica.ack_latest().unwrap(),
        Ack {
            client: wc.client,
            session: wc.session,
            tick: 1,
        }
    );

    // The retired id cannot be reclaimed by a new Join.
    let replies = s.handle_message(Message::Join(Join {
        client: wb.client,
        name: "b".to_owned(),
    }));
    match &replies[..] {
        [Message::Reject(reject)] => {
            assert_eq!(reject.code, RejectCode::DuplicateClientId);
            assert_eq!(reject.client, wb.client);
        }
        other => panic!("expected Reject, got {other:?}"),
    }
}

#[test]
fn with_world_keeps_real_static_geometry_and_world_ticks() {
    let mut world = World::default();
    let zone = 7u64;
    // A wall at x in [600, 1000]; the player's box (half x 200) can only reach
    // center x = 400 before the existing world solver stops it.
    world.add_static(zone, Aabb::new([600, -500, -500], [1000, 2000, 500]));

    let mut cfg = config();
    cfg.spawn_center_mm = [0, 0, 0];
    cfg.max_clients = 1;
    cfg.max_speed_mm_s = 600;
    let mut s = AuthoritativeServer::with_world(cfg, world).unwrap();
    let w = join_one(&mut s, "a");

    for tick in 1..=60u64 {
        s.submit_command(input(&w, tick, [600, 0, 0])).unwrap();
        let report = s.tick().unwrap();
        assert_eq!(report.tick, tick);
        assert_eq!(report.acks.len(), 1);
        assert_eq!(report.acks[0].processed_seq, tick);
    }
    let body = body_of(&s, &w);
    assert_eq!(s.world().ticks(), 60);
    assert_eq!(s.current_tick(), 60);
    assert!(
        body.center_mm[0] > 300,
        "body moved toward the wall: {}",
        body.center_mm[0]
    );
    assert!(
        body.center_mm[0] <= 402,
        "wall must stop the body before x = 400 + skin, got {}",
        body.center_mm[0]
    );
    assert_eq!(body.center_mm[1], 0);
    assert_eq!(body.center_mm[2], 0);
}

#[test]
fn config_validation_reports_each_problem() {
    let base = ServerConfig::default();
    assert!(base.validate().is_ok());

    let mut cfg = base.clone();
    cfg.dt_ns = 0;
    assert_eq!(cfg.validate().unwrap_err(), ConfigError::ZeroTick);

    let mut cfg = base.clone();
    cfg.player_half_mm = [0, 1, 1];
    assert_eq!(cfg.validate().unwrap_err(), ConfigError::InvalidHalfExtent);
    cfg.player_half_mm = [-1, 1, 1];
    assert_eq!(cfg.validate().unwrap_err(), ConfigError::InvalidHalfExtent);

    let mut cfg = base.clone();
    cfg.player_mass = 0;
    assert_eq!(cfg.validate().unwrap_err(), ConfigError::ZeroMass);

    let mut cfg = base.clone();
    cfg.max_clients = 0;
    assert_eq!(cfg.validate().unwrap_err(), ConfigError::ZeroClients);

    let mut cfg = base.clone();
    cfg.max_commands_per_tick = 0;
    assert_eq!(
        cfg.validate().unwrap_err(),
        ConfigError::ZeroCommandsPerTick
    );

    let mut cfg = base.clone();
    cfg.max_pending_per_client = 0;
    assert_eq!(
        cfg.validate().unwrap_err(),
        ConfigError::ZeroPendingCapacity
    );

    let mut cfg = base.clone();
    cfg.max_speed_mm_s = -1;
    assert_eq!(cfg.validate().unwrap_err(), ConfigError::NegativeSpeedLimit);

    let mut cfg = base.clone();
    cfg.seq_window = 0;
    assert_eq!(cfg.validate().unwrap_err(), ConfigError::ZeroSequenceWindow);

    let mut cfg = base.clone();
    cfg.spawn_spacing_mm = -1;
    assert_eq!(
        cfg.validate().unwrap_err(),
        ConfigError::NegativeSpawnSpacing
    );

    let mut cfg = base.clone();
    cfg.max_command_bytes = INPUT_FRAME_LEN - 1;
    assert_eq!(
        cfg.validate().unwrap_err(),
        ConfigError::CommandLimitTooSmall {
            limit: INPUT_FRAME_LEN - 1,
            minimum: INPUT_FRAME_LEN,
        }
    );

    let mut cfg = base.clone();
    cfg.max_snapshot_bytes = snapshot_frame_len(base.max_clients) - 1;
    assert_eq!(
        cfg.validate().unwrap_err(),
        ConfigError::SnapshotLimitTooSmall {
            limit: snapshot_frame_len(base.max_clients) - 1,
            minimum: snapshot_frame_len(base.max_clients),
        }
    );

    let mut cfg = base.clone();
    cfg.spawn_center_mm = [i64::MAX, 0, 0];
    assert_eq!(cfg.validate().unwrap_err(), ConfigError::SpawnOutOfRange);

    // Exact minimum limits are accepted.
    let mut minimum = base.clone();
    minimum.max_command_bytes = INPUT_FRAME_LEN;
    minimum.max_snapshot_bytes = snapshot_frame_len(minimum.max_clients);
    assert!(minimum.validate().is_ok());
    assert!(AuthoritativeServer::new(minimum).is_ok());

    // Defaults line up with the default wire limits.
    assert!(snapshot_frame_len(base.max_clients) <= base.max_snapshot_bytes);
    assert!(base.max_snapshot_bytes <= Limits::default().max_frame_bytes);
    assert!(base.max_command_bytes >= INPUT_FRAME_LEN);
    assert_eq!(
        base.inbound_limits().max_frame_bytes,
        base.max_command_bytes
    );
    assert_eq!(
        base.outbound_limits().max_frame_bytes,
        base.max_snapshot_bytes
    );
    assert_eq!(base.outbound_limits().max_players, base.max_clients);
    assert_eq!(base.inbound_limits().max_players, base.max_clients);
}

#[test]
fn two_servers_running_the_same_script_stay_deterministic() {
    fn run_script() -> (Vec<Snapshot>, u64) {
        let mut s = server();
        let w1 = join_one(&mut s, "a");
        let w2 = join_one(&mut s, "b");
        let mut snapshots = Vec::new();
        snapshots.push(s.snapshot_for(w1.client).unwrap());
        s.submit_command(input(&w1, 1, [500, -100, 25])).unwrap();
        s.submit_command(input(&w2, 1, [-400, 0, 75])).unwrap();
        let r1 = s.tick().unwrap();
        snapshots.push(s.snapshot_for(w2.client).unwrap());
        s.submit_command(input(&w2, 2, [0, 0, 0])).unwrap();
        let r2 = s.tick().unwrap();
        snapshots.push(s.snapshot_for(w1.client).unwrap());
        snapshots.push(s.snapshot_for(w1.client).unwrap());
        (snapshots, r1.tick + r2.tick + s.current_tick())
    }
    let first = run_script();
    let second = run_script();
    assert_eq!(first, second);
}

#[test]
fn replica_accepts_ordered_snapshots_and_rejects_bad_ones() {
    let welcome = Welcome {
        client: ClientId::new(1),
        body: 10,
        session: SessionToken::new(5),
        tick: 2,
    };
    let mut replica = Replica::new().with_history(2);
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(1, 5, 2, 1, vec![roster_player(1, 10, 0)]))
            .unwrap_err(),
        ReplicaError::NotJoined
    );
    assert_eq!(replica.ack_latest().unwrap_err(), ReplicaError::NotJoined);
    assert_eq!(
        replica.player(ClientId::new(1)).unwrap_err(),
        ReplicaError::NotJoined
    );
    assert!(replica.latest().is_none());
    assert!(replica.players().is_empty());
    assert!(replica.welcome().is_none());

    // Malformed welcomes.
    assert_eq!(
        replica
            .apply_welcome(&Welcome {
                client: ClientId::NONE,
                ..welcome.clone()
            })
            .unwrap_err(),
        ReplicaError::InvalidWelcome
    );
    assert_eq!(
        replica
            .apply_welcome(&Welcome {
                body: 0,
                ..welcome.clone()
            })
            .unwrap_err(),
        ReplicaError::InvalidWelcome
    );
    assert_eq!(
        replica
            .apply_welcome(&Welcome {
                session: SessionToken::NONE,
                ..welcome.clone()
            })
            .unwrap_err(),
        ReplicaError::InvalidWelcome
    );
    replica.apply_welcome(&welcome).unwrap();
    assert_eq!(replica.client(), Some(ClientId::new(1)));
    assert_eq!(replica.session(), Some(SessionToken::new(5)));
    assert_eq!(replica.welcome(), Some(&welcome));
    // Re-applying the identical active welcome is idempotent.
    replica.apply_welcome(&welcome).unwrap();
    // Same session token with a different body is inconsistent.
    assert_eq!(
        replica
            .apply_welcome(&Welcome {
                body: 11,
                ..welcome.clone()
            })
            .unwrap_err(),
        ReplicaError::InvalidWelcome
    );

    // Wrong client, wrong session, tick before welcome.
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(2, 5, 2, 1, vec![roster_player(1, 10, 0)]))
            .unwrap_err(),
        ReplicaError::ClientMismatch {
            expected: ClientId::new(1),
            got: ClientId::new(2),
        }
    );
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(1, 6, 2, 1, vec![roster_player(1, 10, 0)]))
            .unwrap_err(),
        ReplicaError::SessionMismatch {
            expected: SessionToken::new(5),
            got: SessionToken::new(6),
        }
    );
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(1, 5, 1, 1, vec![roster_player(1, 10, 0)]))
            .unwrap_err(),
        ReplicaError::TickBeforeWelcome {
            tick: 1,
            welcome_tick: 2,
        }
    );
    assert!(replica.latest().is_none());

    // First valid snapshot.
    let s1 = rep_snapshot(
        1,
        5,
        2,
        1,
        vec![roster_player(1, 10, 0), roster_player(2, 20, 100)],
    );
    replica.apply_snapshot(&s1).unwrap();
    assert_eq!(replica.tick(), Some(2));
    assert_eq!(replica.latest(), Some(&s1));
    assert!(replica.history().is_empty());
    assert_eq!(replica.players().len(), 2);
    assert_eq!(replica.player(ClientId::new(2)).unwrap().body, 20);
    assert_eq!(
        replica.player(ClientId::new(3)).unwrap_err(),
        ReplicaError::UnknownPlayer(ClientId::new(3))
    );
    assert_eq!(
        replica.ack_latest().unwrap(),
        Ack {
            client: ClientId::new(1),
            session: SessionToken::new(5),
            tick: 2,
        }
    );

    // Same tick with a strictly newer sequence is a roster refresh.
    let s2 = rep_snapshot(
        1,
        5,
        2,
        2,
        vec![
            roster_player(1, 10, 0),
            roster_player(2, 20, 100),
            roster_player(3, 30, 200),
        ],
    );
    replica.apply_snapshot(&s2).unwrap();
    assert_eq!(replica.history().len(), 1);
    assert_eq!(replica.history().front(), Some(&s1));
    assert_eq!(replica.latest(), Some(&s2));

    // Rolling history is bounded to two entries.
    let s3 = rep_snapshot(
        1,
        5,
        3,
        3,
        vec![roster_player(1, 10, 5), roster_player(2, 20, 105)],
    );
    replica.apply_snapshot(&s3).unwrap();
    let s4 = rep_snapshot(
        1,
        5,
        3,
        4,
        vec![roster_player(1, 10, 9), roster_player(2, 20, 109)],
    );
    replica.apply_snapshot(&s4).unwrap();
    assert_eq!(replica.history().len(), 2);
    assert_eq!(
        replica.history().iter().cloned().collect::<Vec<_>>(),
        vec![s2.clone(), s3.clone()]
    );
    assert_eq!(replica.latest(), Some(&s4));
    assert_eq!(replica.ack_latest().unwrap().tick, 3);

    // Duplicate and regressing snapshots are rejected; state is unchanged.
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(1, 5, 3, 4, vec![roster_player(1, 10, 9)]))
            .unwrap_err(),
        ReplicaError::DuplicateSnapshot { snapshot_seq: 4 }
    );
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(1, 5, 4, 4, vec![roster_player(1, 10, 9)]))
            .unwrap_err(),
        ReplicaError::DuplicateSnapshot { snapshot_seq: 4 }
    );
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(1, 5, 4, 3, vec![roster_player(1, 10, 9)]))
            .unwrap_err(),
        ReplicaError::RegressingSnapshot {
            last_tick: 3,
            last_seq: 4,
            tick: 4,
            snapshot_seq: 3,
        }
    );
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(1, 5, 2, 5, vec![roster_player(1, 10, 9)]))
            .unwrap_err(),
        ReplicaError::RegressingSnapshot {
            last_tick: 3,
            last_seq: 4,
            tick: 2,
            snapshot_seq: 5,
        }
    );
    assert_eq!(replica.latest(), Some(&s4));
    assert_eq!(replica.history().len(), 2);
    assert_eq!(replica.ack_latest().unwrap().tick, 3);

    // Player validation.
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(1, 5, 4, 5, vec![roster_player(2, 20, 0)]))
            .unwrap_err(),
        ReplicaError::UnknownPlayer(ClientId::new(1))
    );
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(
                1,
                5,
                4,
                5,
                vec![roster_player(1, 10, 0), roster_player(0, 30, 0)]
            ))
            .unwrap_err(),
        ReplicaError::InvalidPlayer(ClientId::NONE)
    );
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(
                1,
                5,
                4,
                5,
                vec![roster_player(1, 10, 0), roster_player(2, 0, 0)]
            ))
            .unwrap_err(),
        ReplicaError::InvalidPlayer(ClientId::new(2))
    );
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(
                1,
                5,
                4,
                5,
                vec![roster_player(1, 10, 0), roster_player(1, 11, 0)]
            ))
            .unwrap_err(),
        ReplicaError::DuplicatePlayer(ClientId::new(1))
    );
    assert_eq!(
        replica
            .apply_snapshot(&rep_snapshot(
                1,
                5,
                4,
                5,
                vec![roster_player(1, 10, 0), roster_player(2, 10, 0)]
            ))
            .unwrap_err(),
        ReplicaError::DuplicateBody(10)
    );
    let many: Vec<PlayerSnapshot> = (1..=65).map(|c| roster_player(c, c, 0)).collect();
    match replica.apply_snapshot(&rep_snapshot(1, 5, 4, 5, many)) {
        Err(ReplicaError::TooManyPlayers { count, limit }) => {
            assert_eq!(count, 65);
            assert_eq!(limit, Limits::default().max_players);
        }
        other => panic!("expected TooManyPlayers, got {other:?}"),
    }
    assert_eq!(replica.latest(), Some(&s4));

    // A valid snapshot still applies after all those rejections.
    let s5 = rep_snapshot(
        1,
        5,
        4,
        5,
        vec![roster_player(1, 10, 20), roster_player(2, 20, 120)],
    );
    replica.apply_snapshot(&s5).unwrap();
    assert_eq!(replica.latest(), Some(&s5));
    assert_eq!(
        replica.history().iter().cloned().collect::<Vec<_>>(),
        vec![s3.clone(), s4.clone()]
    );
    assert_eq!(replica.ack_latest().unwrap().tick, 4);

    // Reconnect: a fresh welcome resets latest and history; a full snapshot
    // restores the replica from scratch.
    let reconnect = Welcome {
        client: ClientId::new(7),
        body: 70,
        session: SessionToken::new(9),
        tick: 10,
    };
    replica.apply_welcome(&reconnect).unwrap();
    assert_eq!(replica.client(), Some(ClientId::new(7)));
    assert_eq!(replica.session(), Some(SessionToken::new(9)));
    assert!(replica.latest().is_none());
    assert!(replica.history().is_empty());
    assert_eq!(replica.ack_latest().unwrap_err(), ReplicaError::NoSnapshot);
    assert_eq!(
        replica.player(ClientId::new(7)).unwrap_err(),
        ReplicaError::NoSnapshot
    );
    assert_eq!(
        replica.apply_snapshot(&s5).unwrap_err(),
        ReplicaError::ClientMismatch {
            expected: ClientId::new(7),
            got: ClientId::new(1),
        }
    );
    let fresh = rep_snapshot(
        7,
        9,
        10,
        10,
        vec![roster_player(7, 70, 0), roster_player(8, 80, 50)],
    );
    replica.apply_snapshot(&fresh).unwrap();
    assert_eq!(replica.latest(), Some(&fresh));
    assert!(replica.history().is_empty());
    assert_eq!(
        replica.player(ClientId::new(1)).unwrap_err(),
        ReplicaError::UnknownPlayer(ClientId::new(1))
    );
    assert_eq!(
        replica.ack_latest().unwrap(),
        Ack {
            client: ClientId::new(7),
            session: SessionToken::new(9),
            tick: 10,
        }
    );

    // Frame limits are enforced on direct apply as well.
    let mut small = Replica::new().with_limits(Limits {
        max_frame_bytes: snapshot_frame_len(1),
        max_players: 10,
        ..Limits::default()
    });
    let small_welcome = Welcome {
        client: ClientId::new(1),
        body: 10,
        session: SessionToken::new(1),
        tick: 0,
    };
    small.apply_welcome(&small_welcome).unwrap();
    match small.apply_snapshot(&rep_snapshot(
        1,
        1,
        0,
        1,
        vec![roster_player(1, 10, 0), roster_player(2, 20, 0)],
    )) {
        Err(ReplicaError::SnapshotTooLarge { bytes, limit }) => {
            assert_eq!(bytes, snapshot_frame_len(2));
            assert_eq!(limit, snapshot_frame_len(1));
        }
        other => panic!("expected SnapshotTooLarge, got {other:?}"),
    }

    // Zero-history replica keeps only the latest value; Default is usable.
    let mut no_history = Replica::default().with_history(0);
    no_history.apply_welcome(&small_welcome).unwrap();
    no_history
        .apply_snapshot(&rep_snapshot(1, 1, 0, 1, vec![roster_player(1, 10, 0)]))
        .unwrap();
    no_history
        .apply_snapshot(&rep_snapshot(1, 1, 1, 2, vec![roster_player(1, 10, 5)]))
        .unwrap();
    assert_eq!(no_history.tick(), Some(1));
    assert!(no_history.history().is_empty());
    assert_eq!(
        no_history.player(ClientId::new(1)).unwrap().center_mm,
        [5, 0, 0]
    );
}
