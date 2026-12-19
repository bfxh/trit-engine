//! Loopback tests of scene service leases, reconnect, same-identity takeover,
//! identity binding, clean leave/shutdown and the `run` loop with poll pacing.

mod common;
mod scene_common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use scene_common::*;
use trit_netsvc::{
    AutoReconnectConfig, ClientMessage, ClientState, KinematicInputHandler, ReplicationFilter,
    ResourceInputHandler, SceneClientConfig, SceneClientId, SceneNetError, ScenePredictionConfig,
    SceneRejectCode, SceneServerConfig, SceneServerService, SceneSessionToken, ServerMessage,
};
use trit_scene::ComponentValue;

#[test]
fn lease_retained_and_resumed_same_session_full_then_delta() {
    let id = test_identity();
    let (runtime, entity) = kinematic_runtime(SCENE_DT_NS);
    let owner = SceneClientId::new(1).unwrap();
    let handler = KinematicInputHandler::new(SCENE_DT_NS, move |client| {
        (client == owner).then_some(entity)
    })
    .unwrap();
    let prediction = ScenePredictionConfig::new(entity, SCENE_DT_NS).unwrap();
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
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
            scene_client_config(Some(prediction)),
        )
    })
    .expect("alice joins");
    let welcome = client.welcome().unwrap().clone();
    let client_id = welcome.client_id;
    let session = welcome.session;
    assert_eq!(client_id, SceneClientId::new(1).unwrap());
    assert_eq!(session, SceneSessionToken::new(1).unwrap());
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    // One accepted input and a tick; the client applies and acks tick 1.
    assert_eq!(client.predict_velocity([60_000, 0, 0]).unwrap(), 1);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs == 1));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 1
    }));
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 2));
    let info = server.client(client_id).unwrap();
    assert_eq!(info.last_input_seq, 1);
    assert_eq!(info.acked_tick, Some(1));
    assert_eq!(client.predicted_center_mm(), Some([1000, 0, 0]));
    assert_eq!(client.acked_input_seq(), 1);

    // Drop the transport without Leave: the session is retained as a lease.
    client.drop_transport();
    assert_eq!(client.state(), ClientState::Disconnected);
    assert!(client.disconnect_info().unwrap().can_reconnect);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().disconnected == 1 && s.lease_count() == 1
    }));
    let lease = server.lease(client_id).expect("lease retained").clone();
    assert_eq!(lease.identity, "alice");
    assert_eq!(lease.client, client_id);
    assert_eq!(lease.session, session);
    assert_eq!(lease.name, "alice");
    assert_eq!(lease.disconnected_at_tick, 1);
    assert_eq!(lease.expires_at_tick, 51);
    assert!(!lease.is_expired(50));
    assert!(lease.is_expired(51));
    assert_eq!(lease.remaining_ticks(1), 50);
    let info = server.client(client_id).expect("session retained");
    assert!(!info.connected);
    assert_eq!(info.lease.as_ref(), Some(&lease));
    assert_eq!(info.last_input_seq, 1);
    assert_eq!(info.acked_tick, Some(1));
    assert!(server.online_clients().is_empty());
    assert_eq!(server.leases(), vec![lease]);
    // The runtime keeps the session's scene entity while leased.
    assert_eq!(entity_translation(server.runtime(), entity), [1000, 0, 0]);

    // Reconnect with the same authenticated identity inside the lease window.
    let report = run_while_driving_scene_server(&mut server, || client.reconnect())
        .expect("reconnect resumes the session");
    assert!(report.resumed);
    assert!(report.welcome.resumed);
    assert_eq!(report.welcome.client_id, client_id);
    assert_eq!(report.welcome.session, session);
    assert_eq!(report.welcome.tick, 1);
    assert_eq!(report.snapshot_tick, Some(1));
    assert!(!report.prediction_reset);
    let reconcile = report.reconcile.expect("resumed snapshot reconciled");
    assert_eq!(reconcile.acked_seq, 1);
    assert_eq!(reconcile.replayed_inputs, 0);
    assert!(!reconcile.mispredicted);
    assert_eq!(client.state(), ClientState::Joined);
    assert_eq!(client.client_id(), Some(client_id));
    assert_eq!(client.session(), Some(session));
    assert_eq!(client.reconnect_count(), 1);
    assert_eq!(client.tick(), 1);
    assert_eq!(client.predicted_center_mm(), Some([1000, 0, 0]));
    assert_eq!(
        replicated_translation(client.replicated(), entity),
        Some([1000, 0, 0])
    );
    assert_eq!(client.pending_len(), 0);
    assert_eq!(client.acked_input_seq(), 1);

    // Server view: lease cleared, session online again, counts updated.
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().reconnects == 1 && s.lease_count() == 0 && s.clients()[0].connected
    }));
    let stats = server.stats();
    assert_eq!(stats.joins, 1);
    assert_eq!(stats.reconnects, 1);
    assert_eq!(stats.leases_created, 1);
    assert_eq!(stats.leases_expired, 0);
    assert!(stats.snapshot_full >= 2);

    // The reconnect full snapshot's ack is processed; input seq 2 continues
    // the same session and the next tick is a delta again.
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 3));
    assert!(!server.client(client_id).unwrap().force_full);
    assert_eq!(client.predict_velocity([60_000, 0, 0]).unwrap(), 2);
    assert_eq!(client.predicted_center_mm(), Some([2000, 0, 0]));
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 2 && s.stats().command_acks == 2
    }));
    assert_eq!(entity_translation(server.runtime(), entity), [2000, 0, 0]);
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.snapshot_delta, 1);
    assert_eq!(report.snapshot_full, 0);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 2
    }));
    assert_eq!(
        client.replicated(),
        &ReplicationFilter::all()
            .build_snapshot(server.runtime().scene(), 2)
            .unwrap()
    );
    assert_eq!(client.predicted_center_mm(), Some([2000, 0, 0]));
    assert_eq!(
        client.predicted_center_mm(),
        replicated_translation(client.replicated(), entity)
    );
    let reconcile = client.last_reconcile().expect("tick 2 reconcile");
    assert_eq!(reconcile.acked_seq, 2);
    assert_eq!(reconcile.replayed_inputs, 0);
    assert!(!reconcile.mispredicted);
    assert_eq!(server.client(client_id).unwrap().last_input_seq, 2);
}

