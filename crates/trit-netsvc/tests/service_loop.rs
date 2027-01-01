//! Real loopback TCP/TLS tests of the server and client service loops:
//! authentication, join, inputs, ticks, snapshots, prediction reconciliation,
//! tick pacing, capacity limits and protocol error isolation.

mod common;

use std::io::{ErrorKind, Write as _};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use common::*;
use trit_link::{
    Ack, Action, ClientId, Hello, Input, Join, Leave, Limits, Message, PlayerSnapshot, RejectCode,
    ServerConfig, SessionToken, Snapshot, DEFAULT_DT_NS,
};
use trit_netsvc::{
    ClientService, ClientServiceConfig, ClientState, NetServiceError, ServerService,
    ServerServiceConfig,
};
use trit_secure::{AuthCredentials, SecureConfig, SecureConnector, SecureError};

#[test]
fn psk_connect_joins_and_receives_welcome_and_snapshot() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        manual_service_config(300),
    );

    let mut client = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice connects and joins");

    // Client state right after connect: joined, first snapshot applied.
    assert_eq!(client.state(), ClientState::Joined);
    assert_eq!(client.client_id(), Some(ClientId::new(1)));
    assert_eq!(client.session(), Some(SessionToken::new(1)));
    let welcome = client.welcome().expect("welcome").clone();
    assert_eq!(welcome.client, ClientId::new(1));
    assert_eq!(welcome.session, SessionToken::new(1));
    assert_eq!(welcome.tick, 0);
    assert_ne!(welcome.body, 0);
    assert_eq!(client.tick(), Some(0));
    assert_eq!(client.predicted_center_mm(), Some([0, 0, 0]));
    assert_eq!(client.visual_center_mm(), Some([0, 0, 0]));
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    assert_eq!(client.replica().players().len(), 1);
    assert_eq!(client.replica().players()[0].client, ClientId::new(1));
    assert_eq!(client.replica().players()[0].body, welcome.body);
    assert_eq!(client.replica().players()[0].center_mm, [0, 0, 0]);
    let reconcile = client.last_reconcile().expect("join snapshot reconciled");
    assert_eq!(reconcile.tick, 0);
    assert_eq!(reconcile.acked_seq, 0);
    assert_eq!(reconcile.replayed, 0);
    assert_eq!(reconcile.divergence_mm, [0, 0, 0]);
    assert_eq!(client.predictor().expect("predictor").next_seq(), 1);

    // Server state: the join is tracked with the authenticated identity, and
    // the client's ack of the join snapshot is processed.
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().acks >= 1
    }));
    let stats = server.stats();
    assert_eq!(stats.accepted, 1);
    assert_eq!(stats.auth_failures, 0);
    assert_eq!(stats.handshakes, 1);
    assert_eq!(stats.joins, 1);
    assert_eq!(stats.reconnects, 0);
    assert_eq!(stats.ticks, 0);
    assert_eq!(stats.rejects, 0);
    assert_eq!(stats.disconnected, 0);
    assert_eq!(server.connection_count(), 1);
    assert_eq!(server.online_clients(), vec![ClientId::new(1)]);
    assert_eq!(server.lease_count(), 0);
    assert_eq!(server.server().client_count(), 1);
    assert_eq!(server.server().player_name(ClientId::new(1)), Some("alice"));
    assert_eq!(
        server.server().body_of(ClientId::new(1)),
        Some(welcome.body)
    );
    let clients = server.clients();
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].client, ClientId::new(1));
    assert_eq!(clients[0].session, SessionToken::new(1));
    assert_eq!(clients[0].body, welcome.body);
    assert_eq!(clients[0].identity, "alice");
    assert_eq!(clients[0].name, "alice");
    assert!(clients[0].connected);
    assert!(clients[0].lease.is_none());
    assert!(server.lease(ClientId::new(1)).is_none());

    // update_roundtrip of the config accessors.
    assert_eq!(server.config().lease_ticks, 300);
    assert_eq!(server.local_addr().unwrap(), addr);
    assert!(!server.is_closed());

    // Voluntary Leave: the session is removed immediately (no lease) and the
    // connection is closed by the server.
    client.disconnect().expect("leave sent");
    assert_eq!(client.state(), ClientState::Closed);
    assert!(matches!(
        client.poll(Duration::from_millis(5)),
        Err(NetServiceError::Closed)
    ));
    assert!(matches!(client.reconnect(), Err(NetServiceError::Closed)));
    assert_eq!(
        client.disconnect_info().map(|info| info.can_reconnect),
        Some(false)
    );
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().leaves == 1 && server.connection_count() == 0
    }));
    assert_eq!(server.server().client_count(), 0);
    assert_eq!(server.online_clients(), Vec::new());
    assert_eq!(server.lease_count(), 0);
    assert_eq!(server.stats().leases_created, 0);
    assert_eq!(server.stats().disconnected, 1);
}

