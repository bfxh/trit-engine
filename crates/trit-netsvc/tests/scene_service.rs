//! Loopback tests of the generic scene service protocol, server replication,
//! filtering, sessions, input handling, limits and malformed-frame handling.

mod common;
mod scene_common;

use std::thread;
use std::time::{Duration, Instant};

use common::*;
use scene_common::*;
use trit_netcode::{
    compute_delta, encode_delta, encode_full, DecodedSnapshot, NetcodeError, ReplicationSnapshot,
};
use trit_netsvc::{
    encode_raw_frame, read_client_message, send_server_message, ClientMessage, ClientState,
    ReplicationFilter, ResourceInputHandler, SceneCarrierReader, SceneClientId, SceneNetError,
    SceneRejectCode, SceneRejection, SceneServerConfig, SceneServerService, SceneSessionToken,
    SceneSnapshot, SceneWelcome, ServerMessage, KIND_INPUT, MAX_SCENE_FRAME_BYTES,
};
use trit_scene::{ComponentValue, Scene, Transform};
use trit_scene_runtime::{Order, Stage, SystemContext, SystemError};

fn send_and_expect_reject(
    server: &mut SceneServerService,
    peer: &mut RawScenePeer,
    message: &ClientMessage,
    session: SceneSessionToken,
) -> SceneRejection {
    peer.send(message, session);
    let reply = run_while_driving_scene_server(server, || peer.recv());
    match reply {
        ServerMessage::Reject(rejection) => rejection,
        other => panic!("expected Reject, got {other:?}"),
    }
}

#[test]
fn psk_client_join_full_snapshot_and_delta_roundtrip() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let e1 = runtime.scene_mut().spawn();
    runtime
        .scene_mut()
        .set_transform(e1, Transform::from_translation([10, 20, 30]))
        .unwrap();
    runtime
        .scene_mut()
        .set_component(e1, "team", ComponentValue::Int(1))
        .unwrap();
    runtime
        .scene_mut()
        .set_component(e1, "secret", ComponentValue::Text("hidden".to_owned()))
        .unwrap();
    let e2 = runtime.scene_mut().spawn();
    runtime
        .scene_mut()
        .set_component(e2, "team", ComponentValue::Int(2))
        .unwrap();

    let filter = ReplicationFilter::without(["secret"]).unwrap();
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config_with(50, filter.clone()),
        Box::new(ResourceInputHandler::new()),
    );
    let filtered_snapshot = |server: &SceneServerService| {
        filter
            .build_snapshot(server.runtime().scene(), server.current_tick())
            .expect("filtered snapshot")
    };

    let mut client = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            scene_client_config(None),
        )
    })
    .expect("alice joins");
    assert_eq!(client.state(), ClientState::Joined);
    let welcome = client.welcome().expect("welcome").clone();
    assert_eq!(welcome.client_id, SceneClientId::new(1).unwrap());
    assert_eq!(welcome.session, SceneSessionToken::new(1).unwrap());
    assert!(!welcome.resumed);
    assert_eq!(welcome.tick, 0);
    assert_eq!(client.tick(), 0);
    assert_eq!(client.client_id(), Some(SceneClientId::new(1).unwrap()));
    assert_eq!(client.session(), Some(SceneSessionToken::new(1).unwrap()));

    // The welcome snapshot is the filtered runtime scene; `secret` is absent.
    let expected = filtered_snapshot(&server);
    assert_eq!(client.replicated(), &expected);
    let components = client.entity_components(e1).expect("entity 1 replicated");
    assert!(components.contains_key("transform"));
    assert!(components.contains_key("team"));
    assert!(!components.contains_key("secret"));
    assert!(client.entity_components(e2).unwrap().contains_key("team"));
    let stats = server.stats();
    assert_eq!(stats.joins, 1);
    assert_eq!(stats.reconnects, 0);
    assert!(stats.snapshots_sent >= 1);
    assert!(stats.snapshot_full >= 1);
    assert_eq!(stats.snapshot_delta, 0);

    // The ack sent inside `connect` is processed by the server.
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks >= 1));
    let info = server.client(welcome.client_id).unwrap();
    assert_eq!(info.acked_tick, Some(0));
    assert!(!info.force_full);
    assert_eq!(info.last_sent_tick, 0);

    // Tick 1: change `team`; alice acked tick 0, so she receives a delta.
    server
        .runtime_mut()
        .scene_mut()
        .set_component(e1, "team", ComponentValue::Int(7))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.tick_failures, 0);
    assert_eq!(report.snapshot_delta, 1);
    assert_eq!(report.snapshot_full, 0);
    assert_eq!(report.snapshots_sent, 1);
    assert_eq!(server.current_tick(), 1);
    assert_eq!(server.last_snapshot_tick(), Some(1));
    assert!(pump_scene_until(&mut server, &mut client, |_, c| c.tick() == 1));
    assert_eq!(client.replicated(), &filtered_snapshot(&server));
    assert_eq!(
        replicated_component(client.replicated(), e1, "team"),
        Some(&ComponentValue::Int(7))
    );
    assert_eq!(client.last_ack_sent_tick(), Some(1));
    // Tick 2 must use the baseline the client just applied, not tick 0.
    assert!(drive_scene_server_until(&mut server, |s| {
        s.client(welcome.client_id).unwrap().acked_tick == Some(1)
    }));

    // Ticks 2 and 3 continue with deltas and round-trip every ack.
    for tick in 2..=3u64 {
        server
            .runtime_mut()
            .scene_mut()
            .set_component(e1, "team", ComponentValue::Int(tick as i64))
            .unwrap();
        let report = server.step_once().unwrap();
        assert_eq!(report.ticks, 1);
        assert_eq!(report.snapshot_delta, 1);
        assert_eq!(report.snapshot_full, 0);
        assert!(pump_scene_until(&mut server, &mut client, |_, c| c.tick() == tick));
        assert_eq!(client.replicated(), &filtered_snapshot(&server));
        assert!(drive_scene_server_until(&mut server, |s| s.stats().acks > tick));
        assert_eq!(
            server.client(welcome.client_id).unwrap().acked_tick,
            Some(tick)
        );
    }
    assert_eq!(server.stats().joins, 1);
    assert_eq!(server.stats().reconnects, 0);
    assert_eq!(server.stats().snapshot_full, 1);
    assert_eq!(server.stats().snapshot_delta, 3);
}