#[test]
fn lease_expires_after_lease_ticks_and_reconnect_starts_new_session() {
    let id = test_identity();
    let (runtime, entity) = kinematic_runtime(SCENE_DT_NS);
    let handler = KinematicInputHandler::new(SCENE_DT_NS, move |_client| Some(entity)).unwrap();
    let prediction = ScenePredictionConfig::new(entity, SCENE_DT_NS).unwrap();
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(2),
        Box::new(handler),
    );
    let mut client = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(
            &id,
            addr,
            "alice",
            psk_auth("alice", SECRET_A),
            scene_client_config(Some(prediction)),
        )
    })
    .expect("alice joins");
    let old_id = client.client_id().unwrap();
    let old_session = client.session().unwrap();

    // Tick 1, then drop: the lease runs from tick 1 to tick 3.
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 1
    }));
    client.drop_transport();
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().disconnected == 1 && s.lease_count() == 1
    }));
    let lease = server.lease(old_id).unwrap().clone();
    assert_eq!(lease.disconnected_at_tick, 1);
    assert_eq!(lease.expires_at_tick, 3);

    // Tick 2: the lease is still alive.
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.leases_expired, 0);
    assert_eq!(server.lease_count(), 1);
    assert!(server.client(old_id).is_some());

    // Tick 3: the lease expires and removes the session.
    let report = server.step_once().unwrap();
    assert_eq!(report.ticks, 1);
    assert_eq!(report.leases_expired, 1);
    assert_eq!(server.lease_count(), 0);
    assert!(server.client(old_id).is_none());
    assert_eq!(server.stats().leases_expired, 1);
    // The runtime scene entity is not despawned by lease expiry.
    assert!(server.runtime().scene().contains(entity));

    // Reconnect after expiry starts a fresh session and rebuilds prediction.
    let report = run_while_driving_scene_server(&mut server, || client.reconnect())
        .expect("reconnect after expiry");
    assert!(!report.resumed);
    assert!(!report.welcome.resumed);
    assert_eq!(report.welcome.client_id, SceneClientId::new(2).unwrap());
    assert_eq!(report.welcome.session, SceneSessionToken::new(2).unwrap());
    assert_ne!(report.welcome.client_id, old_id);
    assert_ne!(report.welcome.session, old_session);
    assert_eq!(report.welcome.tick, 3);
    assert_eq!(report.snapshot_tick, Some(3));
    assert!(report.prediction_reset);
    assert_eq!(client.state(), ClientState::Joined);
    assert_eq!(client.client_id(), Some(SceneClientId::new(2).unwrap()));
    assert_eq!(client.session(), Some(SceneSessionToken::new(2).unwrap()));
    assert_eq!(client.reconnect_count(), 1);
    assert_eq!(client.tick(), 3);
    assert_eq!(client.acked_input_seq(), 0);
    assert_eq!(client.pending_len(), 0);
    assert_eq!(client.correction_mm(), [0, 0, 0]);
    assert_eq!(client.predicted_center_mm(), Some([0, 0, 0]));
    assert_eq!(
        client.predicted_center_mm(),
        replicated_translation(client.replicated(), entity)
    );
    let stats = server.stats();
    assert_eq!(stats.joins, 2);
    assert_eq!(stats.reconnects, 0);
    assert_eq!(stats.leases_expired, 1);

    // The fresh session's input sequence restarts at 1 and is accepted.
    assert_eq!(client.predict_velocity([60_000, 0, 0]).unwrap(), 1);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().inputs == 1 && s.stats().command_acks == 1
    }));
    assert_eq!(
        server
            .client(SceneClientId::new(2).unwrap())
            .unwrap()
            .last_input_seq,
        1
    );
}