#[test]
fn password_auth_wrong_password_is_rejected_then_valid_joins() {
    let id = test_identity();
    let (mut server, addr) = start_password_server(
        &id,
        password_store(&[("alice", PASSWORD_A)]),
        test_server_config(),
        manual_service_config(300),
    );

    let wrong = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", password_auth("alice", PASSWORD_WRONG))
    });
    assert!(
        matches!(wrong, Err(NetServiceError::Auth(_))),
        "unexpected: {:?}",
        wrong.err()
    );
    let unknown = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "mallory", password_auth("mallory", PASSWORD_A))
    });
    assert!(
        matches!(unknown, Err(NetServiceError::Auth(_))),
        "unexpected: {:?}",
        unknown.err()
    );
    // A PSK hello against the password-only listener is rejected uniformly.
    let psk = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    });
    assert!(
        matches!(psk, Err(NetServiceError::Auth(_))),
        "unexpected: {:?}",
        psk.err()
    );
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().auth_failures == 3
    }));
    assert_eq!(server.stats().joins, 0);
    assert_eq!(server.connection_count(), 0);

    // The listener stays usable: correct credentials join.
    let mut client = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", password_auth("alice", PASSWORD_A))
    })
    .expect("valid password joins");
    assert_eq!(client.state(), ClientState::Joined);
    assert_eq!(client.client_id(), Some(ClientId::new(1)));
    let clients = server.clients();
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].identity, "alice");
    assert!(clients[0].connected);
    // The password-authenticated client can play: input -> tick -> snapshot.
    let input = client.send_input([300, 0, 0]).expect("input accepted");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut client, |_, c| c.tick() == Some(1)));
    assert_eq!(client.predicted_center_mm(), Some([5, 0, 0]));
}

#[test]
fn two_clients_inputs_ticks_snapshots_and_command_acks() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A), ("bob", SECRET_B)]),
        test_server_config(),
        manual_service_config(300),
    );
    let mut alice = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");
    let mut bob = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "bob", psk_auth("bob", SECRET_B))
    })
    .expect("bob joins");
    assert_eq!(alice.client_id(), Some(ClientId::new(1)));
    assert_eq!(bob.client_id(), Some(ClientId::new(2)));
    assert_eq!(alice.tick(), Some(0));
    assert_eq!(bob.tick(), Some(0));
    // Bob's join snapshot already lists both players; alice learns about bob
    // with the next tick snapshot.
    assert_eq!(bob.replica().players().len(), 2);
    assert_eq!(bob.predicted_center_mm(), Some([1_000, 0, 0]));

    // Tick 1: alice moves +x, bob is idle.
    let input = alice
        .send_input([600, 0, 0])
        .expect("alice input predicted");
    assert_eq!(input.client, ClientId::new(1));
    assert_eq!(input.session, SessionToken::new(1));
    assert_eq!(input.seq, 1);
    assert_eq!(input.velocity_mm_s, [600, 0, 0]);
    assert_eq!(input.action, Action::None);
    // The prediction advanced one local tick immediately: 600 mm/s * 1/60 s.
    assert_eq!(alice.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(alice.visual_center_mm(), Some([10, 0, 0]));
    assert_eq!(alice.predictor().unwrap().pending_len(), 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    let report = server.step_once().expect("tick 1");
    assert_eq!(report.ticks, 1);
    assert_eq!(report.command_acks, 1);
    assert_eq!(report.snapshots_sent, 2);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().ticks == 1
    }));

    // Alice receives CommandAck + Snapshot tick 1 and reconciles exactly.
    assert!(pump_until(&mut server, &mut alice, |_, c| {
        c.tick() == Some(1) && c.last_command_ack().is_some()
    }));
    let command_ack = alice.last_command_ack().expect("command ack").clone();
    assert_eq!(command_ack.client, ClientId::new(1));
    assert_eq!(command_ack.session, SessionToken::new(1));
    assert_eq!(command_ack.tick, 1);
    assert_eq!(command_ack.processed_seq, 1);
    assert_eq!(command_ack.velocity_mm_s, [600, 0, 0]);
    assert!(!command_ack.clamped);
    assert_eq!(alice.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(alice.visual_center_mm(), Some([10, 0, 0]));
    assert_eq!(alice.correction_mm(), [0, 0, 0]);
    let reconcile = alice.last_reconcile().expect("reconcile").clone();
    assert_eq!(reconcile.tick, 1);
    assert_eq!(reconcile.acked_seq, 1);
    assert_eq!(reconcile.pruned, 1);
    assert_eq!(reconcile.replayed, 0);
    assert_eq!(reconcile.authoritative_center_mm, [10, 0, 0]);
    assert_eq!(reconcile.predicted_center_mm, [10, 0, 0]);
    assert_eq!(reconcile.divergence_mm, [0, 0, 0]);
    assert_eq!(reconcile.correction_mm, [0, 0, 0]);
    assert_eq!(alice.predictor().unwrap().pending_len(), 0);
    assert_eq!(alice.predictor().unwrap().next_seq(), 2);
    assert_eq!(alice.replica().players().len(), 2);
    assert_eq!(
        alice.replica().player(ClientId::new(1)).unwrap().center_mm,
        [10, 0, 0]
    );
    assert_eq!(
        alice.replica().player(ClientId::new(2)).unwrap().center_mm,
        [1_000, 0, 0]
    );

    // Bob sees alice's movement in tick 1 and stays at his spawn point.
    assert!(pump_until(&mut server, &mut bob, |_, c| c.tick() == Some(1)));
    assert_eq!(
        bob.replica().player(ClientId::new(1)).unwrap().center_mm,
        [10, 0, 0]
    );
    assert_eq!(
        bob.replica().player(ClientId::new(2)).unwrap().center_mm,
        [1_000, 0, 0]
    );
    assert_eq!(bob.predicted_center_mm(), Some([1_000, 0, 0]));
    assert_eq!(bob.last_command_ack(), None);

    // Tick 2: bob moves (-600, 0, +300) mm/s; alice sends nothing and idles.
    let bob_input = bob.send_input([-600, 0, 300]).expect("bob input predicted");
    assert_eq!(bob_input.seq, 1);
    assert_eq!(bob_input.client, ClientId::new(2));
    assert_eq!(bob_input.session, SessionToken::new(2));
    // Per-axis step: 600 mm/s -> 10 mm along x, 300 mm/s -> 5 mm along z.
    assert_eq!(bob.predicted_center_mm(), Some([990, 0, 5]));
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 2
    }));
    let report = server.step_once().expect("tick 2");
    assert_eq!(report.ticks, 1);
    assert_eq!(report.command_acks, 1);
    assert_eq!(report.snapshots_sent, 2);
    assert_eq!(server.current_tick(), 2);

    assert!(pump_until(&mut server, &mut bob, |_, c| {
        c.tick() == Some(2) && c.last_command_ack().is_some()
    }));
    assert_eq!(bob.last_command_ack().unwrap().processed_seq, 1);
    assert_eq!(bob.last_command_ack().unwrap().tick, 2);
    assert_eq!(bob.predicted_center_mm(), Some([990, 0, 5]));
    assert_eq!(bob.visual_center_mm(), Some([990, 0, 5]));
    assert_eq!(bob.correction_mm(), [0, 0, 0]);
    let reconcile = bob.last_reconcile().expect("reconcile").clone();
    assert_eq!(reconcile.acked_seq, 1);
    assert_eq!(reconcile.pruned, 1);
    assert_eq!(reconcile.divergence_mm, [0, 0, 0]);
    assert_eq!(
        bob.replica().player(ClientId::new(1)).unwrap().center_mm,
        [10, 0, 0]
    );
    assert_eq!(
        bob.replica().player(ClientId::new(2)).unwrap().center_mm,
        [990, 0, 5]
    );

    // Alice sees bob's tick-2 movement and her own idle body staying put.
    assert!(pump_until(&mut server, &mut alice, |_, c| c.tick() == Some(2)));
    assert_eq!(
        alice.replica().player(ClientId::new(1)).unwrap().center_mm,
        [10, 0, 0]
    );
    assert_eq!(
        alice.replica().player(ClientId::new(2)).unwrap().center_mm,
        [990, 0, 5]
    );
    assert_eq!(alice.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(alice.correction_mm(), [0, 0, 0]);

    // Cumulative server statistics: both clients acked every snapshot.
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().acks >= 4
    }));
    let stats = server.stats();
    assert_eq!(stats.joins, 2);
    assert_eq!(stats.inputs, 2);
    assert_eq!(stats.command_acks, 2);
    assert_eq!(stats.ticks, 2);
    // Join snapshots are sent by the join path; the tick broadcast sends one
    // snapshot per online session per tick (2 clients * 2 ticks).
    assert_eq!(stats.snapshots_sent, 4);
    assert_eq!(stats.rejects, 0);
}