#[test]
fn raw_wire_delta_smaller_than_full_ack_ordering_and_request_full() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let e1 = spawn_entity(&mut runtime, [5, 0, 0]);
    runtime
        .scene_mut()
        .set_component(e1, "score", ComponentValue::Int(1))
        .unwrap();
    let filter = ReplicationFilter::all();
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(50),
        Box::new(ResourceInputHandler::new()),
    );
    let mut raw = RawScenePeer::connect(&id, addr, psk_auth("alice", SECRET_A));
    let (welcome, joined) = run_while_driving_scene_server(&mut server, || raw.join("alice"));
    assert_eq!(welcome.client_id, SceneClientId::new(1).unwrap());
    assert_eq!(welcome.session, SceneSessionToken::new(1).unwrap());
    assert!(!welcome.resumed);
    assert_eq!(welcome.tick, 0);
    assert_eq!(
        joined,
        filter.build_snapshot(server.runtime().scene(), 0).unwrap()
    );
    let session = welcome.session;

    raw.send(&ClientMessage::Ack { tick: 0 }, session);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));
    assert_eq!(server.clients()[0].acked_tick, Some(0));

    // Tick 1: a single changed component -> delta, strictly smaller than the
    // full encoding of the same snapshot.
    server
        .runtime_mut()
        .scene_mut()
        .set_component(e1, "score", ComponentValue::Int(42))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.snapshot_delta, 1);
    assert_eq!(report.snapshot_full, 0);
    let ServerMessage::Snapshot(tick1) = raw.recv() else {
        panic!("expected snapshot for tick 1");
    };
    assert_eq!(tick1.tick, 1);
    assert_eq!(tick1.acked_input_seq, 0);
    let DecodedSnapshot::Delta(delta1) = decode_snapshot(&tick1) else {
        panic!("expected a delta snapshot");
    };
    assert_eq!(delta1.base_tick, 0);
    assert_eq!(delta1.tick, 1);
    let replicated1 = delta1.apply(&joined).expect("delta applies to base");
    let server_tick1 = filter.build_snapshot(server.runtime().scene(), 1).unwrap();
    assert_eq!(replicated1, server_tick1);
    let full_bytes = encode_full(&server_tick1).unwrap();
    assert!(
        tick1.encoded.len() < full_bytes.len(),
        "delta ({} bytes) must be smaller than full ({} bytes)",
        tick1.encoded.len(),
        full_bytes.len()
    );

    // Ack ordering: a future ack, a duplicate/older ack and then the right ack
    // are all counted; only the in-range ack advances `acked_tick`.
    raw.send(&ClientMessage::Ack { tick: 999 }, session);
    raw.send(&ClientMessage::Ack { tick: 0 }, session);
    raw.send(&ClientMessage::Ack { tick: 1 }, session);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 4));
    let info = server
        .client(SceneClientId::new(1).unwrap())
        .expect("alice info");
    assert_eq!(info.acked_tick, Some(1));
    assert!(!info.force_full);
    assert_eq!(info.last_sent_tick, 1);

    // Tick 2: delta against tick 1.
    server
        .runtime_mut()
        .scene_mut()
        .set_component(e1, "score", ComponentValue::Int(43))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.snapshot_delta, 1);
    let ServerMessage::Snapshot(tick2) = raw.recv() else {
        panic!("expected snapshot for tick 2");
    };
    let DecodedSnapshot::Delta(delta2) = decode_snapshot(&tick2) else {
        panic!("expected delta snapshot for tick 2");
    };
    assert_eq!(delta2.base_tick, 1);
    let replicated2 = delta2.apply(&replicated1).expect("delta 2 applies");
    assert_eq!(
        replicated2,
        filter.build_snapshot(server.runtime().scene(), 2).unwrap()
    );

    // RequestFull: immediate full snapshot of the latest tick, no next tick
    // required.
    raw.send(&ClientMessage::RequestFull, session);
    let reply = run_while_driving_scene_server(&mut server, || raw.recv());
    let ServerMessage::Snapshot(full_reply) = reply else {
        panic!("expected full snapshot reply, got {reply:?}");
    };
    assert_eq!(full_reply.tick, 2);
    let DecodedSnapshot::Full(full_snapshot) = decode_snapshot(&full_reply) else {
        panic!("expected full snapshot reply");
    };
    assert_eq!(full_snapshot, replicated2);
    assert_eq!(server.stats().request_full, 1);
    assert_eq!(server.clients()[0].last_sent_tick, 2);

    // Acking the full reply clears `force_full`, so tick 3 is a delta again.
    raw.send(&ClientMessage::Ack { tick: 2 }, session);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 5));
    assert!(!server.clients()[0].force_full);
    server
        .runtime_mut()
        .scene_mut()
        .set_component(e1, "score", ComponentValue::Int(44))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.snapshot_delta, 1);
    let ServerMessage::Snapshot(tick3) = raw.recv() else {
        panic!("expected snapshot for tick 3");
    };
    let DecodedSnapshot::Delta(delta3) = decode_snapshot(&tick3) else {
        panic!("expected delta snapshot for tick 3");
    };
    assert_eq!(delta3.base_tick, 2);
    assert_eq!(
        delta3.apply(&replicated2).unwrap(),
        filter.build_snapshot(server.runtime().scene(), 3).unwrap()
    );
}

#[test]
fn password_auth_join_and_wrong_password_is_rejected() {
    let id = test_identity();
    let runtime = new_scene_runtime(SCENE_DT_NS);
    let (mut server, addr) = start_scene_server_password(
        &id,
        &[("alice", PASSWORD_A)],
        runtime,
        scene_manual_config(50),
        Box::new(ResourceInputHandler::new()),
    );

    let rejected = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            password_auth("alice", PASSWORD_WRONG),
            scene_client_config(None),
        )
    });
    assert!(
        matches!(rejected, Err(SceneNetError::Auth(_))),
        "unexpected: {:?}",
        rejected.err()
    );
    assert!(drive_scene_server_until(&mut server, |s| s
        .stats()
        .auth_failures
        >= 1));
    assert_eq!(server.stats().joins, 0);
    assert!(server.clients().is_empty());
    assert!(server.online_clients().is_empty());

    let mut client = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            password_auth("alice", PASSWORD_A),
            scene_client_config(None),
        )
    })
    .expect("password join succeeds");
    assert_eq!(client.state(), ClientState::Joined);
    assert_eq!(client.client_id(), Some(SceneClientId::new(1).unwrap()));
    assert_eq!(client.session(), Some(SceneSessionToken::new(1).unwrap()));
    assert!(!client.welcome().unwrap().resumed);
    assert_eq!(client.welcome().unwrap().tick, 0);
    let stats = server.stats();
    assert_eq!(stats.joins, 1);
    assert!(stats.auth_failures >= 1);
    assert_eq!(stats.accepted, 1);
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert!(pump_scene_until(&mut server, &mut client, |_, c| c.tick() == 1));
}