#[test]
fn lease_ticks_zero_removes_session_immediately() {
    let id = test_identity();
    let runtime = new_scene_runtime(SCENE_DT_NS);
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(0),
        Box::new(ResourceInputHandler::new()),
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
    let old_id = client.client_id().unwrap();
    let old_session = client.session().unwrap();
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    client.drop_transport();
    assert!(drive_scene_server_until(&mut server, |s| s
        .stats()
        .disconnected
        == 1));
    assert_eq!(server.stats().leases_created, 0);
    assert_eq!(server.stats().leaves, 1);
    assert!(server.clients().is_empty());
    assert!(server.leases().is_empty());
    assert_eq!(server.connection_count(), 0);
    assert!(drive_scene_server_until(&mut server, |s| s
        .connection_count()
        == 0));

    let report = run_while_driving_scene_server(&mut server, || client.reconnect())
        .expect("fresh session after immediate leave");
    assert!(!report.resumed);
    assert_eq!(report.welcome.client_id, SceneClientId::new(2).unwrap());
    assert_eq!(report.welcome.session, SceneSessionToken::new(2).unwrap());
    assert_ne!(report.welcome.client_id, old_id);
    assert_ne!(report.welcome.session, old_session);
    assert!(report.prediction_reset);
    let stats = server.stats();
    assert_eq!(stats.joins, 2);
    assert_eq!(stats.reconnects, 0);
    assert_eq!(stats.leases_created, 0);
    assert_eq!(stats.leases_expired, 0);
}