#[test]
fn predictor_reconciles_superseded_inputs_with_visual_correction() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        manual_service_config(300),
    );
    let mut client = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");

    // Two predicted inputs before one tick: the predictor simulates two ticks.
    let first = client.send_input([600, 0, 0]).expect("first input");
    let second = client.send_input([600, 0, 0]).expect("second input");
    assert_eq!((first.seq, second.seq), (1, 2));
    assert_eq!(client.predicted_center_mm(), Some([20, 0, 0]));
    assert_eq!(client.visual_center_mm(), Some([20, 0, 0]));
    assert_eq!(client.predictor().unwrap().pending_len(), 2);

    // The authority applies only the newest command (seq 2) once: 10 mm.
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 2
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut client, |_, c| {
        c.tick() == Some(1) && c.last_command_ack().is_some()
    }));
    let ack = client.last_command_ack().expect("command ack");
    assert_eq!(ack.processed_seq, 2);
    assert_eq!(
        server.server().last_processed_seq(ClientId::new(1)),
        Some(2)
    );

    // Reconciliation: prediction was 20, authority is 10, both inputs pruned,
    // the visual centre stays at 20 through a +10 correction.
    let reconcile = client.last_reconcile().expect("reconcile").clone();
    assert_eq!(reconcile.acked_seq, 2);
    assert_eq!(reconcile.pruned, 2);
    assert_eq!(reconcile.replayed, 0);
    assert_eq!(reconcile.previous_predicted_center_mm, Some([20, 0, 0]));
    assert_eq!(reconcile.authoritative_center_mm, [10, 0, 0]);
    assert_eq!(reconcile.predicted_center_mm, [10, 0, 0]);
    assert_eq!(reconcile.divergence_mm, [-10, 0, 0]);
    assert_eq!(reconcile.correction_mm, [10, 0, 0]);
    assert_eq!(reconcile.visual_center_mm, [20, 0, 0]);
    assert_eq!(client.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(client.correction_mm(), [10, 0, 0]);
    assert_eq!(client.visual_center_mm(), Some([20, 0, 0]));
    assert_eq!(client.predictor().unwrap().pending_len(), 0);
    assert_eq!(
        client.replica().player(ClientId::new(1)).unwrap().center_mm,
        [10, 0, 0]
    );

    // The visual correction decays only when the caller asks for it.
    assert_eq!(client.decay_correction(), [5, 0, 0]);
    assert_eq!(client.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(client.visual_center_mm(), Some([15, 0, 0]));
    assert_eq!(client.correction_mm(), [5, 0, 0]);
    assert_eq!(client.decay_correction(), [2, 0, 0]);
    client.clear_correction();
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    assert_eq!(client.visual_center_mm(), Some([10, 0, 0]));
}

#[test]
fn step_once_and_poll_tick_pacing() {
    let id = test_identity();
    let config = ServerServiceConfig {
        lease_ticks: 300,
        tick_interval: Duration::from_millis(120),
        ..ServerServiceConfig::default()
    };
    let (mut server, _addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        config,
    );

    // step_once forces exactly one tick regardless of the wall-clock schedule.
    let report = server.step_once().expect("forced tick 1");
    assert_eq!(report.ticks, 1);
    assert_eq!(server.current_tick(), 1);
    let report = server.step_once().expect("forced tick 2");
    assert_eq!(report.ticks, 1);
    assert_eq!(server.current_tick(), 2);

    // A poll shorter than the tick interval waits for its timeout and does no
    // tick.
    let start = Instant::now();
    let report = server.poll(Duration::from_millis(25)).expect("short poll");
    let waited = start.elapsed();
    assert_eq!(report.ticks, 0);
    assert_eq!(server.current_tick(), 2);
    assert!(
        waited >= Duration::from_millis(15),
        "poll returned too early: {waited:?}"
    );
    assert!(
        waited < Duration::from_millis(115),
        "poll waited past its timeout: {waited:?}"
    );

    // A longer poll wakes up at the scheduled tick, performs it, and returns
    // instead of sleeping out the whole budget.
    let start = Instant::now();
    let report = server.poll(Duration::from_millis(600)).expect("tick poll");
    let waited = start.elapsed();
    assert_eq!(report.ticks, 1, "report: {report:?}");
    assert_eq!(server.current_tick(), 3);
    assert!(
        waited >= Duration::from_millis(40),
        "scheduled tick fired too early: {waited:?}"
    );
    assert!(
        waited < Duration::from_millis(500),
        "poll did not wake at the tick deadline: {waited:?}"
    );

    // The following poll waits for the next scheduled tick again.
    let report = server
        .poll(Duration::from_millis(600))
        .expect("tick poll 2");
    assert_eq!(report.ticks, 1);
    assert_eq!(server.current_tick(), 4);

    // poll(0) returns immediately without ticking when nothing is due.
    let start = Instant::now();
    let report = server.poll(Duration::ZERO).expect("zero poll");
    assert_eq!(report.ticks, 0);
    assert!(start.elapsed() < Duration::from_millis(100));

    // step_once re-anchors the schedule: an immediate poll does not tick.
    let _ = server.step_once().expect("forced tick");
    assert_eq!(server.current_tick(), 5);
    let report = server
        .poll(Duration::from_millis(20))
        .expect("short poll 2");
    assert_eq!(report.ticks, 0);
    assert_eq!(server.current_tick(), 5);
    let expected_interval = Duration::from_millis(120);
    assert!(expected_interval > Duration::from_millis(20));
}

#[test]
fn run_loop_stops_on_shutdown_flag_and_returns_stats() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        ServerServiceConfig {
            lease_ticks: 300,
            tick_interval: Duration::from_millis(10),
            ..ServerServiceConfig::default()
        },
    );
    let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let thread_shutdown = std::sync::Arc::clone(&shutdown);
    let (stats_tx, stats_rx) = std::sync::mpsc::channel();
    let runner = std::thread::spawn(move || {
        let stats = server.run(&thread_shutdown);
        let _ = stats_tx.send(stats);
        drop(server);
    });

    // A real client connects and joins while the server loop runs on its own.
    let mut client = ClientService::connect(
        connector_for(&id),
        addr,
        "alice",
        psk_auth("alice", SECRET_A),
        client_config(),
    )
    .expect("client joins while the server runs");
    assert_eq!(client.state(), ClientState::Joined);
    let input = client.send_input([600, 0, 0]).expect("input");
    assert_eq!(input.seq, 1);
    // The scheduled ticks run on their own: the client receives a snapshot
    // with its movement applied.
    let deadline = Instant::now() + WAIT;
    let mut moved = false;
    while Instant::now() < deadline {
        let report = client.poll(Duration::from_millis(8)).expect("client poll");
        if let Some(player) = client
            .replica()
            .latest()
            .and_then(|snapshot| snapshot.players.iter().find(|p| p.client == input.client))
        {
            if player.center_mm[0] >= 10 {
                moved = true;
                break;
            }
        }
        let _ = report;
    }
    assert!(moved, "client never saw its predicted movement");

    // Stop the loop: run returns cumulative stats, sessions are cleaned up.
    shutdown.store(true, std::sync::atomic::Ordering::SeqCst);
    let stats = stats_rx
        .recv_timeout(WAIT)
        .expect("server run loop finished")
        .expect("run loop succeeded");
    runner.join().expect("runner thread");
    assert!(stats.ticks >= 1, "stats: {stats:?}");
    assert_eq!(stats.joins, 1);
    assert!(stats.inputs >= 1);
    assert!(stats.snapshots_sent >= 1);
    // After the server shut down the client notices the closed transport.
    let deadline = Instant::now() + WAIT;
    let mut disconnected = false;
    while Instant::now() < deadline && !disconnected {
        match client.poll(Duration::from_millis(10)) {
            Ok(report) => disconnected = report.disconnected,
            Err(_) => disconnected = true,
        }
    }
    assert!(disconnected, "client should notice the server shutdown");
}