#[test]
fn replication_filter_rules_and_empty_entities() {
    let mut scene = Scene::new();
    let visible = scene.spawn();
    scene
        .set_transform(visible, Transform::from_translation([1, 2, 3]))
        .unwrap();
    scene
        .set_component(visible, "team", ComponentValue::Int(4))
        .unwrap();
    let hidden = scene.spawn();
    scene
        .set_component(hidden, "secret", ComponentValue::Int(9))
        .unwrap();

    // Invalid component names and oversized lists are rejected.
    for bad in ["", "Transform", "bad name", "a/b", &"a".repeat(65)] {
        assert!(matches!(
            ReplicationFilter::only([bad]),
            Err(SceneNetError::Config(_))
        ));
        assert!(matches!(
            ReplicationFilter::without([bad]),
            Err(SceneNetError::Config(_))
        ));
    }
    let too_many: Vec<String> = (0..=trit_netsvc::MAX_REPLICATION_FILTER_NAMES)
        .map(|index| format!("c{index}"))
        .collect();
    assert!(matches!(
        ReplicationFilter::only(too_many),
        Err(SceneNetError::Config(_))
    ));

    // `only` keeps every entity; entities without matching components are
    // kept with an empty component map.
    let only = ReplicationFilter::only(["transform"]).unwrap();
    let only_snapshot = only.build_snapshot(&scene, 3).unwrap();
    assert_eq!(only_snapshot.tick, 3);
    assert_eq!(only_snapshot.len(), 2);
    let visible_components = only_snapshot.get(visible).unwrap();
    assert_eq!(visible_components.len(), 1);
    assert!(visible_components.contains_key("transform"));
    assert!(only_snapshot.get(hidden).unwrap().is_empty());

    // `without` removes only the listed component names.
    let without = ReplicationFilter::without(["secret"]).unwrap();
    let without_snapshot = without.build_snapshot(&scene, 4).unwrap();
    assert_eq!(without_snapshot.len(), 2);
    assert!(without_snapshot.get(visible).unwrap().contains_key("team"));
    assert!(without_snapshot.get(hidden).unwrap().is_empty());

    // `all` replicates everything.
    let all_snapshot = ReplicationFilter::all().build_snapshot(&scene, 5).unwrap();
    assert_eq!(
        all_snapshot.get(hidden).unwrap().get("secret"),
        Some(&ComponentValue::Int(9))
    );
    assert!(all_snapshot.get(visible).unwrap().contains_key("team"));
    // Entity order is ascending and components are sorted by name.
    let ids: Vec<u64> = all_snapshot.entities().keys().map(|id| id.get()).collect();
    assert_eq!(ids, vec![visible.get(), hidden.get()]);
    let names: Vec<&str> = all_snapshot
        .get(visible)
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(names, vec!["team", "transform"]);
}

#[test]
fn replication_overflow_records_error_and_skips_snapshot() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    for _ in 0..=trit_netcode::MAX_SNAPSHOT_ENTITIES {
        let _ = runtime.scene_mut().spawn();
    }
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(50),
        Box::new(ResourceInputHandler::new()),
    );
    let mut raw = RawScenePeer::connect(&id, addr, psk_auth("alice", SECRET_A));
    raw.send(
        &ClientMessage::Join {
            name: "alice".to_owned(),
        },
        SceneSessionToken::NONE,
    );
    let reply = run_while_driving_scene_server(&mut server, || raw.recv());
    match reply {
        ServerMessage::Reject(rejection) => {
            assert_eq!(rejection.code, SceneRejectCode::Unavailable);
            assert_eq!(rejection.seq, None);
        }
        other => panic!("expected Unavailable reject, got {other:?}"),
    }
    assert!(server.clients().is_empty());
    assert_eq!(server.stats().joins, 0);
    assert_eq!(server.stats().errors, 1);
    assert!(server.last_error().is_some());

    // The runtime tick still advances, but replication fails and no snapshot
    // is queued; the service keeps running.
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.tick_failures, 0);
    assert_eq!(report.errors, 1);
    assert_eq!(report.snapshots_sent, 0);
    assert_eq!(server.current_tick(), 1);
    assert!(server
        .last_error()
        .expect("replication error recorded")
        .contains("replication"));
    assert_eq!(server.stats().errors, 2);
    assert!(matches!(
        ReplicationFilter::all().build_snapshot(server.runtime().scene(), 1),
        Err(SceneNetError::Netcode(NetcodeError::TooManyEntities { .. }))
    ));
}

#[test]
fn two_clients_have_independent_baselines() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let e1 = spawn_entity(&mut runtime, [0, 0, 0]);
    runtime
        .scene_mut()
        .set_component(e1, "value", ComponentValue::Int(0))
        .unwrap();
    let filter = ReplicationFilter::all();
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A), ("bob", SECRET_B)],
        runtime,
        scene_manual_config(50),
        Box::new(ResourceInputHandler::new()),
    );
    let mut alice = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            scene_client_config(None),
        )
    })
    .expect("alice joins");
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    // Tick 1: alice gets a delta against tick 0.
    server
        .runtime_mut()
        .scene_mut()
        .set_component(e1, "value", ComponentValue::Int(1))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.snapshot_delta, 1);
    assert_eq!(report.snapshot_full, 0);
    assert!(pump_scene_until(&mut server, &mut alice, |_, c| c.tick() == 1));
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 2));

    // Bob joins raw at tick 1: Welcome tick 1 + full snapshot; he does not ack.
    let mut bob = RawScenePeer::connect(&id, addr, psk_auth("bob", SECRET_B));
    let (bob_welcome, bob_tick1) = run_while_driving_scene_server(&mut server, || bob.join("bob"));
    assert_eq!(bob_welcome.client_id, SceneClientId::new(2).unwrap());
    assert_eq!(bob_welcome.session, SceneSessionToken::new(2).unwrap());
    assert!(!bob_welcome.resumed);
    assert_eq!(bob_welcome.tick, 1);
    assert_eq!(bob_tick1.tick, 1);
    assert_eq!(
        replicated_component(&bob_tick1, e1, "value"),
        Some(&ComponentValue::Int(1))
    );

    // Tick 2: alice delta against tick 1, bob full (force_full until an ack).
    server
        .runtime_mut()
        .scene_mut()
        .set_component(e1, "value", ComponentValue::Int(2))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.snapshot_delta, 1);
    assert_eq!(report.snapshot_full, 1);
    assert_eq!(report.snapshots_sent, 2);
    let ServerMessage::Snapshot(bob_t2) = bob.recv() else {
        panic!("expected bob snapshot tick 2");
    };
    assert_eq!(bob_t2.tick, 2);
    assert_eq!(bob_t2.acked_input_seq, 0);
    let DecodedSnapshot::Full(bob_full2) = decode_snapshot(&bob_t2) else {
        panic!("bob without ack must receive full snapshots");
    };
    assert_eq!(
        replicated_component(&bob_full2, e1, "value"),
        Some(&ComponentValue::Int(2))
    );
    assert!(pump_scene_until(&mut server, &mut alice, |_, c| c.tick() == 2));
    assert_eq!(
        alice.replicated(),
        &filter.build_snapshot(server.runtime().scene(), 2).unwrap()
    );
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 3));

    // Tick 3: alice delta, bob still full.
    server
        .runtime_mut()
        .scene_mut()
        .set_component(e1, "value", ComponentValue::Int(3))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.snapshot_delta, 1);
    assert_eq!(report.snapshot_full, 1);
    let ServerMessage::Snapshot(bob_t3) = bob.recv() else {
        panic!("expected bob snapshot tick 3");
    };
    let DecodedSnapshot::Full(bob_full3) = decode_snapshot(&bob_t3) else {
        panic!("bob still unacked must receive full snapshots");
    };
    assert_eq!(bob_full3.tick, 3);
    assert!(pump_scene_until(&mut server, &mut alice, |_, c| c.tick() == 3));
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 4));

    // Bob acks tick 3; the next tick is a delta against tick 3 for both.
    bob.send(&ClientMessage::Ack { tick: 3 }, bob_welcome.session);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 5));
    assert_eq!(
        server.client(bob_welcome.client_id).unwrap().acked_tick,
        Some(3)
    );
    server
        .runtime_mut()
        .scene_mut()
        .set_component(e1, "value", ComponentValue::Int(4))
        .unwrap();
    let report = server.step_once().unwrap();
    assert_eq!(report.snapshot_delta, 2);
    assert_eq!(report.snapshot_full, 0);
    let ServerMessage::Snapshot(bob_t4) = bob.recv() else {
        panic!("expected bob snapshot tick 4");
    };
    let DecodedSnapshot::Delta(bob_delta4) = decode_snapshot(&bob_t4) else {
        panic!("bob acked tick 3 and must receive a delta");
    };
    assert_eq!(bob_delta4.base_tick, 3);
    let bob_state4 = bob_delta4.apply(&bob_full3).expect("bob delta applies");
    let server_tick4 = filter.build_snapshot(server.runtime().scene(), 4).unwrap();
    assert_eq!(bob_state4, server_tick4);
    assert!(pump_scene_until(&mut server, &mut alice, |_, c| c.tick() == 4));
    assert_eq!(alice.replicated(), &server_tick4);
}