#[test]
fn same_identity_online_takeover_and_resume_again() {
    let id = test_identity();
    let runtime = new_scene_runtime(SCENE_DT_NS);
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
    let old_id = alice.client_id().unwrap();
    let old_session = alice.session().unwrap();
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    // The same authenticated identity joins on a new connection with a
    // different display name: the online session is taken over.
    let mut takeover = RawScenePeer::connect(&id, addr, psk_auth("alice", SECRET_A));
    let (welcome, snapshot) =
        run_while_driving_scene_server(&mut server, || takeover.join("alice-display-2"));
    assert!(welcome.resumed);
    assert_eq!(welcome.client_id, old_id);
    assert_eq!(welcome.session, old_session);
    assert_eq!(welcome.tick, 0);
    assert_eq!(snapshot.tick, 0);
    assert_eq!(server.stats().joins, 1);
    assert_eq!(server.stats().reconnects, 1);
    assert_eq!(server.stats().disconnected, 1);
    assert_eq!(server.stats().leases_created, 0);
    assert_eq!(server.online_clients(), vec![old_id]);
    let info = server.client(old_id).unwrap();
    assert!(info.connected);
    assert_eq!(info.name, "alice", "the original display name is kept");

    // The old connection was closed by the server; the old client can
    // reconnect and take the session back from the takeover connection.
    let report = alice.poll(Duration::from_millis(50)).unwrap();
    assert!(report.disconnected);
    assert_eq!(alice.state(), ClientState::Disconnected);
    assert!(alice.disconnect_info().unwrap().can_reconnect);
    let rejoined = run_while_driving_scene_server(&mut server, || alice.reconnect())
        .expect("alice resumes from the takeover connection");
    assert!(rejoined.resumed);
    assert_eq!(rejoined.welcome.client_id, old_id);
    assert_eq!(rejoined.welcome.session, old_session);
    assert_eq!(server.stats().reconnects, 2);
    assert_eq!(server.online_clients(), vec![old_id]);
    assert!(takeover.connection_ended());
}

#[test]
fn different_identity_same_display_name_cannot_resume_lease() {
    let id = test_identity();
    let runtime = new_scene_runtime(SCENE_DT_NS);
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
    let alice_id = alice.client_id().unwrap();
    let alice_session = alice.session().unwrap();
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    alice.drop_transport();
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().disconnected == 1 && s.lease_count() == 1
    }));

    // Mallory authenticates as `mallory` but joins with display name "alice".
    let mut mallory = RawScenePeer::connect(&id, addr, psk_auth("mallory", SECRET_B));
    let (mallory_welcome, _) =
        run_while_driving_scene_server(&mut server, || mallory.join("alice"));
    assert!(!mallory_welcome.resumed);
    assert_eq!(mallory_welcome.client_id, SceneClientId::new(2).unwrap());
    assert_eq!(mallory_welcome.session, SceneSessionToken::new(2).unwrap());
    assert_ne!(mallory_welcome.client_id, alice_id);
    assert_ne!(mallory_welcome.session, alice_session);
    assert_eq!(server.lease_count(), 1);
    let lease = server.lease(alice_id).expect("alice lease still retained");
    assert_eq!(lease.identity, "alice");
    assert_eq!(server.client(alice_id).unwrap().name, "alice");
    assert_eq!(
        server.client(mallory_welcome.client_id).unwrap().name,
        "alice"
    );
    assert_eq!(
        server.client(mallory_welcome.client_id).unwrap().identity,
        "mallory"
    );

    // Mallory cannot use alice's session token.
    mallory.send(
        &ClientMessage::Input {
            seq: 1,
            payload: ComponentValue::Int(1),
        },
        alice_session,
    );
    let reply = run_while_driving_scene_server(&mut server, || mallory.recv());
    match reply {
        ServerMessage::Reject(rejection) => {
            assert_eq!(rejection.code, SceneRejectCode::BadSession);
            assert_eq!(rejection.seq, Some(1));
        }
        other => panic!("expected BadSession reject, got {other:?}"),
    }
    assert_eq!(server.stats().inputs, 0);
    assert_eq!(server.client(alice_id).unwrap().last_input_seq, 0);

    // The real alice still resumes her own leased session.
    let report =
        run_while_driving_scene_server(&mut server, || alice.reconnect()).expect("alice resumes");
    assert!(report.resumed);
    assert_eq!(report.welcome.client_id, alice_id);
    assert_eq!(report.welcome.session, alice_session);
    assert_eq!(server.lease_count(), 0);
    assert_eq!(server.stats().joins, 2);
    assert_eq!(server.stats().reconnects, 1);
    assert_eq!(
        server.online_clients(),
        vec![alice_id, mallory_welcome.client_id]
    );
}