#[test]
fn connect_rejected_when_server_full() {
    let id = test_identity();
    let server_config = ServerConfig {
        max_clients: 1,
        ..test_server_config()
    };
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A), ("bob", SECRET_B)]),
        server_config,
        manual_service_config(300),
    );
    let mut alice = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");
    let rejected = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "bob", psk_auth("bob", SECRET_B))
    });
    match rejected {
        Err(NetServiceError::Rejected(reject)) => {
            assert_eq!(reject.code, RejectCode::ServerFull);
            assert_eq!(reject.detail, RejectCode::ServerFull.message());
        }
        other => panic!("expected ServerFull rejection, got {:?}", other.err()),
    }
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().rejects >= 1
    }));
    assert_eq!(server.stats().joins, 1);
    assert_eq!(server.stats().reconnects, 0);
    assert_eq!(server.server().client_count(), 1);
    assert_eq!(server.online_clients(), vec![ClientId::new(1)]);

    // The first client is unaffected.
    let input = alice.send_input([600, 0, 0]).expect("alice input");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut alice, |_, c| c.tick() == Some(1)));
    assert_eq!(alice.predicted_center_mm(), Some([10, 0, 0]));
}

#[test]
fn max_connections_rejects_excess_authenticated_connections() {
    let id = test_identity();
    let config = ServerServiceConfig {
        max_connections: 1,
        ..manual_service_config(300)
    };
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A), ("bob", SECRET_B)]),
        test_server_config(),
        config,
    );

    // A raw authenticated connection that greets but never joins occupies the
    // single connection slot.
    let raw_connector = connector_for(&id);
    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
    let mut squatter = raw_connector
        .connect(addr, "localhost", &creds, Duration::from_secs(3))
        .expect("raw authenticated connect");
    squatter
        .send_message(&Message::Hello(Hello {
            name: "squatter".to_owned(),
        }))
        .expect("send hello");
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().accepted == 1
            && server.connection_count() == 1
            && server.stats().handshakes == 1
    }));
    assert!(server.clients().is_empty());

    // A second client authenticates fine at the TLS layer, but the service
    // closes the excess connection immediately: the join never succeeds.
    let blocked = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "bob", psk_auth("bob", SECRET_B))
    });
    // The close can reach the client while it writes Hello/Join or reads Welcome.
    match blocked {
        Err(NetServiceError::Protocol(reason)) => {
            assert_eq!(reason, "server closed the connection during join");
        }
        Err(NetServiceError::Secure(SecureError::Io(error))) => {
            assert_eq!(error.kind(), ErrorKind::BrokenPipe);
        }
        Err(error) => panic!("unexpected connection error: {error}"),
        Ok(_) => panic!("the excess connection joined"),
    }
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().connections_rejected == 1
    }));
    assert_eq!(server.stats().accepted, 2);
    assert_eq!(server.stats().auth_failures, 0);
    assert_eq!(server.stats().joins, 0);
    assert_eq!(server.connection_count(), 1);
    assert!(server.online_clients().is_empty());

    // Dropping the squatter frees the slot for a real client.
    drop(squatter);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.connection_count() == 0
    }));
    let mut bob = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "bob", psk_auth("bob", SECRET_B))
    })
    .expect("bob joins once a slot is free");
    assert_eq!(bob.state(), ClientState::Joined);
    assert_eq!(bob.client_id(), Some(ClientId::new(1)));
    let input = bob.send_input([300, 0, 0]).expect("bob input");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut bob, |_, c| c.tick() == Some(1)));
}