#[test]
fn slow_client_backpressure_disconnects_only_that_client() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let e1 = spawn_entity(&mut runtime, [0, 0, 0]);
    attach_large_blob(&mut runtime, e1);
    let config = SceneServerConfig {
        outbox_capacity: 8,
        ..scene_manual_config(300)
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A), ("mallory", SECRET_B)],
        runtime,
        config,
        Box::new(ResourceInputHandler::new()),
    );
    let mut alice = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            scene_client_config(None),
        )
    })
    .expect("alice joins");
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    // Raw mallory joins and then never reads or acks; he receives full
    // snapshots (~16 KiB each) on every tick.
    let mut mallory = RawScenePeer::connect(&id, addr, psk_auth("mallory", SECRET_B));
    let (mallory_welcome, _) =
        run_while_driving_scene_server(&mut server, || mallory.join("mallory"));
    assert_eq!(
        server.online_clients(),
        vec![SceneClientId::new(1).unwrap(), mallory_welcome.client_id]
    );

    let deadline = Instant::now() + WAIT;
    let mut closed = false;
    while Instant::now() < deadline {
        let report = server.step_once().expect("tick");
        assert_eq!(report.ticks, 1);
        let _ = server.poll(Duration::ZERO).unwrap();
        // Keep alice in lockstep (ack every tick) so only the non-reading
        // peer accumulates backpressure.
        let tick_now = server.current_tick();
        let mut tries = 0;
        while alice.tick() < tick_now && tries < 8 {
            let _ = alice.poll(Duration::from_millis(20)).unwrap();
            tries += 1;
        }
        if !server.online_clients().contains(&mallory_welcome.client_id) {
            closed = true;
            break;
        }
    }
    assert!(
        closed,
        "the non-reading peer was never disconnected: {:?}",
        server.stats()
    );
    assert!(server.stats().backpressure_disconnects + server.stats().connection_errors >= 1);
    assert_eq!(
        server.online_clients(),
        vec![SceneClientId::new(1).unwrap()]
    );
    assert!(drive_scene_server_until(&mut server, |s| s.lease_count() == 1));
    let lease = server
        .lease(mallory_welcome.client_id)
        .expect("slow peer lease")
        .clone();
    assert_eq!(lease.identity, "mallory");
    assert_eq!(lease.session, mallory_welcome.session);

    // Alice is unaffected: she catches up and keeps playing.
    let target = server.current_tick();
    assert!(
        drive_until(|| {
            let _ = server.poll(Duration::from_millis(2));
            let _ = alice.poll(Duration::from_millis(10)).unwrap();
            alice.tick() == target
        }),
        "alice never caught up to tick {target}; at {}",
        alice.tick()
    );
    let seq = alice
        .send_input(ComponentValue::Int(7))
        .expect("alice input after backpressure");
    assert_eq!(seq, 1);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs == 1));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_scene_until(&mut server, &mut alice, |_, c| c.tick() == target + 1));
    assert_eq!(
        server.online_clients(),
        vec![SceneClientId::new(1).unwrap()]
    );
}