#[test]
fn auto_reconnect_resumes_leased_session() {
    let id = test_identity();
    let (runtime, entity) = kinematic_runtime(SCENE_DT_NS);
    let handler = KinematicInputHandler::new(SCENE_DT_NS, move |_client| Some(entity)).unwrap();
    let prediction = ScenePredictionConfig::new(entity, SCENE_DT_NS).unwrap();
    let config = SceneClientConfig {
        connect_timeout: Duration::from_secs(3),
        auto_reconnect: Some(AutoReconnectConfig {
            max_attempts: 5,
            backoff: Duration::from_millis(10),
            max_total: Duration::from_secs(3),
        }),
        prediction: Some(prediction),
        ..SceneClientConfig::default()
    };
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(50),
        Box::new(handler),
    );
    let mut client = run_while_driving_scene_server(&mut server, || {
        connect_scene_client(&id, addr, "alice", psk_auth("alice", SECRET_A), config)
    })
    .expect("alice joins");
    let welcome = client.welcome().unwrap().clone();
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 1));

    // Play one input and tick so prediction state exists before the drop.
    assert_eq!(client.predict_velocity([60_000, 0, 0]).unwrap(), 1);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs == 1));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 1
    }));
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks == 2));

    // The server drops every connection (lease policy): the client detects
    // the lost transport inside poll and reconnects automatically.
    assert_eq!(server.disconnect_all().unwrap(), 1);
    assert!(drive_scene_server_until(&mut server, |s| {
        s.lease_count() == 1 && s.stats().disconnected == 1
    }));
    let report = run_while_driving_scene_server(&mut server, || {
        let deadline = Instant::now() + WAIT;
        loop {
            let report = client.poll(Duration::from_millis(20)).expect("poll");
            if report.reconnected {
                break report;
            }
            assert!(
                Instant::now() < deadline,
                "auto reconnect did not succeed; state {:?}",
                client.state()
            );
        }
    });
    assert!(report.disconnected);
    assert!(report.reconnected);
    assert!(report.reconnect_attempts >= 1);
    assert_eq!(client.state(), ClientState::Joined);
    assert_eq!(client.reconnect_count(), 1);
    assert!(client.welcome().unwrap().resumed);
    assert_eq!(client.welcome().unwrap().client_id, welcome.client_id);
    assert_eq!(client.welcome().unwrap().session, welcome.session);
    assert_eq!(client.tick(), 1);
    assert_eq!(client.predicted_center_mm(), Some([1000, 0, 0]));
    assert_eq!(
        replicated_translation(client.replicated(), entity),
        Some([1000, 0, 0])
    );
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().reconnects == 1 && s.lease_count() == 0
    }));

    // The resumed session keeps its sequence and prediction timeline.
    assert_eq!(client.predict_velocity([60_000, 0, 0]).unwrap(), 2);
    assert!(drive_scene_server_until(&mut server, |s| s.stats().inputs == 2));
    assert_eq!(server.step_once().unwrap().ticks, 1);
    assert!(drive_until(|| {
        let _ = client.poll(Duration::from_millis(10)).unwrap();
        client.tick() == 2
    }));
    assert_eq!(client.predicted_center_mm(), Some([2000, 0, 0]));
    assert_eq!(
        replicated_translation(client.replicated(), entity),
        Some([2000, 0, 0])
    );
    assert_eq!(client.pending_len(), 0);
    assert_eq!(client.last_reconcile().unwrap().replayed_inputs, 0);
    assert!(!client.last_reconcile().unwrap().mispredicted);
}