#[test]
fn oversized_frame_closes_only_the_offending_connection() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A), ("mallory", SECRET_B)]),
        test_server_config(),
        manual_service_config(300),
    );
    let mut alice = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");

    // A raw peer with a permissive local outbound cap that sends a frame
    // larger than the server's inbound limit (the server's snapshot-sized
    // `SecureConfig::limits`).
    let big_limits = Limits {
        max_frame_bytes: 64 * 1024,
        max_players: 512,
        ..Limits::default()
    };
    let raw_connector = SecureConnector::new_with_config(
        &id.cert_pem,
        SecureConfig {
            limits: big_limits,
            ..connector_secure_config(&ServerConfig::default())
        },
    )
    .expect("raw connector");
    let mallory = AuthCredentials::new("mallory", SECRET_B).unwrap();
    let mut raw = raw_connector
        .connect(addr, "localhost", &mallory, Duration::from_secs(3))
        .expect("raw authenticated connect");
    let players: Vec<PlayerSnapshot> = (0..300u64)
        .map(|index| PlayerSnapshot {
            client: ClientId::new(index + 1),
            body: index + 1,
            center_mm: [0, 0, 0],
            velocity_mm_s: [0, 0, 0],
            last_seq: 0,
            connected: true,
        })
        .collect();
    let oversize = Message::Snapshot(Snapshot {
        client: ClientId::new(1),
        session: SessionToken::new(1),
        tick: 0,
        snapshot_seq: 1,
        players,
    });
    let encoded = trit_link::encode(&oversize);
    assert!(
        encoded.len() > ServerConfig::default().max_snapshot_bytes,
        "crafted frame of {} bytes should exceed the server limit",
        encoded.len()
    );
    assert!(raw.send_message(&oversize).is_ok());

    // The server counts the framing error, closes only that connection and
    // keeps the session of alice untouched.
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().connection_errors == 1
    }));
    assert_eq!(server.stats().disconnected, 1);
    assert_eq!(server.stats().joins, 1);
    assert_eq!(server.stats().rejects, 0);
    assert_eq!(server.online_clients(), vec![ClientId::new(1)]);
    assert_eq!(server.connection_count(), 1);
    assert!(
        drive_until(|| raw_connection_ended(&mut raw)),
        "the offending raw connection should be closed"
    );

    // Alice still plays normally.
    let input = alice.send_input([600, 0, 0]).expect("alice input");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    let report = server.step_once().expect("tick");
    assert_eq!(report.ticks, 1);
    assert!(pump_until(&mut server, &mut alice, |_, c| c.tick() == Some(1)));
    assert_eq!(alice.predicted_center_mm(), Some([10, 0, 0]));
    assert_eq!(alice.replica().players().len(), 1);
}