#[test]
fn unjoined_forged_and_cross_session_messages_are_rejected() {
    let id = test_identity();
    let runtime = new_scene_runtime(SCENE_DT_NS);
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A), ("mallory", SECRET_B)],
        runtime,
        scene_manual_config(50),
        Box::new(ResourceInputHandler::new()),
    );
    let mut alice = RawScenePeer::connect(&id, addr, psk_auth("alice", SECRET_A));
    let forged_session = SceneSessionToken::new(999).unwrap();

    // Before joining, no session-addressed message is accepted.
    let rejection = send_and_expect_reject(
        &mut server,
        &mut alice,
        &ClientMessage::Input {
            seq: 1,
            payload: ComponentValue::Int(1),
        },
        forged_session,
    );
    assert_eq!(rejection.code, SceneRejectCode::UnexpectedMessage);
    assert_eq!(rejection.seq, Some(1));
    for (message, session) in [
        (ClientMessage::Ack { tick: 0 }, SceneSessionToken::NONE),
        (ClientMessage::RequestFull, forged_session),
        (ClientMessage::Leave, SceneSessionToken::NONE),
    ] {
        let rejection = send_and_expect_reject(&mut server, &mut alice, &message, session);
        assert_eq!(rejection.code, SceneRejectCode::UnexpectedMessage);
        assert_eq!(rejection.seq, None);
    }
    assert_eq!(server.stats().inputs, 0);
    assert_eq!(server.stats().rejects, 4);
    assert_eq!(server.stats().leaves, 0);
    assert!(server.clients().is_empty());
    assert!(server.runtime().resources().is_empty());

    // Both peers join and receive distinct sessions.
    let (alice_welcome, _) = run_while_driving_scene_server(&mut server, || alice.join("alice"));
    let mut mallory = RawScenePeer::connect(&id, addr, psk_auth("mallory", SECRET_B));
    let (mallory_welcome, _) =
        run_while_driving_scene_server(&mut server, || mallory.join("mallory"));
    assert_eq!(alice_welcome.client_id, SceneClientId::new(1).unwrap());
    assert_eq!(alice_welcome.session, SceneSessionToken::new(1).unwrap());
    assert_eq!(mallory_welcome.client_id, SceneClientId::new(2).unwrap());
    assert_eq!(mallory_welcome.session, SceneSessionToken::new(2).unwrap());

    // Mallory cannot drive alice's session with alice's token, nor with a
    // fabricated token (including NONE).
    let cross_session = send_and_expect_reject(
        &mut server,
        &mut mallory,
        &ClientMessage::Input {
            seq: 1,
            payload: ComponentValue::Int(5),
        },
        alice_welcome.session,
    );
    assert_eq!(cross_session.code, SceneRejectCode::BadSession);
    assert_eq!(cross_session.seq, Some(1));
    for (message, session) in [
        (ClientMessage::Ack { tick: 0 }, alice_welcome.session),
        (ClientMessage::RequestFull, alice_welcome.session),
        (ClientMessage::Leave, alice_welcome.session),
        (ClientMessage::Ack { tick: 0 }, SceneSessionToken::NONE),
        (
            ClientMessage::Input {
                seq: 1,
                payload: ComponentValue::Int(5),
            },
            SceneSessionToken::NONE,
        ),
    ] {
        let rejection = send_and_expect_reject(&mut server, &mut mallory, &message, session);
        assert_eq!(rejection.code, SceneRejectCode::BadSession);
    }
    assert_eq!(server.stats().inputs, 0);
    assert_eq!(server.stats().leaves, 0);
    assert_eq!(
        server.online_clients(),
        vec![alice_welcome.client_id, mallory_welcome.client_id]
    );
    assert!(server.runtime().resources().is_empty());
    assert!(server.client(alice_welcome.client_id).unwrap().force_full);
    assert_eq!(
        server
            .client(alice_welcome.client_id)
            .unwrap()
            .last_input_seq,
        0
    );

    // A second Join on a joined connection is refused.
    let rejoined = send_and_expect_reject(
        &mut server,
        &mut mallory,
        &ClientMessage::Join {
            name: "again".to_owned(),
        },
        SceneSessionToken::NONE,
    );
    assert_eq!(rejoined.code, SceneRejectCode::UnexpectedMessage);
    assert_eq!(rejoined.seq, None);

    // Mallory's own session token works and only touches her own session.
    mallory.send(
        &ClientMessage::Input {
            seq: 1,
            payload: ComponentValue::Int(9),
        },
        mallory_welcome.session,
    );
    let reply = run_while_driving_scene_server(&mut server, || mallory.recv());
    match reply {
        ServerMessage::CommandAck(ack) => {
            assert_eq!(ack.seq, 1);
            assert!(ack.accepted);
            assert!(ack.error.is_none());
        }
        other => panic!("expected CommandAck, got {other:?}"),
    }
    assert_eq!(server.stats().inputs, 1);
    assert_eq!(
        server
            .client(mallory_welcome.client_id)
            .unwrap()
            .last_input_seq,
        1
    );
    assert_eq!(
        server.runtime().resources().get("net.input.2"),
        Some(&ComponentValue::Int(9))
    );
    assert!(server.runtime().resources().get("net.input.1").is_none());
}

#[test]
fn handler_failure_keeps_sequence_and_scene_and_stale_sequences_are_rejected() {
    let id = test_identity();
    let runtime = new_scene_runtime(SCENE_DT_NS);
    let handler = |runtime: &mut trit_scene_runtime::SceneRuntime,
                   _client: SceneClientId,
                   _seq: u64,
                   payload: &ComponentValue|
     -> Result<(), String> {
        match payload {
            ComponentValue::Int(13) => Err("unlucky input".to_owned()),
            other => runtime
                .resources_mut()
                .insert("last.input", other.clone())
                .map(|_| ())
                .map_err(|error| error.to_string()),
        }
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A), ("bob", SECRET_B)],
        runtime,
        scene_manual_config(50),
        Box::new(handler),
    );
    let mut client = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            scene_client_config(None),
        )
    })
    .expect("alice joins");
    let alice_client = SceneClientId::new(1).unwrap();
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    // seq 1: accepted.
    assert_eq!(client.send_input(ComponentValue::Int(1)).unwrap(), 1);
    assert!(drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        let _ = client.poll(Duration::from_millis(10));
        client.last_command_ack().is_some_and(|ack| ack.seq == 1)
    }));
    let ack = client.last_command_ack().unwrap().clone();
    assert_eq!(ack.seq, 1);
    assert!(ack.accepted);
    assert_eq!(ack.error, None);
    assert_eq!(server.client(alice_client).unwrap().last_input_seq, 1);
    assert_eq!(
        server.runtime().resources().get("last.input"),
        Some(&ComponentValue::Int(1))
    );

    // seq 2: handler error -> CommandAck accepted=false, last_seq unchanged.
    assert_eq!(client.send_input(ComponentValue::Int(13)).unwrap(), 2);
    assert!(drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        let _ = client.poll(Duration::from_millis(10));
        client.last_command_ack().is_some_and(|ack| ack.seq == 2)
    }));
    let ack = client.last_command_ack().unwrap().clone();
    assert_eq!(ack.seq, 2);
    assert!(!ack.accepted);
    assert_eq!(ack.error.as_deref(), Some("unlucky input"));
    assert_eq!(server.stats().handler_failures, 1);
    assert_eq!(server.stats().rejects, 0);
    assert_eq!(server.client(alice_client).unwrap().last_input_seq, 1);
    assert_eq!(
        server.runtime().resources().get("last.input"),
        Some(&ComponentValue::Int(1)),
        "failed handler must not change the scene/resources"
    );

    // seq 3: a gap after the failed seq 2 is accepted and advances last_seq.
    assert_eq!(client.send_input(ComponentValue::Int(2)).unwrap(), 3);
    assert!(drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        let _ = client.poll(Duration::from_millis(10));
        client.last_command_ack().is_some_and(|ack| ack.seq == 3)
    }));
    let ack = client.last_command_ack().unwrap().clone();
    assert_eq!(ack.seq, 3);
    assert!(ack.accepted);
    assert_eq!(ack.error, None);
    assert_eq!(server.client(alice_client).unwrap().last_input_seq, 3);
    assert_eq!(
        server.runtime().resources().get("last.input"),
        Some(&ComponentValue::Int(2))
    );
    assert_eq!(server.stats().inputs, 3);
    assert_eq!(server.stats().command_acks, 3);

    // Raw bob checks zero, duplicate and older sequences.
    let mut bob = RawScenePeer::connect(&id, addr, psk_auth("bob", SECRET_B));
    let (bob_welcome, _) = run_while_driving_scene_server(&mut server, || bob.join("bob"));
    let bob_session = bob_welcome.session;

    bob.send(
        &ClientMessage::Input {
            seq: 0,
            payload: ComponentValue::Int(100),
        },
        bob_session,
    );
    let reply = run_while_driving_scene_server(&mut server, || bob.recv());
    match reply {
        ServerMessage::Reject(rejection) => {
            assert_eq!(rejection.code, SceneRejectCode::StaleSequence);
            assert_eq!(rejection.seq, Some(0));
        }
        other => panic!("expected StaleSequence reject, got {other:?}"),
    }
    assert_eq!(
        server.client(bob_welcome.client_id).unwrap().last_input_seq,
        0
    );

    // Skipping ahead to seq 5 is allowed.
    bob.send(
        &ClientMessage::Input {
            seq: 5,
            payload: ComponentValue::Int(5),
        },
        bob_session,
    );
    let reply = run_while_driving_scene_server(&mut server, || bob.recv());
    match reply {
        ServerMessage::CommandAck(ack) => {
            assert_eq!(ack.seq, 5);
            assert!(ack.accepted);
            assert_eq!(ack.error, None);
        }
        other => panic!("expected CommandAck, got {other:?}"),
    }
    assert_eq!(
        server.client(bob_welcome.client_id).unwrap().last_input_seq,
        5
    );
    assert_eq!(
        server.runtime().resources().get("last.input"),
        Some(&ComponentValue::Int(5))
    );

    for stale_seq in [5u64, 3] {
        bob.send(
            &ClientMessage::Input {
                seq: stale_seq,
                payload: ComponentValue::Int(99),
            },
            bob_session,
        );
        let reply = run_while_driving_scene_server(&mut server, || bob.recv());
        match reply {
            ServerMessage::Reject(rejection) => {
                assert_eq!(rejection.code, SceneRejectCode::StaleSequence);
                assert_eq!(rejection.seq, Some(stale_seq));
            }
            other => panic!("expected StaleSequence reject, got {other:?}"),
        }
    }
    assert_eq!(
        server.client(bob_welcome.client_id).unwrap().last_input_seq,
        5
    );
    assert_eq!(
        server.runtime().resources().get("last.input"),
        Some(&ComponentValue::Int(5)),
        "stale inputs must not reach the handler"
    );
    assert_eq!(server.stats().inputs, 7);
    assert_eq!(server.stats().handler_failures, 1);
}