#[test]
fn leave_disconnect_and_shutdown_cleanup() {
    let id = test_identity();
    let runtime = new_scene_runtime(SCENE_DT_NS);
    let (mut server, addr) = start_scene_server_psk(
        &id,
        &[("alice", SECRET_A)],
        runtime,
        scene_manual_config(50),
        Box::new(ResourceInputHandler::new()),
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
    assert!(drive_scene_server_until(&mut server, |s| s.stats().acks
        == 1
        && s.clients().len() == 1));

    // Voluntary Leave removes the session immediately (no lease).
    client.disconnect().expect("leave sent");
    assert_eq!(client.state(), ClientState::Closed);
    assert!(matches!(
        client.poll(Duration::from_millis(10)),
        Err(SceneNetError::Closed)
    ));
    assert!(matches!(client.reconnect(), Err(SceneNetError::Closed)));
    assert!(client.disconnect().is_ok());
    assert!(drive_scene_server_until(&mut server, |s| {
        s.stats().leaves == 1 && s.clients().is_empty()
    }));
    assert_eq!(server.stats().leases_created, 0);
    assert!(server.leases().is_empty());
    assert!(server.online_clients().is_empty());
    assert!(drive_scene_server_until(&mut server, |s| s
        .connection_count()
        == 0));

    // Shutdown closes the accept thread and workers, clears tables and is
    // idempotent.
    let stats = server.shutdown().expect("shutdown");
    assert!(server.is_closed());
    assert_eq!(stats.joins, 1);
    assert_eq!(stats.leaves, 1);
    assert!(server.clients().is_empty());
    assert!(server.leases().is_empty());
    assert_eq!(server.connection_count(), 0);
    assert!(matches!(
        server.poll(Duration::from_millis(1)),
        Err(SceneNetError::Closed)
    ));
    assert!(matches!(server.step_once(), Err(SceneNetError::Closed)));
    assert!(matches!(
        server.disconnect_all(),
        Err(SceneNetError::Closed)
    ));
    let again = server.shutdown().expect("idempotent shutdown");
    assert_eq!(again.joins, stats.joins);
}

#[test]
fn run_loop_with_shutdown_flag_and_poll_pacing() {
    let id = test_identity();
    let mut runtime = new_scene_runtime(SCENE_DT_NS);
    let _entity = spawn_entity(&mut runtime, [0, 0, 0]);
    // 5 ms wall pacing while the runtime fixed step stays at 60 Hz: the tick
    // interval is independent of the runtime fixed step.
    let config = SceneServerConfig {
        tick_interval_ns: 5_000_000,
        lease_ticks: 50,
        ..SceneServerConfig::default()
    };
    let secure = scene_psk_secure_server(&id, &[("alice", SECRET_A)]);
    let addr = secure.local_addr().expect("local addr");
    let mut server = SceneServerService::new_with_default_handler(secure, runtime, config)
        .expect("scene service");
    let shutdown = AtomicBool::new(false);

    struct ShutdownOnDrop<'a>(&'a AtomicBool);
    impl Drop for ShutdownOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let stats = thread::scope(|scope| {
        let handle = scope.spawn(|| {
            let _guard = ShutdownOnDrop(&shutdown);
            let mut client = connect_scene_client(
                &id,
                addr,
                "alice",
                psk_auth("alice", SECRET_A),
                scene_client_config(None),
            )
            .expect("alice joins while run is active");
            let deadline = Instant::now() + WAIT;
            while client.tick() < 2 {
                assert!(
                    Instant::now() < deadline,
                    "run loop did not pace scheduled ticks; client tick {}",
                    client.tick()
                );
                let _ = client.poll(Duration::from_millis(15)).expect("client poll");
            }
            assert!(client.tick() >= 2);
            let seq = client
                .send_input(ComponentValue::Int(11))
                .expect("input under run");
            assert_eq!(seq, 1);
            while Instant::now() < deadline {
                let _ = client.poll(Duration::from_millis(15)).expect("client poll");
                if client
                    .last_command_ack()
                    .is_some_and(|ack| ack.seq == 1 && ack.accepted)
                {
                    break;
                }
            }
            assert!(
                client
                    .last_command_ack()
                    .is_some_and(|ack| ack.seq == 1 && ack.accepted),
                "command was not acknowledged while run loop was active"
            );
            // Let one more snapshot arrive before the guard stops the loop.
            let _ = client.poll(Duration::from_millis(15));
        });
        let stats = server.run(&shutdown).expect("scene run loop");
        handle.join().expect("client thread panicked");
        stats
    });
    assert!(server.is_closed());
    assert_eq!(stats.joins, 1);
    assert_eq!(stats.inputs, 1);
    assert_eq!(stats.command_acks, 1);
    assert!(
        stats.ticks >= 2,
        "expected scheduled ticks, got {}",
        stats.ticks
    );
    assert!(stats.snapshots_sent >= 1);
    assert_eq!(stats.errors, 0);
    assert_eq!(stats.tick_failures, 0);
    assert!(server.current_tick() >= 2);
    assert!(matches!(
        server.poll(Duration::from_millis(1)),
        Err(SceneNetError::Closed)
    ));
}