#[test]
fn raw_peer_protocol_and_cross_session_messages_are_rejected() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A), ("mallory", SECRET_B)]),
        test_server_config(),
        manual_service_config(300),
    );
    let mut alice = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");
    let alice_client = alice.client_id().unwrap();
    let alice_session = alice.session().unwrap();
    assert_eq!(alice_client, ClientId::new(1));
    assert_eq!(alice_session, SessionToken::new(1));

    // A raw authenticated peer drives the link protocol frame by frame.
    let raw_connector = connector_for(&id);
    let mallory = AuthCredentials::new("mallory", SECRET_B).unwrap();
    let mut raw = raw_connector
        .connect(addr, "localhost", &mallory, Duration::from_secs(3))
        .expect("raw authenticated connect");

    // Helper: send one crafted frame and read the server's single reply.
    let expect_reject = |server: &mut ServerService,
                         raw: &mut trit_secure::SecureConnection,
                         frame: Message,
                         expected_code: RejectCode,
                         expected_client: ClientId| {
        raw.send_message(&frame).expect("send crafted frame");
        let reply = run_while_driving_server(server, || raw_recv_message(raw));
        match reply {
            Message::Reject(reject) => {
                assert_eq!(reject.code, expected_code);
                assert_eq!(reject.client, expected_client);
                assert_eq!(reject.detail, expected_code.message());
            }
            other => panic!("expected Reject({expected_code}), got {other:?}"),
        }
    };

    // Before joining, the authenticated raw connection cannot drive alice's
    // session either: session-addressed messages are refused outright.
    expect_reject(
        &mut server,
        &mut raw,
        Message::Input(Input {
            client: alice_client,
            session: alice_session,
            seq: 1,
            velocity_mm_s: [600, 0, 0],
            action: Action::None,
        }),
        RejectCode::UnexpectedMessage,
        ClientId::NONE,
    );
    expect_reject(
        &mut server,
        &mut raw,
        Message::Ack(Ack {
            client: alice_client,
            session: alice_session,
            tick: 0,
        }),
        RejectCode::UnexpectedMessage,
        ClientId::NONE,
    );
    expect_reject(
        &mut server,
        &mut raw,
        Message::Leave(Leave {
            client: alice_client,
            session: alice_session,
        }),
        RejectCode::UnexpectedMessage,
        ClientId::NONE,
    );
    assert_eq!(server.stats().inputs, 0);
    assert_eq!(server.stats().leaves, 0);

    // The raw peer greets and joins, driving the link protocol frame by frame.
    raw.send_message(&Message::Hello(Hello {
        name: "mallory".to_owned(),
    }))
    .expect("hello");
    raw.send_message(&Message::Join(Join {
        client: ClientId::NONE,
        name: "mallory".to_owned(),
    }))
    .expect("join");
    let (first, second) = run_while_driving_server(&mut server, || {
        (raw_recv_message(&mut raw), raw_recv_message(&mut raw))
    });
    let Message::Welcome(welcome) = first else {
        panic!("expected Welcome, got {first:?}");
    };
    assert!(matches!(second, Message::Snapshot(_)));
    assert_eq!(welcome.client, ClientId::new(2));
    assert_eq!(welcome.session, SessionToken::new(2));
    assert_ne!(welcome.client, alice_client);

    // Server-to-client message type sent by a client.
    expect_reject(
        &mut server,
        &mut raw,
        Message::Snapshot(Snapshot {
            client: welcome.client,
            session: welcome.session,
            tick: 0,
            snapshot_seq: 1,
            players: Vec::new(),
        }),
        RejectCode::UnexpectedMessage,
        welcome.client,
    );
    // A second Join on an already joined connection.
    expect_reject(
        &mut server,
        &mut raw,
        Message::Join(Join {
            client: ClientId::NONE,
            name: "again".to_owned(),
        }),
        RejectCode::UnexpectedMessage,
        welcome.client,
    );
    // The raw peer tries to drive alice's session with her (guessable) client
    // id and session token: the service binding check refuses every frame and
    // nothing reaches the authority.
    expect_reject(
        &mut server,
        &mut raw,
        Message::Input(Input {
            client: alice_client,
            session: alice_session,
            seq: 1,
            velocity_mm_s: [600, 0, 0],
            action: Action::None,
        }),
        RejectCode::BadSession,
        alice_client,
    );
    expect_reject(
        &mut server,
        &mut raw,
        Message::Ack(Ack {
            client: alice_client,
            session: alice_session,
            tick: 0,
        }),
        RejectCode::BadSession,
        alice_client,
    );
    expect_reject(
        &mut server,
        &mut raw,
        Message::Leave(Leave {
            client: alice_client,
            session: alice_session,
        }),
        RejectCode::BadSession,
        alice_client,
    );
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().rejects == 8
    }));
    assert_eq!(server.stats().inputs, 0);
    // Only alice's own ack of her join snapshot ever reached the authority;
    // the raw peer's forged ack for alice's session was refused before that.
    assert_eq!(server.stats().acks, 1);
    assert_eq!(server.stats().leaves, 0);
    assert_eq!(server.stats().joins, 2);
    assert_eq!(
        server.online_clients(),
        vec![ClientId::new(1), ClientId::new(2)]
    );

    // Alice's session is intact and her input with sequence 1 is accepted.
    let input = alice.send_input([600, 0, 0]).expect("alice input");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    let report = server.step_once().expect("tick");
    assert_eq!(report.ticks, 1);
    assert_eq!(report.command_acks, 1);
    assert!(pump_until(&mut server, &mut alice, |_, c| c.tick() == Some(1)));
    let own = alice.replica().player(alice_client).expect("own player");
    assert_eq!(own.center_mm, [10, 0, 0]);
    assert_eq!(own.last_seq, 1);
    // Mallory's body was never moved by the forged input.
    let mallory_player = alice.replica().player(ClientId::new(2)).expect("peer");
    assert_eq!(mallory_player.center_mm, [1_000, 0, 0]);
    assert_eq!(mallory_player.last_seq, 0);

    // The raw peer leaves with its own credentials: immediate removal.
    raw.send_message(&Message::Leave(Leave {
        client: welcome.client,
        session: welcome.session,
    }))
    .expect("own leave");
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().leaves == 1
    }));
    assert_eq!(server.online_clients(), vec![ClientId::new(1)]);
}