#[test]
fn resource_handler_system_replication_and_tick_failure() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let e1 = spawn_entity(&mut runtime, [4, 5, 6]);
    let system = move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
        let Some(input) = ctx.resources.get("net.input.1").cloned() else {
            return Ok(());
        };
        ctx.scene
            .set_component(e1, "mirror", input)
            .map_err(SystemError::from)?;
        let previous = ctx
            .scene
            .get_component(e1, "ticks_seen")?
            .and_then(ComponentValue::as_i64)
            .unwrap_or(0);
        ctx.scene
            .set_component(e1, "ticks_seen", ComponentValue::Int(previous + 1))
            .map_err(SystemError::from)?;
        Ok(())
    };
    runtime
        .schedule_mut()
        .add_system(Stage::Update, "mirror_input", Box::new(system))
        .unwrap();
    let secure = scene_psk_secure_server(&id, &[("alice", SECRET_A)]);
    let addr = secure.local_addr().unwrap();
    let mut server =
        SceneServerService::new_with_default_handler(secure, runtime, scene_manual_config(50))
            .expect("scene service with default handler");
    let mut client = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            scene_client_config(None),
        )
    })
    .expect("alice joins");
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));
    // No system has run yet: the join snapshot has only the transform.
    assert!(client.entity_component(e1, "mirror").is_none());

    let payload = ComponentValue::Vec3i([7, 8, 9]);
    assert_eq!(client.send_input(payload.clone()).unwrap(), 1);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs == 1));
    assert_eq!(
        server.runtime().resources().get("net.input.1"),
        Some(&payload),
        "default ResourceInputHandler stores the payload under net.input.<client>"
    );
    assert!(drive_scene_server_until(&mut server, |s| s
        .stats()
        .command_acks
        == 1));

    // Tick 1: the system mirrors the resource into the entity and counts ticks.
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.errors, 0);
    assert!(pump_scene_until(&mut server, &mut client, |_, c| c.tick() == 1));
    assert_eq!(client.entity_component(e1, "mirror"), Some(&payload));
    assert_eq!(
        client.entity_component(e1, "ticks_seen"),
        Some(&ComponentValue::Int(1))
    );
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 2));

    // Tick 2 without new input: the system still advances the counter.
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert!(pump_scene_until(&mut server, &mut client, |_, c| c.tick() == 2));
    assert_eq!(
        client.entity_component(e1, "ticks_seen"),
        Some(&ComponentValue::Int(2))
    );
    assert_eq!(
        client.replicated(),
        &ReplicationFilter::all()
            .build_snapshot(server.runtime().scene(), 2)
            .unwrap()
    );
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 3));

    // Break the schedule with a system ordered after a missing target: the
    // runtime step fails and is rolled back; the service records the error,
    // skips replication and keeps running.
    server
        .runtime_mut()
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "broken_order",
            Order::new().after("missing_system"),
            Box::new(|_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> { Ok(()) }),
        )
        .unwrap();
    let before_tick = server.current_tick();
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 0);
    assert_eq!(report.tick_failures, 1);
    assert_eq!(report.snapshots_sent, 0);
    assert_eq!(report.errors, 1);
    assert_eq!(server.current_tick(), before_tick);
    assert!(server.last_error().is_some());
    assert_eq!(server.stats().tick_failures, 1);
    let _ = client.poll(Duration::from_millis(20)).unwrap();
    assert_eq!(client.tick(), before_tick);

    // Repair the schedule: the loop resumes and replication continues.
    server
        .runtime_mut()
        .schedule_mut()
        .remove_system("broken_order")
        .map(|_| ())
        .expect("remove broken system");
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.errors, 0);
    assert!(pump_scene_until(&mut server, &mut client, |_, c| c.tick() == before_tick + 1));
    assert_eq!(
        client.entity_component(e1, "ticks_seen"),
        Some(&ComponentValue::Int(3))
    );
    assert_eq!(
        client.replicated(),
        &ReplicationFilter::all()
            .build_snapshot(server.runtime().scene(), before_tick + 1)
            .unwrap()
    );
}

#[test]
fn max_clients_and_max_connections_limits() {
    let id = test_identity();

    // max_clients: the second fresh Join is refused with ServerFull while the
    // first session keeps playing.
    let runtime = new_scene_runtime(SCENE_DT_NS);
    let config = SceneServerConfig {
        max_clients: 1,
        ..scene_manual_config(50)
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A), ("bob", SECRET_B)],
        runtime,
        config,
        Box::new(ResourceInputHandler::new()),
    );
    let mut alice = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            scene_client_config(None),
        )
    })
    .expect("alice joins");
    let rejected = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "bob",
            psk_auth("bob", SECRET_B),
            scene_client_config(None),
        )
    });
    match rejected {
        Err(SceneNetError::Rejected(rejection)) => {
            assert_eq!(rejection.code, SceneRejectCode::ServerFull);
            assert_eq!(rejection.seq, None);
            assert!(rejection.message.contains("server full"));
        }
        other => panic!("expected ServerFull rejection, got {:?}", other.err()),
    }
    assert!(drive_scene_server_until(&mut server, |s| s.stats().rejects >= 1));
    assert_eq!(server.stats().joins, 1);
    assert_eq!(server.clients().len(), 1);
    assert_eq!(
        server.online_clients(),
        vec![SceneClientId::new(1).unwrap()]
    );
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert!(pump_scene_until(&mut server, &mut alice, |_, c| c.tick() == 1));

    // max_connections: an authenticated peer that never joins occupies the
    // only connection slot; a second authenticated connection is closed
    // immediately and cannot join until the slot is free.
    let runtime = new_scene_runtime(SCENE_DT_NS);
    let config = SceneServerConfig {
        max_connections: 1,
        max_clients: 4,
        ..scene_manual_config(50)
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A), ("bob", SECRET_B)],
        runtime,
        config,
        Box::new(ResourceInputHandler::new()),
    );
    let squatter = RawScenePeer::connect(&id, addr, psk_auth("alice", SECRET_A));
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().accepted == 1 && s.connection_count() == 1
    }));
    let blocked = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "bob",
            psk_auth("bob", SECRET_B),
            scene_client_config(None),
        )
    });
    // Closing an excess connection may surface as a clean protocol close or
    // (when unread bytes are reset) as a transport error; it must never join.
    assert!(
        matches!(
            blocked,
            Err(SceneNetError::Protocol(_))
                | Err(SceneNetError::Secure(_))
                | Err(SceneNetError::Timeout)
        ),
        "unexpected: {:?}",
        blocked.err()
    );
    assert!(drive_scene_server_until(&mut server, |s| s
        .stats()
        .connections_rejected
        == 1));
    assert_eq!(server.stats().joins, 0);
    assert!(server.online_clients().is_empty());
    assert_eq!(server.connection_count(), 1);

    drop(squatter);
    assert!(drive_scene_server_until(&mut server, |s| s
        .connection_count()
        == 0));
    let bob = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "bob",
            psk_auth("bob", SECRET_B),
            scene_client_config(None),
        )
    })
    .expect("bob joins once a slot is free");
    assert_eq!(bob.state(), ClientState::Joined);
    assert_eq!(bob.client_id(), Some(SceneClientId::new(1).unwrap()));
    assert_eq!(bob.session(), Some(SceneSessionToken::new(1).unwrap()));
}

#[test]
fn invalid_scene_frames_close_only_the_offending_connection_with_lease() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let e1 = spawn_entity(&mut runtime, [1, 2, 3]);
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A), ("mallory", SECRET_B)],
        runtime,
        scene_manual_config(50),
        Box::new(ResourceInputHandler::new()),
    );
    let mut alice = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            scene_client_config(None),
        )
    })
    .expect("alice joins");
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    let mut mallory = RawScenePeer::connect(&id, addr, psk_auth("mallory", SECRET_B));
    let (mallory_welcome, _) =
        run_while_driving_scene_server(&mut server, || mallory.join("mallory"));
    let mallory_client = mallory_welcome.client_id;
    let mallory_session = mallory_welcome.session;

    // 1) Unknown scene message kind inside a well-formed envelope.
    mallory.send_raw(&encode_raw_frame(200, &[]).unwrap());
    assert!(drive_scene_server_until(&mut server, |s| s
        .stats()
        .bad_frames
        == 1));
    assert!(drive_scene_server_until(&mut server, |s| s.lease_count() == 1));
    let lease = server.lease(mallory_client).expect("lease after bad frame");
    assert_eq!(lease.identity, "mallory");
    assert_eq!(lease.session, mallory_session);
    assert_eq!(
        server.online_clients(),
        vec![SceneClientId::new(1).unwrap()]
    );
    assert!(mallory.connection_ended());

    // Alice is unaffected by mallory's bad frame.
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.errors, 0);
    assert!(pump_scene_until(&mut server, &mut alice, |_, c| c.tick() == 1));

    // 2) Reconnect within the lease resumes the same session and sends a full
    // snapshot immediately; then a frame declaring an oversized payload length
    // closes the connection again.
    let mut mallory = RawScenePeer::connect(&id, addr, psk_auth("mallory", SECRET_B));
    let (welcome2, snapshot2) =
        run_while_driving_scene_server(&mut server, || mallory.join("mallory"));
    assert!(welcome2.resumed);
    assert_eq!(welcome2.client_id, mallory_client);
    assert_eq!(welcome2.session, mallory_session);
    assert_eq!(welcome2.tick, 1);
    assert_eq!(snapshot2.tick, 1);
    assert_eq!(snapshot2.len(), 1);
    assert_eq!(server.stats().reconnects, 1);
    assert_eq!(server.lease_count(), 0);

    let mut oversize = Vec::new();
    oversize.extend_from_slice(b"TRSC");
    oversize.push(1);
    oversize.push(KIND_INPUT);
    oversize.extend_from_slice(&(MAX_SCENE_FRAME_BYTES as u32).to_le_bytes());
    oversize.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(oversize.len(), 14);
    mallory.send_raw(&oversize);
    assert!(drive_scene_server_until(&mut server, |s| s
        .stats()
        .bad_frames
        == 2));
    assert!(drive_scene_server_until(&mut server, |s| s.lease_count() == 1));
    assert!(mallory.connection_ended());
    assert_eq!(server.stats().inputs, 0);

    // 3) Reconnect again, then a frame with trailing payload bytes.
    let mut mallory = RawScenePeer::connect(&id, addr, psk_auth("mallory", SECRET_B));
    let (welcome3, _) = run_while_driving_scene_server(&mut server, || mallory.join("mallory"));
    assert!(welcome3.resumed);
    let mut payload = Vec::new();
    payload.extend_from_slice(&welcome3.session.get().to_le_bytes());
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.push(0);
    payload.push(0xaa);
    mallory.send_raw(&encode_raw_frame(KIND_INPUT, &payload).unwrap());
    assert!(drive_scene_server_until(&mut server, |s| s
        .stats()
        .bad_frames
        == 3));
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs == 0));
    assert!(mallory.connection_ended());

    // 4) Reconnect again, then send a raw trit-link message (bad carrier
    // envelope).
    let mut mallory = RawScenePeer::connect(&id, addr, psk_auth("mallory", SECRET_B));
    let (welcome4, _) = run_while_driving_scene_server(&mut server, || mallory.join("mallory"));
    assert!(welcome4.resumed);
    mallory
        .connection
        .send_message(&trit_link::Message::Hello(trit_link::Hello {
            name: "x".to_owned(),
        }))
        .expect("send raw link frame");
    assert!(drive_scene_server_until(&mut server, |s| s
        .stats()
        .bad_frames
        == 4));
    assert!(mallory.connection_ended());
    assert_eq!(server.stats().inputs, 0);
    assert_eq!(server.stats().errors, 0);

    // Alice keeps playing normally.
    let seq = alice
        .send_input(ComponentValue::Int(5))
        .expect("alice input");
    assert_eq!(seq, 1);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs == 1));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(pump_scene_until(&mut server, &mut alice, |_, c| c.tick() == 2));
    assert_eq!(
        replicated_translation(alice.replicated(), e1),
        Some([1, 2, 3])
    );
    assert_eq!(
        server
            .client(SceneClientId::new(1).unwrap())
            .unwrap()
            .last_input_seq,
        1
    );
}