#[test]
fn auth_failures_are_counted_and_server_keeps_serving() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A)]),
        test_server_config(),
        manual_service_config(300),
    );

    // Wrong PSK secret for an existing user.
    let wrong = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_WRONG))
    });
    assert!(
        matches!(wrong, Err(NetServiceError::Auth(_))),
        "unexpected: {:?}",
        wrong.err()
    );
    // Unknown username.
    let unknown = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "mallory", psk_auth("mallory", SECRET_A))
    });
    assert!(
        matches!(unknown, Err(NetServiceError::Auth(_))),
        "unexpected: {:?}",
        unknown.err()
    );
    // Cleartext garbage on the TLS port: the handshake fails and is counted.
    {
        let mut tcp = TcpStream::connect(addr).expect("tcp connect");
        let _ = tcp.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    }
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().auth_failures >= 3
    }));
    assert_eq!(server.stats().accepted, 0);
    assert_eq!(server.stats().joins, 0);
    assert_eq!(server.connection_count(), 0);
    assert!(!server.is_closed());

    // The server keeps serving: a valid client joins and plays.
    let mut alice = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("valid client after failures");
    assert_eq!(alice.state(), ClientState::Joined);
    assert_eq!(alice.client_id(), Some(ClientId::new(1)));
    assert_eq!(server.stats().joins, 1);
    assert_eq!(server.stats().accepted, 1);
    let input = alice.send_input([600, 0, 0]).expect("input");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_until(&mut server, &mut alice, |_, c| c.tick() == Some(1)));
    assert_eq!(alice.predicted_center_mm(), Some([10, 0, 0]));
    // Sanity: the client prediction config matches the server's default step.
    assert_eq!(alice.prediction_config().dt_ns, DEFAULT_DT_NS);
    assert_eq!(
        ClientServiceConfig::default()
            .prediction
            .unwrap_or_else(|| trit_predict::PredictionConfig::from_server_config(
                &ServerConfig::default()
            )
            .unwrap())
            .dt_ns,
        DEFAULT_DT_NS
    );
}

#[test]
fn disconnect_all_and_shutdown_clean_up_sessions_and_clients() {
    let id = test_identity();
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A), ("bob", SECRET_B)]),
        test_server_config(),
        manual_service_config(50),
    );
    let mut alice = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");
    let mut bob = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "bob", psk_auth("bob", SECRET_B))
    })
    .expect("bob joins");
    assert_eq!(server.connection_count(), 2);
    assert_eq!(
        server.online_clients(),
        vec![ClientId::new(1), ClientId::new(2)]
    );

    // disconnect_all closes both connections and applies the lease policy.
    assert_eq!(server.disconnect_all().expect("disconnect all"), 2);
    assert_eq!(server.connection_count(), 0);
    assert!(server.online_clients().is_empty());
    assert_eq!(server.lease_count(), 2);
    assert_eq!(server.stats().leases_created, 2);
    assert_eq!(server.stats().disconnected, 2);
    assert_eq!(server.server().client_count(), 2);
    assert_eq!(
        server
            .clients()
            .iter()
            .filter(|client| !client.connected && client.lease.is_some())
            .count(),
        2
    );

    // Both clients observe the closed transport as a reconnectable disconnect.
    assert!(drive_until(|| {
        if alice.state() == ClientState::Joined {
            let _ = alice.poll(Duration::from_millis(10));
        }
        if bob.state() == ClientState::Joined {
            let _ = bob.poll(Duration::from_millis(10));
        }
        alice.state() == ClientState::Disconnected && bob.state() == ClientState::Disconnected
    }));
    assert_eq!(alice.state(), ClientState::Disconnected);
    assert_eq!(bob.state(), ClientState::Disconnected);
    assert!(alice.disconnect_info().unwrap().can_reconnect);
    assert!(bob.disconnect_info().unwrap().can_reconnect);

    // Leased sessions stay in the authority until expiry or shutdown.
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert_eq!(server.lease_count(), 2);
    assert_eq!(server.server().client_count(), 2);

    // shutdown removes every session, lease and background thread; it is
    // idempotent and closes the service for further calls.
    let stats = server.shutdown().expect("shutdown");
    assert_eq!(stats.leases_created, 2);
    assert!(server.is_closed());
    assert_eq!(server.server().client_count(), 0);
    assert_eq!(server.lease_count(), 0);
    assert!(server.clients().is_empty());
    assert_eq!(server.connection_count(), 0);
    assert_eq!(server.shutdown().expect("shutdown again"), stats);
    assert!(matches!(
        server.poll(Duration::ZERO),
        Err(NetServiceError::Closed)
    ));
    assert!(matches!(server.step_once(), Err(NetServiceError::Closed)));
    assert!(matches!(
        server.disconnect_all(),
        Err(NetServiceError::Closed)
    ));
    let flag = std::sync::atomic::AtomicBool::new(true);
    assert!(matches!(server.run(&flag), Err(NetServiceError::Closed)));
    // Dropping an already shut down service is a harmless no-op.
    drop(server);
}