#[test]
fn client_requests_full_when_delta_baseline_is_missing() {
    let id = test_identity();
    let mut scene = Scene::new();
    let entity = scene.spawn();
    scene
        .set_component(entity, "value", ComponentValue::Int(7))
        .unwrap();
    let snapshot0 = ReplicationFilter::all().build_snapshot(&scene, 0).unwrap();
    let snapshot5 = ReplicationFilter::all().build_snapshot(&scene, 5).unwrap();

    // A hand-driven TLS scene server that sends one delta against a bogus
    // base tick, expects RequestFull and answers with a full snapshot.
    let secure = scene_psk_secure_server(&id, &[("alice", SECRET_A)]);
    let addr = secure.local_addr().expect("local addr");
    let session = SceneSessionToken::new(7).unwrap();
    thread::scope(|scope| {
        let server = scope.spawn(move || {
            let mut connection = secure.accept().expect("raw accept");
            let mut reader = SceneCarrierReader::new();
            let (join_session, join) = read_one(&mut reader, &mut connection);
            assert_eq!(join_session, SceneSessionToken::NONE);
            assert!(matches!(join, ClientMessage::Join { name } if name == "alice"));
            send_server_message(
                &mut connection,
                &ServerMessage::Welcome(SceneWelcome {
                    client_id: SceneClientId::new(1).unwrap(),
                    session,
                    resumed: false,
                    tick: 0,
                }),
            )
            .expect("welcome");
            send_server_message(
                &mut connection,
                &ServerMessage::Snapshot(SceneSnapshot {
                    tick: 0,
                    acked_input_seq: 0,
                    encoded: encode_full(&snapshot0).unwrap(),
                }),
            )
            .expect("full 0");

            // Wait for Ack(0).
            let (seen, ack0) = read_one(&mut reader, &mut connection);
            assert_eq!(seen, session);
            assert!(matches!(ack0, ClientMessage::Ack { tick: 0 }));

            // Delta with base tick 99, which the client cannot apply.
            let bogus_base = ReplicationSnapshot::new(99);
            let delta = compute_delta(&bogus_base, &snapshot5).unwrap();
            send_server_message(
                &mut connection,
                &ServerMessage::Snapshot(SceneSnapshot {
                    tick: 5,
                    acked_input_seq: 0,
                    encoded: encode_delta(&delta).unwrap(),
                }),
            )
            .expect("bogus delta");

            // The client must request a full snapshot instead of acking.
            let (seen, request) = read_one(&mut reader, &mut connection);
            assert_eq!(seen, session);
            assert!(matches!(request, ClientMessage::RequestFull));
            send_server_message(
                &mut connection,
                &ServerMessage::Snapshot(SceneSnapshot {
                    tick: 5,
                    acked_input_seq: 0,
                    encoded: encode_full(&snapshot5).unwrap(),
                }),
            )
            .expect("full 5");

            // The full snapshot is applied and acknowledged.
            let (seen, ack5) = read_one(&mut reader, &mut connection);
            assert_eq!(seen, session);
            assert!(matches!(ack5, ClientMessage::Ack { tick: 5 }));
        });

        let mut client = connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            scene_client_config(None),
        )
        .expect("client joins hand-driven server");
        assert_eq!(client.tick(), 0);
        assert_eq!(client.session(), Some(session));
        assert_eq!(
            replicated_component(client.replicated(), entity, "value"),
            Some(&ComponentValue::Int(7))
        );

        let mut base_mismatches = 0u64;
        let mut full_requests = 0u64;
        let mut full_snapshots = 0u64;
        let mut delta_snapshots = 0u64;
        let deadline = Instant::now() + WAIT;
        while client.tick() < 5 {
            assert!(
                Instant::now() < deadline,
                "client never resynchronized; tick {}",
                client.tick()
            );
            let report = client.poll(Duration::from_millis(50)).unwrap();
            base_mismatches += report.base_mismatches;
            full_requests += report.full_requests_sent;
            full_snapshots += report.snapshots_full;
            delta_snapshots += report.snapshots_delta;
        }
        assert_eq!(base_mismatches, 1);
        assert_eq!(full_requests, 1);
        assert_eq!(full_snapshots, 1);
        assert_eq!(delta_snapshots, 0);
        assert_eq!(client.tick(), 5);
        assert_eq!(client.acked_input_seq(), 0);
        assert!(!client.awaiting_full());
        assert_eq!(client.last_ack_sent_tick(), Some(5));
        assert_eq!(
            replicated_component(client.replicated(), entity, "value"),
            Some(&ComponentValue::Int(7))
        );
        server.join().expect("hand-driven server panicked");
    });
}

/// Reads one client message from a raw connection, panicking on EOF.
fn read_one(
    reader: &mut SceneCarrierReader,
    connection: &mut trit_secure::SecureConnection,
) -> (SceneSessionToken, ClientMessage) {
    match read_client_message(reader, connection).expect("read client message") {
        Some(pair) => pair,
        None => panic!("client closed before sending the expected message"),
    }
}