#[test]
fn new_with_world_keeps_the_world_tick_count() {
    let id = test_identity();
    let server_config = test_server_config();
    let secure = trit_secure::SecureServer::bind_with_config(
        "127.0.0.1:0",
        server_identity(&id),
        psk_store(&[("alice", SECRET_A)]),
        server_secure_config(&server_config),
    )
    .expect("bind secure server");
    let addr = secure.local_addr().expect("local addr");
    let mut world = trit_world::World::default();
    for _ in 0..3 {
        let _ = world.tick(server_config.dt_ns);
    }
    assert_eq!(world.ticks(), 3);
    let mut service =
        ServerService::new_with_world(secure, server_config, manual_service_config(300), world)
            .expect("service with world");
    assert_eq!(service.current_tick(), 3);
    assert_eq!(service.local_addr().unwrap(), addr);

    // A client joining now is welcomed at the world's starting tick.
    let mut client = run_while_driving_server(&mut service, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");
    assert_eq!(client.welcome().unwrap().tick, 3);
    assert_eq!(client.tick(), Some(3));
    let input = client.send_input([600, 0, 0]).expect("input");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        service.poll(Duration::from_millis(2)).unwrap();
        service.stats().inputs == 1
    }));
    let report = service.step_once().expect("tick");
    assert_eq!(report.ticks, 1);
    assert_eq!(service.current_tick(), 4);
    assert!(pump_until(&mut service, &mut client, |_, c| c.tick() == Some(4)));
    assert_eq!(client.predicted_center_mm(), Some([10, 0, 0]));
}

#[test]
fn slow_consumer_is_disconnected_while_other_clients_keep_playing() {
    let id = test_identity();
    let server_config = test_server_config();
    let service_config = ServerServiceConfig {
        outbox_capacity: trit_netsvc::MAX_FRAMES_PER_POLL,
        ..manual_service_config(300)
    };
    let (mut server, addr) = start_psk_server(
        &id,
        psk_store(&[("alice", SECRET_A), ("mallory", SECRET_B)]),
        server_config,
        service_config,
    );
    let mut alice = run_while_driving_server(&mut server, || {
        connect_client(&id, addr, "alice", psk_auth("alice", SECRET_A))
    })
    .expect("alice joins");

    // A second authenticated peer joins and then never reads again.
    let raw_connector = connector_for(&id);
    let mallory = AuthCredentials::new("mallory", SECRET_B).unwrap();
    let mut raw = raw_connector
        .connect(addr, "localhost", &mallory, Duration::from_secs(3))
        .expect("raw connect");
    raw.send_message(&Message::Hello(Hello {
        name: "mallory".to_owned(),
    }))
    .expect("hello");
    raw.send_message(&Message::Join(Join {
        client: ClientId::NONE,
        name: "mallory".to_owned(),
    }))
    .expect("join");
    run_while_driving_server(&mut server, || {
        (raw_recv_message(&mut raw), raw_recv_message(&mut raw))
    });
    assert_eq!(
        server.online_clients(),
        vec![ClientId::new(1), ClientId::new(2)]
    );

    // One snapshot per tick: a batch fits even if alice's worker hasn't run.
    // Fill a whole poll so alice returns at the frame limit instead of waiting
    // on an empty socket after each short burst. Only mallory falls behind.
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline && server.connection_count() == 2 {
        for _ in 0..trit_netsvc::MAX_FRAMES_PER_POLL {
            assert_eq!(server.step_once().expect("tick").ticks, 1);
        }
        let report = alice
            .poll(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        assert!(!report.disconnected);
        assert_eq!(alice.tick(), Some(server.current_tick()));
        server.poll(Duration::ZERO).unwrap();
    }
    let stats = server.stats();
    assert!(
        stats.backpressure_disconnects + stats.connection_errors >= 1,
        "the non-reading peer was never disconnected: {stats:?}"
    );
    assert_eq!(server.stats().connections_rejected, 0);
    assert_eq!(server.stats().leaves, 0);
    assert_eq!(server.online_clients(), vec![ClientId::new(1)]);
    // The slow peer's session is retained as a lease (lease_ticks > 0).
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.lease_count() == 1
    }));
    let mut leases = server.leases();
    let lease = leases.remove(0);
    assert_eq!(lease.client, ClientId::new(2));
    assert_eq!(lease.identity, "mallory");
    assert_eq!(lease.name, "mallory");

    // Alice is unaffected: she still predicts, ticks and reconciles.
    let before = server.current_tick();
    let input = alice
        .send_input([600, 0, 0])
        .expect("alice input after peer backpressure");
    assert_eq!(input.seq, 1);
    assert!(drive_until(|| {
        server.poll(Duration::from_millis(2)).unwrap();
        server.stats().inputs == 1
    }));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert_eq!(server.step_once().unwrap().ticks, 1);
    let target = before + 2;
    assert!(
        drive_until(|| {
            let _ = alice.poll(Duration::from_millis(10)).unwrap();
            alice.tick() == Some(target)
        }),
        "alice never received tick {target}; last tick is {:?}",
        alice.tick()
    );
    let own = alice
        .replica()
        .player(ClientId::new(1))
        .expect("own player");
    assert!(own.center_mm[0] >= 10, "alice should have moved: {own:?}");
    assert_eq!(server.online_clients(), vec![ClientId::new(1)]);
    assert_eq!(server.connection_count(), 1);
}
